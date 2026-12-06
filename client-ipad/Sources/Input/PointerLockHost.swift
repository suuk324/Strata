import SwiftUI
import UIKit

/// Transparent UIViewController helper injected into `StreamView` to manage iPadOS
/// `prefersPointerLocked` (FPS mouse lock) and `preferredScreenEdgesDeferringSystemGestures = .all`
/// so fast swipes in games never trigger the iOS Home Bar or Control Center on first swipe.
struct SystemGestureAndPointerLockBridge: UIViewControllerRepresentable {
    var pointerLocked: Bool
    var onStageManagerWarning: (() -> Void)?

    func makeUIViewController(context: Context) -> PointerLockBridgeViewController {
        PointerLockBridgeViewController()
    }

    func updateUIViewController(_ uiViewController: PointerLockBridgeViewController, context: Context) {
        uiViewController.wantsPointerLock = pointerLocked
        uiViewController.onStageManagerWarning = onStageManagerWarning
        uiViewController.applyPreferences()
    }
}

final class PointerLockBridgeViewController: UIViewController {
    var wantsPointerLock: Bool = false
    private var warnedAboutWindowedMode = false
    var onStageManagerWarning: (() -> Void)?

    override var prefersPointerLocked: Bool {
        wantsPointerLock
    }

    override var preferredScreenEdgesDeferringSystemGestures: UIRectEdge {
        .all
    }

    override var prefersStatusBarHidden: Bool { true }

    override var prefersHomeIndicatorAutoHidden: Bool {
        true
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        applyPreferences()
    }

    func applyPreferences() {
        setNeedsUpdateOfScreenEdgesDeferringSystemGestures()
        setNeedsUpdateOfHomeIndicatorAutoHidden()
        setNeedsUpdateOfPrefersPointerLocked()
        var ancestor = parent
        while let vc = ancestor {
            vc.setNeedsUpdateOfScreenEdgesDeferringSystemGestures()
            vc.setNeedsUpdateOfHomeIndicatorAutoHidden()
            vc.setNeedsUpdateOfPrefersPointerLocked()
            ancestor = vc.parent
        }
        if let root = view.window?.rootViewController, root !== self {
            root.setNeedsUpdateOfScreenEdgesDeferringSystemGestures()
            root.setNeedsUpdateOfHomeIndicatorAutoHidden()
            root.setNeedsUpdateOfPrefersPointerLocked()
        }

        // Detect iPadOS Stage Manager non-fullscreen window where Apple blocks pointer lock
        if wantsPointerLock, let win = view.window, let screen = win.windowScene?.screen {
            let isFullScreen = abs(win.bounds.width - screen.bounds.width) < 4
                && abs(win.bounds.height - screen.bounds.height) < 4
            if !isFullScreen && !warnedAboutWindowedMode {
                DispatchQueue.main.async { [weak self] in self?.onStageManagerWarning?() }
            }
            warnedAboutWindowedMode = !isFullScreen
        } else {
            warnedAboutWindowedMode = false
        }
    }
}
