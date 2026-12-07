import CryptoKit
import Foundation
import Network

/// Stage 4 (Route 3A · BYOR): Pure-Swift RFC 5766 / 8656 TURN over UDP Client.
/// - Zero third-party Swift dependencies (uses Apple CryptoKit Insecure.MD5 / HMAC<Insecure.SHA1>).
/// - Used for full RFC 5766 relay allocation, CreatePermission, ChannelBind, and 4-byte ChannelData framing.
enum TurnWire {
    static let magicBytes: [UInt8] = [0x21, 0x12, 0xA4, 0x42]
    static let msgAllocateReq: UInt16 = 0x0003
    static let msgAllocateOk: UInt16 = 0x0103
    static let msgAllocateErr: UInt16 = 0x0113
    static let msgRefreshReq: UInt16 = 0x0004
    static let msgRefreshOk: UInt16 = 0x0104
    static let msgRefreshErr: UInt16 = 0x0114
    static let msgCreatePermReq: UInt16 = 0x0008
    static let msgChannelBindReq: UInt16 = 0x0009
    static let msgChannelBindOk: UInt16 = 0x0109
    static let msgChannelBindErr: UInt16 = 0x0119
    static let msgSendInd: UInt16 = 0x0016
    static let msgDataInd: UInt16 = 0x0017

    static let attrUsername: UInt16 = 0x0006
    static let attrMessageIntegrity: UInt16 = 0x0008
    static let attrErrorCode: UInt16 = 0x0009
    static let attrChannelNumber: UInt16 = 0x000C
    static let attrLifetime: UInt16 = 0x000D
    static let attrXorPeerAddress: UInt16 = 0x0012
    static let attrData: UInt16 = 0x0013
    static let attrRealm: UInt16 = 0x0014
    static let attrNonce: UInt16 = 0x0015
    static let attrXorRelayedAddress: UInt16 = 0x0016
    static let attrRequestedTransport: UInt16 = 0x0019

    static func computeHa1(username: String, realm: String, password: String) -> Data {
        let input = Data("\(username):\(realm):\(password)".utf8)
        return Data(Insecure.MD5.hash(data: input))
    }

    static func hmacSha1(key: Data, data: Data) -> Data {
        let sym = SymmetricKey(data: key)
        return Data(HMAC<Insecure.SHA1>.authenticationCode(for: data, using: sym))
    }

    static func wrapChannelData(channel: UInt16, payload: Data, padTo4: Bool = false) -> Data {
        var out = Data(capacity: 4 + payload.count + 3)
        out.append(UInt8((channel >> 8) & 0xFF))
        out.append(UInt8(channel & 0xFF))
        let len = UInt16(payload.count)
        out.append(UInt8((len >> 8) & 0xFF))
        out.append(UInt8(len & 0xFF))
        out.append(payload)
        if padTo4 {
            let rem = out.count & 3
            if rem != 0 {
                out.append(contentsOf: [UInt8](repeating: 0, count: 4 - rem))
            }
        }
        return out
    }

    static func parseChannelData(_ buf: Data) -> (UInt16, Data)? {
        guard buf.count >= 4 else { return nil }
        let ch = (UInt16(buf[buf.startIndex]) << 8) | UInt16(buf[buf.startIndex + 1])
        guard ch >= 0x4000 && ch <= 0x7FFF else { return nil }
        let len = Int((UInt16(buf[buf.startIndex + 2]) << 8) | UInt16(buf[buf.startIndex + 3]))
        guard 4 + len <= buf.count else { return nil }
        let s = buf.startIndex + 4
        return (ch, buf.subdata(in: s..<(s + len)))
    }

    private static func appendAttr(_ buf: inout Data, type: UInt16, value: Data) {
        buf.append(UInt8((type >> 8) & 0xFF))
        buf.append(UInt8(type & 0xFF))
        let len = UInt16(value.count)
        buf.append(UInt8((len >> 8) & 0xFF))
        buf.append(UInt8(len & 0xFF))
        buf.append(value)
        let pad = (4 - (value.count % 4)) % 4
        if pad > 0 {
            buf.append(contentsOf: [UInt8](repeating: 0, count: pad))
        }
    }

