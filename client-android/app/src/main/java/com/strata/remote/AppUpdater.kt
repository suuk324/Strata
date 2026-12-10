package com.strata.remote

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.core.content.FileProvider
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

object SemverComparator {
    data class ParsedVersion(
        val major: Int,
        val minor: Int,
        val patch: Int,
        val preRelease: String?,
    ) : Comparable<ParsedVersion> {
        override fun compareTo(other: ParsedVersion): Int {
            if (major != other.major) return major.compareTo(other.major)
            if (minor != other.minor) return minor.compareTo(other.minor)
            if (patch != other.patch) return patch.compareTo(other.patch)
            return when {
                preRelease == null && other.preRelease == null -> 0
                preRelease == null -> 1 // stable > pre-release
                other.preRelease == null -> -1
                else -> comparePreRelease(preRelease, other.preRelease)
            }
        }
    }

    private fun comparePreRelease(a: String, b: String): Int {
        val partsA = a.split('.')
        val partsB = b.split('.')
        val maxLen = maxOf(partsA.size, partsB.size)
        for (i in 0 until maxLen) {
            val pa = partsA.getOrNull(i) ?: return -1
            val pb = partsB.getOrNull(i) ?: return 1
            val na = pa.toIntOrNull()
            val nb = pb.toIntOrNull()
            val cmp = when {
                na != null && nb != null -> na.compareTo(nb)
                na != null -> -1 // numeric identifiers sort below non-numeric
                nb != null -> 1
                else -> pa.compareTo(pb, ignoreCase = true)
            }
            if (cmp != 0) return cmp
        }
        return 0
    }

    fun parse(raw: String): ParsedVersion? {
        val cleaned = raw.trim()
            .removePrefix("v")
            .removePrefix("V")
            .substringBefore('+')
        if (cleaned.isEmpty()) return null
        val dashIdx = cleaned.indexOf('-')
        val core = if (dashIdx >= 0) cleaned.substring(0, dashIdx) else cleaned
        val pre = if (dashIdx >= 0) cleaned.substring(dashIdx + 1).takeIf { it.isNotEmpty() } else null
        val nums = core.split('.')
        if (nums.isEmpty()) return null
        val major = nums.getOrNull(0)?.toIntOrNull() ?: return null
        val minor = nums.getOrNull(1)?.toIntOrNull() ?: 0
        val patch = nums.getOrNull(2)?.toIntOrNull() ?: 0
        return ParsedVersion(major, minor, patch, pre)
    }

    fun isRemoteNewer(remoteVersion: String, currentVersion: String): Boolean {
        val r = parse(remoteVersion) ?: return false
        val c = parse(currentVersion) ?: return false
        return r > c
    }
}

data class AppUpdateRelease(
    val versionName: String,
    val tagName: String,
    val htmlUrl: String,
    val releaseNotes: String,
    val assetName: String,
    val downloadUrl: String,
    val assetSizeBytes: Long,
    val sha256Hex: String?,
) {
    companion object {
        const val LATEST_API_URL = "https://api.github.com/repos/suuk324/StrataRemote/releases/latest"
        const val RELEASES_PAGE_URL = "https://github.com/suuk324/StrataRemote/releases/latest"

        fun normalizeSha256Digest(raw: String?): String? {
            val trimmed = raw?.trim().orEmpty()
            if (trimmed.isEmpty()) return null
            val hex = if (trimmed.startsWith("sha256:", ignoreCase = true)) {
                trimmed.substring(7).trim()
            } else {
                trimmed
            }
            return hex.takeIf { it.length == 64 && it.all { ch -> ch in '0'..'9' || ch in 'a'..'f' || ch in 'A'..'F' } }
                ?.lowercase()
        }

        fun parseLatestReleaseJson(rawJson: String, currentVersion: String): AppUpdateRelease? {
            val obj = runCatching { JSONObject(rawJson) }.getOrNull() ?: return null
            val tagName = obj.optString("tag_name", "").trim()
            if (tagName.isEmpty()) return null
            val remoteVersion = tagName.removePrefix("v").removePrefix("V")
            if (!SemverComparator.isRemoteNewer(remoteVersion, currentVersion)) {
                return null
            }
            val htmlUrl = obj.optString("html_url", RELEASES_PAGE_URL).ifBlank { RELEASES_PAGE_URL }
            val notes = obj.optString("body", "").trim()
            val assets = obj.optJSONArray("assets") ?: return null
            for (i in 0 until assets.length()) {
                val asset = assets.optJSONObject(i) ?: continue
                val name = asset.optString("name", "").trim()
                val matchesAndroidApk = name.startsWith("StrataRemote-Android-", ignoreCase = true) &&
                    name.endsWith(".apk", ignoreCase = true)
                if (!matchesAndroidApk) continue
                val downloadUrl = asset.optString("browser_download_url", "").trim()
                if (downloadUrl.isEmpty()) continue
                val size = asset.optLong("size", -1L)
                val sha = normalizeSha256Digest(asset.optString("digest", ""))
                return AppUpdateRelease(
                    versionName = remoteVersion,
                    tagName = tagName,
                    htmlUrl = htmlUrl,
                    releaseNotes = notes,
                    assetName = name,
                    downloadUrl = downloadUrl,
                    assetSizeBytes = size,
                    sha256Hex = sha,
                )
            }
            return null
        }
    }
}

