import CryptoKit
import Foundation

final class LumaKeyExchange {
    let privateKey: Curve25519.KeyAgreement.PrivateKey

    init() {
        self.privateKey = Curve25519.KeyAgreement.PrivateKey()
    }

    init(rawPrivateBytes: Data) throws {
        self.privateKey = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: rawPrivateBytes)
    }

    var publicKeyData: Data {
        privateKey.publicKey.rawRepresentation
    }

    var publicKeyBase64: String {
        publicKeyData.base64EncodedString()
    }

    func deriveSessionKey(peerPublicKeyData: Data, saltData: Data) throws -> SymmetricKey {
        let peerKey = try Curve25519.KeyAgreement.PublicKey(rawRepresentation: peerPublicKeyData)
        let shared = try privateKey.sharedSecretFromKeyAgreement(with: peerKey)
        return shared.hkdfDerivedSymmetricKey(
            using: SHA256.self,
            salt: saltData,
            sharedInfo: Data("lumadesk-v2-session".utf8),
            outputByteCount: 32
        )
    }

    func deriveSessionKey(peerPublicKeyB64: String, saltB64: String) throws -> SymmetricKey {
        guard let peerPubData = Data(base64Encoded: peerPublicKeyB64),
              let saltData = Data(base64Encoded: saltB64) else {
            throw NSError(domain: "LumaCrypto", code: -1, userInfo: [NSLocalizedDescriptionKey: "Invalid handshake key base64"])
        }
        return try deriveSessionKey(peerPublicKeyData: peerPubData, saltData: saltData)
    }
}

enum HostIdentityVerifier {
    static func handshakeTranscript(clientEph: Data, serverEph: Data, salt: Data) -> Data {
        var msg = Data("LD1".utf8)
        msg.append(clientEph)
        msg.append(serverEph)
        msg.append(salt)
        return msg
    }

    static func verifyHandshakeSignature(
        hostIdentityPub: Data,
        clientEph: Data,
        serverEph: Data,
        salt: Data,
        signature: Data
    ) -> Bool {
        guard let pubKey = try? Curve25519.Signing.PublicKey(rawRepresentation: hostIdentityPub) else {
            return false
        }
        let msg = handshakeTranscript(clientEph: clientEph, serverEph: serverEph, salt: salt)
        return pubKey.isValidSignature(signature, for: msg)
    }

    static func fingerprintHex(_ hostIdentityPub: Data) -> String {
        let digest = SHA256.hash(data: hostIdentityPub)
        return Data(digest.prefix(8)).hexString.uppercased()
    }
}

final class SessionCipher {
    private let key: SymmetricKey

    init(key: SymmetricKey) {
        self.key = key
    }

    private func buildNonce(direction: UInt8, channel: UInt8, seq: UInt64) throws -> AES.GCM.Nonce {
        var bytes = Data(capacity: 12)
        bytes.append(direction)
        bytes.append(channel)
        bytes.append(0)
        bytes.append(0)
        bytes.appendLE(seq)
        return try AES.GCM.Nonce(data: bytes)
    }

    func encrypt(direction: UInt8, channel: UInt8, seq: UInt64, aad: Data, plaintext: Data) throws -> Data {
        let nonce = try buildNonce(direction: direction, channel: channel, seq: seq)
        let sealed = try AES.GCM.seal(plaintext, using: key, nonce: nonce, authenticating: aad)
        var out = Data(capacity: sealed.ciphertext.count + sealed.tag.count)
        out.append(sealed.ciphertext)
        out.append(sealed.tag)
        return out
    }

    func decrypt(direction: UInt8, channel: UInt8, seq: UInt64, aad: Data, ciphertextAndTag: Data) throws -> Data {
        guard ciphertextAndTag.count >= 16 else {
            throw NSError(domain: "LumaCrypto", code: -2, userInfo: [NSLocalizedDescriptionKey: "Ciphertext shorter than GCM tag"])
        }
        let nonce = try buildNonce(direction: direction, channel: channel, seq: seq)
        let split = ciphertextAndTag.endIndex - 16
        let ct = ciphertextAndTag[ciphertextAndTag.startIndex..<split]
        let tag = ciphertextAndTag[split..<ciphertextAndTag.endIndex]
        let box = try AES.GCM.SealedBox(nonce: nonce, ciphertext: ct, tag: tag)
        return try AES.GCM.open(box, using: key, authenticating: aad)
    }

    func sealUdpPacket(sessionId: UInt32, channel: UdpChannel, seq: UInt64, plaintext: Data) throws -> Data {
        let hdr = UdpEnvelopeHeader(sessionId: sessionId, channel: channel, flags: 0x01, seq: seq)
        let hdrData = hdr.toData()
        let ct = try encrypt(direction: LumaConstants.directionC2S, channel: channel.rawValue, seq: seq, aad: hdrData, plaintext: plaintext)
        var out = Data(capacity: hdrData.count + ct.count)
        out.append(hdrData)
        out.append(ct)
        return out
    }

    func openUdpPacket(_ datagram: Data) throws -> (UdpEnvelopeHeader, Data) {
        guard let hdr = UdpEnvelopeHeader.parse(datagram) else {
            throw NSError(domain: "LumaCrypto", code: -3, userInfo: [NSLocalizedDescriptionKey: "Invalid UDP envelope"])
        }
        guard (hdr.flags & 0x01) != 0 else {
            throw NSError(domain: "LumaCrypto", code: -4, userInfo: [NSLocalizedDescriptionKey: "Unencrypted packet rejected"])
        }
        let aad = datagram.subdata(in: datagram.startIndex..<(datagram.startIndex + 16))
        let body = datagram.subdata(in: (datagram.startIndex + 16)..<datagram.endIndex)
        let pt = try decrypt(direction: LumaConstants.directionS2C, channel: hdr.channel.rawValue, seq: hdr.seq, aad: aad, ciphertextAndTag: body)
        return (hdr, pt)
    }
}

/// Bit-exact RFC 6479 256-bit sliding anti-replay window matching Rust `ReplayWindow`.
struct ReplayWindow {
    private var maxSeq: UInt64 = 0
    private var bitmap: [UInt64] = [0, 0, 0, 0]

    mutating func checkAndAccept(_ seq: UInt64) -> Bool {
        if seq == 0 { return false }
        if maxSeq == 0 {
            maxSeq = seq
            bitmap = [1, 0, 0, 0]
            return true
        }
        if seq > maxSeq {
            let shift = Int(min(seq - maxSeq, 256))
            shiftLeft(shift)
            bitmap[0] |= 1
            maxSeq = seq
            return true
        }
        let diff = Int(maxSeq - seq)
        if diff >= 256 { return false }
        let word = diff / 64
        let bit = diff % 64
        let mask: UInt64 = 1 << UInt64(bit)
        if (bitmap[word] & mask) != 0 { return false }
        bitmap[word] |= mask
        return true
    }

    private mutating func shiftLeft(_ shift: Int) {
        if shift >= 256 {
            bitmap = [0, 0, 0, 0]
            return
        }
        let wordShift = shift / 64
        let bitShift = shift % 64
        var next: [UInt64] = [0, 0, 0, 0]
        for i in 0..<4 {
            if i + wordShift < 4 {
                next[i + wordShift] |= bitmap[i] << UInt64(bitShift)
            }
            if bitShift > 0 && i + wordShift + 1 < 4 {
                next[i + wordShift + 1] |= bitmap[i] >> UInt64(64 - bitShift)
            }
        }
        bitmap = next
    }
}
