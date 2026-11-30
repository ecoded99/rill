package app.rill.viewer

import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest

private const val github = "https://api.github.com/repos/ecoded99/rill"
private const val apkType = "application/vnd.android.package-archive"
private const val apkLimit = 128L * 1024 * 1024
private val releaseVersion = Regex("v(\\d+)\\.(\\d+)\\.(\\d+)")
private val digestPattern = Regex("sha256:[0-9a-f]{64}")

internal data class AndroidUpdate(val version: String, val id: Long, val size: Long, val digest: String)

internal fun androidUpdate(release: JSONObject, installedVersion: String): AndroidUpdate? {
    fun parts(tag: String): List<Int> = releaseVersion.matchEntire(tag)?.groupValues?.drop(1)
        ?.map { it.toInt() } ?: throw IOException("GitHub returned an invalid release version.")
    val tag = release.getString("tag_name")
    val current = parts("v$installedVersion")
    val next = parts(tag)
    val comparison = next.zip(current).firstOrNull { (a, b) -> a != b } ?: return null
    if (comparison.first < comparison.second) return null
    val assets = release.getJSONArray("assets")
    val asset = (0 until assets.length()).map(assets::getJSONObject)
        .singleOrNull { it.optString("name") == "Rill-Android.apk" && it.optString("state") == "uploaded" }
        ?: throw IOException("The release is missing its Android APK.")
    val size = asset.getLong("size")
    val digest = asset.getString("digest")
    val id = asset.getLong("id")
    if (id <= 0 || size !in 1L..apkLimit || !digestPattern.matches(digest)) {
        throw IOException("GitHub returned invalid Android download information.")
    }
    return AndroidUpdate(tag.removePrefix("v"), id, size, digest.removePrefix("sha256:"))
}

private fun <T> githubRequest(path: String, token: String, accept: String, read: (InputStream) -> T): T {
    var url = URL(github + path)
    repeat(5) {
        val connection = url.openConnection() as HttpURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.connectTimeout = 15_000
            connection.readTimeout = 30_000
            connection.setRequestProperty("Accept", accept)
            connection.setRequestProperty("User-Agent", "Rill-Android")
            if (url.host == "api.github.com" && token.isNotEmpty()) {
                connection.setRequestProperty("Authorization", "Bearer $token")
                connection.setRequestProperty("X-GitHub-Api-Version", "2022-11-28")
            }
            when (val status = connection.responseCode) {
                200 -> return connection.inputStream.use(read)
                301, 302, 303, 307, 308 -> {
                    val location = connection.getHeaderField("Location") ?: throw IOException("GitHub returned an invalid download redirect.")
                    url = URL(url, location)
                    if (url.protocol != "https" || url.host != "release-assets.githubusercontent.com" ||
                        url.userInfo != null || url.port !in listOf(-1, 443)) {
                        throw IOException("GitHub returned an unexpected download location.")
                    }
                }
                401, 403, 404 -> throw IOException("GitHub denied access. Check that your token can read Contents in ecoded99/rill.")
                else -> throw IOException("GitHub returned HTTP $status.")
            }
        } finally {
            connection.disconnect()
        }
    }
    throw IOException("GitHub returned too many redirects.")
}

private fun copyBounded(input: InputStream, output: OutputStream, limit: Long, hash: MessageDigest? = null): Long {
    val buffer = ByteArray(64 * 1024)
    var written = 0L
    while (true) {
        val count = input.read(buffer)
        if (count < 0) return written
        written += count
        if (written > limit) throw IOException("The download exceeded its published size.")
        output.write(buffer, 0, count)
        hash?.update(buffer, 0, count)
    }
}

@Suppress("DEPRECATION")
private fun verifyApk(context: Context, file: File, update: AndroidUpdate) {
    val manager = context.packageManager
    val modern = Build.VERSION.SDK_INT >= Build.VERSION_CODES.P
    val flags = if (modern) PackageManager.GET_SIGNING_CERTIFICATES else PackageManager.GET_SIGNATURES
    val installed = manager.getPackageInfo(context.packageName, flags)
    val candidate = manager.getPackageArchiveInfo(file.absolutePath, flags) ?: throw IOException("The download is not a valid APK.")
    fun signers(info: PackageInfo) = (if (modern) info.signingInfo?.apkContentsSigners else info.signatures)?.toSet().orEmpty()
    val candidateCode = if (modern) candidate.longVersionCode else candidate.versionCode.toLong()
    if (candidate.packageName != installed.packageName || candidate.versionName != update.version ||
        candidateCode <= BuildConfig.VERSION_CODE || signers(candidate).isEmpty() || signers(candidate) != signers(installed)) {
        throw IOException("The APK version or signing certificate does not match this installation.")
    }
}

