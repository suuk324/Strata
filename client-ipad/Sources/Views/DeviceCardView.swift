import SwiftUI
import UIKit

/// Strata v3.0 Crisp Device List Card (Figma M02):
/// - Crisp high-contrast card surface (no murky blur over dense text).
/// - Left 16:9 live desktop thumbnail + online pulse badge.
/// - Tapping card pushes `DeviceDetailView` (M03) in `NavigationStack`; bottom bar gives 1-tap「进入桌面」.
struct DeviceCardView: View {
    let title: String
    let subtitle: String
    let deviceCode: String?
    let isLanOnline: Bool
    var isUsbOnline: Bool = false
    var isGroupOnline: Bool = false
    var allowDirect: Bool = true
    let hasMac: Bool
    let thumbnailB64: String?
    let onConnect: () -> Void
    var onOpenDetail: (() -> Void)? = nil
    let onFiles: () -> Void
    let onTerminal: () -> Void
    let onWakeOnLan: (() -> Void)?
    let onRename: (() -> Void)?
    let onEditMac: (() -> Void)?
    let onDelete: (() -> Void)?
    var onKickFromGroup: (() -> Void)? = nil

    @Environment(\.colorScheme) private var scheme

    private var isOnline: Bool { isLanOnline || isUsbOnline || isGroupOnline }
    private var canRemoteControl: Bool { isOnline && allowDirect }
    private var statusText: String {
        if isOnline && !allowDirect { return "在线 · 仅控制端" }
        if isUsbOnline { return "USB 直连" }
        if isLanOnline { return "局域网直连" }
        return isGroupOnline ? "在线" : "离线"
    }

    var body: some View {
        VStack(spacing: 0) {
            // Top Row: Thumbnail + Device Metadata + Detail Chevron
            HStack(spacing: 12) {
                ZStack(alignment: .bottomLeading) {
                    thumbnailLayer
                        .frame(width: 116, height: 68)
                        .clipShape(RoundedRectangle(cornerRadius: 11, style: .continuous))

                    HStack(spacing: 4) {
                        Circle()
                            .fill(isOnline ? LumaTheme.onlineGreen : Color.white.opacity(0.55))
                            .frame(width: 6, height: 6)
                        Text(statusText)
                            .font(.system(size: 9.5, weight: .bold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 6.5)
                    .padding(.vertical, 2.5)
                    .background(Color.black.opacity(0.66), in: Capsule())
                    .padding(5)
                }

                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        Text(title)
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(.primary)
                            .lineLimit(1)

                    }

                    Text(subtitle)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)

                    if let code = deviceCode, !code.isEmpty {
                        Text("设备码 \(LumaTheme.formatDeviceCode(code))")
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(.secondary.opacity(0.85))
                    }
                }

                Spacer(minLength: 4)

                Image(systemName: "chevron.right")
                    .font(.system(size: 12.5, weight: .semibold))
                    .foregroundStyle(.secondary.opacity(0.65))
            }
            .padding(12)
            .contentShape(Rectangle())
            .onTapGesture {
                StrataHaptics.light()
                (onOpenDetail ?? onConnect)()
            }

            Divider().padding(.horizontal, 12)

            // Bottom Action Bar
            HStack(spacing: 8) {
                Button {
                    StrataHaptics.light()
                    onConnect()
                } label: {
                    Label(
                        !allowDirect ? "仅控制端 · 不可被控" : (isOnline ? "连接桌面" : "离线"),
                        systemImage: canRemoteControl ? "play.fill" : (allowDirect ? "moon.zzz" : "iphone.gen3")
                    )
                        .font(.system(size: 13.5, weight: .semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 37)
                        .background(
                            canRemoteControl ? LumaTheme.brandBlue : LumaTheme.surfaceSecondary(scheme),
                            in: RoundedRectangle(cornerRadius: 11, style: .continuous)
                        )
                        .foregroundStyle(canRemoteControl ? Color.white : Color.secondary)
                }
                .buttonStyle(.plain)
                .disabled(!canRemoteControl)

                if !isOnline {
                    if let onWake = onWakeOnLan, allowDirect {
                        Button {
                            StrataHaptics.medium()
                            onWake()
                        } label: {
                            Label("开机", systemImage: "power")
                                .font(.system(size: 12.5, weight: .semibold))
                                .padding(.horizontal, 13)
                                .frame(height: 37)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .foregroundStyle(.primary)
                        }
                        .buttonStyle(.plain)
                    }
                } else if allowDirect {
                    Button {
                        StrataHaptics.light()
                        onFiles()
                    } label: {
                        Label("文件", systemImage: "folder.fill")
                            .font(.system(size: 12.5, weight: .semibold))
                            .padding(.horizontal, 11)
                            .frame(height: 37)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                            .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)

                    Button {
                        StrataHaptics.light()
                        onTerminal()
                    } label: {
                        Label("终端", systemImage: "terminal.fill")
                            .font(.system(size: 12.5, weight: .semibold))
                            .padding(.horizontal, 11)
                            .frame(height: 37)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                            .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)
                }

                Menu {
                    if allowDirect {
                        Button("设备详情与快速启动", systemImage: "info.circle", action: onOpenDetail ?? onConnect)
                        Button("文件传输", systemImage: "folder", action: onFiles)
                            .disabled(!canRemoteControl)
                        Button("远程终端", systemImage: "terminal", action: onTerminal)
                            .disabled(!canRemoteControl)
                        if let onWake = onWakeOnLan, !isOnline {
                            Button("远程开机 (WOL · 需插网线并开启主板唤醒)", systemImage: "power.circle", action: onWake)
                        }
                        Divider()
                    }
                    if let onRename = onRename {
                        Button("修改备注名称", systemImage: "pencil", action: onRename)
                    }
                    if let onEditMac = onEditMac {
                        Button(hasMac ? "修改网卡 MAC 地址" : "设置远程开机 MAC", systemImage: "network", action: onEditMac)
                    }
                    if let onKickFromGroup {
                        Divider()
                        Button("踢出此设备（吊销空间访问）", systemImage: "person.badge.minus", role: .destructive, action: onKickFromGroup)
                    }
                    if let onDelete = onDelete {
                        Divider()
                        Button("解绑此设备", systemImage: "trash", role: .destructive, action: onDelete)
                    }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 37, height: 37)
                        .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
        }
        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 17, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 17, style: .continuous)
                .stroke(LumaTheme.border(scheme), lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(scheme == .dark ? 0.24 : 0.05), radius: 10, x: 0, y: 4)
    }

    @ViewBuilder
    private var thumbnailLayer: some View {
        if let b64 = thumbnailB64,
           let data = Data(base64Encoded: b64),
           let uiImg = UIImage(data: data) {
            Image(uiImage: uiImg)
                .resizable()
                .scaledToFill()
        } else {
            ZStack {
                LinearGradient(
                    colors: [
                        Color(red: 0.10, green: 0.14, blue: 0.24),
                        Color(red: 0.06, green: 0.08, blue: 0.15)
                    ],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 24, weight: .light))
                    .foregroundStyle(.white.opacity(0.36))
            }
        }
    }
}
