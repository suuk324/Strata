package com.strata.remote

import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.MotionEvent
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.math.abs

class V511AndroidOverhaulTest {

    @Test
    fun videoDecoder1088StrideCropDoesNotTriggerRecreateAndSplitsAvcCsd() {
        // MediaCodec often reports KEY_HEIGHT=1088 (16px macroblock padding) with crop-bottom=1079.
        val displaySize = VideoFormatUtils.computeDisplaySize(
            hasCrop = true,
            cropLeft = 0,
            cropRight = 1919,
            cropTop = 0,
            cropBottom = 1079,
            keyWidth = 1920,
            keyHeight = 1088,
        )
        assertNotNull(displaySize)
        assertEquals(1920, displaySize!!.first)
        assertEquals(1080, displaySize.second)

        // Fallback to keyWidth/keyHeight only when crop keys are absent.
        val fallbackSize = VideoFormatUtils.computeDisplaySize(
            hasCrop = false,
            cropLeft = 0,
            cropRight = 0,
            cropTop = 0,
            cropBottom = 0,
            keyWidth = 1920,
            keyHeight = 1080,
        )
        assertEquals(1920 to 1080, fallbackSize)

        // Compare stream change strictly against configured input dimensions (1920x1080), not padded 1088.
        assertFalse(
            VideoFormatUtils.shouldRecreateForStreamChange(
                hasCodec = true,
                activeIsHevc = true,
                incomingIsHevc = true,
                incomingWidth = 1920,
                incomingHeight = 1080,
                configuredInputWidth = 1920,
                configuredInputHeight = 1080,
                incomingColorMask = 0,
                activeFlags = 0,
                configChanged = false,
                hasParsedConfig = false,
            ),
        )
        assertTrue(
            VideoFormatUtils.shouldRecreateForStreamChange(
                hasCodec = true,
                activeIsHevc = true,
                incomingIsHevc = true,
                incomingWidth = 2560,
                incomingHeight = 1440,
                configuredInputWidth = 1920,
                configuredInputHeight = 1080,
                incomingColorMask = 0,
                activeFlags = 0,
                configChanged = false,
                hasParsedConfig = false,
            ),
        )

        // H.264/AVC must split SPS into csd-0 and PPS into csd-1.
        val avcAnnexB = byteArrayOf(
            0, 0, 0, 1, 0x67, 0x42, 0x00, 0x1E, // SPS
            0, 0, 0, 1, 0x68, 0xCE.toByte(), 0x38, 0x80.toByte(), // PPS
        )
        val avcConfig = NalParser.extractAvcConfig(avcAnnexB)!!
        val avcCsd = VideoFormatUtils.buildCsdEntries(avcConfig)
        assertEquals(2, avcCsd.size)
        assertEquals(0x67, avcCsd["csd-0"]!![4].toInt() and 0xFF)
        assertEquals(0x68, avcCsd["csd-1"]!![4].toInt() and 0xFF)

        // HEVC keeps VPS+SPS+PPS together in csd-0.
        val hevcAnnexB = byteArrayOf(
            0, 0, 0, 1, 0x40, 0x01, 0x0C,
            0, 0, 0, 1, 0x42, 0x01, 0x01,
            0, 0, 0, 1, 0x44, 0x01, 0xC1.toByte(),
        )
        val hevcConfig = NalParser.extractHevcConfig(hevcAnnexB)!!
        val hevcCsd = VideoFormatUtils.buildCsdEntries(hevcConfig)
        assertEquals(1, hevcCsd.size)
        assertTrue(hevcCsd.containsKey("csd-0"))
    }

