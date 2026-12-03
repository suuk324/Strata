import CoreMedia
import CoreVideo
import Foundation
import QuartzCore
import VideoToolbox

final class HardwareVideoDecoder {
    private var session: VTDecompressionSession?
    private var formatDesc: CMVideoFormatDescription?
    private var activeCodec: VideoCodecId?

    private var cachedVps: Data?
    private var cachedSps: Data?
    private var cachedPps: Data?

    var onDecodedFrame: ((CVPixelBuffer, Double) -> Void)?
    var onDecodeError: (() -> Void)?

    private let decodeQueue = DispatchQueue(label: "com.lumadesk.vtdecode", qos: .userInteractive)

    deinit {
        invalidate()
    }

    func invalidate() {
        decodeQueue.async { [weak self] in
            if let s = self?.session {
                VTDecompressionSessionInvalidate(s)
            }
            self?.session = nil
            self?.formatDesc = nil
            self?.cachedVps = nil
            self?.cachedSps = nil
            self?.cachedPps = nil
        }
    }

    func decodeAnnexB(_ data: Data, codec: VideoCodecId) {
        decodeQueue.async { [weak self] in
            self?.decodeSync(data, codec: codec)
        }
    }

    private func decodeSync(_ data: Data, codec: VideoCodecId) {
        let t0 = CACurrentMediaTime()
        if activeCodec != codec {
            if let s = session { VTDecompressionSessionInvalidate(s) }
            session = nil
            formatDesc = nil
            cachedVps = nil
            cachedSps = nil
            cachedPps = nil
            activeCodec = codec
        }

        let nalus = splitAnnexB(data)
        guard !nalus.isEmpty else { return }

        var paramChanged = false
        var vclNalus: [Data] = []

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
                    vclNalus.append(nalu)
                }
            }
        }

        if paramChanged || session == nil {
            rebuildSession(codec: codec)
        }

        guard let session = session, let formatDesc = formatDesc, !vclNalus.isEmpty else {
            return
        }

        // Convert VCL NALUs to 4-byte big-endian length-prefixed AVCC/HVCC sample buffer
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
        let st3 = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: bb,
            formatDescription: formatDesc,
            sampleCount: 1,
            sampleTimingEntryCount: 0,
            sampleTimingArray: nil,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard st3 == noErr, let sb = sampleBuffer else { return }

        var flagsOut = VTDecodeInfoFlags()
        let decodeStatus = VTDecompressionSessionDecodeFrame(
            session,
            sampleBuffer: sb,
            flags: [._EnableAsynchronousDecompression],
            infoFlagsOut: &flagsOut
        ) { [weak self] status, _, imageBuffer, _, _ in
            guard let self = self else { return }
            if status != noErr {
                self.onDecodeError?()
                return
            }
            if let pb = imageBuffer {
                let ms = (CACurrentMediaTime() - t0) * 1000.0
                self.onDecodedFrame?(pb, ms)
            }
        }
        if decodeStatus != noErr {
            onDecodeError?()
        }
    }

    private func rebuildSession(codec: VideoCodecId) {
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

        if let old = session {
            VTDecompressionSessionInvalidate(old)
            session = nil
        }
        formatDesc = desc

        let dstAttrs: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
            kCVPixelBufferMetalCompatibilityKey as String: true
        ]
        var newSession: VTDecompressionSession?
        let createStatus = VTDecompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            formatDescription: desc,
            decoderSpecification: nil,
            imageBufferAttributes: dstAttrs as CFDictionary,
            outputCallback: nil,
            decompressionSessionOut: &newSession
        )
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