sealed class AppUpdateState {
    data object Idle : AppUpdateState()
    data object Checking : AppUpdateState()
    data class UpToDate(val currentVersion: String) : AppUpdateState()
    data class Available(val release: AppUpdateRelease) : AppUpdateState()
    data class Downloading(
        val release: AppUpdateRelease,
        val downloadedBytes: Long,
        val totalBytes: Long,
        val progress: Float,
    ) : AppUpdateState()
    data class NeedsInstallPermission(
        val release: AppUpdateRelease,
        val apkFile: File,
    ) : AppUpdateState()
    data class ReadyToInstall(
        val release: AppUpdateRelease,
        val apkFile: File,
    ) : AppUpdateState()
    data class Failed(
        val message: String,
        val fallbackUrl: String = AppUpdateRelease.RELEASES_PAGE_URL,
    ) : AppUpdateState()
}

class AppUpdater(private val context: Context) {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    private val _state = MutableStateFlow<AppUpdateState>(AppUpdateState.Idle)
    val state: StateFlow<AppUpdateState> = _state.asStateFlow()

    @Volatile
    private var startupChecked = false

    fun checkOnStartupOnce(currentVersion: String = BuildConfig.VERSION_NAME) {
        if (startupChecked) return
        startupChecked = true
        checkForUpdates(currentVersion = currentVersion, silent = true)
    }

    fun checkForUpdates(
        currentVersion: String = BuildConfig.VERSION_NAME,
        silent: Boolean = false,
    ) {
        val current = _state.value
        if (current is AppUpdateState.Checking || current is AppUpdateState.Downloading) return
        if (!silent) {
            _state.value = AppUpdateState.Checking
        }

        scope.launch {
            val result = runCatching {
                val conn = (URL(AppUpdateRelease.LATEST_API_URL).openConnection() as HttpURLConnection).apply {
                    connectTimeout = 8_000
                    readTimeout = 8_000
                    setRequestProperty("Accept", "application/vnd.github+json")
                    setRequestProperty("User-Agent", "StrataRemote-Android/${BuildConfig.VERSION_NAME}")
                }
                try {
                    val code = conn.responseCode
                    if (code !in 200..299) {
                        throw IllegalStateException("GitHub API 返回 HTTP $code")
                    }
                    conn.inputStream.bufferedReader(Charsets.UTF_8).use { it.readText() }
                } finally {
                    conn.disconnect()
                }
            }

            result.onSuccess { body ->
                val obj = runCatching { JSONObject(body) }.getOrNull()
                if (obj == null) {
                    if (!silent) {
                        _state.value = AppUpdateState.Failed("更新清单解析失败，请访问 GitHub 发布页查看")
                    }
                    return@onSuccess
                }
                val release = AppUpdateRelease.parseLatestReleaseJson(body, currentVersion)
                if (release != null) {
                    _state.value = AppUpdateState.Available(release)
                } else {
                    val tag = obj.optString("tag_name", "").trim()
                    val ver = tag.removePrefix("v").removePrefix("V")
                    if (tag.isNotEmpty() && SemverComparator.isRemoteNewer(ver, currentVersion)) {
                        if (!silent) {
                            _state.value = AppUpdateState.Failed(
                                message = "发现新版本 $tag，但暂未找到 Android 安装包，请前往 GitHub 手动下载",
                                fallbackUrl = obj.optString("html_url", AppUpdateRelease.RELEASES_PAGE_URL),
                            )
                        }
                    } else if (!silent) {
                        _state.value = AppUpdateState.UpToDate(currentVersion)
                    }
                }
            }.onFailure { err ->
                if (!silent) {
                    _state.value = AppUpdateState.Failed(
                        message = "检查更新失败：${err.message ?: "网络异常"}",
                        fallbackUrl = AppUpdateRelease.RELEASES_PAGE_URL,
                    )
                }
            }
        }
    }

