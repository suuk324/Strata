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
                // Path breadcrumb bar
                HStack(spacing: 8) {
                    if pathStack.count > 1 {
                        Button {
                            pathStack.removeLast()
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
                    PhotosPicker(selection: photoSelection, matching: .any(of: [.images, .videos]), preferredItemEncoding: .current) {
                        Image(systemName: "photo.on.rectangle")
                            .accessibilityLabel("从相册上传")
                    }
                    .disabled(session.canPauseFileTransfer)
                    Button {
                        showFileImporter = true
                    } label: {
                        Label("上传文件", systemImage: "square.and.arrow.up")
                            .font(.caption.bold())
                            .padding(.horizontal, 10)
                            .padding(.vertical, 6)
                            .background(LumaTheme.brandBlue, in: Capsule())
                            .foregroundStyle(.white)
                    }
                    .disabled(pendingPhoto != nil)
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Color.secondary.opacity(0.08))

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
                                    pathStack.append(entry.path)
                                    session.requestFileList(path: entry.path)
                                } else {
                                    session.downloadRemoteFile(entry: entry)
                                }
                            } label: {
                                HStack(spacing: 12) {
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
                                    Image(systemName: entry.isDir ? "chevron.right" : "arrow.down.circle")
                                        .foregroundStyle(entry.isDir ? Color.secondary : LumaTheme.brandBlue)
                                }
                            }
                            .disabled(pendingPhoto != nil && !entry.isDir)
                        }
                    }
                }
                .listStyle(.plain)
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
}
