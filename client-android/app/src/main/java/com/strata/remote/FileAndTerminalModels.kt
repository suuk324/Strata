package com.strata.remote

import android.util.Base64
import org.json.JSONObject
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