    fun downloadAndInstall(release: AppUpdateRelease) {
        if (_state.value is AppUpdateState.Downloading) return

        val updatesDir = File(context.cacheDir, "updates").apply { mkdirs() }
        val safeName = FilePathGuard.sanitizeFileName(release.assetName).ifBlank { "StrataRemote-Android-update.apk" }
        val finalApk = File(updatesDir, safeName)
        val partApk = File(updatesDir, "$safeName.part")

        // Reuse already downloaded verified APK if present and matches expected SHA/size.
        if (finalApk.exists() && isVerifiedLocalApk(finalApk, release)) {
            triggerInstallOrPermission(release, finalApk)
            return
        }

        _state.value = AppUpdateState.Downloading(
            release = release,
            downloadedBytes = 0L,
            totalBytes = release.assetSizeBytes.coerceAtLeast(0L),
            progress = 0f,
        )

        scope.launch {
            runCatching {
                runCatching { partApk.delete() }
                runCatching { finalApk.delete() }

                val conn = (URL(release.downloadUrl).openConnection() as HttpURLConnection).apply {
                    connectTimeout = 12_000
                    readTimeout = 20_000
                    instanceFollowRedirects = true
                    setRequestProperty("User-Agent", "StrataRemote-Android/${BuildConfig.VERSION_NAME}")
                }
                try {
                    val code = conn.responseCode
                    if (code !in 200..299) {
                        throw IllegalStateException("下载失败 (HTTP $code)")
                    }
                    val total = conn.contentLengthLong.takeIf { it > 0L } ?: release.assetSizeBytes
                    val digest = MessageDigest.getInstance("SHA-256")
                    var downloaded = 0L
                    var lastReportMs = 0L
                    val buf = ByteArray(16 * 1024)
                    conn.inputStream.use { input ->
                        FileOutputStream(partApk).use { output ->
                            while (true) {
                                val read = input.read(buf)
                                if (read <= 0) break
                                output.write(buf, 0, read)
                                digest.update(buf, 0, read)
                                downloaded += read
                                val now = System.currentTimeMillis()
                                if (now - lastReportMs >= 80L || (total > 0L && downloaded >= total)) {
                                    lastReportMs = now
                                    val prog = if (total > 0L) (downloaded.toFloat() / total.toFloat()).coerceIn(0f, 1f) else 0f
                                    _state.value = AppUpdateState.Downloading(
                                        release = release,
                                        downloadedBytes = downloaded,
                                        totalBytes = total.coerceAtLeast(0L),
                                        progress = prog,
                                    )
                                }
                            }
                            output.flush()
                        }
                    }

                    val expectedSha = release.sha256Hex
                    if (expectedSha != null) {
                        val actualSha = digest.digest().joinToString("") { "%02x".format(it) }
                        if (!actualSha.equals(expectedSha, ignoreCase = true)) {
                            runCatching { partApk.delete() }
                            throw IllegalStateException("安装包 SHA-256 校验未通过")
                        }
                    }

                    if (!partApk.renameTo(finalApk)) {
                        partApk.copyTo(finalApk, overwrite = true)
                        runCatching { partApk.delete() }
                    }
                } finally {
                    conn.disconnect()
                }
            }.onSuccess {
                triggerInstallOrPermission(release, finalApk)
            }.onFailure { err ->
                runCatching { partApk.delete() }
                _state.value = AppUpdateState.Failed(
                    message = err.message ?: "下载更新包失败，可尝试通过浏览器打开 GitHub 发布页安装",
                    fallbackUrl = release.htmlUrl,
                )
            }
        }
    }

    private fun isVerifiedLocalApk(file: File, release: AppUpdateRelease): Boolean {
        if (!file.isFile || file.length() <= 0L) return false
        if (release.assetSizeBytes > 0L && file.length() != release.assetSizeBytes) return false
        val expected = release.sha256Hex ?: return true
        val digest = MessageDigest.getInstance("SHA-256")
        file.inputStream().use { fis ->
            val buf = ByteArray(16 * 1024)
            while (true) {
                val n = fis.read(buf)
                if (n <= 0) break
                digest.update(buf, 0, n)
            }
        }
        val actual = digest.digest().joinToString("") { "%02x".format(it) }
        return actual.equals(expected, ignoreCase = true)
    }

    fun retryInstallIfReady() {
        val current = _state.value
        val (release, apk) = when (current) {
            is AppUpdateState.NeedsInstallPermission -> current.release to current.apkFile
            is AppUpdateState.ReadyToInstall -> current.release to current.apkFile
            else -> return
        }
        if (!apk.exists()) {
            _state.value = AppUpdateState.Available(release)
            return
        }
        triggerInstallOrPermission(release, apk)
    }

    fun openInstallPermissionSettings() {
        runCatching {
            val intent = Intent(
                Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:${context.packageName}"),
            ).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
        }
    }

    fun openReleasesPage(url: String = AppUpdateRelease.RELEASES_PAGE_URL) {
        runCatching {
            val target = url.ifBlank { AppUpdateRelease.RELEASES_PAGE_URL }
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(target)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            context.startActivity(intent)
        }
    }

    private fun triggerInstallOrPermission(release: AppUpdateRelease, apkFile: File) {
        val canInstall = runCatching { context.packageManager.canRequestPackageInstalls() }.getOrDefault(false)
        if (!canInstall) {
            _state.value = AppUpdateState.NeedsInstallPermission(release, apkFile)
            return
        }
        _state.value = AppUpdateState.ReadyToInstall(release, apkFile)
        runCatching {
            val contentUri = FileProvider.getUriForFile(
                context,
                "${context.packageName}.fileprovider",
                apkFile,
            )
            val intent = Intent(Intent.ACTION_VIEW).apply {
                setDataAndType(contentUri, "application/vnd.android.package-archive")
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            context.startActivity(intent)
        }.onFailure { err ->
            _state.value = AppUpdateState.Failed(
                message = "无法拉起系统安装器：${err.message ?: "请前往 GitHub 发布页下载"}",
                fallbackUrl = release.htmlUrl,
            )
        }
    }
}