    @Test
    fun pendingVideoFrameQueueDropsStaleNonKeyframesUnderBackpressure() {
        val queue = PendingVideoFrameQueue(maxCapacity = 3)
        queue.enqueue(PendingVideoFrame(byteArrayOf(1), 0, StrataProtocolConstants.VIDEO_CODEC_HEVC, 100L, 1920, 1080))
        queue.enqueue(PendingVideoFrame(byteArrayOf(2), 0, StrataProtocolConstants.VIDEO_CODEC_HEVC, 200L, 1920, 1080))
        queue.enqueue(PendingVideoFrame(byteArrayOf(3), 0, StrataProtocolConstants.VIDEO_CODEC_HEVC, 300L, 1920, 1080))
        // Offering keyframe evicts stale non-keyframe deltas instead of piling unbounded backlog.
        queue.enqueue(
            PendingVideoFrame(
                byteArrayOf(9),
                StrataProtocolConstants.VIDEO_FLAG_KEYFRAME,
                StrataProtocolConstants.VIDEO_CODEC_HEVC,
                400L,
                1920,
                1080,
            ),
        )
        assertEquals(1, queue.size())
        assertEquals(400L, queue.poll()!!.ptsUs)
    }

    @Test
    fun pcmJitterRingBufferPrerollFadeInOverflowTrimAndUnderrun() {
        val buf = PcmJitterRingBuffer(sampleRate = 48_000, channels = 2)
        val chunk10ms = ShortArray(480 * 2) { 10_000 }
        val out = ShortArray(480 * 2)

        // 20ms (< 30ms preroll) must hold output to prevent stuttering start.
        buf.pushShorts(chunk10ms)
        buf.pushShorts(chunk10ms)
        assertEquals(0, buf.drainFrames(out, 480))
        assertFalse(buf.primed)

        // Reaching 30ms primes playback and starts with smooth raised-cosine fade-in from near-0 -> full amplitude.
        buf.pushShorts(chunk10ms)
        val readFrames = buf.drainFrames(out, 480)
        assertEquals(480, readFrames)
        assertTrue(buf.primed)
        assertTrue("First sample must be attenuated by fade-in", out[0] in 0..2500)
        assertEquals(10_000, out[out.size - 1].toInt())

        // Adaptive LAN limit (70ms -> 3360 frames) trims to 40ms (1920 frames) when exceeded.
        buf.clear()
        buf.setAdaptiveTargets(isWanOrRelay = false)
        repeat(8) { buf.pushShorts(chunk10ms) } // 80ms > 70ms max
        assertTrue(buf.availableFrames <= buf.adaptiveMaxFrames)

        // WAN target widens limit to 110ms.
        buf.setAdaptiveTargets(isWanOrRelay = true)
        assertEquals((48_000 * PcmJitterRingBuffer.WAN_MAX_MS) / 1000, buf.adaptiveMaxFrames)

        // Underrun emits smooth fade-out down to zero and resets primed = false.
        buf.clear()
        repeat(3) { buf.pushShorts(chunk10ms) } // 30ms
        assertEquals(480, buf.drainFrames(out, 480))
        assertEquals(480, buf.drainFrames(out, 480))
        assertEquals(480, buf.drainFrames(out, 480))
        val underrunFrames = buf.drainFrames(out, 480)
        assertTrue(underrunFrames > 0)
        assertFalse(buf.primed)
        val fadeLastSample = out[(underrunFrames - 1) * 2].toInt()
        assertTrue("Underrun tail must decay near zero (was $fadeLastSample)", abs(fadeLastSample) < 500)
    }

    @Test
    fun linearAudioResampler44k1To48kStereoEmitsExact10msPackets() {
        val resampler = LinearAudioResampler(srcSampleRate = 44_100, srcChannels = 1)
        val emitted = mutableListOf<Int>()
        val inChunk = ShortArray(441) { i -> ((i * 50) % 10_000).toShort() }
        repeat(10) {
            resampler.pushAndEmit(inChunk) { pkt, frames ->
                assertEquals(480, frames)
                assertEquals(960, pkt.size)
                emitted.add(frames)
            }
        }
        assertTrue("Expected 9+ packets from 100ms 44.1kHz input", emitted.size >= 9)
    }

