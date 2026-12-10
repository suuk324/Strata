import AVFoundation
import AudioToolbox
import Foundation
import QuartzCore
import os

enum MicrophoneCaptureEvent {
    case starting
    case interrupted
    case failed(String)
}

/// Thread-safe bounded stereo Float32 PCM ring buffer (48kHz non-interleaved).
/// - Pulls on CoreAudio real-time thread via `os_unfair_lock` with zero allocations.
/// - Smooth 3ms fade-out to 0.0 on underrun and 3ms fade-in from 0.0 on resume.
/// - Smooth 2ms raised-cosine crossfade when trimming oldest excess frames on overrun.
private final class StereoPcmRingBuffer {
    private let capacity = 16_384 // ~341ms @ 48kHz
    private var left: [Float]
    private var right: [Float]
    private var readIndex = 0
    private var writeIndex = 0
    private var count = 0

    private var preRollFrames = 1_440 // 30ms LAN default
    private var maxFrames = 3_360     // 70ms LAN default
    private var muted = false
    private var isPrimed = false
    private var needsFadeIn = true
    private var fadeInPos = 0
    private var underrunFadePos = 144
    private var lastOutputL: Float = 0
    private var lastOutputR: Float = 0

    private let fadeSamples = 144     // 3ms @ 48kHz
    private let crossfadeSamples = 96 // 2ms @ 48kHz
    private let lock: UnsafeMutablePointer<os_unfair_lock>

    init() {
        self.left = [Float](repeating: 0, count: capacity)
        self.right = [Float](repeating: 0, count: capacity)
        self.lock = UnsafeMutablePointer<os_unfair_lock>.allocate(capacity: 1)
        self.lock.initialize(to: os_unfair_lock())
    }

    deinit {
        lock.deinitialize(count: 1)
        lock.deallocate()
    }

    func updateTargets(preRollFrames: Int, maxFrames: Int) {
        os_unfair_lock_lock(lock)
        self.preRollFrames = max(480, min(capacity / 2, preRollFrames))
        self.maxFrames = max(self.preRollFrames + 960, min(capacity - 480, maxFrames))
        os_unfair_lock_unlock(lock)
    }

    func setMuted(_ muted: Bool) {
        os_unfair_lock_lock(lock)
        self.muted = muted
        if muted {
            flushLocked()
        }
        os_unfair_lock_unlock(lock)
    }

    func reset() {
        os_unfair_lock_lock(lock)
        flushLocked()
        os_unfair_lock_unlock(lock)
    }

    private func flushLocked() {
        readIndex = 0
        writeIndex = 0
        count = 0
        isPrimed = false
        needsFadeIn = true
        fadeInPos = 0
        underrunFadePos = fadeSamples
        lastOutputL = 0
        lastOutputR = 0
    }

    func push(leftSrc: UnsafePointer<Float>, rightSrc: UnsafePointer<Float>, frameCount: Int) {
        guard frameCount > 0 else { return }
        os_unfair_lock_lock(lock)
        defer { os_unfair_lock_unlock(lock) }

        guard !muted else { return }

        if frameCount >= capacity {
            let start = frameCount - capacity
            left.withUnsafeMutableBufferPointer { dstL in
                right.withUnsafeMutableBufferPointer { dstR in
                    guard let bL = dstL.baseAddress, let bR = dstR.baseAddress else { return }
                    bL.update(from: leftSrc + start, count: capacity)
                    bR.update(from: rightSrc + start, count: capacity)
                }
            }
            readIndex = 0
            writeIndex = 0
            count = capacity
        } else {
            if count + frameCount > capacity {
                let overflow = (count + frameCount) - capacity
                readIndex = (readIndex + overflow) % capacity
                count -= overflow
            }
            let firstPart = min(frameCount, capacity - writeIndex)
            let secondPart = frameCount - firstPart
            left.withUnsafeMutableBufferPointer { dstL in
                right.withUnsafeMutableBufferPointer { dstR in
                    guard let bL = dstL.baseAddress, let bR = dstR.baseAddress else { return }
                    (bL + writeIndex).update(from: leftSrc, count: firstPart)
                    (bR + writeIndex).update(from: rightSrc, count: firstPart)
                    if secondPart > 0 {
                        bL.update(from: leftSrc + firstPart, count: secondPart)
                        bR.update(from: rightSrc + firstPart, count: secondPart)
                    }
                }
            }
            writeIndex = (writeIndex + frameCount) % capacity
            count += frameCount
        }

        // Trim excess oldest samples with a smooth 2ms crossfade instead of dropping packets
        if count > maxFrames {
            let targetAfterTrim = max(preRollFrames + 480, (preRollFrames + maxFrames) / 2)
            let dropCount = count - targetAfterTrim
            if dropCount > 0 {
                let remaining = count - dropCount
                if isPrimed && remaining > 0 {
                    let fadeN = min(crossfadeSamples, remaining)
                    for i in 0..<fadeN {
                        let oldIdx = (readIndex + i) % capacity
                        let newIdx = (readIndex + dropCount + i) % capacity
                        let t = Float(i) / Float(fadeN)
                        let g = 0.5 * (1.0 - cos(Float.pi * t))
                        left[newIdx] = left[oldIdx] * (1.0 - g) + left[newIdx] * g
                        right[newIdx] = right[oldIdx] * (1.0 - g) + right[newIdx] * g
                    }
                }
                readIndex = (readIndex + dropCount) % capacity
                count -= dropCount
            }
        }
    }

