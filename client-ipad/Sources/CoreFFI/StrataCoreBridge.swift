import Foundation
import Security

struct StrataGroupConfiguration: Codable, Equatable {
    let code: String
    let worker: String

    private static var query: [String: Any] {
        [kSecClass as String: kSecClassGenericPassword,
         kSecAttrService as String: "com.strata.app.device-group",
         kSecAttrAccount as String: "membership"]
    }

    static func load() -> Self? {
        var request = query
        request[kSecReturnData as String] = true
        request[kSecMatchLimit as String] = kSecMatchLimitOne
        var result: CFTypeRef?
        guard SecItemCopyMatching(request as CFDictionary, &result) == errSecSuccess,
              let data = result as? Data else { return nil }
        return try? JSONDecoder().decode(Self.self, from: data)
    }

    func store() -> Bool {
        guard let data = try? JSONEncoder().encode(self) else { return false }
        let attributes = [kSecValueData as String: data]
        let status = SecItemUpdate(Self.query as CFDictionary, attributes as CFDictionary)
        if status == errSecItemNotFound {
            var request = Self.query
            request[kSecValueData as String] = data
            request[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            return SecItemAdd(request as CFDictionary, nil) == errSecSuccess
        }
        return status == errSecSuccess
    }

    static func remove() -> Bool {
        let status = SecItemDelete(query as CFDictionary)
        return status == errSecSuccess || status == errSecItemNotFound
    }
}

final class StrataCoreBridge {
    enum Message {
        case event(UInt32, Data)
        case video(Data, codec: UInt32, keyframe: Bool)
        case audio(Data)
    }

    private final class Receiver {
        let queue: DispatchQueue
        let receive: (Message) -> Void

        init(queue: DispatchQueue, receive: @escaping (Message) -> Void) {
            self.queue = queue
            self.receive = receive
        }

        static func deliver(_ context: UnsafeMutableRawPointer?, _ message: Message) {
            guard let context else { return }
            let receiver = Unmanaged<Receiver>.fromOpaque(context).takeUnretainedValue()
            receiver.queue.async { [weak receiver] in receiver?.receive(message) }
        }
    }

    private let receiver: Receiver
    private let handle: UInt64

    init?(configuration: StrataGroupConfiguration, id: String, queue: DispatchQueue,
          receive: @escaping (Message) -> Void) {
        let receiver = Receiver(queue: queue, receive: receive)
        self.receiver = receiver
        let callbacks = StrataCoreCallbacks(
            event: { context, kind, bytes, count in
                guard let bytes else { return }
                Receiver.deliver(context, .event(kind, Data(bytes: bytes, count: count)))
            },
            video: { context, bytes, count, codec, keyframe, _, _, _ in
                guard let bytes else { return }
                Receiver.deliver(context, .video(Data(bytes: bytes, count: count), codec: codec, keyframe: keyframe != 0))
            },
            audio: { context, bytes, count in
                guard let bytes else { return }
                Receiver.deliver(context, .audio(Data(bytes: bytes, count: count)))
            }
        )
        let context = Unmanaged.passUnretained(receiver).toOpaque()
        let code = Array(configuration.code.utf8)
        let worker = Array(configuration.worker.utf8)
        let id = Array(id.utf8)
        handle = code.withUnsafeBufferPointer { code in
            worker.withUnsafeBufferPointer { worker in
                id.withUnsafeBufferPointer { id in
                    strata_group_start(code.baseAddress, code.count, worker.baseAddress, worker.count,
                                       id.baseAddress, id.count, callbacks, context)
                }
            }
        }
        if handle == 0 { return nil }
    }

    deinit { strata_group_destroy(handle) }

    static func generateCode() -> String {
        var buffer = [UInt8](repeating: 0, count: Int(strata_group_generate_code(nil, 0)))
        let count = buffer.withUnsafeMutableBufferPointer {
            strata_group_generate_code($0.baseAddress, $0.count)
        }
        return String(decoding: buffer.prefix(count), as: UTF8.self)
    }

    static func validatedCode(_ value: String) -> String? {
        let code = value.trimmingCharacters(in: .whitespacesAndNewlines)
        let valid = Array(code.utf8).withUnsafeBufferPointer {
            strata_group_validate_code($0.baseAddress, $0.count) != 0
        }
        return valid ? code : nil
    }

    func connect(to target: String, preferHEVC: Bool) -> Bool {
        Array(target.utf8).withUnsafeBufferPointer {
            strata_rtc_connect_with_codec(handle, $0.baseAddress, $0.count, preferHEVC ? 1 : 0) != 0
        }
    }

    func disconnect() { _ = strata_rtc_disconnect(handle) }

    func networkChanged() { _ = strata_rtc_network_changed(handle) }

    func send(_ value: [String: Any], control: Bool) { sendJSON(value, control: control) }

    func send(_ value: [[String: Any]], control: Bool) { sendJSON(value, control: control) }

    private func sendJSON(_ value: Any, control: Bool) {
        guard let data = try? JSONSerialization.data(withJSONObject: value) else { return }
        data.withUnsafeBytes {
            let bytes = $0.bindMemory(to: UInt8.self)
            if control {
                _ = strata_rtc_send_control(handle, bytes.baseAddress, bytes.count)
            } else {
                _ = strata_rtc_send_input(handle, bytes.baseAddress, bytes.count)
            }
        }
    }
}
