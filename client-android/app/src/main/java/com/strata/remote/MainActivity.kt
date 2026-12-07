package com.strata.remote

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.ColorStateList
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.media.projection.MediaProjectionConfig
import android.media.projection.MediaProjectionManager
import android.net.nsd.NsdManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.Settings
import android.text.InputType
import android.view.Gravity
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowInsets
import android.view.WindowInsetsController
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.Switch
import android.widget.Toast
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import java.util.concurrent.ArrayBlockingQueue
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
    private lateinit var setup: LinearLayout
    private lateinit var tabBar: LinearLayout
    private lateinit var tabDevicesPage: ScrollView
    private lateinit var tabAssistPage: ScrollView
    private lateinit var tabSettingsPage: ScrollView
    private lateinit var tabButtons: List<Button>
    private var activeTab = 0
    private lateinit var palette: ThemePalette
    private var themeMode = THEME_SYSTEM
    private lateinit var devices: LinearLayout
    private lateinit var lanDevices: LinearLayout
    private var lanDiscovery: LanDeviceDiscovery? = null
    private var discoveredHosts: List<LanHost> = emptyList()
    private lateinit var status: TextView
    private lateinit var controls: LinearLayout
    private lateinit var viewerRail: Button
    private lateinit var viewerDrawer: ScrollView
    private lateinit var viewerDrawerContent: LinearLayout
    private var railCollapsed = false
    private var drawerOpen = false
    private var viewerFps = 30
    private var viewerAudioAvailable = false
    private var windowsAvailable = false
    private var activeWindow: Long? = null
    private var privacyMode: String? = null
    private var wantsWindowList = false
    @Volatile private var viewerMuted = false
    @Volatile private var viewerForeground = false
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
    private val collapseRail = Runnable {
        if (rendered && !drawerOpen) {
            railCollapsed = true
            updateViewerRail()
        }
    }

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
        val commands = ArrayBlockingQueue<JSONObject>(8)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val prefs = getSharedPreferences(PREFS_NAME, MODE_PRIVATE)
        themeMode = prefs.getString(KEY_THEME_MODE, THEME_SYSTEM) ?: THEME_SYSTEM
        activeTab = savedInstanceState?.getInt(KEY_ACTIVE_TAB, 0) ?: prefs.getInt(KEY_ACTIVE_TAB, 0)
        palette = resolvePalette(themeMode)
        book = DeviceBook(this)
        val root = column().apply {
            setBackgroundColor(palette.bg)
            setOnApplyWindowInsetsListener { view, insets ->
                if (Build.VERSION.SDK_INT >= 30) {
                    val edge = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout())
                    view.setPadding(edge.left + dp(14), edge.top + dp(10), edge.right + dp(14), edge.bottom + dp(8))
                } else {
                    @Suppress("DEPRECATION")
                    view.setPadding(insets.systemWindowInsetLeft + dp(14), insets.systemWindowInsetTop + dp(10),
                        insets.systemWindowInsetRight + dp(14), insets.systemWindowInsetBottom + dp(8))
                }
                insets
            }
        }

        val heading = row().apply {
            setPadding(dp(2), dp(2), dp(2), dp(8))
        }
        val brandRow = row()
        brandRow.addView(TextView(this).apply {
            text = "Strata 叠境"
            textSize = 19f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(palette.text)
        })
        brandRow.addView(TextView(this).apply {
            text = BuildConfig.VERSION_NAME
            textSize = 11f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(palette.brand)
            background = roundedBg(palette.brandSoft, 99, Color.TRANSPARENT)
            setPadding(dp(8), dp(2), dp(8), dp(2))
        }, LinearLayout.LayoutParams(-2, -2).apply { marginStart = dp(8) })
        heading.addView(brandRow, LinearLayout.LayoutParams(0, -2, 1f))
        mark = pillButton("本机标注", palette.surface2, palette.text, palette.borderStrong) {
            markup.marking = !markup.marking
            mark.text = if (markup.marking) "停止标注" else "本机标注"
            mark.background = roundedBg(
                if (markup.marking) palette.amber else palette.surface2,
                10,
                if (markup.marking) palette.amber else palette.borderStrong
            )
            mark.setTextColor(if (markup.marking) Color.rgb(20, 24, 33) else palette.text)
            clearMark.visibility = if (markup.marking) View.VISIBLE else View.GONE
        }.apply { visibility = View.GONE }
        heading.addView(mark, marginEnd(6))
        clearMark = pillButton("清除标注", palette.surface2, palette.text2, palette.borderStrong) { markup.clear() }
            .apply { visibility = View.GONE }
        heading.addView(clearMark, marginEnd(6))
        close = pillButton("断开", palette.redSoft, palette.red, Color.TRANSPARENT) { stop() }.apply { isEnabled = false }
        heading.addView(close)
        root.addView(heading)

        status = TextView(this).apply {
            text = "选择已配对设备或前往远程协助"
            textSize = 12.5f
            setTextColor(palette.text2)
            background = roundedBg(palette.surface, 11, palette.border)
            setPadding(dp(12), dp(9), dp(12), dp(9))
        }
        root.addView(status, marginBottom(10))

        // ===== 3-Tab Unified Strata Shell =====
        setup = column()

        // Tab 1: 我的设备
        val devicesContent = column().apply { setPadding(0, 0, 0, dp(14)) }
        val pairedCard = cardContainer()
        pairedCard.addView(sectionHeader("已配对设备", "点击一键重连"))
        devices = column()
        pairedCard.addView(devices)
        devicesContent.addView(pairedCard, marginBottom(12))
        devicesContent.addView(primaryButton("扫码绑定设备") { choosePairingQr() }, marginBottom(12))
        val lanCard = cardContainer()
        lanCard.addView(sectionHeader("局域网设备", "自动发现"))
        lanDevices = column()
        lanCard.addView(lanDevices)
        devicesContent.addView(lanCard, marginBottom(12))
        tabDevicesPage = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            addView(devicesContent)
        }

        // Tab 2: 远程协助
        val assistContent = column().apply { setPadding(0, 0, 0, dp(14)) }
        val assistCard = cardContainer()
        assistCard.addView(sectionHeader("让别人协助这台设备", "局域网屏幕共享"))
        assistPanel = column()
        assistCard.addView(assistPanel)
        assistPanel.addView(primaryButton("发起屏幕共享") { requestScreenSharing() })
        assistContent.addView(assistCard, marginBottom(12))

        val addCard = cardContainer()
        addCard.addView(sectionHeader("连接电脑或手机/平板", "输入地址、指纹与验证码"))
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
        assistContent.addView(addCard)
        tabAssistPage = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            addView(assistContent)
        }

        // Tab 3: 设置
        val settingsContent = column().apply { setPadding(0, 0, 0, dp(14)) }
        val qualityCard = cardContainer()
        qualityCard.addView(sectionHeader("画质与网络", "主动控制偏好"))
        val optionsBox = column().apply {
            background = roundedBg(palette.surface2, 11, palette.border)
            setPadding(dp(12), dp(6), dp(12), dp(6))
        }
        highQuality = switch("1080p 60 帧").apply {
            isChecked = prefs.getBoolean(KEY_HIGH_QUALITY, false)
            setOnCheckedChangeListener { _, checked -> prefs.edit().putBoolean(KEY_HIGH_QUALITY, checked).apply() }
        }
        optionsBox.addView(highQuality, marginBottom(4))
        useRelay = switch("直连失败时使用电脑已有中继").apply {
            isChecked = prefs.getBoolean(KEY_USE_RELAY, false)
            setOnCheckedChangeListener { _, checked -> prefs.edit().putBoolean(KEY_USE_RELAY, checked).apply() }
        }
        optionsBox.addView(useRelay)
        qualityCard.addView(optionsBox)
        settingsContent.addView(qualityCard, marginBottom(12))

        val themeCard = cardContainer()
        themeCard.addView(sectionHeader("界面主题", "与桌面端 / iOS 统一配色"))
        val themeRow = row()
        val modes = listOf(THEME_SYSTEM to "跟随系统", THEME_LIGHT to "浅色", THEME_DARK to "深色")
        modes.forEachIndexed { idx, (key, title) ->
            val selected = themeMode == key
            val btn = pillButton(
                title,
                if (selected) palette.brand else palette.surface2,
                if (selected) Color.WHITE else palette.text2,
                if (selected) palette.brand else palette.border
            ) {
                if (themeMode != key) {
                    prefs.edit().putString(KEY_THEME_MODE, key).putInt(KEY_ACTIVE_TAB, activeTab).apply()
                    recreate()
                }
            }
            themeRow.addView(btn, LinearLayout.LayoutParams(0, -2, 1f).apply {
                if (idx < modes.lastIndex) marginEnd = dp(6)
            })
        }
        themeCard.addView(themeRow)
        settingsContent.addView(themeCard, marginBottom(12))

        val aboutCard = cardContainer()
        aboutCard.addView(sectionHeader("关于 Strata 叠境", "v${BuildConfig.VERSION_NAME}"))
        aboutCard.addView(TextView(this).apply {
            text = "零月费跨平台远程桌面与屏幕协助客户端（版本 ${BuildConfig.VERSION_NAME} · Build ${BuildConfig.VERSION_CODE}），支持局域网与受权中继连接 Windows / Android / iOS 设备，以及本机屏幕被协助。"
            textSize = 12.5f
            setTextColor(palette.text2)
            setLineSpacing(dp(3).toFloat(), 1f)
        })
        settingsContent.addView(aboutCard)
        tabSettingsPage = ScrollView(this).apply {
            isVerticalScrollBarEnabled = false
            addView(settingsContent)
        }

        val tabContentHost = FrameLayout(this).apply {
            addView(tabDevicesPage, FrameLayout.LayoutParams(-1, -1))
            addView(tabAssistPage, FrameLayout.LayoutParams(-1, -1))
            addView(tabSettingsPage, FrameLayout.LayoutParams(-1, -1))
        }
        setup.addView(tabContentHost, LinearLayout.LayoutParams(-1, 0, 1f))

        tabBar = row().apply {
            background = roundedBg(palette.surface, 16, palette.border)
            setPadding(dp(6), dp(6), dp(6), dp(6))
        }
        val tabTitles = listOf("我的设备", "远程协助", "设置")
        tabButtons = tabTitles.mapIndexed { idx, title ->
            pillButton(title, Color.TRANSPARENT, palette.text2, Color.TRANSPARENT) { selectTab(idx) }.also { btn ->
                tabBar.addView(btn, LinearLayout.LayoutParams(0, -2, 1f).apply {
                    if (idx < tabTitles.lastIndex) marginEnd = dp(4)
                })
            }
        }
        setup.addView(tabBar, marginTop(8))
        root.addView(setup, LinearLayout.LayoutParams(-1, 0, 1f))

        stage = FrameLayout(this).apply {
            background = roundedBg(COLOR_STAGE, 12, palette.border)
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
        installViewerRail()
        stage.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> fitVideo() }
        root.addView(stage, LinearLayout.LayoutParams(-1, 0, 1f))

        controls = column().apply {
            visibility = View.GONE
            background = roundedBg(palette.surface, 14, palette.border)
            setPadding(dp(10), dp(10), dp(10), dp(10))
        }
        val modesRow = row()
        trackpad = switch("虚拟鼠标").apply {
            setOnCheckedChangeListener { _, _ -> releaseContact() }
        }
        modesRow.addView(trackpad, LinearLayout.LayoutParams(0, -2, 1f))
        modesRow.addView(pillButton("左键", palette.surface2, palette.text, palette.borderStrong) { click(1) }, marginEnd(6))
        modesRow.addView(pillButton("右键", palette.surface2, palette.text, palette.borderStrong) { click(2) })
        controls.addView(modesRow, marginBottom(8))
        val wheel = row()
        wheel.addView(
            pillButton("向上滚动", palette.surface2, palette.text, palette.borderStrong) { scroll(120) },
            LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(6) }
        )
        wheel.addView(
            pillButton("向下滚动", palette.surface2, palette.text, palette.borderStrong) { scroll(-120) },
            LinearLayout.LayoutParams(0, -2, 1f)
        )
        controls.addView(wheel, marginBottom(8))
        val typing = row()
        textInput = field("向电脑输入文字", InputType.TYPE_CLASS_TEXT)
        typing.addView(textInput, LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(8) })
        typing.addView(pillButton("发送", palette.brand, Color.WHITE, palette.brand) {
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
        applySystemBars()
        book.recoveryNotice?.let { Toast.makeText(this, it, Toast.LENGTH_LONG).show() }
        lanDiscovery = getSystemService(NsdManager::class.java)?.let { manager ->
            LanDeviceDiscovery(manager) { hosts ->
                discoveredHosts = hosts
                refreshDevices()
            }
        }
        selectTab(activeTab.coerceIn(0, 2))
        refreshDevices()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        outState.putInt(KEY_ACTIVE_TAB, activeTab)
    }

    private fun selectTab(index: Int) {
        activeTab = index.coerceIn(0, 2)
        getSharedPreferences(PREFS_NAME, MODE_PRIVATE).edit().putInt(KEY_ACTIVE_TAB, activeTab).apply()
        tabDevicesPage.visibility = if (activeTab == 0) View.VISIBLE else View.GONE
        tabAssistPage.visibility = if (activeTab == 1) View.VISIBLE else View.GONE
        tabSettingsPage.visibility = if (activeTab == 2) View.VISIBLE else View.GONE
        tabButtons.forEachIndexed { idx, btn ->
            val selected = idx == activeTab
            btn.background = roundedBg(if (selected) palette.brandSoft else Color.TRANSPARENT, 11, Color.TRANSPARENT)
            btn.setTextColor(if (selected) palette.brand else palette.text2)
        }
    }

    private fun applySystemBars() {
        @Suppress("DEPRECATION")
        window.statusBarColor = palette.bg
        @Suppress("DEPRECATION")
        window.navigationBarColor = palette.bg
        if (Build.VERSION.SDK_INT >= 30) {
            val flags = if (palette.isLight) {
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            } else 0
            window.insetsController?.setSystemBarsAppearance(
                flags,
                WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS or WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
            )
        }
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

    override fun onResume() {
        super.onResume()
        viewerForeground = true
        refreshDevices()
        lanDiscovery?.start()
    }

    override fun onPause() {
        releaseContact()
        viewerForeground = false
        lanDiscovery?.stop()
        discoveredHosts = emptyList()
        super.onPause()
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
        if (requestCode == 411 || requestCode == 412) {
            if (resultCode != RESULT_OK || data == null) return
            executor.execute {
                val decoded = runCatching {
                    val image = if (requestCode == 411) {
                        if (Build.VERSION.SDK_INT >= 33) data.getParcelableExtra("data", Bitmap::class.java)
                        else data.getParcelableExtra<Bitmap>("data")
                    } else {
                        val uri = data.data ?: error("没有选中图片")
                        val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                        contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, options) }
                        val maxSize = maxOf(options.outWidth, options.outHeight)
                        require(maxSize > 0) { "图片无法读取" }
                        options.inSampleSize = 1
                        while (maxSize / options.inSampleSize > 1600) options.inSampleSize *= 2
                        options.inJustDecodeBounds = false
                        contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, options) }
                    } ?: error("相机没有返回照片")
                    decodePairingQr(image)
                }
                runOnUiThread {
                    if (isFinishing || isDestroyed || attempt != null) return@runOnUiThread
                    decoded.onSuccess { request ->
                        AlertDialog.Builder(this).setTitle("绑定 ${request.getString("name")}")
                            .setMessage(request.getString("address"))
                            .setPositiveButton("配对并连接") { _, _ -> start(request) }
                            .setNegativeButton("取消", null).show()
                    }.onFailure {
                        Toast.makeText(this, "无法读取 Strata 配对二维码，请使用清晰近照重试", Toast.LENGTH_LONG).show()
                    }
                }
            }
            return
        }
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
                    setTextColor(palette.text2)
                    setPadding(dp(2), 0, dp(2), dp(8))
                })
            }
            assistPanel.addView(primaryButton("发起屏幕共享") { requestScreenSharing() })
            return
        }
        val stateBadge = when {
            current.controlling -> "允许远程操作"
            current.sharing -> "仅观看"
            else -> "等待批准"
        }
        val stateColor = when {
            current.controlling -> palette.amber
            current.sharing -> palette.green
            else -> palette.brand
        }
        val stateBg = when {
            current.controlling -> palette.amberSoft
            current.sharing -> palette.greenSoft
            else -> palette.brandSoft
        }
        val banner = row().apply {
            background = roundedBg(stateBg, 10, Color.TRANSPARENT)
            setPadding(dp(12), dp(8), dp(12), dp(8))
        }
        banner.addView(TextView(this).apply {
            text = current.message
            textSize = 13f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(stateColor)
        }, LinearLayout.LayoutParams(0, -2, 1f))
        banner.addView(TextView(this).apply {
            text = stateBadge
            textSize = 11f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(stateColor)
            background = roundedBg(palette.surface, 99, stateColor)
            setPadding(dp(8), dp(2), dp(8), dp(2))
        })
        assistPanel.addView(banner, marginBottom(8))
        if (!current.sharing && current.address.isNotEmpty()) {
            assistPanel.addView(TextView(this).apply {
                text = "地址：${current.address}\n设备指纹：${current.fingerprint}\n本次验证码：${current.pin}"
                textSize = 13f
                typeface = Typeface.MONOSPACE
                setTextColor(palette.text)
                setLineSpacing(dp(3).toFloat(), 1f)
                background = roundedBg(palette.surface2, 11, palette.border)
                setPadding(dp(12), dp(10), dp(12), dp(10))
                setTextIsSelectable(true)
            }, marginBottom(8))
        }
        current.requestId?.let { request ->
            val reqCard = column().apply {
                background = roundedBg(palette.brandSoft, 12, palette.brand)
                setPadding(dp(12), dp(10), dp(12), dp(10))
            }
            reqCard.addView(TextView(this).apply {
                text = "${current.helper} 请求观看屏幕"
                textSize = 13.5f
                setTypeface(Typeface.DEFAULT_BOLD)
                setTextColor(palette.text)
                setPadding(0, 0, 0, dp(8))
            })
            val actions = row()
            actions.addView(
                pillButton("仅允许观看", palette.green, Color.WHITE, palette.green) { AssistCaptureService.answer(request, true) },
                LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(8) }
            )
            actions.addView(
                pillButton("拒绝", palette.surface2, palette.text2, palette.borderStrong) { AssistCaptureService.answer(request, false) },
                LinearLayout.LayoutParams(0, -2, 1f)
            )
            reqCard.addView(actions)
            assistPanel.addView(reqCard, marginBottom(8))
        }
        if (current.sharing && current.inputPossible) {
            val ctrlBtn = if (current.controlling) {
                pillButton("取消远程操作", palette.amberSoft, palette.amber, palette.amber) {
                    AssistCaptureService.control(false)
                }
            } else {
                pillButton("允许远程操作", palette.brandSoft, palette.brand, palette.brand) {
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
        assistPanel.addView(pillButton("停止共享", palette.redSoft, palette.red, Color.TRANSPARENT) {
            AssistCaptureService.stopSharing()
        })
    }

    private fun runSession(session: Attempt, request: JSONObject) {
        val viewer = AvcViewer()
        val audio = PcmViewerAudio()
        var audioFailed = false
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
                .put("mac", request.opt("mac"))
            update(session) {
                inputAllowed = allowed
                windowsAvailable = value.optBoolean("window_capture")
                privacyMode = value.optString("privacy").takeUnless { value.isNull("privacy") }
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
                repeat(4) {
                    val command = session.commands.poll() ?: return@repeat
                    if (command.optString("action") == "quality" && command.optBoolean("high") &&
                        viewer.selectQuality(true) == AvcQuality.STANDARD
                    ) {
                        command.put("high", false)
                        update(session) { Toast.makeText(this, "本机不支持 1080p60，已保持 720p30", Toast.LENGTH_SHORT).show() }
                    }
                    runCatching { NativeClient.command(command.toString()) }.onFailure { error ->
                        update(session) { Toast.makeText(this, error.message ?: "操作失败", Toast.LENGTH_SHORT).show() }
                    }
                }
                if (!viewerForeground || viewerMuted) runCatching { audio.close() }
                for (event in readEvents(NativeClient.poll())) {
                    when (event) {
                        is WireEvent.Video -> if (viewer.offer(event)) NativeClient.resetDecoder()
                        is WireEvent.Audio -> if (!audioFailed && viewerForeground && !viewerMuted) {
                            runCatching { audio.write(event.samples) }.onFailure {
                                audioFailed = true
                                runCatching { audio.close() }
                                update(session) {
                                    viewerAudioAvailable = false
                                    refreshViewerDrawer()
                                    Toast.makeText(this, "无法播放电脑声音", Toast.LENGTH_SHORT).show()
                                }
                            }
                        }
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
                                    val fps = viewer.fps
                                    val audioAvailable = message.optBoolean("audio") && !audioFailed
                                    val captureHwnd = message.optLong("capture_hwnd").takeUnless { it == 0L }
                                    if (!audioAvailable) runCatching { audio.close() }
                                    update(session) {
                                        if (formatChanged) {
                                            contact = false
                                            clearPresentation()
                                            status.text = "$hostLabel · 正在同步共享画面"
                                        }
                                        desktopWidth = width
                                        desktopHeight = height
                                        viewerFps = fps
                                        viewerAudioAvailable = audioAvailable
                                        activeWindow = captureHwnd
                                        fitVideo()
                                        refreshViewerDrawer()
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
                                "privacy" -> update(session) {
                                    privacyMode = message.getString("mode")
                                    refreshViewerDrawer()
                                }
                                "windows" -> update(session) {
                                    if (wantsWindowList && rendered) showWindowPicker(message.getJSONArray("windows"))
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
                                    runCatching { audio.close() }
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
            runCatching { audio.close() }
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
        windowsAvailable = false
        wantsWindowList = false
        activeWindow = null
        viewerAudioAvailable = false
        privacyMode = null
        requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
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
        refreshLanDevices(remembered)
        if (remembered.isEmpty()) {
            val emptyBox = column().apply {
                background = roundedBg(palette.surface2, 12, palette.border)
                setPadding(dp(16), dp(22), dp(16), dp(18))
                gravity = Gravity.CENTER_HORIZONTAL
            }
            emptyBox.addView(TextView(this).apply {
                text = "暂无配对记录"
                textSize = 15f
                setTypeface(Typeface.DEFAULT_BOLD)
                gravity = Gravity.CENTER
                setTextColor(palette.text)
            }, marginBottom(6))
            emptyBox.addView(TextView(this).apply {
                text = "前往「远程协助」输入电脑、手机或平板的地址、设备指纹与验证码即可快速配对连接"
                textSize = 12.5f
                gravity = Gravity.CENTER
                setTextColor(palette.text2)
            }, marginBottom(14))
            emptyBox.addView(primaryButton("前往远程协助添加设备") { selectTab(1) })
            devices.addView(emptyBox)
            return
        }
        for (host in remembered) {
            val itemCard = row().apply {
                background = roundedBg(palette.surface2, 12, palette.border)
                setPadding(dp(12), dp(10), dp(10), dp(10))
            }
            val meta = column()
            meta.addView(TextView(this).apply {
                text = host.optString("name", host.getString("address"))
                textSize = 14.5f
                setTypeface(Typeface.DEFAULT_BOLD)
                setTextColor(palette.text)
            })
            meta.addView(TextView(this).apply {
                text = host.optString("address", "")
                textSize = 11.5f
                typeface = Typeface.MONOSPACE
                setTextColor(palette.text3)
            })
            itemCard.addView(meta, LinearLayout.LayoutParams(0, -2, 1f).apply { marginEnd = dp(8) })
            itemCard.addView(pillButton("连接", palette.brand, Color.WHITE, palette.brand) {
                val saved = JSONObject(host.toString())
                val live = discoveredHosts.firstOrNull { it.fingerprint == saved.getString("fingerprint") }
                if (live != null) {
                    saved.put("address", live.address)
                    live.mac?.let { saved.put("mac", it) }
                }
                start(saved)
            }, marginEnd(6))
            itemCard.addView(pillButton("开机", palette.brandSoft, palette.brand, Color.TRANSPARENT) {
                wakeSavedHost(host)
            }, marginEnd(6))
            itemCard.addView(pillButton("移除", palette.redSoft, palette.red, Color.TRANSPARENT) {
                runCatching { book.forget(host.getString("fingerprint")) }
                    .onSuccess { refreshDevices() }
                    .onFailure { status.text = "无法移除该配对记录" }
            })
            devices.addView(itemCard, marginBottom(8))
        }
    }

    private fun refreshLanDevices(remembered: List<JSONObject>) {
        lanDevices.removeAllViews()
        val matched = remembered.map { it.getString("fingerprint") }.toSet()
        val unpaired = discoveredHosts.filter { it.fingerprint !in matched }
        if (unpaired.isEmpty()) {
            lanDevices.addView(label("暂无新的局域网设备", 12f), marginTop(4))
        }
        for (host in unpaired) {
            lanDevices.addView(pillButton("${host.name} · ${host.address}", palette.surface2, palette.text, palette.border) {
                val password = field("电脑显示的验证码", InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD)
                AlertDialog.Builder(this).setTitle(host.name).setView(password)
                    .setPositiveButton("配对并连接") { _, _ ->
                        val secret = password.text.toString().trim()
                        if (secret.isEmpty()) {
                            Toast.makeText(this, "请输入电脑显示的验证码", Toast.LENGTH_SHORT).show()
                        } else {
                            start(JSONObject().put("address", host.address).put("fingerprint", host.fingerprint)
                                .put("pin", secret).put("mac", host.mac).put("device_code", host.code))
                        }
                    }
                    .setNegativeButton("取消", null).show()
            }, marginBottom(6))
        }
    }

    @Suppress("DEPRECATION")
    private fun choosePairingQr() {
        AlertDialog.Builder(this).setTitle("扫描配对二维码")
            .setItems(arrayOf("用相机拍摄", "从相册选图")) { _, selected ->
                val intent = if (selected == 0) Intent(MediaStore.ACTION_IMAGE_CAPTURE)
                    else Intent(Intent.ACTION_GET_CONTENT).setType("image/*").addCategory(Intent.CATEGORY_OPENABLE)
                runCatching { startActivityForResult(intent, if (selected == 0) 411 else 412) }
                    .onFailure { Toast.makeText(this, "当前设备无法打开所选来源", Toast.LENGTH_SHORT).show() }
            }
            .setNegativeButton("取消", null).show()
    }

    private fun wakeSavedHost(host: JSONObject) {
        val found = discoveredHosts.firstOrNull { it.fingerprint == host.getString("fingerprint") }
        val savedMac = found?.mac ?: host.optString("mac").takeUnless { host.isNull("mac") }
        val bytes = savedMac?.let { runCatching { parseWakeMac(it) }.getOrNull() }
        if (bytes != null) {
            sendWakePacket(bytes)
            return
        }
        val mac = field("网卡 MAC，例如 00:11:22:33:44:55", InputType.TYPE_CLASS_TEXT, mono = true)
        AlertDialog.Builder(this).setTitle("添加唤醒网卡 MAC").setView(mac)
            .setPositiveButton("保存并唤醒") { _, _ ->
                val value = mac.text.toString()
                runCatching {
                    val packetMac = parseWakeMac(value)
                    book.remember(JSONObject(host.toString()).put("mac", value.trim()))
                    packetMac
                }.onSuccess { sendWakePacket(it) }.onFailure {
                    Toast.makeText(this, it.message ?: "无法保存网卡 MAC", Toast.LENGTH_SHORT).show()
                }
            }
            .setNegativeButton("取消", null).show()
    }

    private fun sendWakePacket(mac: ByteArray) {
        executor.execute {
            val result = runCatching { wakeOnLan(mac) }
            runOnUiThread {
                if (!isDestroyed) Toast.makeText(this, if (result.isSuccess) "已发送局域网唤醒包"
                    else "当前网络无法发送唤醒包", Toast.LENGTH_SHORT).show()
            }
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

    private fun installViewerRail() {
        viewerRail = pillButton("操作", palette.surface, palette.text, palette.borderStrong) {
            if (railCollapsed) {
                railCollapsed = false
                updateViewerRail()
            } else {
                setViewerDrawer(!drawerOpen)
            }
        }
        stage.addView(viewerRail, FrameLayout.LayoutParams(dp(48), dp(54), Gravity.END or Gravity.CENTER_VERTICAL))
        viewerDrawerContent = column().apply { setPadding(dp(12), dp(12), dp(12), dp(12)) }
        viewerDrawer = ScrollView(this).apply {
            background = roundedBg(palette.surface, 14, palette.borderStrong)
            isClickable = true
            isFillViewport = false
            addView(viewerDrawerContent, FrameLayout.LayoutParams(-1, -2))
        }
        val drawerWidth = min(dp(264), resources.displayMetrics.widthPixels - dp(24))
        stage.addView(viewerDrawer, FrameLayout.LayoutParams(drawerWidth, -1, Gravity.END))
        updateViewerRail()
    }

    private fun updateViewerRail() {
        main.removeCallbacks(collapseRail)
        if (!rendered) {
            railCollapsed = false
            drawerOpen = false
        }
        viewerRail.visibility = if (rendered && !drawerOpen) View.VISIBLE else View.GONE
        viewerDrawer.visibility = if (rendered && drawerOpen) View.VISIBLE else View.GONE
        viewerRail.text = if (railCollapsed) "▏" else "操作"
        viewerRail.contentDescription = if (railCollapsed) "展开右侧操作栏" else "打开控制中心"
        viewerRail.alpha = if (railCollapsed) 0.72f else 1f
        viewerRail.background = if (railCollapsed) roundedBg(Color.TRANSPARENT, 10)
            else roundedBg(palette.surface, 10, palette.borderStrong)
        if (rendered && !drawerOpen && !railCollapsed) main.postDelayed(collapseRail, 3500)
    }

    private fun setViewerDrawer(open: Boolean) {
        if (open) releaseContact()
        drawerOpen = open
        updateViewerRail()
        refreshViewerDrawer()
    }

    private fun refreshViewerDrawer() {
        if (!drawerOpen) return
        viewerDrawerContent.removeAllViews()
        viewerDrawerContent.addView(sectionHeader("控制中心", if (inputAllowed) "" else "仅观看"), marginBottom(6))
        fun action(title: String, run: () -> Unit) {
            viewerDrawerContent.addView(
                pillButton(title, palette.surface2, palette.text, palette.borderStrong, run), marginBottom(6),
            )
        }
        action("收起控制中心") { setViewerDrawer(false) }
        action("退出远控") { setViewerDrawer(false); stop() }
        action("旋转屏幕") {
            requestedOrientation = if (resources.configuration.orientation == Configuration.ORIENTATION_LANDSCAPE) {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            } else {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            }
            setViewerDrawer(false)
        }
        if (viewerAudioAvailable) {
            action(if (viewerMuted) "恢复电脑声音" else "静音电脑声音") {
                viewerMuted = !viewerMuted
                refreshViewerDrawer()
            }
        }
        val high = desktopWidth >= 1920 || viewerFps > 30
        action(if (high) "画质 · 切换 720p30" else "画质 · 请求 1080p60") {
            queueViewerCommand("quality", "high" to !high)
            setViewerDrawer(false)
        }
        if (inputAllowed && privacyMode != null) {
            val dark = privacyMode != "off"
            action(if (dark) "解除电脑隐私屏" else "开启电脑隐私黑屏") {
                queueViewerCommand("privacy", "enabled" to !dark)
            }
        }
        if (windowsAvailable) {
            action(if (activeWindow == null) "窗口全屏" else "切换采集窗口") { requestCaptureWindows() }
            if (activeWindow != null) {
                action("恢复整个桌面") {
                    queueViewerCommand("select_window", "hwnd" to JSONObject.NULL)
                    setViewerDrawer(false)
                }
            }
        }
        if (windowsAvailable && inputAllowed) {
            action("Windows 系统快捷键") { showSystemShortcuts() }
        }
    }

    private fun queueViewerCommand(action: String, vararg args: Pair<String, Any>): Boolean {
        val session = attempt ?: return false
        if (!rendered || session.stop.get()) return false
        val command = JSONObject().put("action", action).apply { args.forEach { (name, value) -> put(name, value) } }
        if (session.commands.offer(command)) return true
        Toast.makeText(this, "当前操作较多，请稍后重试", Toast.LENGTH_SHORT).show()
        return false
    }

    private fun requestCaptureWindows() {
        val session = attempt ?: return
        if (wantsWindowList || !queueViewerCommand("list_windows")) return
        wantsWindowList = true
        main.postDelayed({
            if (attempt === session && wantsWindowList) {
                wantsWindowList = false
                Toast.makeText(this, "未收到窗口列表，请重试", Toast.LENGTH_SHORT).show()
            }
        }, 5000)
    }

    private fun showWindowPicker(windows: JSONArray) {
        wantsWindowList = false
        val available = (0 until windows.length()).map { windows.getJSONObject(it) }
        val labels = available.map { window ->
            "${window.getString("title")} · ${window.optString("process_name")} · ${window.getInt("width")}×${window.getInt("height")}"
        }.toTypedArray()
        val dialog = AlertDialog.Builder(this).setTitle("选择电脑窗口").setNegativeButton("取消", null)
        if (labels.isEmpty()) {
            dialog.setMessage("当前没有可采集的窗口")
        } else {
            dialog.setItems(labels) { _, index ->
                queueViewerCommand("select_window", "hwnd" to available[index].getLong("hwnd"))
                setViewerDrawer(false)
            }
        }
        dialog.show()
    }

    private fun showSystemShortcuts() {
        val shortcuts = listOf(
            "切换应用 · Alt+Tab" to listOf(0x38 to false, 0x0f to false),
            "任务视图 · Win+Tab" to listOf(0x5b to true, 0x0f to false),
            "显示桌面 · Win+D" to listOf(0x5b to true, 0x20 to false),
        )
        AlertDialog.Builder(this).setTitle("Windows 系统快捷键")
            .setItems(shortcuts.map { it.first }.toTypedArray()) { _, index ->
                if (!rendered || !inputAllowed) return@setItems
                val keys = shortcuts[index].second
                fun key(scan: Int, extended: Boolean, down: Boolean) =
                    event("KeyEvent", "vk" to 0, "scancode" to scan, "down" to down, "extended" to extended)
                val events = keys.map { (scan, ext) -> key(scan, ext, true) } +
                    keys.asReversed().map { (scan, ext) -> key(scan, ext, false) }
                sendEvents(*events.toTypedArray())
                setViewerDrawer(false)
            }
            .setNegativeButton("取消", null).show()
    }

    private fun updateViewerControls() {
        updateViewerRail()
        refreshViewerDrawer()
        controls.visibility = if (rendered && inputAllowed) View.VISIBLE else View.GONE
        mark.visibility = if (rendered && !inputAllowed) View.VISIBLE else View.GONE
        if (mark.visibility != View.VISIBLE) {
            markup.clear()
            markup.marking = false
            mark.text = "本机标注"
            mark.background = roundedBg(palette.surface2, 10, palette.borderStrong)
            mark.setTextColor(palette.text)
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
        background = roundedBg(palette.surface, 16, palette.border)
        setPadding(dp(14), dp(14), dp(14), dp(14))
    }

    private fun sectionHeader(title: String, hint: String) = row().apply {
        setPadding(dp(2), 0, dp(2), dp(10))
        addView(TextView(this@MainActivity).apply {
            text = title
            textSize = 15f
            setTypeface(Typeface.DEFAULT_BOLD)
            setTextColor(palette.text)
        }, LinearLayout.LayoutParams(0, -2, 1f))
        addView(TextView(this@MainActivity).apply {
            text = hint
            textSize = 11.5f
            setTextColor(palette.text3)
        })
    }

    private fun label(text: String, size: Float = 14f) = TextView(this).apply {
        this.text = text; textSize = size; setTextColor(palette.text); setPadding(dp(3), dp(8), dp(3), dp(8))
    }

    private fun primaryButton(text: String, action: () -> Unit) =
        pillButton(text, palette.brand, Color.WHITE, palette.brand, action).apply {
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
        setTextColor(palette.text)
        setPadding(dp(2), dp(6), dp(2), dp(6))
        thumbTintList = ColorStateList.valueOf(if (palette.isLight) Color.WHITE else palette.text)
        trackTintList = ColorStateList(
            arrayOf(intArrayOf(android.R.attr.state_checked), intArrayOf()),
            intArrayOf(palette.brand, palette.borderStrong)
        )
    }

    private fun field(hint: String, type: Int, mono: Boolean = false) = EditText(this).apply {
        this.hint = hint
        inputType = type
        setSingleLine(true)
        textSize = 13.5f
        if (mono) typeface = Typeface.MONOSPACE
        setTextColor(palette.text)
        setHintTextColor(palette.text3)
        background = roundedBg(palette.surface2, 10, palette.border)
        setPadding(dp(12), dp(10), dp(12), dp(10))
    }

    private fun resolvePalette(mode: String): ThemePalette {
        val systemNight = (resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES
        val useLight = when (mode) {
            THEME_LIGHT -> true
            THEME_DARK -> false
            else -> !systemNight
        }
        return if (useLight) LIGHT_PALETTE else DARK_PALETTE
    }

    private data class ThemePalette(
        val isLight: Boolean,
        val bg: Int,
        val surface: Int,
        val surface2: Int,
        val border: Int,
        val borderStrong: Int,
        val text: Int,
        val text2: Int,
        val text3: Int,
        val brand: Int,
        val brandSoft: Int,
        val green: Int,
        val greenSoft: Int,
        val amber: Int,
        val amberSoft: Int,
        val red: Int,
        val redSoft: Int,
    )

    companion object {
        private const val PREFS_NAME = "strata_ui_prefs"
        private const val KEY_THEME_MODE = "theme_mode"
        private const val KEY_ACTIVE_TAB = "active_tab"
        private const val KEY_HIGH_QUALITY = "high_quality"
        private const val KEY_USE_RELAY = "use_relay"
        private const val THEME_SYSTEM = "system"
        private const val THEME_LIGHT = "light"
        private const val THEME_DARK = "dark"
        private val COLOR_STAGE = Color.rgb(9, 12, 18)

        private val LIGHT_PALETTE = ThemePalette(
            isLight = true,
            bg = Color.rgb(245, 247, 251),
            surface = Color.rgb(255, 255, 255),
            surface2 = Color.rgb(247, 249, 252),
            border = Color.rgb(229, 233, 240),
            borderStrong = Color.rgb(213, 220, 232),
            text = Color.rgb(20, 24, 33),
            text2 = Color.rgb(90, 101, 122),
            text3 = Color.rgb(140, 151, 172),
            brand = Color.rgb(0, 122, 255),
            brandSoft = Color.argb(26, 0, 122, 255),
            green = Color.rgb(16, 185, 129),
            greenSoft = Color.argb(30, 16, 185, 129),
            amber = Color.rgb(217, 119, 6),
            amberSoft = Color.argb(34, 245, 158, 11),
            red = Color.rgb(239, 68, 68),
            redSoft = Color.argb(28, 239, 68, 68),
        )

        private val DARK_PALETTE = ThemePalette(
            isLight = false,
            bg = Color.rgb(17, 21, 32),
            surface = Color.rgb(26, 31, 46),
            surface2 = Color.rgb(33, 39, 56),
            border = Color.argb(26, 255, 255, 255),
            borderStrong = Color.argb(46, 255, 255, 255),
            text = Color.rgb(241, 245, 250),
            text2 = Color.rgb(154, 165, 184),
            text3 = Color.rgb(104, 116, 138),
            brand = Color.rgb(59, 130, 246),
            brandSoft = Color.argb(42, 59, 130, 246),
            green = Color.rgb(16, 185, 129),
            greenSoft = Color.argb(42, 16, 185, 129),
            amber = Color.rgb(245, 158, 11),
            amberSoft = Color.argb(42, 245, 158, 11),
            red = Color.rgb(248, 113, 113),
            redSoft = Color.argb(42, 248, 113, 113),
        )
    }
}
