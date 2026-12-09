import CoreTransferable
import CryptoKit
import Foundation
import UniformTypeIdentifiers

enum TransferIOError: LocalizedError {
    case sendFailed
    case unsafeName
    case unreadableSource
    case sourceChanged
    case invalidChunk
    case invalidCompletion
    case destinationExists

    var errorDescription: String? {
        switch self {
        case .sendFailed: return "无法将文件消息加入发送队列"
        case .unsafeName: return "文件名无效"
        case .unreadableSource: return "无法打开文件"
        case .sourceChanged: return "源文件在传输中发生变化"
        case .invalidChunk: return "接收的分块偏移或长度有误"
        case .invalidCompletion: return "文件大小或 SHA-256 校验失败"
        case .destinationExists: return "手机上已有同名文件"
        }
    }
}

/// Owned by the stream session's network queue.
final class IncomingFileTransfer {
    let entry: FileEntryInfo
    var id: String?
    private(set) var byteCount: UInt64 = 0
    private let destination: URL
    private let staging: URL
    private let handle: FileHandle
    private var digest = SHA256()

    init(entry: FileEntryInfo) throws {
        let name = entry.name
        guard !name.isEmpty, name != ".", name != "..",
              !name.contains("/"), !name.contains("\\"),
              name.rangeOfCharacter(from: .controlCharacters) == nil else {
            throw TransferIOError.unsafeName
        }
        let fs = FileManager.default
        let documents = try fs.url(for: .documentDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        let destination = documents.appendingPathComponent(name, isDirectory: false)
        guard !fs.fileExists(atPath: destination.path) else { throw TransferIOError.destinationExists }

        let stagingDir = documents.appendingPathComponent(".strata-transfers", isDirectory: true)
        try fs.createDirectory(at: stagingDir, withIntermediateDirectories: true)
        let temp = stagingDir.appendingPathComponent(UUID().uuidString)
        guard fs.createFile(atPath: temp.path, contents: nil) else { throw TransferIOError.unreadableSource }
        do {
            handle = try FileHandle(forWritingTo: temp)
        } catch {
            try? fs.removeItem(at: temp)
            throw error
        }
        self.entry = entry
        self.destination = destination
        staging = temp
    }

    deinit {
        try? handle.close()
        try? FileManager.default.removeItem(at: staging)
    }

    func append(_ chunk: FileChunkMsg) throws {
        guard chunk.offset == byteCount, chunk.dataB64.utf8.count <= 87_384,
              let bytes = Data(base64Encoded: chunk.dataB64), !bytes.isEmpty,
              bytes.count <= 64 * 1024, UInt64(bytes.count) <= entry.size - byteCount else {
            throw TransferIOError.invalidChunk
        }
        try handle.write(contentsOf: bytes)
        digest.update(data: bytes)
        byteCount += UInt64(bytes.count)
    }

    func publish(_ done: FileCompleteMsg) throws {
        let hash = Data(digest.finalize()).hexString
        guard byteCount == entry.size, done.totalSize == byteCount,
              hash.caseInsensitiveCompare(done.sha256Hex) == .orderedSame else {
            throw TransferIOError.invalidCompletion
        }
        try handle.synchronize()
        try handle.close()
        do {
            try FileManager.default.moveItem(at: staging, to: destination)
        } catch let error as CocoaError where error.code == .fileWriteFileExists {
            throw TransferIOError.destinationExists
        }
    }
}

/// Keeps the security scope and any app-owned photo copy alive during the upload.
final class OutgoingFileTransfer {
    let id = UUID().uuidString
    let name: String
    let totalSize: UInt64
    var paused = false
    var cancelRequested = false
    private(set) var byteCount: UInt64 = 0
    private(set) var expectedHash: String?
    private let url: URL
    private let importedPhoto: ImportedPhoto?
    private let scoped: Bool
    private let handle: FileHandle
    private let modificationDate: Date?
    private var digest = SHA256()

    init(url: URL, importedPhoto: ImportedPhoto?) throws {
        let scoped = url.startAccessingSecurityScopedResource()
        do {
            let values = try url.resourceValues(forKeys: [.isRegularFileKey, .fileSizeKey, .contentModificationDateKey])
            guard values.isRegularFile == true, let length = values.fileSize, length >= 0 else {
                throw TransferIOError.unreadableSource
            }
            handle = try FileHandle(forReadingFrom: url)
            totalSize = UInt64(length)
            modificationDate = values.contentModificationDate
        } catch {
            if scoped { url.stopAccessingSecurityScopedResource() }
            throw error
        }
        self.url = url
        self.importedPhoto = importedPhoto
        self.scoped = scoped
        name = url.lastPathComponent
    }

    deinit {
        try? handle.close()
        if scoped { url.stopAccessingSecurityScopedResource() }
    }

    func nextChunk() throws -> FileChunkMsg? {
        guard byteCount < totalSize else { return nil }
        let count = Int(min(totalSize - byteCount, 48 * 1024))
        guard let bytes = try handle.read(upToCount: count), !bytes.isEmpty else {
            throw TransferIOError.sourceChanged
        }
        let chunk = FileChunkMsg(transferId: id, offset: byteCount, dataB64: bytes.base64EncodedString())
        digest.update(data: bytes)
        byteCount += UInt64(bytes.count)
        return chunk
    }

    func completion() throws -> FileCompleteMsg {
        var source = url
        source.removeAllCachedResourceValues()
        let values = try source.resourceValues(forKeys: [.fileSizeKey, .contentModificationDateKey])
        guard values.fileSize == Int(totalSize), values.contentModificationDate == modificationDate else {
            throw TransferIOError.sourceChanged
        }
        let sha = Data(digest.finalize()).hexString
        expectedHash = sha
        return FileCompleteMsg(transferId: id, totalSize: totalSize, sha256Hex: sha, ok: true, error: nil)
    }
}

final class ImportedPhoto: Transferable {
    let url: URL
    private let directory: URL

    private init(url: URL, directory: URL) {
        self.url = url
        self.directory = directory
    }

    deinit {
        try? FileManager.default.removeItem(at: directory)
    }

    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .image) { try ImportedPhoto.importFile($0.file) }
        FileRepresentation(importedContentType: .movie) { try ImportedPhoto.importFile($0.file) }
    }

    private static func importFile(_ source: URL) throws -> ImportedPhoto {
        let fs = FileManager.default
        let directory = fs.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        try fs.createDirectory(at: directory, withIntermediateDirectories: false)
        let url = directory.appendingPathComponent(source.lastPathComponent, isDirectory: false)
        do {
            try fs.copyItem(at: source, to: url)
            return ImportedPhoto(url: url, directory: directory)
        } catch {
            try? fs.removeItem(at: directory)
            throw error
        }
    }
}
