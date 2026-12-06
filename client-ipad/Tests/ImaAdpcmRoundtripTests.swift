import XCTest
@testable import LumaDeskProtocol

final class ImaAdpcmRoundtripTests: XCTestCase {
    func testStereoEncodeDecodeRoundtripIsMtuSafeAndPreservesWaveform() {
        var samples: [Int16] = []
        samples.reserveCapacity(480 * 2)
        for i in 0..<480 {
            let t = Double(i) / 48_000.0
            let l = Int16(sin(2.0 * Double.pi * 440.0 * t) * 16_000.0)
            let r = Int16(sin(2.0 * Double.pi * 880.0 * t) * 12_000.0)
            samples.append(l)
            samples.append(r)
        }

        let encoded = ImaAdpcmDecoder.encodeStereoPacket(samples)
        // 10ms stereo ADPCM = 6B header + 479B payload = 485B (4x smaller than 1920B raw PCM, well under 1200B MTU)
        XCTAssertEqual(encoded.count, 485)

        let decoded = ImaAdpcmDecoder.decodeStereoPacket(encoded)
        XCTAssertEqual(decoded.count, samples.count)
        XCTAssertEqual(decoded[0], samples[0])
        XCTAssertEqual(decoded[1], samples[1])

        // Check signal-to-noise fidelity across reconstructed waveform
        var maxErr: Int = 0
        for i in 0..<samples.count {
            maxErr = max(maxErr, abs(Int(decoded[i]) - Int(samples[i])))
        }
        XCTAssertLessThan(maxErr, 2500, "ADPCM reconstruction error too high: \(maxErr)")
    }
}
