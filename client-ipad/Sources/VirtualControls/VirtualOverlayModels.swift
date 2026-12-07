import Foundation
import UIKit

enum VirtualControlKind: String, Codable, CaseIterable {
    case wasdJoystick = "WASD 摇杆"
    case lookPad = "3D 视角区"
    case keyButton = "单键"
    case mouseButton = "鼠标键"
    case mobaSkillWheel = "MOBA 技能轮盘"
    case comboKeys = "组合键"
    case macroSequence = "一键宏序列"
    case mouseWheel = "滚轮键"
    case crosshair = "屏幕准星"
}

enum KeyTriggerMode: String, Codable, CaseIterable {
    case hold = "按住"
    case toggle = "切换锁住"
    case turbo = "连发(Hz)"
}

struct MacroStep: Codable, Equatable, Identifiable {
    var id: UUID = UUID()
    var label: String
    var scancode: UInt16
    var extended: Bool
    var mouseButton: UInt8 // 0 = keyboard, 1..5 = mouse button
    var holdMs: Int
    var delayAfterMs: Int
}

struct VirtualControlItem: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var label: String
    var kind: VirtualControlKind
    /// Normalized screen center (0.0...1.0)
    var x: Double
    var y: Double
    /// Diameter (or width for pads) in points
    var size: Double
    var heightSize: Double?
    var scancode: UInt16
    var extended: Bool
    var mouseButton: UInt8
    var triggerMode: KeyTriggerMode = .hold
    var turboHz: Double = 10.0
    /// For joystick: push > 88% radius auto-holds Shift sprint
    var outerSprintShift: Bool = true
    /// For joystick: free floating inside left zone vs fixed
    var floatingOrigin: Bool = false
    /// For comboKeys: multiple scancodes pressed together
    var comboScancodes: [UInt16] = []
    /// For macroSequence: ordered timed steps
    var macroSteps: [MacroStep] = []
    /// For mouseWheel: +120 up, -120 down
    var wheelDelta: Int16 = 0

    static func key(
        _ label: String,
        scancode: UInt16,
        extended: Bool = false,
        x: Double,
        y: Double,
        size: Double = 58,
        mode: KeyTriggerMode = .hold,
        turboHz: Double = 10.0
    ) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .keyButton,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: scancode,
            extended: extended,
            mouseButton: 0,
            triggerMode: mode,
            turboHz: turboHz
        )
    }

    static func mouse(
        _ label: String,
        button: UInt8,
        x: Double,
        y: Double,
        size: Double = 64,
        mode: KeyTriggerMode = .hold
    ) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .mouseButton,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: button,
            triggerMode: mode
        )
    }

    static func joystick(
        x: Double = 0.14,
        y: Double = 0.73,
        size: Double = 152,
        outerSprint: Bool = true,
        floating: Bool = false
    ) -> VirtualControlItem {
        VirtualControlItem(
            label: "WASD",
            kind: .wasdJoystick,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: 0,
            outerSprintShift: outerSprint,
            floatingOrigin: floating
        )
    }

    static func lookPad(x: Double = 0.68, y: Double = 0.45, width: Double = 260, height: Double = 200) -> VirtualControlItem {
        VirtualControlItem(
            label: "视角滑动区",
            kind: .lookPad,
            x: x,
            y: y,
            size: width,
            heightSize: height,
            scancode: 0,
            extended: false,
            mouseButton: 0
        )
    }

    static func skillWheel(_ label: String, scancode: UInt16, x: Double, y: Double, size: Double = 62) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .mobaSkillWheel,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: scancode,
            extended: false,
            mouseButton: 0
        )
    }

    static func combo(_ label: String, scancodes: [UInt16], x: Double, y: Double, size: Double = 58) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .comboKeys,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: 0,
            comboScancodes: scancodes
        )
    }

    static func macro(_ label: String, steps: [MacroStep], x: Double, y: Double, size: Double = 58) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .macroSequence,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: 0,
            macroSteps: steps
        )
    }

    static func wheel(_ label: String, delta: Int16, x: Double, y: Double, size: Double = 48) -> VirtualControlItem {
        VirtualControlItem(
            label: label,
            kind: .mouseWheel,
            x: x,
            y: y,
            size: size,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: 0,
            wheelDelta: delta
        )
    }

    static func crosshair() -> VirtualControlItem {
        VirtualControlItem(
            label: "+",
            kind: .crosshair,
            x: 0.5,
            y: 0.5,
            size: 26,
            heightSize: nil,
            scancode: 0,
            extended: false,
            mouseButton: 0
        )
    }
}

