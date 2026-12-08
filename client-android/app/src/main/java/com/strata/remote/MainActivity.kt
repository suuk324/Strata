package com.strata.remote

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Bundle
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

    private val notifPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission(),
    ) { _ ->
        launchMediaProjectionPrompt()
    }

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult(),
    ) { result ->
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
            val toastMsg by sessionManager.toastMessage.collectAsState()
            val snackbarHostState = remember { SnackbarHostState() }

            LaunchedEffect(toastMsg) {
                val msg = toastMsg
                if (!msg.isNullOrBlank()) {
                    sessionManager.consumeToast()
                    snackbarHostState.showSnackbar(msg)
                }
            }

            StrataTheme(preference = settings.themePreference) {
                Box(modifier = Modifier.fillMaxSize()) {
                    if (sessionSnap.active) {
                        StreamWorkspaceScreen(
                            manager = sessionManager,
                            onExitToHome = { sessionManager.disconnectSession() },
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
                notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
                return
            }
        }
        launchMediaProjectionPrompt()
    }

    private fun launchMediaProjectionPrompt() {
        val mgr = getSystemService(MediaProjectionManager::class.java)
        projectionLauncher.launch(mgr.createScreenCaptureIntent())
    }

    override fun onResume() {
        super.onResume()
        if (::sessionManager.isInitialized && sessionManager.session.value.active) {
            sessionManager.videoDecoder.resetForRecovery()
            sessionManager.requestKeyframe(forceIdr = true)
        }
    }

    override fun onDestroy() {
        if (::sessionManager.isInitialized) {
            sessionManager.shutdown()
        }
        super.onDestroy()
    }
}