    /// Returns `true` when the output buffer is pure silence.
    func pull(outLeft: UnsafeMutablePointer<Float>, outRight: UnsafeMutablePointer<Float>, frameCount: Int) -> Bool {
        guard frameCount > 0 else { return true }
        os_unfair_lock_lock(lock)
        defer { os_unfair_lock_unlock(lock) }

        if muted {
            outLeft.initialize(repeating: 0, count: frameCount)
            outRight.initialize(repeating: 0, count: frameCount)
            flushLocked()
            return true
        }

        if !isPrimed {
            if count >= preRollFrames {
                isPrimed = true
                needsFadeIn = true
                fadeInPos = 0
                // Never fade in from stale pre-underrun tail: fade smoothly from 0.0
                underrunFadePos = fadeSamples
                lastOutputL = 0
                lastOutputR = 0
            } else {
                if underrunFadePos < fadeSamples {
                    for i in 0..<frameCount {
                        if underrunFadePos < fadeSamples {
                            let t = Float(underrunFadePos + 1) / Float(fadeSamples)
                            let decay = (1.0 - t) * exp(-3.5 * t)
                            outLeft[i] = lastOutputL * decay
                            outRight[i] = lastOutputR * decay
                            underrunFadePos += 1
                        } else {
                            outLeft[i] = 0
                            outRight[i] = 0
                        }
                    }
                    if underrunFadePos >= fadeSamples {
                        lastOutputL = 0
                        lastOutputR = 0
                    }
                    return false
                } else {
                    outLeft.initialize(repeating: 0, count: frameCount)
                    outRight.initialize(repeating: 0, count: frameCount)
                    return true
                }
            }
        }

        let toCopy = min(frameCount, count)
        if toCopy > 0 {
            let firstPart = min(toCopy, capacity - readIndex)
            let secondPart = toCopy - firstPart
            left.withUnsafeBufferPointer { srcL in
                right.withUnsafeBufferPointer { srcR in
                    guard let bL = srcL.baseAddress, let bR = srcR.baseAddress else { return }
                    outLeft.update(from: bL + readIndex, count: firstPart)
                    outRight.update(from: bR + readIndex, count: firstPart)
                    if secondPart > 0 {
                        (outLeft + firstPart).update(from: bL, count: secondPart)
                        (outRight + firstPart).update(from: bR, count: secondPart)
                    }
                }
            }
            readIndex = (readIndex + toCopy) % capacity
            count -= toCopy

            if needsFadeIn {
                for i in 0..<toCopy {
                    if fadeInPos < fadeSamples {
                        let t = Float(fadeInPos) / Float(fadeSamples)
                        let g = 0.5 * (1.0 - cos(Float.pi * t))
                        outLeft[i] *= g
                        outRight[i] *= g
                        fadeInPos += 1
                    } else {
                        needsFadeIn = false
                        break
                    }
                }
            }

            lastOutputL = outLeft[toCopy - 1]
            lastOutputR = outRight[toCopy - 1]
        }

        if toCopy < frameCount {
            isPrimed = false
            needsFadeIn = true
            fadeInPos = 0
            underrunFadePos = 0
            for i in toCopy..<frameCount {
                if underrunFadePos < fadeSamples {
                    let t = Float(underrunFadePos + 1) / Float(fadeSamples)
                    let decay = (1.0 - t) * exp(-3.5 * t)
                    outLeft[i] = lastOutputL * decay
                    outRight[i] = lastOutputR * decay
                    underrunFadePos += 1
                } else {
                    outLeft[i] = 0
                    outRight[i] = 0
                }
            }
            if underrunFadePos >= fadeSamples {
                lastOutputL = 0
                lastOutputR = 0
            }
        }

        return false
    }
}

