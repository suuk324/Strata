import CryptoKit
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
    @State private var statusBanner: String?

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
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 10)
                .background(Color.secondary.opacity(0.08))

                if let banner = statusBanner ?? session.fileTransferStatus {
                    HStack(spacing: 8) {
                        Image(systemName: "arrow.up.arrow.down.circle.fill")
                            .foregroundStyle(LumaTheme.brandBlue)
                        Text(banner).font(.caption).lineLimit(2)
                        Spacer()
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
                                    statusBanner = "正在高速下载「\(entry.name)」..."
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
                                            Text(ByteCountFormatter.string(fromByteCount: Int64(entry.size), countStyle: .file))
                                                .font(.caption2)
                                                .foregroundStyle(.secondary)
                                        }
                                    }
                                    Spacer()
                                    Image(systemName: entry.isDir ? "chevron.right" : "arrow.down.circle")
                                        .foregroundStyle(entry.isDir ? Color.secondary : LumaTheme.brandBlue)
                                }
                            }
                        }
                    }
                }
                .listStyle(.plain)
            }
            .navigationTitle("跨端文件传输")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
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
                if newStatus != nil {
                    statusBanner = nil
                }
            }
            .fileImporter(isPresented: $showFileImporter, allowedContentTypes: [.item]) { result in
                if case .success(let url) = result {
                    let accessed = url.startAccessingSecurityScopedResource()
                    defer { if accessed { url.stopAccessingSecurityScopedResource() } }
                    if let data = try? Data(contentsOf: url) {
                        let targetDir = currentPath.isEmpty ? nil : currentPath
                        statusBanner = "正在上传「\(url.lastPathComponent)」(\(ByteCountFormatter.string(fromByteCount: Int64(data.count), countStyle: .file)))..."
                        session.uploadLocalFile(fileName: url.lastPathComponent, data: data, targetDir: targetDir)
                    }
                }
            }
        }
    }
}
