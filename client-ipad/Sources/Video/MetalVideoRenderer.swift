import CoreVideo
import Foundation
import Metal
import MetalKit
import QuartzCore
import UIKit

struct MetalViewTransform {
    var scale: SIMD2<Float>
    var offset: SIMD2<Float>
}

struct MetalColorParams {
    var fullRange: UInt32
    var isHdr10: UInt32
    var edrHeadroom: Float
    var reserved: UInt32 = 0
}

struct MetalCursorUniform {
    var centerNdc: SIMD2<Float>
    var halfSizeNdc: SIMD2<Float>
}

private struct CursorTextureEntry {
    let texture: MTLTexture
    let width: Int
    let height: Int
    let hotspotX: Int
    let hotspotY: Int
}

/// V5 Event-Driven 120Hz ProMotion Metal Video + Hardware Cursor Renderer:
/// - `mtkView.isPaused = true` driven by dirty-flag `CADisplayLink` so static desktop = near-zero GPU power!
/// - Periodic `CVMetalTextureCacheFlush` prevents IOSurface buildup over multi-hour sessions.
/// - Supports BT.709 Full-Range SDR, Studio-Range SDR, and 10-bit P010 HDR10 textures.
/// - Renders separated Windows DXGI hardware cursor on top at native 120Hz.
final class MetalVideoRenderer: NSObject, MTKViewDelegate {
    private let device: MTLDevice
    private let commandQueue: MTLCommandQueue
    private let videoPipelineState: MTLRenderPipelineState
    private let cursorPipelineState: MTLRenderPipelineState?
    private var textureCache: CVMetalTextureCache?
    private weak var mtkView: MTKView?
    private var displayLink: CADisplayLink?

    private let lock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private var smoothQueue: [(CVPixelBuffer, Bool, Bool)] = []
    private var videoSize: CGSize = CGSize(width: 1920, height: 1080)
    private var isFullRange: Bool = true
    private var isHdr10: Bool = false
    private var dirty: Bool = false
    private var drawCounter: UInt64 = 0

    // Independent hardware cursor layer state
    private var cursorCache: [UInt32: CursorTextureEntry] = [:]
    private var activeCursorShapeId: UInt32 = 0
    private var cursorNormX: Float = 0.5
    private var cursorNormY: Float = 0.5
    private var cursorVisible: Bool = false

    var zoomScale: Float = 1.0 { didSet { markDirty() } }
    var panOffset: SIMD2<Float> = .zero { didSet { markDirty() } }
    var fillScreen: Bool = false { didSet { markDirty() } }
    var smoothPacing: Bool = false

    private(set) var renderedRectNormalized: CGRect = CGRect(x: 0, y: 0, width: 1, height: 1)

    init?(mtkView: MTKView) {
        guard let dev = MTLCreateSystemDefaultDevice(),
              let queue = dev.makeCommandQueue(),
              let library = dev.makeDefaultLibrary(),
              let vFunc = library.makeFunction(name: "luma_vertex"),
              let fFunc = library.makeFunction(name: "luma_nv12_fragment") else {
            return nil
        }

        self.device = dev
        self.commandQueue = queue
        self.mtkView = mtkView

        // Stage 4: Enable 16-bit Extended Dynamic Range (EDR) on HDR/XDR OLED displays
        // Uses `extendedSRGB` so SDR [0..1] renders identically while HDR10 >1.0 pops into true EDR highlights!
        if UIScreen.main.potentialEDRHeadroom > 1.08,
           let metalLayer = mtkView.layer as? CAMetalLayer {
            mtkView.colorPixelFormat = .rgba16Float
            metalLayer.wantsExtendedDynamicRangeContent = true
            metalLayer.colorspace = CGColorSpace(name: CGColorSpace.extendedSRGB)
        }

        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = vFunc
        desc.fragmentFunction = fFunc
        desc.colorAttachments[0].pixelFormat = mtkView.colorPixelFormat

        do {
            self.videoPipelineState = try dev.makeRenderPipelineState(descriptor: desc)
        } catch {
            return nil
        }

        // Alpha-blended hardware cursor pipeline
        if let cvFunc = library.makeFunction(name: "luma_cursor_vertex"),
           let cfFunc = library.makeFunction(name: "luma_cursor_fragment") {
            let cDesc = MTLRenderPipelineDescriptor()
            cDesc.vertexFunction = cvFunc
            cDesc.fragmentFunction = cfFunc
            if let att = cDesc.colorAttachments[0] {
                att.pixelFormat = mtkView.colorPixelFormat
                att.isBlendingEnabled = true
                att.sourceRGBBlendFactor = .sourceAlpha
                att.destinationRGBBlendFactor = .oneMinusSourceAlpha
                att.rgbBlendOperation = .add
                att.sourceAlphaBlendFactor = .one
                att.destinationAlphaBlendFactor = .oneMinusSourceAlpha
                att.alphaBlendOperation = .add
            }
            self.cursorPipelineState = try? dev.makeRenderPipelineState(descriptor: cDesc)
        } else {
            self.cursorPipelineState = nil
        }

        super.init()
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, dev, nil, &textureCache)

