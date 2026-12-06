import SwiftUI

enum LumaThemeMode: String, Codable, CaseIterable, Identifiable {
    case system = "跟随系统"
    case light = "浅色清爽"
    case dark = "深色高级灰"
    var id: String { rawValue }

    var colorScheme: ColorScheme? {
        switch self {
        case .system: return nil
        case .light: return .light
        case .dark: return .dark
        }
    }
}

enum QualityPreset: String, Codable, CaseIterable, Identifiable {
    case fluent = "流畅"
    case hd = "高清"
    case uhd = "超清"
    case bluray = "蓝光"
    case original = "原画"
    var id: String { rawValue }

    static let frameRates: [UInt32] = [30, 60, 90, 120, 144]
    static let bitrateRange: ClosedRange<Double> = 2...100

    var resolutionLimit: (width: UInt32, height: UInt32) {
        switch self {
        case .fluent: return (1280, 720)
        case .hd, .uhd: return (1920, 1080)
        case .bluray: return (2560, 1440)
        case .original: return (0, 0)
        }
    }

    var defaultBitrateKbps: UInt32 {
        switch self {
        case .fluent: return 4_000
        case .hd: return 10_000
        case .uhd: return 18_000
        case .bluray: return 30_000
        case .original: return 45_000
        }
    }
}

enum LumaTheme {
    static let brandBlue = Color(red: 0.0 / 255.0, green: 122.0 / 255.0, blue: 255.0 / 255.0)
    static let brandCyan = Color(red: 56.0 / 255.0, green: 189.0 / 255.0, blue: 248.0 / 255.0)
    static let onlineGreen = Color(red: 16.0 / 255.0, green: 185.0 / 255.0, blue: 129.0 / 255.0)
    static let warnAmber = Color(red: 245.0 / 255.0, green: 158.0 / 255.0, blue: 11.0 / 255.0)
    static let dangerRed = Color(red: 239.0 / 255.0, green: 68.0 / 255.0, blue: 68.0 / 255.0)

    static func canvas(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 17.0 / 255.0, green: 21.0 / 255.0, blue: 32.0 / 255.0)
            : Color(red: 245.0 / 255.0, green: 247.0 / 255.0, blue: 251.0 / 255.0)
    }

    static func sidebar(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 21.0 / 255.0, green: 25.0 / 255.0, blue: 38.0 / 255.0)
            : Color.white
    }

    static func card(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 26.0 / 255.0, green: 31.0 / 255.0, blue: 46.0 / 255.0)
            : Color.white
    }

    static func surfaceSecondary(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color(red: 33.0 / 255.0, green: 39.0 / 255.0, blue: 56.0 / 255.0)
            : Color(red: 247.0 / 255.0, green: 249.0 / 255.0, blue: 252.0 / 255.0)
    }

    static func border(_ scheme: ColorScheme) -> Color {
        scheme == .dark
            ? Color.white.opacity(0.08)
            : Color(red: 229.0 / 255.0, green: 234.0 / 255.0, blue: 242.0 / 255.0)
    }

    static func formatDeviceCode(_ raw: String?) -> String {
        guard let raw = raw, raw.count == 9 else { return raw ?? "--- --- ---" }
        let a = raw.prefix(3)
        let b = raw.dropFirst(3).prefix(3)
        let c = raw.suffix(3)
        return "\(a) \(b) \(c)"
    }
}
