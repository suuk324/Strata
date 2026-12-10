package com.strata.remote

import android.util.Base64
import org.json.JSONObject
import java.io.File
import java.io.FileInputStream
import java.io.FileOutputStream
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.security.MessageDigest

object FilePathGuard {
    fun sanitizeFileName(raw: String): String {
        val base = raw.replace('\\', '/').substringAfterLast('/').trim()
        if (base.isEmpty() || base == "." || base == "..") return "unnamed.bin"
        return base.replace(Regex("[\\u0000-\\u001F]"), "_")
    }

    fun isSafeRelativePath(path: String): Boolean {
        val normalized = path.replace('\\', '/')
        if (normalized.contains('\u0000')) return false
        return normalized.split('/').none { it == ".." }
    }

    fun formatBytes(bytes: Long): String {
        if (bytes < 1024) return "$bytes B"
        val kb = bytes / 1024.0
        if (kb < 1024) return String.format("%.1f KB", kb)
        val mb = kb / 1024.0
        if (mb < 1024) return String.format("%.1f MB", mb)
        return String.format("%.2f GB", mb / 1024.0)
    }
}

object ImageClipboardProtocol {
    const val CHUNK_RAW_BYTES = 72 * 1024 // <= 96KB base64 per chunk

    fun splitChunks(id: String, rawImageBytes: ByteArray): List<String> {
        if (rawImageBytes.isEmpty()) return emptyList()
        val parts = mutableListOf<ByteArray>()
        var off = 0
        while (off < rawImageBytes.size) {
            val end = minOf(off + CHUNK_RAW_BYTES, rawImageBytes.size)
            parts.add(rawImageBytes.copyOfRange(off, end))
            off = end
        }
        val total = parts.size
        return parts.mapIndexed { idx, chunk ->
            JSONObject().apply {
                put("type", "image_clipboard")
                put("id", id)
                put("index", idx)
                put("total", total)
                put("data_b64", Base64.encodeToString(chunk, Base64.NO_WRAP))
            }.toString()
        }
    }
}

class ImageClipboardReassembler {
    private data class Bucket(
        val total: Int,
        val chunks: Array<ByteArray?>,
        var received: Int = 0,
    )

    private val buckets = LinkedHashMap<String, Bucket>(4)

    fun feed(id: String, index: Int, total: Int, bytes: ByteArray): ByteArray? {
        if (total <= 0 || total > 512 || index !in 0 until total) return null
        val bucket = buckets.getOrPut(id) { Bucket(total, arrayOfNulls(total)) }
        if (bucket.total != total) return null
        if (bucket.chunks[index] == null) {
            bucket.chunks[index] = bytes
            bucket.received++
        }
        if (bucket.received < bucket.total) return null
        buckets.remove(id)
        val totalBytes = bucket.chunks.sumOf { it?.size ?: 0 }
        val merged = ByteArray(totalBytes)
        var pos = 0
        for (part in bucket.chunks) {
            if (part == null) return null
            System.arraycopy(part, 0, merged, pos, part.size)
            pos += part.size
        }
        return merged
    }
}

object WolMagicPacket {
    fun parseMacBytes(macAddr: String): ByteArray? {
        val hex = macAddr.trim().replace(":", "").replace("-", "").replace(".", "")
        if (hex.length != 12) return null
        val bytes = ByteArray(6)
        for (i in 0 until 6) {
            val v = hex.substring(i * 2, i * 2 + 2).toIntOrNull(16) ?: return null
            bytes[i] = v.toByte()
        }
        return bytes
    }

    fun buildPacket(macAddr: String): ByteArray? {
        val mac = parseMacBytes(macAddr) ?: return null
        val packet = ByteArray(6 + 16 * 6)
        for (i in 0 until 6) packet[i] = 0xFF.toByte()
        for (r in 0 until 16) {
            System.arraycopy(mac, 0, packet, 6 + r * 6, 6)
        }
        return packet
    }