/// V5 Zero-Pop Low-Latency Audio Player:
/// - Default mode uses `.playback` + `.default` + `[.mixWithOthers]` so AirPods/Bluetooth headphones
///   STAY in crisp 48kHz stereo A2DP (never degraded into 16kHz HFP voice-call mode!).
/// - `AVAudioSourceNode` pulls directly from a bounded lock-free-friendly `StereoPcmRingBuffer`
///   (30ms LAN / 50ms WAN pre-roll; 70ms LAN / 110ms WAN adaptive max depth with 2ms crossfade trim).
/// - Opus packets always decode continuously through `opusConverter` to preserve CELT decoder state;
///   lost 10ms slots (`len == 0`) synthesize smooth 10ms damped PLC frames.
final class LowLatencyAudioPlayer {
    private var engine = AVAudioEngine()
    private var sourceNode: AVAudioSourceNode?
    private let ringBuffer = StereoPcmRingBuffer()
    private let pcmFormat: AVAudioFormat
    private var opusFormat: AVAudioFormat?
    private var opusConverter: AVAudioConverter?
    private var isStarted = false
    private var shouldBePlaying = false
    private var playbackMuted = false
    private var interrupted = false
    private var lastAllowMic = false
    private let queue = DispatchQueue(label: "com.lumadesk.audio", qos: .userInteractive)
    private var ignoreRouteConfigChangeUntil: CFTimeInterval = 0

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

    private var lastAudioFrameId: UInt32?
    private var lastPacketSamples: Int = 480
    private var lastDecodedTailL: Float = 0
    private var lastDecodedTailR: Float = 0
    private var lastPacketWasPlc = false
    private var consecutivePlcCount = 0
    private let maxConsecutivePlc = 6
    private var plcLeftScratch = [Float](repeating: 0, count: 480)
    private var plcRightScratch = [Float](repeating: 0, count: 480)

