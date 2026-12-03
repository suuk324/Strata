import CoreVideo
import Foundation
import Metal
import MetalKit

struct MetalViewTransform {
    var scale: SIMD2<Float>
    var offset: SIMD2<Float>
}

final class MetalVideoRenderer: NSObject, MTKViewDelegate {
    private let device: MTLDevice
    private let commandQueue: MTLCommandQueue
    private let pipelineState: MTLRenderPipelineState
    private var textureCache: CVMetalTextureCache?

    private let lock = NSLock()
    private var latestPixelBuffer: CVPixelBuffer?
    private var videoSize: CGSize = CGSize(width: 1920, height: 1080)

    var zoomScale: Float = 1.0
    var panOffset: SIMD2<Float> = .zero
    var fillScreen: Bool = false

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

        let desc = MTLRenderPipelineDescriptor()
        desc.vertexFunction = vFunc
        desc.fragmentFunction = fFunc
        desc.colorAttachments[0].pixelFormat = mtkView.colorPixelFormat

        do {
            self.pipelineState = try dev.makeRenderPipelineState(descriptor: desc)
        } catch {
            return nil
        }

        super.init()
        CVMetalTextureCacheCreate(kCFAllocatorDefault, nil, dev, nil, &textureCache)

        mtkView.device = dev
        mtkView.framebufferOnly = true
        mtkView.preferredFramesPerSecond = 120
        mtkView.isPaused = false
        mtkView.enableSetNeedsDisplay = false
        mtkView.clearColor = MTLClearColor(red: 0.03, green: 0.04, blue: 0.07, alpha: 1.0)
        mtkView.delegate = self
    }

    func enqueue(_ pixelBuffer: CVPixelBuffer) {
        lock.lock()
        latestPixelBuffer = pixelBuffer
        videoSize = CGSize(
            width: CVPixelBufferGetWidth(pixelBuffer),
            height: CVPixelBufferGetHeight(pixelBuffer)
        )
        lock.unlock()
    }

    func mtkView(_ view: MTKView, drawableSizeWillChange size: CGSize) {}

    func draw(in view: MTKView) {
        lock.lock()
        let pb = latestPixelBuffer
        let vSize = videoSize
        lock.unlock()

        guard let pb = pb,
              let cache = textureCache,
              let drawable = view.currentDrawable,
              let rpd = view.currentRenderPassDescriptor else {
            return
        }

        let width = CVPixelBufferGetWidth(pb)
        let height = CVPixelBufferGetHeight(pb)
        var yCvTex: CVMetalTexture?
        var uvCvTex: CVMetalTexture?

        let stY = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, .r8Unorm, width, height, 0, &yCvTex
        )
        let stUV = CVMetalTextureCacheCreateTextureFromImage(
            kCFAllocatorDefault, cache, pb, nil, .rg8Unorm, width / 2, height / 2, 1, &uvCvTex
        )
        guard stY == kCVReturnSuccess, stUV == kCVReturnSuccess,
              let yTex = yCvTex.flatMap({ CVMetalTextureGetTexture($0) }),
              let uvTex = uvCvTex.flatMap({ CVMetalTextureGetTexture($0) }) else {
            return
        }

        // Aspect fit / fill calculation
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

        // Store normalized video rect inside the view for accurate Direct Touch coordinate mapping
        let rectW = CGFloat(sx)
        let rectH = CGFloat(sy)
        let rectX = CGFloat(0.5 - sx * 0.5 + panOffset.x * 0.5)
        let rectY = CGFloat(0.5 - sy * 0.5 - panOffset.y * 0.5)
        renderedRectNormalized = CGRect(x: rectX, y: rectY, width: rectW, height: rectH)

        var xf = MetalViewTransform(scale: SIMD2<Float>(sx, sy), offset: panOffset)

        guard let cmdBuf = commandQueue.makeCommandBuffer(),
              let enc = cmdBuf.makeRenderCommandEncoder(descriptor: rpd) else {
            return
        }
        enc.setRenderPipelineState(pipelineState)
        enc.setVertexBytes(&xf, length: MemoryLayout<MetalViewTransform>.stride, index: 0)
        enc.setFragmentTexture(yTex, index: 0)
        enc.setFragmentTexture(uvTex, index: 1)
        enc.drawPrimitives(type: .triangleStrip, vertexStart: 0, vertexCount: 4)
        enc.endEncoding()
        cmdBuf.present(drawable)
        cmdBuf.commit()
    }
}