    static func buildAllocateRequest(
        txId: Data,
        lifetime: UInt32 = 600,
        username: String? = nil,
        realm: String? = nil,
        nonce: String? = nil,
        ha1Key: Data? = nil
    ) -> Data {
        var pkt = Data(capacity: 128)
        pkt.append(UInt8((msgAllocateReq >> 8) & 0xFF))
        pkt.append(UInt8(msgAllocateReq & 0xFF))
        pkt.append(0)
        pkt.append(0)
        pkt.append(contentsOf: magicBytes)
        pkt.append(txId.prefix(12))

        appendAttr(&pkt, type: attrRequestedTransport, value: Data([17, 0, 0, 0]))
        var lt = lifetime.bigEndian
        appendAttr(&pkt, type: attrLifetime, value: Data(bytes: &lt, count: 4))

        if let u = username, let r = realm, let n = nonce, let key = ha1Key {
            appendAttr(&pkt, type: attrUsername, value: Data(u.utf8))
            appendAttr(&pkt, type: attrRealm, value: Data(r.utf8))
            appendAttr(&pkt, type: attrNonce, value: Data(n.utf8))
            let lenWithMi = UInt16(pkt.count - 20 + 24)
            pkt[2] = UInt8((lenWithMi >> 8) & 0xFF)
            pkt[3] = UInt8(lenWithMi & 0xFF)
            let mac = hmacSha1(key: key, data: pkt)
            appendAttr(&pkt, type: attrMessageIntegrity, value: mac)
        } else {
            let bodyLen = UInt16(pkt.count - 20)
            pkt[2] = UInt8((bodyLen >> 8) & 0xFF)
            pkt[3] = UInt8(bodyLen & 0xFF)
        }
        return pkt
    }

    struct ParsedTurnResponse {
        let msgType: UInt16
        let errorCode: UInt16?
        let realm: String?
        let nonce: String?
        let relayedIpv4: String?
    }

    static func parseResponse(_ buf: Data) -> ParsedTurnResponse? {
        guard buf.count >= 20,
              buf[4] == 0x21, buf[5] == 0x12, buf[6] == 0xA4, buf[7] == 0x42 else {
            return nil
        }
        let msgType = (UInt16(buf[0]) << 8) | UInt16(buf[1])
        let bodyLen = Int((UInt16(buf[2]) << 8) | UInt16(buf[3]))
        guard 20 + bodyLen <= buf.count else { return nil }

        var errCode: UInt16?
        var realm: String?
        var nonce: String?
        var relayed: String?

        var pos = 20
        let end = 20 + bodyLen
        while pos + 4 <= end {
            let atype = (UInt16(buf[pos]) << 8) | UInt16(buf[pos + 1])
            let alen = Int((UInt16(buf[pos + 2]) << 8) | UInt16(buf[pos + 3]))
            pos += 4
            guard pos + alen <= end else { break }
            let val = buf.subdata(in: pos..<(pos + alen))
            switch atype {
            case attrRealm:
                realm = String(data: val, encoding: .utf8)
            case attrNonce:
                nonce = String(data: val, encoding: .utf8)
            case attrErrorCode where val.count >= 4:
                let cls = UInt16(val[2] & 0x07)
                let num = UInt16(val[3])
                errCode = cls * 100 + num
            case attrXorRelayedAddress where val.count >= 8 && val[1] == 0x01:
                let xport = ((UInt16(val[2]) << 8) | UInt16(val[3])) ^ 0x2112
                let b0 = val[4] ^ 0x21
                let b1 = val[5] ^ 0x12
                let b2 = val[6] ^ 0xA4
                let b3 = val[7] ^ 0x42
                relayed = "\(b0).\(b1).\(b2).\(b3):\(xport)"
            default:
                break
            }
            pos += (alen + 3) & ~3
        }

        return ParsedTurnResponse(
            msgType: msgType,
            errorCode: errCode,
            realm: realm,
            nonce: nonce,
            relayedIpv4: relayed
        )
    }

