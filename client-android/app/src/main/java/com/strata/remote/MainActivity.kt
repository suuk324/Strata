package com.strata.remote

import android.Manifest
import android.app.PictureInPictureParams
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
import android.util.Rational
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import com.strata.remote.ui.screens.MainAppScaffold
import com.strata.remote.ui.screens.StreamWorkspaceScreen
import com.strata.remote.ui.theme.StrataTheme

class MainActivity : ComponentActivity() {
    private lateinit var sessionManager: StrataSessionManager
    private var launchingSystemPrompt: Boolean = false

    private val notifPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { _ ->
        launchingSystemPrompt = false
        launchMediaProjectionPrompt()
    }

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
        launchingSystemPrompt = false
        val data = result.data
        if (result.resultCode == RESULT_OK && data != null) {
            val intent = Intent(this, AssistCaptureService::class.java).apply {
                putExtra("capture_code", result.resultCode)
                putExtra("capture_grant", data)
            }
            ContextCompat.startForegroundService(this, intent)
            sessionManager.showToast("已开启本机屏幕协助共享")
        } else {
            sessionManager.showToast("未授予屏幕录制权限")
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        sessionManager = StrataSessionManager(applicationContext)

        setContent {
            val settings by sessionManager.settings.collectAsState()
            val sessionSnap by sessionManager.session.collectAsState()
            val orientationState by sessionManager.orientationState.collectAsState()
            val toastMsg by sessionManager.toastMessage.collectAsState()
            val snackbarHostState = remember { SnackbarHostState() }

            LaunchedEffect(toastMsg) {
                val msg = toastMsg
                if (!msg.isNullOrBlank()) {
                    sessionManager.consumeToast()
                    snackbarHostState.showSnackbar(msg)
                }
            }

            LaunchedEffect(
                sessionSnap.active,
                sessionSnap.inPipMode,
                sessionSnap.videoWidth,
                sessionSnap.videoHeight,
                settings.autoEnterPip,
            ) {
                updateAutoPipParams()
            }

            LaunchedEffect(
                sessionSnap.active,
                sessionSnap.inPipMode,
                orientationState.mode,
                orientationState.isLocked,
                orientationState.isLandscape,
                orientationState.landscapeFlipped180,
            ) {
                applyRequestedOrientation(sessionSnap.active, sessionSnap.inPipMode, orientationState)
            }

            StrataTheme(preference = settings.themePreference) {
                Box(modifier = Modifier.fillMaxSize()) {
                    if (sessionSnap.active) {
                        StreamWorkspaceScreen(
                            manager = sessionManager,
                            onExitToHome = { sessionManager.disconnectSession() },
                            onEnterPip = { enterStreamPiP() },
                        )
                    } else {
                        MainAppScaffold(
                            manager = sessionManager,
                            onRequestStartAssistCapture = ::startAssistCaptureFlow,
                        )
                    }

                    SnackbarHost(
                        hostState = snackbarHostState,
                        modifier = Modifier
                            .align(Alignment.BottomCenter)
                            .padding(bottom = 24.dp, start = 16.dp, end = 16.dp),
                    )
                }
            }
        }
    }

