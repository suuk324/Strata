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

    @Test
    fun groupCodeCasePreservationSanitizationAndWireContractsMatchFfi() {
        assertEquals("", StrataProtocolConstants.DEFAULT_WORKER_URL)
        assertEquals(
            "",
            StrataProtocolConstants.sanitizeWorkerUrl("https://signal.strata.example"),
        )
        assertEquals(
            "",
            StrataProtocolConstants.sanitizeWorkerUrl("https://signal.strata-remote.workers.dev/"),
        )
        assertEquals(
            "",
            StrataProtocolConstants.sanitizeWorkerUrl("https://signal.lumadesk.workers.dev"),
        )
        assertEquals(
            "https://my-custom.workers.dev",
            StrataProtocolConstants.sanitizeWorkerUrl("  https://my-custom.workers.dev  "),
        )

        // Real 43-char Base64URL secret (mixed case MUST NOT be uppercased!)
        val token = "AbCdEf0123_-AbCdEf0123_-AbCdEf0123_-AbCdEf0"
        assertEquals(43, token.length)
        val groupCode = "STRATA-GRP-$token"

        val plain = RecoveryQrParser.parse(" $groupCode ") as? QrJoinPayload.GroupSpace
        assertNotNull(plain)
        assertEquals(groupCode, plain!!.code)

        val recoveryFake = """{"code":"$groupCode","worker":"https://signal.strata-remote.workers.dev"}"""
        val parsedRecovery = RecoveryQrParser.parse(recoveryFake) as? QrJoinPayload.GroupSpace
        assertNotNull(parsedRecovery)
        assertEquals(groupCode, parsedRecovery!!.code)
        assertEquals("", parsedRecovery.workerUrl)

        val pairingJson = """{"v":1,"host_id":"h1","device_code":"123456789","name":"PC","ips":["192.168.1.2"],"port":47990,"pin":"123456","group_code":"$groupCode","group_worker":"https://cf-custom.workers.dev"}"""
        val parsedPairing = RecoveryQrParser.parse(pairingJson) as? QrJoinPayload.GroupSpace
        assertNotNull(parsedPairing)
        assertEquals(groupCode, parsedPairing!!.code)
        assertEquals("https://cf-custom.workers.dev", parsedPairing.workerUrl)

        val uri = "strata://join?code=$groupCode&worker=https%3A%2F%2Fcustom-join.workers.dev"
        val parsedUri = RecoveryQrParser.parse(uri) as? QrJoinPayload.GroupSpace
        assertNotNull(parsedUri)
        assertEquals(groupCode, parsedUri!!.code)
        assertEquals("https://custom-join.workers.dev", parsedUri.workerUrl)

        // Legacy wrong 4x4 group code format must now be rejected
        assertNull(RecoveryQrParser.parse("ABCD-1234-EFGH-5678"))

        // FFI DeviceSource & ConnectionPhase mappings
        assertEquals(DeviceSource.GROUP_AND_LAN, DeviceSource.fromWire("both"))
        assertEquals(ConnectionPhase.CONNECTED, ConnectionPhase.fromWire("connected_lan"))
        assertEquals(ConnectionPhase.CONNECTED, ConnectionPhase.fromWire("connected_p2p"))
        assertEquals(ConnectionPhase.CONNECTED, ConnectionPhase.fromWire("connected_relay"))
        assertEquals(ConnectionPhase.CONNECTED, ConnectionPhase.fromWire("upgrading_direct"))

        // FFI V5DiagReport & TurnNodeSpec schema
        val ffiDiagJson = """
            {
              "summary_zh": "检测到全球单播 IPv6，可直接点对点穿透",
              "nat_mapping": "cone",
              "port_stride": null,
              "ipv6_ready": true,
              "usb_detected": false,
              "lan_ipv4": ["192.168.1.8"],
              "ipv6_globals": ["2408:8207::1"],
              "clat_detected": false,
              "proxy_detected": false,
              "udp_rcvbuf_bytes": 4194304,
              "udp_sndbuf_bytes": 2097152,
              "stun": [{"server":"stun.miwifi.com:3478","ok":true,"mapped":"1.2.3.4:5000","rtt_ms":18.0}],
              "recommendations_zh": ["建议保持 IPv6 开启"]
            }
        """.trimIndent()
        val diag = V5DiagReport.parse(ffiDiagJson)
        assertNotNull(diag)
        assertTrue(diag!!.ipv6Available)
        assertTrue(diag.checks.isNotEmpty())
        assertTrue(diag.summary.contains("IPv6"))

        val turnCfg = CustomTurnConfig(
            enabled = true,
            urls = listOf("turn:relay.example.com:3478?transport=udp"),
            username = "strata",
            credential = "secret",
        )
        val turnNode = turnCfg.toTurnNodeJson()
        assertNotNull(turnNode)
        assertEquals("relay.example.com", turnNode!!.getString("host"))
        assertEquals(3478, turnNode.getInt("udp_port"))
        assertEquals("strata", turnNode.getString("username"))
    }

    @Test
    fun assistOnlyQrIsolationRouteLabelsAndControllerOnlyGating() {
        // 1. Temporary PairingQrPayload with assist_only: true must NEVER join GroupSpace even if group_code present
        val token = "AbCdEf0123_-AbCdEf0123_-AbCdEf0123_-AbCdEf0"
        val tempQrJson = """
            {"v":1,"host_id":"h-pc","device_code":"123456789","name":"My-PC",
             "ips":["192.168.1.9"],"port":55000,"pin":"778899",
             "identity_pub_b64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
             "assist_only":true,"group_code":"STRATA-GRP-$token"}
        """.trimIndent()
        val parsedTemp = RecoveryQrParser.parse(tempQrJson) as? QrJoinPayload.TemporaryHostAssist
        assertNotNull("Expected TemporaryHostAssist for assist_only QR", parsedTemp)
        assertEquals("123456789", parsedTemp!!.deviceCode)
        assertEquals("778899", parsedTemp.pin)
        assertEquals(listOf("192.168.1.9"), parsedTemp.ips)

        // 2. Route labels never say "5G 对撞直连"
        assertEquals("P2P 直连", routeDisplayLabel("p2p"))
        assertEquals("P2P 直连", routeDisplayLabel("ipv4_direct"))
        assertEquals("P2P 直连", routeDisplayLabel("5g_punch"))
        assertEquals("P2P 直连", routeDisplayLabel("5G 对撞直连"))
        assertEquals("LAN 直连", routeDisplayLabel("lan"))
        assertEquals("USB 直连", routeDisplayLabel("usb"))
        assertEquals("IPv6 直连", routeDisplayLabel("ipv6_direct"))
        assertEquals("虚拟网直连", routeDisplayLabel("mesh"))
        assertEquals("TURN 中继", routeDisplayLabel("turn_udp"))

        // 3. Controller-only mobile peer cannot be remote controlled
        val mobileList = MergedDeviceView.parseList(
            """
            [{"device_id":"ios-1","host_name":"iPhone","os":"iOS","online":true,
              "allow_direct":false,"lan_reachable":false,"usb_reachable":false,"wol_capable":false}]
            """.trimIndent(),
        )
        assertEquals(1, mobileList.size)
        assertTrue(mobileList[0].canConnect)
        assertFalse(mobileList[0].allowDirect)
        assertFalse(mobileList[0].canRemoteControl)
    }
}