struct VirtualControlProfile: Identifiable, Codable, Equatable {
    var id: UUID = UUID()
    var name: String
    var category: String = "游戏"
    var opacity: Double
    var items: [VirtualControlItem]
    /// Optional dedicated iPhone 19.5:9 landscape items (falls back to `items` if nil)
    var iphoneLandscapeItems: [VirtualControlItem]?

    func activeItems(isCompactPhone: Bool) -> [VirtualControlItem] {
        if isCompactPhone, let phoneItems = iphoneLandscapeItems {
            return phoneItems
        }
        return items
    }

    // 1. 原神 / 鸣潮 3D 开放世界 ARPG
    static let genshinArpg = VirtualControlProfile(
        name: "原神 / 鸣潮 · 3D动作",
        category: "ARPG",
        opacity: 0.68,
        items: [
            .joystick(x: 0.14, y: 0.72, size: 152, outerSprint: true),
            .lookPad(x: 0.64, y: 0.42, width: 280, height: 220),
            .key("冲刺", scancode: 0x2A, x: 0.73, y: 0.83, size: 58),
            .key("跳", scancode: 0x39, x: 0.89, y: 0.80, size: 64),
            .mouse("普攻", button: 1, x: 0.81, y: 0.77, size: 70),
            .key("E技能", scancode: 0x12, x: 0.79, y: 0.61, size: 58),
            .key("Q大招", scancode: 0x10, x: 0.90, y: 0.58, size: 60),
            .key("F拾取", scancode: 0x21, x: 0.66, y: 0.66, size: 52),
            .key("1", scancode: 0x02, x: 0.94, y: 0.24, size: 46),
            .key("2", scancode: 0x03, x: 0.94, y: 0.33, size: 46),
            .key("3", scancode: 0x04, x: 0.94, y: 0.42, size: 46),
            .key("4", scancode: 0x05, x: 0.94, y: 0.51, size: 46),
            .key("M地图", scancode: 0x32, x: 0.08, y: 0.22, size: 48),
            .key("Esc", scancode: 0x01, x: 0.06, y: 0.11, size: 46)
        ]
    )

    // 2. FPS 射击（三角洲 / CS2 / APEX / 绝地求生）
    static let fpsShooter = VirtualControlProfile(
        name: "FPS 射击（含准星+视角区）",
        category: "FPS",
        opacity: 0.66,
        items: [
            .joystick(x: 0.14, y: 0.73, size: 152, outerSprint: true),
            .lookPad(x: 0.64, y: 0.45, width: 300, height: 240),
            .crosshair(),
            .mouse("开火", button: 1, x: 0.12, y: 0.43, size: 68),
            .mouse("开火R", button: 1, x: 0.82, y: 0.78, size: 68),
            .mouse("开镜", button: 2, x: 0.91, y: 0.62, size: 62, mode: .toggle),
            .key("R换弹", scancode: 0x13, x: 0.74, y: 0.82, size: 54),
            .key("C蹲", scancode: 0x2E, x: 0.88, y: 0.83, size: 54),
            .key("跳", scancode: 0x39, x: 0.92, y: 0.72, size: 58),
            .key("Q探头", scancode: 0x10, x: 0.24, y: 0.44, size: 48),
            .key("E探头", scancode: 0x12, x: 0.31, y: 0.44, size: 48),
            .key("F互动", scancode: 0x21, x: 0.70, y: 0.62, size: 50),
            .key("Tab包", scancode: 0x0F, x: 0.18, y: 0.12, size: 48),
            .key("Esc", scancode: 0x01, x: 0.06, y: 0.12, size: 46)
        ]
    )

    // 3. MOBA 轮盘施法（英雄联盟 / DOTA2）
    static let mobaWheel = VirtualControlProfile(
        name: "MOBA 技能轮盘（LOL / DOTA）",
        category: "MOBA",
        opacity: 0.70,
        items: [
            .mouse("右键走位", button: 2, x: 0.14, y: 0.74, size: 78),
            .key("A走A", scancode: 0x1E, x: 0.64, y: 0.84, size: 56),
            .skillWheel("Q", scancode: 0x10, x: 0.71, y: 0.80, size: 62),
            .skillWheel("W", scancode: 0x11, x: 0.78, y: 0.72, size: 62),
            .skillWheel("E", scancode: 0x12, x: 0.85, y: 0.64, size: 62),
            .skillWheel("R大招", scancode: 0x13, x: 0.91, y: 0.54, size: 66),
            .key("D", scancode: 0x20, x: 0.81, y: 0.87, size: 50),
            .key("F闪现", scancode: 0x21, x: 0.89, y: 0.85, size: 54),
            .key("B回城", scancode: 0x30, x: 0.08, y: 0.86, size: 50),
            .key("Space", scancode: 0x39, x: 0.24, y: 0.84, size: 52)
        ]
    )

