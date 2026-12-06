import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// Bidirectional Single-UDP ARQ Stream 1 File Transfer Sheet (V5 M6):
/// Browse Windows drives/folders, download files to iPad/iPhone Documents with SHA-256 verification,
/// and upload local iOS Files to the Windows host seamlessly.
struct FileTransferSheet: View {
    @ObservedObject var session: LumaStreamSession
    @Environment(\.dismiss) private var dismiss

    @State private var pathStack: [String] = [""]
    @State private var showFileImporter = false
    @State private var pendingPhoto: PhotoSelection?
    @State private var statusBanner: String?
    @State private var activeSection: FileSection = .browse
    @State private var isSelecting = false
    @State private var selectedPaths: Set<String> = []

    private enum FileSection: String, CaseIterable, Identifiable {
        case browse = "电脑文件"
        case history = "传输记录"
        var id: String { rawValue }
    }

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
                item: item, target: currentPath.isEmpty ? nil : currentPath, connectionGeneration: generation
            )
            statusBanner = nil
        })
    }

    private var currentPath: String {
        pathStack.last ?? ""
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                // Module C3 (R07): Top 3 Primary Action Cards
                HStack(spacing: 10) {
                    PhotosPicker(selection: photoSelection, matching: .any(of: [.images, .videos]), preferredItemEncoding: .current) {
                        actionCard(icon: "photo.on.rectangle.angled", title: "发送照片/视频", tint: .purple)
                    }
                    .disabled(session.canPauseFileTransfer)

                    Button {
                        showFileImporter = true
                    } label: {
                        actionCard(icon: "doc.badge.arrow.up", title: "发送文件", tint: LumaTheme.brandBlue)
                    }
                    .buttonStyle(.plain)
                    .disabled(pendingPhoto != nil)

                    Button {
                        StrataHaptics.selection()
                        activeSection = .browse
                        session.requestFileList(path: currentPath)
                    } label: {
                        actionCard(icon: "arrow.down.doc", title: "从电脑下载", tint: LumaTheme.onlineGreen)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.horizontal, 14)
                .padding(.top, 10)
                .padding(.bottom, 8)

                Picker("页面", selection: $activeSection) {
                    ForEach(FileSection.allCases) { sec in
                        Text(sec.rawValue).tag(sec)
                    }
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 14)
                .padding(.bottom, 8)

                if let banner = pendingPhoto != nil ? "正在从相册读取文件…" : (statusBanner ?? session.fileTransferStatus) {
                    HStack(spacing: 8) {
                        Image(systemName: "arrow.up.arrow.down.circle.fill")
                            .foregroundStyle(LumaTheme.brandBlue)
                        Text(banner).font(.caption).lineLimit(2)
                        Spacer()
                        if pendingPhoto != nil {
                            Button("取消", role: .cancel) {
                                pendingPhoto = nil
                                statusBanner = "已取消相册读取"
                            }
                            .font(.caption)
                        } else if session.canPauseFileTransfer {
                            Button(session.fileTransferPaused ? "继续" : "暂停") {
                                session.toggleFileTransferPause()
                            }
                            .font(.caption)
                            Button("取消", role: .cancel) {
                                session.cancelFileTransfer()
                            }
                            .font(.caption)
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(LumaTheme.brandBlue.opacity(0.10))
                }

                if activeSection == .browse {
                    // Path breadcrumb & multi-select toggle bar
                    HStack(spacing: 8) {
                        if pathStack.count > 1 {
                            Button {
                                pathStack.removeLast()
                                selectedPaths.removeAll()
                                session.requestFileList(path: currentPath)
                            } label: {
                                Image(systemName: "chevron.left")
                                    .font(.caption.bold())
                                    .padding(6)
                                    .background(Color.secondary.opacity(0.15), in: Circle())
                            }
                        }
                        Text(currentPath.isEmpty ? "此电脑（磁盘列表）" : currentPath)
                            .font(.caption.monospaced())
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Spacer()
                        Button(isSelecting ? "完成" : "多选") {
                            StrataHaptics.selection()
                            isSelecting.toggle()
                            if !isSelecting { selectedPaths.removeAll() }
                        }
                        .font(.caption.bold())
                        .foregroundStyle(LumaTheme.brandBlue)
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 8)
                    .background(Color.secondary.opacity(0.08))

                    List {
                        if session.isLoadingFileList && session.remoteFileEntries.isEmpty {
                            HStack(spacing: 10) {
                                ProgressView()
                                Text("正在读取电脑端目录...").font(.subheadline).foregroundStyle(.secondary)
                            }
                        } else if session.remoteFileEntries.isEmpty {
                            Text("此目录为空或无访问权限")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(session.remoteFileEntries) { entry in
                                Button {
                                    if entry.isDir {
                                        selectedPaths.removeAll()
                                        pathStack.append(entry.path)
                                        session.requestFileList(path: entry.path)
                                    } else if isSelecting {
                                        StrataHaptics.selection()
                                        if selectedPaths.contains(entry.path) {
                                            selectedPaths.remove(entry.path)
                                        } else {
                                            selectedPaths.insert(entry.path)
                                        }
                                    } else {
                                        session.downloadRemoteFile(entry: entry)
                                    }
                                } label: {
                                    HStack(spacing: 12) {
                                        if isSelecting && !entry.isDir {
                                            Image(systemName: selectedPaths.contains(entry.path) ? "checkmark.circle.fill" : "circle")
                                                .foregroundStyle(selectedPaths.contains(entry.path) ? LumaTheme.brandBlue : .secondary)
                                                .font(.title3)
                                        }
                                        Image(systemName: entry.isDir ? "folder.fill" : "doc.fill")
                                            .foregroundStyle(entry.isDir ? LumaTheme.brandBlue : .secondary)
                                            .font(.title3)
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
                                        if !isSelecting || entry.isDir {
                                            Image(systemName: entry.isDir ? "chevron.right" : "arrow.down.circle")
                                                .foregroundStyle(entry.isDir ? Color.secondary : LumaTheme.brandBlue)
                                        }
                                    }
                                }
                                .disabled(pendingPhoto != nil && !entry.isDir)
                            }
                        }
                    }
                    .listStyle(.plain)

                    if isSelecting && !selectedPaths.isEmpty {
                        HStack {
                            Text("已选 \(selectedPaths.count) 个文件")
                                .font(.subheadline.weight(.semibold))
                            Spacer()
                            Button {
                                let chosen = session.remoteFileEntries.filter { !$0.isDir && selectedPaths.contains($0.path) }
                                session.downloadRemoteFiles(chosen)
                                selectedPaths.removeAll()
                                isSelecting = false
                            } label: {
                                Label("批量下载", systemImage: "arrow.down.circle.fill")
                                    .font(.subheadline.bold())
                                    .padding(.horizontal, 16)
                                    .padding(.vertical, 9)
                                    .background(LumaTheme.brandBlue, in: Capsule())
                                    .foregroundStyle(.white)
                            }
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 10)
                        .background(.ultraThinMaterial)
                        .overlay(alignment: .top) { Divider() }
                    }
                } else {
                    List {
                        if session.canPauseFileTransfer, let status = session.fileTransferStatus {
                            Section("传输中") {
                                HStack(spacing: 10) {
                                    ProgressView()
                                    Text(status).font(.subheadline)
                                }
                            }
                        }
                        let received = session.recentFileTransfers.filter { $0.direction == .received }
                        if !received.isEmpty {
                            Section("已收（保存到「文件」App）") {
                                ForEach(received) { rec in
                                    transferRecordRow(rec)
                                }
                            }
                        }
                        let sent = session.recentFileTransfers.filter { $0.direction == .sent }
                        if !sent.isEmpty {
                            Section("已发（已传至电脑）") {
                                ForEach(sent) { rec in
                                    transferRecordRow(rec)
                                }
                            }
                        }
                        if !session.canPauseFileTransfer && received.isEmpty && sent.isEmpty {
                            Text("本次会话暂无传输记录，可使用上方快捷按钮发送或下载文件。")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .listStyle(.insetGrouped)
                }
            }
            .navigationTitle("跨端文件传输")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") {
                        pendingPhoto = nil
                        dismiss()
                    }
                }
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
                    session.uploadLocalFile(url: url, targetDir: currentPath.isEmpty ? nil : currentPath)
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
                photo, targetDir: selection.target, connectionGeneration: selection.connectionGeneration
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
        !Task.isCancelled && pendingPhoto?.id == selection.id &&
            session.fileTransferConnectionGeneration == selection.connectionGeneration
    }

    private func actionCard(icon: String, title: String, tint: Color) -> some View {
        VStack(spacing: 6) {
            Image(systemName: icon)
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(tint)
            Text(title)
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(.primary)
                .lineLimit(1)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 11)
        .background(tint.opacity(0.11), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 13, style: .continuous)
                .stroke(tint.opacity(0.24), lineWidth: 0.8)
        )
    }

    private func transferRecordRow(_ rec: FileTransferRecord) -> some View {
        HStack(spacing: 10) {
            Image(systemName: rec.direction == .received ? "arrow.down.circle.fill" : "arrow.up.circle.fill")
                .foregroundStyle(rec.direction == .received ? LumaTheme.onlineGreen : LumaTheme.brandBlue)
            VStack(alignment: .leading, spacing: 2) {
                Text(rec.name)
                    .font(.subheadline.weight(.medium))
                    .lineLimit(1)
                Text(ByteCountFormatter.string(fromByteCount: Int64(clamping: rec.sizeBytes), countStyle: .file))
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
