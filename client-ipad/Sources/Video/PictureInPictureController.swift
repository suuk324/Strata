import AVFoundation
import AVKit
import CoreMedia
import Foundation
import UIKit

/// Native iOS / iPadOS Picture-in-Picture (PiP) Controller (v2.3.0 Fixed):
/// - Fixes the real-device blank/failed PiP bug by inserting a VISIBLE (`isHidden = false`)
///   `AVSampleBufferDisplayLayer` directly beneath `mtkView` at index 0 with real video-aspect bounds.
/// - Ensures `AVAudioSession(.playback, options: [.mixWithOthers])` is active before starting PiP
///   so PiP launches reliably even when local stream audio is muted.
/// - 100% Free Apple ID compatible (zero paid entitlements).
final class LumaPictureInPictureManager: NSObject, AVPictureInPictureControllerDelegate, AVPictureInPictureSampleBufferPlaybackDelegate {
    private let displayLayer = AVSampleBufferDisplayLayer()
    private var pipController: AVPictureInPictureController?
    private weak var hostView: UIView?
    private var awaitingKeyframe = true
    private var waitingToStart = false
    private var startRequest: UUID?
    private var isStartingPiP = false
    // All AVKit and display-layer state stays on the main queue.
    private var streamReady = false
    private var preparingForBackground = false

    func setPreparingForBackground(_ preparing: Bool) {
        if preparing && !preparingForBackground && !isActive && !isStartingPiP {
            awaitKeyframe()
        }
        preparingForBackground = preparing
    }

    var onRestoreInterface: (() -> Bool)?
    var onPiPStateChanged: ((Bool) -> Void)?
    var onPiPError: ((String) -> Void)?
    var onRequestKeyframe: (() -> Void)?

    var isSupported: Bool {
        AVPictureInPictureController.isPictureInPictureSupported()
    }

    var isActive: Bool {
        pipController?.isPictureInPictureActive ?? false
    }

    func attach(to view: UIView) {
        guard hostView !== view else {
            updateLayout(bounds: view.bounds)
            return
        }
        hostView = view
        awaitingKeyframe = true
        displayLayer.flushAndRemoveImage()
        displayLayer.removeFromSuperlayer()
        displayLayer.videoGravity = .resizeAspect
        displayLayer.isHidden = false
        displayLayer.opacity = 1.0
        displayLayer.backgroundColor = UIColor.black.cgColor
        var tb: CMTimebase?
        if CMTimebaseCreateWithSourceClock(
            allocator: kCFAllocatorDefault,
            sourceClock: CMClockGetHostTimeClock(),
            timebaseOut: &tb
        ) == noErr, let tb = tb {
            CMTimebaseSetTime(tb, time: CMClockGetTime(CMClockGetHostTimeClock()))
            CMTimebaseSetRate(tb, rate: 1.0)
            displayLayer.controlTimebase = tb
        }
        updateLayout(bounds: view.bounds)
        // Insert beneath mtkView (index 0) so Metal renders on top with zero visual conflict,
        // while AVKit sees a real, visible, non-zero-frame sample buffer display layer!
        view.layer.insertSublayer(displayLayer, at: 0)

        guard AVPictureInPictureController.isPictureInPictureSupported() else { return }
        let contentSource = AVPictureInPictureController.ContentSource(
            sampleBufferDisplayLayer: displayLayer,
            playbackDelegate: self
        )
        let ctrl = AVPictureInPictureController(contentSource: contentSource)
        ctrl.delegate = self
        ctrl.canStartPictureInPictureAutomaticallyFromInline = streamReady
        self.pipController = ctrl
    }

    func updateLayout(bounds: CGRect) {
        let w = max(bounds.width, 1)
        let h = max(bounds.height, 1)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = CGRect(x: 0, y: 0, width: w, height: h)
        CATransaction.commit()
    }

    func setStreamReady(_ ready: Bool) {
        guard streamReady != ready else { return }
        streamReady = ready
        pipController?.canStartPictureInPictureAutomaticallyFromInline = ready
        if ready {
            onRequestKeyframe?()
        } else {
            isStartingPiP = false
            awaitingKeyframe = true
            displayLayer.flushAndRemoveImage()
            stopPiP()
        }
    }

