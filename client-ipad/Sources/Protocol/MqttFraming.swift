import Foundation

enum MqttFraming {
    static func takePacket(from buffer: inout Data) -> Data? {
        guard buffer.count >= 2 else { return nil }
        let start = buffer.startIndex
        var length = 0
        for offset in 1...4 {
            guard offset < buffer.count else { return nil }
            let byte = buffer[start + offset]
            length |= Int(byte & 0x7f) << (7 * (offset - 1))
            if byte & 0x80 == 0 {
                let end = start + offset + 1 + length
                guard end <= buffer.endIndex else { return nil }
                let packet = buffer.subdata(in: start..<end)
                buffer.removeFirst(end - start)
                return packet
            }
        }
        return nil
    }
}
