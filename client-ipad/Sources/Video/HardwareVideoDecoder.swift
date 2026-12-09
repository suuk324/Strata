import CoreMedia
import CoreVideo
import Foundation
import QuartzCore
import UIKit
import VideoToolbox

/// V5 Hardware VideoToolbox Decoder:
/// - Cached `CMVideoFormatDescription` (rebuilt only on SPS/PPS/VPS change)
/// - Full-Range BT.709 & 10-bit P010 HDR output format support
/// - Automatic `kVTInvalidSessionErr (-12903)` & foreground lifecycle recovery + PLI trigger
/// - Optional `CMSampleBuffer` tap for M6 Native iOS Picture-in-Picture (`AVSampleBufferDisplayLayer`)
final class HardwareVideoDecoder {
    private var session: VTDecompressionSession?
    private var formatDesc: CMVideoFormatDescription?
    private var activeCodec: VideoCodecId?
    private var activeFullRange: Bool = true
    private var activeHdr10: Bool = false
    private var activeYuv444: Bool = false

    private var cachedVps: Data?
    private var cachedSps: Data?
    private var cachedPps: Data?

    var onDecodedFrame: ((CVPixelBuffer, Double, Bool, Bool, UInt64) -> Void)?
    var onSampleBuffer: ((CMSampleBuffer, Bool) -> Void)?
    var onDecodeError: (() -> Void)?
    var onYuv444Fallback: (() -> Void)?

    private let decodeQueue = DispatchQueue(label: "com.lumadesk.vtdecode", qos: .userInteractive)
    private var foregroundObserver: NSObjectProtocol?
    private var backgroundObserver: NSObjectProtocol?
    private var inlineDecodingSuspended = false
    private var needsKeyframe = true
    private var consecutiveDecodeErrors = 0
    private var consecutiveSilentDrops = 0
    private var lastKeyframeRequestAt: CFTimeInterval = 0
    private var keyframeRetryStep = 0
    private var lastDecodedOutputAt: CFTimeInterval = 0
    private var stallStartAt: CFTimeInterval = 0
    private var decoderGeneration: UInt64 = 0

    private static let keyframeRetryIntervals: [CFTimeInterval] = [0.65, 1.1, 1.8]