    private fun startAssistCaptureFlow() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val granted = ContextCompat.checkSelfPermission(
                this,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
            if (!granted) {
                launchingSystemPrompt = true
                runCatching { notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS) }
                    .onFailure { launchingSystemPrompt = false }
                return
            }
        }
        launchMediaProjectionPrompt()
    }

    private fun launchMediaProjectionPrompt() {
        launchingSystemPrompt = true
        runCatching {
            val mgr = getSystemService(MediaProjectionManager::class.java)
            projectionLauncher.launch(mgr.createScreenCaptureIntent())
        }.onFailure {
            launchingSystemPrompt = false
        }
    }

    fun enterStreamPiP(): Boolean {
        if (!::sessionManager.isInitialized) return false
        val snap = sessionManager.session.value
        if (!snap.active || isInPictureInPictureMode) return false
        sessionManager.releaseAllInputs()
        return runCatching {
            enterPictureInPictureMode(buildPipParams(snap.videoWidth, snap.videoHeight))
        }.getOrDefault(false)
    }

    private fun updateAutoPipParams() {
        if (!::sessionManager.isInitialized) return
        val snap = sessionManager.session.value
        val params = buildPipParams(snap.videoWidth, snap.videoHeight)
        runCatching { setPictureInPictureParams(params) }
    }

    private fun buildPipParams(videoWidth: Int, videoHeight: Int): PictureInPictureParams {
        val ratio = computeClampedPipAspectRatio(videoWidth, videoHeight)
        val builder = PictureInPictureParams.Builder().setAspectRatio(ratio)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val autoEnter = ::sessionManager.isInitialized &&
                sessionManager.session.value.active &&
                sessionManager.settings.value.autoEnterPip &&
                !launchingSystemPrompt
            builder.setAutoEnterEnabled(autoEnter)
            builder.setSeamlessResizeEnabled(true)
        }
        return builder.build()
    }

    private fun computeClampedPipAspectRatio(videoWidth: Int, videoHeight: Int): Rational {
        if (videoWidth <= 0 || videoHeight <= 0) return Rational(16, 9)
        val raw = videoWidth.toFloat() / videoHeight.toFloat()
        return when {
            !raw.isFinite() -> Rational(16, 9)
            raw < 0.42f -> Rational(42, 100)
            raw > 2.39f -> Rational(239, 100)
            else -> Rational(videoWidth, videoHeight)
        }
    }

    private fun applyRequestedOrientation(
        active: Boolean,
        inPip: Boolean,
        orient: StreamOrientationState,
    ) {
        if (inPip) return
        val desired = if (!active) {
            ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
        } else if (!orient.isLocked && orient.mode == StreamOrientationMode.FOLLOW_GRAVITY) {
            ActivityInfo.SCREEN_ORIENTATION_SENSOR
        } else if (orient.isLandscape) {
            if (orient.isLocked) {
                if (orient.landscapeFlipped180) {
                    ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE
                } else {
                    ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                }
            } else {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
            }
        } else {
            if (orient.isLocked) {
                ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
            } else {
                ActivityInfo.SCREEN_ORIENTATION_SENSOR_PORTRAIT
            }
        }
        if (requestedOrientation != desired) {
            requestedOrientation = desired
        }
    }

    override fun onStart() {
        super.onStart()
        if (::sessionManager.isInitialized) {
            sessionManager.videoDecoder.setDecodeSuspended(false)
        }
    }

    override fun onResume() {
        super.onResume()
        launchingSystemPrompt = false
        if (::sessionManager.isInitialized) {
            if (sessionManager.appUpdater.state.value is AppUpdateState.NeedsInstallPermission &&
                packageManager.canRequestPackageInstalls()
            ) {
                sessionManager.appUpdater.retryInstallIfReady()
            }
            val inPip = isInPictureInPictureMode
            sessionManager.setInPipMode(inPip)
            sessionManager.setForegroundActive(!inPip)
            sessionManager.videoDecoder.setDecodeSuspended(false)
            updateAutoPipParams()
            if (sessionManager.session.value.active) {
                sessionManager.videoDecoder.resetForRecovery()
                sessionManager.requestKeyframe(forceIdr = true)
            }
        }
    }

    override fun onPause() {
        if (::sessionManager.isInitialized) {
            sessionManager.releaseAllInputs()
            sessionManager.setForegroundActive(false)
            if (isInPictureInPictureMode) {
                sessionManager.videoDecoder.setDecodeSuspended(false)
            }
        }
        super.onPause()
    }

    override fun onStop() {
        if (::sessionManager.isInitialized) {
            sessionManager.releaseAllInputs()
            if (!isInPictureInPictureMode && !isChangingConfigurations) {
                sessionManager.videoDecoder.setDecodeSuspended(true)
            }
        }
        super.onStop()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!::sessionManager.isInitialized) return
        if (!hasFocus) {
            sessionManager.releaseAllInputs()
        } else {
            sessionManager.syncPointerCapture()
        }
    }

    override fun onUserLeaveHint() {
        super.onUserLeaveHint()
        if (!::sessionManager.isInitialized) return
        sessionManager.releaseAllInputs()
        if (launchingSystemPrompt) return
        val snap = sessionManager.session.value
        val autoPip = sessionManager.settings.value.autoEnterPip
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && snap.active && autoPip && !isInPictureInPictureMode) {
            enterStreamPiP()
        }
    }

    override fun onPictureInPictureModeChanged(
        isInPictureInPictureMode: Boolean,
        newConfig: Configuration,
    ) {
        super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
        if (!::sessionManager.isInitialized) return
        sessionManager.releaseAllInputs()
        sessionManager.setInPipMode(isInPictureInPictureMode)
        if (isInPictureInPictureMode) {
            sessionManager.setForegroundActive(false)
            sessionManager.videoDecoder.setDecodeSuspended(false)
        } else {
            val resumed = lifecycle.currentState.isAtLeast(androidx.lifecycle.Lifecycle.State.RESUMED)
            sessionManager.setForegroundActive(resumed)
            sessionManager.videoDecoder.setDecodeSuspended(false)
            if (resumed && sessionManager.session.value.active) {
                sessionManager.videoDecoder.resetForRecovery()
                sessionManager.requestKeyframe(forceIdr = true)
            }
        }
    }

    override fun onDestroy() {
        if (::sessionManager.isInitialized) {
            sessionManager.shutdown()
        }
        super.onDestroy()
    }
}
