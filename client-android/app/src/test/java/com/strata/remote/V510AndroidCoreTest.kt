package com.strata.remote

import android.media.MediaCodecInfo
import android.view.KeyEvent
import android.view.MotionEvent
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File
import java.nio.file.Files
import java.security.MessageDigest
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class V510AndroidCoreTest {
    @Test
    fun networkMonitorIgnoresTransientLostAndSupportsUnvalidatedLan() {
        val triggers = AtomicInteger(0)
        val debouncer = NetworkChangeDebouncer(debounceMs = 60L) {
            triggers.incrementAndGet()
        }
        try {
            debouncer.onSnapshot("wifi|wlan0|192.168.1.50")
            assertEquals("wifi|wlan0|192.168.1.50", debouncer.currentBaseline())

            // Transient loss/none/unsatisfied must never overwrite baseline or trigger reconnect.
            debouncer.onSnapshot("lost")
            debouncer.onSnapshot("none")
            debouncer.onSnapshot("unsatisfied")
            Thread.sleep(120L)
            assertEquals("wifi|wlan0|192.168.1.50", debouncer.currentBaseline())
            assertEquals(0, triggers.get())

            // Genuine network transition triggers exactly once after debounce.
            debouncer.onSnapshot("cell|rmnet0|10.0.0.2")
            Thread.sleep(140L)
            assertEquals(1, triggers.get())
            assertEquals("cell|rmnet0|10.0.0.2", debouncer.currentBaseline())
        } finally {
            debouncer.shutdown()
        }

        // Bouncing back within debounce window cancels pending callback.
        val bounceLatch = CountDownLatch(1)
        val bounceTriggers = AtomicInteger(0)
        val bouncer = NetworkChangeDebouncer(debounceMs = 150L) {
            bounceTriggers.incrementAndGet()
            bounceLatch.countDown()
        }
        try {
            bouncer.onSnapshot("wifi|wlan0|192.168.1.50")
            bouncer.onSnapshot("cell|rmnet0|10.0.0.2")
            bouncer.onSnapshot("wifi|wlan0|192.168.1.50")
            assertFalse(bounceLatch.await(220L, TimeUnit.MILLISECONDS))
            assertEquals(0, bounceTriggers.get())
        } finally {
            bouncer.shutdown()
        }

        // Local Wi-Fi / Ethernet is usable even before Internet validation; cellular requires validation.
        assertTrue(NetworkFingerprint.isUsableNetwork(hasInternet = true, isValidated = false, isWifiOrEthernet = true))
        assertFalse(NetworkFingerprint.isUsableNetwork(hasInternet = true, isValidated = false, isWifiOrEthernet = false))
        assertTrue(NetworkFingerprint.isUsableNetwork(hasInternet = true, isValidated = true, isWifiOrEthernet = false))
        assertFalse(NetworkFingerprint.isUsableNetwork(hasInternet = false, isValidated = true, isWifiOrEthernet = true))
    }

    @Test
    fun protocolScenePresetIdsAndManualEd25519TargetMatchContract() {
        assertEquals("5g_saver", ScenePreset.CELLULAR_5G.id)
        assertEquals("h264", ScenePreset.CELLULAR_5G.codec)
        assertEquals(4_500, ScenePreset.CELLULAR_5G.bitrateKbps)
        assertEquals(30, ScenePreset.CELLULAR_5G.fps)
        assertEquals(1280, ScenePreset.CELLULAR_5G.width)
        assertEquals(720, ScenePreset.CELLULAR_5G.height)
        assertEquals("game_120hz", ScenePreset.GAME_120.id)

        val target = ActiveConnectionTarget.ManualHost(
            host = "192.168.50.10",
            port = 55000,
            pin = "123456",
            ed25519Hex = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
            headless = false,
        )
        assertEquals("192.168.50.10", target.host)
        assertEquals(64, target.ed25519Hex.length)
    }

    @Test
    fun directTouchActionPointerUpTransfersPrimaryWithoutStuckButton() {
        val binaryPackets = mutableListOf<ByteArray>()
        val reliableBatches = mutableListOf<List<BinaryInputItem>>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = { binaryPackets += it },
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { _, _, _ -> },
            sendReliableInput = { reliableBatches += it },
        ).apply {
            touchMode = TouchControlMode.DIRECT_TOUCH
            videoWidth = 1920
            videoHeight = 1080
            viewWidth = 1920f
            viewHeight = 1080f
        }

        // Primary pointer down -> defers LEFT press until drag threshold or tap commit on UP.
        assertTrue(
            controller.handleDirectTouchStep(
                actionMasked = MotionEvent.ACTION_DOWN,
                actionIndex = 0,
                pointers = listOf(TouchPointerPoint(id = 10, x = 200f, y = 200f)),
                eventTimeMs = 1000L,
            ),
        )
        assertEquals(0, binaryPackets.size)

        // Single-finger drag (> 10px) commits LEFT button down cleanly from original down position.
        assertTrue(
            controller.handleDirectTouchStep(
                actionMasked = MotionEvent.ACTION_MOVE,
                actionIndex = 0,
                pointers = listOf(TouchPointerPoint(id = 10, x = 230f, y = 200f)),
                eventTimeMs = 1012L,
            ),
        )
        assertTrue(
            reliableBatches.last().any {
                it is BinaryInputItem.MouseButton && it.button == MouseBtn.LEFT && it.down
            },
        )

        // Second finger down -> releases LEFT button reliably before 2-finger gesture.
        assertTrue(
            controller.handleDirectTouchStep(
                actionMasked = MotionEvent.ACTION_POINTER_DOWN,
                actionIndex = 1,
                pointers = listOf(
                    TouchPointerPoint(id = 10, x = 230f, y = 200f),
                    TouchPointerPoint(id = 20, x = 600f, y = 400f),
                ),
                eventTimeMs = 1020L,
            ),
        )
        assertTrue(
            reliableBatches.flatten().any {
                it is BinaryInputItem.MouseButton && it.button == MouseBtn.LEFT && !it.down
            },
        )

        // Primary pointer (index 0) lifts while secondary (id=20) remains on screen.
        binaryPackets.clear()
        assertTrue(
            controller.handleDirectTouchStep(
                actionMasked = MotionEvent.ACTION_POINTER_UP,
                actionIndex = 0,
                pointers = listOf(
                    TouchPointerPoint(id = 10, x = 230f, y = 200f),
                    TouchPointerPoint(id = 20, x = 600f, y = 400f),
                ),
                eventTimeMs = 1100L,
            ),
        )
        // Quick 2-finger release emits RIGHT click; subsequent move on remaining finger id=20 stays safe.
        assertTrue(binaryPackets.isNotEmpty())
        binaryPackets.clear()
        assertTrue(
            controller.handleDirectTouchStep(
                actionMasked = MotionEvent.ACTION_MOVE,
                actionIndex = 0,
                pointers = listOf(TouchPointerPoint(id = 20, x = 640f, y = 440f)),
                eventTimeMs = 1120L,
            ),
        )
        // Left button was released on multi-finger, so moving remaining pointer does not drag with stuck LEFT.
        assertEquals(0, binaryPackets.size)
    }

    @Test
    fun gamepadL2R2AndNeutralSuppressionWorkCorrectly() {
        val packets = mutableListOf<ByteArray>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = { packets += it },
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { _, _, _ -> },
        )

        assertTrue(controller.handleGamepadKeyStep(KeyEvent.KEYCODE_BUTTON_L2, isDown = true))
        assertArrayEquals(
            InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.GamepadState(0, 255, 0, 0, 0, 0, 0))),
            packets.last(),
        )

        assertTrue(controller.handleGamepadKeyStep(KeyEvent.KEYCODE_BUTTON_R2, isDown = true))
        assertArrayEquals(
            InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.GamepadState(0, 255, 255, 0, 0, 0, 0))),
            packets.last(),
        )

        assertTrue(controller.handleGamepadKeyStep(KeyEvent.KEYCODE_BUTTON_L2, isDown = false))
        assertTrue(controller.handleGamepadKeyStep(KeyEvent.KEYCODE_BUTTON_R2, isDown = false))
        assertArrayEquals(
            InputBinaryCodec.encodeBatch(listOf(BinaryInputItem.GamepadState(0, 0, 0, 0, 0, 0, 0))),
            packets.last(),
        )

        // Neutral state is sent once; repeated neutral actions are suppressed.
        val countBefore = packets.size
        assertTrue(controller.handleGamepadKeyStep(KeyEvent.KEYCODE_BUTTON_L2, isDown = false))
        assertEquals(countBefore, packets.size)
    }

    @Test
    fun hardwareKeyboardCmdMapsToWinFnEscAndReleaseAllInputs() {
        val binaryPackets = mutableListOf<ByteArray>()
        val reliableBatches = mutableListOf<List<BinaryInputItem>>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = { binaryPackets += it },
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { _, _, _ -> },
            sendReliableInput = { reliableBatches += it },
        )

        // Isolated Meta down is deferred so pressing Cmd+. doesn't pop Start menu.
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_META_LEFT, isDown = true))
        assertEquals(0, binaryPackets.size)

        // Cmd + . sends Esc directly instead of Win.
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_PERIOD, isDown = true))
        assertTrue(
            reliableBatches.last().any {
                it is BinaryInputItem.Key && it.vk == 0x1B && it.down
            },
        )
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_PERIOD, isDown = false))
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_META_LEFT, isDown = false))

        // Cmd + C promotes deferred Left Win + C chord.
        binaryPackets.clear()
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_META_LEFT, isDown = true))
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_C, isDown = true))
        assertTrue(binaryPackets.isNotEmpty())

        // Fn maps to Esc when fnMapsToEsc = true.
        assertTrue(controller.handleHardwareKeyStep(KeyEvent.KEYCODE_FUNCTION, isDown = true))

        // releaseAllInputs releases all held keys reliably.
        reliableBatches.clear()
        controller.releaseAllInputs()
        val releasedVks = reliableBatches.flatten()
            .filterIsInstance<BinaryInputItem.Key>()
            .filter { !it.down }
            .map { it.vk }
        assertTrue(releasedVks.contains(0x5B))
        assertTrue(releasedVks.contains(0x43))
        assertTrue(releasedVks.contains(0x1B))
    }

    @Test
    fun decoderWatchdogYuv444FallbackAndStrictHdr10Profile() {
        // Strict HDR10 check must reject generic Main10 (10-bit SDR) and allow HDR10 / HDR10+.
        assertFalse(VideoDecoderCapabilities.isHdr10Profile(MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10))
        assertTrue(VideoDecoderCapabilities.isHdr10Profile(MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10))
        assertTrue(VideoDecoderCapabilities.isHdr10Profile(MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10Plus))

        var fakeNow = 1000L
        val watchdog = DecoderWatchdogState { fakeNow }

        // Backoff intervals [650, 1100, 1800] while waitingForKeyframe == true.
        assertEquals(650L, watchdog.currentRetryIntervalMs())
        assertTrue(watchdog.shouldRetryKeyframe())
        assertEquals(1100L, watchdog.currentRetryIntervalMs())
        assertFalse(watchdog.shouldRetryKeyframe())
        fakeNow += 1100L
        assertTrue(watchdog.shouldRetryKeyframe())
        assertEquals(1800L, watchdog.currentRetryIntervalMs())

        // Decoded output resets retry step & drops.
        watchdog.onDecodedOutput()
        assertFalse(watchdog.waitingForKeyframe)
        assertEquals(650L, watchdog.currentRetryIntervalMs())

        // Input starvation triggers reset + keyframe on 3rd silent drop or 900ms stall.
        assertFalse(watchdog.onInputStarvation())
        assertFalse(watchdog.onInputStarvation())
        assertTrue(watchdog.onInputStarvation())

        // 4:4:4 fallback triggers on config failure and after 2 consecutive decode errors.
        assertEquals(DecodeFailureAction.FALLBACK_YUV444, watchdog.onConfigFailed(isYuv444 = true))
        assertEquals(DecodeFailureAction.REQUEST_KEYFRAME, watchdog.onConfigFailed(isYuv444 = false))

        watchdog.resetForCodecRecreate()
        assertEquals(DecodeFailureAction.REQUEST_KEYFRAME, watchdog.onDecodeException(isYuv444 = true))
        assertEquals(DecodeFailureAction.FALLBACK_YUV444, watchdog.onDecodeException(isYuv444 = true))
    }

    @Test
    fun hubStatusAndWorkerTestJsonParsing() {
        val hubJson = """{"state":"connected","mode":"custom_worker","worker":"https://relay.example.workers.dev","detail":null}"""
        val hub = HubStatus.parse(hubJson)
        assertNotNull(hub)
        assertEquals(HubConnectionState.CONNECTED, hub!!.state)
        assertTrue(hub.isConnected)
        assertTrue(hub.isCustomWorker)
        assertEquals("https://relay.example.workers.dev", hub.worker)
        assertNull(hub.detail)

        val workerOk = WorkerTestResult.parse(
            """{"ok":true,"mode":"custom_worker","worker":"https://relay.example.workers.dev","rtt_ms":42.5,"message":"Connected"}""",
        )
        assertNotNull(workerOk)
        assertTrue(workerOk!!.ok)
        assertEquals(42.5, workerOk.rttMs!!, 0.001)
        assertEquals("Connected", workerOk.message)

        val workerFail = WorkerTestResult.parse(
            """{"ok":false,"mode":"custom_worker","worker":"https://x.workers.dev","rtt_ms":null,"message":"timeout"}""",
        )
        assertNotNull(workerFail)
        assertFalse(workerFail!!.ok)
        assertNull(workerFail.rttMs)
        assertEquals("timeout", workerFail.message)
    }

    @Test
    fun controlPermissionTruthSourceTransitions() {
        val base = ControlPermissionInput(
            viewOnly = false,
            hostAllowInputControl = true,
            isForegroundActive = true,
            inPipMode = false,
            connectionPhase = ConnectionPhase.CONNECTED,
        )
        assertTrue(base.canControl)
        assertFalse(base.copy(viewOnly = true).canControl)
        assertFalse(base.copy(hostAllowInputControl = false).canControl)
        assertFalse(base.copy(isForegroundActive = false).canControl)
        assertFalse(base.copy(inPipMode = true).canControl)
        assertFalse(base.copy(connectionPhase = ConnectionPhase.RECONNECTING).canControl)
        assertFalse(base.copy(connectionPhase = ConnectionPhase.DISCONNECTING).canControl)
    }

    @Test
    fun resumablePartDownloadAndImeDispatcherWorkAccurately() {
        val sentReliable = mutableListOf<List<BinaryInputItem>>()
        val ime = ImeCommitDispatcher { sentReliable += it }
        ime.dispatchCommittedText("你好世界")
        assertTrue(
            sentReliable.flatten().any {
                it is BinaryInputItem.UnicodeText && it.text == "你好世界"
            },
        )

        sentReliable.clear()
        assertTrue(ime.toggleSticky(ImeStickyModifier.CTRL))
        ime.dispatchCommittedText("c")
        val items = sentReliable.flatten()
        assertTrue(items.any { it is BinaryInputItem.Key && it.vk == 0x43 && it.down })
        assertFalse(ime.isStickyActive(ImeStickyModifier.CTRL))

        // Verify .part resume restores offset and completes SHA-256 verification.
        val tmpDir = Files.createTempDirectory("strata_part_test").toFile()
        try {
            val stagingDir = File(tmpDir, "staging")
            val targetDir = File(tmpDir, "downloads")
            val payload = "Hello Strata Resumable Transfer!".toByteArray(Charsets.UTF_8)
            val expectedSha = MessageDigest.getInstance("SHA-256")
                .digest(payload)
                .joinToString("") { "%02x".format(it) }

            val first = ResumablePartDownload.openOrResume(
                transferId = "t1",
                stagingDir = stagingDir,
                targetDir = targetDir,
                remotePath = "C:\\Users\\Demo\\sample.txt",
                fileName = "sample.txt",
                totalBytes = payload.size.toLong(),
            )!!
            assertEquals(0L, first.receivedBytes)
            assertTrue(first.appendChunk(0L, payload.copyOfRange(0, 12)))
            first.closeQuietly()

            val resumed = ResumablePartDownload.openOrResume(
                transferId = "t2",
                stagingDir = stagingDir,
                targetDir = targetDir,
                remotePath = "C:\\Users\\Demo\\sample.txt",
                fileName = "sample.txt",
                totalBytes = payload.size.toLong(),
            )!!
            assertEquals(12L, resumed.receivedBytes)
            val req = resumed.buildDownloadReqJson("t2")
            assertEquals(12L, req.getLong("offset"))
            assertTrue(resumed.appendChunk(12L, payload.copyOfRange(12, payload.size)))
            val (ok, path) = resumed.finishAndPublish(ok = true, expectedShaHex = expectedSha)
            assertTrue(ok)
            assertNotNull(path)
            assertArrayEquals(payload, File(path!!).readBytes())
        } finally {
            tmpDir.deleteRecursively()
        }
    }
}
