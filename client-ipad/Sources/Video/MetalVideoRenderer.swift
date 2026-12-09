import CoreImage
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
    var chromaFlags: UInt32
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

/// V6 Event-Driven 120Hz ProMotion Metal Video + Adaptive Hardware Cursor Renderer:
/// - `mtkView.isPaused = true` driven by dirty-flag `CADisplayLink` so static desktop = near-zero GPU power.
/// - Supports BT.709 Full-Range SDR, Studio-Range SDR, 10-bit P010 HDR10 (EDR), and True 4:4:4 textures.
/// - Adaptive mobile cursor scaling (`cursorScale`, default 1.65x iPhone / 1.25x iPad) with exact hotspot alignment.
/// - Clamped pan bounds + smooth cursor-edge Auto-Pan when zoomed in (>1.05x).
/// - Lossless remote frame capture (`captureCurrentFrameImage`) with zero HUD overlays.
private final class WeakDisplayLinkProxy: NSObject {
    weak var owner: MetalVideoRenderer?
    init(owner: MetalVideoRenderer) { self.owner = owner }
    @objc func tick() { owner?.onDisplayLinkTick() }
}

final class MetalVideoRenderer: NSObject, MTKViewDelegate {
    private let device: MTLDevice
    private let commandQueue: MTLCommandQueue
    private let videoPipelineState: MTLRenderPipelineState
    private let cursorPipelineState: MTLRenderPipelineState?
    private let ciContext: CIContext
    private var fallbackRGBTexture: MTLTexture?
    private var textureCache: CVMetalTextureCache?
    private weak var mtkView: MTKView?
    private var displayLink: CADisplayLink?

    private let lock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private var videoGeneration: UInt64?
    private var generationReportedAsPresented: UInt64?
    private var pendingSmoothFrame: (CVPixelBuffer, Bool, Bool, CFTimeInterval)?
    private var resetPresentationOnEnqueue = false
    private var presentationRevision: UInt64 = 0

    func awaitNextVideoPresentation() {
        lock.lock()
        resetPresentationOnEnqueue = true
        pendingSmoothFrame = nil
        lock.unlock()
    }
    private var expectedFrameInterval: CFTimeInterval = 1.0 / 60.0
    private var lastEnqueueTime: CFTimeInterval = 0
    private var lastPresentedTime: CFTimeInterval = 0
    private var videoSize: CGSize = CGSize(width: 1920, height: 1080)
    private var isFullRange: Bool = true
    private var isHdr10: Bool = false
    private var dirty: Bool = false
    private var idleLinkTicks: Int = 0
    private var linkPaused: Bool = false
    private var drawCounter: UInt64 = 0

    // Independent hardware cursor layer state
    private var cursorCache: [UInt32: CursorTextureEntry] = [:]
    private var cursorLruOrder: [UInt32] = []
    private var lastValidCursorEntry: CursorTextureEntry?
    private var activeCursorShapeId: UInt32 = 0
    private var cursorNormX: Float = 0.5
    private var cursorNormY: Float = 0.5
    private var cursorVisible: Bool = false
    private var nativeDesktopSize: CGSize = .zero

    // Last computed aspect scale (without zoom) for accurate pan clamping & Auto-Pan
    private var lastBaseScale: SIMD2<Float> = SIMD2<Float>(1.0, 1.0)

    var zoomScale: Float = 1.0 {
        didSet {
            panOffset = clampPanOffset(panOffset, forZoom: zoomScale)
            markDirty()
        }
    }
    var panOffset: SIMD2<Float> = .zero { didSet { markDirty() } }
    private(set) var renderedKeyboardShiftNdcY: Float = 0
    var keyboardShiftNdcY: Float = 0.0 { didSet { markDirty() } }
    var fillScreen: Bool = false { didSet { markDirty() } }
    private var usesSmoothPacing = false
    var smoothPacing: Bool {
        set {
            lock.lock()
            defer { lock.unlock() }
            guard usesSmoothPacing != newValue else { return }
            usesSmoothPacing = newValue
            if !newValue { promotePendingSmoothFrame() }
        }
        get {
            lock.lock()
            defer { lock.unlock() }
            return usesSmoothPacing
        }
    }
    /// UU Mode Rule: `屏幕触控` hides remote Windows cursor (`false`); `鼠标指针` shows it (`true`).
    var showRemoteCursor: Bool = true { didSet { markDirty() } }
    var cursorScale: Float = (UIDevice.current.userInterfaceIdiom == .pad ? 1.25 : 1.65) {
        didSet { markDirty() }
    }