    static func buildRefreshRequest(
        txId: Data,
        lifetime: UInt32,
        username: String,
        realm: String,
        nonce: String,
        ha1Key: Data
    ) -> Data {
        var pkt = Data(capacity: 128)
        pkt.append(UInt8((msgRefreshReq >> 8) & 0xFF))
        pkt.append(UInt8(msgRefreshReq & 0xFF))
        pkt.append(0); pkt.append(0)
        pkt.append(contentsOf: magicBytes)
        pkt.append(txId.prefix(12))
        var lt = lifetime.bigEndian
        appendAttr(&pkt, type: attrLifetime, value: Data(bytes: &lt, count: 4))
        signPacket(&pkt, username: username, realm: realm, nonce: nonce, ha1Key: ha1Key)
        return pkt
    }

    static func buildCreatePermissionRequest(
        txId: Data,
        peerIpv4: String,
        username: String,
        realm: String,
        nonce: String,
        ha1Key: Data
    ) -> Data? {
        guard let xpeer = encodeXorPeerAddr(ip: peerIpv4, port: 0, txId: txId) else { return nil }
        var pkt = Data(capacity: 128)
        pkt.append(UInt8((msgCreatePermReq >> 8) & 0xFF))
        pkt.append(UInt8(msgCreatePermReq & 0xFF))
        pkt.append(0); pkt.append(0)
        pkt.append(contentsOf: magicBytes)
        pkt.append(txId.prefix(12))
        appendAttr(&pkt, type: attrXorPeerAddress, value: xpeer)
        signPacket(&pkt, username: username, realm: realm, nonce: nonce, ha1Key: ha1Key)
        return pkt
    }

    static func buildChannelBindRequest(
        txId: Data,
        channelNumber: UInt16,
        peerIpv4: String,
        peerPort: UInt16,
        username: String,
        realm: String,
        nonce: String,
        ha1Key: Data
    ) -> Data? {
        guard let xpeer = encodeXorPeerAddr(ip: peerIpv4, port: peerPort, txId: txId) else { return nil }
        var pkt = Data(capacity: 128)
        pkt.append(UInt8((msgChannelBindReq >> 8) & 0xFF))
        pkt.append(UInt8(msgChannelBindReq & 0xFF))
        pkt.append(0); pkt.append(0)
        pkt.append(contentsOf: magicBytes)
        pkt.append(txId.prefix(12))
        let chBytes = Data([UInt8((channelNumber >> 8) & 0xFF), UInt8(channelNumber & 0xFF), 0, 0])
        appendAttr(&pkt, type: attrChannelNumber, value: chBytes)
        appendAttr(&pkt, type: attrXorPeerAddress, value: xpeer)
        signPacket(&pkt, username: username, realm: realm, nonce: nonce, ha1Key: ha1Key)
        return pkt
    }

    static func parseDataIndication(_ buf: Data) -> (peerAddr: String, payload: Data)? {
        guard buf.count >= 20,
              ((UInt16(buf[0]) << 8) | UInt16(buf[1])) == msgDataInd,
              buf[4] == 0x21, buf[5] == 0x12, buf[6] == 0xA4, buf[7] == 0x42 else {
            return nil
        }
        let bodyLen = Int((UInt16(buf[2]) << 8) | UInt16(buf[3]))
        guard 20 + bodyLen <= buf.count else { return nil }
        var peer: String?
        var dataPayload: Data?
        var pos = 20
        let end = 20 + bodyLen
        while pos + 4 <= end {
            let atype = (UInt16(buf[pos]) << 8) | UInt16(buf[pos + 1])
            let alen = Int((UInt16(buf[pos + 2]) << 8) | UInt16(buf[pos + 3]))
            pos += 4
            guard pos + alen <= end else { break }
            let val = buf.subdata(in: pos..<(pos + alen))
            if atype == attrXorPeerAddress && val.count >= 8 && val[1] == 0x01 {
                let xport = ((UInt16(val[2]) << 8) | UInt16(val[3])) ^ 0x2112
                let b0 = val[4] ^ 0x21, b1 = val[5] ^ 0x12, b2 = val[6] ^ 0xA4, b3 = val[7] ^ 0x42
                peer = "\(b0).\(b1).\(b2).\(b3):\(xport)"
            } else if atype == attrData {
                dataPayload = val
            }
            pos += (alen + 3) & ~3
        }
        if let p = peer, let d = dataPayload { return (p, d) }
        return nil
    }