    // 4. 黑神话 / 魂类动作连招（含一键宏）
    static let soulsAction = VirtualControlProfile(
        name: "黑神话 / 魂类动作（含宏连招）",
        category: "ACT",
        opacity: 0.68,
        items: [
            .joystick(x: 0.14, y: 0.73, size: 152, outerSprint: true),
            .lookPad(x: 0.62, y: 0.40, width: 280, height: 200),
            .mouse("轻棍", button: 1, x: 0.81, y: 0.77, size: 68),
            .mouse("重棍", button: 2, x: 0.91, y: 0.67, size: 64),
            .key("闪避", scancode: 0x39, x: 0.88, y: 0.83, size: 62),
            .key("R回血", scancode: 0x13, x: 0.71, y: 0.83, size: 54),
            .key("1定身", scancode: 0x02, x: 0.76, y: 0.58, size: 52),
            .key("2铜头", scancode: 0x03, x: 0.84, y: 0.52, size: 52),
            .key("3分身", scancode: 0x04, x: 0.92, y: 0.46, size: 52),
            .macro(
                "轻重切手",
                steps: [
                    MacroStep(label: "轻击", scancode: 0, extended: false, mouseButton: 1, holdMs: 40, delayAfterMs: 140),
                    MacroStep(label: "重击", scancode: 0, extended: false, mouseButton: 2, holdMs: 50, delayAfterMs: 60)
                ],
                x: 0.72,
                y: 0.70,
                size: 58
            )
        ]
    )

    // 5. 二次元 / 挂机回合制（星铁 / 明日方舟 / 端游搬砖）
    static let casualRpg = VirtualControlProfile(
        name: "星铁 / 回合制 / 挂机搬砖",
        category: "RPG",
        opacity: 0.66,
        items: [
            .joystick(x: 0.14, y: 0.73, size: 146, outerSprint: false),
            .key("Q", scancode: 0x10, x: 0.76, y: 0.78, size: 60),
            .key("E战技", scancode: 0x12, x: 0.86, y: 0.78, size: 64),
            .key("Space", scancode: 0x39, x: 0.88, y: 0.62, size: 60),
            .key("V自动", scancode: 0x2F, x: 0.88, y: 0.16, size: 50),
            .key("F交互", scancode: 0x21, x: 0.74, y: 0.62, size: 54),
            .key("Esc", scancode: 0x01, x: 0.06, y: 0.12, size: 48)
        ]
    )

    // 6. PC 办公 / 剪辑 / 摸鱼快捷栏
    static let officeShortcuts = VirtualControlProfile(
        name: "办公 / 剪辑快捷面板",
        category: "办公",
        opacity: 0.72,
        items: [
            .combo("复制", scancodes: [0x1D, 0x2E], x: 0.08, y: 0.32, size: 56),
            .combo("粘贴", scancodes: [0x1D, 0x2F], x: 0.08, y: 0.44, size: 56),
            .combo("撤销", scancodes: [0x1D, 0x2C], x: 0.08, y: 0.56, size: 56),
            .combo("保存", scancodes: [0x1D, 0x1F], x: 0.08, y: 0.68, size: 56),
            .combo("切窗", scancodes: [0x38, 0x0F], x: 0.92, y: 0.34, size: 58),
            .wheel("滚轮↑", delta: 120, x: 0.92, y: 0.50, size: 52),
            .wheel("滚轮↓", delta: -120, x: 0.92, y: 0.62, size: 52),
            .key("Enter", scancode: 0x1C, x: 0.92, y: 0.76, size: 58)
        ]
    )

    static let allBuiltInPresets: [VirtualControlProfile] = [
        .genshinArpg,
        .fpsShooter,
        .mobaWheel,
        .soulsAction,
        .casualRpg,
        .officeShortcuts
    ]
}