    fun sendMagicPacket(macAddr: String, lanIps: List<String>): Boolean {
        val payload = buildPacket(macAddr) ?: return false
        return runCatching {
            DatagramSocket().use { sock ->
                sock.broadcast = true
                val targets = mutableListOf("255.255.255.255")
                lanIps.forEach { ip ->
                    val segs = ip.split('.')
                    if (segs.size == 4) {
                        targets.add("${segs[0]}.${segs[1]}.${segs[2]}.255")
                    }
                }
                targets.distinct().forEach { addr ->
                    runCatching {
                        val target = InetAddress.getByName(addr)
                        sock.send(DatagramPacket(payload, payload.size, target, 9))
                        sock.send(DatagramPacket(payload, payload.size, target, 7))
                    }
                }
            }
            true
        }.getOrDefault(false)
    }
}

sealed class QrJoinPayload {
    data class GroupSpace(val code: String, val workerUrl: String?, val mqttUrl: String?) : QrJoinPayload()
    data class AssistCode(val code: String, val pin: String) : QrJoinPayload()
    data class TemporaryHostAssist(
        val hostId: String,
        val deviceCode: String,
        val name: String,
        val ips: List<String>,
        val port: Int,
        val pin: String,
        val identityPubB64: String,
    ) : QrJoinPayload()
    data class LegacyAndroidAssist(val host: String, val port: Int, val fp: String, val pin: String) : QrJoinPayload()
}

object RecoveryQrParser {
    private val groupCodeRegex = Regex("^STRATA-GRP-[A-Za-z0-9_-]{43}$")
    private val assist9Regex = Regex("^\\d{9}$")

    fun parse(rawInput: String): QrJoinPayload? {
        val raw = rawInput.trim()
        if (raw.isEmpty()) return null

        // Case-sensitive Base64URL secret: NEVER call .uppercase() on STRATA-GRP-...
        if (groupCodeRegex.matches(raw)) {
            return QrJoinPayload.GroupSpace(raw, null, null)
        }

        // JSON payload: exported recovery {"code":"STRATA-GRP-...","worker":"..."} or
        // one-time TemporaryHostAssist PairingQrPayload or LegacyAndroidAssist
        if (raw.startsWith("{")) {
            val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return null
            val assistOnly = obj.optBoolean("assist_only", false)
            val groupCode = obj.optString("code", obj.optString("group_code", "")).trim()
            if (!assistOnly && groupCodeRegex.matches(groupCode)) {
                val hasWorkerKey = obj.has("worker") || obj.has("group_worker")
                val rawWorker = if (obj.has("worker")) {
                    obj.optString("worker", "")
                } else {
                    obj.optString("group_worker", "")
                }
                val cleanWorker = if (hasWorkerKey) StrataProtocolConstants.sanitizeWorkerUrl(rawWorker) else null
                val cleanMqtt = obj.optString("mqtt", "").trim().ifEmpty { null }
                return QrJoinPayload.GroupSpace(groupCode, cleanWorker, cleanMqtt)
            }
            val cleanCode = obj.optString("device_code", "").filter { it.isDigit() }
            val pin = obj.optString("pin", "").trim()
            val ipsArr = obj.optJSONArray("ips")
            val ips = mutableListOf<String>()
            if (ipsArr != null) {
                for (i in 0 until ipsArr.length()) {
                    val v = ipsArr.optString(i, "").trim()
                    if (v.isNotEmpty()) ips.add(v)
                }
            }
            val identityPubB64 = obj.optString("identity_pub_b64", "").trim()
            if (pin.isNotEmpty() && (assistOnly || assist9Regex.matches(cleanCode) || (ips.isNotEmpty() && identityPubB64.isNotEmpty()))) {
                val hostId = obj.optString("host_id", "").trim()
                val name = obj.optString("name", obj.optString("host_name", "")).trim()
                val rawPort = obj.optInt("port", 55000)
                val port = if (rawPort in 1..65535) rawPort else 55000
                return QrJoinPayload.TemporaryHostAssist(
                    hostId = hostId,
                    deviceCode = cleanCode,
                    name = name,
                    ips = ips,
                    port = port,
                    pin = pin,
                    identityPubB64 = identityPubB64,
                )
            }
            val host = obj.optString("host", obj.optString("address", ""))
            val port = obj.optInt("port", 0)
            val fp = obj.optString("fp", obj.optString("fingerprint", ""))
            if (host.isNotEmpty() && fp.length >= 8 && pin.isNotEmpty()) {
                val targetHost = if (port > 0 && !host.contains(":")) host else host.substringBefore(":")
                val targetPort = if (port > 0) port else host.substringAfter(":", "0").toIntOrNull() ?: 55000
                return QrJoinPayload.LegacyAndroidAssist(targetHost, targetPort, fp, pin)
            }
        }

        if (raw.startsWith("strata://", ignoreCase = true) || raw.startsWith("luma://", ignoreCase = true)) {
            val query = raw.substringAfter('?', "")
            val authorityPath = raw.substringAfter("://", "").substringBefore('?')
            val action = authorityPath.substringBefore('/').lowercase()
            val params = parseQueryParams(query)
            if (action == "join" || params.containsKey("code") || params.containsKey("group_code")) {
                val code = (params["code"] ?: params["group_code"]).orEmpty().trim()
                if (groupCodeRegex.matches(code)) {
                    val hasWorker = params.containsKey("worker") || params.containsKey("group_worker")
                    val worker = if (hasWorker) {
                        StrataProtocolConstants.sanitizeWorkerUrl(params["worker"] ?: params["group_worker"])
                    } else {
                        null
                    }
                    val mqtt = params["mqtt"]?.trim()?.ifEmpty { null }
                    return QrJoinPayload.GroupSpace(code, worker, mqtt)
                }
            }
            if (action == "assist") {
                val code = params["id"]?.trim().orEmpty()
                val pin = params["pin"]?.trim().orEmpty()
                if (assist9Regex.matches(code.replace("-", "")) && pin.isNotEmpty()) {
                    return QrJoinPayload.AssistCode(code.replace("-", ""), pin)
                }
            }
        }
        return null
    }

