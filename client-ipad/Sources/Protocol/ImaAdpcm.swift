import Foundation

enum ImaAdpcmDecoder {
    private static let indexTable: [Int32] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8]
    private static let stepTable: [Int32] = [
        7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
        73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
        494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
        2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
        10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767
    ]

    private struct State {
        var predictor: Int32
        var stepIndex: Int32

        mutating func encodeSample(_ sample: Int16) -> UInt8 {
            let step = ImaAdpcmDecoder.stepTable[Int(stepIndex)]
            var diff = Int32(sample) - predictor
            var nibble: UInt8 = 0
            if diff < 0 {
                nibble = 8
                diff = -diff
            }
            var delta = step >> 3
            if diff >= step {
                nibble |= 4
                diff -= step
                delta += step
            }
            if diff >= (step >> 1) {
                nibble |= 2
                diff -= step >> 1
                delta += step >> 1
            }
            if diff >= (step >> 2) {
                nibble |= 1
                delta += step >> 2
            }
            if (nibble & 8) != 0 {
                predictor -= delta
            } else {
                predictor += delta
            }
            predictor = max(-32768, min(32767, predictor))
            stepIndex = max(0, min(88, stepIndex + ImaAdpcmDecoder.indexTable[Int(nibble)]))
            return nibble
        }

        mutating func decodeNibble(_ nibble: UInt8) -> Int16 {
            let step = ImaAdpcmDecoder.stepTable[Int(stepIndex)]
            var delta = step >> 3
            if (nibble & 4) != 0 { delta += step }
            if (nibble & 2) != 0 { delta += step >> 1 }
            if (nibble & 1) != 0 { delta += step >> 2 }
            if (nibble & 8) != 0 {
                predictor -= delta
            } else {
                predictor += delta
            }
            predictor = max(-32768, min(32767, predictor))
            stepIndex = max(0, min(88, stepIndex + ImaAdpcmDecoder.indexTable[Int(nibble & 0x0F)]))
            return Int16(predictor)
        }
    }

    static func decodeStereoPacket(_ data: Data) -> [Int16] {
        guard data.count >= 6 else { return [] }
        let base = data.startIndex
        let lPred = Int16(bitPattern: UInt16(data[base]) | (UInt16(data[base + 1]) << 8))
        let lIdx = min(Int32(data[base + 2]), 88)
        let rPred = Int16(bitPattern: UInt16(data[base + 3]) | (UInt16(data[base + 4]) << 8))
        let rIdx = min(Int32(data[base + 5]), 88)

        var left = State(predictor: Int32(lPred), stepIndex: lIdx)
        var right = State(predictor: Int32(rPred), stepIndex: rIdx)

        let frames = 1 + (data.count - 6)
        var out: [Int16] = []
        out.reserveCapacity(frames * 2)
        out.append(lPred)
        out.append(rPred)

        for i in 6..<data.count {
            let byte = data[base + i]
            out.append(left.decodeNibble(byte & 0x0F))
            out.append(right.decodeNibble((byte >> 4) & 0x0F))
        }
        return out
    }

    /// Selects the optimal initial IMA-ADPCM step index from the opening slope so the very first
    /// encoded nibble tracks loud voice transients without slew-rate distortion or 100 Hz packet clicks.
    private static func initialStepIndex(s0: Int16, s1: Int16) -> Int32 {
        let delta = abs(Int32(s1) - Int32(s0))
        let target = max(7, (delta * 2) / 3)
        for idx in 0..<stepTable.count {
            if stepTable[idx] >= target {
                return Int32(idx)
            }
        }
        return Int32(stepTable.count - 1)
    }

    /// Bit-exact mirror of Rust `lumadesk_proto::audio_codec::encode_stereo_packet` (4:1 zero-delay).
    static func encodeStereoPacket(_ samples: [Int16]) -> Data {
        let frames = samples.count / 2
        guard frames > 0 else { return Data() }
        let lIdx = frames > 1 ? initialStepIndex(s0: samples[0], s1: samples[2]) : 0
        let rIdx = frames > 1 ? initialStepIndex(s0: samples[1], s1: samples[3]) : 0
        var left = State(predictor: Int32(samples[0]), stepIndex: lIdx)
        var right = State(predictor: Int32(samples[1]), stepIndex: rIdx)

        var out = Data(capacity: 6 + frames)
        let l0 = UInt16(bitPattern: samples[0])
        let r0 = UInt16(bitPattern: samples[1])
        out.append(UInt8(l0 & 0xFF))
        out.append(UInt8(l0 >> 8))
        out.append(UInt8(lIdx))
        out.append(UInt8(r0 & 0xFF))
        out.append(UInt8(r0 >> 8))
        out.append(UInt8(rIdx))

        if frames > 1 {
            for i in 1..<frames {
                let ln = left.encodeSample(samples[i * 2])
                let rn = right.encodeSample(samples[i * 2 + 1])
                out.append((ln & 0x0F) | ((rn & 0x0F) << 4))
            }
        }
        return out
    }
}