    func updateNativeDesktopSize(_ size: CGSize) {
        guard size.width > 0, size.height > 0 else { return }
        lock.lock()
        nativeDesktopSize = size
        dirty = true
        lock.unlock()
    }

    private(set) var renderedRectNormalized: CGRect = CGRect(x: 0, y: 0, width: 1, height: 1)
    var onFirstPresentedFrame: ((UInt64, CFTimeInterval) -> Void)?

    var currentCursorNormalizedY: Float {
        lock.lock()
        defer { lock.unlock() }
        return cursorNormY
    }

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
        self.ciContext = CIContext(mtlDevice: dev)

        if UIScreen.main.potentialEDRHeadroom > 1.08,
           let metalLayer = mtkView.layer as? CAMetalLayer {
            mtkView.colorPixelFormat = .rgba16Float
            metalLayer.wantsExtendedDynamicRangeContent = false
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

        let proxy = WeakDisplayLinkProxy(owner: self)
        let link = CADisplayLink(target: proxy, selector: #selector(WeakDisplayLinkProxy.tick))
        link.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        link.add(to: .main, forMode: .common)
        self.displayLink = link
    }

    deinit {
        displayLink?.invalidate()
        displayLink = nil
    }

    private func wakeDisplayLinkIfPaused() {
        guard linkPaused else { return }
        linkPaused = false
        idleLinkTicks = 0
        DispatchQueue.main.async { [weak self] in
            self?.displayLink?.isPaused = false
        }
    }

    func markDirty() {
        lock.lock()
        dirty = true
        idleLinkTicks = 0
        wakeDisplayLinkIfPaused()
        lock.unlock()
    }

    func clampPanOffset(_ raw: SIMD2<Float>, forZoom z: Float? = nil) -> SIMD2<Float> {
        let zoom = z ?? zoomScale
        let sx = lastBaseScale.x * zoom
        let sy = lastBaseScale.y * zoom
        let maxX = max(0.0, sx - 1.0)
        let maxY = max(0.0, sy - 1.0)
        return SIMD2<Float>(
            max(-maxX, min(maxX, raw.x)),
            max(-maxY, min(maxY, raw.y))
        )
    }

    func resetZoomAndPan() {
        zoomScale = 1.0
        panOffset = .zero
        markDirty()
    }

    /// Lossless snapshot of the latest decoded remote desktop frame (no HUD / floating ball).
    func captureCurrentFrameImage() -> UIImage? {
        lock.lock()
        let pb = latestPixelBuffer
        lock.unlock()
        guard let pixelBuffer = pb else { return nil }
        let ciImage = CIImage(cvPixelBuffer: pixelBuffer)
        guard let cgImage = ciContext.createCGImage(ciImage, from: ciImage.extent) else {
            return nil
        }
        return UIImage(cgImage: cgImage)
    }

    func enqueue(_ pixelBuffer: CVPixelBuffer, isFullRange: Bool, isHdr10: Bool, connectionGeneration: UInt64) {
        let now = CACurrentMediaTime()
        lock.lock()
        if let previous = videoGeneration, connectionGeneration < previous {
            lock.unlock()
            return
        }
        if resetPresentationOnEnqueue {
            resetPresentationOnEnqueue = false
            presentationRevision &+= 1
            generationReportedAsPresented = nil
            pendingSmoothFrame = nil
            lastEnqueueTime = 0
            lastPresentedTime = 0
        }
        if videoGeneration != connectionGeneration {
            videoGeneration = connectionGeneration
            latestPixelBuffer = nil
            pendingSmoothFrame = nil
            lastEnqueueTime = 0
            lastPresentedTime = 0
        }
        if lastEnqueueTime > 0 {
            let dt = now - lastEnqueueTime
            if dt >= (1.0 / 150.0) && dt <= (1.0 / 15.0) {
                expectedFrameInterval = expectedFrameInterval * 0.85 + dt * 0.15
            }
        }
        lastEnqueueTime = now
        if usesSmoothPacing && latestPixelBuffer != nil && generationReportedAsPresented == connectionGeneration {
            pendingSmoothFrame = (pixelBuffer, isFullRange, isHdr10, now)
        } else {
            pendingSmoothFrame = nil
            latestPixelBuffer = pixelBuffer
            self.isFullRange = isFullRange
            self.isHdr10 = isHdr10
        }
        if let buffer = latestPixelBuffer {
            videoSize = CGSize(width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer))
        }
        if pendingSmoothFrame == nil { dirty = true }
        idleLinkTicks = 0
        wakeDisplayLinkIfPaused()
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
        cursorLruOrder.removeAll { $0 == shapeId }
        cursorLruOrder.append(shapeId)
        cursorCache[shapeId] = entry
        if cursorLruOrder.count > 64 {
            cursorCache.removeValue(forKey: cursorLruOrder.removeFirst())
        }
        if shapeId == activeCursorShapeId || lastValidCursorEntry == nil {
            lastValidCursorEntry = entry
        }
        dirty = true
        idleLinkTicks = 0
        wakeDisplayLinkIfPaused()
        lock.unlock()
    }

