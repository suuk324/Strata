import Foundation
import Security
import UIKit

struct StrataGroupConfiguration: Codable, Equatable {
    let code: String
    let worker: String

    private static var query: [String: Any] {
        [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: "com.strata.app.group",
            kSecAttrAccount as String: "device-group",
        ]
    }

    static func load() -> StrataGroupConfiguration? {
        var q = query
        q[kSecReturnData as String] = true
        var result: CFTypeRef?
        guard SecItemCopyMatching(q as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data,
              let cfg = try? JSONDecoder().decode(StrataGroupConfiguration.self, from: data) else {
            return nil
        }
        let cleanedWorker = StrataGroupQrParser.sanitizeWorkerUrl(cfg.worker)
        return cleanedWorker == cfg.worker
            ? cfg
            : StrataGroupConfiguration(code: cfg.code, worker: cleanedWorker)
    }

    func store() -> Bool {
        let sanitized = StrataGroupConfiguration(
            code: code.trimmingCharacters(in: .whitespacesAndNewlines),
            worker: StrataGroupQrParser.sanitizeWorkerUrl(worker)
        )
        guard let data = try? JSONEncoder().encode(sanitized) else { return false }
        var q = Self.query
        SecItemDelete(q as CFDictionary)
        q[kSecValueData as String] = data
        q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        return SecItemAdd(q as CFDictionary, nil) == errSecSuccess
    }

    static func remove() -> Bool {
        let status = SecItemDelete(query as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }
}

enum StrataDeviceIdentity {
    private static let service = "com.strata.app.identity"
    private static let account = "ed25519-seed"
    private static let lock = NSLock()

    static func seedBase64() -> String {
        lock.lock()
        defer { lock.unlock() }
        let query: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecReturnData as String: true,
        ]
        var result: CFTypeRef?
        if SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
           let data = result as? Data, data.count == 32 {
            return data.base64EncodedString()
        }
        var bytes = [UInt8](repeating: 0, count: 32)
        if SecRandomCopyBytes(kSecRandomDefault, 32, &bytes) != errSecSuccess {
            for i in 0..<32 { bytes[i] = UInt8.random(in: 0...255) }
        }
        let seed = Data(bytes)
        let save: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
            kSecValueData as String: seed,
            kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
        ]
        SecItemDelete([
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: account,
        ] as CFDictionary)
        SecItemAdd(save as CFDictionary, nil)
        return seed.base64EncodedString()
    }
}

struct StrataSessionStateEvent {
    let state: String
    let route: String
    let detail: String?
    let sessionId: String?
    let peerId: String?
    let mode: String?
    let width: Int?
    let height: Int?
    let fps: Int?
    let codec: String?

    init?(json: [String: Any]) {
        guard let state = json["state"] as? String else { return nil }
        self.state = state
        self.route = (json["route"] as? String) ?? ""
        self.detail = json["detail"] as? String
        self.sessionId = json["session_id"] as? String
        self.peerId = json["peer_id"] as? String
        self.mode = json["mode"] as? String
        self.width = json["width"] as? Int
        self.height = json["height"] as? Int
        self.fps = json["fps"] as? Int
        self.codec = json["codec"] as? String
    }

    var routeDisplayLabel: String {
        switch route {
        case "usb": return "USB 直连"
        case "lan": return "LAN 直连"
        case "ipv6_direct": return "IPv6 直连"
        case "5g_punch", "upnp", "p2p", "ipv4_direct": return "P2P 直连"
        case "mesh": return "虚拟网直连"
        case "turn_udp": return "TURN UDP 中继"
        case "turn_tcp": return "TURN TCP 中继"
        case "turn_tls": return "TURN TLS 中继"
        case "disconnected", "": return "离线"
        default: return route
        }
    }
}

struct StrataHubStatus: Decodable, Equatable {
    let state: String
    let mode: String
    let worker: String
    let detail: String?

    var isCustomWorker: Bool {
        mode == "custom_worker" || !worker.isEmpty
    }

    var isConnected: Bool {
        state == "connected"
    }

    var isConnecting: Bool {
        state == "connecting"
    }

    var isError: Bool {
        state == "error"
    }

    var modeLabel: String {
        isCustomWorker ? "自建 Worker" : "内置加密信令"
    }

    var stateLabel: String {
        switch state {
        case "connected": return "已连接"
        case "connecting": return "连接中"
        case "disconnected": return "重连中"
        case "error": return "连接失败"
        default: return state
        }
    }

    var displayTitle: String {
        "\(modeLabel) · \(stateLabel)"
    }
}

