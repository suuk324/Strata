import AVFoundation
import CoreImage
import PhotosUI
import SwiftUI
import UIKit

/// Commercial-grade QR Scanner Sheet:
/// - Clean scanning reticle & dimmed vignette
/// - Flashlight toggle + Photo Library QR import (`PHPickerViewController` + `CIDetector`)
/// - Graceful invalid-QR toast & auto re-arm (never gets stuck permanently after a bad QR)
struct QRScannerSheet: View {
    let onScanned: (PairingQrPayload) -> Void
    @Environment(\.dismiss) private var dismiss

    @State private var torchOn = false
    @State private var selectedPhotoItem: PhotosPickerItem?
    @State private var errorHint: String?
    @State private var scannerResetToken = UUID()

    var body: some View {
        ZStack {
            QRScannerCameraRepresentable(
                torchOn: $torchOn,
                resetToken: scannerResetToken,
                onDecodedText: handleDecodedString
            )
            .ignoresSafeArea()

            // Dark Vignette + Rounded Viewfinder Frame
            GeometryReader { geo in
                let boxSize = min(geo.size.width * 0.68, 260)
                ZStack {
                    Color.black.opacity(0.55)
                        .mask(
                            Rectangle()
                                .overlay(
                                    RoundedRectangle(cornerRadius: 22, style: .continuous)
                                        .frame(width: boxSize, height: boxSize)
                                        .blendMode(.destinationOut)
                                )
                        )
                        .compositingGroup()
                        .ignoresSafeArea()

                    RoundedRectangle(cornerRadius: 22, style: .continuous)
                        .stroke(LumaTheme.brandCyan, lineWidth: 2.5)
                        .frame(width: boxSize, height: boxSize)
                        .shadow(color: LumaTheme.brandCyan.opacity(0.5), radius: 12)

                    VStack {
                        HStack {
                            Button {
                                dismiss()
                            } label: {
                                Image(systemName: "xmark")
                                    .font(.system(size: 16, weight: .bold))
                                    .foregroundStyle(.white)
                                    .frame(width: 44, height: 44)
                                    .background(Color.black.opacity(0.45), in: Circle())
                            }
                            Spacer()
                            Button {
                                StrataHaptics.light()
                                torchOn.toggle()
                            } label: {
                                Image(systemName: torchOn ? "flashlight.on.fill" : "flashlight.off.fill")
                                    .font(.system(size: 16, weight: .semibold))
                                    .foregroundStyle(torchOn ? LumaTheme.brandCyan : .white)
                                    .frame(width: 44, height: 44)
                                    .background(Color.black.opacity(0.45), in: Circle())
                            }
                        }
                        .padding(.horizontal, 20)
                        .padding(.top, max(16, geo.safeAreaInsets.top + 8))

                        Spacer()

                        VStack(spacing: 12) {
                            if let hint = errorHint {
                                Text(hint)
                                    .font(.caption.bold())
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 14)
                                    .padding(.vertical, 8)
                                    .background(LumaTheme.dangerRed.opacity(0.88), in: Capsule())
                            } else {
                                Text("将电脑端「叠境」二维码放入框内")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.white)
                            }

                            PhotosPicker(selection: $selectedPhotoItem, matching: .images) {
                                Label("从相册导入二维码", systemImage: "photo.on.rectangle")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 18)
                                    .padding(.vertical, 11)
                                    .background(.ultraThinMaterial, in: Capsule())
                                    .environment(\.colorScheme, .dark)
                            }
                        }
                        .padding(.bottom, max(32, geo.safeAreaInsets.bottom + 20))
                    }
                }
            }
        }
        .onChange(of: selectedPhotoItem) { item in
            guard let item else { return }
            Task {
                if let data = try? await item.loadTransferable(type: Data.self),
                   let ciImage = CIImage(data: data),
                   let detector = CIDetector(ofType: CIDetectorTypeQRCode, context: nil, options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]),
                   let features = detector.features(in: ciImage) as? [CIQRCodeFeature],
                   let msg = features.compactMap({ $0.messageString }).first {
                    await MainActor.run {
                        handleDecodedString(msg)
                    }
                } else {
                    await MainActor.run {
                        showTransientError("未在所选图片中识别到有效二维码")
                    }
                }
                await MainActor.run {
                    selectedPhotoItem = nil
                }
            }
        }
    }

    private func handleDecodedString(_ raw: String) {
        if let data = raw.data(using: .utf8),
           let payload = try? JSONDecoder().decode(PairingQrPayload.self, from: data) {
            StrataHaptics.success()
            onScanned(payload)
            dismiss()
        } else {
            StrataHaptics.warning()
            showTransientError("不是有效的叠境设备二维码，请重新扫描")
            DispatchQueue.main.asyncAfter(deadline: .now() + 1.0) {
                scannerResetToken = UUID()
            }
        }
    }

    private func showTransientError(_ msg: String) {
        errorHint = msg
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.4) {
            if errorHint == msg { errorHint = nil }
        }
    }
}

private struct QRScannerCameraRepresentable: UIViewControllerRepresentable {
    @Binding var torchOn: Bool
    let resetToken: UUID
    let onDecodedText: (String) -> Void

    func makeUIViewController(context: Context) -> QRScannerController {
        let vc = QRScannerController()
        vc.onCode = onDecodedText
        return vc
    }

    func updateUIViewController(_ uiViewController: QRScannerController, context: Context) {
        uiViewController.onCode = onDecodedText
        uiViewController.setTorch(torchOn)
        uiViewController.rearmIfNeeded(resetToken: resetToken)
    }
}

final class QRScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onCode: ((String) -> Void)?
    private var captureSession: AVCaptureSession?
    private var previewLayer: AVCaptureVideoPreviewLayer?
    private var delivered = false
    private var lastResetToken = UUID()

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black

        let session = AVCaptureSession()
        guard let device = AVCaptureDevice.default(for: .video),
              let input = try? AVCaptureDeviceInput(device: device),
              session.canAddInput(input) else {
            return
        }
        session.addInput(input)

        let output = AVCaptureMetadataOutput()
        guard session.canAddOutput(output) else { return }
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        output.metadataObjectTypes = [.qr]

        let preview = AVCaptureVideoPreviewLayer(session: session)
        preview.frame = view.layer.bounds
        preview.videoGravity = .resizeAspectFill
        view.layer.addSublayer(preview)

        self.captureSession = session
        self.previewLayer = preview
        DispatchQueue.global(qos: .userInitiated).async {
            session.startRunning()
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        captureSession?.stopRunning()
    }

    func setTorch(_ on: Bool) {
        guard let device = AVCaptureDevice.default(for: .video), device.hasTorch else { return }
        try? device.lockForConfiguration()
        device.torchMode = on ? .on : .off
        device.unlockForConfiguration()
    }

    func rearmIfNeeded(resetToken: UUID) {
        guard resetToken != lastResetToken else { return }
        lastResetToken = resetToken
        delivered = false
        if let session = captureSession, !session.isRunning {
            DispatchQueue.global(qos: .userInitiated).async {
                session.startRunning()
            }
        }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject], from connection: AVCaptureConnection) {
        guard !delivered,
              let obj = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
              let val = obj.stringValue else { return }
        delivered = true
        captureSession?.stopRunning()
        onCode?(val)
    }
}
