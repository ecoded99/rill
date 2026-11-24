package app.rill.viewer

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext
import org.json.JSONArray
import org.json.JSONObject
import java.math.BigInteger
import java.net.HttpURLConnection
import java.net.URI
import java.security.AlgorithmParameters
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.MessageDigest
import java.security.PrivateKey
import java.security.SecureRandom
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import java.security.spec.ECParameterSpec
import java.security.spec.ECPoint
import java.security.spec.ECPublicKeySpec
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec

data class Route(val kind: String, val base: String) {
    val name: String get() = when {
        kind == "kamatera" -> "Kamatera"
        URI(base).host == "127.0.0.1" -> "Local"
        else -> "Tailscale"
    }

    fun url(host: String): URI {
        val uri = URI(base)
        check(uri.userInfo == null && uri.query == null && uri.fragment == null && uri.host != null)
        check(uri.path.isNullOrEmpty() || uri.path == "/")
        val direct = uri.host.split('.').mapNotNull(String::toIntOrNull)
        val isTailnet = (direct.size == 4 && direct[0] == 100 && direct[1] in 64..127)
            || uri.host.lowercase().startsWith("[fd7a:115c:a1e0:")
        if (kind == "kamatera") check(uri.scheme == "https")
        else check(kind == "tailscale" && uri.scheme in listOf("http", "https")
            && (isTailnet || uri.host == "127.0.0.1"))
        return URI(base.trimEnd('/') + "/v1/host/" + host)
    }
}

data class Remote(val id: String, val key: String, val label: String, val routes: List<Route>, val role: String = "view") {
    val canControl get() = role == "control"

    fun asJson(): JSONObject =
        JSONObject().put("host", id).put("host_key", key).put("label", label).put("role", role)
            .put("routes", JSONArray(routes.map { JSONObject().put("kind", it.kind).put("base", it.base) }))

    companion object {
        fun parse(value: JSONObject): Remote {
            val id = value.getString("host")
            val key = value.getString("host_key")
            check(b64(hash(unb64(key))) == id) { "The host identity does not match." }
            val entries = value.getJSONArray("routes")
            check(entries.length() in 1..2)
            val routes = (0 until entries.length()).map {
                val entry = entries.getJSONObject(it)
                Route(entry.getString("kind"), entry.getString("base")).apply { url(id) }
            }
            val role = value.optString("role", "view")
            check(role == "view" || role == "control") { "Unknown device permission." }
            return Remote(id, key, value.getString("label"), routes, role)
        }
    }
}

class SavedHosts(context: Context) {
    private val prefs = context.getSharedPreferences("paired-hosts", Context.MODE_PRIVATE)
    fun load(): List<Remote> = runCatching {
        val entries = JSONArray(prefs.getString("hosts", "[]"))
        (0 until entries.length()).map { Remote.parse(entries.getJSONObject(it)) }
    }.getOrDefault(emptyList())

    fun save(remotes: List<Remote>) {
        prefs.edit().putString("hosts", JSONArray(remotes.map(Remote::asJson)).toString()).apply()
    }
}

internal fun message(type: String): JSONObject = JSONObject().put("type", type)
private const val FLAGS = Base64.URL_SAFE or Base64.NO_PADDING or Base64.NO_WRAP
private fun b64(bytes: ByteArray): String = Base64.encodeToString(bytes, FLAGS)
private fun unb64(text: String): ByteArray = Base64.decode(text, FLAGS)
private fun hash(bytes: ByteArray): ByteArray = MessageDigest.getInstance("SHA-256").digest(bytes)
private fun nonce(): String = ByteArray(24).also { SecureRandom().nextBytes(it) }.let(::b64)

private data class Identity(val privateKey: PrivateKey, val publicKey: String, val restored: Boolean)

object Api {
    private fun keystore(): KeyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
    private fun alias(host: Remote) = "rill_" + host.id

    fun forget(host: Remote) = keystore().deleteEntry(alias(host))

