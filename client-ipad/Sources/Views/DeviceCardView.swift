import SwiftUI
import UIKit

/// Strata (叠境) Flagship Device Card:
/// - 16:9 Live Desktop Thumbnail preview with refined graphite-blue fallback
/// - Single clean online/route badge + zero duplicate clutter
/// - Online: Primary「立即远控」+ true direct「文件」+「···」menu (终端 / 备注 / MAC / 移除)
/// - Offline: Primary「远程开机 (WOL)」+「尝试连网」(for WAN-reachable hosts)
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
            // 16:9 Live Desktop Thumbnail Stage
            ZStack {
                thumbnailLayer
                LinearGradient(
                    colors: [Color.black.opacity(0.28), .clear, Color.black.opacity(0.56)],
                    startPoint: .top,
                    endPoint: .bottom
                )

                VStack {
                    HStack {
                        HStack(spacing: 6) {
                            Circle()
                                .fill(isLanOnline ? LumaTheme.onlineGreen : Color.white.opacity(0.5))
                                .frame(width: 7, height: 7)
                                .shadow(color: isLanOnline ? LumaTheme.onlineGreen.opacity(0.8) : .clear, radius: 4)
                            Text(isLanOnline ? "在线" : "已绑定")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(.ultraThinMaterial.opacity(0.9), in: Capsule())
                        .environment(\.colorScheme, .dark)

                        Spacer()

                        Text(routeBadge)
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 9)
                            .padding(.vertical, 4)
                            .background(
                                (isLanOnline ? LumaTheme.brandBlue : Color.black.opacity(0.55)).opacity(0.88),
                                in: Capsule()
                            )
                    }

                    Spacer()

                    HStack(alignment: .bottom) {
                        Text(subtitle)
                            .font(.system(size: 11.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.92))
                            .lineLimit(1)
                        Spacer()
                    }
                }
                .padding(12)
            }
            .aspectRatio(16.0 / 9.0, contentMode: .fit)
            .clipped()
            .contentShape(Rectangle())
            .onTapGesture {
                StrataHaptics.light()
                (onOpenDetail ?? onConnect)()
            }

            // Card Body & Action Strip
            VStack(alignment: .leading, spacing: 12) {
                HStack(alignment: .center) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(title)
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        if let code = deviceCode, !code.isEmpty {
                            Text("设备码 \(LumaTheme.formatDeviceCode(code))")
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer()
                    Menu {
                        Button("进入桌面", systemImage: "desktopcomputer", action: onConnect)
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
                            Button("移除设备", systemImage: "trash", role: .destructive, action: onDelete)
                        }
                    } label: {
                        Image(systemName: "ellipsis")
                            .font(.system(size: 14, weight: .semibold))
                            .foregroundStyle(.secondary)
                            .frame(width: 34, height: 34)
                            .background(LumaTheme.surfaceSecondary(scheme), in: Circle())
                            .frame(width: 44, height: 44)
                            .contentShape(Rectangle())
                    }
                }

                if isLanOnline || onWakeOnLan == nil {
                    HStack(spacing: 8) {
                        Button {
                            StrataHaptics.light()
                            onConnect()
                        } label: {
                            Label("立即远控", systemImage: "play.fill")
                                .font(.system(size: 13.5, weight: .semibold))
                                .frame(maxWidth: .infinity)
                                .frame(minHeight: 42)
                                .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .foregroundStyle(.white)
                        }

                        Button {
                            StrataHaptics.light()
                            onFiles()
                        } label: {
                            Image(systemName: "folder.fill")
                                .font(.system(size: 14))
                                .frame(width: 44, height: 42)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .foregroundStyle(.primary)
                        }
                        .accessibilityLabel("文件传输")
                    }
                } else {
                    HStack(spacing: 8) {
                        Button {
                            StrataHaptics.light()
                            onConnect()
                        } label: {
                            Label("尝试远控", systemImage: "bolt.horizontal.fill")
                                .font(.system(size: 13.5, weight: .semibold))
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 9.5)
                                .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                .foregroundStyle(.white)
                        }

                        if let onWake = onWakeOnLan {
                            Button {
                                StrataHaptics.medium()
                                onWake()
                            } label: {
                                Label("开机", systemImage: "power")
                                    .font(.system(size: 13, weight: .semibold))
                                    .padding(.horizontal, 13)
                                    .padding(.vertical, 9.5)
                                    .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                    .foregroundStyle(.primary)
                            }
                        }
                    }
                }
            }
            .padding(14)
            .background(LumaTheme.card(scheme))
        }
        .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 18, style: .continuous)
                .stroke(LumaTheme.border(scheme), lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(scheme == .dark ? 0.28 : 0.06), radius: 14, x: 0, y: 5)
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
            // Refined obsidian-slate optical glass fallback backdrop
            ZStack {
                LinearGradient(
                    colors: [
                        Color(red: 0.08, green: 0.10, blue: 0.16),
                        Color(red: 0.11, green: 0.15, blue: 0.24),
                        Color(red: 0.06, green: 0.08, blue: 0.13)
                    ],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
                Circle()
                    .fill(LumaTheme.brandBlue.opacity(0.24))
                    .frame(width: 150, height: 150)
                    .blur(radius: 34)
                    .offset(x: 45, y: -12)
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 34, weight: .ultraLight))
                    .foregroundStyle(.white.opacity(0.32))
            }
        }
    }
}
