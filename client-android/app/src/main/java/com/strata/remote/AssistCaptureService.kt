package com.strata.remote

import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.content.res.Configuration
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.view.Surface
import android.view.WindowManager
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet4Address
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.max
import kotlin.math.min

class AssistCaptureService : Service() {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var thread: HandlerThread
    private lateinit var worker: Handler
    private val controls = AssistControlPermission()
    private val captureGeometry = AtomicLong(0)
    private val closing = AtomicBoolean(false)
    private var opened = false
    private var projection: MediaProjection? = null
    private var virtualDisplay: VirtualDisplay? = null
    private var encoder: MediaCodec? = null
    private var surface: Surface? = null
    private var frameId = 1
    private var width = 720
    private var height = 1280
    private var displayAligned = false
    private var config = ByteArray(0)
    private val codecInfo = MediaCodec.BufferInfo()
    private val screenOff = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF && state.running) requestStop(screenLockedMessage)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (Build.VERSION.SDK_INT >= 34 || !state.running) return
        worker.post {
            if (opened && !closing.get()) {
                val bounds = getSystemService(WindowManager::class.java)?.maximumWindowMetrics?.bounds ?: return@post
                safely { updateCaptureSize(bounds.width(), bounds.height(), false) }
            }
        }
    }

    override fun onCreate() {
        super.onCreate()
        thread = HandlerThread("strata-assist").apply { start() }
        worker = Handler(thread.looper)
        registerReceiver(screenOff, IntentFilter(Intent.ACTION_SCREEN_OFF))
        instance = this
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == stopAction) {
            requestStop("已停止屏幕协助")
            return START_NOT_STICKY
        }
        if (intent == null || state.running) return START_NOT_STICKY
        val result = intent.getIntExtra("capture_code", 0)
        @Suppress("DEPRECATION")
        val token = intent.getParcelableExtra<Intent>("capture_grant")
        if (token == null) { stopSelf(); return START_NOT_STICKY }
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(410, notification(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
        } else {
            startForeground(410, notification())
        }
        state = AssistView(running = true, message = "正在开启局域网分享")
        worker.post {
            safely {
                if (!canAssistDisplay()) {
                    requestStop(screenLockedMessage)
                    return@safely
                }
                val manager = getSystemService(MediaProjectionManager::class.java) ?: error("系统没有屏幕共享服务")
                val capture = manager.getMediaProjection(result, token) ?: error("没有获得屏幕共享许可")
                projection = capture
                capture.registerCallback(object : MediaProjection.Callback() {
                    override fun onStop() { requestStop("系统已停止屏幕共享") }
                    override fun onCapturedContentResize(capturedWidth: Int, capturedHeight: Int) {
                        safely { updateCaptureSize(capturedWidth, capturedHeight) }
                    }
                }, worker)
                val bounds = getSystemService(WindowManager::class.java)?.maximumWindowMetrics?.bounds
                    ?: error("无法读取本机画面尺寸")
                val local = lanAddress()
                val invitation = JSONObject(command("open", "name" to "Strata 安卓", "bind" to "$local:0"))
                opened = true
                // Screen content and touch coordinates are known to align on pre-34 devices.
                // Newer Android reports the actual captured content bounds.
                displayAligned = Build.VERSION.SDK_INT < 34
                updateCaptureSize(bounds.width(), bounds.height(), false)
                state = AssistView(
                    running = true, message = "在主控端输入下方资料，等候本机确认",
                    address = "$local:${invitation.getInt("port")}",
                    pin = invitation.getString("pin"), fingerprint = invitation.getString("fingerprint"),
                )
                worker.post(loop)
            }
        }
        return START_NOT_STICKY
    }

    private val loop = object : Runnable {
        override fun run() {
            if (closing.get()) return
            safely {
                val events = JSONArray(command("poll"))
                for (index in 0 until events.length()) {
                    val event = events.getJSONObject(index)
                    when (event.getString("type")) {
                        "request" -> state = state.copy(
                            requestId = event.getLong("session_id"),
                            helper = event.getString("name"),
                            message = "协助人员请求观看屏幕",
                        )
                        "request_ended" -> if (state.requestId == event.getLong("session_id")) {
                            state = state.copy(requestId = null, helper = "", message = "这次观看请求已失效")
                        }
                        "started" -> {
                            if (encoder == null) createEncoder()
                            state = state.copy(message = "正在共享屏幕", sharing = true, inputPossible = displayAligned)
                            keyframe()
                        }
                        "keyframe" -> keyframe()
                        "input" -> if (displayAligned) {
                            val grant = controls.granted() ?: continue
                            val scope = AssistStrokeBuffer.Scope(grant, captureGeometry.get())
                            val batch = event.getJSONArray("events")
                            main.post {
                                if (closing.get()) return@post
                                if (!canAssistDisplay()) {
                                    requestStop(screenLockedMessage)
                                    return@post
                                }
                                AssistGestureService.active?.consume(batch, scope) {
                                    controls.allows(scope.grant) && !closing.get() && captureGeometry.get() == scope.geometry
                                }
                            }
                        }
                        "ended" -> requestStop("协助人员已断开")
                    }
                }
                if (controls.granted() != null && AssistGestureService.active == null) setControl(false)
                drain()
            }
            if (!closing.get()) worker.postDelayed(this, 12)
        }
    }

    private fun updateCaptureSize(contentWidth: Int, contentHeight: Int, checkAlignment: Boolean = true) {
        if (contentWidth <= 0 || contentHeight <= 0) return
        if (checkAlignment) {
            val real = getSystemService(WindowManager::class.java)?.maximumWindowMetrics?.bounds
            displayAligned = real?.width() == contentWidth && real?.height() == contentHeight
            if (!displayAligned && controls.granted() != null) setControl(false)
        }
        val scale = min(1f, 1280f / max(contentWidth, contentHeight))
        val nextWidth = ((contentWidth * scale).toInt() / 2 * 2).coerceAtLeast(48)
        val nextHeight = ((contentHeight * scale).toInt() / 2 * 2).coerceAtLeast(48)
        val geometryChanged = nextWidth != width || nextHeight != height
        if (geometryChanged) {
            val oldGeometry = captureGeometry.getAndIncrement()
            cancelGesture(controls.granted(), oldGeometry)
        }
        if (geometryChanged || encoder == null) {
            width = nextWidth
            height = nextHeight
            if (opened) command("format", "width" to width, "height" to height)
            if (encoder != null) createEncoder()
        }
        if (state.sharing) state = state.copy(inputPossible = displayAligned)
    }

    private fun createEncoder() {
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, 3_000_000)
            setInteger(MediaFormat.KEY_FRAME_RATE, 30)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
        }
        val newEncoder = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_VIDEO_AVC)
        var newSurface: Surface? = null
        try {
            newEncoder.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            newSurface = newEncoder.createInputSurface()
            newEncoder.start()
            val dpi = resources.displayMetrics.densityDpi
            val display = virtualDisplay
            if (display == null) {
                virtualDisplay = projection?.createVirtualDisplay(
                    "Strata Assist", width, height, dpi, DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR,
                    newSurface, null, worker,
                ) ?: error("系统未建立共享画面")
            } else {
                display.resize(width, height, dpi)
                display.surface = newSurface
            }
        } catch (error: Exception) {
            newSurface?.release()
            newEncoder.release()
            throw error
        }
        encoder?.release()
        surface?.release()
        encoder = newEncoder
        surface = newSurface
        config = ByteArray(0)
    }

    private fun drain() {
        val current = encoder ?: return
        repeat(12) {
            if (closing.get()) return
            val slot = current.dequeueOutputBuffer(codecInfo, 0)
            if (slot == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                val format = current.outputFormat
                config = listOf("csd-0", "csd-1").mapNotNull { key ->
                    format.getByteBuffer(key)?.let { buffer -> ByteArray(buffer.remaining()).also { buffer.get(it) } }
                }.fold(ByteArray(0)) { previous, part -> previous + part }
            } else if (slot < 0) {
                return
            } else {
                try {
                    val output = current.getOutputBuffer(slot) ?: return@repeat
                    output.position(codecInfo.offset)
                    output.limit(codecInfo.offset + codecInfo.size)
                    val data = ByteArray(codecInfo.size).also { output.get(it) }
                    if (codecInfo.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0) {
                        config = data
                    } else if (data.isNotEmpty() && !closing.get()) {
                        val key = codecInfo.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0
                        val packet = if (key && avcParameterSets(data) == null) config + data else data
                        NativeAssist.frame(packet, frameId++, codecInfo.presentationTimeUs.coerceAtLeast(0), key)
                    }
                } finally {
                    current.releaseOutputBuffer(slot, false)
                }
            }
        }
    }

    private fun keyframe() {
        encoder?.setParameters(Bundle().apply { putInt(MediaCodec.PARAMETER_KEY_REQUEST_SYNC_FRAME, 0) })
    }

    private fun lanAddress(): String {
        val network = getSystemService(ConnectivityManager::class.java) ?: error("无法读取局域网")
        val active = network.activeNetwork ?: error("请先连接 Wi-Fi 或有线局域网")
        val capabilities = network.getNetworkCapabilities(active) ?: error("请先连接局域网")
        require(capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) { "请先连接 Wi-Fi 或有线局域网" }
        return network.getLinkProperties(active)?.linkAddresses
            ?.map { it.address }?.filterIsInstance<Inet4Address>()
            ?.firstOrNull { !it.isLoopbackAddress && !it.isLinkLocalAddress }
            ?.hostAddress ?: error("找不到此局域网的 IPv4 地址")
    }

    private fun notification(): Notification {
        val manager = getSystemService(NotificationManager::class.java) ?: error("系统通知服务不可用")
        manager.createNotificationChannel(NotificationChannel("assist", "Strata 屏幕协助", NotificationManager.IMPORTANCE_LOW))
        val launch = PendingIntent.getActivity(this, 1, Intent(this, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val stop = PendingIntent.getService(this, 2, Intent(this, javaClass).setAction(stopAction), PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, "assist").setContentTitle("Strata 屏幕协助")
            .setContentText("点按查看本次共享状态或停止")
            .setSmallIcon(android.R.drawable.ic_menu_view).setOngoing(true)
            .setContentIntent(launch).addAction(Notification.Action.Builder(null, "停止", stop).build())
            .build()
    }

    private fun approve(id: Long, approved: Boolean) {
        worker.post {
            safely {
                if (state.requestId != id) return@safely
                val applied = command(if (approved) "approve" else "deny", "session_id" to id) == "true"
                val message = when {
                    !applied -> "这次观看请求已失效"
                    approved -> "已同意观看，等待对方画面"
                    else -> "已拒绝这次请求"
                }
                state = state.copy(requestId = null, helper = "", message = message)
            }
        }
    }

    private fun setControl(enabled: Boolean) {
        val previous = controls.granted()
        val geometry = captureGeometry.get()
        val request = controls.request(enabled)
        cancelGesture(previous, geometry)
        worker.post {
            safely {
                val available = state.sharing && displayAligned && AssistGestureService.active != null
                val canEnable = controls.apply(request, available) ?: return@safely
                command("input", "enabled" to canEnable)
                state = state.copy(controlling = canEnable,
                    message = if (canEnable) "已允许本次会话进行触控操作" else "对方仅可观看")
            }
        }
    }

    private fun cancelGesture(grant: AssistControlPermission.Request?, geometry: Long) {
        if (grant == null) return
        val scope = AssistStrokeBuffer.Scope(grant, geometry)
        main.post { AssistGestureService.active?.cancelLocalPointer(scope) }
    }

    private fun safely(action: () -> Unit) {
        if (closing.get()) return
        try { action() } catch (error: Exception) {
            requestStop(error.message ?: "安卓屏幕协助已停止")
        } catch (_: LinkageError) {
            requestStop("当前安装包缺少屏幕协助组件")
        }
    }

    private fun requestStop(message: String) {
        if (!closing.compareAndSet(false, true)) return
        val previous = controls.granted()
        val geometry = captureGeometry.get()
        controls.request(false)
        cancelGesture(previous, geometry)
        worker.removeCallbacks(loop)
        worker.post {
            if (opened) runCatching { command("stop") }
            runCatching { virtualDisplay?.release() }
            runCatching { encoder?.release() }
            runCatching { surface?.release() }
            runCatching { projection?.stop() }
            state = AssistView(message = message)
            main.post { stopForeground(STOP_FOREGROUND_REMOVE); stopSelf() }
        }
    }

    override fun onDestroy() {
        unregisterReceiver(screenOff)
        requestStop("已停止屏幕协助")
        if (instance === this) instance = null
        thread.quitSafely()
        super.onDestroy()
    }

    private fun command(action: String, vararg fields: Pair<String, Any>): String {
        val request = JSONObject().put("action", action)
        fields.forEach { (key, value) -> request.put(key, value) }
        return NativeAssist.command(request.toString())
    }

    internal data class AssistView(
        val running: Boolean = false,
        val message: String = "",
        val address: String = "",
        val pin: String = "",
        val fingerprint: String = "",
        val requestId: Long? = null,
        val helper: String = "",
        val sharing: Boolean = false,
        val inputPossible: Boolean = false,
        val controlling: Boolean = false,
    )

    companion object {
        private const val stopAction = "com.strata.remote.STOP_ASSIST"
        private const val screenLockedMessage = "本机已锁屏或休眠，屏幕共享已结束"
        @Volatile private var instance: AssistCaptureService? = null
        @Volatile internal var state = AssistView()
            private set
        internal fun answer(id: Long, approved: Boolean) { instance?.approve(id, approved) }
        internal fun control(enabled: Boolean) { instance?.setControl(enabled) }
        internal fun stopSharing() { instance?.requestStop("已停止屏幕协助") }
    }
}

internal fun Context.canAssistDisplay(): Boolean =
    getSystemService(PowerManager::class.java)?.isInteractive == true &&
        getSystemService(KeyguardManager::class.java)?.isKeyguardLocked == false
