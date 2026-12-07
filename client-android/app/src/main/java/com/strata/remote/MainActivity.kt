package com.strata.remote

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.text.InputType
import android.view.Gravity
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.min

class MainActivity : Activity(), SurfaceHolder.Callback {
    private val executor = Executors.newSingleThreadExecutor()
    @Volatile private var activeSurface: Surface? = null
    private lateinit var book: DeviceBook
    private lateinit var display: SurfaceView
    private lateinit var stage: FrameLayout
    private lateinit var videoCover: View
    private lateinit var markup: ViewerMarkup
    private lateinit var mark: Button
    private lateinit var clearMark: Button
    private lateinit var setup: ScrollView
    private lateinit var devices: LinearLayout
    private lateinit var status: TextView
    private lateinit var controls: LinearLayout
    private lateinit var textInput: EditText
    private lateinit var address: EditText
    private lateinit var fingerprint: EditText
    private lateinit var pin: EditText
    private lateinit var highQuality: Switch
    private lateinit var useRelay: Switch
    private lateinit var trackpad: Switch
    private lateinit var connect: Button
    private lateinit var close: Button
    private lateinit var assistPanel: LinearLayout
    private var attempt: Attempt? = null
    private var rendered = false
    private var renderedGeneration = -1L
    private var inputAllowed = false
    private var desktopWidth = 16
    private var desktopHeight = 9
    private var contact = false
    private var lastX = 0f
    private var lastY = 0f
    private var trackX = 32768
    private var trackY = 32768
    private val main = Handler(Looper.getMainLooper())
    private var lastAssistance = AssistCaptureService.AssistView()

    private val refreshAssistance = object : Runnable {
        override fun run() {
            if (::assistPanel.isInitialized) showAssistance(AssistCaptureService.state)
            main.postDelayed(this, 200)
        }
    }

    private class Attempt {
        val stop = AtomicBoolean(false)
        val generation = AtomicLong(0)
        val input = ControllerInputQueue()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        book = try { DeviceBook(this) } catch (_: Exception) {
            setContentView(label("无法读取此设备的配对记录").apply { setPadding(dp(24), dp(32), dp(24), dp(24)) })
            return
        }
        val root = column().apply {
            setBackgroundColor(COLOR_BG)
            setOnApplyWindowInsetsListener { view, insets ->
                val edge = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                view.setPadding(edge.left + dp(14), edge.top + dp(10), edge.right + dp(14), edge.bottom + dp(8))
                insets
            }
        }
        val heading = row().apply {
            setPadding(dp(2), dp(2), dp(2), dp(8))
        }
        val brandCol = column()
        brandCol.addView(TextView(this).apply {
            text = "Strata 叠境"
            textSize = 19f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(COLOR_TEXT)
        })
        heading.addView(brandCol, LinearLayout.LayoutParams(0, -2, 1f))
        mark = pillButton("本机标注", COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER_STRONG) {
            markup.marking = !markup.marking
            mark.text = if (markup.marking) "停止标注" else "本机标注"
            mark.background = roundedBg(
                if (markup.marking) COLOR_AMBER else COLOR_SURFACE_2,
                10,
                if (markup.marking) COLOR_AMBER else COLOR_BORDER_STRONG
            )
            mark.setTextColor(if (markup.marking) Color.rgb(20, 24, 33) else COLOR_TEXT)
            clearMark.visibility = if (markup.marking) View.VISIBLE else View.GONE
        }.apply { visibility = View.GONE }
        heading.addView(mark, marginEnd(6))
        clearMark = pillButton("清除标注", COLOR_SURFACE_2, COLOR_TEXT_2, COLOR_BORDER_STRONG) { markup.clear() }
            .apply { visibility = View.GONE }
        heading.addView(clearMark, marginEnd(6))
        close = pillButton("断开", COLOR_RED_SOFT, COLOR_RED, Color.TRANSPARENT) { stop() }.apply { isEnabled = false }
        heading.addView(close)
        root.addView(heading)