private fun downloadUpdate(context: Context, token: String, update: AndroidUpdate): File {
    val directory = File(context.cacheDir, "rill-update").apply { mkdirs() }
    val partial = File.createTempFile("download-", ".apk", directory)
    try {
        val hash = MessageDigest.getInstance("SHA-256")
        val size = githubRequest("/releases/assets/${update.id}", token, "application/octet-stream") { input ->
            partial.outputStream().use { copyBounded(input, it, update.size, hash) }
        }
        val digest = hash.digest().joinToString("") { "%02x".format(it.toInt() and 0xff) }
        if (size != update.size || digest != update.digest) throw IOException("The APK did not match GitHub’s checksum.")
        verifyApk(context, partial, update)
        val apk = File(directory, "Rill.apk")
        if (!partial.renameTo(apk)) throw IOException("Rill could not save the downloaded APK.")
        return apk
    } finally {
        partial.delete()
    }
}

@Composable
internal fun AppUpdates() {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var open by remember { mutableStateOf(false) }
    var token by remember { mutableStateOf("") }
    var message by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var update by remember { mutableStateOf<AndroidUpdate?>(null) }
    fun close() {
        if (busy) return
        open = false
        token = ""
        message = ""
        update = null
    }
    fun runUpdate(progress: String, action: suspend () -> Unit) {
        busy = true
        message = progress
        scope.launch {
            try { action() }
            catch (error: CancellationException) { throw error }
            catch (error: IOException) { message = error.message ?: "Rill could not download the update." }
            catch (_: Exception) { message = "Rill could not complete the update." }
            finally { busy = false }
        }
    }
    TextButton(onClick = { open = true }) { Text("App updates") }
    if (open) AlertDialog(
        onDismissRequest = ::close,
        title = { Text("App updates") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Installed version ${BuildConfig.VERSION_NAME}. For the private Rill repository, use a GitHub token with read access to Contents.")
                OutlinedTextField(token, { token = it.trim().take(512); update = null; message = "" },
                    label = { Text("GitHub token") }, modifier = Modifier.fillMaxWidth(), singleLine = true,
                    enabled = !busy, visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
                if (message.isNotEmpty()) Text(message)
            }
        },
        confirmButton = {
            val available = update
            TextButton(enabled = !busy, onClick = {
                val credential = token
                if (available == null) runUpdate("Checking GitHub…") {
                    update = withContext(Dispatchers.IO) {
                        if (credential.any { it.isWhitespace() || it.isISOControl() }) throw IOException("Enter a valid GitHub token.")
                        githubRequest("/releases/latest", credential, "application/vnd.github+json") { input ->
                            val json = java.io.ByteArrayOutputStream()
                            copyBounded(input, json, 1024 * 1024)
                            androidUpdate(JSONObject(json.toString("UTF-8")), BuildConfig.VERSION_NAME)
                        }
                    }
                    message = update?.let { "Rill ${it.version} is available." } ?: "Rill is up to date."
                } else if (!context.packageManager.canRequestPackageInstalls()) {
                    message = "Allow installs from Rill in Android settings, then tap Install again."
                    context.startActivity(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:${context.packageName}")))
                } else runUpdate("Downloading and verifying Rill ${available.version}…") {
                    val apk = withContext(Dispatchers.IO) { downloadUpdate(context, credential, available) }
                    val uri = FileProvider.getUriForFile(context, "${context.packageName}.updates", apk)
                    context.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(uri, apkType)
                        .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
                    token = ""
                    update = null
                    message = "Review the update in Android’s installer."
                }
            }) { Text(if (available == null) "Check" else "Install") }
        },
        dismissButton = { TextButton(onClick = ::close, enabled = !busy) { Text("Close") } },
    )
}
