import SwiftUI
import UIKit

/// UU-Aligned Compact Device List Card (M02):
/// - Left 16:9 live desktop thumbnail preview + status dot
/// - Middle device title, online/route badge, GPU/resolution subtitle
/// - Right detail chevron (tap card -> M03 Device Detail) + single clear「进入桌面」primary button
struct DeviceCardView: View {
    let title: String
    let subtitle: String
    let deviceCode: String?
    let routeBadge: String
    let isLanOnline: Bool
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

    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(spacing: 0) {
            // Top Row: Thumbnail + Info + Detail Chevron (tapping opens M03 Device Detail)
            HStack(spacing: 12) {
                ZStack(alignment: .bottomLeading) {
                    thumbnailLayer
                        .frame(width: 112, height: 66)
                        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))

                    HStack(spacing: 4) {
                        Circle()
                            .fill(isLanOnline ? LumaTheme.onlineGreen : Color.white.opacity(0.55))
                            .frame(width: 6, height: 6)
                        Text(isLanOnline ? "在线" : "已绑定")
                            .font(.system(size: 9.5, weight: .bold))
                            .foregroundStyle(.white)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2.5)
                    .background(Color.black.opacity(0.62), in: Capsule())
                    .padding(5)
                }

                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        Text(title)
                            .font(.system(size: 15.5, weight: .bold))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        Text(routeBadge)
                            .font(.system(size: 10, weight: .semibold))
                            .foregroundStyle(isLanOnline ? LumaTheme.brandBlue : .secondary)
                            .padding(.horizontal, 7)
                            .padding(.vertical, 2)
                            .background(
                                (isLanOnline ? LumaTheme.brandBlue : Color.secondary).opacity(0.12),
                                in: Capsule()
                            )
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
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.secondary.opacity(0.7))
            }
            .padding(12)
            .contentShape(Rectangle())
            .onTapGesture {
                StrataHaptics.light()
                (onOpenDetail ?? onConnect)()
            }

            Divider().padding(.horizontal, 12)

            // Bottom Action Bar: Single clear primary CTA「进入桌面」+「文件」+「···」
            HStack(spacing: 8) {
                Button {
                    StrataHaptics.light()
                    onConnect()
                } label: {
                    Label(isLanOnline ? "进入桌面" : "尝试进入桌面", systemImage: "play.fill")
                        .font(.system(size: 13, weight: .semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 36)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                }
                .buttonStyle(.plain)

                if !isLanOnline, let onWake = onWakeOnLan {
                    Button {
                        StrataHaptics.medium()
                        onWake()
                    } label: {
                        Label("开机", systemImage: "power")
                            .font(.system(size: 12.5, weight: .semibold))
                            .padding(.horizontal, 12)
                            .frame(height: 36)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)
                } else {
                    Button {
                        StrataHaptics.light()
                        onFiles()
                    } label: {
                        Label("文件", systemImage: "folder.fill")
                            .font(.system(size: 12.5, weight: .semibold))
                            .padding(.horizontal, 12)
                            .frame(height: 36)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            .foregroundStyle(.primary)
                    }
                    .buttonStyle(.plain)
                }

                Menu {
                    Button("设备详情与快速启动", systemImage: "info.circle", action: onOpenDetail ?? onConnect)
                    Button("文件传输", systemImage: "folder", action: onFiles)
                    Button("远程终端", systemImage: "terminal", action: onTerminal)
                    if let onWake = onWakeOnLan {
                        Button("远程开机 (WOL)", systemImage: "power.circle", action: onWake)
                    }
                    Divider()
                    if let onRename = onRename {
                        Button("修改备注名称", systemImage: "pencil", action: onRename)
                    }
                    if let onEditMac = onEditMac {
                        Button(hasMac ? "修改网卡 MAC 地址" : "设置远程开机 MAC", systemImage: "network", action: onEditMac)
                    }
                    if let onDelete = onDelete {
                        Divider()
                        Button("解绑此设备", systemImage: "trash", role: .destructive, action: onDelete)
                    }
                } label: {
                    Image(systemName: "ellipsis")
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 36, height: 36)
                        .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
        }
        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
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
                        Color(red: 0.09, green: 0.13, blue: 0.22),
                        Color(red: 0.06, green: 0.08, blue: 0.14)
                    ],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 24, weight: .light))
                    .foregroundStyle(.white.opacity(0.35))
            }
        }
    }
}
