package com.strata.remote

import android.graphics.Bitmap
import android.util.Base64
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.RGBLuminanceSource
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import org.json.JSONArray
import org.json.JSONObject
import java.net.DatagramPacket
import java.net.DatagramSocket
import java.net.InetAddress
import java.net.NetworkInterface
import java.security.MessageDigest
import java.util.Collections

internal fun endpoint(host: String, port: Int): String =
    if (host.contains(':') && !host.startsWith('[')) "[$host]:$port" else "$host:$port"

internal fun decodePairingQr(bitmap: Bitmap): JSONObject {
    require(bitmap.width in 1..2048 && bitmap.height in 1..2048)
    val pixels = IntArray(bitmap.width * bitmap.height)
    bitmap.getPixels(pixels, 0, bitmap.width, 0, 0, bitmap.width, bitmap.height)
    val reader = QRCodeReader()
    var source = RGBLuminanceSource(bitmap.width, bitmap.height, pixels)
    val hints = mapOf(DecodeHintType.TRY_HARDER to true)
    val qr = runCatching { reader.decode(BinaryBitmap(HybridBinarizer(source)), hints) }.getOrElse {
        val rotated = IntArray(pixels.size)
        for (y in 0 until bitmap.height) for (x in 0 until bitmap.width) {
            rotated[x * bitmap.height + (bitmap.height - 1 - y)] = pixels[y * bitmap.width + x]
        }
        source = RGBLuminanceSource(bitmap.height, bitmap.width, rotated)
        reader.decode(BinaryBitmap(HybridBinarizer(source)), hints)
    }
    val data = JSONObject(qr.text)
    require(data.getInt("v") in 1..2)
    val key = Base64.decode(data.getString("identity_pub_b64"), Base64.DEFAULT)
    require(key.size == 32)
    val fingerprint = MessageDigest.getInstance("SHA-256").digest(key)
        .take(8).joinToString("") { "%02X".format(it.toInt() and 0xff) }
    val port = data.getInt("port")
    require(port in 1..65535)
    val ips = data.getJSONArray("ips")
    val hosts = (0 until ips.length()).map { ips.getString(it) }
    val ip = hosts.firstOrNull { it.matches(Regex("[0-9.]+")) && !it.startsWith("127.") }
        ?: hosts.firstOrNull { it.contains(':') && !it.equals("::1") }
        ?: throw IllegalArgumentException("二维码没有可用的设备地址")
    val password = data.getString("pin").trim()
    require(password.isNotEmpty() && password.length <= 128)
    return JSONObject()
        .put("name", data.optString("name", ip))
        .put("address", endpoint(ip, port))
        .put("fingerprint", fingerprint)
        .put("pin", password)
        .put("identity", JSONArray(key.map { it.toInt() and 0xff }))
        .put("device_code", data.optString("device_code").takeIf(String::isNotBlank))
        .put("mac", data.optString("mac_addr").takeIf(String::isNotBlank))
}

internal fun parseWakeMac(value: String): ByteArray {
    val hex = value.trim().replace(":", "").replace("-", "")
    require(hex.matches(Regex("[0-9A-Fa-f]{12}"))) { "请输入 12 位十六进制网卡 MAC" }
    return hex.chunked(2).map { it.toInt(16).toByte() }.toByteArray()
}

internal fun wakeOnLan(mac: ByteArray) {
    require(mac.size == 6)
    val packet = ByteArray(102) { index -> if (index < 6) 0xff.toByte() else mac[(index - 6) % 6] }
    val targets = mutableSetOf(InetAddress.getByName("255.255.255.255"))
    NetworkInterface.getNetworkInterfaces()?.let { interfaces ->
        for (network in Collections.list(interfaces)) {
            if (network.isUp && !network.isLoopback) {
                targets.addAll(network.interfaceAddresses.mapNotNull { it.broadcast })
            }
        }
    }
    DatagramSocket().use { udp ->
        udp.broadcast = true
        val sent = targets.map { runCatching { udp.send(DatagramPacket(packet, packet.size, it, 9)) } }
        check(sent.any { it.isSuccess }) { "当前网络无法发送唤醒包" }
    }
}
