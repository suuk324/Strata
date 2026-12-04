import Foundation

enum ArqStreamId {
    static let control: UInt8 = 0
    static let file: UInt8 = 1
    static let terminal: UInt8 = 2
}

enum ArqFlags {
    static let ack: UInt8 = 0x01
    static let fin: UInt8 = 0x02
    static let msgStart: UInt8 = 0x04
    static let msgEnd: UInt8 = 0x08
}

struct ArqPacket: Equatable {
    let streamId: UInt8
    var arqFlags: UInt8
    let msgSeq: UInt32
    var ackSeq: UInt32
    var ackSackMask: UInt16
    let payload: Data

    func encode() -> Data {
        var d = Data(capacity: 12 + payload.count)
        d.append(streamId)
        d.append(arqFlags)
        d.appendLE(msgSeq)
        d.appendLE(ackSeq)
        d.appendLE(ackSackMask)
        d.append(payload)
        return d
    }

    static func decode(_ bytes: Data) -> ArqPacket? {
        guard bytes.count >= 12 else { return nil }
        let s = bytes.startIndex
        return ArqPacket(
            streamId: bytes[s],
            arqFlags: bytes[s + 1],
            msgSeq: bytes.readUInt32LE(at: 2),
            ackSeq: bytes.readUInt32LE(at: 6),
            ackSackMask: bytes.readUInt16LE(at: 10),
            payload: bytes.subdata(in: (s + 12)..<bytes.endIndex)
        )
    }
}

final class ArqStreamEngine {
    let streamId: UInt8
    private var nextTxSeq: UInt32 = 1
    private var inFlight: [UInt32: (pkt: ArqPacket, lastSent: CFAbsoluteTime, retries: Int)] = [:]
    private var pendingTx: [ArqPacket] = []

    private var nextRxSeq: UInt32 = 1
    private var rxOoo: [UInt32: ArqPacket] = [:]
    private var assemblingMsg = Data()
    private var ackDirty = false
    var maxWindow: Int
    var rtoSec: Double = 0.12

    init(streamId: UInt8) {
        self.streamId = streamId
        self.maxWindow = (streamId == ArqStreamId.file) ? 32 : 64
    }

    func queueMessage(_ message: Data) {
        guard !message.isEmpty else { return }
        let chunkSize = LumaConstants.maxArqChunkPayload
        let totalChunks = (message.count + chunkSize - 1) / chunkSize
        for i in 0..<totalChunks {
            let start = message.startIndex + i * chunkSize
            let end = min(start + chunkSize, message.endIndex)
            var flags: UInt8 = 0
            if i == 0 { flags |= ArqFlags.msgStart }
            if i + 1 == totalChunks { flags |= ArqFlags.msgEnd }
            let seq = nextTxSeq
            nextTxSeq = nextTxSeq &+ 1
            if nextTxSeq == 0 { nextTxSeq = 1 }
            pendingTx.append(ArqPacket(
                streamId: streamId,
                arqFlags: flags,
                msgSeq: seq,
                ackSeq: cumulativeAck(),
                ackSackMask: sackMask(),
                payload: message.subdata(in: start..<end)
            ))
        }
    }

    var hasPendingMessages: Bool { !pendingTx.isEmpty }

    private func cumulativeAck() -> UInt32 {
        nextRxSeq > 0 ? nextRxSeq - 1 : 0
    }

    private func sackMask() -> UInt16 {
        var mask: UInt16 = 0
        for bit in 0..<16 {
            if rxOoo[nextRxSeq + 1 + UInt32(bit)] != nil {
                mask |= (1 << UInt16(bit))
            }
        }
        return mask
    }

    func onReceive(_ pkt: ArqPacket) -> [Data] {
        if pkt.ackSeq > 0 {
            let ack = pkt.ackSeq
            inFlight = inFlight.filter { $0.key > ack }
            for bit in 0..<16 {
                if (pkt.ackSackMask & (1 << UInt16(bit))) != 0 {
                    inFlight.removeValue(forKey: ack + 2 + UInt32(bit))
                }
            }
        }

        var completed: [Data] = []
        if pkt.msgSeq > 0 && !pkt.payload.isEmpty {
            ackDirty = true
            if rxOoo.count < 512 && pkt.msgSeq >= nextRxSeq && rxOoo[pkt.msgSeq] == nil {
                rxOoo[pkt.msgSeq] = pkt
                while let nextPkt = rxOoo.removeValue(forKey: nextRxSeq) {
                    nextRxSeq += 1
                    if (nextPkt.arqFlags & ArqFlags.msgStart) != 0 {
                        assemblingMsg.removeAll(keepingCapacity: true)
                    }
                    assemblingMsg.append(nextPkt.payload)
                    if (nextPkt.arqFlags & ArqFlags.msgEnd) != 0 {
                        completed.append(assemblingMsg)
                        assemblingMsg = Data()
                    }
                }
            }
        }
        return completed
    }

    func pollTransmit(now: CFAbsoluteTime = CFAbsoluteTimeGetCurrent()) -> [ArqPacket] {
        var out: [ArqPacket] = []
        let ack = cumulativeAck()
        let sack = sackMask()

        let sortedKeys = inFlight.keys.sorted()
        for k in sortedKeys {
            if var entry = inFlight[k] {
                let effRto = min(0.90, rtoSec * Double(1 << min(entry.retries, 3)))
                guard now - entry.lastSent >= effRto else { continue }
                entry.pkt.ackSeq = ack
                entry.pkt.ackSackMask = sack
                entry.lastSent = now
                entry.retries += 1
                inFlight[k] = entry
                out.append(entry.pkt)
                ackDirty = false
            }
        }

        while inFlight.count < maxWindow && !pendingTx.isEmpty {
            var pkt = pendingTx.removeFirst()
            pkt.ackSeq = ack
            pkt.ackSackMask = sack
            out.append(pkt)
            inFlight[pkt.msgSeq] = (pkt: pkt, lastSent: now, retries: 0)
            ackDirty = false
        }

        if ackDirty {
            ackDirty = false
            out.append(ArqPacket(
                streamId: streamId,
                arqFlags: ArqFlags.ack,
                msgSeq: 0,
                ackSeq: ack,
                ackSackMask: sack,
                payload: Data()
            ))
        }

        return out
    }
}