    func enqueueSampleBuffer(_ sampleBuffer: CMSampleBuffer, isIdr: Bool = false) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.streamReady else { return }
            let engaged = self.isStartingPiP || self.isActive || self.preparingForBackground
            guard engaged || isIdr else { return }
            if self.displayLayer.status == .failed {
                self.displayLayer.flush()
                self.awaitingKeyframe = true
                if !isIdr { self.onRequestKeyframe?() }
            }
            guard !self.awaitingKeyframe || isIdr, self.displayLayer.isReadyForMoreMediaData else { return }
            self.displayLayer.enqueue(sampleBuffer)
            self.awaitingKeyframe = false
            if self.waitingToStart, let ctrl = self.pipController {
                self.waitingToStart = false
                self.startWhenPossible(ctrl)
            }
        }
    }

    func startPiP() {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            guard self.pipController != nil else {
                self.onPiPError?("当前设备暂不支持系统画中画小窗")
                return
            }
            if self.isActive || self.isStartingPiP { return }
            guard self.streamReady else {
                self.onPiPError?("请等待桌面画面加载完成后再开启小窗")
                return
            }
            self.isStartingPiP = true
            self.waitingToStart = true
            self.awaitKeyframe()
            let request = UUID()
            self.startRequest = request
            DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
                guard let self, self.startRequest == request, self.waitingToStart else { return }
                self.waitingToStart = false
                self.isStartingPiP = false
                self.onPiPError?("画中画等待关键帧超时，请重试")
            }
        }
    }

    private func awaitKeyframe() {
        awaitingKeyframe = true
        displayLayer.flush()
        onRequestKeyframe?()
    }

    private func startWhenPossible(_ ctrl: AVPictureInPictureController) {
        // Activate playback audio session so iOS permits PiP even when stream audio is muted
        let session = AVAudioSession.sharedInstance()
        if session.category != .playAndRecord {
            try? session.setCategory(.playback, mode: .default, options: [.mixWithOthers])
        }
        try? session.setActive(true)
        if let v = self.hostView {
            self.updateLayout(bounds: v.bounds)
        }
        if ctrl.isPictureInPicturePossible {
            ctrl.startPictureInPicture()
        } else {
            // Retry once after a short runloop tick when AVKit finishes binding displayLayer
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.18) { [weak self, weak ctrl] in
                guard let self = self, let ctrl = ctrl, self.pipController === ctrl,
                      self.streamReady, self.isStartingPiP else { return }
                if ctrl.isPictureInPicturePossible {
                    ctrl.startPictureInPicture()
                } else {
                    self.isStartingPiP = false
                    self.onPiPError?("画中画尚未就绪，请检查系统设置→通用→画中画是否已开启")
                }
            }
        }
    }

    func stopPiP() {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.isStartingPiP = false
            self.waitingToStart = false
            self.startRequest = nil
            guard let ctrl = self.pipController, ctrl.isPictureInPictureActive else { return }
            ctrl.stopPictureInPicture()
        }
    }

    // MARK: - AVPictureInPictureControllerDelegate

    func pictureInPictureControllerWillStartPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.pipController === pictureInPictureController, self.streamReady else { return }
            if !self.isStartingPiP {
                self.awaitKeyframe()
            }
            self.isStartingPiP = true
        }
    }

    func pictureInPictureControllerDidStartPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.pipController === pictureInPictureController else { return }
            self.isStartingPiP = false
            guard self.streamReady else {
                pictureInPictureController.stopPictureInPicture()
                return
            }
            self.onPiPStateChanged?(true)
        }
    }

    func pictureInPictureControllerDidStopPictureInPicture(_ pictureInPictureController: AVPictureInPictureController) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.pipController === pictureInPictureController else { return }
            self.isStartingPiP = false
            self.onPiPStateChanged?(false)
        }
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        failedToStartPictureInPictureWithError error: Error
    ) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.pipController === pictureInPictureController,
                  self.isStartingPiP else { return }
            self.isStartingPiP = false
            self.onPiPStateChanged?(false)
            self.onPiPError?("小窗启动失败：\(error.localizedDescription)")
        }
    }

    func pictureInPictureController(
        _ pictureInPictureController: AVPictureInPictureController,
        restoreUserInterfaceForPictureInPictureStopWithCompletionHandler completionHandler: @escaping (Bool) -> Void
    ) {
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.pipController === pictureInPictureController,
                  self.streamReady, self.hostView?.window != nil,
                  self.onRestoreInterface?() == true else {
                completionHandler(false)
                return
            }
            self.onRequestKeyframe?()
            completionHandler(true)
        }
    }

    // MARK: - AVPictureInPictureSampleBufferPlaybackDelegate

    func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, setPlaying playing: Bool) {}

    func pictureInPictureControllerTimeRangeForPlayback(_ pictureInPictureController: AVPictureInPictureController) -> CMTimeRange {
        CMTimeRange(start: .zero, duration: .positiveInfinity)
    }

    func pictureInPictureControllerIsPlaybackPaused(_ pictureInPictureController: AVPictureInPictureController) -> Bool {
        false
    }

    func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, didTransitionToRenderSize newRenderSize: CMVideoDimensions) {}

    func pictureInPictureController(_ pictureInPictureController: AVPictureInPictureController, skipByInterval skipInterval: CMTime, completion completionHandler: @escaping () -> Void) {
        completionHandler()
    }
}
