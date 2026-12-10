import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// Strata v3.0 Bidirectional File Transfer Hub (Figma R07a -> Push R07b):
/// - R07a Home: 3 clean entry cards (`从电脑下载` / `上传照片与视频` / `上传本地文件`) + live progress & history list.
/// - R07b Remote Picker (Push): Windows drive & folder breadcrumbs + multi-select checkboxes + fixed bottom download bar.
/// - Preserves 100% of Codex's chunked SHA-256 `FileTransferIO`, pause/resume, and connection generation safety.
struct FileTransferSheet: View {
    @ObservedObject var session: LumaStreamSession
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme

    @State private var showRemotePicker = false
    @State private var showFileImporter = false
    @State private var pendingPhoto: PhotoSelection?
    @State private var statusBanner: String?
    @State private var uploadTargetDir: String? = nil

    private struct PhotoSelection {
        let id = UUID()
        let item: PhotosPickerItem
        let target: String?
        let connectionGeneration: UInt64
    }

    private var photoSelection: Binding<PhotosPickerItem?> {
        Binding(get: { pendingPhoto?.item }, set: { item in
            guard let item = item else {
                pendingPhoto = nil
                return
            }
            guard let generation = session.fileTransferConnectionGeneration else {
                pendingPhoto = nil
                statusBanner = "连接电脑后才能上传相册文件"
                return
            }
            pendingPhoto = PhotoSelection(
                item: item,
                target: uploadTargetDir,
                connectionGeneration: generation
            )
            statusBanner = nil
        })
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    // Active Transfer Status Banner (with Pause/Resume/Cancel)
                    if let banner = pendingPhoto != nil ? "正在从相册读取文件…" : (statusBanner ?? session.fileTransferStatus) {
                        HStack(spacing: 10) {
                            Image(systemName: "arrow.up.arrow.down.circle.fill")
                                .font(.title3)
                                .foregroundStyle(LumaTheme.brandBlue)
                            Text(banner)
                                .font(.caption.weight(.medium))
                                .lineLimit(2)
                            Spacer()
                            if pendingPhoto != nil {
                                Button("取消", role: .cancel) {
                                    pendingPhoto = nil
                                    statusBanner = "已取消相册读取"
                                }
                                .font(.caption.bold())
                            } else {
                                if session.canPauseFileTransfer {
                                    Button(session.fileTransferPaused ? "继续" : "暂停") {
                                        session.toggleFileTransferPause()
                                    }
                                    .font(.caption.bold())
                                }
                                if session.canCancelFileTransfer {
                                    Button("取消", role: .cancel) { session.cancelFileTransfer() }
                                        .font(.caption.bold())
                                }
                            }
                        }
                        .padding(14)
                        .background(LumaTheme.brandBlue.opacity(0.11), in: RoundedRectangle(cornerRadius: 15, style: .continuous))
                    }

                    // UU-Style Default Upload Folder Info Banner
                    let saveDirText = session.hostFileSaveDir.isEmpty ? "电脑端设置的默认接收目录" : session.hostFileSaveDir
                    HStack(spacing: 10) {
                        Image(systemName: "folder.badge.gearshape")
                            .font(.subheadline.weight(.semibold))
                            .foregroundStyle(LumaTheme.brandBlue)
                        Text("上传文件将自动保存至电脑默认接收目录：\(saveDirText)")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                        Spacer(minLength: 0)
                    }
                    .padding(12)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(LumaTheme.border(scheme)))

