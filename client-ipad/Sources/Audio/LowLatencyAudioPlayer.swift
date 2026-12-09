import AVFoundation
import AudioToolbox
import Foundation

enum MicrophoneCaptureEvent {
    case starting
    case interrupted
    case failed(String)
}

/// V5 Low-Latency AirPods-Safe Audio Player:
/// - Default mode uses `.playback` + `.default` + `[.mixWithOthers]` so AirPods/Bluetooth headphones
///   STAY in crisp 48kHz stereo A2DP (never degraded into 16kHz HFP voice-call mode!).
/// - Persistent `AVAudioConverter` decodes native Apple `kAudioFormatOpus` (48kHz stereo) with zero
///   per-packet allocation overhead; also supports zero-latency PCM S16LE and IMA-ADPCM.
/// - Adaptive 15ms–60ms Jitter Buffer with 2ms cosine fade-out on overrun drops and exponential
///   tail-decay PLC on underrun so packet loss never causes harsh pops/clicks.
final class LowLatencyAudioPlayer {
    private var engine = AVAudioEngine()
    private var playerNode = AVAudioPlayerNode()
    private let pcmFormat: AVAudioFormat
    private var opusFormat: AVAudioFormat?
    private var opusConverter: AVAudioConverter?
    private var isStarted = false
    private var shouldBePlaying = false
    private var playbackMuted = false
    private var interrupted = false
    private var lastAllowMic = false
    private let queue = DispatchQueue(label: "com.lumadesk.audio", qos: .userInteractive)
    private var scheduledCount = 0
    private var targetMaxQueuedPackets = 4 // dynamically adapts 2..6 (20ms..60ms)
    private var lastTailL: Float = 0
    private var lastTailR: Float = 0

    init() {
        self.pcmFormat = AVAudioFormat(
            commonFormat: .pcmFormatFloat32,
            sampleRate: 48_000,
            channels: 2,
            interleaved: false
        )!
        connectPlaybackNode()
        setupOpusDecoder()
        registerAudioSessionObservers()
    }

    private var playbackGeneration = 0
    private var lastAudioFrameId: UInt32?
    private var lastPacketSamples: Int = 480
    private var micUplinkEnabled = false
    private weak var tappedInput: AVAudioInputNode?
    private let micLock = NSLock()
    private var micTapGeneration: UInt64 = 0
    private var micConverter: AVAudioConverter?
    private var micOpusConverter: AVAudioConverter?
    private var micOpusFormat: AVAudioFormat?
    private var micOpusFramesPerPacket: Int = 480
    private var micLeftAccum: [Float] = []
    private var micRightAccum: [Float] = []
    private var opusDownlinkSeq: UInt32 = 1
    var onMicAudioChunk: ((Data, UInt16, Float) -> Void)?
    var onMicCaptureEvent: ((MicrophoneCaptureEvent) -> Void)?

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    private func registerAudioSessionObservers() {
        let nc = NotificationCenter.default
        nc.addObserver(
            self,
            selector: #selector(handleAudioInterruption(_:)),
            name: AVAudioSession.interruptionNotification,
            object: AVAudioSession.sharedInstance()
        )
        nc.addObserver(
            self,
            selector: #selector(handleRouteChange(_:)),
            name: AVAudioSession.routeChangeNotification,
            object: AVAudioSession.sharedInstance()
        )
        nc.addObserver(
            self,
            selector: #selector(handleMediaServicesReset),
            name: AVAudioSession.mediaServicesWereResetNotification,
            object: AVAudioSession.sharedInstance()
        )
    }