    private static func signPacket(_ pkt: inout Data, username: String, realm: String, nonce: String, ha1Key: Data) {
        appendAttr(&pkt, type: attrUsername, value: Data(username.utf8))
        appendAttr(&pkt, type: attrRealm, value: Data(realm.utf8))
        appendAttr(&pkt, type: attrNonce, value: Data(nonce.utf8))
        let lenWithMi = UInt16(pkt.count - 20 + 24)
        pkt[2] = UInt8((lenWithMi >> 8) & 0xFF)
        pkt[3] = UInt8(lenWithMi & 0xFF)
        let mac = hmacSha1(key: ha1Key, data: pkt)
        appendAttr(&pkt, type: attrMessageIntegrity, value: mac)
    }

    private static func encodeXorPeerAddr(ip: String, port: UInt16, txId: Data) -> Data? {
        _ = txId
        let parts = ip.split(separator: ".").compactMap { UInt8($0) }
        guard parts.count == 4 else { return nil }
        let xp = port ^ 0x2112
        return Data([
            0x00, 0x01,
            UInt8((xp >> 8) & 0xFF), UInt8(xp & 0xFF),
            parts[0] ^ 0x21, parts[1] ^ 0x12, parts[2] ^ 0xA4, parts[3] ^ 0x42
        ])
    }

    enum TurnTransport {
        case udp
        case tcp
        case tls
    }

    static func parseTurnEndpoint(_ url: String) -> (host: String, port: UInt16, transport: TurnTransport)? {
        let raw = url.trimmingCharacters(in: .whitespacesAndNewlines)
        var s = raw
        let isTlsScheme = s.lowercased().hasPrefix("turns:")
        if isTlsScheme { s = String(s.dropFirst(6)) }
        else if s.lowercased().hasPrefix("turn:") { s = String(s.dropFirst(5)) }

        var query = ""
        if let qIdx = s.firstIndex(of: "?") {
            query = String(s[qIdx...]).lowercased()
            s = String(s[..<qIdx])
        }
        guard !s.isEmpty else { return nil }
        let transport: TurnTransport = isTlsScheme ? .tls : (query.contains("transport=tcp") ? .tcp : .udp)
        let defaultPort: UInt16 = isTlsScheme ? 5349 : 3478
        if s.hasPrefix("//") { s = String(s.dropFirst(2)) }
        if s.hasPrefix("[") {
            guard let bracket = s.firstIndex(of: "]") else { return nil }
            let host = String(s[s.index(after: s.startIndex)..<bracket])
            guard IPv6Address(host) != nil else { return nil }
            let suffix = s[s.index(after: bracket)...]
            if suffix.isEmpty { return (host, defaultPort, transport) }
            guard suffix.first == ":", let port = UInt16(suffix.dropFirst()), port > 0 else { return nil }
            return (host, port, transport)
        }
        if IPv6Address(s) != nil { return (s, defaultPort, transport) }
        if let colon = s.firstIndex(of: ":") {
            guard colon != s.startIndex, let port = UInt16(s[s.index(after: colon)...]), port > 0 else { return nil }
            return (String(s[..<colon]), port, transport)
        }
        return s.isEmpty ? nil : (s, defaultPort, transport)
    }