        mtkView.device = dev
        mtkView.framebufferOnly = true
        mtkView.isPaused = true
        mtkView.enableSetNeedsDisplay = false
        mtkView.clearColor = MTLClearColor(red: 0.03, green: 0.04, blue: 0.07, alpha: 1.0)
        mtkView.delegate = self

        // Event-driven ProMotion CADisplayLink (120Hz when dirty, zero draw calls when idle!)
        let link = CADisplayLink(target: self, selector: #selector(onDisplayLinkTick))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        link.add(to: .main, forMode: .common)
        self.displayLink = link
    }

    deinit {
        displayLink?.invalidate()
        displayLink = nil
    }

    func markDirty() {
        lock.lock()
        dirty = true
        lock.unlock()
    }

    func enqueue(_ pixelBuffer: CVPixelBuffer, isFullRange: Bool = true, isHdr10: Bool = false) {
        lock.lock()
        if smoothPacing {
            // Smooth anti-jitter mode (VoidLink style): cap ring queue at 2 frames so jitter is absorbed without adding latency
            if smoothQueue.count >= 2 {
                smoothQueue.removeFirst()
            }
            smoothQueue.append((pixelBuffer, isFullRange, isHdr10))
            if latestPixelBuffer == nil {
                latestPixelBuffer = pixelBuffer
                self.isFullRange = isFullRange
                self.isHdr10 = isHdr10
            }
        } else {
            smoothQueue.removeAll(keepingCapacity: true)
            latestPixelBuffer = pixelBuffer
            self.isFullRange = isFullRange
            self.isHdr10 = isHdr10
        }
        videoSize = CGSize(
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer)
        )
        dirty = true
        lock.unlock()
    }

    func updateCursorShape(shapeId: UInt32, width: Int, height: Int, hotspotX: Int, hotspotY: Int, rgbaData: Data) {
        guard width > 0, height > 0, rgbaData.count >= width * height * 4 else { return }
        let texDesc = MTLTextureDescriptor.texture2DDescriptor(
            pixelFormat: .rgba8Unorm,
            width: width,
            height: height,
            mipmapped: false
        )
        texDesc.usage = [.shaderRead]
        guard let tex = device.makeTexture(descriptor: texDesc) else { return }
        rgbaData.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                tex.replace(
                    region: MTLRegionMake2D(0, 0, width, height),
                    mipmapLevel: 0,
                    withBytes: base,
                    bytesPerRow: width * 4
                )
            }
        }
        let entry = CursorTextureEntry(
            texture: tex,
            width: width,
            height: height,
            hotspotX: hotspotX,
            hotspotY: hotspotY
        )
        lock.lock()
        if cursorCache.count > 48 {
            cursorCache.removeAll(keepingCapacity: true)
        }
        cursorCache[shapeId] = entry
        dirty = true
        lock.unlock()
    }

    func updateCursorPosition(shapeId: UInt32, xNorm: UInt16, yNorm: UInt16) {
        lock.lock()
        activeCursorShapeId = shapeId
        cursorVisible = (shapeId != 0)
        cursorNormX = Float(xNorm) / 65535.0
        cursorNormY = Float(yNorm) / 65535.0
        dirty = true
        lock.unlock()
    }

    @objc private func onDisplayLinkTick() {
        lock.lock()
        if smoothPacing && !smoothQueue.isEmpty {
            let next = smoothQueue.removeFirst()
            latestPixelBuffer = next.0
            isFullRange = next.1
            isHdr10 = next.2
            dirty = true
        }
        let shouldDraw = dirty && latestPixelBuffer != nil
        if shouldDraw { dirty = !smoothQueue.isEmpty }
        lock.unlock()

        if shouldDraw {
            mtkView?.draw()
        }
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        markDirty()
    }

    func draw(in view: MTKView) {
        lock.lock()
        let pb = latestPixelBuffer
        let vSize = videoSize
        let fullRange = isFullRange
        let hdr10 = isHdr10
        let cVis = cursorVisible
        let cEntry = cVis ? cursorCache[activeCursorShapeId] : nil
        let cX = cursorNormX
        let cY = cursorNormY
        lock.unlock()

        guard let pb = pb,
              let cache = textureCache,
              let drawable = view.currentDrawable,
              let rpd = view.currentRenderPassDescriptor else {
            return
        }

        drawCounter += 1
        if drawCounter % 60 == 0 {
            CVMetalTextureCacheFlush(cache, 0)
        }

        let width = CVPixelBufferGetWidth(pb)
        let height = CVPixelBufferGetHeight(pb)
        let pixFmt = CVPixelBufferGetPixelFormatType(pb)
        let is10Bit = (pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
            || pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarFullRange
            || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange)
        let yFormat: MTLPixelFormat = is10Bit ? .r16Unorm : .r8Unorm
        let uvFormat: MTLPixelFormat = is10Bit ? .rg16Unorm : .rg8Unorm

        // Dynamic plane dimensions automatically support BOTH 4:2:0 (w/2 x h/2) AND true 4:4:4 (w x h)!
        let planeCount = CVPixelBufferGetPlaneCount(pb)
        let uvW = planeCount >= 2 ? max(CVPixelBufferGetWidthOfPlane(pb, 1), 1) : max(width / 2, 1)
        let uvH = planeCount >= 2 ? max(CVPixelBufferGetHeightOfPlane(pb, 1), 1) : max(height / 2, 1)

        var yCvTex: CVMetalTexture?
        var uvCvTex: CVMetalTexture?
        let stY = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, yFormat, width, height, 0, &yCvTex
        )
        let stUV = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, uvFormat, uvW, uvH, 1, &uvCvTex
        )
        guard stY == kCVReturnSuccess, stUV == kCVReturnSuccess,
              let yTex = yCvTex.flatMap({ CVMetalTextureGetTexture($0) }),
              let uvTex = uvCvTex.flatMap({ CVMetalTextureGetTexture($0) }) else {
            return
        }

        let viewW = max(Float(view.drawableSize.width), 1)
        let viewH = max(Float(view.drawableSize.height), 1)
        let viewAspect = viewW / viewH
        let videoAspect = Float(vSize.width / max(vSize.height, 1))

        var sx: Float = 1.0
        var sy: Float = 1.0
        if fillScreen {
            if videoAspect > viewAspect {
                sx = videoAspect / viewAspect
            } else {
                sy = viewAspect / videoAspect
            }
        } else {
            if videoAspect > viewAspect {
                sy = viewAspect / videoAspect
            } else {
                sx = videoAspect / viewAspect
            }
        }

        sx *= zoomScale
        sy *= zoomScale

        let rectW = CGFloat(sx)
        let rectH = CGFloat(sy)
        let rectX = CGFloat(0.5 - sx * 0.5 + panOffset.x * 0.5)
        let rectY = CGFloat(0.5 - sy * 0.5 - panOffset.y * 0.5)
        renderedRectNormalized = CGRect(x: rectX, y: rectY, width: rectW, height: rectH)

        var xf = MetalViewTransform(scale: SIMD2<Float>(sx, sy), offset: panOffset)
        var edrHeadroom: Float = 1.0
        if (hdr10 || is10Bit), let metalLayer = view.layer as? CAMetalLayer {
            let potential = Float(view.window?.screen.potentialEDRHeadroom ?? UIScreen.main.potentialEDRHeadroom)
            if potential > 1.08 && view.colorPixelFormat == .rgba16Float {
                metalLayer.wantsExtendedDynamicRangeContent = true
                edrHeadroom = Float(view.window?.screen.currentEDRHeadroom ?? UIScreen.main.currentEDRHeadroom)
            }
        }
        var colorParams = MetalColorParams(
            fullRange: fullRange ? 1 : 0,
            isHdr10: (hdr10 || is10Bit) ? 1 : 0,
            edrHeadroom: edrHeadroom
        )

        guard let cmdBuf = commandQueue.makeCommandBuffer(),
              let enc = cmdBuf.makeRenderCommandEncoder(descriptor: rpd) else {
            return
        }

        // Pass 1: Video Frame
        enc.setRenderPipelineState(videoPipelineState)
        enc.setVertexBytes(&xf, length: MemoryLayout<MetalViewTransform>.stride, index: 0)
        enc.setFragmentTexture(yTex, index: 0)
        enc.setFragmentTexture(uvTex, index: 1)
        enc.setFragmentBytes(&colorParams, length: MemoryLayout<MetalColorParams>.stride, index: 0)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

        // Pass 2: Independent 120Hz Hardware Cursor Overlay
        if let cPipe = cursorPipelineState, let cursor = cEntry {
            let videoLeftNdc = -sx + panOffset.x
            let videoTopNdc = sy + panOffset.y
            let videoSpanX = 2.0 * sx
            let videoSpanY = 2.0 * sy

            let cursorWFrac = Float(cursor.width) / max(Float(vSize.width), 1.0)
            let cursorHFrac = Float(cursor.height) / max(Float(vSize.height), 1.0)
            let hotXFrac = Float(cursor.hotspotX) / max(Float(vSize.width), 1.0)
            let hotYFrac = Float(cursor.hotspotY) / max(Float(vSize.height), 1.0)

            let halfW = cursorWFrac * videoSpanX * 0.5
            let halfH = cursorHFrac * videoSpanY * 0.5
            let centerX = videoLeftNdc + (cX - hotXFrac + cursorWFrac * 0.5) * videoSpanX
            let centerY = videoTopNdc - (cY - hotYFrac + cursorHFrac * 0.5) * videoSpanY

            var cu = MetalCursorUniform(
                centerNdc: SIMD2<Float>(centerX, centerY),
                halfSizeNdc: SIMD2<Float>(halfW, halfH)
            )
            enc.setRenderPipelineState(cPipe)
            enc.setVertexBytes(&cu, length: MemoryLayout<MetalCursorUniform>.stride, index: 0)
            enc.setFragmentTexture(cursor.texture, index: 0)
            enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        }

        enc.endEncoding()
        cmdBuf.present(drawable)
        cmdBuf.commit()
    }
}