        status = TextView(this).apply {
            text = "选择已配对设备或添加新设备"
            textSize = 12.5f
            setTextColor(COLOR_TEXT_2)
            background = roundedBg(COLOR_SURFACE, 11, COLOR_BORDER)
            setPadding(dp(12), dp(9), dp(12), dp(9))
        }
        root.addView(status, marginBottom(10))

        val settings = column().apply {
            setPadding(0, 0, 0, dp(16))
        }
        setup = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            addView(settings)
        }

        val assistCard = cardContainer()
        assistCard.addView(sectionHeader("让别人协助这台设备", "局域网被协助"))
        assistPanel = column()
        assistCard.addView(assistPanel)
        assistPanel.addView(primaryButton("发起屏幕共享") { requestScreenSharing() })
        settings.addView(assistCard, marginBottom(12))

        val pairedCard = cardContainer()
        pairedCard.addView(sectionHeader("已配对设备", "点击一键重连"))
        devices = column()
        pairedCard.addView(devices, marginBottom(10))
        val optionsBox = column().apply {
            background = roundedBg(COLOR_SURFACE_2, 11, COLOR_BORDER)
            setPadding(dp(12), dp(6), dp(12), dp(6))
        }
        highQuality = switch("1080p 60 帧")
        optionsBox.addView(highQuality, marginBottom(4))
        useRelay = switch("直连失败时使用电脑已有中继")
        optionsBox.addView(useRelay)
        pairedCard.addView(optionsBox)
        settings.addView(pairedCard, marginBottom(12))

        val addCard = cardContainer()
        addCard.addView(sectionHeader("添加设备", "电脑或协助邀请"))
        address = field("设备地址，例如 192.168.1.20", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI, mono = true)
        fingerprint = field("被控端显示的 16 位设备指纹", InputType.TYPE_CLASS_TEXT, mono = true)
        pin = field("验证码", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
        for (field in listOf(address, fingerprint, pin)) addCard.addView(field, marginBottom(8))
        connect = primaryButton("配对并连接") {
            val host = address.text.toString().trim()
            val key = fingerprint.text.toString().trim().uppercase()
            val password = pin.text.toString().trim()
            if (host.isEmpty() || !Regex("[0-9A-F]{16}").matches(key) || password.isEmpty()) {
                status.text = "请输入地址、16 位设备指纹和验证码"
            } else {
                pin.text.clear()
                start(JSONObject().put("address", host).put("fingerprint", key).put("pin", password))
            }
        }
        addCard.addView(connect, marginTop(4))
        settings.addView(addCard)
        root.addView(setup, LinearLayout.LayoutParams(-1, 0, 1f))

        stage = FrameLayout(this).apply {
            background = roundedBg(COLOR_STAGE, 12, COLOR_BORDER)
            visibility = View.GONE
        }
        display = SurfaceView(this).apply {
            holder.addCallback(this@MainActivity)
            setOnTouchListener { view, event -> handleTouch(view, event) }
        }
        stage.addView(display, FrameLayout.LayoutParams(1, 1, Gravity.CENTER))
        videoCover = View(this).apply { setBackgroundColor(COLOR_STAGE) }
        stage.addView(videoCover, FrameLayout.LayoutParams(-1, -1))
        markup = ViewerMarkup(this)
        stage.addView(markup, FrameLayout.LayoutParams(1, 1, Gravity.CENTER))
        stage.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> fitVideo() }
        root.addView(stage, LinearLayout.LayoutParams(-1, 0, 1f))