                    // R07a: 3 Prominent Entry Cards
                    VStack(spacing: 12) {
                        Button {
                            StrataHaptics.light()
                            showRemotePicker = true
                        } label: {
                            entryRowCard(
                                icon: "desktopcomputer.and.arrow.down",
                                title: "从电脑下载文件",
                                subtitle: "浏览 Windows 磁盘目录，支持勾选批量高速下载",
                                tint: LumaTheme.onlineGreen,
                                showChevron: true
                            )
                        }
                        .buttonStyle(.plain)

                        PhotosPicker(selection: photoSelection, matching: .any(of: [.images, .videos]), preferredItemEncoding: .current) {
                            entryRowCard(
                                icon: "photo.on.rectangle.angled",
                                title: "上传相册照片 / 视频到电脑",
                                subtitle: "原画质无损发送至电脑默认保存目录",
                                tint: .purple,
                                showChevron: true
                            )
                        }
                        .disabled(session.canCancelFileTransfer || pendingPhoto != nil)

                        Button {
                            StrataHaptics.light()
                            uploadTargetDir = nil
                            showFileImporter = true
                        } label: {
                            entryRowCard(
                                icon: "doc.badge.arrow.up",
                                title: "上传本机「文件」到电脑",
                                subtitle: "选取 iCloud Drive 或本机任意文档发送给 Windows",
                                tint: LumaTheme.brandBlue,
                                showChevron: true
                            )
                        }
                        .buttonStyle(.plain)
                        .disabled(session.canCancelFileTransfer || pendingPhoto != nil)
                    }