struct StrataWorkerTestResult: Decodable, Equatable {
    let ok: Bool
    let mode: String
    let worker: String
    let rttMs: Double?
    let message: String

    enum CodingKeys: String, CodingKey {
        case ok, mode, worker, message
        case rttMs = "rtt_ms"
    }
}

final class StrataCoreBridge {
    static let EVENT_GAMEPAD_HAPTICS: UInt32 = 9

    enum Message {
        case devices(Data)
        case state(StrataSessionStateEvent)
        case control(Data)
        case telemetry(StrataV5TelemetrySnapshot)
        case cursorPos(visible: Bool, shapeId: UInt32, xNorm: UInt16, yNorm: UInt16, seq: UInt32)
        case cursorShape(shapeId: UInt32, width: Int, height: Int, hotspotX: Int, hotspotY: Int, rgba: Data)
        case diag(StrataV5DiagReport)
        case hubStatus(StrataHubStatus)
        case workerTest(StrataWorkerTestResult)
        case gamepadHaptics(large: Float, small: Float)
        case video(Data, flags: UInt32, codec: UInt8, ptsUs: UInt64, width: UInt32, height: UInt32)
        case audio(Data)
        case audioPlc
    }

    private final class Receiver {
        private let lock = NSLock()
        private var cancelled = false
        let eventQueue: DispatchQueue
        var receiveEvent: ((Message) -> Void)?
        var receiveMedia: ((Message) -> Void)?
        let oneShotDiagnostic: Bool
        let oneShotWorkerTest: Bool

        init(
            eventQueue: DispatchQueue,
            receiveEvent: @escaping (Message) -> Void,
            receiveMedia: ((Message) -> Void)? = nil,
            oneShotDiagnostic: Bool = false,
            oneShotWorkerTest: Bool = false
        ) {
            self.oneShotDiagnostic = oneShotDiagnostic
            self.oneShotWorkerTest = oneShotWorkerTest
            self.eventQueue = eventQueue
            self.receiveEvent = receiveEvent
            self.receiveMedia = receiveMedia
        }

        func cancel() {
            lock.lock()
            cancelled = true
            receiveEvent = nil
            receiveMedia = nil
            lock.unlock()
        }

        func emitEvent(_ msg: Message) {
            eventQueue.async { [self] in
                lock.lock()
                let handler = cancelled ? nil : receiveEvent
                lock.unlock()
                handler?(msg)
            }
        }

        func emitMedia(_ msg: Message) {
            lock.lock()
            let active = !cancelled
            let media = receiveMedia
            lock.unlock()
            guard active else { return }
            if let media {
                media(msg)
            } else {
                emitEvent(msg)
            }
        }
    }

    // Rust can finish an in-flight callback after destroy returns. Contexts are opaque
    // tokens, so late callbacks can look up a strong reference or safely find no receiver.
    private static let contextLock = NSLock()
    private static var nextContext: UInt = 1
    private static var callbacksByContext: [UInt: Receiver] = [:]

    private static func register(_ receiver: Receiver) -> UnsafeMutableRawPointer {
        contextLock.lock()
        defer { contextLock.unlock() }
        let token = nextContext
        nextContext += 1
        callbacksByContext[token] = receiver
        return UnsafeMutableRawPointer(bitPattern: token)!
    }

    private static func receiver(for context: UnsafeMutableRawPointer, consume: Bool = false) -> Receiver? {
        contextLock.lock()
        defer { contextLock.unlock() }
        let token = UInt(bitPattern: context)
        if consume { return callbacksByContext.removeValue(forKey: token) }
        return callbacksByContext[token]
    }

    private let receiver: Receiver
    private let retainedContext: UnsafeMutableRawPointer
    private let groupLock = NSLock()
    private var groupHandle: OpaquePointer?
    private let rtcLock = NSLock()
    private var rtcHandle: OpaquePointer?