        controls = column().apply {
            visibility = View.GONE
            background = roundedBg(COLOR_SURFACE, 14, COLOR_BORDER)
            setPadding(dp(10), dp(10), dp(10), dp(10))
        }
        val modes = row()
        trackpad = switch("虚拟鼠标").apply {
            setOnCheckedChangeListener { _, _ -> releaseContact() }
        }
        modes.addView(trackpad, LinearLayout.LayoutParams(0, -2, 1f))
        modes.addView(pillButton("左键", COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER_STRONG) { click(1) }, marginEnd(6))
        modes.addView(pillButton("右键", COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER_STRONG) { click(2) })
        controls.addView(modes, marginBottom(8))
        val wheel = row()
        wheel.addView(
            pillButton("向上滚动", COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER_STRONG) { scroll(120) },
            LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(6) }
        )
        wheel.addView(
            pillButton("向下滚动", COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER_STRONG) { scroll(-120) },
            LinearLayout.LayoutParams(0, -2, 1f)
        )
        controls.addView(wheel, marginBottom(8))
        val typing = row()
        textInput = field("向电脑输入文字", InputType.TYPE_CLASS_TEXT)
        typing.addView(textInput, LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(8) })
        typing.addView(pillButton("发送", COLOR_BRAND, Color.WHITE, COLOR_BRAND) {
            val text = textInput.text.toString()
            if (inputAllowed && rendered && text.isNotEmpty()) {
                val cps = text.codePoints().toArray()
                var cursor = 0
                while (cursor < cps.size) {
                    val count = min(96, cps.size - cursor)
                    sendEvents(event("UnicodeText", "text" to String(cps, cursor, count)))
                    cursor += count
                }
                textInput.text.clear()
                getSystemService(InputMethodManager::class.java)?.hideSoftInputFromWindow(textInput.windowToken, 0)
            }
        })
        controls.addView(typing)
        root.addView(controls, marginTop(8))
        setContentView(root)
        refreshDevices()
    }

    override fun surfaceCreated(holder: SurfaceHolder) { activeSurface = holder.surface }
    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) { activeSurface = holder.surface }
    override fun surfaceDestroyed(holder: SurfaceHolder) {
        releaseContact()
        activeSurface = null
        clearPresentation()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        releaseContact()
        if (::stage.isInitialized) stage.post { fitVideo() }
    }

    override fun onStop() {
        main.removeCallbacks(refreshAssistance)
        releaseContact()
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus) releaseContact()
    }

    override fun onStart() {
        super.onStart()
        main.post(refreshAssistance)
    }

    override fun onDestroy() {
        attempt?.stop?.set(true)
        executor.shutdown()
        super.onDestroy()
    }

    private fun start(request: JSONObject) {
        if (attempt != null) return
        if (AssistCaptureService.state.running) {
            status.text = "请先结束本机的屏幕协助"
            return
        }
        request.put("client_id", book.clientId).put("high_quality", highQuality.isChecked)
            .put("use_relay", useRelay.isChecked)
        val session = Attempt()
        attempt = session
        inputAllowed = false
        clearPresentation()
        setup.visibility = View.GONE
        stage.visibility = View.VISIBLE
        controls.visibility = View.GONE
        close.isEnabled = true
        status.text = "正在连接设备"
        executor.execute { runSession(session, request) }
    }

    private fun requestScreenSharing() {
        if (attempt != null || AssistCaptureService.state.running) return
        val manager = getSystemService(MediaProjectionManager::class.java) ?: return
        val permission = if (Build.VERSION.SDK_INT >= 34) {
            manager.createScreenCaptureIntent(MediaProjectionConfig.createConfigForDefaultDisplay())
        } else {
            manager.createScreenCaptureIntent()
        }
        @Suppress("DEPRECATION")
        startActivityForResult(permission, 410)
    }

    @Deprecated("MediaProjection prompts are delegated to Android's activity result.")
    @Suppress("DEPRECATION")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode != 410) return
        if (resultCode != RESULT_OK || data == null) {
            status.text = "未开启屏幕共享"
            return
        }
        startForegroundService(Intent(this, AssistCaptureService::class.java)
            .putExtra("capture_code", resultCode)
            .putExtra("capture_grant", data))
    }

    private fun showAssistance(current: AssistCaptureService.AssistView) {
        if (current == lastAssistance) return
        lastAssistance = current
        assistPanel.removeAllViews()
        if (!current.running) {
            if (current.message.isNotBlank()) {
                assistPanel.addView(TextView(this).apply {
                    text = current.message
                    textSize = 12.5f
                    setTextColor(COLOR_TEXT_2)
                    setPadding(dp(2), 0, dp(2), dp(8))
                })
            }
            assistPanel.addView(primaryButton("发起屏幕共享") { requestScreenSharing() })
            return
        }
        val stateColor = when {
            current.controlling -> COLOR_AMBER
            current.sharing -> COLOR_GREEN
            else -> COLOR_BRAND
        }
        val stateBg = when {
            current.controlling -> COLOR_AMBER_SOFT
            current.sharing -> COLOR_GREEN_SOFT
            else -> COLOR_BRAND_SOFT
        }
        assistPanel.addView(TextView(this).apply {
            text = current.message
            textSize = 13f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(stateColor)
            background = roundedBg(stateBg, 10, Color.TRANSPARENT)
            setPadding(dp(12), dp(8), dp(12), dp(8))
        }, marginBottom(8))
        if (!current.sharing && current.address.isNotEmpty()) {
            assistPanel.addView(TextView(this).apply {
                text = "地址：${current.address}\n设备指纹：${current.fingerprint}\n本次验证码：${current.pin}"
                textSize = 13f
                typeface = Typeface.MONOSPACE
                setTextColor(COLOR_TEXT)
                setLineSpacing(dp(3).toFloat(), 1f)
                background = roundedBg(COLOR_SURFACE_2, 11, COLOR_BORDER)
                setPadding(dp(12), dp(10), dp(12), dp(10))
                setTextIsSelectable(true)
            }, marginBottom(8))
        }
        current.requestId?.let { request ->
            val reqCard = column().apply {
                background = roundedBg(COLOR_BRAND_SOFT, 12, COLOR_BRAND)
                setPadding(dp(12), dp(10), dp(12), dp(10))
            }
            reqCard.addView(TextView(this).apply {
                text = "${current.helper} 请求观看屏幕"
                textSize = 13.5f
                setTypeface(Typeface.DEFAULT_BOLD)
                setTextColor(COLOR_TEXT)
                setPadding(0, 0, 0, dp(8))
            })
            val actions = row()
            actions.addView(
                pillButton("仅允许观看", COLOR_GREEN, Color.WHITE, COLOR_GREEN) { AssistCaptureService.answer(request, true) },
                LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(8) }
            )
            actions.addView(
                pillButton("拒绝", COLOR_SURFACE_2, COLOR_TEXT_2, COLOR_BORDER_STRONG) { AssistCaptureService.answer(request, false) },
                LinearLayout.LayoutParams(0, -2, 1f)
            )
            reqCard.addView(actions)
            assistPanel.addView(reqCard, marginBottom(8))
        }
        if (current.sharing && current.inputPossible) {
            val ctrlBtn = if (current.controlling) {
                pillButton("取消远程操作", COLOR_AMBER_SOFT, COLOR_AMBER, COLOR_AMBER) {
                    AssistCaptureService.control(false)
                }
            } else {
                pillButton("允许远程操作", COLOR_BRAND_SOFT, COLOR_BRAND, COLOR_BRAND) {
                    val enabled = AssistGestureService.active != null
                    AlertDialog.Builder(this).setTitle("本次远程操作")
                        .setMessage("无障碍服务仅用于你在场的当前协助。允许后，对方可以在共享屏幕上点按、滑动和滚动。你可随时停止。")
                        .setNegativeButton("取消", null)
                        .setPositiveButton(if (enabled) "允许本次操作" else "前往系统设置") { _, _ ->
                            if (enabled) AssistCaptureService.control(true)
                            else startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
                        }.show()
                }
            }
            assistPanel.addView(ctrlBtn, marginBottom(8))
        }
        assistPanel.addView(pillButton("停止共享", COLOR_RED_SOFT, COLOR_RED, Color.TRANSPARENT) {
            AssistCaptureService.stopSharing()
        })
    }

    private fun runSession(session: Attempt, request: JSONObject) {
        val viewer = AvcViewer()
        var opened = false
        var reason = "连接已结束"
        var host = ""
        try {
            val preferHigh = request.getBoolean("high_quality")
            val quality = viewer.selectQuality(preferHigh)
            request.put("high_quality", quality == AvcQuality.HIGH)
            val qualityNotice = if (preferHigh && quality == AvcQuality.STANDARD) {
                "本机不支持解码 1080p60，已请求 720p30"
            } else null
            val value = JSONObject(NativeClient.connect(request.toString(), { session.stop.get() }) { notice ->
                update(session) { if (!session.stop.get()) status.text = notice }
            })
            opened = true
            host = value.getString("name")
            val hostLabel = host
            val allowed = value.optBoolean("input")
            session.input.setAllowed(allowed)
            val saved = if (value.isNull("token")) null else JSONObject()
                .put("name", host)
                .put("address", request.getString("address"))
                .put("fingerprint", request.getString("fingerprint"))
                .put("token", value.getString("token"))
                .put("identity", value.getJSONArray("identity"))
                .put("device_code", value.opt("device_code"))
            update(session) {
                inputAllowed = allowed
                status.text = listOfNotNull(hostLabel, "已配对，等待画面", qualityNotice).joinToString(" · ")
                if (saved != null) runCatching { book.remember(saved) }.onFailure { status.text = "已配对，保存配对记录失败" }
            }
            var streaming = true
            var rtt: Long? = null
            while (!session.stop.get() && streaming) {
                if (viewer.setOutput(activeSurface)) NativeClient.resetDecoder()
                for (index in 0 until 16) {
                    val next = session.input.pollReliable() ?: break
                    if (next.generation != session.generation.get()) continue
                    val bytes = when (next) {
                        is ControllerInputQueue.Reliable.Events -> next.bytes
                        is ControllerInputQueue.Reliable.Drag -> inputBatch(move(next.position.x, next.position.y))
                    }
                    NativeClient.sendInput(bytes)
                }
                session.input.takeHover()?.let { pointer ->
                    if (pointer.generation == session.generation.get()) NativeClient.movePointer(pointer.x, pointer.y)
                }
                for (event in readEvents(NativeClient.poll())) {
                    when (event) {
                        is WireEvent.Video -> if (viewer.offer(event)) NativeClient.resetDecoder()
                        is WireEvent.Control -> {
                            val message = JSONObject(event.text)
                            when (message.getString("type")) {
                                "started" -> {
                                    val formatChanged = !message.isNull("format_frame")
                                    if (formatChanged) {
                                        session.generation.incrementAndGet()
                                        session.input.clear()
                                        viewer.close()
                                        viewer.setOutput(activeSurface)
                                    }
                                    viewer.width = message.getInt("width")
                                    viewer.height = message.getInt("height")
                                    viewer.fps = message.getInt("fps")
                                    val (width, height) = viewer.width to viewer.height
                                    update(session) {
                                        if (formatChanged) {
                                            contact = false
                                            clearPresentation()
                                            status.text = "$hostLabel · 正在同步共享画面"
                                        }
                                        desktopWidth = width
                                        desktopHeight = height
                                        fitVideo()
                                    }
                                }
                                "input" -> {
                                    val enabled = message.getBoolean("enabled")
                                    session.input.setAllowed(enabled)
                                    update(session) {
                                        if (!enabled) releaseContact()
                                        inputAllowed = enabled
                                        updateViewerControls()
                                    }
                                }
                                "notice" -> update(session) { status.text = message.getString("message") }
                                "rtt" -> rtt = message.getLong("milliseconds")
                                "recovering" -> {
                                    session.generation.incrementAndGet()
                                    session.input.setAllowed(false)
                                    rtt = null
                                    update(session) {
                                        inputAllowed = false
                                        contact = false
                                        clearPresentation()
                                        status.text = message.getString("message")
                                    }
                                    viewer.close()
                                    val recoveredPermission = NativeClient.recover({ session.stop.get() }) { notice ->
                                        update(session) { if (!session.stop.get()) status.text = notice }
                                    }
                                    session.input.setAllowed(recoveredPermission)
                                    update(session) {
                                        if (!session.stop.get()) {
                                            inputAllowed = recoveredPermission
                                            status.text = "$hostLabel · 已重新连接，等待画面"
                                        }
                                    }
                                }
                                "closed", "error" -> { reason = message.getString("message"); streaming = false }
                            }
                        }
                    }
                }
                if (viewer.drain()) {
                    val latency = rtt
                    val generation = session.generation.get()
                    update(session) {
                        if (session.generation.get() != generation || session.stop.get()) return@update
                        if (!rendered) {
                            rendered = true
                            renderedGeneration = generation
                            videoCover.visibility = View.GONE
                            updateViewerControls()
                        }
                        status.text = listOfNotNull(hostLabel, if (inputAllowed) "已连接" else "仅观看",
                            latency?.let { "$it ms" }, qualityNotice).joinToString(" · ")
                    }
                }
            }
        } catch (error: Exception) {
            reason = error.message ?: "远控连接失败"
        } catch (_: LinkageError) {
            reason = "当前安装包未包含适用的远控组件"
        } finally {
            try { viewer.close() } catch (_: Exception) {}
            if (opened) {
                val userStopped = session.stop.get()
                val receipt = NativeClient.close(userStopped)
                if (userStopped) reason = when (receipt) {
                    1 -> "电脑已确认结束远控"
                    2 -> "远控已结束，音频设备未能还原"
                    else -> "已结束本地会话，电脑未确认"
                }
            } else if (session.stop.get()) {
                reason = "连接已取消"
            }
            update(session) {
                attempt = null
                displayedReset()
                status.text = listOf(host, reason).filter { it.isNotBlank() }.joinToString(" · ")
            }
        }
    }

    private fun update(session: Attempt, action: () -> Unit) = runOnUiThread {
        if (!isFinishing && !isDestroyed && attempt === session) action()
    }

    private fun displayedReset() {
        inputAllowed = false
        contact = false
        clearPresentation()
        setup.visibility = View.VISIBLE
        stage.visibility = View.GONE
        close.isEnabled = false
        refreshDevices()
    }

    private fun clearPresentation() {
        rendered = false
        renderedGeneration = -1L
        videoCover.visibility = View.VISIBLE
        updateViewerControls()
    }

    private fun refreshDevices() {
        devices.removeAllViews()
        val remembered = book.hosts()
        if (remembered.isEmpty()) {
            devices.addView(TextView(this).apply {
                text = "暂无配对记录"
                textSize = 12.5f
                gravity = Gravity.CENTER
                setTextColor(COLOR_TEXT_3)
                background = roundedBg(COLOR_SURFACE_2, 10, COLOR_BORDER)
                setPadding(dp(12), dp(12), dp(12), dp(12))
            })
        }
        for (host in remembered) {
            val row = row()
            val connectBtn = pillButton(host.optString("name", host.getString("address")), COLOR_SURFACE_2, COLOR_TEXT, COLOR_BORDER) {
                start(JSONObject(host.toString()))
            }.apply { gravity = Gravity.START or Gravity.CENTER_VERTICAL }
            row.addView(connectBtn, LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(6) })
            row.addView(pillButton("移除", COLOR_RED_SOFT, COLOR_RED, Color.TRANSPARENT) {
                runCatching { book.forget(host.getString("fingerprint")) }
                    .onSuccess { refreshDevices() }
                    .onFailure { status.text = "无法移除该配对记录" }
            })
            devices.addView(row, marginBottom(6))
        }
    }

    private fun fitVideo() {
        val (width, height) = fitVideoSize(stage.width, stage.height, desktopWidth, desktopHeight) ?: return
        if (display.layoutParams.width != width || display.layoutParams.height != height) {
            display.layoutParams = FrameLayout.LayoutParams(width, height, Gravity.CENTER)
            markup.layoutParams = FrameLayout.LayoutParams(width, height, Gravity.CENTER)
            markup.clear()
        }
    }

    private fun updateViewerControls() {
        controls.visibility = if (rendered && inputAllowed) View.VISIBLE else View.GONE
        mark.visibility = if (rendered && !inputAllowed) View.VISIBLE else View.GONE
        if (mark.visibility != View.VISIBLE) {
            markup.clear()
            markup.marking = false
            mark.text = "本机标注"
            mark.background = roundedBg(COLOR_SURFACE_2, 10, COLOR_BORDER_STRONG)
            mark.setTextColor(COLOR_TEXT)
            clearMark.visibility = View.GONE
        }
    }

    private fun stop() {
        releaseContact()
        attempt?.stop?.set(true)
        status.text = "正在断开，等待电脑确认"
        close.isEnabled = false
    }

    private fun event(type: String, vararg fields: Pair<String, Any>) = JSONObject()
        .put(type, JSONObject().apply { for ((key,value) in fields) put(key,value) })

    private fun move(x: Int, y: Int) = event("MouseMoveAbs", "x_norm" to x, "y_norm" to y)
    private fun mouse(button: Int, down: Boolean) = event("MouseButton", "button" to button, "down" to down)

    private fun click(button: Int) {
        if (rendered && inputAllowed) {
            sendEvents(move(trackX, trackY), mouse(button, true), mouse(button, false), pointerBarrier = true)
        }
    }

    private fun scroll(delta: Int) {
        if (rendered && inputAllowed) {
            sendEvents(move(trackX, trackY), event("MouseWheel", "dx" to 0, "dy" to delta), pointerBarrier = true)
        }
    }

    private fun inputBatch(vararg events: JSONObject): ByteArray =
        JSONArray().apply { for (event in events) put(event) }.toString().encodeToByteArray()

    private fun sendEvents(vararg events: JSONObject, pointerBarrier: Boolean = false) {
        val session = attempt ?: return
        val generation = renderedGeneration
        if (session.generation.get() != generation) return
        val queued = ControllerInputQueue.Reliable.Events(generation, inputBatch(*events))
        if (!session.input.enqueue(queued, pointerBarrier)) session.stop.set(true)
    }

    private fun releaseContact() {
        attempt?.input?.clearHover()
        if (contact) sendEvents(mouse(1, false), pointerBarrier = true)
        contact = false
    }

    private fun handleTouch(view: View, event: MotionEvent): Boolean {
        if (!rendered || !inputAllowed) return false
        val session = attempt ?: return false
        val x = normalizeCoordinate(event.x, view.width)
        val y = normalizeCoordinate(event.y, view.height)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                lastX = event.x; lastY = event.y
                if (!trackpad.isChecked) {
                    trackX = x; trackY = y
                    contact = true
                    sendEvents(move(x, y), mouse(1, true), pointerBarrier = true)
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount != 1) return true
                if (trackpad.isChecked) {
                    val dx = ((event.x - lastX) * 65535 / view.width.coerceAtLeast(1)).toInt()
                    val dy = ((event.y - lastY) * 65535 / view.height.coerceAtLeast(1)).toInt()
                    trackX = (trackX + dx).coerceIn(0, 65535)
                    trackY = (trackY + dy).coerceIn(0, 65535)
                } else {
                    trackX = x; trackY = y
                }
                lastX = event.x; lastY = event.y
                val generation = renderedGeneration
                if (session.generation.get() == generation) {
                    session.input.move(ControllerInputQueue.Position(generation, trackX, trackY), dragging = contact)
                }
            }
            MotionEvent.ACTION_UP -> {
                if (contact) sendEvents(move(x, y), mouse(1, false), pointerBarrier = true)
                contact = false
                view.performClick()
            }
            MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_POINTER_DOWN -> releaseContact()
        }
        return true
    }

    private fun dp(value: Int): Int = (resources.displayMetrics.density * value).toInt()
    private fun column() = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
    private fun row() = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL; gravity = Gravity.CENTER_VERTICAL }

    private fun marginBottom(dpValue: Int) = LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = dp(dpValue) }
    private fun marginTop(dpValue: Int) = LinearLayout.LayoutParams(-1, -2).apply { topMargin = dp(dpValue) }
    private fun marginEnd(dpValue: Int) = LinearLayout.LayoutParams(-2, -2).apply { marginEnd = dp(dpValue) }

    private fun roundedBg(fill: Int, radiusDp: Int, stroke: Int = Color.TRANSPARENT) = GradientDrawable().apply {
        shape = GradientDrawable.RECTANGLE
        cornerRadius = dp(radiusDp).toFloat()
        setColor(fill)
        if (stroke != Color.TRANSPARENT) setStroke(dp(1).coerceAtLeast(1), stroke)
    }

    private fun cardContainer() = column().apply {
        background = roundedBg(COLOR_SURFACE, 16, COLOR_BORDER)
        setPadding(dp(14), dp(14), dp(14), dp(14))
    }

    private fun sectionHeader(title: String, hint: String) = row().apply {
        setPadding(dp(2), 0, dp(2), dp(10))
        addView(TextView(this@MainActivity).apply {
            text = title
            textSize = 15f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(COLOR_TEXT)
        }, LinearLayout.LayoutParams(0, -2, 1f))
        addView(TextView(this@MainActivity).apply {
            text = hint
            textSize = 11.5f
            setTextColor(COLOR_TEXT_3)
        })
    }

    private fun label(text: String, size: Float = 14f) = TextView(this).apply {
        this.text = text; textSize = size; setTextColor(COLOR_TEXT); setPadding(dp(3), dp(8), dp(3), dp(8))
    }

    private fun primaryButton(text: String, action: () -> Unit) =
        pillButton(text, COLOR_BRAND, Color.WHITE, COLOR_BRAND, action).apply {
            minimumHeight = dp(42)
        }

    private fun pillButton(text: String, bg: Int, fg: Int, stroke: Int, action: () -> Unit) = Button(this).apply {
        this.text = text
        textSize = 13f
        isAllCaps = false
        setTypeface(Typeface.DEFAULT_BOLD)
        setTextColor(fg)
        background = roundedBg(bg, 10, stroke)
        stateListAnimator = null
        minHeight = dp(36)
        minimumHeight = dp(36)
        setPadding(dp(12), dp(6), dp(12), dp(6))
        setOnClickListener { action() }
    }

    private fun switch(text: String) = Switch(this).apply {
        this.text = text
        textSize = 13.5f
        setTextColor(COLOR_TEXT)
        setPadding(dp(2), dp(6), dp(2), dp(6))
        thumbTintList = ColorStateList.valueOf(COLOR_TEXT)
        trackTintList = ColorStateList(
            arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf()),
            intArrayOf(COLOR_BRAND, COLOR_BORDER_STRONG)
        )
    }

    private fun field(hint: String, type: Int, mono: Boolean = false) = EditText(this).apply {
        this.hint = hint
        inputType = type
        setSingleLine(true)
        textSize = 13.5f
        if (mono) typeface = Typeface.MONOSPACE
        setTextColor(COLOR_TEXT)
        setHintTextColor(COLOR_TEXT_3)
        background = roundedBg(COLOR_SURFACE_2, 10, COLOR_BORDER)
        setPadding(dp(12), dp(10), dp(12), dp(10))
    }

    companion object {
        private val COLOR_BG = Color.rgb(17, 21, 32)
        private val COLOR_STAGE = Color.rgb(9, 12, 18)
        private val COLOR_SURFACE = Color.rgb(26, 31, 46)
        private val COLOR_SURFACE_2 = Color.rgb(33, 39, 56)
        private val COLOR_BORDER = Color.argb(26, 255, 255, 255)
        private val COLOR_BORDER_STRONG = Color.argb(46, 255, 255, 255)
        private val COLOR_TEXT = Color.rgb(241, 245, 250)
        private val COLOR_TEXT_2 = Color.rgb(154, 165, 184)
        private val COLOR_TEXT_3 = Color.rgb(104, 116, 138)
        private val COLOR_BRAND = Color.rgb(59, 130, 246)
        private val COLOR_BRAND_SOFT = Color.argb(42, 59, 130, 246)
        private val COLOR_GREEN = Color.rgb(16, 185, 129)
        private val COLOR_GREEN_SOFT = Color.argb(42, 16, 185, 129)
        private val COLOR_AMBER = Color.rgb(245, 158, 11)
        private val COLOR_AMBER_SOFT = Color.argb(42, 245, 158, 11)
        private val COLOR_RED = Color.rgb(248, 113, 113)
        private val COLOR_RED_SOFT = Color.argb(42, 248, 113, 113)
    }
}
