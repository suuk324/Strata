package com.strata.remote

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Matrix
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.viewinterop.AndroidView

/**
 * Hardware-accelerated zoomable/pannable video renderer backed by [TextureView].
 * Uses GPU `setTransform(Matrix)` so pinch-zoom, PiP resize, rounded clipping, and
 * `getBitmap()` lossless capture all align with `renderedVideoRect` without black-frame punch-holes.
 */
class StreamTextureView(context: Context) : TextureView(context), TextureView.SurfaceTextureListener {
    private val transformMatrix = Matrix()
    private var activeSurface: Surface? = null

    private var videoW: Int = 1920
    private var videoH: Int = 1080
    private var scaleMode: AspectScaleMode = AspectScaleMode.FIT
    private var zoomScale: Float = 1f
    private var panOffsetX: Float = 0f
    private var panOffsetY: Float = 0f

    val renderedVideoRect = RectF(0f, 0f, 1f, 1f)
    val renderedVideoRectNormalized = RectF(0f, 0f, 1f, 1f)

    var onSurfaceReady: ((Surface) -> Unit)? = null
    var onSurfaceDestroyed: (() -> Unit)? = null
    var onViewportChanged: ((RectF) -> Unit)? = null

    init {
        isOpaque = true
        surfaceTextureListener = this
    }

    fun applyViewportTransform(
        videoWidth: Int,
        videoHeight: Int,
        aspectMode: AspectScaleMode,
        zoom: Float,
        panX: Float,
        panY: Float,
    ) {
        if (videoWidth > 0) videoW = videoWidth
        if (videoHeight > 0) videoH = videoHeight
        scaleMode = aspectMode
        zoomScale = zoom.coerceIn(1f, 5f)
        panOffsetX = panX
        panOffsetY = panY
        recomputeTransform()
    }

    fun captureNativeBitmap(): Bitmap? {
        if (!isAvailable) return null
        val w = videoW.coerceAtLeast(0)
        val h = videoH.coerceAtLeast(0)
        return runCatching {
            if (w > 0 && h > 0) getBitmap(w, h) else getBitmap()
        }.getOrNull()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        recomputeTransform()
    }

    private fun recomputeTransform() {
        val vw = width.toFloat()
        val vh = height.toFloat()
        if (vw <= 0f || vh <= 0f) return

        RenderedVideoViewport.computeTextureTransformMatrix(
            viewW = vw,
            viewH = vh,
            videoW = videoW,
            videoH = videoH,
            mode = scaleMode,
            zoom = zoomScale,
            panX = panOffsetX,
            panY = panOffsetY,
            outMatrix = transformMatrix,
        )
        setTransform(transformMatrix)

        val px = RenderedVideoViewport.computeRenderedRect(
            viewW = vw,
            viewH = vh,
            videoW = videoW,
            videoH = videoH,
            mode = scaleMode,
            zoom = zoomScale,
            panX = panOffsetX,
            panY = panOffsetY,
        )
        renderedVideoRect.set(px[0], px[1], px[2], px[3])
        renderedVideoRectNormalized.set(px[0] / vw, px[1] / vh, px[2] / vw, px[3] / vh)
        onViewportChanged?.invoke(RectF(renderedVideoRect))
    }

    override fun onSurfaceTextureAvailable(surfaceTexture: SurfaceTexture, width: Int, height: Int) {
        activeSurface?.release()
        val surface = Surface(surfaceTexture)
        activeSurface = surface
        recomputeTransform()
        onSurfaceReady?.invoke(surface)
    }

    override fun onSurfaceTextureSizeChanged(surfaceTexture: SurfaceTexture, width: Int, height: Int) {
        recomputeTransform()
    }

    override fun onSurfaceTextureDestroyed(surfaceTexture: SurfaceTexture): Boolean {
        onSurfaceDestroyed?.invoke()
        activeSurface?.release()
        activeSurface = null
        return true
    }

