package com.strata.remote

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteBuffer
import java.security.KeyStore
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal class DeviceBook(context: Context) {
    private val preferences = context.getSharedPreferences("paired_hosts", Context.MODE_PRIVATE)
    private val store by lazy { KeyStore.getInstance("AndroidKeyStore").apply { load(null) } }
    private var persistent = true
    val recoveryNotice: String?
    private val alias = "strata-paired-hosts"
    private val content: JSONObject

    init {
        var notice: String? = null
        content = try {
            store.containsAlias(alias)
            preferences.getString("encrypted", null)?.let(::decrypt)?.also {
                it.getString("id")
                it.getJSONArray("hosts")
            } ?: emptyBook()
        } catch (_: Exception) {
            persistent = runCatching {
                store.deleteEntry(alias)
                check(preferences.edit().remove("encrypted").commit())
            }.isSuccess
            notice = if (persistent) "配对记录已重置，请重新添加设备"
            else "系统安全存储暂不可用，新配对仅在本次运行中保留"
            emptyBook()
        }
        recoveryNotice = notice
    }

    private fun emptyBook() = JSONObject().put("id", UUID.randomUUID().toString()).put("hosts", JSONArray())

    val clientId: String get() = content.getString("id")

    fun hosts(): List<JSONObject> {
        val hosts = content.getJSONArray("hosts")
        return (0 until hosts.length()).map { hosts.getJSONObject(it) }
    }

    fun remember(host: JSONObject) {
        val updated = JSONArray().put(host)
        hosts().asSequence().filter { it.getString("fingerprint") != host.getString("fingerprint") }
            .take(63).forEach { updated.put(it) }
        save(updated)
    }

    fun forget(fingerprint: String) {
        val updated = JSONArray()
        hosts().filter { it.getString("fingerprint") != fingerprint }.forEach { updated.put(it) }
        save(updated)
    }

    private fun save(hosts: JSONArray) {
        if (persistent) {
            val json = JSONObject().put("id", clientId).put("hosts", hosts)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, key(true)) }
            val encrypted = cipher.doFinal(json.toString().encodeToByteArray())
            val stored = byteArrayOf(cipher.iv.size.toByte()) + cipher.iv + encrypted
            check(preferences.edit().putString("encrypted", Base64.encodeToString(stored, Base64.NO_WRAP)).commit()) {
                "配对记录保存失败"
            }
        }
        content.put("hosts", hosts)
    }

    private fun decrypt(value: String): JSONObject {
        val bytes = ByteBuffer.wrap(Base64.decode(value, Base64.NO_WRAP))
        val size = bytes.get().toInt()
        require(size in 12..16 && bytes.remaining() > size) { "配对记录无法读取" }
        val iv = ByteArray(size).also { bytes.get(it) }
        val payload = ByteArray(bytes.remaining()).also { bytes.get(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding").apply {
            init(Cipher.DECRYPT_MODE, key(false), GCMParameterSpec(128, iv))
        }
        return JSONObject(cipher.doFinal(payload).decodeToString())
    }

    private fun key(create: Boolean): SecretKey {
        val saved = store.getKey(alias, null) as? SecretKey
        if (saved != null) return saved
        check(create) { "当前设备无法解锁原配对记录" }
        return KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore").apply {
            init(KeyGenParameterSpec.Builder(
                alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            ).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .build())
        }.generateKey()
    }
}