    private var micUplinkEnabled = false
    private weak var tappedInput: AVAudioInputNode?
    private var tappedHwFormat: AVAudioFormat?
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
        nc.addObserver(
            self,
            selector: #selector(handleEngineConfigurationChange(_:)),
            name: .AVAudioEngineConfigurationChange,
            object: nil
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
            if reason == .routeConfigurationChange && CACurrentMediaTime() < self.ignoreRouteConfigChangeUntil {
                return
            }
            if self.micUplinkEnabled { self.onMicCaptureEvent?(.interrupted) }
            self.restartOnQueue()
        }
    }

    @objc private func handleEngineConfigurationChange(_ note: Notification) {
        let sender = note.object as AnyObject?
        queue.async { [weak self] in
            guard let self, self.shouldBePlaying, !self.interrupted else { return }
            if let sender, sender !== self.engine { return }
            if self.micUplinkEnabled && self.lastAllowMic {
                let hwFormat = self.engine.inputNode.outputFormat(forBus: 0)
                if self.tappedInput == nil || self.tappedHwFormat != hwFormat {
                    self.removeMicTapOnQueue()
                    if !self.engine.isRunning {
                        try? self.engine.start()
                    }
                    if self.engine.isRunning {
                        self.installMicTapOnQueue()
                    } else {
                        self.restartOnQueue()
                    }
                    return
                }
            }
            if !self.engine.isRunning {
                try? self.engine.start()
            }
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
            self.sourceNode = nil
            self.connectPlaybackNode()
            self.isStarted = false
            self.interrupted = false
            self.setupOpusDecoder()
            self.restartOnQueue()
        }
    }

    private func connectPlaybackNode() {
        if let existing = sourceNode {
            engine.detach(existing)
            sourceNode = nil
        }
        let buffer = ringBuffer
        let node = AVAudioSourceNode(format: pcmFormat) { isSilence, _, frameCount, outputData -> OSStatus in
            let abl = UnsafeMutableAudioBufferListPointer(outputData)
            let frames = Int(frameCount)
            guard frames > 0 else {
                isSilence.pointee = true
                return noErr
            }
            if abl.count >= 2,
               let outL = abl[0].mData?.assumingMemoryBound(to: Float.self),
               let outR = abl[1].mData?.assumingMemoryBound(to: Float.self) {
                let silent = buffer.pull(outLeft: outL, outRight: outR, frameCount: frames)
                isSilence.pointee = ObjCBool(silent)
            } else {
                for i in 0..<abl.count {
                    if let ptr = abl[i].mData {
                        memset(ptr, 0, Int(abl[i].mDataByteSize))
                    }
                }
                isSilence.pointee = true
            }
            return noErr
        }
        sourceNode = node
        engine.attach(node)
        engine.connect(node, to: engine.mainMixerNode, format: pcmFormat)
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
            if !self.engine.isRunning || !self.isStarted || self.sourceNode == nil {
                self.restartOnQueue()
            }
        }
    }

    func resetForNewSession() {
        queue.async { [weak self] in
            self?.resetPlaybackQueue()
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
        // Pre-roll: 30ms LAN / 50ms WAN; max depth: 70ms LAN / 110ms WAN
        if jitterMs < 6.0 {
            ringBuffer.updateTargets(preRollFrames: 1_440, maxFrames: 3_360)
        } else if jitterMs < 18.0 {
            ringBuffer.updateTargets(preRollFrames: 1_920, maxFrames: 4_320)
        } else {
            ringBuffer.updateTargets(preRollFrames: 2_400, maxFrames: 5_280)
        }
    }

    func start() {
        queue.async { [weak self] in
            guard let self else { return }
            self.shouldBePlaying = true
            if !self.isStarted || !self.engine.isRunning || self.sourceNode == nil {
                self.restartOnQueue()
            }
        }
    }

    func setPlaybackMuted(_ muted: Bool) {
        queue.async { [weak self] in
            guard let self = self else { return }
            self.playbackMuted = muted
            self.ringBuffer.setMuted(muted)
            if muted {
                self.lastDecodedTailL = 0
                self.lastDecodedTailR = 0
                self.lastPacketWasPlc = false
                self.consecutivePlcCount = 0
            }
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
            ignoreRouteConfigChangeUntil = CACurrentMediaTime() + 0.75
            if allowMicPassthrough {
                // Keep Bluetooth headphones in high-quality A2DP when a local/wired mic is available;
                // fall back to `.allowBluetooth` (HFP) only when no built-in/wired input is available.
                try session.setCategory(
                    .playAndRecord,
                    mode: .voiceChat,
                    options: [.mixWithOthers, .defaultToSpeaker, .allowBluetoothA2DP]
                )
                try? session.setPreferredSampleRate(48_000)
                try? session.setPreferredIOBufferDuration(0.010)
                try session.setActive(true)
                let hasLocalOrWiredInput = (session.availableInputs ?? []).contains { port in
                    port.portType == .builtInMic
                        || port.portType == .headsetMic
                        || port.portType == .usbAudio
                        || port.portType == .lineIn
                }
                if !hasLocalOrWiredInput || !session.isInputAvailable || session.currentRoute.inputs.isEmpty {
                    ignoreRouteConfigChangeUntil = CACurrentMediaTime() + 0.75
                    try session.setCategory(
                        .playAndRecord,
                        mode: .voiceChat,
                        options: [.mixWithOthers, .defaultToSpeaker, .allowBluetooth, .allowBluetoothA2DP]
                    )
                    try? session.setPreferredSampleRate(48_000)
                    try? session.setPreferredIOBufferDuration(0.010)
                    try session.setActive(true)
                }
            } else {
                if voiceProcessingEnabled {
                    try engine.inputNode.setVoiceProcessingEnabled(false)
                    voiceProcessingEnabled = false
                }
                try session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
                try? session.setPreferredSampleRate(48_000)
                try? session.setPreferredIOBufferDuration(0.010)
                try session.setActive(true)
            }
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
            if sourceNode == nil {
                connectPlaybackNode()
            }
            try self.engine.start()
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
        tappedHwFormat = hwFormat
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
            if self.micLeftAccum.count > 48_000 {
                let drop = self.micLeftAccum.count - chunkFrames * 4
                self.micLeftAccum.removeFirst(drop)
                self.micRightAccum.removeFirst(drop)
            }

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
                guard opusStatus != .error, outCompressed.packetCount > 0 else { break }
                let byteLen = Int(outCompressed.packetDescriptions?[0].mDataByteSize ?? outCompressed.byteLength)
                guard byteLen > 0, byteLen <= 1024 else { break }

                // Only consume buffered mic samples once AVAudioConverter succeeds
                self.micLeftAccum.removeFirst(chunkFrames)
                self.micRightAccum.removeFirst(chunkFrames)

                let rms = Float(min(1.0, sqrt(sumSq / Double(chunkFrames)) * 3.2))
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
        tappedHwFormat = nil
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
        ringBuffer.reset()
        lastDecodedTailL = 0
        lastDecodedTailR = 0
        lastPacketWasPlc = false
        consecutivePlcCount = 0
        lastAudioFrameId = nil
        lastPacketSamples = 480
        opusDownlinkSeq = 1
        opusConverter?.reset()
    }

    func enqueueOpus(_ opusData: Data) {
        if opusData.isEmpty {
            enqueueOpusPlc()
            return
        }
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

    private func pushDampedPlcFrameOnQueue() {
        let frames = 480
        let startL = lastDecodedTailL
        let startR = lastDecodedTailR
        for i in 0..<frames {
            let t = Float(i + 1) / Float(frames)
            let decay = exp(-4.5 * t) * (1.0 - t)
            plcLeftScratch[i] = startL * decay
            plcRightScratch[i] = startR * decay
        }
        lastDecodedTailL = 0
        lastDecodedTailR = 0
        lastPacketWasPlc = true

        plcLeftScratch.withUnsafeBufferPointer { ptrL in
            plcRightScratch.withUnsafeBufferPointer { ptrR in
                guard let bL = ptrL.baseAddress, let bR = ptrR.baseAddress else { return }
                ringBuffer.push(leftSrc: bL, rightSrc: bR, frameCount: frames)
            }
        }
    }

    func enqueueOpusPlc() {
        queue.async { [weak self] in
            guard let self else { return }
            guard self.isStarted, !self.playbackMuted else { return }
            guard self.consecutivePlcCount < self.maxConsecutivePlc else { return }
            self.consecutivePlcCount += 1
            self.pushDampedPlcFrameOnQueue()
        }
    }

    func enqueue(packet: AudioPacket) {
        queue.async { [weak self] in
            self?.enqueueOnQueue(packet: packet)
        }
    }

    private func enqueueOnQueue(packet: AudioPacket) {
        guard self.isStarted else { return }

        let frameDistance = self.lastAudioFrameId.map { packet.frameId &- $0 } ?? 1
        guard frameDistance > 0 && frameDistance < 0x8000_0000 else { return }

        // Always decode Opus continuously to preserve CELT decoder state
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

        guard let pcmBuf = buffer, pcmBuf.frameLength > 0,
              let ch0 = pcmBuf.floatChannelData?[0],
              let ch1 = pcmBuf.floatChannelData?[1] else { return }

        let len = Int(pcmBuf.frameLength)
        self.lastAudioFrameId = packet.frameId
        self.lastPacketSamples = len

        guard !self.playbackMuted else { return }

        if frameDistance > 1 && frameDistance <= 4 && !self.lastPacketWasPlc {
            let gapSlots = min(Int(frameDistance - 1), 4)
            for _ in 0..<gapSlots {
                self.pushDampedPlcFrameOnQueue()
            }
        }

        if self.lastPacketWasPlc {
            let fadeN = min(96, len)
            for i in 0..<fadeN {
                let g = Float(i) / Float(fadeN)
                ch0[i] = self.lastDecodedTailL * (1.0 - g) + ch0[i] * g
                ch1[i] = self.lastDecodedTailR * (1.0 - g) + ch1[i] * g
            }
        }

        self.consecutivePlcCount = 0
        self.lastPacketWasPlc = false
        self.lastDecodedTailL = ch0[len - 1]
        self.lastDecodedTailR = ch1[len - 1]
        self.ringBuffer.push(leftSrc: ch0, rightSrc: ch1, frameCount: len)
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