    override fun onSurfaceTextureUpdated(surfaceTexture: SurfaceTexture) = Unit
}

@SuppressLint("ViewConstructor")
class StreamPeripheralInputView(
    context: Context,
    var controller: TouchAndPeripheralController,
) : View(context) {
    var extraExclusionRects: List<Rect> = emptyList()
        set(value) {
            field = value
            controller.updateSystemGestureExclusion(this, value)
        }

    init {
        isFocusable = true
        isFocusableInTouchMode = true
    }

    override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
        super.onLayout(changed, left, top, right, bottom)
        controller.updateSystemGestureExclusion(this, extraExclusionRects)
    }

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (!hasFocus()) requestFocus()
        return controller.onTouchOrMouseEvent(event) || super.onTouchEvent(event)
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        return controller.onGenericMotion(event) || super.onGenericMotionEvent(event)
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        return controller.onCapturedPointer(event)
    }

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean {
        if (controller.onKeyEvent(event)) return true
        return super.onKeyDown(keyCode, event)
    }

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean {
        if (controller.onKeyEvent(event)) return true
        return super.onKeyUp(keyCode, event)
    }
}

@SuppressLint("ViewConstructor")
class StreamVideoContainer(
    context: Context,
    private val manager: StrataSessionManager,
) : FrameLayout(context) {
    val textureView = StreamTextureView(context)
    val inputView = StreamPeripheralInputView(context, manager.touchController)

    init {
        val lp = LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT)
        addView(textureView, lp)

        val cursor = manager.cursorView
        (cursor.parent as? ViewGroup)?.removeView(cursor)
        addView(cursor, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))

        addView(inputView, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))

        textureView.onSurfaceReady = { surface ->
            manager.attachVideoTextureView(textureView)
            manager.attachVideoSurface(surface)
            syncRenderState()
        }
        textureView.onSurfaceDestroyed = {
            manager.attachVideoTextureView(null)
            manager.detachVideoSurface()
        }
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        if (w > 0 && h > 0) {
            manager.touchController.viewWidth = w.toFloat()
            manager.touchController.viewHeight = h.toFloat()
            syncRenderState()
        }
    }

    fun syncRenderState() {
        val snap = manager.session.value
        val s = manager.settings.value
        textureView.applyViewportTransform(
            videoWidth = snap.videoWidth,
            videoHeight = snap.videoHeight,
            aspectMode = s.aspectMode,
            zoom = manager.touchController.zoom,
            panX = manager.touchController.panX,
            panY = manager.touchController.panY,
        )
        manager.updateCursorTransform()
        manager.touchController.attachPointerCaptureIfNeeded(inputView)
    }

    fun releaseCursorView() {
        (manager.cursorView.parent as? ViewGroup)?.removeView(manager.cursorView)
    }
}

@Composable
fun StreamVideoCanvas(
    manager: StrataSessionManager,
    modifier: Modifier = Modifier,
) {
    val snap by manager.session.collectAsState()
    val settings by manager.settings.collectAsState()
    val zoomTransform by manager.videoTransform.collectAsState()

    var containerRef: StreamVideoContainer? = null

    DisposableEffect(manager) {
        onDispose {
            manager.attachVideoTextureView(null)
            containerRef?.releaseCursorView()
        }
    }

    AndroidView(
        modifier = modifier,
        factory = { ctx ->
            StreamVideoContainer(ctx, manager).also {
                containerRef = it
            }
        },
        update = { container ->
            containerRef = container
            container.textureView.applyViewportTransform(
                videoWidth = snap.videoWidth,
                videoHeight = snap.videoHeight,
                aspectMode = settings.aspectMode,
                zoom = zoomTransform.first,
                panX = zoomTransform.second,
                panY = zoomTransform.third,
            )
            container.inputView.controller = manager.touchController
            manager.touchController.attachPointerCaptureIfNeeded(container.inputView)
        },
    )
}