    @Synchronized
    private fun identity(host: Remote, create: Boolean): Identity {
        val alias = alias(host)
        val storage = keystore()
        val entry = storage.getEntry(alias, null) as? KeyStore.PrivateKeyEntry
        if (entry != null) return Identity(entry.privateKey, publicBytes(entry.certificate.publicKey as ECPublicKey), true)
        check(create) { "This device key is missing. Pair again." }
        val generator = KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, "AndroidKeyStore")
        generator.initialize(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            .setDigests(KeyProperties.DIGEST_SHA256)
            .build())
        val pair = generator.generateKeyPair()
        return Identity(pair.private, publicBytes(pair.public as ECPublicKey), false)
    }

    private fun publicBytes(key: ECPublicKey): String =
        b64(byteArrayOf(4) + coordinate(key.w.affineX) + coordinate(key.w.affineY))

    private fun coordinate(number: BigInteger): ByteArray {
        val bytes = number.toByteArray()
        return ByteArray(32).also {
            val count = bytes.size.coerceAtMost(32)
            bytes.copyInto(it, 32 - count, bytes.size - count)
        }
    }

    suspend fun pair(value: String, label: String): Remote = withContext(Dispatchers.IO) {
        val code = value.trim()
        check(code.startsWith("rill1.") && code.length <= 3000) { "Paste or scan a Rill pairing code." }
        val invite = JSONObject(String(unb64(code.drop(6)), Charsets.UTF_8))
        check(invite.getInt("v") == 1 && invite.has("role")) { "Use a Rill pairing code." }
        val remote = Remote.parse(invite)
        val secret = unb64(invite.getString("code"))
        check(secret.size == 24)
        val key = identity(remote, true)
        val (route, nonce) = firstChallenge(remote, key)
        if (key.restored) {
            val existing = runCatching { request(remote, route, "device", nonce, key, JSONObject()) }.getOrNull()
            if (existing != null) {
                check(existing.getString("role") == remote.role) {
                    "This PC is already paired with a different permission."
                }
                return@withContext remote
            }
        }
        val data = JSONObject().put("label", label).put("invite_id", b64(hash(secret)))
        val pairNonce = if (key.restored) challenge(remote, route, key) else nonce
        val grant = request(remote, route, "pair", pairNonce, key, data, secret)
        check(grant.getString("role") == remote.role) { "The host granted a different permission." }
        remote
    }

    private suspend fun firstChallenge(host: Remote, key: Identity): Pair<Route, String> = coroutineScope {
        val results = kotlinx.coroutines.channels.Channel<Result<Pair<Route, String>>>(host.routes.size)
        val attempts = host.routes.map { route ->
            async {
                results.send(runCatching { route to challenge(host, route, key) })
            }
        }
        try {
            repeat(attempts.size) {
                results.receive().getOrNull()?.let { return@coroutineScope it }
            }
            error("The PC is unreachable on the addresses in this code.")
        } finally {
            attempts.forEach { it.cancel() }
        }
    }

    suspend fun call(host: Remote, route: Route, action: String, data: JSONObject = JSONObject()): JSONObject =
        withContext(Dispatchers.IO) {
            val key = identity(host, false)
            request(host, route, action, challenge(host, route, key), key, data)
        }

    private fun challenge(host: Remote, route: Route, key: Identity): String =
        exchange(host, route, "challenge", nonce(), key.publicKey, "", "").getString("challenge")

    private fun request(host: Remote, route: Route, action: String, nonce: String, key: Identity,
        payload: JSONObject, invite: ByteArray? = null): JSONObject {
        val data = b64(payload.toString().encodeToByteArray())
        val toSign = listOf("rill/1/request", host.id, action, nonce, key.publicKey, data)
            .joinToString("\n").encodeToByteArray()
        val proof = if (invite != null) {
            Mac.getInstance("HmacSHA256").apply { init(SecretKeySpec(invite, "HmacSHA256")) }.doFinal(toSign)
        } else {
            val der = Signature.getInstance("SHA256withECDSA").apply {
                initSign(key.privateKey)
                update(toSign)
            }.sign()
            val rLength = der[3].toInt()
            val sLength = der[5 + rLength].toInt()
            coordinate(BigInteger(der.copyOfRange(4, 4 + rLength))) +
                coordinate(BigInteger(der.copyOfRange(6 + rLength, 6 + rLength + sLength)))
        }
        return exchange(host, route, action, nonce, key.publicKey, data, b64(proof))
    }

    private fun exchange(host: Remote, route: Route, action: String, nonce: String,
        publicKey: String, data: String, proof: String): JSONObject {
        val request = JSONObject().put("action", action).put("nonce", nonce).put("public_key", publicKey)
            .put("data", data).put("proof", proof).toString().encodeToByteArray()
        val connection = route.url(host.id).toURL().openConnection() as HttpURLConnection
        val response = try {
            connection.requestMethod = "POST"
            connection.instanceFollowRedirects = false
            connection.connectTimeout = 4500
            connection.readTimeout = 12_000
            connection.doOutput = true
            connection.setRequestProperty("Content-Type", "application/json")
            connection.setFixedLengthStreamingMode(request.size)
            connection.outputStream.use { it.write(request) }
            val ok = connection.responseCode == 200
            val source = if (ok) connection.inputStream else connection.errorStream
            val bytes = source?.use { stream ->
                val out = java.io.ByteArrayOutputStream()
                val buffer = ByteArray(4096)
                while (true) {
                    val size = stream.read(buffer)
                    if (size < 0) break
                    check(out.size() + size <= 98_304) { "The message is too large." }
                    out.write(buffer, 0, size)
                }
                out.toByteArray()
            }
            val response = bytes?.let { JSONObject(String(it, Charsets.UTF_8)) }
            check(ok && response != null) { response?.optString("error") ?: "The host could not be reached." }
            response
        } finally {
            connection.disconnect()
        }
        val content = response.getString("data")
        val signed = listOf("rill/1/reply", host.id, action, nonce, content).joinToString("\n").encodeToByteArray()
        check(verify(unb64(host.key), signed, unb64(response.getString("proof")))) { "The host identity could not be verified." }
        return JSONObject(String(unb64(content), Charsets.UTF_8))
    }

    private fun verify(publicKey: ByteArray, message: ByteArray, proof: ByteArray): Boolean {
        if (publicKey.size != 65 || publicKey[0] != 4.toByte() || proof.size != 64) return false
        val params = AlgorithmParameters.getInstance("EC").apply { init(ECGenParameterSpec("secp256r1")) }
            .getParameterSpec(ECParameterSpec::class.java)
        val x = BigInteger(1, publicKey.copyOfRange(1, 33))
        val y = BigInteger(1, publicKey.copyOfRange(33, 65))
        val key = KeyFactory.getInstance("EC").generatePublic(ECPublicKeySpec(ECPoint(x, y), params))
        val r = BigInteger(1, proof.copyOfRange(0, 32)).toByteArray()
        val s = BigInteger(1, proof.copyOfRange(32, 64)).toByteArray()
        val der = byteArrayOf(0x30, (4 + r.size + s.size).toByte(), 2, r.size.toByte()) + r +
            byteArrayOf(2, s.size.toByte()) + s
        return Signature.getInstance("SHA256withECDSA").apply { initVerify(key); update(message) }.verify(der)
    }
}
