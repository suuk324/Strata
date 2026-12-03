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
    static let msgCreatePermReq: UInt16 = 0x0008
    static let msgChannelBindReq: UInt16 = 0x0009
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

    static func wrapChannelData(channel: UInt16, payload: Data) -> Data {
        var out = Data(capacity: 4 + payload.count)
        out.append(UInt8((channel >> 8) & 0xFF))
        out.append(UInt8(channel & 0xFF))
        let len = UInt16(payload.count)
        out.append(UInt8((len >> 8) & 0xFF))
        out.append(UInt8(len & 0xFF))
        out.append(payload)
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

    static func parseTurnHostPort(_ url: String) -> (String, UInt16)? {
        var s = url.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.hasPrefix("turns:") { s = String(s.dropFirst(6)) }
        else if s.hasPrefix("turn:") { s = String(s.dropFirst(5)) }
        if let qIdx = s.firstIndex(of: "?") { s = String(s[..<qIdx]) }
        guard !s.isEmpty else { return nil }
        if let colon = s.lastIndex(of: ":"), let port = UInt16(s[s.index(after: colon)...]) {
            return (String(s[..<colon]), port)
        }
        return (s, 3478)
    }
}