    private fun parseQueryParams(query: String): Map<String, String> {
        if (query.isEmpty()) return emptyMap()
        val map = LinkedHashMap<String, String>()
        for (pair in query.split('&')) {
            if (pair.isEmpty()) continue
            val idx = pair.indexOf('=')
            val key = decodePct(if (idx >= 0) pair.substring(0, idx) else pair)
            val value = if (idx >= 0) decodePct(pair.substring(idx + 1)) else ""
            map[key] = value
        }
        return map
    }

    private fun decodePct(s: String): String =
        runCatching { java.net.URLDecoder.decode(s, "UTF-8") }.getOrDefault(s)

    fun sha256Hex(bytes: ByteArray): String {
        val digest = MessageDigest.getInstance("SHA-256").digest(bytes)
        return digest.joinToString("") { "%02x".format(it) }
    }
}

/**
 * Resumable `.part` file download writer that preserves partially received bytes across
 * network handoffs (`RECONNECTING -> CONNECTED`) and app restarts, resuming by `offset`.
 */
class ResumablePartDownload private constructor(
    var transferId: String,
    val remotePath: String,
    val fileName: String,
    val partFile: File,
    val metaFile: File,
    val targetFile: File,
    private var out: FileOutputStream,
    private val digest: MessageDigest,
    receivedBytes: Long,
    val totalBytes: Long,
) {
    var receivedBytes: Long = receivedBytes
        private set

    fun buildDownloadReqJson(newTransferId: String = transferId): JSONObject {
        transferId = newTransferId
        return JSONObject().apply {
            put("type", "file_download_req")
            put("transfer_id", newTransferId)
            put("remote_path", remotePath)
            put("offset", receivedBytes)
        }
    }

    fun appendChunk(offset: Long, data: ByteArray): Boolean {
        if (data.isEmpty()) {
            return totalBytes == 0L && offset == 0L && receivedBytes == 0L
        }
        if (offset != receivedBytes) return false
        if (totalBytes >= 0L && receivedBytes + data.size > totalBytes) return false
        out.write(data)
        out.flush()
        digest.update(data)
        receivedBytes += data.size
        return true
    }

    fun finishAndPublish(ok: Boolean, expectedShaHex: String): Pair<Boolean, String?> {
        runCatching { out.flush() }
        runCatching { out.close() }
        if (!ok) {
            return false to null
        }
        val actualSha = digest.digest().joinToString("") { "%02x".format(it) }
        val shaMatch = expectedShaHex.isEmpty() || expectedShaHex.equals(actualSha, ignoreCase = true)
        if (!shaMatch) {
            runCatching { partFile.delete() }
            runCatching { metaFile.delete() }
            return false to "SHA-256 校验未通过"
        }
        runCatching { metaFile.delete() }
        val finalTarget = resolveUniqueTarget(targetFile)
        if (partFile.renameTo(finalTarget)) {
            return true to finalTarget.absolutePath
        }
        val copied = runCatching {
            partFile.copyTo(finalTarget, overwrite = true)
            partFile.delete()
            true
        }.getOrDefault(false)
        return if (copied) {
            true to finalTarget.absolutePath
        } else {
            false to "保存下载文件失败"
        }
    }

    fun closeQuietly() {
        runCatching { out.flush() }
        runCatching { out.close() }
    }

    fun abortAndDelete() {
        closeQuietly()
        runCatching { partFile.delete() }
        runCatching { metaFile.delete() }
    }

    private fun resolveUniqueTarget(preferred: File): File {
        if (!preferred.exists()) return preferred
        val name = preferred.name
        val dot = name.lastIndexOf('.')
        val stem = if (dot > 0) name.substring(0, dot) else name
        val ext = if (dot > 0) name.substring(dot) else ""
        for (i in 1..99) {
            val candidate = File(preferred.parentFile, "$stem ($i)$ext")
            if (!candidate.exists()) return candidate
        }
        return preferred
    }

    companion object {
        fun openOrResume(
            transferId: String,
            stagingDir: File,
            targetDir: File,
            remotePath: String,
            fileName: String,
            totalBytes: Long,
        ): ResumablePartDownload? {
            if (!stagingDir.exists()) stagingDir.mkdirs()
            if (!targetDir.exists()) targetDir.mkdirs()
            val safeName = FilePathGuard.sanitizeFileName(fileName)
            val partFile = File(stagingDir, "$safeName.part")
            val metaFile = File(stagingDir, "$safeName.part.meta")
            val targetFile = File(targetDir, safeName)
            val digest = MessageDigest.getInstance("SHA-256")

            var resumeOffset = 0L
            if (partFile.exists() && metaFile.exists()) {
                val meta = runCatching { JSONObject(metaFile.readText(Charsets.UTF_8)) }.getOrNull()
                val sameRemote = meta?.optString("remote_path") == remotePath
                val sameSize = meta?.optLong("total_size", -1L) == totalBytes
                val existingLen = partFile.length()
                if (sameRemote && sameSize && totalBytes > 0L && existingLen in 1 until totalBytes) {
                    val hashed = runCatching {
                        val buf = ByteArray(64 * 1024)
                        FileInputStream(partFile).use { fis ->
                            var remaining = existingLen
                            while (remaining > 0) {
                                val n = fis.read(buf, 0, minOf(buf.size.toLong(), remaining).toInt())
                                if (n <= 0) break
                                digest.update(buf, 0, n)
                                remaining -= n
                            }
                        }
                        true
                    }.getOrDefault(false)
                    if (hashed) {
                        resumeOffset = existingLen
                    }
                }
            }

            if (resumeOffset == 0L) {
                runCatching { partFile.delete() }
                runCatching {
                    metaFile.writeText(
                        JSONObject().apply {
                            put("remote_path", remotePath)
                            put("total_size", totalBytes)
                        }.toString(),
                        Charsets.UTF_8,
                    )
                }
            }

            val out = runCatching { FileOutputStream(partFile, resumeOffset > 0L) }.getOrNull() ?: return null
            return ResumablePartDownload(
                transferId = transferId,
                remotePath = remotePath,
                fileName = safeName,
                partFile = partFile,
                metaFile = metaFile,
                targetFile = targetFile,
                out = out,
                digest = digest,
                receivedBytes = resumeOffset,
                totalBytes = totalBytes,
            )
        }
    }
}

