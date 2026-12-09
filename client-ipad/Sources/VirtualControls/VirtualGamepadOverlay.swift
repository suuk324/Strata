import SwiftUI
import UIKit

/// Hosts the 10-finger UIKit `MultiTouchGameOverlayRepresentable` plus the UU-style
/// Visual Keymap Editor bar (add any of the 7 widget types, opacity slider, JSON import/export).
struct VirtualGamepadOverlayView: View {
    @ObservedObject var store: VirtualProfileStore
    @Binding var editMode: Bool
    var sensitivity: Double = 1.65
    let isPhoneLandscape: Bool
    let sendInput: ([InputEvent]) -> Void
    let onProfileNameChanged: (String, String?) -> Void

    @State private var selectedItemId: UUID?
    @State private var showAddKeySheet = false
    @State private var showJsonSheet = false
    @State private var jsonDraft = ""
    @State private var jsonStatus: String?
    @State private var showRename = false
    @State private var showDelete = false
    @State private var showInvalidName = false
    @State private var profileName = ""

    private let quickKeyLibrary: [(String, UInt16, Bool)] = [
        ("W", 0x11, false), ("A", 0x1E, false), ("S", 0x1F, false), ("D", 0x20, false),
        ("Q", 0x10, false), ("E", 0x12, false), ("R", 0x13, false), ("F", 0x21, false),
        ("G", 0x22, false), ("C", 0x2E, false), ("V", 0x2F, false), ("Z", 0x2C, false),
        ("X", 0x2D, false), ("1", 0x02, false), ("2", 0x03, false), ("3", 0x04, false),
        ("4", 0x05, false), ("Space", 0x39, false), ("Shift", 0x2A, false), ("Ctrl", 0x1D, false),
        ("Alt", 0x38, false), ("Tab", 0x0F, false), ("Esc", 0x01, false), ("Enter", 0x1C, false)
    ]