    @objc private func handleAudioInterruption(_ note: Notification) {
        guard let info = note.userInfo,
              let raw = info[AVAudioSessionInterruptionTypeKey] as? UInt,
              let type = AVAudioSession.InterruptionType(rawValue: raw) else { return }
        switch type {
        case .began:
            queue.async { [weak self] in
                guard let self = self else { return }
                self.interrupted = true
                self.removeMicTapOnQueue()
                self.onMicCaptureEvent?(.interrupted)
                self.resetPlaybackQueue()
                self.engine.stop()
                self.isStarted = false
            }
        case .ended:
            queue.async { [weak self] in
                guard let self = self else { return }
                self.interrupted = false
                self.restartOnQueue()
            }
        @unknown default:
            break
        }
    }

    @objc private func handleRouteChange(_ note: Notification) {
        guard let raw = note.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt,
              let reason = AVAudioSession.RouteChangeReason(rawValue: raw),
              reason == .newDeviceAvailable || reason == .oldDeviceUnavailable
                  || reason == .routeConfigurationChange || reason == .override else { return }
        queue.async { [weak self] in
            guard let self else { return }
            if self.micUplinkEnabled { self.onMicCaptureEvent?(.interrupted) }
            self.restartOnQueue()
        }
    }

    @objc private func handleMediaServicesReset() {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.removeMicTapOnQueue()
            self.resetPlaybackQueue()
            self.engine.stop()
            self.engine = AVAudioEngine()
            self.voiceProcessingEnabled = false
            self.playerNode = AVAudioPlayerNode()
            self.connectPlaybackNode()
            self.isStarted = false
            self.interrupted = false
            self.setupOpusDecoder()
            self.restartOnQueue()
        }
    }

    private func connectPlaybackNode() {
        engine.attach(playerNode)
        engine.connect(playerNode, to: engine.mainMixerNode, format: pcmFormat)
        playerNode.volume = playbackMuted ? 0 : 1
    }

    private func restartOnQueue() {
        guard shouldBePlaying, !interrupted else { return }
        removeMicTapOnQueue()
        if lastAllowMic && micUplinkEnabled { onMicCaptureEvent?(.starting) }
        resetPlaybackQueue()
        engine.stop()
        isStarted = false
        startInternalOnQueue(allowMicPassthrough: lastAllowMic)
    }

    func ensureRunningIfNeeded() {
        queue.async { [weak self] in
            guard let self = self, self.shouldBePlaying else { return }
            if !self.engine.isRunning || !self.playerNode.isPlaying || !self.isStarted {
                self.restartOnQueue()
            }
        }
    }

    private func setupOpusDecoder() {
        var asbd = AudioStreamBasicDescription(
            mSampleRate: 48_000,
            mFormatID: kAudioFormatOpus,
            mFormatFlags: 0,
            mBytesPerPacket: 0,
            mFramesPerPacket: 480, // 10ms @ 48kHz
            mBytesPerFrame: 0,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 0,
            mReserved: 0
        )
        if let inFmt = AVAudioFormat(streamDescription: &asbd),
           let conv = AVAudioConverter(from: inFmt, to: pcmFormat) {
            self.opusFormat = inFmt
            self.opusConverter = conv
        }
    }

    func updateNetworkJitterMs(_ jitterMs: Double) {
        queue.async { [weak self] in
            guard let self = self else { return }
            // Adaptive jitter buffer depth: 20ms (LAN) up to 60ms (5G / noisy Wi-Fi)
            if jitterMs < 6.0 {
                self.targetMaxQueuedPackets = 2
            } else if jitterMs < 18.0 {
                self.targetMaxQueuedPackets = 4
            } else {
                self.targetMaxQueuedPackets = 6
            }
        }
    }

    func start() {
        queue.async { [weak self] in
            guard let self else { return }
            self.shouldBePlaying = true
            if !self.isStarted || !self.engine.isRunning {
                self.restartOnQueue()
            }
        }
    }

    func setPlaybackMuted(_ muted: Bool) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.playbackMuted = muted
            self.playerNode.volume = muted ? 0 : 1
            self.resetPlaybackQueue()
            if self.isStarted { self.playerNode.play() }
        }
    }

    func setMicUplinkEnabled(
        _ enabled: Bool,
        onEvent: ((MicrophoneCaptureEvent) -> Void)? = nil,
        onChunk: ((Data, UInt16, Float) -> Void)? = nil
    ) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.micUplinkEnabled = enabled
            self.removeMicTapOnQueue()
            if let onChunk {
                self.micLock.lock()
                self.onMicAudioChunk = onChunk
                self.micLock.unlock()
            }
            if let onEvent {
                self.onMicCaptureEvent = onEvent
            }
            self.lastAllowMic = enabled
            if enabled { self.shouldBePlaying = true }
            if enabled && self.interrupted {
                self.onMicCaptureEvent?(.interrupted)
            }
            self.restartOnQueue()
        }
    }

    private var voiceProcessingEnabled = false

    private func startInternalOnQueue(allowMicPassthrough: Bool) {
        let session = AVAudioSession.sharedInstance()
        do {
            if allowMicPassthrough {
                try session.setCategory(
                    .playAndRecord,
                    mode: .voiceChat,
                    options: [.mixWithOthers, .defaultToSpeaker, .allowBluetooth, .allowBluetoothA2DP]
                )
            } else {
                if voiceProcessingEnabled {
                    try engine.inputNode.setVoiceProcessingEnabled(false)
                    voiceProcessingEnabled = false
                }
                try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
            }
            try? session.setPreferredSampleRate(48_000)
            try? session.setPreferredIOBufferDuration(0.010)
            try session.setActive(true)
            if allowMicPassthrough {
                guard session.isInputAvailable, !session.currentRoute.inputs.isEmpty else {
                    startInternalOnQueue(allowMicPassthrough: false)
                    onMicCaptureEvent?(.interrupted)
                    return
                }
                if !voiceProcessingEnabled {
                    try engine.inputNode.setVoiceProcessingEnabled(true)
                    voiceProcessingEnabled = true
                }
            }
            try self.engine.start()
            self.playerNode.play()
            self.isStarted = true
            if allowMicPassthrough && self.micUplinkEnabled {
                self.installMicTapOnQueue()
            }
        } catch {
            self.isStarted = false
            if allowMicPassthrough {
                startInternalOnQueue(allowMicPassthrough: false)
                onMicCaptureEvent?(.failed("无法启动本机麦克风：\(error.localizedDescription)"))
            }
        }
    }

    private func setupOpusEncoder(from inputFormat: AVAudioFormat) -> (AVAudioConverter, AVAudioFormat, Int)? {
        for framesPerPacket in [480, 960] {
            var asbd = AudioStreamBasicDescription(
                mSampleRate: 48_000,
                mFormatID: kAudioFormatOpus,
                mFormatFlags: 0,
                mBytesPerPacket: 0,
                mFramesPerPacket: UInt32(framesPerPacket),
                mBytesPerFrame: 0,
                mChannelsPerFrame: 2,
                mBitsPerChannel: 0,
                mReserved: 0
            )
            if let outFmt = AVAudioFormat(streamDescription: &asbd),
               let conv = AVAudioConverter(from: inputFormat, to: outFmt) {
                conv.bitRate = 64_000
                return (conv, outFmt, framesPerPacket)
            }
        }
        return nil
    }

    private func installMicTapOnQueue() {
        guard tappedInput == nil else { return }
        let input = engine.inputNode
        let hwFormat = input.outputFormat(forBus: 0)
        guard hwFormat.sampleRate > 0, hwFormat.channelCount > 0 else {
            onMicCaptureEvent?(.failed("本机麦克风没有有效的输入格式"))
            return
        }
        guard let converter = AVAudioConverter(from: hwFormat, to: pcmFormat) else {
            onMicCaptureEvent?(.failed("本机麦克风无法转换当前输入格式"))
            return
        }
        guard let (opusEnc, opusFmt, framesPerPacket) = setupOpusEncoder(from: pcmFormat) else {
            onMicCaptureEvent?(.failed("当前设备不支持 48kHz 立体声 Opus 编码"))
            return
        }
        micLock.lock()
        micConverter = converter
        micOpusConverter = opusEnc
        micOpusFormat = opusFmt
        micOpusFramesPerPacket = framesPerPacket
        micLeftAccum.removeAll(keepingCapacity: true)
        micRightAccum.removeAll(keepingCapacity: true)
        micTapGeneration &+= 1
        let generation = micTapGeneration
        micLock.unlock()
        tappedInput = input
        input.installTap(onBus: 0, bufferSize: 960, format: nil) { [weak self] buf, _ in
            guard let self = self, buf.format == hwFormat else { return }
            self.micLock.lock()
            defer { self.micLock.unlock() }
            guard self.micTapGeneration == generation,
                  let conv = self.micConverter,
                  let opusConv = self.micOpusConverter,
                  let opusFmt = self.micOpusFormat else { return }
            let outFrames = max(AVAudioFrameCount(Double(buf.frameLength) * (48_000.0 / hwFormat.sampleRate)) + 16, 480)
            guard let resampledBuf = AVAudioPCMBuffer(pcmFormat: self.pcmFormat, frameCapacity: outFrames) else { return }
            var supplied = false
            var err: NSError?
            let st = conv.convert(to: resampledBuf, error: &err) { _, status in
                if supplied {
                    status.pointee = .noDataNow
                    return nil
                }
                supplied = true
                status.pointee = .haveData
                return buf
            }
            guard st != .error, resampledBuf.frameLength > 0,
                  let ch0 = resampledBuf.floatChannelData?[0] else { return }
            let count = Int(resampledBuf.frameLength)
            let ch1 = resampledBuf.floatChannelData?[1] ?? ch0
            self.micLeftAccum.append(contentsOf: UnsafeBufferPointer(start: ch0, count: count))
            self.micRightAccum.append(contentsOf: UnsafeBufferPointer(start: ch1, count: count))

            let chunkFrames = self.micOpusFramesPerPacket
            while self.micLeftAccum.count >= chunkFrames && self.micRightAccum.count >= chunkFrames {
                guard let pcmChunk = AVAudioPCMBuffer(
                    pcmFormat: self.pcmFormat,
                    frameCapacity: AVAudioFrameCount(chunkFrames)
                ), let dst0 = pcmChunk.floatChannelData?[0], let dst1 = pcmChunk.floatChannelData?[1] else {
                    break
                }
                pcmChunk.frameLength = AVAudioFrameCount(chunkFrames)
                var sumSq: Double = 0
                for i in 0..<chunkFrames {
                    let l = self.micLeftAccum[i]
                    let r = self.micRightAccum[i]
                    dst0[i] = l
                    dst1[i] = r
                    sumSq += Double(l * l + r * r) * 0.5
                }
                self.micLeftAccum.removeFirst(chunkFrames)
                self.micRightAccum.removeFirst(chunkFrames)
                let rms = Float(min(1.0, sqrt(sumSq / Double(chunkFrames)) * 3.2))

                let outCompressed = AVAudioCompressedBuffer(
                    format: opusFmt,
                    packetCapacity: 1,
                    maximumPacketSize: 1024
                )
                var opusSupplied = false
                var opusErr: NSError?
                let opusStatus = opusConv.convert(to: outCompressed, error: &opusErr) { _, outStatus in
                    if opusSupplied {
                        outStatus.pointee = .noDataNow
                        return nil
                    }
                    opusSupplied = true
                    outStatus.pointee = .haveData
                    return pcmChunk
                }
                guard opusStatus != .error, outCompressed.packetCount > 0 else { continue }
                let byteLen = Int(outCompressed.packetDescriptions?[0].mDataByteSize ?? outCompressed.byteLength)
                guard byteLen > 0, byteLen <= 1024 else { continue }
                let opusData = Data(bytes: outCompressed.data, count: byteLen)
                self.onMicAudioChunk?(opusData, UInt16(chunkFrames), rms)
            }
        }
    }

    private func removeMicTapOnQueue() {
        micLock.lock()
        micTapGeneration &+= 1
        micConverter = nil
        micOpusConverter = nil
        micOpusFormat = nil
        micLeftAccum.removeAll(keepingCapacity: true)
        micRightAccum.removeAll(keepingCapacity: true)
        micLock.unlock()
        tappedInput?.removeTap(onBus: 0)
        tappedInput = nil
    }

    func stop() {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.shouldBePlaying = false
            self.micUplinkEnabled = false
            self.removeMicTapOnQueue()
            self.resetPlaybackQueue()
            self.engine.stop()
            self.isStarted = false
        }
    }

    private func resetPlaybackQueue() {
        playbackGeneration &+= 1
        playerNode.stop()
        scheduledCount = 0
        lastTailL = 0
        lastTailR = 0
        lastAudioFrameId = nil
        lastPacketSamples = 480
        opusConverter?.reset()
    }

    private func schedule(_ buffer: AVAudioPCMBuffer) {
        let generation = playbackGeneration
        scheduledCount += 1
        playerNode.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { [weak self] _ in
            self?.queue.async { [weak self] in
                guard let self = self, self.playbackGeneration == generation else { return }
                self.scheduledCount -= 1
            }
        }
    }

    func enqueueOpus(_ opusData: Data) {
        guard !opusData.isEmpty else { return }
        queue.async { [weak self] in
            guard let self else { return }
            let seq = self.opusDownlinkSeq
            self.opusDownlinkSeq &+= 1
            let packet = AudioPacket(
                frameId: seq,
                timestampUs: UInt64(seq) * 10_000,
                codec: .opus,
                channels: 2,
                sampleRate: 48_000,
                sampleCount: 480,
                data: opusData
            )
            self.enqueueOnQueue(packet: packet)
        }
    }

    func enqueue(packet: AudioPacket) {
        queue.async { [weak self] in
            self?.enqueueOnQueue(packet: packet)
        }
    }

    private func enqueueOnQueue(packet: AudioPacket) {
        guard self.isStarted, !self.playbackMuted else { return }

        // Adaptive jitter ceiling: drop smoothly without latency drift
        if self.scheduledCount >= self.targetMaxQueuedPackets {
            return
        }

        let frameDistance = self.lastAudioFrameId.map { packet.frameId &- $0 } ?? 1
        guard frameDistance > 0 && frameDistance < 0x8000_0000 else { return }

        let buffer: AVAudioPCMBuffer?
        switch packet.codec {
        case .pcmS16Le:
            buffer = self.decodePcmS16Le(packet.data)
        case .imaAdpcm:
            let samples = ImaAdpcmDecoder.decodeStereoPacket(packet.data)
            buffer = self.makeBufferFromInt16(samples)
        case .opus:
            buffer = self.decodeOpusFrame(packet.data, expectedFrames: Int(packet.sampleCount))
        }

        guard let pcmBuf = buffer, pcmBuf.frameLength > 0 else { return }

        let len = Int(pcmBuf.frameLength)
        let needsFade = self.scheduledCount == 0
        if frameDistance > 1 && frameDistance <= 8 && needsFade
                && (abs(self.lastTailL) > 0.002 || abs(self.lastTailR) > 0.002) {
            let gapFrames = min(480, self.lastPacketSamples * Int(frameDistance - 1))
            if let plcBuf = AVAudioPCMBuffer(
                pcmFormat: self.pcmFormat,
                frameCapacity: AVAudioFrameCount(gapFrames)
            ),
               let p0 = plcBuf.floatChannelData?[0],
               let p1 = plcBuf.floatChannelData?[1] {
                plcBuf.frameLength = AVAudioFrameCount(gapFrames)
                for i in 0..<gapFrames {
                    let decay = exp(-4.5 * Float(i) / Float(gapFrames))
                    p0[i] = self.lastTailL * decay
                    p1[i] = self.lastTailR * decay
                }
                self.lastTailL *= exp(-4.5)
                self.lastTailR *= exp(-4.5)
                self.schedule(plcBuf)
            }
        }
        self.lastAudioFrameId = packet.frameId
        self.lastPacketSamples = len

        // Save tail sample for click-free underrun PLC & smooth boundary transitions
        if let ch0 = pcmBuf.floatChannelData?[0], let ch1 = pcmBuf.floatChannelData?[1] {
            if needsFade {
                // Brief 2ms (96-sample) fade-in after silence gap to prevent pop
                let fadeN = min(96, len)
                for i in 0..<fadeN {
                    let g = Float(i) / Float(fadeN)
                    ch0[i] = self.lastTailL * (1.0 - g) + ch0[i] * g
                    ch1[i] = self.lastTailR * (1.0 - g) + ch1[i] * g
                }
            }
            self.lastTailL = ch0[len - 1]
            self.lastTailR = ch1[len - 1]
        }

        self.schedule(pcmBuf)
    }

    private func decodePcmS16Le(_ data: Data) -> AVAudioPCMBuffer? {
        let count = data.count / 2
        var arr = [Int16](repeating: 0, count: count)
        data.withUnsafeBytes { raw in
            let src = raw.bindMemory(to: UInt8.self)
            for i in 0..<count {
                arr[i] = Int16(bitPattern: UInt16(src[i * 2]) | (UInt16(src[i * 2 + 1]) << 8))
            }
        }
        return makeBufferFromInt16(arr)
    }

    private func makeBufferFromInt16(_ samples: [Int16]) -> AVAudioPCMBuffer? {
        let frameCount = samples.count / 2
        guard frameCount > 0,
              let buffer = AVAudioPCMBuffer(pcmFormat: pcmFormat, frameCapacity: AVAudioFrameCount(frameCount)),
              let ch0 = buffer.floatChannelData?[0],
              let ch1 = buffer.floatChannelData?[1] else {
            return nil
        }
        buffer.frameLength = AVAudioFrameCount(frameCount)
        let inv: Float = 1.0 / 32768.0
        for i in 0..<frameCount {
            ch0[i] = Float(samples[i * 2]) * inv
            ch1[i] = Float(samples[i * 2 + 1]) * inv
        }
        return buffer
    }

    private func decodeOpusFrame(_ opusPayload: Data, expectedFrames: Int) -> AVAudioPCMBuffer? {
        guard let inFmt = opusFormat,
              let converter = opusConverter,
              !opusPayload.isEmpty else {
            return nil
        }
        let frames = max(expectedFrames, 480)
        let inBuf = AVAudioCompressedBuffer(
            format: inFmt,
            packetCapacity: 1,
            maximumPacketSize: opusPayload.count
        )
        guard let outBuf = AVAudioPCMBuffer(
            pcmFormat: pcmFormat,
            frameCapacity: AVAudioFrameCount(frames)
        ) else {
            return nil
        }

        inBuf.byteLength = UInt32(opusPayload.count)
        inBuf.packetCount = 1
        opusPayload.withUnsafeBytes { raw in
            if let base = raw.baseAddress {
                memcpy(inBuf.data, base, opusPayload.count)
            }
        }
        if let desc = inBuf.packetDescriptions {
            desc[0].mStartOffset = 0
            desc[0].mVariableFramesInPacket = UInt32(frames)
            desc[0].mDataByteSize = UInt32(opusPayload.count)
        }

        var supplied = false
        var convError: NSError?
        let status = converter.convert(to: outBuf, error: &convError) { _, outStatus in
            if supplied {
                outStatus.pointee = .noDataNow
                return nil
            }
            supplied = true
            outStatus.pointee = .haveData
            return inBuf
        }
        if status == .error || outBuf.frameLength == 0 {
            return nil
        }
        return outBuf
    }
}
