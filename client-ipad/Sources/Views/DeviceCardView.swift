import SwiftUI
import UIKit

/// UU Remote 4.0 signature Device Card with 16:9 Live Desktop Thumbnail preview,
/// status badges, GPU/resolution subtitle, and quick action strip.
struct DeviceCardView: View {
    let title: String
    let subtitle: String
    let deviceCode: String?
    let ipLabel: String
    let networkBadge: String
    let isOnline: Bool
    let thumbnailB64: String?
    let onConnect: () -> Void
    let onFiles: () -> Void
    let onTerminal: () -> Void
    let onDelete: (() -> Void)?

    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(spacing: 0) {
            // 16:9 Live Desktop Thumbnail Stage
            ZStack {
                thumbnailLayer
                LinearGradient(
                    colors: [Color.black.opacity(0.32), .clear, Color.black.opacity(0.55)],
                    startPoint: .top,
                    endPoint: .bottom
                )

                VStack {
                    HStack {
                        HStack(spacing: 5) {
                            Circle()
                                .fill(isOnline ? LumaTheme.onlineGreen : Color.gray)
                                .frame(width: 7, height: 7)
                            Text(isOnline ? "Windows · 在线" : "已绑定电脑")
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.white)
                        }
                        .padding(.horizontal, 9)
                        .padding(.vertical, 4)
                        .background(Color.black.opacity(0.55), in: Capsule())

                        Spacer()

                        Text(networkBadge)
                            .font(.system(size: 10.5, weight: .semibold))
                            .foregroundStyle(.white)
                            .padding(.horizontal, 8)
                            .padding(.vertical, 4)
                            .background(LumaTheme.brandBlue.opacity(0.85), in: Capsule())
                    }

                    Spacer()

                    HStack {
                        Text(subtitle)
                            .font(.system(size: 11, weight: .medium))
                            .foregroundStyle(.white.opacity(0.9))
                            .lineLimit(1)
                        Spacer()
                        Text(ipLabel)
                            .font(.system(size: 10.5, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.8))
                            .lineLimit(1)
                    }
                }
                .padding(11)
            }
            .aspectRatio(16.0 / 9.0, contentMode: .fit)
            .clipped()
            .contentShape(Rectangle())
            .onTapGesture(perform: onConnect)

            // Card Body & Action Strip
            VStack(alignment: .leading, spacing: 11) {
                HStack(alignment: .center) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(title)
                            .font(.system(size: 15.5, weight: .bold))
                            .foregroundStyle(.primary)
                            .lineLimit(1)
                        if let code = deviceCode, !code.isEmpty {
                            Text("设备码 \(LumaTheme.formatDeviceCode(code))")
                                .font(.system(size: 11.5, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                    }
                    Spacer()
                    if let onDelete = onDelete {
                        Menu {
                            Button("进入桌面", systemImage: "desktopcomputer", action: onConnect)
                            Button("文件传输", systemImage: "folder", action: onFiles)
                            Button("远程终端", systemImage: "terminal", action: onTerminal)
                            Divider()
                            Button("移除设备", systemImage: "trash", role: .destructive, action: onDelete)
                        } label: {
                            Image(systemName: "ellipsis")
                                .font(.system(size: 14, weight: .semibold))
                                .foregroundStyle(.secondary)
                                .frame(width: 30, height: 30)
                                .background(LumaTheme.surfaceSecondary(scheme), in: Circle())
                        }
                    }
                }

                HStack(spacing: 8) {
                    Button(action: onConnect) {
                        Label("进入桌面", systemImage: "play.fill")
                            .font(.system(size: 13, weight: .semibold))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 8)
                            .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10))
                            .foregroundStyle(.white)
                    }

                    Button(action: onFiles) {
                        Image(systemName: "folder.fill")
                            .font(.system(size: 13.5))
                            .frame(width: 38, height: 34)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 10))
                            .foregroundStyle(.primary)
                    }

                    Button(action: onTerminal) {
                        Image(systemName: "terminal.fill")
                            .font(.system(size: 13.5))
                            .frame(width: 38, height: 34)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 10))
                            .foregroundStyle(.primary)
                    }
                }
            }
            .padding(14)
            .background(LumaTheme.card(scheme))
        }
        .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(LumaTheme.border(scheme), lineWidth: 1)
        )
        .shadow(color: Color.black.opacity(scheme == .dark ? 0.25 : 0.06), radius: 12, x: 0, y: 4)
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
            // Crisp abstract Windows 11 Bloom-inspired fallback wallpaper preview
            ZStack {
                LinearGradient(
                    colors: [
                        Color(red: 0.09, green: 0.21, blue: 0.48),
                        Color(red: 0.14, green: 0.44, blue: 0.85),
                        Color(red: 0.06, green: 0.12, blue: 0.28)
                    ],
                    startPoint: .topLeading,
                    endPoint: .bottomTrailing
                )
                Circle()
                    .fill(LumaTheme.brandCyan.opacity(0.35))
                    .frame(width: 140, height: 140)
                    .blur(radius: 26)
                    .offset(x: 40, y: -10)
                Image(systemName: "desktopcomputer")
                    .font(.system(size: 36, weight: .light))
                    .foregroundStyle(.white.opacity(0.35))
            }
        }
    }
}
