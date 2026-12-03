import AVFoundation
import Foundation

final class LowLatencyAudioPlayer {
    private let engine = AVAudioEngine()
    private let playerNode = AVAudioPlayerNode()
    private let format: AVAudioFormat
    private var isStarted = false
    private let queue = DispatchQueue(label: "com.lumadesk.audio", qos: .userInteractive)
    private var scheduledCount = 0

    init() {
        self.format = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 48_000,
            channels: 2,
            interleaved: false
        )!
        engine.attach(playerNode)
        engine.connect(playerNode, to: engine.mainMixerNode, format: format)
    }

    func start() {
        queue.async { [weak self] in
            guard let self = self, !self.isStarted else { return }
            let session = AVAudioSession.sharedInstance()
            try? session.setCategory(.playback, mode: .gameChat, options: [.mixWithOthers])
            try? session.setPreferredIOBufferDuration(0.005)
            try? session.setActive(true)
            do {
                try self.engine.start()
                self.playerNode.play()
                self.isStarted = true
            } catch {}
        }
    }

    func stop() {
        queue.async { [weak self] in
            guard let self = self, self.isStarted else { return }
            self.playerNode.stop()
            self.engine.stop()
            self.scheduledCount = 0
            self.isStarted = false
        }
    }

    func enqueue(packet: AudioPacket) {
        queue.async { [weak self] in
            guard let self = self, self.isStarted else { return }
            // Drop excess buffered packets (>50ms) so latency never drifts
            if self.scheduledCount > 5 { return }

            let samples: [Int16]
            switch packet.codec {
            case .pcmS16Le:
                let count = packet.data.count / 2
                var arr = [Int16](repeating: 0, count: count)
                packet.data.withUnsafeBytes { raw in
                    let src = raw.bindMemory(to: UInt8.self)
                    for i in 0..<count {
                        arr[i] = Int16(bitPattern: UInt16(src[i * 2]) | (UInt16(src[i * 2 + 1]) << 8))
                    }
                }
                samples = arr
            case .imaAdpcm:
                samples = ImaAdpcmDecoder.decodeStereoPacket(packet.data)
            }

            let frameCount = samples.count / 2
            guard frameCount > 0,
                  let buffer = AVAudioPCMBuffer(pcmFormat: self.format, frameCapacity: AVAudioFrameCount(frameCount)),
                  let ch0 = buffer.floatChannelData?[0],
                  let ch1 = buffer.floatChannelData?[1] else {
                return
            }
            buffer.frameLength = AVAudioFrameCount(frameCount)
            let inv: Float = 1.0 / 32768.0
            for i in 0..<frameCount {
                ch0[i] = Float(samples[i * 2]) * inv
                ch1[i] = Float(samples[i * 2 + 1]) * inv
            }

            self.scheduledCount += 1
            self.playerNode.scheduleBuffer(buffer) { [weak self] in
                self?.queue.async {
                    self?.scheduledCount = max(0, (self?.scheduledCount ?? 1) - 1)
                }
            }
        }
    }
}