    var body: some View {
        ZStack {
            MultiTouchGameOverlayRepresentable(
                store: store,
                editMode: $editMode,
                selectedItemId: $selectedItemId,
                sensitivity: sensitivity,
                isPhoneLandscape: isPhoneLandscape,
                sendInput: sendInput
            )
            .ignoresSafeArea()

            if editMode {
                VStack {
                    ScrollView(.horizontal, showsIndicators: false) {
                        HStack(spacing: 10) {
                            Text("键位编辑 · 点选微调")
                                .font(.caption.bold())
                                .foregroundStyle(.white)

                            Menu {
                                Picker("键位方案", selection: $store.selectedIndex) {
                                    ForEach(store.profiles.indices, id: \.self) { index in
                                        Text(store.profiles[index].name).tag(index)
                                    }
                                }
                                Button("新建方案") { store.createProfile(copyCurrent: false) }
                                Button("复制当前方案") { store.createProfile(copyCurrent: true) }
                                if !store.currentProfileIsBuiltIn {
                                    Button("重命名当前方案") {
                                        profileName = store.currentProfile.name
                                        showRename = true
                                    }
                                    Button("删除当前方案", role: .destructive) { showDelete = true }
                                }
                                Button("重置全部内置方案", role: .destructive) {
                                    selectedItemId = nil
                                    store.resetToBuiltInDefaults()
                                }
                            } label: {
                                Label(store.currentProfile.name, systemImage: "slider.horizontal.3")
                                    .font(.caption.bold())
                            }
                            .onChange(of: store.selectedIndex) { _ in selectedItemId = nil }

                            Slider(
                                value: Binding(
                                    get: { store.currentProfile.opacity },
                                    set: {
                                        var p = store.currentProfile
                                        p.opacity = $0
                                        store.currentProfile = p
                                    }
                                ),
                                in: 0.2...1.0
                            )
                            .frame(width: 84, height: 36)
                            .tint(LumaTheme.brandCyan)

                            Button("添加控件") { showAddKeySheet = true }
                                .buttonStyle(.borderedProminent)
                                .tint(LumaTheme.brandBlue)
                                .font(.caption.bold())
                                .frame(minHeight: 36)

                            Button("导入/导出") {
                                jsonDraft = store.exportCurrentProfileJSON()
                                jsonStatus = nil
                                showJsonSheet = true
                            }
                            .buttonStyle(.bordered)
                            .tint(.white)
                            .font(.caption.bold())
                            .frame(minHeight: 36)

                            Button("完成") {
                                store.save()
                                selectedItemId = nil
                                editMode = false
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(LumaTheme.onlineGreen)
                            .font(.caption.bold())
                            .frame(minHeight: 36)
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(.ultraThinMaterial, in: Capsule())
                    .environment(\.colorScheme, .dark)
                    .padding(.top, 14)

                    Spacer()

                    // Stage 3 Per-Button Property Inspector Bar
                    if let selId = selectedItemId,
                       let item = store.currentProfile.activeItems(isCompactPhone: isPhoneLandscape).first(where: { $0.id == selId }) {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 12) {
                                TextField(
                                    "标签",
                                    text: Binding(
                                        get: { item.label },
                                        set: { value in
                                            updateItem(selId) { $0.label = value }
                                        }
                                    )
                                )
                                .textFieldStyle(.roundedBorder)
                                .frame(width: 72)

                                HStack(spacing: 6) {
                                    Text("大小 \(Int(item.size))")
                                        .font(.caption2.monospacedDigit())
                                        .foregroundStyle(.white.opacity(0.8))
                                    Slider(
                                        value: Binding(
                                            get: { item.size },
                                            set: { value in
                                                updateItem(selId) { $0.size = value }
                                            }
                                        ),
                                        in: 40...140,
                                        step: 2
                                    )
                                    .frame(width: 100)
                                    .tint(LumaTheme.brandCyan)
                                }

                                if item.kind == .keyButton || item.kind == .mouseButton {
                                    Picker(
                                        "触发",
                                        selection: Binding(
                                            get: { item.triggerMode },
                                            set: { value in
                                                updateItem(selId) { $0.triggerMode = value }
                                            }
                                        )
                                    ) {
                                        Text("按住").tag(KeyTriggerMode.hold)
                                        Text("切换").tag(KeyTriggerMode.toggle)
                                        Text("连发").tag(KeyTriggerMode.turbo)
                                    }
                                    .pickerStyle(.segmented)
                                    .frame(width: 140)
                                }

                                Button(role: .destructive) {
                                    store.updateItems(forPhoneLandscape: isPhoneLandscape) { $0.removeAll { $0.id == selId } }
                                    selectedItemId = nil
                                } label: {
                                    Image(systemName: "trash.fill")
                                        .font(.caption.bold())
                                }
                                .buttonStyle(.borderedProminent)
                                .tint(LumaTheme.dangerRed)
                            }
                        }
                        .padding(.horizontal, 14)
                        .padding(.vertical, 9)
                        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                        .environment(\.colorScheme, .dark)
                        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(Color.white.opacity(0.18)))
                        .padding(.bottom, 16)
                    }
                }
            }
        }
        .alert("重命名方案", isPresented: $showRename) {
            TextField("方案名称", text: $profileName)
            Button("保存") {
                let oldName = store.currentProfile.name
                if store.renameCurrentProfile(profileName) {
                    onProfileNameChanged(oldName, store.currentProfile.name)
                } else {
                    showInvalidName = true
                }
            }
            Button("取消", role: .cancel) {}
        }
        .alert("请输入 1–64 个字符且不重复的方案名称", isPresented: $showInvalidName) {
            Button("确定") {}
        }
        .confirmationDialog("删除当前方案？", isPresented: $showDelete, titleVisibility: .visible) {
            Button("删除方案", role: .destructive) {
                let oldName = store.currentProfile.name
                selectedItemId = nil
                store.deleteCurrentProfile()
                onProfileNameChanged(oldName, nil)
            }
        }
        .sheet(isPresented: $showAddKeySheet) {
            NavigationStack {
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        Text("高级游戏控件（V5 七大组件）").font(.headline)
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 118))], spacing: 10) {
                            addWidgetButton("WASD 摇杆(外圈冲刺)") { .joystick(x: 0.2, y: 0.65, outerSprint: true) }
                            addWidgetButton("透明 3D 视角区") { .lookPad(x: 0.66, y: 0.45) }
                            addWidgetButton("MOBA 轮盘技能 Q") { .skillWheel("Q", scancode: 0x10, x: 0.72, y: 0.72) }
                            addWidgetButton("屏幕中心准星") { .crosshair() }
                            addWidgetButton("组合键 Alt+Tab") { .combo("切窗", scancodes: [0x38, 0x0F], x: 0.5, y: 0.5) }
                            addWidgetButton("一键宏 轻重连招") {
                                .macro("连招宏", steps: [
                                    MacroStep(label: "左键", scancode: 0, extended: false, mouseButton: 1, holdMs: 40, delayAfterMs: 120),
                                    MacroStep(label: "右键", scancode: 0, extended: false, mouseButton: 2, holdMs: 50, delayAfterMs: 60)
                                ], x: 0.55, y: 0.55)
                            }
                            addWidgetButton("鼠标左键(按住)") { .mouse("左键", button: 1, x: 0.5, y: 0.5) }
                            addWidgetButton("鼠标右键(切换开镜)") { .mouse("开镜", button: 2, x: 0.55, y: 0.5, mode: .toggle) }
                            addWidgetButton("滚轮向上") { .wheel("滚轮↑", delta: 120, x: 0.5, y: 0.4) }
                            addWidgetButton("滚轮向下") { .wheel("滚轮↓", delta: -120, x: 0.5, y: 0.6) }
                        }

                        Text("常用 PC 单键（点击添加）").font(.headline)
                        LazyVGrid(columns: [GridItem(.adaptive(minimum: 68))], spacing: 10) {
                            ForEach(quickKeyLibrary, id: \.0) { entry in
                                Button(entry.0) {
                                    store.updateItems(forPhoneLandscape: isPhoneLandscape) { $0.append(.key(entry.0, scancode: entry.1, extended: entry.2, x: 0.5, y: 0.5)) }
                                    showAddKeySheet = false
                                }
                                .buttonStyle(.bordered)
                            }
                        }
                    }
                    .padding()
                }
                .navigationTitle("添加虚拟游戏按键")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("关闭") { showAddKeySheet = false }
                    }
                }
            }
            .presentationDetents([.medium, .large])
        }
        .sheet(isPresented: $showJsonSheet) {
            NavigationStack {
                VStack(spacing: 12) {
                    Text("复制下方 JSON 分享给好友，或粘贴他人分享的键位配置一键导入。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                    TextEditor(text: $jsonDraft)
                        .font(.system(size: 11, design: .monospaced))
                        .overlay(RoundedRectangle(cornerRadius: 10).stroke(Color.gray.opacity(0.3)))
                    if let st = jsonStatus {
                        Text(st).font(.caption.bold()).foregroundStyle(LumaTheme.brandBlue)
                    }
                    HStack(spacing: 12) {
                        Button("复制 JSON") {
                            UIPasteboard.general.string = jsonDraft
                            jsonStatus = "已复制到剪贴板"
                        }
                        .buttonStyle(.bordered)
                        Button("从内容导入新方案") {
                            if store.importProfileJSON(jsonDraft) {
                                jsonStatus = "导入成功，已切换到新方案！"
                            } else {
                                jsonStatus = "JSON 格式无效，请检查内容"
                            }
                        }
                        .buttonStyle(.borderedProminent)
                    }
                }
                .padding()
                .navigationTitle("键位配置导入 / 导出")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("完成") { showJsonSheet = false }
                    }
                }
            }
        }
    }

    private func updateItem(_ id: UUID, _ update: (inout VirtualControlItem) -> Void) {
        store.updateItems(forPhoneLandscape: isPhoneLandscape) { items in
            guard let index = items.firstIndex(where: { $0.id == id }) else { return }
            update(&items[index])
        }
    }

    private func addWidgetButton(_ title: String, builder: @escaping () -> VirtualControlItem) -> some View {
        Button(title) {
            store.updateItems(forPhoneLandscape: isPhoneLandscape) { $0.append(builder()) }
            showAddKeySheet = false
        }
        .font(.caption.bold())
        .buttonStyle(.borderedProminent)
        .tint(LumaTheme.brandBlue)
    }
}
