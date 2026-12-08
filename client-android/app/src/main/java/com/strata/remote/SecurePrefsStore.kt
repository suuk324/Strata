package com.strata.remote

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import org.json.JSONArray
import org.json.JSONObject
import java.security.KeyStore
import java.security.SecureRandom
import java.util.UUID
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

data class PersistedSettings(
    val groupCode: String = "",
    val workerUrl: String = StrataProtocolConstants.DEFAULT_WORKER_URL,
    val mqttUrl: String = "",
    val localDeviceId: String = "",
    val ed25519SeedB64: String = "",
    val themePreference: ThemePreference = ThemePreference.SYSTEM,
    val touchMode: TouchControlMode = TouchControlMode.TRACKPAD,
    val aspectMode: AspectScaleMode = AspectScaleMode.FIT,
    val autoMuteHost: Boolean = true,
    val pinchZoomEnabled: Boolean = true,
    val customTurn: CustomTurnConfig = CustomTurnConfig(),
    val onboardingSeen: Boolean = false,
    val manualHistory: List<ManualHostPreset> = emptyList(),
)

data class ManualHostPreset(
    val id: String,
    val label: String,
    val host: String,
    val port: Int,
    val token: String = "",
)

class SecurePrefsStore(context: Context) {
    companion object {
        private const val PREFS_NAME = "strata_v5_prefs"
        private const val KEYSTORE_ALIAS = "StrataV5MasterKey"
        private const val KEY_SECRET_BLOB = "encrypted_secrets_v5"
        private const val KEY_PUBLIC_JSON = "public_settings_v5"
    }

    private val prefs = context.applicationContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    fun load(): PersistedSettings {
        val pubRaw = prefs.getString(KEY_PUBLIC_JSON, null)
        val pubObj = pubRaw?.let { runCatching { JSONObject(it) }.getOrNull() } ?: JSONObject()

        val secRaw = decryptSecretString(prefs.getString(KEY_SECRET_BLOB, null))
        val secObj = secRaw?.let { runCatching { JSONObject(it) }.getOrNull() } ?: JSONObject()

        var seed = secObj.optString("ed25519_seed_b64", "")
        var devId = pubObj.optString("local_device_id", "")
        var needsSave = false
        if (seed.isEmpty()) {
            val rawSeed = ByteArray(32)
            SecureRandom().nextBytes(rawSeed)
            seed = Base64.encodeToString(rawSeed, Base64.NO_WRAP)
            needsSave = true
        }
        if (devId.isEmpty()) {
            devId = "and-${UUID.randomUUID().toString().replace("-", "").take(12)}"
            needsSave = true
        }

        val turnObj = pubObj.optJSONObject("custom_turn")
        val turnUrls = mutableListOf<String>()
        turnObj?.optJSONArray("urls")?.let { arr ->
            for (i in 0 until arr.length()) {
                val u = arr.optString(i, "").trim()
                if (u.isNotEmpty()) turnUrls.add(u)
            }
        }
        val turn = CustomTurnConfig(
            enabled = turnObj?.optBoolean("enabled", false) ?: false,
            urls = turnUrls,
            username = turnObj?.optString("username", "").orEmpty(),
            credential = secObj.optString("turn_credential", ""),
        )

        val historyList = mutableListOf<ManualHostPreset>()
        pubObj.optJSONArray("manual_history")?.let { arr ->
            for (i in 0 until arr.length()) {
                val o = arr.optJSONObject(i) ?: continue
                historyList.add(
                    ManualHostPreset(
                        id = o.optString("id", UUID.randomUUID().toString()),
                        label = o.optString("label", o.optString("host", "")),
                        host = o.optString("host", ""),
                        port = o.optInt("port", 55000),
                        token = secObj.optString("manual_tok_${o.optString("id", "")}", ""),
                    ),
                )
            }
        }

        val rawWorkerUrl = pubObj.optString("worker_url", "")
        val cleanWorkerUrl = StrataProtocolConstants.sanitizeWorkerUrl(rawWorkerUrl)
        if (cleanWorkerUrl != rawWorkerUrl) {
            needsSave = true
        }

        val result = PersistedSettings(
            groupCode = secObj.optString("group_code", ""),
            workerUrl = cleanWorkerUrl,
            mqttUrl = pubObj.optString("mqtt_url", ""),
            localDeviceId = devId,
            ed25519SeedB64 = seed,
            themePreference = ThemePreference.entries.firstOrNull {
                it.id == pubObj.optString("theme", "system")
            } ?: ThemePreference.SYSTEM,
            touchMode = TouchControlMode.entries.firstOrNull {
                it.id == pubObj.optString("touch_mode", "trackpad")
            } ?: TouchControlMode.TRACKPAD,
            aspectMode = AspectScaleMode.entries.firstOrNull {
                it.id == pubObj.optString("aspect_mode", "fit")
            } ?: AspectScaleMode.FIT,
            autoMuteHost = pubObj.optBoolean("auto_mute_host", true),
            pinchZoomEnabled = pubObj.optBoolean("pinch_zoom", true),
            customTurn = turn,
            onboardingSeen = pubObj.optBoolean("onboarding_seen", false),
            manualHistory = historyList,
        )
        if (needsSave) save(result)
        return result
    }