                    // Transfer History & Queue
                    VStack(alignment: .leading, spacing: 10) {
                        Text("传输记录")
                            .font(.subheadline.bold())
                            .foregroundStyle(.secondary)

                        if session.recentFileTransfers.isEmpty {
                            VStack(spacing: 8) {
                                Image(systemName: "tray")
                                    .font(.title2)
                                    .foregroundStyle(.secondary.opacity(0.6))
                                Text("本次会话暂无已完成传输记录")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 28)
                            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(LumaTheme.border(scheme)))
                        } else {
                            VStack(spacing: 0) {
                                ForEach(Array(session.recentFileTransfers.enumerated()), id: \.element.id) { idx, rec in
                                    transferRecordRow(rec)
                                        .padding(.horizontal, 14)
                                        .padding(.vertical, 11)
                                    if idx < session.recentFileTransfers.count - 1 {
                                        Divider().padding(.leading, 48)
                                    }
                                }
                            }
                            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                            .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(LumaTheme.border(scheme)))
                        }
                    }
                }
                .padding(16)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("跨端文件传输")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") {
                        pendingPhoto = nil
                        dismiss()
                    }
                }
            }
            .navigationDestination(isPresented: $showRemotePicker) {
                RemoteFilePickerView(
                    session: session,
                    onUploadHere: { dir in
                        uploadTargetDir = dir
                        showFileImporter = true
                    },
                    onDownloadQueued: {
                        showRemotePicker = false
                    }
                )
            }
            .onChange(of: session.fileTransferStatus) { newStatus in
                if newStatus != nil, pendingPhoto == nil {
                    statusBanner = nil
                }
            }
            .onChange(of: session.fileTransferConnectionGeneration) { generation in
                if let selection = pendingPhoto, selection.connectionGeneration != generation {
                    pendingPhoto = nil
                    statusBanner = "连接已变化，请重新选择相册文件"
                }
            }
            .fileImporter(isPresented: $showFileImporter, allowedContentTypes: [.item]) { result in
                switch result {
                case .success(let url):
                    statusBanner = nil
                    session.uploadLocalFile(url: url, targetDir: uploadTargetDir)
                case .failure(let error):
                    statusBanner = "无法打开文件：\(error.localizedDescription)"
                }
            }
            .task(id: pendingPhoto?.id) { [pendingPhoto] in
                guard let selection = pendingPhoto else { return }
                await importPhoto(selection)
            }
        }
    }

    @MainActor
    private func importPhoto(_ selection: PhotoSelection) async {
        guard isCurrent(selection) else { return }
        do {
            let result = try await selection.item.loadTransferable(type: ImportedPhoto.self)
            guard isCurrent(selection) else { return }
            guard let photo = result else { throw TransferIOError.unreadableSource }
            session.uploadImportedPhoto(
                photo,
                targetDir: selection.target,
                connectionGeneration: selection.connectionGeneration
            )
            statusBanner = nil
        } catch {
            guard isCurrent(selection) else { return }
            statusBanner = "无法读取相册文件：\(error.localizedDescription)"
        }
        pendingPhoto = nil
    }

    @MainActor
    private func isCurrent(_ selection: PhotoSelection) -> Bool {
        !Task.isCancelled && pendingPhoto?.id == selection.id
            && session.fileTransferConnectionGeneration == selection.connectionGeneration
    }

    private func entryRowCard(icon: String, title: String, subtitle: String, tint: Color, showChevron: Bool) -> some View {
        HStack(spacing: 14) {
            ZStack {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(tint.opacity(0.14))
                    .frame(width: 46, height: 46)
                Image(systemName: icon)
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(tint)
            }
            VStack(alignment: .leading, spacing: 3) {
                Text(title)
                    .font(.subheadline.bold())
                    .foregroundStyle(.primary)
                Text(subtitle)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.leading)
            }
            Spacer()
            if showChevron {
                Image(systemName: "chevron.right")
                    .font(.caption.bold())
                    .foregroundStyle(.secondary.opacity(0.7))
            }
        }
        .padding(14)
        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(LumaTheme.border(scheme)))
    }

    private func transferRecordRow(_ rec: FileTransferRecord) -> some View {
        HStack(spacing: 12) {
            Image(systemName: rec.direction == .received ? "arrow.down.circle.fill" : "arrow.up.circle.fill")
                .font(.title3)
                .foregroundStyle(rec.direction == .received ? LumaTheme.onlineGreen : LumaTheme.brandBlue)
            VStack(alignment: .leading, spacing: 2) {
                Text(rec.name)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                Text("\(rec.direction.rawValue) · \(ByteCountFormatter.string(fromByteCount: Int64(clamping: rec.sizeBytes), countStyle: .file))")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Text(rec.timestamp, style: .time)
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
    }
}

/// Figma R07b: Push-Navigated Multi-Select Remote Windows File Browser with Fixed Bottom Download Bar
private struct RemoteFilePickerView: View {
    @ObservedObject var session: LumaStreamSession
    let onUploadHere: (String?) -> Void
    let onDownloadQueued: () -> Void

    @State private var pathStack: [String] = [""]
    @State private var selectedPaths: Set<String> = []

    private var currentPath: String { pathStack.last ?? "" }

    private var selectedFilesCount: Int {
        session.remoteFileEntries.filter { !$0.isDir && selectedPaths.contains($0.path) }.count
    }

    private var selectedTotalBytes: UInt64 {
        session.remoteFileEntries
            .filter { !$0.isDir && selectedPaths.contains($0.path) }
            .reduce(0) { $0 + $1.size }
    }

    var body: some View {
        VStack(spacing: 0) {
            // Path Breadcrumb Bar
            HStack(spacing: 8) {
                if pathStack.count > 1 {
                    Button {
                        StrataHaptics.light()
                        pathStack.removeLast()
                        selectedPaths.removeAll()
                        session.requestFileList(path: currentPath)
                    } label: {
                        HStack(spacing: 3) {
                            Image(systemName: "chevron.left")
                            Text("上级")
                        }
                        .font(.caption.bold())
                        .padding(.horizontal, 9)
                        .padding(.vertical, 5)
                        .background(Color.secondary.opacity(0.14), in: Capsule())
                    }
                    .buttonStyle(.plain)
                }
                Text(currentPath.isEmpty ? "此电脑（磁盘列表）" : currentPath)
                    .font(.caption.monospaced())
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .foregroundStyle(.secondary)
                Spacer()
                if !currentPath.isEmpty {
                    Button {
                        StrataHaptics.light()
                        onUploadHere(nil)
                    } label: {
                        Label("传到默认目录", systemImage: "square.and.arrow.up")
                            .font(.caption.bold())
                            .foregroundStyle(LumaTheme.brandBlue)
                    }
                    .disabled(session.canCancelFileTransfer || session.isLoadingFileList || session.fileListError != nil)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 9)
            .background(Color.secondary.opacity(0.08))

            if let progress = session.fileTransferProgress, let status = session.fileTransferStatus {
                VStack(alignment: .leading, spacing: 5) {
                    HStack {
                        Text(status).font(.caption).lineLimit(2)
                        Spacer()
                        if session.canCancelFileTransfer {
                            Button("取消", role: .cancel) { session.cancelFileTransfer() }
                                .font(.caption.bold())
                        }
                    }
                    ProgressView(value: progress)
                }
                .padding(12)
            }

            List {
                if let error = session.fileListError {
                    Label(error, systemImage: "exclamationmark.circle")
                        .foregroundStyle(.orange)
                } else if session.isLoadingFileList && session.remoteFileEntries.isEmpty {
                    HStack(spacing: 10) {
                        ProgressView()
                        Text("正在读取电脑端目录...").font(.subheadline).foregroundStyle(.secondary)
                    }
                } else if session.remoteFileEntries.isEmpty {
                    Text("此目录为空")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                } else {
                    ForEach(session.remoteFileEntries) { entry in
                        Button {
                            if entry.isDir {
                                StrataHaptics.light()
                                selectedPaths.removeAll()
                                pathStack.append(entry.path)
                                session.requestFileList(path: entry.path)
                            } else {
                                StrataHaptics.selection()
                                if selectedPaths.contains(entry.path) {
                                    selectedPaths.remove(entry.path)
                                } else {
                                    selectedPaths.insert(entry.path)
                                }
                            }
                        } label: {
                            HStack(spacing: 12) {
                                if !entry.isDir {
                                    Image(systemName: selectedPaths.contains(entry.path) ? "checkmark.circle.fill" : "circle")
                                        .font(.title3)
                                        .foregroundStyle(selectedPaths.contains(entry.path) ? LumaTheme.brandBlue : .secondary.opacity(0.55))
                                }
                                Image(systemName: entry.isDir ? "folder.fill" : "doc.fill")
                                    .font(.title3)
                                    .foregroundStyle(entry.isDir ? LumaTheme.brandBlue : .secondary)
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(entry.name)
                                        .font(.subheadline.weight(.medium))
                                        .foregroundStyle(.primary)
                                        .lineLimit(1)
                                    if !entry.isDir {
                                        Text(ByteCountFormatter.string(fromByteCount: Int64(clamping: entry.size), countStyle: .file))
                                            .font(.caption2)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                                Spacer()
                                if entry.isDir {
                                    Image(systemName: "chevron.right")
                                        .font(.caption.bold())
                                        .foregroundStyle(.secondary.opacity(0.6))
                                }
                            }
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
            .listStyle(.plain)

            // Fixed Bottom Multi-Select Download Bar
            HStack(spacing: 12) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(selectedFilesCount > 0 ? "已选 \(selectedFilesCount) 个文件" : "点击文件勾选下载")
                        .font(.subheadline.bold())
                    if selectedFilesCount > 0 {
                        Text("共 \(ByteCountFormatter.string(fromByteCount: Int64(clamping: selectedTotalBytes), countStyle: .file))")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
                Spacer()
                Button {
                    let chosen = session.remoteFileEntries.filter { !$0.isDir && selectedPaths.contains($0.path) }
                    guard !chosen.isEmpty else { return }
                    StrataHaptics.success()
                    session.downloadRemoteFiles(chosen)
                    selectedPaths.removeAll()
                    onDownloadQueued()
                } label: {
                    Label("立即下载", systemImage: "arrow.down.circle.fill")
                        .font(.subheadline.bold())
                        .padding(.horizontal, 18)
                        .padding(.vertical, 10)
                        .background(
                            selectedFilesCount > 0 ? LumaTheme.brandBlue : Color.gray.opacity(0.35),
                            in: Capsule()
                        )
                        .foregroundStyle(.white)
                }
                .disabled(selectedFilesCount == 0)
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 12)
            .background(.ultraThinMaterial)
            .overlay(alignment: .top) { Divider() }
        }
        .navigationTitle("电脑文件")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .primaryAction) {
                Button {
                    session.requestFileList(path: currentPath)
                } label: {
                    Image(systemName: "arrow.clockwise")
                }
            }
        }
        .onAppear {
            session.requestFileList(path: currentPath)
        }
    }
}