/**
 * Tracks resumable upload progress and in-flight ACK offsets across network switches.
 */
class ResumableUploadTracker(
    var transferId: String,
    val fileName: String,
    val remoteDir: String,
    val totalSize: Long,
) {
    var ackedBytes: Long = 0L
    var sentBytes: Long = 0L
    var waitingForInit: Boolean = false
    var needsResume: Boolean = true
    var paused: Boolean = false
    var cancelled: Boolean = false
    val pendingAckOffsets: LinkedHashSet<Long> = LinkedHashSet()
    private val pendingStartToEnd: LinkedHashMap<Long, Long> = LinkedHashMap()

    fun buildInitJson(): JSONObject {
        waitingForInit = true
        needsResume = false
        pendingAckOffsets.clear()
        pendingStartToEnd.clear()
        pendingAckOffsets.add(ackedBytes)
        return JSONObject().apply {
            put("type", "file_upload_init")
            put("transfer_id", transferId)
            put("file_name", fileName)
            if (remoteDir.isNotBlank()) {
                put("target_dir", remoteDir)
            }
            put("total_size", totalSize)
            put("offset", ackedBytes)
        }
    }

    fun onChunkSent(startOffset: Long, chunkLen: Int): Long {
        val endOffset = (startOffset + chunkLen.coerceAtLeast(0)).coerceAtMost(totalSize.coerceAtLeast(startOffset))
        pendingStartToEnd[startOffset] = endOffset
        pendingAckOffsets.add(endOffset)
        if (endOffset > sentBytes) {
            sentBytes = endOffset
        }
        return endOffset
    }

    /**
     * Handles a confirmed [ackedEndOffset] (cumulative chunk end offset `offset + chunkLen`,
     * or `ackedBytes` for `file_upload_init` ACK). Clears all pending chunks up to [ackedEndOffset].
     */
    fun onAck(ackedEndOffset: Long): Boolean {
        var removed = false
        val iter = pendingAckOffsets.iterator()
        while (iter.hasNext()) {
            if (iter.next() <= ackedEndOffset) {
                iter.remove()
                removed = true
            }
        }
        val mapIter = pendingStartToEnd.entries.iterator()
        while (mapIter.hasNext()) {
            if (mapIter.next().value <= ackedEndOffset) {
                mapIter.remove()
            }
        }
        if (ackedEndOffset > ackedBytes) {
            ackedBytes = ackedEndOffset
        }
        waitingForInit = false
        return removed || ackedEndOffset == ackedBytes
    }

    /**
     * Resolves Host `file_chunk_ack` wire offsets (where Host sends chunk start offset on data
     * chunks or resume offset on init ACK) into end-offset calls to [onAck].
     */
    fun onHostChunkAck(wireOffset: Long): Boolean {
        if (waitingForInit && wireOffset == ackedBytes) {
            return onAck(wireOffset)
        }
        val mappedEnd = pendingStartToEnd[wireOffset]
        return onAck(mappedEnd ?: wireOffset)
    }

    fun prepareReconnectResume(newTransferId: String = transferId) {
        transferId = newTransferId
        waitingForInit = false
        needsResume = true
        pendingAckOffsets.clear()
        pendingStartToEnd.clear()
        sentBytes = ackedBytes
    }
}