    init?(
        configuration: StrataGroupConfiguration?,
        id: String,
        deviceName: String? = nil,
        queue: DispatchQueue,
        mediaReceive: ((Message) -> Void)? = nil,
        receive: @escaping (Message) -> Void
    ) {
        let receiver = Receiver(
            eventQueue: queue,
            receiveEvent: receive,
            receiveMedia: mediaReceive
        )
        self.receiver = receiver
        let ctxPtr = Self.register(receiver)
        self.retainedContext = ctxPtr

        let hostName = deviceName ?? UIDevice.current.name
        let cfgDict: [String: Any] = [
            "group_code": configuration?.code ?? "",
            "worker": StrataGroupQrParser.sanitizeWorkerUrl(configuration?.worker),
            "device_id": id,
            "name": hostName,
            "os": "iOS",
            "ed25519_seed_b64": StrataDeviceIdentity.seedBase64(),
        ]
        guard let jsonData = try? JSONSerialization.data(withJSONObject: cfgDict),
              let jsonStr = String(data: jsonData, encoding: .utf8) else {
            _ = Self.receiver(for: ctxPtr, consume: true)
            return nil
        }

        let callbacks = Self.makeCallbacks()
        let handle = jsonStr.withCString { cStr in
            strata_group_start(cStr, callbacks, ctxPtr)
        }
        guard let handle else {
            _ = Self.receiver(for: ctxPtr, consume: true)
            return nil
        }
        self.groupHandle = handle
    }

    deinit {
        disconnect()
        groupLock.lock()
        let g = groupHandle
        groupHandle = nil
        groupLock.unlock()
        if let g {
            strata_group_destroy(g)
        }
        receiver.cancel()
        _ = Self.receiver(for: retainedContext, consume: true)
    }

    static func generateCode() -> String {
        guard let raw = strata_group_generate_code() else { return "" }
        defer { strata_free_string(raw) }
        return String(cString: raw)
    }