    init() {
        foregroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.willEnterForegroundNotification, object: nil, queue: .main
        ) { [weak self] _ in
            self?.setInlineDecodingSuspended(false)
        }
        backgroundObserver = NotificationCenter.default.addObserver(
            forName: UIApplication.didEnterBackgroundNotification, object: nil, queue: .main
        ) { [weak self] _ in
            self?.setInlineDecodingSuspended(true)
        }
    }

    deinit {
        if let observer = foregroundObserver { NotificationCenter.default.removeObserver(observer) }
        if let observer = backgroundObserver { NotificationCenter.default.removeObserver(observer) }
        if let decoder = session { VTDecompressionSessionInvalidate(decoder) }
    }

    private func resetInlineDecoder() {
        decoderGeneration &+= 1
        consecutiveDecodeErrors = 0
        consecutiveSilentDrops = 0
        lastKeyframeRequestAt = 0
        keyframeRetryStep = 0
        stallStartAt = 0
        if let decoder = session { VTDecompressionSessionInvalidate(decoder) }
        session = nil
        needsKeyframe = true
    }

    private func setInlineDecodingSuspended(_ suspended: Bool) {
        decodeQueue.async { [weak self] in
            guard let self = self, self.inlineDecodingSuspended != suspended else { return }
            self.inlineDecodingSuspended = suspended
            self.resetInlineDecoder()
            if !suspended { self.requestKeyframeForRecovery() }
        }
    }

    private func recoverInlineDecoder(generation: UInt64) {
        guard decoderGeneration == generation, !inlineDecodingSuspended else { return }
        resetInlineDecoder()
        requestKeyframeForRecovery()
    }

    func resetInlineForRecovery(completion: @escaping () -> Void) {
        decodeQueue.async { [weak self] in
            guard let self else { return }
            self.resetInlineDecoder()
            completion()
        }
    }

    private func requestKeyframeForRecovery() {
        lastKeyframeRequestAt = CACurrentMediaTime()
        onDecodeError?()
    }

    private func maybeRetryKeyframeRequest() {
        guard !inlineDecodingSuspended else { return }
        let now = CACurrentMediaTime()
        let interval = Self.keyframeRetryIntervals[min(keyframeRetryStep, Self.keyframeRetryIntervals.count - 1)]
        if lastKeyframeRequestAt == 0 || (now - lastKeyframeRequestAt) >= interval {
            lastKeyframeRequestAt = now
            if keyframeRetryStep + 1 < Self.keyframeRetryIntervals.count {
                keyframeRetryStep += 1
            }
            onDecodeError?()
        }
    }

    private func handleDecodeFailure() {
        needsKeyframe = true
        consecutiveDecodeErrors += 1
        if consecutiveDecodeErrors >= 2 { resetInlineDecoder() }
        requestKeyframeForRecovery()
    }

    func invalidate() {
        decodeQueue.async { [weak self] in
            self?.resetInlineDecoder()
            self?.formatDesc = nil
            self?.cachedVps = nil
            self?.cachedSps = nil
            self?.cachedPps = nil
        }
    }

    func decodeAnnexB(
        _ data: Data,
        codec: VideoCodecId,
        isFullRange: Bool = true,
        isHdr10: Bool = false,
        isYuv444: Bool = false,
        connectionGeneration: UInt64
    ) {
        decodeQueue.async { [weak self] in
            self?.decodeSync(
                data,
                codec: codec,
                isFullRange: isFullRange,
                isHdr10: isHdr10,
                isYuv444: isYuv444,
                connectionGeneration: connectionGeneration
            )
        }
    }

    private func decodeSync(
        _ data: Data,
        codec: VideoCodecId,
        isFullRange: Bool,
        isHdr10: Bool,
        isYuv444: Bool,
        connectionGeneration: UInt64
    ) {
        let t0 = CACurrentMediaTime()
        if activeCodec != codec || activeFullRange != isFullRange || activeHdr10 != isHdr10 || activeYuv444 != isYuv444 {
            resetInlineDecoder()
            formatDesc = nil
            if activeCodec != codec {
                cachedVps = nil
                cachedSps = nil
                cachedPps = nil
            }
            activeCodec = codec
            activeFullRange = isFullRange
            activeHdr10 = isHdr10
            activeYuv444 = isYuv444
        }

        let nalus = splitAnnexB(data)
        guard !nalus.isEmpty else { return }

        var paramChanged = false
        var vclNalus: [Data] = []
        var isIdrFrame = false

        for nalu in nalus {
            guard !nalu.isEmpty else { continue }
            let first = nalu[nalu.startIndex]
            switch codec {
            case .h264:
                let naluType = first & 0x1F
                if naluType == 7 {
                    if cachedSps != nalu { cachedSps = nalu; paramChanged = true }
                } else if naluType == 8 {
                    if cachedPps != nalu { cachedPps = nalu; paramChanged = true }
                } else if naluType == 1 || naluType == 5 {
                    if naluType == 5 { isIdrFrame = true }
                    vclNalus.append(nalu)
                }
            case .hevc:
                let naluType = (first >> 1) & 0x3F
                if naluType == 32 {
                    if cachedVps != nalu { cachedVps = nalu; paramChanged = true }
                } else if naluType == 33 {
                    if cachedSps != nalu { cachedSps = nalu; paramChanged = true }
                } else if naluType == 34 {
                    if cachedPps != nalu { cachedPps = nalu; paramChanged = true }
                } else if naluType <= 21 {
                    if (16...21).contains(naluType) { isIdrFrame = true }
                    vclNalus.append(nalu)
                }
            }
        }

        if paramChanged || formatDesc == nil {
            resetInlineDecoder()
            updateFormatDescription(codec: codec)
        }

        guard let formatDesc = formatDesc, !vclNalus.isEmpty else {
            if !vclNalus.isEmpty && needsKeyframe {
                maybeRetryKeyframeRequest()
            }
            return
        }

        var avcc = Data()
        for nalu in vclNalus {
            var lenBE = UInt32(nalu.count).bigEndian
            withUnsafeBytes(of: &lenBE) { avcc.append(contentsOf: $0) }
            avcc.append(nalu)
        }

        let count = avcc.count
        var blockBuffer: CMBlockBuffer?
        let status1 = avcc.withUnsafeBytes { rawPtr -> OSStatus in
            guard let base = rawPtr.baseAddress else { return -1 }
            var bb: CMBlockBuffer?
            let st = CMBlockBufferCreateWithMemoryBlock(
                allocator: kCFAllocatorDefault,
                memoryBlock: nil,
                blockLength: count,
                blockAllocator: kCFAllocatorDefault,
                customBlockSource: nil,
                offsetToData: 0,
                dataLength: count,
                flags: 0,
                blockBufferOut: &bb
            )
            guard st == kCMBlockBufferNoErr, let created = bb else { return st }
            let st2 = CMBlockBufferReplaceDataBytes(
                with: base,
                blockBuffer: created,
                offsetIntoDestination: 0,
                dataLength: count
            )
            blockBuffer = created
            return st2
        }
        guard status1 == kCMBlockBufferNoErr, let bb = blockBuffer else { return }

        var sampleBuffer: CMSampleBuffer?
        var sampleSize = count
        var timing = CMSampleTimingInfo(
            duration: CMTime(value: 1, timescale: 120),
            presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()),
            decodeTimeStamp: .invalid
        )
        let st3 = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: formatDesc,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard st3 == noErr, let sb = sampleBuffer else { return }

        if let tap = onSampleBuffer {
            if let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: true) {
                let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
                CFDictionarySetValue(
                    dict,
                    Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                    Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                )
                if !isIdrFrame {
                    CFDictionarySetValue(
                        dict,
                        Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                        Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                    )
                }
            }
            tap(sb, isIdrFrame)
        }

        guard !inlineDecodingSuspended else { return }
        if needsKeyframe && !isIdrFrame {
            maybeRetryKeyframeRequest()
            return
        }
        if session == nil { createInlineDecoder(formatDesc: formatDesc) }
        guard let session = session else {
            if isIdrFrame { requestKeyframeForRecovery() }
            return
        }
        needsKeyframe = false
        if isIdrFrame {
            keyframeRetryStep = 0
            lastKeyframeRequestAt = 0
        }
        let generation = decoderGeneration
        var flagsOut = VTDecodeInfoFlags()
        let fullRangeCopy = isFullRange
        let hdr10Copy = isHdr10
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sb,
            flags: [._EnableAsynchronousDecompression],
            infoFlagsOut: &flagsOut
        ) { [weak self] status, _, imageBuffer, _, _ in
            guard let self = self else { return }
            self.decodeQueue.async { [weak self] in
                guard let self = self, self.decoderGeneration == generation, !self.inlineDecodingSuspended else { return }
                if status == kVTInvalidSessionErr {
                    self.recoverInlineDecoder(generation: generation)
                } else if status != noErr {
                    if self.activeYuv444 {
                        self.activeYuv444 = false
                        self.resetInlineDecoder()
                        self.needsKeyframe = true
                        DispatchQueue.main.async { self.onYuv444Fallback?() }
                    } else {
                        self.handleDecodeFailure()
                    }
                } else if let pb = imageBuffer {
                    self.consecutiveDecodeErrors = 0
                    self.consecutiveSilentDrops = 0
                    self.keyframeRetryStep = 0
                    self.lastKeyframeRequestAt = 0
                    self.stallStartAt = 0
                    self.lastDecodedOutputAt = CACurrentMediaTime()
                    let ms = (CACurrentMediaTime() - t0) * 1000.0
                    self.onDecodedFrame?(pb, ms, fullRangeCopy, hdr10Copy, connectionGeneration)
                } else {
                    let now = CACurrentMediaTime()
                    self.consecutiveSilentDrops += 1
                    if self.stallStartAt == 0 {
                        self.stallStartAt = now
                    }
                    let stalledSinceLastOutput = self.consecutiveSilentDrops >= 2
                        && self.lastDecodedOutputAt > 0
                        && (now - self.lastDecodedOutputAt) >= 0.9
                    if self.consecutiveSilentDrops >= 3
                        || stalledSinceLastOutput
                        || (now - self.stallStartAt) >= 0.9 {
                        self.handleDecodeFailure()
                    }
                }
            }
        }
        if decodeStatus == kVTInvalidSessionErr {
            recoverInlineDecoder(generation: generation)
        } else if decodeStatus != noErr {
            handleDecodeFailure()
        }
    }

    private func updateFormatDescription(codec: VideoCodecId) {
        var newDesc: CMVideoFormatDescription?
        let status: OSStatus

        switch codec {
        case .h264:
            guard let sps = cachedSps, let pps = cachedPps else { return }
            status = sps.withUnsafeBytes { spsPtr in
                pps.withUnsafeBytes { ppsPtr in
                    let ptrs: [UnsafePointer<UInt8>] = [
                        spsPtr.bindMemory(to: UInt8.self).baseAddress!,
                        ppsPtr.bindMemory(to: UInt8.self).baseAddress!
                    ]
                    let sizes: [Int] = [sps.count, pps.count]
                    return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                        allocator: kCFAllocatorDefault,
                        parameterSetCount: 2,
                        parameterSetPointers: ptrs,
                        parameterSetSizes: sizes,
                        nalUnitHeaderLength: 4,
                        formatDescriptionOut: &newDesc
                    )
                }
            }
        case .hevc:
            guard let vps = cachedVps, let sps = cachedSps, let pps = cachedPps else { return }
            status = vps.withUnsafeBytes { vpsPtr in
                sps.withUnsafeBytes { spsPtr in
                    pps.withUnsafeBytes { ppsPtr in
                        let ptrs: [UnsafePointer<UInt8>] = [
                            vpsPtr.bindMemory(to: UInt8.self).baseAddress!,
                            spsPtr.bindMemory(to: UInt8.self).baseAddress!,
                            ppsPtr.bindMemory(to: UInt8.self).baseAddress!
                        ]
                        let sizes: [Int] = [vps.count, sps.count, pps.count]
                        return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                            allocator: kCFAllocatorDefault,
                            parameterSetCount: 3,
                            parameterSetPointers: ptrs,
                            parameterSetSizes: sizes,
                            nalUnitHeaderLength: 4,
                            extensions: nil,
                            formatDescriptionOut: &newDesc
                        )
                    }
                }
            }
        }

        guard status == noErr, let desc = newDesc else { return }

        formatDesc = desc
    }

    private func createInlineDecoder(formatDesc: CMVideoFormatDescription) {
        let pixFmt: OSType
        if activeYuv444 {
            pixFmt = activeFullRange
                ? kCVPixelFormatType_444YpCbCr8BiPlanarFullRange
                : kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange
        } else if activeHdr10 {
            pixFmt = activeFullRange
                ? kCVPixelFormatType_420YpCbCr10BiPlanarFullRange
                : kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
        } else {
            pixFmt = activeFullRange
                ? kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        }

        let dstAttrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: pixFmt,
            kCVPixelBufferMetalCompatibilityKey as String: true
        ]
        var newSession: VTDecompressionSession?
        var createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: formatDesc,
            decoderSpecification: nil,
            imageBufferAttributes: dstAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        )
        // Graceful fallback if an older Apple chip prefers native system-selected pixel format for 4:4:4
        if createStatus != noErr && activeYuv444 {
            let fallbackAttrs: [String: Any] = [
                kCVPixelBufferMetalCompatibilityKey as String: true
            ]
            createStatus = VTDecompressionSessionCreate(
                allocator: kCFAllocatorDefault,
                formatDescription: formatDesc,
                decoderSpecification: nil,
                imageBufferAttributes: fallbackAttrs as CFDictionary,
                outputCallback: nil,
                decompressionSessionOut: &newSession
            )
            // If native 4:4:4 decompression is still unsupported on this device, safely fall back to 4:2:0
            if createStatus != noErr {
                let yuv420Fmt: OSType = activeFullRange
                    ? kCVPixelFormatType_420YpCbCr8BiPlanarFullRange
                    : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
                let yuv420Attrs: [String: Any] = [
                    kCVPixelBufferPixelFormatTypeKey as String: yuv420Fmt,
                    kCVPixelBufferMetalCompatibilityKey as String: true
                ]
                createStatus = VTDecompressionSessionCreate(
                    allocator: kCFAllocatorDefault,
                    formatDescription: formatDesc,
                    decoderSpecification: nil,
                    imageBufferAttributes: yuv420Attrs as CFDictionary,
                    outputCallback: nil,
                    decompressionSessionOut: &newSession
                )
                if createStatus == noErr {
                    activeYuv444 = false
                    needsKeyframe = true
                    DispatchQueue.main.async { [weak self] in
                        self?.onYuv444Fallback?()
                    }
                }
            }
        }
        if createStatus == noErr, let created = newSession {
            VTSessionSetProperty(created, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
            session = created
        }
    }

    private func splitAnnexB(_ data: Data) -> [Data] {
        var starts: [(Int, Int)] = []
        let bytes = [UInt8](data)
        let n = bytes.count
        var i = 0
        while i + 3 < n {
            if bytes[i] == 0 && bytes[i + 1] == 0 {
                if bytes[i + 2] == 1 {
                    starts.append((i, i + 3))
                    i += 3
                    continue
                } else if bytes[i + 2] == 0 && bytes[i + 3] == 1 {
                    starts.append((i, i + 4))
                    i += 4
                    continue
                }
            }
            i += 1
        }
        var out: [Data] = []
        out.reserveCapacity(starts.count)
        for idx in 0..<starts.count {
            let s = starts[idx].1
            let e = (idx + 1 < starts.count) ? starts[idx + 1].0 : n
            if s < e {
                out.append(Data(bytes[s..<e]))
            }
        }
        return out
    }
}
