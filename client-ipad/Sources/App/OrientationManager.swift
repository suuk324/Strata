import SwiftUI
import UIKit

enum StreamOrientationMode: String, Codable, CaseIterable, Identifiable {
    case autoLandscape = "自动横屏"
    case portrait = "保持竖屏"
    case followGravity = "跟随重力"

    var id: String { rawValue }
}

/// AppDelegate bridge enabling dynamic iOS 16+ orientation overrides even when
/// Control Center's Portrait Orientation Lock is enabled on iPhone.
final class StrataAppDelegate: NSObject, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        supportedInterfaceOrientationsFor window: UIWindow?
    ) -> UIInterfaceOrientationMask {
        OrientationManager.shared.allowedMask
    }
}

/// Centralized orientation engine for Strata:
/// - Home tabs on iPhone stay cleanly locked to Portrait; iPad stays `.all`.
/// - Entering remote stream on iPhone defaults to automatic Landscape (Option A, matches UU Remote),
///   ignoring iOS system Portrait Orientation Lock via `UIWindowScene.requestGeometryUpdate`.
/// - Supports 1-tap Landscape/Portrait switch, 180° flip (for comfortable charging cable side),
///   and Orientation Lock toggle; exiting stream smoothly restores Portrait on iPhone.
final class OrientationManager: ObservableObject {
    static let shared = OrientationManager()

    @Published private(set) var allowedMask: UIInterfaceOrientationMask
    @Published private(set) var isLocked: Bool = false
    @Published private(set) var isLandscape: Bool
    @Published private(set) var activeLandscapeSide: UIInterfaceOrientationMask = .landscapeRight
    var onOrientationDenied: ((String) -> Void)?

    private var orientationRequest: UInt64 = 0

    private init() {
        let isPad = UIDevice.current.userInterfaceIdiom == .pad
        self.allowedMask = isPad ? .all : .portrait
        self.isLandscape = isPad
    }

    var isPhone: Bool {
        UIDevice.current.userInterfaceIdiom == .phone
    }

    func enterStream(preferredMode: StreamOrientationMode) {
        DispatchQueue.main.async {
            self.isLocked = false
            guard self.isPhone else {
                self.allowedMask = .all
                self.refreshSupportedOrientations()
                self.syncCurrentInterfaceOrientation()
                return
            }

            switch preferredMode {
            case .autoLandscape:
                self.activeLandscapeSide = .landscapeRight
                self.allowedMask = .landscape
                self.isLocked = true
                self.isLandscape = true
                self.requestOrientation(self.activeLandscapeSide)
            case .portrait:
                self.isLocked = true
                self.allowedMask = .portrait
                self.isLandscape = false
                self.requestOrientation(.portrait)
            case .followGravity:
                self.allowedMask = .allButUpsideDown
                self.refreshSupportedOrientations()
                self.syncCurrentInterfaceOrientation()
            }
        }
    }

    func exitStream() {
        DispatchQueue.main.async {
            self.isLocked = false
            if self.isPhone {
                self.allowedMask = .portrait
                self.isLandscape = false
                self.requestOrientation(.portrait)
            } else {
                self.allowedMask = .all
                self.refreshSupportedOrientations()
            }
        }
    }

    /// 1-tap toggle between Landscape and Portrait inside StreamView.
    func toggleLandscapePortrait() {
        DispatchQueue.main.async {
            self.syncCurrentInterfaceOrientation()
            if self.isLandscape {
                self.allowedMask = .portrait
                self.isLandscape = false
                self.isLocked = true
                self.requestOrientation(.portrait)
            } else {
                self.allowedMask = self.isPhone ? .landscape : .all
                self.isLandscape = true
                self.isLocked = self.isPhone
                self.requestOrientation(self.activeLandscapeSide)
            }
        }
    }

    /// 180° flip between Landscape-Left and Landscape-Right (e.g. charging cable side while lying down).
    func flipLandscape180() {
        DispatchQueue.main.async {
            self.syncCurrentInterfaceOrientation()
            self.activeLandscapeSide = (self.activeLandscapeSide == .landscapeRight) ? .landscapeLeft : .landscapeRight
            self.allowedMask = self.activeLandscapeSide
            self.isLandscape = true
            self.isLocked = true
            self.requestOrientation(self.activeLandscapeSide)
        }
    }

    /// Toggle locking current physical orientation vs allowing gravity rotation.
    /// Returns the exact updated `isLocked` state synchronously on Main Thread (fixes inverted Toast bug).
    @discardableResult
    func toggleOrientationLock() -> Bool {
        let apply = { () -> Bool in
            if self.isLocked {
                self.isLocked = false
                self.allowedMask = self.isPhone ? .allButUpsideDown : .all
                self.refreshSupportedOrientations()
                return false
            } else {
                self.isLocked = true
                let mask = self.currentSceneOrientationMask()
                self.allowedMask = mask
                self.isLandscape = (mask == .landscapeLeft || mask == .landscapeRight || mask == .landscape)
                if mask == .landscapeLeft || mask == .landscapeRight {
                    self.activeLandscapeSide = mask
                }
                self.refreshSupportedOrientations()
                return true
            }
        }
        if Thread.isMainThread {
            return apply()
        } else {
            return DispatchQueue.main.sync { apply() }
        }
    }

    func syncCurrentInterfaceOrientation() {
        let mask = currentSceneOrientationMask()
        let land = (mask == .landscapeLeft || mask == .landscapeRight)
        if mask == .landscapeLeft || mask == .landscapeRight {
            activeLandscapeSide = mask
        }
        if isLandscape != land {
            isLandscape = land
        }
    }

    private func currentSceneOrientationMask() -> UIInterfaceOrientationMask {
        guard let scene = activeWindowScene() else {
            return isLandscape ? activeLandscapeSide : .portrait
        }
        switch scene.interfaceOrientation {
        case .landscapeLeft:
            return .landscapeLeft
        case .landscapeRight:
            return .landscapeRight
        case .portraitUpsideDown:
            return isPhone ? .portrait : .portraitUpsideDown
        default:
            return .portrait
        }
    }

    private func activeWindowScene() -> UIWindowScene? {
        let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
        return scenes.first(where: { $0.activationState == .foregroundActive }) ?? scenes.first
    }

    private func refreshSupportedOrientations() {
        orientationRequest &+= 1
        guard let scene = activeWindowScene() else { return }
        for window in scene.windows {
            var vc = window.rootViewController
            while let cur = vc {
                cur.setNeedsUpdateOfSupportedInterfaceOrientations()
                vc = cur.presentedViewController
            }
        }
    }

    private func requestOrientation(_ target: UIInterfaceOrientationMask) {
        guard let scene = activeWindowScene() else { return }
        refreshSupportedOrientations()
        let request = orientationRequest
        let prefs = UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: target)
        scene.requestGeometryUpdate(prefs) { [weak self] _ in
            DispatchQueue.main.async {
                guard let self = self, self.orientationRequest == request else { return }
                self.onOrientationDenied?("当前方向受系统限制，工具仍可在现有方向正常使用")
            }
        }
        // Re-assert once after SwiftUI layout tick in case transition was still settling
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { [weak self] in
            guard let self = self, self.orientationRequest == request,
                  let s = self.activeWindowScene(), s === scene else { return }
            self.refreshSupportedOrientations()
            s.requestGeometryUpdate(UIWindowScene.GeometryPreferences.iOS(interfaceOrientations: target)) { _ in }
        }
    }
}