    func updateCursorPosition(shapeId: UInt32, xNorm: UInt16, yNorm: UInt16) {
        let nx = Float(xNorm) / 65535.0
        let ny = Float(yNorm) / 65535.0

        lock.lock()
        if activeCursorShapeId != shapeId, cursorCache[shapeId] != nil {
            cursorLruOrder.removeAll { $0 == shapeId }
            cursorLruOrder.append(shapeId)
        }
        activeCursorShapeId = shapeId
        cursorVisible = (shapeId != 0)
        cursorNormX = nx
        cursorNormY = ny
        dirty = true
        idleLinkTicks = 0
        wakeDisplayLinkIfPaused()
        lock.unlock()

        // Smooth edge Auto-Pan when user is zoomed into a corner of a 2K/4K desktop
        if zoomScale > 1.05 {
            DispatchQueue.main.async { [weak self] in
                self?.autoPanTowardCursor(nx: nx, ny: ny)
            }
        }
    }

    private func autoPanTowardCursor(nx: Float, ny: Float) {
        guard zoomScale > 1.05 else { return }
        let sx = lastBaseScale.x * zoomScale
        let sy = lastBaseScale.y * zoomScale
        var offset = panOffset
        let cursorNdcX = -sx + offset.x + nx * (2.0 * sx)
        let cursorNdcY = sy + offset.y + keyboardShiftNdcY - ny * (2.0 * sy)
        let edge: Float = 0.76 // outer 12% zone
        var changed = false

        if cursorNdcX > edge {
            offset.x -= (cursorNdcX - edge) * 0.45
            changed = true
        } else if cursorNdcX < -edge {
            offset.x += (-edge - cursorNdcX) * 0.45
            changed = true
        }
        if cursorNdcY > edge {
            offset.y -= (cursorNdcY - edge) * 0.45
            changed = true
        } else if cursorNdcY < -edge {
            offset.y += (-edge - cursorNdcY) * 0.45
            changed = true
        }
        if changed {
            panOffset = clampPanOffset(offset)
        }
    }

    // Call with lock held.
    private func promotePendingSmoothFrame() {
        guard let (buffer, fullRange, hdr10, _) = pendingSmoothFrame else { return }
        pendingSmoothFrame = nil
        latestPixelBuffer = buffer
        isFullRange = fullRange
        isHdr10 = hdr10
        videoSize = CGSize(width: CVPixelBufferGetWidth(buffer), height: CVPixelBufferGetHeight(buffer))
        dirty = true
    }