    static func parseTurnHostPort(_ url: String) -> (String, UInt16)? {
        guard let ep = parseTurnEndpoint(url) else { return nil }
        return (ep.host, ep.port)
    }

    /// Extracts one RFC 5766 §11.5 framed STUN message or 4-byte-padded ChannelData packet from a TCP/TLS stream buffer.
    static func extractNextTcpFrame(from buf: inout Data) -> Data? {
        while buf.count >= 4 {
            let s = buf.startIndex
            let b0 = buf[s]
            let chOrType = (UInt16(b0) << 8) | UInt16(buf[s + 1])
            let len = Int((UInt16(buf[s + 2]) << 8) | UInt16(buf[s + 3]))
            if (b0 & 0xC0) == 0x00 {
                let total = 20 + len
                guard total >= 20, buf.count >= total else { return nil }
                let frame = Data(buf[s..<(s + total)])
                buf.removeFirst(total)
                return frame
            } else if chOrType >= 0x4000 && chOrType <= 0x7FFF {
                let unpadded = 4 + len
                let padded = 4 + ((len + 3) & ~3)
                guard buf.count >= padded else { return nil }
                let frame = Data(buf[s..<(s + unpadded)])
                buf.removeFirst(padded)
                return frame
            } else {
                buf.removeFirst(1)
            }
        }
        return nil
    }
}

/// Active RFC 5766 TURN relay session for iOS/iPadOS double-symmetric-NAT traversal.
/// Supports UDP (`turn:3478`), TCP (`?transport=tcp`), and automatic fallback to TLS 443 (`turns:...:443`).
final class TurnRelayConnection {
    private let credentials: TurnIceCredentials
    private let turnHost: String
    private let peerIp: String
    private let peerPort: UInt16
    private let queue: DispatchQueue
    private var transport: TurnWire.TurnTransport
    private var conn: NWConnection
    private var streamRecvBuf = Data()
    private var didFallbackToTls = false
    private let channelNum: UInt16 = 0x4000

    private var realm: String?
    private var nonce: String?
    private var ha1Key: Data?
    private enum Operation: Equatable { case allocate, refresh, bind }

    private var transaction: (operation: Operation, id: Data, timeoutRetries: Int)?
    private var nonceRetries = 0
    private var relayedAddress: String?
    private var channelBound = false
    private var cancelled = false
    private var refreshTimer: DispatchSourceTimer?
    private var udpFallbackTimer: DispatchSourceTimer?

    var usesStreamTransport: Bool { transport != .udp }

    var onReady: ((String) -> Void)?
    var onInboundPayload: ((Data) -> Void)?
    var onFailed: (() -> Void)?

    init?(credentials: TurnIceCredentials, peerAddrRaw: String, queue: DispatchQueue) {
        guard let ep = TurnWire.parseTurnEndpoint(credentials.turnUrl) else { return nil }
        let parts = peerAddrRaw.trimmingCharacters(in: .whitespacesAndNewlines).split(separator: ":")
        guard parts.count == 2, let pPort = UInt16(parts[1]) else { return nil }
        self.credentials = credentials
        self.turnHost = ep.host
        self.transport = ep.transport
        self.peerIp = String(parts[0])
        self.peerPort = pPort
        self.queue = queue
        self.conn = Self.buildConnection(host: ep.host, port: ep.port, transport: ep.transport)
    }

    private static func buildConnection(host: String, port: UInt16, transport: TurnWire.TurnTransport) -> NWConnection {
        let ep = NWEndpoint.hostPort(
            host: NWEndpoint.Host(host),
            port: NWEndpoint.Port(rawValue: port) ?? 3478
        )
        let params: NWParameters
        if transport == .udp {
            params = .udp
        } else {
            let tcp = NWProtocolTCP.Options()
            tcp.noDelay = true
            params = NWParameters(tls: transport == .tls ? NWProtocolTLS.Options() : nil, tcp: tcp)
        }
        return NWConnection(to: ep, using: params)
    }