    static func validatedCode(_ raw: String) -> String? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }
        return trimmed.withCString { cStr in
            strata_group_validate_code(cStr) ? trimmed : nil
        }
    }

    static func extractGroupPayload(_ raw: String) -> (code: String, worker: String?)? {
        guard let parsed = StrataGroupQrParser.extractGroupPayload(raw),
              let validCode = validatedCode(parsed.code) else {
            return nil
        }
        return (validCode, parsed.worker)
    }

    @discardableResult
    func injectLanPeer(_ peer: [String: Any]) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: peer),
              let text = String(data: data, encoding: .utf8) else { return false }
        groupLock.lock()
        let g = groupHandle
        defer { groupLock.unlock() }
        guard let g else { return false }
        return text.withCString { strata_group_inject_lan_peer(g, $0) }
    }

    @discardableResult
    func removeLanPeer(deviceId: String) -> Bool {
        groupLock.lock()
        let g = groupHandle
        defer { groupLock.unlock() }
        guard let g else { return false }
        return deviceId.withCString { strata_group_remove_lan_peer(g, $0) }
    }

    @discardableResult
    func removeCard(targetDeviceID: String) -> Bool {
        groupLock.lock()
        let g = groupHandle
        defer { groupLock.unlock() }
        guard let g else { return false }
        return targetDeviceID.withCString { strata_group_remove_card(g, $0) }
    }

    @discardableResult
    func diagnoseNetwork(turnConfig: [String: Any]? = nil) -> Bool {
        let turnStr: String? = turnConfig.flatMap {
            guard let data = try? JSONSerialization.data(withJSONObject: $0) else { return nil }
            return String(data: data, encoding: .utf8)
        }
        groupLock.lock()
        let g = groupHandle
        defer { groupLock.unlock() }
        guard let g else { return false }
        if let turnStr {
            return turnStr.withCString { strata_group_diagnose_network(g, $0) }
        }
        return strata_group_diagnose_network(g, nil)
    }

    static func runDiagnostics(
        turnConfig: [String: Any]? = nil,
        queue: DispatchQueue = .main,
        completion: @escaping (StrataV5DiagReport) -> Void
    ) {
        let box = Receiver(
            eventQueue: queue,
            receiveEvent: { msg in
                if case let .diag(report) = msg {
                    completion(report)
                }
            },
            oneShotDiagnostic: true
        )
        let ptr = register(box)
        let callbacks = makeCallbacks()
        let turnStr: String? = turnConfig.flatMap {
            guard let data = try? JSONSerialization.data(withJSONObject: $0) else { return nil }
            return String(data: data, encoding: .utf8)
        }
        let started: Bool
        if let turnStr {
            started = turnStr.withCString { strata_diag_run($0, callbacks, ptr) }
        } else {
            started = strata_diag_run(nil, callbacks, ptr)
        }
        if !started {
            box.cancel()
            _ = receiver(for: ptr, consume: true)
            return
        }
        // The one-shot diagnostic callback consumes its registration.
    }

    static func testWorker(
        url: String,
        queue: DispatchQueue = .main,
        completion: @escaping (StrataWorkerTestResult) -> Void
    ) {
        let trimmed = StrataGroupQrParser.sanitizeWorkerUrl(url)
        let box = Receiver(
            eventQueue: queue,
            receiveEvent: { msg in
                if case let .workerTest(result) = msg {
                    completion(result)
                }
            },
            oneShotWorkerTest: true
        )
        let ptr = register(box)
        let callbacks = makeCallbacks()
        let started = trimmed.withCString { cStr in
            strata_test_worker(cStr, callbacks, ptr)
        }
        if !started {
            box.cancel()
            _ = receiver(for: ptr, consume: true)
            let failResult = StrataWorkerTestResult(
                ok: false,
                mode: trimmed.isEmpty ? "emqx_default" : "custom_worker",
                worker: trimmed,
                rttMs: nil,
                message: "无法启动信令连通性测试任务"
            )
            queue.async {
                completion(failResult)
            }
        }
    }

    func connect(to peer: String, codec: String = "hevc") {
        connectV5(options: [
            "mode": "auto",
            "stream_mode": "stream",
            "peer_id": peer,
            "codec": codec,
        ])
    }

    func connectV5(options: [String: Any]) {
        startRtc(kind: .v5, options: options)
    }

    func connectAssist(options: [String: Any]) {
        startRtc(kind: .assist, options: options)
    }

    func connectManual(options: [String: Any]) {
        startRtc(kind: .manual, options: options)
    }

    func connectHeadless(options: [String: Any]) {
        startRtc(kind: .headless, options: options)
    }

    private enum RtcStartKind {
        case v5, assist, manual, headless
    }

    private func startRtc(kind: RtcStartKind, options: [String: Any]) {
        disconnect()
        var merged = options
        if merged["ed25519_seed_b64"] == nil {
            merged["ed25519_seed_b64"] = StrataDeviceIdentity.seedBase64()
        }
        guard let data = try? JSONSerialization.data(withJSONObject: merged),
              let jsonStr = String(data: data, encoding: .utf8) else {
            return
        }
        groupLock.lock()
        let g = groupHandle
        groupLock.unlock()
        let callbacks = Self.makeCallbacks()
        let ctx = retainedContext

        let newRtc: OpaquePointer? = jsonStr.withCString { cStr in
            switch kind {
            case .v5:
                return strata_rtc_connect_v5(g, cStr, callbacks, ctx)
            case .assist:
                return strata_rtc_connect_assist(cStr, callbacks, ctx)
            case .manual:
                return strata_rtc_connect_manual(g, cStr, callbacks, ctx)
            case .headless:
                return strata_rtc_connect_headless(g, cStr, callbacks, ctx)
            }
        }
        rtcLock.lock()
        rtcHandle = newRtc
        rtcLock.unlock()
    }

    func disconnect() {
        rtcLock.lock()
        let r = rtcHandle
        rtcHandle = nil
        rtcLock.unlock()
        guard let r else { return }
        strata_rtc_disconnect(r)
        strata_rtc_destroy(r)
    }

    func networkChanged() {
        rtcLock.lock()
        let r = rtcHandle
        defer { rtcLock.unlock() }
        guard let r else { return }
        strata_rtc_network_changed(r)
    }

    @discardableResult
    func send(_ payload: [String: Any], stream: UInt8 = 0, control: Bool = true) -> Bool {
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
              let text = String(data: data, encoding: .utf8) else {
            return false
        }
        rtcLock.lock()
        let r = rtcHandle
        defer { rtcLock.unlock() }
        guard let r else { return false }
        let targetStream = stream != 0 ? stream : (control ? 0 : 2)
        return text.withCString { strata_rtc_send_control_stream(r, targetStream, $0) }
    }

    @discardableResult
    func sendInputBatch(_ events: [InputEvent]) -> Bool {
        guard !events.isEmpty else { return true }
        let encoded = encodeInputBatch(events)
        guard !encoded.isEmpty else { return false }
        rtcLock.lock()
        let r = rtcHandle
        defer { rtcLock.unlock() }
        guard let r else { return false }
        return encoded.withUnsafeBytes { raw in
            guard let ptr = raw.bindMemory(to: UInt8.self).baseAddress else { return false }
            return strata_rtc_send_input_bin(r, ptr, encoded.count)
        }
    }

    @discardableResult
    func sendMicOpus(_ opus: Data) -> Bool {
        guard !opus.isEmpty else { return false }
        rtcLock.lock()
        let r = rtcHandle
        defer { rtcLock.unlock() }
        guard let r else { return false }
        return opus.withUnsafeBytes { raw in
            guard let ptr = raw.bindMemory(to: UInt8.self).baseAddress else { return false }
            return strata_rtc_send_mic_opus(r, ptr, opus.count)
        }
    }

    @discardableResult
    func requestKeyframe(lastGoodFrameId: UInt32? = nil, forceIDR: Bool = true) -> Bool {
        rtcLock.lock()
        let r = rtcHandle
        defer { rtcLock.unlock() }
        guard let r else { return false }
        return strata_rtc_request_keyframe(r, lastGoodFrameId ?? UInt32.max, forceIDR)
    }

    private static func makeCallbacks() -> StrataCoreCallbacks {
        StrataCoreCallbacks(
            event: { context, kind, bytes, count in
                guard let context, let recv = StrataCoreBridge.receiver(for: context) else { return }
                let data = bytes.map { count > 0 ? Data(bytes: $0, count: count) : Data() } ?? Data()

                switch kind {
                case 1:
                    recv.emitEvent(.devices(data))
                case 2:
                    guard String(data: data, encoding: .utf8) != nil else {
                        NSLog("Strata: invalid UTF-8 in session state")
                        return
                    }
                    if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                       let state = StrataSessionStateEvent(json: obj) {
                        recv.emitEvent(.state(state))
                    }
                case 3:
                    recv.emitEvent(.control(data))
                case 4:
                    if let snap = try? JSONDecoder().decode(StrataV5TelemetrySnapshot.self, from: data) {
                        recv.emitEvent(.telemetry(snap))
                    }
                case 5:
                    guard !data.isEmpty else { return }
                    let sub = data[0]
                    if sub == 0x01, data.count >= 14 {
                        let visible = data[1] != 0
                        let shapeId = data.readUInt32LE(at: 2)
                        let xNorm = data.readUInt16LE(at: 6)
                        let yNorm = data.readUInt16LE(at: 8)
                        let seq = data.readUInt32LE(at: 10)
                        recv.emitMedia(.cursorPos(visible: visible, shapeId: shapeId, xNorm: xNorm, yNorm: yNorm, seq: seq))
                    } else if sub == 0x02, data.count >= 13 {
                        let shapeId = data.readUInt32LE(at: 1)
                        let w = Int(data.readUInt16LE(at: 5))
                        let h = Int(data.readUInt16LE(at: 7))
                        let hx = Int(Int16(bitPattern: data.readUInt16LE(at: 9)))
                        let hy = Int(Int16(bitPattern: data.readUInt16LE(at: 11)))
                        let rgba = Data(data.dropFirst(13))
                        recv.emitMedia(.cursorShape(shapeId: shapeId, width: w, height: h, hotspotX: hx, hotspotY: hy, rgba: rgba))
                    }
                case 6:
                    if recv.oneShotDiagnostic,
                       StrataCoreBridge.receiver(for: context, consume: true) == nil { return }
                    if let report = try? JSONDecoder().decode(StrataV5DiagReport.self, from: data) {
                        recv.emitEvent(.diag(report))
                    }
                case 7:
                    if let status = try? JSONDecoder().decode(StrataHubStatus.self, from: data) {
                        recv.emitEvent(.hubStatus(status))
                    }
                case 8:
                    if recv.oneShotWorkerTest,
                       StrataCoreBridge.receiver(for: context, consume: true) == nil { return }
                    if let result = try? JSONDecoder().decode(StrataWorkerTestResult.self, from: data) {
                        recv.emitEvent(.workerTest(result))
                    }
                case 9: // EVENT_GAMEPAD_HAPTICS
                    if let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
                        let largeRaw = (obj["large_motor"] as? NSNumber)?.intValue ?? 0
                        let smallRaw = (obj["small_motor"] as? NSNumber)?.intValue ?? 0
                        let large = Float(max(0, min(255, largeRaw))) / 255.0
                        let small = Float(max(0, min(255, smallRaw))) / 255.0
                        recv.emitEvent(.gamepadHaptics(large: large, small: small))
                    }
                default:
                    break
                }
            },
            video: { context, bytes, count, flags, codec, ptsUs, width, height in
                guard let context, let bytes, count > 0 else { return }
                guard let recv = StrataCoreBridge.receiver(for: context) else { return }
                let data = Data(bytes: bytes, count: count)
                recv.emitMedia(.video(data, flags: flags, codec: codec, ptsUs: ptsUs, width: width, height: height))
            },
            audio: { context, bytes, count in
                guard let context else { return }
                guard let recv = StrataCoreBridge.receiver(for: context) else { return }
                if count == 0 || bytes == nil {
                    recv.emitMedia(.audioPlc)
                    return
                }
                let data = Data(bytes: bytes!, count: count)
                recv.emitMedia(.audio(data))
            }
        )
    }
}
