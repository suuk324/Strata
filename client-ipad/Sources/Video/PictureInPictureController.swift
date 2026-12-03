import AVFoundation
import AVKit
import CoreMedia
import Foundation
import UIKit

/// Native iOS / iPadOS Picture-in-Picture (PiP) Controller (V5 M6):
/// Uses `AVPictureInPictureController` + `AVSampleBufferDisplayLayer` fed directly by
/// `HardwareVideoDecoder.onSampleBuffer` so users can monitor/hang-out in games or tasks
/// inside a floating iOS PiP window — 100% Free Apple ID compatible (zero paid entitlements)!
final class LumaPictureInPictureManager: NSObject, AVPictureInPictureControllerDelegate, AVPictureInPictureSampleBufferPlaybackDelegate {
    private let displayLayer = AVSampleBufferDisplayLayer()
    private var pipController: AVPictureInPictureController?
    private weak var hostView: UIView?

    var isSupported: Bool {
        AVPictureInPictureController.isPictureInPictureSupported()
    }

    var isActive: Bool {
        pipController?.isPictureInPictureActive ?? false
    }

    func attach(to view: UIView) {
        guard hostView !== view else { return }
        hostView = view
        displayLayer.frame = CGRect(x: 0, y: 0, width: 1, height: 1)
        displayLayer.videoGravity = .resizeAspect
        displayLayer.isHidden = true
        view.layer.addSublayer(displayLayer)

        guard AVPictureInPictureController.isPictureInPictureSupported() else { return }
        let contentSource = AVPictureInPictureController.ContentSource(
            sampleBufferDisplayLayer: displayLayer,
            playbackDelegate: self
        )
        let ctrl = AVPictureInPictureController(contentSource: contentSource)
        ctrl.delegate = self
        ctrl.canStartPictureInPictureAutomaticallyFromInline = true
        self.pipController = ctrl
    }

    func enqueueSampleBuffer(_ sampleBuffer: CMSampleBuffer) {
        if displayLayer.status == .failed {
            displayLayer.flush()
        }
        displayLayer.enqueue(sampleBuffer)
    }

    func startPiP() {
        DispatchQueue.main.async { [weak self] in
            guard let ctrl = self?.pipController, !ctrl.isPictureInPictureActive else { return }
            ctrl.startPictureInPicture()
        }
    }

    func stopPiP() {
        DispatchQueue.main.async { [weak self] in
            guard let ctrl = self?.pipController, ctrl.isPictureInPictureActive else { return }
            ctrl.stopPictureInPicture()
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
