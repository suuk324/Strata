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
    let wanHeartbeat: Date?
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
    @State private var isWanOnline = false

    private var isOnline: Bool { isLanOnline || isWanOnline }
    private var statusText: String {
        if isLanOnline { return "局域网在线" }
        return isWanOnline ? "外网在线" : "离线"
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
                    Label(isOnline ? "进入桌面" : "尝试连接", systemImage: "play.fill")
                        .font(.system(size: 13.5, weight: .semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 37)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .foregroundStyle(.white)
                }
                .buttonStyle(.plain)

                if !isOnline, let onWake = onWakeOnLan {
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
                } else {
                    Button {
                        StrataHaptics.light()
                        onFiles()
                    } label: {
                        Label("文件", systemImage: "folder.fill")
                            .font(.system(size: 12.5, weight: .semibold))
                            .padding(.horizontal, 13)
                            .frame(height: 37)
                            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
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
                        .frame(width: 37, height: 37)
                        .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 9)
        }
        .task(id: wanHeartbeat) {
            guard !Task.isCancelled, let stamp = wanHeartbeat else {
                if !Task.isCancelled { isWanOnline = false }
                return
            }
            let remaining = stamp.addingTimeInterval(120).timeIntervalSinceNow
            isWanOnline = remaining > 0
            guard remaining > 0 else { return }
            do {
                try await Task.sleep(nanoseconds: UInt64(min(remaining, 120) * 1_000_000_000))
                if !Task.isCancelled { isWanOnline = false }
            } catch {}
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

struct StrataGroupDeviceCard: View {
    let device: StrataGroupDevice
    let lanOnline: Bool
    let canUseSavedRoute: Bool
    let connect: () -> Void

    var body: some View {
        Button(action: connect) {
            HStack(spacing: 12) {
                Image(systemName: "desktopcomputer")
                    .font(.title2)
                VStack(alignment: .leading, spacing: 4) {
                    Text(device.hostName).font(.headline)
                    Text([device.os, device.gpuName, device.resolution].filter { !$0.isEmpty }.joined(separator: " · "))
                        .font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Label(lanOnline ? "局域网在线" : device.online ? "在线" : "离线", systemImage: "circle.fill")
                    .font(.caption)
                    .foregroundStyle(lanOnline || device.online ? Color.green : Color.secondary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.thinMaterial, in: RoundedRectangle(cornerRadius: 13))
        }
        .buttonStyle(.plain)
        .disabled(!(device.online && device.allowDirect) && !canUseSavedRoute)
    }
}
