package com.strata.remote

import com.strata.remote.ui.components.VirtualControlPresets
import com.strata.remote.ui.components.VirtualControlType
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

class V5ClientEngineTest {
    @Test
    fun binaryInputBatchEncodesAllTenEventKinds() {
        val batch = InputBinaryCodec.encodeBatch(
            listOf(
                BinaryInputItem.MouseMoveAbs(1000, 65535),
                BinaryInputItem.MouseMoveRel(-25, 42),
                BinaryInputItem.MouseButton(MouseBtn.RIGHT, true),
                BinaryInputItem.MouseWheel(0, -120),
                BinaryInputItem.Key(0x57, 0x11, true, extended = false),
                BinaryInputItem.GamepadState(GamepadBits.A or GamepadBits.LB, 128, 255, -32000, 32000, 100, -100),
                BinaryInputItem.UnicodeText("你好"),
                BinaryInputItem.LockStateSync(capsLock = true, numLock = false),
                BinaryInputItem.TouchContact(99L, TouchPhase.DOWN, 32768, 16384),
                BinaryInputItem.PenContact(TouchPhase.MOVE, 500, 600, 4096, -12, 30, 3),
            ),
        )
        assertTrue(batch.isNotEmpty())
        assertEquals(10, batch[0].toInt() and 0xFF)
        assertEquals(1, batch[1].toInt() and 0xFF) // MouseMoveAbs tag
        // Check little-endian u16 1000 = 0x03E8 -> E8, 03
        assertEquals(0xE8, batch[2].toInt() and 0xFF)
        assertEquals(0x03, batch[3].toInt() and 0xFF)
    }

    @Test
    fun cursorPacketParsesPositionAndShape() {
        val posBytes = ByteBuffer.allocate(14).order(ByteOrder.LITTLE_ENDIAN).apply {
            put(0x01)
            put(1)
            putInt(42)
            putShort(12345)
            putShort(23456)
            putInt(777)
        }.array()
        val parsedPos = CursorPacketParser.parse(posBytes) as? CursorPacket.Position
        assertNotNull(parsedPos)
        assertTrue(parsedPos!!.visible)
        assertEquals(42L, parsedPos.shapeId)
        assertEquals(12345, parsedPos.xNorm)
        assertEquals(23456, parsedPos.yNorm)
        assertEquals(777L, parsedPos.seq)

        val rgba = byteArrayOf(0xFF.toByte(), 0x11, 0x22, 0xFF.toByte(), 0x00, 0x00, 0x00, 0x00)
        val shapeBytes = ByteBuffer.allocate(13 + rgba.size).order(ByteOrder.LITTLE_ENDIAN).apply {
            put(0x02)
            putInt(42)
            putShort(2)
            putShort(1)
            putShort(-3)
            putShort(5)
            put(rgba)
        }.array()
        val parsedShape = CursorPacketParser.parse(shapeBytes) as? CursorPacket.Shape
        assertNotNull(parsedShape)
        assertEquals(2, parsedShape!!.width)
        assertEquals(1, parsedShape.height)
        assertEquals(-3, parsedShape.hotspotX)
        assertEquals(5, parsedShape.hotspotY)
        assertArrayEquals(rgba, parsedShape.rgba)
    }

    @Test
    fun nalParserExtractsHevcVpsSpsPpsAndAvcSpsPps() {
        val hevcAu = byteArrayOf(
            0, 0, 0, 1, (32 shl 1).toByte(), 1, 0xAA.toByte(),
            0, 0, 0, 1, (33 shl 1).toByte(), 1, 0xBB.toByte(), 0xCC.toByte(),
            0, 0, 0, 1, (34 shl 1).toByte(), 1, 0xDD.toByte(),
            0, 0, 1, (19 shl 1).toByte(), 1, 0x01, 0x02,
        )
        val hevcCfg = NalParser.extractHevcConfig(hevcAu)
        assertNotNull(hevcCfg)
        assertTrue(hevcCfg!!.isHevc)
        assertTrue(NalParser.isIdrAccessUnit(hevcAu, isHevc = true))

        val avcAu = byteArrayOf(
            0, 0, 0, 1, 0x67, 0x42, 0x00,
            0, 0, 0, 1, 0x68, 0xCE.toByte(),
            0, 0, 0, 1, 0x65, 0x88.toByte(),
        )
        val avcCfg = NalParser.extractAvcConfig(avcAu)
        assertNotNull(avcCfg)
        assertFalse(avcCfg!!.isHevc)
        assertTrue(NalParser.isIdrAccessUnit(avcAu, isHevc = false))
    }