    func start() {
        wireAndStart(connection: conn)
        if transport == .udp && !didFallbackToTls {
            let t = DispatchSource.makeTimerSource(queue: queue)
            t.schedule(deadline: .now() + 1.35)
            t.setEventHandler { [weak self] in
                guard let self = self, !self.cancelled, !self.channelBound else { return }
                self.attemptTls443Fallback()
            }
            t.resume()
            udpFallbackTimer = t
        }
    }

    private func attemptTls443Fallback() {
        guard !didFallbackToTls, !cancelled, !channelBound, transport == .udp else { return }
        didFallbackToTls = true
        udpFallbackTimer?.cancel()
        udpFallbackTimer = nil
        conn.cancel()
        realm = nil
        nonce = nil
        ha1Key = nil
        transaction = nil
        nonceRetries = 0
        relayedAddress = nil
        streamRecvBuf.removeAll(keepingCapacity: false)
        transport = .tls
        let tlsConn = Self.buildConnection(host: turnHost, port: 443, transport: .tls)
        conn = tlsConn
        wireAndStart(connection: tlsConn)
    }

    private func wireAndStart(connection activeConn: NWConnection) {
        activeConn.stateUpdateHandler = { [weak self, weak activeConn] st in
            guard let self = self, let activeConn = activeConn,
                  activeConn === self.conn, !self.cancelled else { return }
            switch st {
            case .ready:
                if !self.channelBound && self.transaction == nil { self.request(.allocate) }
            case .failed:
                self.fail()
            default:
                break
            }
        }
        activeConn.start(queue: queue)
        receiveLoop(for: activeConn)
    }

    func send(payload: Data) {
        guard !cancelled, channelBound else { return }
        let wrapped = TurnWire.wrapChannelData(
            channel: channelNum,
            payload: payload,
            padTo4: transport != .udp
        )
        conn.send(content: wrapped, completion: .idempotent)
    }

    func cancel() {
        guard !cancelled else { return }
        cancelled = true
        udpFallbackTimer?.cancel()
        udpFallbackTimer = nil
        refreshTimer?.cancel()
        refreshTimer = nil
        transaction = nil
        conn.cancel()
    }

    private func fail() {
        guard !cancelled else { return }
        if transport == .udp && !didFallbackToTls && !channelBound {
            attemptTls443Fallback()
        } else {
            cancel()
            onFailed?()
        }
    }