    @objc fileprivate func onDisplayLinkTick() {
        let now = CACurrentMediaTime()
        lock.lock()
        if usesSmoothPacing, let next = pendingSmoothFrame {
            let frameDue = now - lastPresentedTime >= expectedFrameInterval * 0.65
                || now - next.3 >= expectedFrameInterval
            if frameDue {
                promotePendingSmoothFrame()
                lastPresentedTime = now
            }
        }
        let shouldDraw = dirty && latestPixelBuffer != nil
        if shouldDraw {
            dirty = false
            idleLinkTicks = 0
        } else {
            idleLinkTicks += 1
            if idleLinkTicks > 120 && !linkPaused {
                linkPaused = true
                lock.unlock()
                displayLink?.isPaused = true
                return
            }
        }
        lock.unlock()

        if shouldDraw {
            mtkView?.draw()
        }
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {
        markDirty()
    }

    private func convertedVideoTexture(_ pixelBuffer: CVPixelBuffer, commandBuffer: MTLCommandBuffer) -> MTLTexture? {
        let width = CVPixelBufferGetWidth(pixelBuffer)
        let height = CVPixelBufferGetHeight(pixelBuffer)
        if fallbackRGBTexture?.width != width || fallbackRGBTexture?.height != height {
            let descriptor = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: .rgba8Unorm, width: width, height: height, mipmapped: false
            )
            descriptor.usage = [.shaderRead, .shaderWrite, .renderTarget]
            descriptor.storageMode = .private
            fallbackRGBTexture = device.makeTexture(descriptor: descriptor)
        }
        guard let texture = fallbackRGBTexture, let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) else { return nil }
        let image = CIImage(cvPixelBuffer: pixelBuffer)
        ciContext.render(image, to: texture, commandBuffer: commandBuffer, bounds: image.extent, colorSpace: colorSpace)
        return texture
    }

    func draw(in view: MTKView) {
        lock.lock()
        let pb = latestPixelBuffer
        let vSize = videoSize
        let fullRange = isFullRange
        let hdr10 = isHdr10
        let revision = presentationRevision
        let pendingPresentation = resetPresentationOnEnqueue || videoGeneration == generationReportedAsPresented ? nil : videoGeneration
        let cVis = cursorVisible && showRemoteCursor
        let cEntry: CursorTextureEntry?
        if cVis {
            if let exact = cursorCache[activeCursorShapeId] {
                lastValidCursorEntry = exact
                cEntry = exact
            } else {
                // Hold last valid cursor texture for 1-3 frames while ARQ delivers new CursorShape (zero flicker)
                cEntry = lastValidCursorEntry
            }
        } else {
            cEntry = nil
        }
        let cNativeSize = (nativeDesktopSize.width > 0 && nativeDesktopSize.height > 0) ? nativeDesktopSize : vSize
        let cX = cursorNormX
        let cY = cursorNormY
        lock.unlock()

        guard let pb = pb,
              let cache = textureCache,
              let drawable = view.currentDrawable,
              let rpd = view.currentRenderPassDescriptor,
              let cmdBuf = commandQueue.makeCommandBuffer() else {
            return
        }

        drawCounter += 1
        if drawCounter % 60 == 0 {
            CVMetalTextureCacheFlush(cache, 0)
        }

        let pixFmt = CVPixelBufferGetPixelFormatType(pb)
        let is10Bit = (pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
            || pixFmt == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
            || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarFullRange
            || pixFmt == kCVPixelFormatType_444YpCbCr10BiPlanarVideoRange)
        let yFormat: MTLPixelFormat = is10Bit ? .r16Unorm : .r8Unorm
        let planeCount = CVPixelBufferGetPlaneCount(pb)
        let planar = planeCount == 3
        let uvFormat: MTLPixelFormat = planar ? yFormat : (is10Bit ? .rg16Unorm : .rg8Unorm)

        func makeTexture(plane: Int, format: MTLPixelFormat) -> CVMetalTexture? {
            var texture: CVMetalTexture?
            let status = CVMetalTextureCacheCreateTextureFromImage(
                kCFAllocatorDefault, cache, pb, nil, format,
                CVPixelBufferGetWidthOfPlane(pb, plane), CVPixelBufferGetHeightOfPlane(pb, plane),
                plane, &texture
            )
            return status == kCVReturnSuccess ? texture : nil
        }

        let videoTextures: (y: MTLTexture, uv: MTLTexture, cr: MTLTexture)
        let useRGB: Bool
        if (planeCount == 2 || planar),
           let yCvTex = makeTexture(plane: 0, format: yFormat),
           let uvCvTex = makeTexture(plane: 1, format: uvFormat),
           let crCvTex = planar ? makeTexture(plane: 2, format: yFormat) : yCvTex,
           let yTex = CVMetalTextureGetTexture(yCvTex),
           let uvTex = CVMetalTextureGetTexture(uvCvTex),
           let crTex = CVMetalTextureGetTexture(crCvTex) {
            videoTextures = (yTex, uvTex, crTex)
            useRGB = false
            // The wrappers own the IOSurface-backed textures until the GPU is done.
            cmdBuf.addCompletedHandler { _ in withExtendedLifetime((yCvTex, uvCvTex, crCvTex)) {} }
        } else {
            guard let rgb = convertedVideoTexture(pb, commandBuffer: cmdBuf) else { return }
            videoTextures = (rgb, rgb, rgb)
            useRGB = true
        }

        let viewW = max(Float(view.drawableSize.width), 1)
        let viewH = max(Float(view.drawableSize.height), 1)
        let viewAspect = viewW / viewH
        let videoAspect = Float(vSize.width / max(vSize.height, 1))

        var baseSx: Float = 1.0
        var baseSy: Float = 1.0
        if fillScreen {
            if videoAspect > viewAspect {
                baseSx = videoAspect / viewAspect
            } else {
                baseSy = viewAspect / videoAspect
            }
        } else {
            if videoAspect > viewAspect {
                baseSy = viewAspect / videoAspect
            } else {
                baseSx = videoAspect / viewAspect
            }
        }
        lastBaseScale = SIMD2<Float>(baseSx, baseSy)

        let sx = baseSx * zoomScale
        let sy = baseSy * zoomScale
        let clampedPan = clampPanOffset(panOffset, forZoom: zoomScale)
        let finalOffset = SIMD2<Float>(clampedPan.x, clampedPan.y + keyboardShiftNdcY)

        let rectW = CGFloat(sx)
        let rectH = CGFloat(sy)
        let rectX = CGFloat(0.5 - sx * 0.5 + finalOffset.x * 0.5)
        let rectY = CGFloat(0.5 - sy * 0.5 - finalOffset.y * 0.5)
        renderedKeyboardShiftNdcY = keyboardShiftNdcY
        renderedRectNormalized = CGRect(x: rectX, y: rectY, width: rectW, height: rectH)

        var xf = MetalViewTransform(scale: SIMD2<Float>(sx, sy), offset: finalOffset)
        var edrHeadroom: Float = 1.0
        if let metalLayer = view.layer as? CAMetalLayer {
            let screen = view.window?.screen ?? UIScreen.main
            let enableEDR = hdr10 && !useRGB && screen.potentialEDRHeadroom > 1.08 && view.colorPixelFormat == .rgba16Float
            if metalLayer.wantsExtendedDynamicRangeContent != enableEDR {
                metalLayer.wantsExtendedDynamicRangeContent = enableEDR
            }
            if enableEDR { edrHeadroom = Float(screen.currentEDRHeadroom) }
        }
        var colorParams = MetalColorParams(
            fullRange: fullRange ? 1 : 0,
            isHdr10: hdr10 ? 1 : 0,
            edrHeadroom: edrHeadroom,
            chromaFlags: (is10Bit ? 1 : 0) | (planar ? 2 : 0) | (useRGB ? 4 : 0)
        )

        guard let enc = cmdBuf.makeRenderCommandEncoder(descriptor: rpd) else {
            return
        }

        // Pass 1: Video Frame
        enc.setRenderPipelineState(videoPipelineState)
        enc.setVertexBytes(&xf, length: MemoryLayout<MetalViewTransform>.stride, index: 0)
        enc.setFragmentTexture(videoTextures.y, index: 0)
        enc.setFragmentTexture(videoTextures.uv, index: 1)
        enc.setFragmentTexture(videoTextures.cr, index: 2)
        enc.setFragmentBytes(&colorParams, length: MemoryLayout<MetalColorParams>.stride, index: 0)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)

        // Pass 2: Independent 120Hz Hardware Cursor Overlay (exact native-monitor scale & hotspot alignment)
        if let cPipe = cursorPipelineState, let cursor = cEntry {
            let videoLeftNdc = -sx + finalOffset.x
            let videoTopNdc = sy + finalOffset.y
            let videoSpanX = 2.0 * sx
            let videoSpanY = 2.0 * sy

            let denomW = max(Float(cNativeSize.width), 1.0)
            let denomH = max(Float(cNativeSize.height), 1.0)
            let cScale = max(0.8, min(2.4, cursorScale))
            let cursorWFrac = (Float(cursor.width) * cScale) / denomW
            let cursorHFrac = (Float(cursor.height) * cScale) / denomH
            let hotXFrac = (Float(cursor.hotspotX) * cScale) / denomW
            let hotYFrac = (Float(cursor.hotspotY) * cScale) / denomH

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
        if let generation = pendingPresentation, let presentationHandler = onFirstPresentedFrame {
            #if !targetEnvironment(simulator)
            drawable.addPresentedHandler { [weak self] presented in
                guard let self = self, presented.presentedTime > 0 else { return }
                self.lock.lock()
                let shouldReport = self.presentationRevision == revision && !self.resetPresentationOnEnqueue && self.videoGeneration == generation && self.generationReportedAsPresented != generation
                if shouldReport { self.generationReportedAsPresented = generation }
                self.lock.unlock()
                if shouldReport { presentationHandler(generation, presented.presentedTime) }
            }
            #else
            cmdBuf.addCompletedHandler { [weak self] _ in
                guard let self = self else { return }
                let now = CACurrentMediaTime()
                self.lock.lock()
                let shouldReport = self.presentationRevision == revision && !self.resetPresentationOnEnqueue && self.videoGeneration == generation && self.generationReportedAsPresented != generation
                if shouldReport { self.generationReportedAsPresented = generation }
                self.lock.unlock()
                if shouldReport { presentationHandler(generation, now) }
            }
            #endif
        }
        cmdBuf.present(drawable)
        cmdBuf.commit()
    }
}
