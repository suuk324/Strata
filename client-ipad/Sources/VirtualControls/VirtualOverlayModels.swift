import Foundation

enum VirtualControlKind: String, Codable, CaseIterable {
    case wasdJoystick
    case keyButton
    case mouseButton
}

struct VirtualControlItem: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var label: String
    var kind: VirtualControlKind
    /// Normalized screen center (0.0...1.0)
    var x: Double
    var y: Double
    var size: Double
    var scancode: UInt16
    var extended: Bool
    var mouseButton: UInt8

    static func key(_ label: String, scancode: UInt16, extended: Bool = false, x: Double, y: Double, size: Double = 60) -> VirtualControlItem {
        VirtualControlItem(label: label, kind: .keyButton, x: x, y: y, size: size, scancode: scancode, extended: extended, mouseButton: 0)
    }

    static func mouse(_ label: String, button: UInt8, x: Double, y: Double, size: Double = 64) -> VirtualControlItem {
        VirtualControlItem(label: label, kind: .mouseButton, x: x, y: y, size: size, scancode: 0, extended: false, mouseButton: button)
    }

    static func joystick(x: Double = 0.14, y: Double = 0.72, size: Double = 148) -> VirtualControlItem {
        VirtualControlItem(label: "WASD", kind: .wasdJoystick, x: x, y: y, size: size, scancode: 0, extended: false, mouseButton: 0)
    }
}

struct VirtualControlProfile: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var name: String
    var opacity: Double
    var items: [VirtualControlItem]

    static let defaultActionGame = VirtualControlProfile(
        name: "通用 3D / 动作游戏",
        opacity: 0.68,
        items: [
            .joystick(x: 0.14, y: 0.73, size: 150),
            .key("Shift", scancode: 0x2A, x: 0.08, y: 0.44, size: 56),
            .key("Space", scancode: 0x39, x: 0.89, y: 0.79, size: 68),
            .key("E", scancode: 0x12, x: 0.79, y: 0.63, size: 56),
            .key("Q", scancode: 0x10, x: 0.89, y: 0.52, size: 56),
            .key("R", scancode: 0x13, x: 0.78, y: 0.48, size: 54),
            .key("F", scancode: 0x21, x: 0.70, y: 0.76, size: 54),
            .mouse("左键", button: 1, x: 0.80, y: 0.81, size: 68),
            .mouse("右键", button: 2, x: 0.90, y: 0.66, size: 60),
            .key("Tab", scancode: 0x0F, x: 0.25, y: 0.12, size: 52),
            .key("Esc", scancode: 0x01, x: 0.07, y: 0.12, size: 52)
        ]
    )

    static let defaultMoba = VirtualControlProfile(
        name: "MOBA / 网游键位",
        opacity: 0.68,
        items: [
            .key("Q", scancode: 0x10, x: 0.68, y: 0.82, size: 60),
            .key("W", scancode: 0x11, x: 0.76, y: 0.75, size: 60),
            .key("E", scancode: 0x12, x: 0.84, y: 0.68, size: 60),
            .key("R", scancode: 0x13, x: 0.92, y: 0.60, size: 64),
            .key("D", scancode: 0x20, x: 0.80, y: 0.88, size: 52),
            .key("F", scancode: 0x21, x: 0.89, y: 0.85, size: 52),
            .key("B", scancode: 0x30, x: 0.10, y: 0.84, size: 54),
            .mouse("右键走位", button: 2, x: 0.18, y: 0.74, size: 70)
        ]
    )
}

final class VirtualProfileStore: ObservableObject {
    @Published var profiles: [VirtualControlProfile]
    @Published var selectedIndex: Int = 0

    private let key = "lumadesk.virtual_profiles.v1"

    init() {
        if let data = UserDefaults.standard.data(forKey: key),
           let decoded = try? JSONDecoder().decode([VirtualControlProfile].self, from: data),
           !decoded.isEmpty {
            self.profiles = decoded
        } else {
            self.profiles = [.defaultActionGame, .defaultMoba]
        }
    }

    var currentProfile: VirtualControlProfile {
        get { profiles[min(selectedIndex, profiles.count - 1)] }
        set {
            guard selectedIndex < profiles.count else { return }
            profiles[selectedIndex] = newValue
            save()
        }
    }

    func save() {
        if let data = try? JSONEncoder().encode(profiles) {
            UserDefaults.standard.set(data, forKey: key)
        }
    }
}