    private func receiveLoop(for activeConn: NWConnection) {
        guard activeConn === self.conn, !cancelled else { return }
        if transport == .udp {
            activeConn.receiveMessage { [weak self, weak activeConn] content, _, _, error in
                guard let self = self, let activeConn = activeConn,
                      activeConn === self.conn, !self.cancelled else { return }
                if let data = content, !data.isEmpty {
                    self.handleDatagram(data)
                }
                if error == nil && !self.cancelled && activeConn === self.conn {
                    self.receiveLoop(for: activeConn)
                } else if error != nil && activeConn === self.conn {
                    self.fail()
                }
            }
        } else {
            activeConn.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self, weak activeConn] content, _, isComplete, error in
                guard let self = self, let activeConn = activeConn,
                      activeConn === self.conn, !self.cancelled else { return }
                if let chunk = content, !chunk.isEmpty {
                    self.streamRecvBuf.append(chunk)
                    while let frame = TurnWire.extractNextTcpFrame(from: &self.streamRecvBuf) {
                        self.handleDatagram(frame)
                    }
                }
                if !isComplete && error == nil && !self.cancelled && activeConn === self.conn {
                    self.receiveLoop(for: activeConn)
                } else if (isComplete || error != nil) && activeConn === self.conn {
                    self.fail()
                }
            }
        }
    }

    private func handleDatagram(_ data: Data) {
        if channelBound, let (ch, inner) = TurnWire.parseChannelData(data), ch == channelNum {
            onInboundPayload?(inner)
            return
        }
        if channelBound, let (peer, payload) = TurnWire.parseDataIndication(data),
           peer == "\(peerIp):\(peerPort)" {
            onInboundPayload?(payload)
            return
        }
        guard let pending = transaction, let response = TurnWire.parseResponse(data),
              data.subdata(in: 8..<20) == pending.id else { return }
        let codes: (success: UInt16, failure: UInt16)
        switch pending.operation {
        case .allocate: codes = (TurnWire.msgAllocateOk, TurnWire.msgAllocateErr)
        case .refresh: codes = (TurnWire.msgRefreshOk, TurnWire.msgRefreshErr)
        case .bind: codes = (TurnWire.msgChannelBindOk, TurnWire.msgChannelBindErr)
        }
        if response.msgType == codes.failure {
            let newRealm = response.realm ?? realm
            let challenged = response.errorCode == 438 || (response.errorCode == 401 && nonce == nil)
            guard challenged, nonceRetries < 2, let r = newRealm, let n = response.nonce, n != nonce else {
                fail()
                return
            }
            nonceRetries += 1
            realm = r
            nonce = n
            ha1Key = TurnWire.computeHa1(username: credentials.username, realm: r, password: credentials.credential)
            request(pending.operation, timeoutRetries: pending.timeoutRetries)
            return
        }
        guard response.msgType == codes.success else { return }
        transaction = nil
        nonceRetries = 0
        switch pending.operation {
        case .allocate:
            guard let address = response.relayedIpv4 else { fail(); return }
            relayedAddress = address
            request(.bind)
        case .refresh:
            request(.bind)
        case .bind:
            if !channelBound, let address = relayedAddress {
                channelBound = true
                udpFallbackTimer?.cancel()
                udpFallbackTimer = nil
                startRefreshTimer()
                onReady?(address)
            }
        }
    }

    private func request(_ operation: Operation, timeoutRetries: Int = 0) {
        let id = Self.randomTxId()
        let packet: Data?
        switch operation {
        case .allocate:
            packet = TurnWire.buildAllocateRequest(txId: id, lifetime: 600, username: credentials.username,
                                                   realm: realm, nonce: nonce, ha1Key: ha1Key)
        case .refresh, .bind:
            guard let r = realm, let n = nonce, let key = ha1Key else { fail(); return }
            if operation == .refresh {
                packet = TurnWire.buildRefreshRequest(txId: id, lifetime: 600,
                    username: credentials.username, realm: r, nonce: n, ha1Key: key)
            } else {
                // A successful ChannelBind creates or renews permission for this peer.
                packet = TurnWire.buildChannelBindRequest(txId: id, channelNumber: channelNum,
                    peerIpv4: peerIp, peerPort: peerPort,
                    username: credentials.username, realm: r, nonce: n, ha1Key: key)
            }
        }
        guard let packet = packet else { fail(); return }
        transaction = (operation, id, timeoutRetries)
        conn.send(content: packet, completion: .idempotent)
        if transport == .udp {
            for delay in [0.35, 0.90] {
                queue.asyncAfter(deadline: .now() + delay) { [weak self] in
                    guard let self = self, self.transaction?.id == id else { return }
                    self.conn.send(content: packet, completion: .idempotent)
                }
            }
        }
        let maintainingStream = usesStreamTransport && channelBound && operation != .allocate
        queue.asyncAfter(deadline: .now() + (maintainingStream ? 8 : 3)) { [weak self] in
            guard let self = self, self.transaction?.id == id else { return }
            if maintainingStream && timeoutRetries == 0 {
                self.request(operation, timeoutRetries: 1)
            } else {
                self.fail()
            }
        }
    }

    private func startRefreshTimer() {
        refreshTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + 200, repeating: 200)
        timer.setEventHandler { [weak self] in
            guard let self = self, !self.cancelled, self.transaction == nil else { return }
            self.request(.refresh)
        }
        timer.resume()
        refreshTimer = timer
    }

    private static func randomTxId() -> Data {
        Data((0..<12).map { _ in UInt8.random(in: 0...255) })
    }
}
