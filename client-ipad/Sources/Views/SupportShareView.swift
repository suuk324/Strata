#if STRATA_ASSIST_SHARING
import Combine
import ReplayKit
import SwiftUI
import UIKit

struct SupportShareView: View {
    @ObservedObject var discovery: LanDiscoveryService
    @Environment(\.dismiss) private var dismiss
    @Environment(\.openURL) private var openURL
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.colorScheme) private var scheme
    @State private var status: [String: Any] = [:]
    private let defaults: UserDefaults? = {
        let group = "group.com.strata.assist"
        guard FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group) != nil else { return nil }
        return UserDefaults(suiteName: group)
    }()
    private let refresh = Timer.publish(every: 0.4, on: .main, in: .common).autoconnect()

    private var isSharingActive: Bool { status["address"] != nil }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    VStack(alignment: .leading, spacing: 12) {
                        HStack {
                            Label("屏幕共享", systemImage: "rectangle.on.rectangle")
                                .font(.headline)
                            Spacer()
                            Text(isSharingActive ? "共享中" : "未开始")
                                .font(.caption.weight(.semibold))
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(
                                    (isSharingActive ? LumaTheme.onlineGreen : LumaTheme.brandBlue).opacity(0.14),
                                    in: Capsule()
                                )
                                .foregroundStyle(isSharingActive ? LumaTheme.onlineGreen : LumaTheme.brandBlue)
                        }

                        if defaults == nil {
                            Text("当前安装包无法使用屏幕共享，请确认应用与共享扩展已签名并加入同一 App Group。")
                                .font(.subheadline)
                                .foregroundStyle(LumaTheme.warnAmber)
                        } else {
                            if let message = status["message"] as? String {
                                Text(message)
                                    .font(.subheadline)
                                    .foregroundStyle(.secondary)
                            }
                            if !isSharingActive || discovery.browseStatus != .ready {
                                shareControls
                            }
                        }
                    }
                    .padding(18)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))

                    if discovery.browseStatus == .ready,
                       let pin = status["pin"] as? String,
                       let address = status["address"] as? String,
                       let fingerprint = status["fingerprint"] as? String {
                        VStack(alignment: .leading, spacing: 12) {
                            Text("将本次资料告诉协助人员")
                                .font(.headline)
                            VStack(spacing: 8) {
                                credentialRow(title: "地址", value: address)
                                credentialRow(title: "设备指纹", value: fingerprint)
                                credentialRow(title: "本次验证码", value: pin, highlight: true)
                            }
                            .textSelection(.enabled)
                        }
                        .padding(18)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
                    }

                    if let request = status["request"] as? NSNumber {
                        VStack(alignment: .leading, spacing: 12) {
                            Label("观看请求", systemImage: "person.badge.shield.checkmark")
                                .font(.headline)
                                .foregroundStyle(LumaTheme.brandBlue)
                            Text("\(status["helper"] as? String ?? "协助人员") 请求观看屏幕")
                                .font(.subheadline.weight(.medium))
                            HStack(spacing: 10) {
                                Button {
                                    answer(request, allow: true)
                                } label: {
                                    Text("允许本次观看")
                                        .font(.subheadline.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 11)
                                        .background(
                                            discovery.browseStatus == .ready ? LumaTheme.onlineGreen : Color.gray.opacity(0.35),
                                            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                                        )
                                        .foregroundStyle(.white)
                                }
                                .disabled(discovery.browseStatus != .ready)

                                Button(role: .cancel) {
                                    answer(request, allow: false)
                                } label: {
                                    Text("拒绝")
                                        .font(.subheadline.weight(.semibold))
                                        .frame(maxWidth: .infinity)
                                        .padding(.vertical, 11)
                                        .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                        .foregroundStyle(.primary)
                                }
                            }
                        }
                        .padding(18)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.brandBlue.opacity(0.45), lineWidth: 1.2))
                    }

                    if isSharingActive {
                        Button(role: .destructive) {
                            defaults?.set(true, forKey: "assist.stop")
                        } label: {
                            Label("停止共享", systemImage: "stop.circle.fill")
                                .font(.headline)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 13)
                                .background(LumaTheme.dangerRed.opacity(0.14), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                                .foregroundStyle(LumaTheme.dangerRed)
                        }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.vertical, 14)
            }
            .background(LumaTheme.canvas(scheme).ignoresSafeArea())
            .navigationTitle("共享这台设备")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("完成") { dismiss() } } }
            .onAppear {
                refreshStatus()
                if defaults != nil { discovery.start() }
            }
            .onReceive(refresh) { _ in refreshStatus() }
            .onChange(of: scenePhase) { phase in
                if phase == .active && discovery.browseStatus != .ready {
                    discovery.probeNow()
                }
            }
        }
    }

    private func credentialRow(title: String, value: String, highlight: Bool = false) -> some View {
        HStack {
            Text(title)
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
            Spacer()
            Text(value)
                .font(.system(size: highlight ? 17 : 14, weight: highlight ? .bold : .semibold, design: .monospaced))
                .foregroundStyle(highlight ? LumaTheme.brandBlue : .primary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 10)
        .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
    }

    @ViewBuilder private var shareControls: some View {
        switch discovery.browseStatus {
        case .checking:
            HStack(spacing: 10) {
                ProgressView()
                Text("正在检查本地网络…")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        case .ready:
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text("打开系统共享面板")
                        .font(.subheadline.weight(.semibold))
                    Text("轻点右侧按钮以开始局域网画面共享")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
                Spacer()
                BroadcastPicker().frame(width: 48, height: 48)
            }
            .padding(12)
            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        case .localNetworkDenied:
            VStack(alignment: .leading, spacing: 10) {
                Text("共享需要本地网络权限。请允许系统提示，或在设置中为 Strata 远程开启本地网络。")
                    .font(.subheadline)
                    .foregroundStyle(LumaTheme.warnAmber)
                Button {
                    if let url = URL(string: UIApplication.openSettingsURLString) { openURL(url) }
                } label: {
                    Text("打开设置")
                        .font(.subheadline.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
        case .unavailable:
            VStack(alignment: .leading, spacing: 10) {
                Text("当前无法使用本地网络。连接 Wi-Fi 后重新检查。")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                Button {
                    discovery.probeNow()
                } label: {
                    Text("重新检查")
                        .font(.subheadline.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
        }
    }

    private func refreshStatus() {
        status = defaults?.dictionary(forKey: "assist.status") ?? [:]
    }

    private func answer(_ request: NSNumber, allow: Bool) {
        defaults?.set(["id": request, "allow": allow], forKey: "assist.answer")
    }
}

private struct BroadcastPicker: UIViewRepresentable {
    func makeUIView(context: Context) -> RPSystemBroadcastPickerView {
        let picker = RPSystemBroadcastPickerView(frame: .zero)
        picker.preferredExtension = "com.strata.app.share"
        picker.showsMicrophoneButton = false
        return picker
    }

    func updateUIView(_ uiView: RPSystemBroadcastPickerView, context: Context) {}
}
#endif