final class VirtualProfileStore: ObservableObject {
    @Published var profiles: [VirtualControlProfile]
    @Published var selectedIndex: Int = 0 {
        didSet { UserDefaults.standard.set(selectedIndex, forKey: selectionKey) }
    }

    private let key = "lumadesk.virtual_profiles.v2"
    private let selectionKey = "lumadesk.virtual_profiles.selection"
    private var scheduledSave: DispatchWorkItem?

    init() {
        if let data = UserDefaults.standard.data(forKey: key),
           let decoded = try? JSONDecoder().decode([VirtualControlProfile].self, from: data),
           !decoded.isEmpty {
            let names = Set(decoded.map(\.name))
            self.profiles = decoded + VirtualControlProfile.allBuiltInPresets.filter { !names.contains($0.name) }
        } else {
            self.profiles = VirtualControlProfile.allBuiltInPresets
        }
        selectedIndex = min(max(0, UserDefaults.standard.integer(forKey: selectionKey)), profiles.count - 1)
    }

    var currentProfile: VirtualControlProfile {
        get { profiles[min(selectedIndex, profiles.count - 1)] }
        set {
            guard selectedIndex < profiles.count else { return }
            profiles[selectedIndex] = newValue
            scheduleSave()
        }
    }

    var currentProfileIsBuiltIn: Bool {
        VirtualControlProfile.allBuiltInPresets.contains { $0.name == currentProfile.name }
    }

    func createProfile(copyCurrent: Bool) {
        let name = nextName(copyCurrent ? "\(currentProfile.name) 副本" : "新建方案")
        var profile = copyCurrent ? currentProfile : VirtualControlProfile(name: name, opacity: 0.68, items: [])
        profile.id = UUID()
        profile.name = name
        profiles.append(profile)
        selectedIndex = profiles.count - 1
        save()
    }

    func renameCurrentProfile(_ name: String) -> Bool {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !currentProfileIsBuiltIn, !trimmed.isEmpty, trimmed.count <= 64,
              !profiles.enumerated().contains(where: { $0.offset != selectedIndex && $0.element.name == trimmed })
        else { return false }
        profiles[selectedIndex].name = trimmed
        save()
        return true
    }

    func deleteCurrentProfile() {
        guard !currentProfileIsBuiltIn else { return }
        let index = selectedIndex
        if index == profiles.count - 1 { selectedIndex = index - 1 }
        profiles.remove(at: index)
        save()
    }

    private func nextName(_ base: String) -> String {
        let reserved = Set(profiles.map(\.name))
        let title = String(base.prefix(56))
        if !reserved.contains(title) { return title }
        var index = 2
        while reserved.contains("\(title) \(index)") { index += 1 }
        return "\(title) \(index)"
    }

    func updateItems(forPhoneLandscape: Bool, _ update: (inout [VirtualControlItem]) -> Void) {
        var profile = currentProfile
        if forPhoneLandscape, var items = profile.iphoneLandscapeItems {
            update(&items)
            profile.iphoneLandscapeItems = items
        } else {
            update(&profile.items)
        }
        currentProfile = profile
    }

    private func scheduleSave() {
        guard scheduledSave == nil else { return }
        let work = DispatchWorkItem { [weak self] in self?.save() }
        scheduledSave = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.20, execute: work)
    }

    func save() {
        scheduledSave?.cancel()
        scheduledSave = nil
        if let data = try? JSONEncoder().encode(profiles) {
            UserDefaults.standard.set(data, forKey: key)
        }
    }

    func exportCurrentProfileJSON() -> String {
        let enc = JSONEncoder()
        enc.outputFormatting = [.prettyPrinted, .sortedKeys]
        guard let data = try? enc.encode(currentProfile),
              let str = String(data: data, encoding: .utf8) else {
            return "{}"
        }
        return str
    }

    func importProfileJSON(_ json: String) -> Bool {
        guard let data = json.data(using: .utf8),
              var decoded = try? JSONDecoder().decode(VirtualControlProfile.self, from: data) else {
            return false
        }
        decoded.id = UUID()
        decoded.name = nextName(decoded.name.isEmpty ? "导入方案" : decoded.name)
        profiles.insert(decoded, at: 0)
        selectedIndex = 0
        save()
        return true
    }

    func resetToBuiltInDefaults() {
        let builtIns = VirtualControlProfile.allBuiltInPresets
        let names = Set(builtIns.map(\.name))
        let custom = profiles.filter { !names.contains($0.name) }
        selectedIndex = 0
        profiles = builtIns + custom
        save()
    }
}
