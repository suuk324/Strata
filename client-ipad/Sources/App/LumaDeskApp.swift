import SwiftUI

@main
struct LumaDeskApp: App {
    @StateObject private var appState = AppState()

    var body: some Scene {
        WindowGroup {
            Group {
                if let host = appState.activeHost {
                    StreamView(host: host, appState: appState) {
                        appState.activeHost = nil
                    }
                } else {
                    HomeView(appState: appState)
                }
            }
            .preferredColorScheme(appState.preferences.themeMode.colorScheme)
        }
    }
}
