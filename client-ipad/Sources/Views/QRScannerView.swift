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
    private let onScanned: ((PairingQrPayload) -> Void)?
    private let onGroupPayload: ((String, String?) -> Void)?

    init(
        onScanned: ((PairingQrPayload) -> Void)? = nil,
        onGroupPayload: ((String, String?) -> Void)? = nil
    ) {
        self.onScanned = onScanned
        self.onGroupPayload = onGroupPayload
    }

    init(onGroupCode: @escaping (String) -> Void) {
        onScanned = nil
        onGroupPayload = { code, _ in onGroupCode(code) }
    }
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @State private var cameraAuthorization = AVCaptureDevice.authorizationStatus(for: .video)
    @State private var scanCompleted = false

    @State private var torchOn = false
    @State private var selectedPhotoItem: PhotosPickerItem?
    @State private var errorHint: String?
    @State private var scannerResetToken = UUID()

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            if cameraAuthorization == .authorized {
                QRScannerCameraRepresentable(
                    torchOn: $torchOn,
                    resetToken: scannerResetToken,
                    onDecodedText: handleDecodedString
                )
                .ignoresSafeArea()
            }

            // Dark Vignette + Rounded Viewfinder Frame
            GeometryReader { geo in
                let boxSize = min(geo.size.width * 0.68, geo.size.height * 0.55, 260)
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

                    if cameraAuthorization == .authorized {
                        RoundedRectangle(cornerRadius: 22, style: .continuous)
                            .stroke(LumaTheme.brandCyan, lineWidth: 2.5)
                            .frame(width: boxSize, height: boxSize)
                            .shadow(color: LumaTheme.brandCyan.opacity(0.5), radius: 12)
                    } else if cameraAuthorization != .notDetermined {
                        VStack(spacing: 12) {
                            Text("请授予相机权限，或从相册导入二维码")
                                .multilineTextAlignment(.center)
                            if cameraAuthorization == .denied {
                                Button("打开系统设置") {
                                    if let url = URL(string: UIApplication.openSettingsURLString) {
                                        UIApplication.shared.open(url)
                                    }
                                }
                                .buttonStyle(.borderedProminent)
                            }
                        }
                        .foregroundStyle(.white)
                        .padding(24)
                    }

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
                            .disabled(cameraAuthorization != .authorized || AVCaptureDevice.default(for: .video)?.hasTorch != true)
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
                            } else if cameraAuthorization == .authorized {
                                Text("将电脑端「Strata Remote」二维码放入框内")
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
        .task {
            if cameraAuthorization == .notDetermined {
                _ = await AVCaptureDevice.requestAccess(for: .video)
                cameraAuthorization = AVCaptureDevice.authorizationStatus(for: .video)
            }
        }
        .onChange(of: scenePhase) { phase in
            if phase == .active {
                cameraAuthorization = AVCaptureDevice.authorizationStatus(for: .video)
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
        guard !scanCompleted else { return }
        if let data = raw.data(using: .utf8),
           let payload = try? JSONDecoder().decode(PairingQrPayload.self, from: data) {
            if let onScanned {
                scanCompleted = true
                StrataHaptics.success()
                dismiss()
                onScanned(payload)
                return
            }
            if let onGroupPayload {
                if !payload.isTemporaryAssistOnly,
                   let groupCode = payload.groupCode,
                   let validCode = StrataCoreBridge.validatedCode(groupCode) {
                    scanCompleted = true
                    StrataHaptics.success()
                    dismiss()
                    onGroupPayload(
                        validCode,
                        payload.groupWorker.map { StrataGroupQrParser.sanitizeWorkerUrl($0) }
                    )
                    return
                }
                if payload.isTemporaryAssistOnly {
                    StrataHaptics.warning()
                    showTransientError("此为临时远程协助二维码，仅限首页「远程协助」扫描，不能加入设备空间")
                    DispatchQueue.main.asyncAfter(deadline: .now() + 1.2) {
                        scannerResetToken = UUID()
                    }
                    return
                }
            }
        }
        if let onGroupPayload, let payload = StrataCoreBridge.extractGroupPayload(raw) {
            scanCompleted = true
            StrataHaptics.success()
            dismiss()
            onGroupPayload(payload.code, payload.worker)
        } else {
            StrataHaptics.warning()
            showTransientError("不是有效的 Strata 设备二维码，请重新扫描")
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
        uiViewController.onTorchChanged = { actual in
            if torchOn != actual { torchOn = actual }
        }
        uiViewController.setTorch(torchOn)
        uiViewController.rearmIfNeeded(resetToken: resetToken)
    }
}

final class QRScannerController: UIViewController, AVCaptureMetadataOutputObjectsDelegate {
    var onCode: ((String) -> Void)?
    var onTorchChanged: ((Bool) -> Void)?
    private let captureQueue = DispatchQueue(label: "com.strata.qr.capture", qos: .userInitiated)
    private var camera: AVCaptureDevice?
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
        camera = device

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
        captureQueue.async {
            session.startRunning()
        }
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        previewLayer?.frame = view.bounds
        guard let interface = view.window?.windowScene?.interfaceOrientation,
              let orientation = AVCaptureVideoOrientation(rawValue: interface.rawValue),
              let connection = previewLayer?.connection, connection.isVideoOrientationSupported else { return }
        connection.videoOrientation = orientation
    }

    override func viewWillDisappear(_ animated: Bool) {
        super.viewWillDisappear(animated)
        setTorch(false)
        onTorchChanged?(false)
        if let session = captureSession {
            captureQueue.async { session.stopRunning() }
        }
    }

    func setTorch(_ on: Bool) {
        guard let device = camera, device.hasTorch else { return }
        let target: AVCaptureDevice.TorchMode = on ? .on : .off
        guard device.torchMode != target else { return }
        do {
            try device.lockForConfiguration()
            defer { device.unlockForConfiguration() }
            if device.isTorchModeSupported(target) && (!on || device.isTorchAvailable) {
                device.torchMode = target
            }
        } catch {
            // Reflect the actual device state when a route change interrupts the request.
        }
        let actual = device.torchMode == .on
        if actual != on {
            DispatchQueue.main.async { [weak self] in self?.onTorchChanged?(actual) }
        }
    }

    func rearmIfNeeded(resetToken: UUID) {
        guard resetToken != lastResetToken else { return }
        lastResetToken = resetToken
        delivered = false
        if let session = captureSession {
            captureQueue.async {
                if !session.isRunning { session.startRunning() }
            }
        }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject], from connection: AVCaptureConnection) {
        guard !delivered,
              let obj = metadataObjects.first as? AVMetadataMachineReadableCodeObject,
              let val = obj.stringValue else { return }
        delivered = true
        onCode?(val)
    }
}
