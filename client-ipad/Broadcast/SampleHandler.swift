import CoreImage
import CoreMedia
import Darwin
import ReplayKit
import VideoToolbox

final class StrataBroadcastHandler: RPBroadcastSampleHandler {
    private let queue = DispatchQueue(label: "com.strata.assist.broadcast")
    private let imageContext = CIContext(options: [.cacheIntermediates: false])
    private var defaults: UserDefaults?
    private var socket: OpaquePointer?
    private var timer: DispatchSourceTimer?
    private var encoder: VTCompressionSession?
    private var pixelPool: CVPixelBufferPool?
    private var dimensions = (width: 0, height: 0)
    private var sending = false
    private var needsKeyframe = true
    private var lastFrameTime: CMTime?
    private var frameID: UInt32 = 1
    private var geometryGeneration: UInt64 = 0
    private var currentRequest: UInt32?
    private var invite: [String: Any] = [:]

    override func broadcastStarted(withSetupInfo setupInfo: [String: NSObject]?) {
        queue.async { [self] in
            guard FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: "group.com.strata.assist") != nil,
                  let defaults = UserDefaults(suiteName: "group.com.strata.assist") else {
                finish("当前安装包不能使用共享数据容器")
                return
            }
            self.defaults = defaults
            defaults.removeObject(forKey: "assist.stop")
            defaults.removeObject(forKey: "assist.answer")
            guard let address = localWiFiAddress(),
                  let server = (address + ":0").withCString({ strata_share_open($0) }) else {
                finish("请连接可用的 Wi-Fi 后重新开启协助")
                return
            }
            socket = server
            invite = decode(strata_share_info(server)) as? [String: Any] ?? [:]
            publish("等待协助人员连接")
            let tick = DispatchSource.makeTimerSource(queue: queue)
            tick.schedule(deadline: .now(), repeating: .milliseconds(25))
            tick.setEventHandler { [weak self] in self?.poll() }
            timer = tick
            tick.resume()
        }
    }

    override func broadcastPaused() {
        queue.async { [self] in
            sending = false
            finish("系统已暂停屏幕共享，请重新发起")
        }
    }

    override func broadcastFinished() {
        queue.async { [self] in
            if socket != nil { cleanup() }
        }
    }

    override func processSampleBuffer(_ sampleBuffer: CMSampleBuffer, with sampleBufferType: RPSampleBufferType) {
        guard sampleBufferType == .video else { return }
        // ReplayKit owns the input until this method returns. Render it into
        // a separate pixel buffer before returning it to ReplayKit.
        queue.sync { [self] in
            if sending { encode(sampleBuffer) }
        }
    }

    private func poll() {
        guard let socket else { return }
        if defaults?.bool(forKey: "assist.stop") == true {
            finish("已停止屏幕共享")
            return
        }
        if let decision = defaults?.dictionary(forKey: "assist.answer"),
           let id = decision["id"] as? NSNumber, id.uint32Value == currentRequest,
           let allow = decision["allow"] as? Bool {
            defaults?.removeObject(forKey: "assist.answer")
            let answered = strata_share_answer(socket, id.uint32Value, allow)
            clearRequest()
            if answered && allow { invite.removeValue(forKey: "pin") }
            publish(answered ? (allow ? "已同意观看，等待对方接收" : "已拒绝本次协助") : "这次观看请求已失效")
        }
        guard let events = decode(strata_share_poll(socket)) as? [[String: Any]] else {
            finish("屏幕共享连接已中断")
            return
        }
        for event in events {
            switch event["type"] as? String {
            case "request":
                if let id = event["id"] as? NSNumber {
                    currentRequest = id.uint32Value
                    invite["request"] = id
                    invite["helper"] = event["helper"]
                    publish("有人请求观看屏幕")
                }
            case "request_ended":
                if let id = event["id"] as? NSNumber, id.uint32Value == currentRequest {
                    clearRequest()
                    publish("这次观看请求已失效")
                }
            case "started":
                sending = true
                needsKeyframe = true
                publish("正在共享屏幕")
            case "keyframe":
                needsKeyframe = true
            case "ended":
                finish("对方已退出协助")
                return
            default:
                break
            }
        }
    }

    private func clearRequest() {
        currentRequest = nil
        invite.removeValue(forKey: "request")
        invite.removeValue(forKey: "helper")
    }

    private func encode(_ buffer: CMSampleBuffer) {
        guard let pixel = CMSampleBufferGetImageBuffer(buffer) else { return }
        let timestamp = CMSampleBufferGetPresentationTimeStamp(buffer)
        guard timestamp.isValid, timestamp.seconds.isFinite else { return }
        let elapsed = lastFrameTime.map { CMTimeSubtract(timestamp, $0).seconds }
        if let elapsed, elapsed >= 0, elapsed < 0.032 { return }
        lastFrameTime = timestamp
        let orientation = (CMGetAttachment(buffer, key: RPVideoSampleOrientationKey as CFString, attachmentModeOut: nil) as? NSNumber)?.int32Value ?? 1
        let image = CIImage(cvPixelBuffer: pixel).oriented(forExifOrientation: (1...8).contains(orientation) ? orientation : 1)
        let extent = image.extent
        guard extent.width.isFinite, extent.height.isFinite, extent.width > 0, extent.height > 0 else { return }
        let factor = min(1, 1280 / max(extent.width, extent.height))
        let width = max(48, Int(extent.width * factor) / 2 * 2)
        let height = max(48, Int(extent.height * factor) / 2 * 2)
        if dimensions.width != width || dimensions.height != height || elapsed.map({ $0 < 0 }) == true {
            configure(width: width, height: height)
        }
        guard let encoder, let pixelPool else { return }
        var output: CVPixelBuffer?
        let allocationLimit = [kCVPixelBufferPoolAllocationThresholdKey as String: 4] as CFDictionary
        guard CVPixelBufferPoolCreatePixelBufferWithAuxAttributes(nil, pixelPool, allocationLimit, &output) == kCVReturnSuccess,
              let output else { return }
        let scaled = image.transformed(by: CGAffineTransform(translationX: -extent.minX, y: -extent.minY))
            .transformed(by: CGAffineTransform(scaleX: CGFloat(width) / extent.width, y: CGFloat(height) / extent.height))
        let bounds = CGRect(x: 0, y: 0, width: CGFloat(width), height: CGFloat(height))
        imageContext.render(scaled, to: output, bounds: bounds, colorSpace: CGColorSpaceCreateDeviceRGB())
        let options = needsKeyframe ? [kVTEncodeFrameOptionKey_ForceKeyFrame as String: true] as CFDictionary : nil
        var flags: VTEncodeInfoFlags = []
        let result = VTCompressionSessionEncodeFrame(
            encoder, imageBuffer: output, presentationTimeStamp: timestamp, duration: .invalid,
            frameProperties: options,
            sourceFrameRefcon: UnsafeMutableRawPointer(bitPattern: UInt(geometryGeneration)),
            infoFlagsOut: &flags
        )
        needsKeyframe = result != noErr || flags.contains(.frameDropped)
    }

    private func configure(width: Int, height: Int) {
        if let encoder { VTCompressionSessionInvalidate(encoder) }
        encoder = nil
        pixelPool = nil
        dimensions = (width, height)
        geometryGeneration &+= 1
        needsKeyframe = true
        if let socket { _ = strata_share_format(socket, UInt32(width), UInt32(height)) }
        let imageAttributes: [String: Any] = [
            kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_32BGRA,
            kCVPixelBufferWidthKey as String: width,
            kCVPixelBufferHeightKey as String: height,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:],
        ]
        guard CVPixelBufferPoolCreate(nil, nil, imageAttributes as CFDictionary, &pixelPool) == kCVReturnSuccess else {
            finish("共享画面缓冲区无法初始化")
            return
        }
        let callback: VTCompressionOutputCallback = { refcon, generation, status, flags, sample in
            guard let refcon, let generation else { return }
            let owner = Unmanaged<StrataBroadcastHandler>.fromOpaque(refcon).takeUnretainedValue()
            let callbackGeneration = UInt64(UInt(bitPattern: generation))
            owner.queue.async {
                guard owner.geometryGeneration == callbackGeneration else { return }
                if status == noErr, !flags.contains(.frameDropped), let sample {
                    owner.send(sample)
                } else {
                    owner.needsKeyframe = true
                }
            }
        }
        let created = VTCompressionSessionCreate(
            allocator: nil, width: Int32(width), height: Int32(height), codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil, imageBufferAttributes: imageAttributes as CFDictionary, compressedDataAllocator: nil,
            outputCallback: callback, refcon: Unmanaged.passUnretained(self).toOpaque(), compressionSessionOut: &encoder
        )
        guard created == noErr, let encoder else {
            finish("无法初始化 H.264 屏幕共享编码器")
            return
        }
        VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_Baseline_AutoLevel)
        VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_AverageBitRate, value: NSNumber(value: 3_000_000))
        VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: NSNumber(value: 30))
        if VTCompressionSessionPrepareToEncodeFrames(encoder) != noErr {
            finish("H.264 屏幕共享编码器启动失败")
        }
    }

    private func send(_ sample: CMSampleBuffer) {
        guard sending, let socket, let block = CMSampleBufferGetDataBuffer(sample),
              let description = CMSampleBufferGetFormatDescription(sample) else { return }
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[String: Any]]
        let key = (attachments?.first?[kCMSampleAttachmentKey_NotSync as String] as? Bool) != true
        var out = Data()
        var headerLength: Int32 = 4
        var count = 0
        guard CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            description, parameterSetIndex: 0, parameterSetPointerOut: nil,
            parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: &headerLength
        ) == noErr, (1...4).contains(headerLength) else { return }
        let prefix: [UInt8] = [0, 0, 0, 1]
        if key {
            for index in 0..<count {
                var address: UnsafePointer<UInt8>?
                var size = 0
                if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                    description, parameterSetIndex: index, parameterSetPointerOut: &address,
                    parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil
                ) == noErr, let address {
                    out.append(contentsOf: prefix)
                    out.append(address, count: size)
                }
            }
        }
        let length = CMBlockBufferGetDataLength(block)
        guard length > 0, length <= 3 * 1024 * 1024 else { return }
        var bytes = [UInt8](repeating: 0, count: length)
        guard bytes.withUnsafeMutableBytes({ CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: $0.baseAddress!) }) == noErr else { return }
        let header = Int(headerLength)
        var offset = 0
        while offset + header <= length {
            var size = 0
            for octet in bytes[offset..<(offset + header)] { size = (size << 8) | Int(octet) }
            offset += header
            guard size > 0, size <= length - offset else { return }
            out.append(contentsOf: prefix)
            out.append(contentsOf: bytes[offset..<(offset + size)])
            offset += size
        }
        guard offset == length, !out.isEmpty else { return }
        let timestamp = max(0, CMSampleBufferGetPresentationTimeStamp(sample).seconds * 1_000_000)
        guard timestamp.isFinite, timestamp < Double(UInt64.max) else { return }
        _ = out.withUnsafeBytes {
            strata_share_video(socket, frameID, UInt64(timestamp), key,
                               $0.bindMemory(to: UInt8.self).baseAddress, out.count)
        }
        frameID &+= 1
    }

    private func localWiFiAddress() -> String? {
        var interfaces: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&interfaces) == 0, let first = interfaces else { return nil }
        defer { freeifaddrs(first) }
        for interface in sequence(first: first, next: { $0.pointee.ifa_next }) {
            let item = interface.pointee
            guard String(cString: item.ifa_name) == "en0", let address = item.ifa_addr,
                  address.pointee.sa_family == UInt8(AF_INET) else { continue }
            var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
            if getnameinfo(address, socklen_t(address.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0 {
                return String(cString: host)
            }
        }
        return nil
    }

    private func decode(_ value: UnsafeMutablePointer<CChar>?) -> Any? {
        guard let value else { return nil }
        defer { strata_share_free_string(value) }
        return try? JSONSerialization.jsonObject(with: Data(String(cString: value).utf8))
    }

    private func publish(_ message: String) {
        invite["message"] = message
        defaults?.set(invite, forKey: "assist.status")
    }

    private func finish(_ message: String) {
        cleanup()
        defaults?.set(["message": message], forKey: "assist.status")
        finishBroadcastWithError(NSError(domain: "StrataShare", code: 1, userInfo: [NSLocalizedDescriptionKey: message]))
    }

    private func cleanup() {
        sending = false
        timer?.cancel()
        timer = nil
        if let encoder { VTCompressionSessionInvalidate(encoder) }
        encoder = nil
        pixelPool = nil
        if let socket { strata_share_close(socket) }
        socket = nil
        invite.removeAll()
        defaults?.removeObject(forKey: "assist.status")
        defaults?.removeObject(forKey: "assist.answer")
        defaults?.removeObject(forKey: "assist.stop")
    }
}