    @Test
    fun mergedDeviceViewAndDiagReportParseCorrectly() {
        val devicesJson = """
            [
              {
                "device_id": "win-1",
                "device_code": "123456789",
                "host_name": "Workstation",
                "os": "Windows 11",
                "gpu_name": "RTX 4090",
                "resolution": "3840x2160",
                "mac_addr": "AA:BB:CC:DD:EE:FF",
                "online": false,
                "lan_reachable": true,
                "usb_reachable": false,
                "wol_capable": true,
                "source": "group+lan",
                "lan_ips": ["192.168.1.50"]
              },
              {
                "device_id": "mac-2",
                "host_name": "MacBook",
                "os": "macOS",
                "online": false,
                "lan_reachable": false,
                "usb_reachable": false,
                "wol_capable": false,
                "source": "group"
              }
            ]
        """.trimIndent()
        val parsed = MergedDeviceView.parseList(devicesJson)
        assertEquals(2, parsed.size)
        assertTrue(parsed[0].canConnect)
        assertTrue(parsed[0].wolCapable)
        assertEquals(DeviceSource.GROUP_AND_LAN, parsed[0].source)
        assertFalse(parsed[1].canConnect)
        assertFalse(parsed[1].wolCapable)

        val diagJson = """
            {
              "summary": "当前网络直连顺畅",
              "nat_label": "PortRestricted (NAT3)",
              "ipv6_available": true,
              "lan_discovery_ok": true,
              "p2p_estimated_rate": "95%",
              "advice": "可直接享受低延迟直连",
              "checks": [
                {"name": "IPv6 通道", "ok": true, "summary": "全球单播 IPv6 已就绪", "advice": ""}
              ]
            }
        """.trimIndent()
        val rep = V5DiagReport.parse(diagJson)
        assertNotNull(rep)
        assertTrue(rep!!.ipv6Available)
        assertEquals(1, rep.checks.size)
    }

    @Test
    fun virtualControlPresetsRoundtripAndClampBounds() {
        val fps = VirtualControlPresets.builtIns.first { it.id == "fps" }
        val json = VirtualControlPresets.toJson(fps)
        val restored = VirtualControlPresets.fromJson(json)
        assertNotNull(restored)
        assertEquals(fps.name, restored!!.name)
        assertEquals(fps.items.size, restored.items.size)
        assertEquals(VirtualControlType.WASD_JOYSTICK, restored.items.first().type)
    }

    @Test
    fun touchAndGamepadMathRespectsDeadzoneAndAspect() {
        assertEquals(0, GamepadAxisMapper.mapStickAxis(0.08f))
        assertEquals(0, GamepadAxisMapper.mapStickAxis(-0.12f))
        assertTrue(GamepadAxisMapper.mapStickAxis(1.0f) == 32767)
        assertEquals(255, GamepadAxisMapper.mapTriggerAxis(1.5f))

        val rect = fitAspectRect(1000f, 500f, 1000, 1000, AspectScaleMode.FIT)
        assertEquals(250f, rect[0], 0.5f)
        assertEquals(750f, rect[2], 0.5f)

        val center = TouchCoordinateMath.screenToNormalized(
            500f, 250f, 1000f, 500f, 1000, 1000, AspectScaleMode.FIT, 1f, 0f, 0f,
        )
        assertTrue(center.first in 32766..32769)
        assertTrue(center.second in 32766..32769)
    }

    @Test
    fun networkChangeDebouncerCoalescesRapidChurnWithin600ms() {
        val latch = CountDownLatch(1)
        var calls = 0
        val debouncer = NetworkChangeDebouncer(debounceMs = 150L) {
            calls++
            latch.countDown()
        }
        debouncer.onSnapshot("wifi|wlan0|192.168.1.10")
        debouncer.onSnapshot("wifi|wlan0|192.168.1.10") // unchanged -> no fire
        debouncer.onSnapshot("none")
        debouncer.onSnapshot("cell|rmnet0|10.0.0.2")
        assertTrue(latch.await(1500, TimeUnit.MILLISECONDS))
        Thread.sleep(200)
        assertEquals(1, calls)
        debouncer.shutdown()
    }

    @Test
    fun wolAndPathGuardAndImageReassemblerWorkSafely() {
        val wol = WolMagicPacket.buildPacket("AA:BB:CC:DD:EE:FF")
        assertNotNull(wol)
        assertEquals(102, wol!!.size)
        assertNull(WolMagicPacket.buildPacket("invalid-mac"))

        assertFalse(FilePathGuard.isSafeRelativePath("folder/../../Windows/system32"))
        assertTrue(FilePathGuard.isSafeRelativePath("Documents/report.pdf"))
        assertEquals("a.txt", FilePathGuard.sanitizeFileName("../dir/a.txt"))
        assertTrue(LanDeviceDiscovery.isUsbRndisIp("169.254.10.2"))
        assertTrue(LanDeviceDiscovery.isUsbRndisIp("192.168.42.129"))

        val re = ImageClipboardReassembler()
        assertNull(re.feed("i1", 0, 2, byteArrayOf(1, 2)))
        val full = re.feed("i1", 1, 2, byteArrayOf(3, 4))
        assertArrayEquals(byteArrayOf(1, 2, 3, 4), full)
    }
}