    @Test
    fun resumableUploadTrackerTracksEndOffsetAndCoalescedHostAcks() {
        val tracker = ResumableUploadTracker(
            transferId = "tx123",
            fileName = "archive.zip",
            remoteDir = "", // UU-style host default receive directory
            totalSize = 150_000L,
        )
        val initJson = tracker.buildInitJson()
        assertFalse("target_dir must be omitted when remoteDir is blank", initJson.has("target_dir"))
        assertEquals(0L, initJson.getLong("offset"))
        assertTrue(tracker.waitingForInit)

        // Init ACK at offset 0
        assertTrue(tracker.onHostChunkAck(0L))
        assertFalse(tracker.waitingForInit)

        // Pump 3 chunks (0..50k, 50k..100k, 100k..150k)
        assertEquals(50_000L, tracker.onChunkSent(0L, 50_000))
        assertEquals(100_000L, tracker.onChunkSent(50_000L, 50_000))
        assertEquals(150_000L, tracker.onChunkSent(100_000L, 50_000))
        assertEquals(3, tracker.pendingAckOffsets.size)

        // Coalesced Host ACK for chunk #2 start offset (50_000) resolves to end offset 100_000
        // and clears both chunks #1 and #2!
        assertTrue(tracker.onHostChunkAck(50_000L))
        assertEquals(100_000L, tracker.ackedBytes)
        assertEquals(setOf(150_000L), tracker.pendingAckOffsets)

        // Direct end-offset ACK clears final pending offset.
        assertTrue(tracker.onAck(150_000L))
        assertEquals(150_000L, tracker.ackedBytes)
        assertTrue(tracker.pendingAckOffsets.isEmpty())

        // Reconnect reuse keeps transferId intact and resumes from ackedBytes.
        tracker.ackedBytes = 100_000L
        tracker.prepareReconnectResume()
        assertEquals("tx123", tracker.transferId)
        assertEquals(100_000L, tracker.sentBytes)
        assertTrue(tracker.needsResume)
    }

    @Test
    fun micStatusEventParsesStateAndMessageCorrectly() {
        val receiving = MicStatusEvent.parse(JSONObject("""{"type":"mic_status","state":"receiving","message":"ok"}"""))
        assertTrue(receiving.isReceiving)
        assertEquals(MicUplinkState.ACTIVE, receiving.uiState)

        val paused = MicStatusEvent.parse(JSONObject("""{"type":"mic_status","state":"paused"}"""))
        assertTrue(paused.isPaused)
        assertEquals(MicUplinkState.STARTING, paused.uiState)

        val noDev = MicStatusEvent.parse(
            JSONObject("""{"type":"mic_status","state":"no_device","message":"未找到虚拟麦"}"""),
        )
        assertTrue(noDev.isFailure)
        assertEquals(MicUplinkState.ERROR, noDev.uiState)
        assertEquals("未找到虚拟麦", noDev.displayMessage)
    }

    @Test
    fun tabletMultiTouchEmitsAtomicFramesWithAllActiveContacts() {
        val reliableBatches = mutableListOf<List<BinaryInputItem>>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = {},
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { _, _, _ -> },
            sendReliableInput = { reliableBatches += it },
        ).apply {
            touchMode = TouchControlMode.TABLET_MULTI
            canControl = true
            viewWidth = 1000f
            viewHeight = 1000f
            videoWidth = 1000
            videoHeight = 1000
        }

        // 1st finger down -> [DOWN(1)]
        assertTrue(
            controller.handleMultiTouchTabletStep(
                MotionEvent.ACTION_DOWN,
                0,
                listOf(TouchPointerPoint(0, 100f, 100f)),
            ),
        )
        val b1 = reliableBatches.last().filterIsInstance<BinaryInputItem.TouchContact>()
        assertEquals(1, b1.size)
        assertEquals(TouchPhase.DOWN, b1[0].phase)

        // 2nd finger down -> ATOMIC batch [MOVE(1), DOWN(2)]
        assertTrue(
            controller.handleMultiTouchTabletStep(
                MotionEvent.ACTION_POINTER_DOWN,
                1,
                listOf(TouchPointerPoint(0, 100f, 100f), TouchPointerPoint(1, 500f, 500f)),
            ),
        )
        val b2 = reliableBatches.last().filterIsInstance<BinaryInputItem.TouchContact>()
        assertEquals(2, b2.size)
        assertEquals(TouchPhase.MOVE, b2[0].phase)
        assertEquals(TouchPhase.DOWN, b2[1].phase)

