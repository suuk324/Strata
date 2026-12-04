import SwiftUI

@main
struct LumaDeskApp: App {
    @UIApplicationDelegateAdaptor(StrataAppDelegate.self) private var appDelegate
    @StateObject private var appState = AppState()

    var body: some Scene {
        WindowGroup {
            Group {
                if let host = appState.activeHost {
                    StreamView(
                        host: host,
                        initialPanel: appState.activeLaunchPanel,
                        appState: appState
                    ) {
                        appState.activeHost = nil
                        appState.activeLaunchPanel = .desktop
                    }
                } else {
                    HomeView(appState: appState)
                }
            }
            .preferredColorScheme(appState.preferences.themeMode.colorScheme)
        }
    }
}