    fun save(settings: PersistedSettings) {
        val secObj = JSONObject().apply {
            put("group_code", settings.groupCode)
            put("ed25519_seed_b64", settings.ed25519SeedB64)
            put("turn_credential", settings.customTurn.credential)
            settings.manualHistory.forEach { preset ->
                if (preset.token.isNotEmpty()) {
                    put("manual_tok_${preset.id}", preset.token)
                }
            }
        }
        val pubObj = JSONObject().apply {
            put("worker_url", StrataProtocolConstants.sanitizeWorkerUrl(settings.workerUrl))
            put("mqtt_url", settings.mqttUrl)
            put("local_device_id", settings.localDeviceId)
            put("theme", settings.themePreference.id)
            put("touch_mode", settings.touchMode.id)
            put("aspect_mode", settings.aspectMode.id)
            put("auto_mute_host", settings.autoMuteHost)
            put("pinch_zoom", settings.pinchZoomEnabled)
            put("onboarding_seen", settings.onboardingSeen)
            put(
                "custom_turn",
                JSONObject().apply {
                    put("enabled", settings.customTurn.enabled)
                    put("urls", JSONArray(settings.customTurn.urls))
                    put("username", settings.customTurn.username)
                },
            )
            put(
                "manual_history",
                JSONArray().apply {
                    settings.manualHistory.take(8).forEach { m ->
                        put(
                            JSONObject().apply {
                                put("id", m.id)
                                put("label", m.label)
                                put("host", m.host)
                                put("port", m.port)
                            },
                        )
                    }
                },
            )
        }
        val encBlob = encryptSecretString(secObj.toString())
        prefs.edit()
            .putString(KEY_PUBLIC_JSON, pubObj.toString())
            .putString(KEY_SECRET_BLOB, encBlob)
            .apply()
    }

    fun resetIdentitySeed(settings: PersistedSettings): PersistedSettings {
        val rawSeed = ByteArray(32)
        SecureRandom().nextBytes(rawSeed)
        val updated = settings.copy(
            ed25519SeedB64 = Base64.encodeToString(rawSeed, Base64.NO_WRAP),
        )
        save(updated)
        return updated
    }

    private fun getOrCreateKey(): SecretKey? {
        return runCatching {
            val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            val existing = ks.getKey(KEYSTORE_ALIAS, null) as? SecretKey
            if (existing != null) return existing
            val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            val spec = KeyGenParameterSpec.Builder(
                KEYSTORE_ALIAS,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build()
            gen.init(spec)
            gen.generateKey()
        }.getOrNull()
    }

    private fun encryptSecretString(plain: String): String {
        val key = getOrCreateKey() ?: return "plain:$plain"
        return runCatching {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.ENCRYPT_MODE, key)
            val iv = cipher.iv
            val ct = cipher.doFinal(plain.toByteArray(Charsets.UTF_8))
            val combined = ByteArray(iv.size + ct.size)
            System.arraycopy(iv, 0, combined, 0, iv.size)
            System.arraycopy(ct, 0, combined, iv.size, ct.size)
            "gcm:" + Base64.encodeToString(combined, Base64.NO_WRAP)
        }.getOrElse { "plain:$plain" }
    }

    private fun decryptSecretString(stored: String?): String? {
        if (stored.isNullOrEmpty()) return null
        if (stored.startsWith("plain:")) return stored.removePrefix("plain:")
        if (!stored.startsWith("gcm:")) return null
        val key = getOrCreateKey() ?: return null
        return runCatching {
            val raw = Base64.decode(stored.removePrefix("gcm:"), Base64.NO_WRAP)
            if (raw.size <= 12) return null
            val iv = raw.copyOfRange(0, 12)
            val ct = raw.copyOfRange(12, raw.size)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
            String(cipher.doFinal(ct), Charsets.UTF_8)
        }.getOrNull()
    }
}