        // 1st finger lifts while 2nd remains -> ATOMIC batch [UP(1), MOVE(2)]
        assertTrue(
            controller.handleMultiTouchTabletStep(
                MotionEvent.ACTION_POINTER_UP,
                0,
                listOf(TouchPointerPoint(0, 100f, 100f), TouchPointerPoint(1, 500f, 500f)),
            ),
        )
        val b3 = reliableBatches.last().filterIsInstance<BinaryInputItem.TouchContact>()
        assertEquals(2, b3.size)
        assertEquals(TouchPhase.UP, b3[0].phase)
        assertEquals(TouchPhase.MOVE, b3[1].phase)
    }

    @Test
    fun pinchZoomBreaksOutOf1xDeadlockAndDirectTouchTwoFingerTapNeverMisfiresLeft() {
        val transforms = mutableListOf<Triple<Float, Float, Float>>()
        val binaryPackets = mutableListOf<ByteArray>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = { binaryPackets += it },
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { z, px, py -> transforms += Triple(z, px, py) },
        ).apply {
            touchMode = TouchControlMode.DIRECT_TOUCH
            canControl = true
            pinchZoomEnabled = true
            viewWidth = 1000f
            viewHeight = 1000f
            videoWidth = 1000
            videoHeight = 1000
        }

        // Finger 1 down
        controller.handleDirectTouchStep(MotionEvent.ACTION_DOWN, 0, listOf(TouchPointerPoint(1, 450f, 500f)), 100L)
        // Finger 2 down -> quick two-finger gesture starts (must NOT emit LEFT down)
        controller.handleDirectTouchStep(
            MotionEvent.ACTION_POINTER_DOWN,
            1,
            listOf(TouchPointerPoint(1, 450f, 500f), TouchPointerPoint(2, 550f, 500f)),
            120L,
        )
        assertEquals("Quick 2-finger pinch must never emit spurious LEFT button down", 0, binaryPackets.size)

        // Gradual pinch-out spread: small steps first (100px -> 101px -> 125px -> 200px) must break 1.0x!
        controller.handleDirectTouchStep(
            MotionEvent.ACTION_MOVE,
            0,
            listOf(TouchPointerPoint(1, 449f, 500f), TouchPointerPoint(2, 550f, 500f)),
            130L,
        )
        controller.handleDirectTouchStep(
            MotionEvent.ACTION_MOVE,
            0,
            listOf(TouchPointerPoint(1, 437f, 500f), TouchPointerPoint(2, 562f, 500f)),
            140L,
        )
        controller.handleDirectTouchStep(
            MotionEvent.ACTION_MOVE,
            0,
            listOf(TouchPointerPoint(1, 400f, 500f), TouchPointerPoint(2, 600f, 500f)),
            150L,
        )
        assertTrue("Pinch zoom must smoothly scale above 1.0x (actual zoom=${controller.zoom})", controller.zoom > 1.8f)
    }

    @Test
    fun stylusScaleAndBitmaskAndKeyboardEdgeFixes() {
        val activeStylus = StylusInputMath.computeFields(
            actionMasked = MotionEvent.ACTION_DOWN,
            toolType = MotionEvent.TOOL_TYPE_STYLUS,
            buttonState = MotionEvent.BUTTON_STYLUS_PRIMARY,
            rawPressure = 0.5f,
        )
        assertEquals(TouchPhase.DOWN, activeStylus.phase)
        assertEquals(512, activeStylus.pressure)
        assertEquals(StylusInputMath.PEN_FLAG_BARREL, activeStylus.buttons)

        val eraserHover = StylusInputMath.computeFields(
            actionMasked = MotionEvent.ACTION_HOVER_MOVE,
            toolType = MotionEvent.TOOL_TYPE_ERASER,
            buttonState = 0,
            rawPressure = 0.9f,
        )
        assertEquals(TouchPhase.HOVER, eraserHover.phase)
        assertEquals(0, eraserHover.pressure)
        assertEquals(StylusInputMath.PEN_FLAG_ERASER, eraserHover.buttons)
        assertEquals(0, eraserHover.buttons and 0x04)

        // CapsLock key must not emit LockStateSync + VK_CAPITAL together (would double-toggle host).
        val packets = mutableListOf<ByteArray>()
        val controller = TouchAndPeripheralController(
            sendBinaryInput = { packets += it },
            onToggleKeyboard = {},
            onToggleControlCenter = {},
            onTransformChanged = { _, _, _ -> },
        ).apply { canControl = true }
        assertTrue(
            controller.handleHardwareKeyStep(
                keyCode = KeyEvent.KEYCODE_CAPS_LOCK,
                isDown = true,
                isCapsLockOn = true,
            ),
        )
        val decoded = decodeFirstBatchSize(packets.last())
        assertEquals("CapsLock down must emit only 1 KeyEvent item (no LockStateSync pair)", 1, decoded)

        // Combining accent dead keys must be ignored rather than sending broken UnicodeText.
        val countBefore = packets.size
        assertFalse(
            controller.handleHardwareKeyStep(
                keyCode = KeyEvent.KEYCODE_UNKNOWN,
                isDown = true,
                unicodeChar = KeyCharacterMap.COMBINING_ACCENT or '^'.code,
            ),
        )
        assertEquals(countBefore, packets.size)
    }

    @Test
    fun gamepadHapticsWorkerSanitizationAndAppUpdaterSemverMatchContract() {
        val h = GamepadHapticsEvent.parse("""{"type":"gamepad_haptics","large_motor":220,"small_motor":85}""")
        assertNotNull(h)
        assertEquals(220, h!!.largeMotor)
        assertEquals(85, h.smallMotor)

        assertEquals(
            "https://my-worker.example.com",
            StrataProtocolConstants.sanitizeWorkerUrl("my-worker.example.com/ws/abc?x=1"),
        )
        assertEquals(
            "https://custom.example.com",
            StrataProtocolConstants.sanitizeWorkerUrl("https://custom.example.com/"),
        )

        assertTrue(SemverComparator.isRemoteNewer("v5.1.1", "5.1.0"))
        assertTrue(SemverComparator.isRemoteNewer("5.1.1", "5.1.1-rc1"))
        assertFalse(SemverComparator.isRemoteNewer("v5.1.0", "5.1.0"))
        assertFalse(SemverComparator.isRemoteNewer("5.0.9", "5.1.0"))

        val releaseJson = """
            {
              "tag_name": "v5.1.1",
              "html_url": "https://github.com/suuk324/StrataRemote/releases/tag/v5.1.1",
              "body": "Bug fixes",
              "assets": [
                {
                  "name": "StrataRemote-Host-Windows-5.1.1.exe",
                  "browser_download_url": "https://example.com/win.exe",
                  "size": 1000,
                  "digest": "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                },
                {
                  "name": "StrataRemote-Android-5.1.1.apk",
                  "browser_download_url": "https://example.com/app.apk",
                  "size": 12345678,
                  "digest": "sha256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
                }
              ]
            }
        """.trimIndent()
        val parsed = AppUpdateRelease.parseLatestReleaseJson(releaseJson, "5.1.0")
        assertNotNull(parsed)
        assertEquals("5.1.1", parsed!!.versionName)
        assertEquals("StrataRemote-Android-5.1.1.apk", parsed.assetName)
        assertEquals("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", parsed.sha256Hex)
        assertNull(AppUpdateRelease.parseLatestReleaseJson(releaseJson, "5.1.1"))
    }

    private fun decodeFirstBatchSize(packet: ByteArray): Int {
        // Binary wire header: [magic 'S','T'] or count byte? Count items directly via Touch/Key check:
        // LockStateSync + Key would be noticeably larger than single Key (8 bytes total: magic(2)+version(1)+count(1)+tag(1)+vk(2)+scan(2)+flags(1) ~ 10 bytes).
        // Let's assert exact Key(0x14) encoding instead of fragile byte length!
        val singleKey = InputBinaryCodec.encodeBatch(
            listOf(BinaryInputItem.Key(0x14, 0x3A, down = true, extended = false)),
        )
        return if (packet.contentEquals(singleKey)) 1 else 2
    }
}
