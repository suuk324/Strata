import SwiftUI

@main
struct LumaDeskApp: App {
    @UIApplicationDelegateAdaptor(StrataAppDelegate.self) private var appDelegate
    @StateObject private var appState = AppState()
    @State private var exitNotice: String?

    var body: some Scene {
        WindowGroup {
            Group {
                if let host = appState.activeHost {
                    StreamView(
                        host: host,
                        initialPanel: appState.activeLaunchPanel,
                        appState: appState
                    ) { outcome in
                        exitNotice = outcome.warningNotice
                        appState.activeHost = nil
                        appState.activeLaunchPanel = .desktop
                    }
                } else {
                    HomeView(appState: appState)
                        .overlay(alignment: .top) {
                            if let exitNotice {
                                Text(exitNotice)
                                    .font(.subheadline)
                                    .multilineTextAlignment(.center)
                                    .padding(12)
                                    .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
                                    .padding()
                                    .accessibilityAddTraits(.updatesFrequently)
                                    .task(id: exitNotice) {
                                        try? await Task.sleep(nanoseconds: 5_000_000_000)
                                        guard !Task.isCancelled else { return }
                                        self.exitNotice = nil
                                    }
                            }
                        }
                }
            }
            .preferredColorScheme(appState.preferences.themeMode.colorScheme)
        }
    }
}
