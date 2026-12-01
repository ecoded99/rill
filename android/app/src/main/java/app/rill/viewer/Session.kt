package app.rill.viewer

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.net.ConnectivityManager
import android.net.Network
import android.os.SystemClock
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.suspendCancellableCoroutine
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import org.webrtc.DataChannel
import org.webrtc.DefaultVideoDecoderFactory
import org.webrtc.EglBase
import org.webrtc.IceCandidate
import org.webrtc.MediaConstraints
import org.webrtc.MediaStream
import org.webrtc.PeerConnection
import org.webrtc.PeerConnectionFactory
import org.webrtc.RTCStatsReport
import org.webrtc.RtpReceiver
import org.webrtc.RtpTransceiver
import org.webrtc.SdpObserver
import org.webrtc.SessionDescription
import org.webrtc.VideoTrack
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlin.math.max
import kotlin.math.roundToInt

data class Picture(
    val mode: String,
    val generation: Int,
    val width: Int,
    val height: Int,
    val pointerX: Float? = null,
    val pointerY: Float? = null,
    val sourceWidth: Int = width,
    val sourceHeight: Int = height,
    val inputRevision: Int = 0,
    val textInput: Boolean = false,
    val display: String? = null,
    val holdVideo: Boolean = false,
    val orderedDrag: Boolean = false,
    val clickReceipt: Boolean = false,
    val nativeCursor: Boolean = false,
    val cursorShape: RemoteCursorShape? = null,
) {
    internal val source get() = PictureSource(display, sourceWidth, sourceHeight)
}

data class RemoteCursorShape(val bitmap: Bitmap, val hotspotX: Int, val hotspotY: Int) {
    companion object {
        internal fun decode(shape: JSONObject?): RemoteCursorShape? {
            if (shape == null) return null
            val webp = shape.optString("webp")
            if (webp.length !in 1..8192) return null
            val bytes = runCatching { java.util.Base64.getDecoder().decode(webp) }.getOrNull() ?: return null
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
            if (bounds.outMimeType != "image/webp" || bounds.outWidth !in 1..128 || bounds.outHeight !in 1..128) return null
            val x = shape.optInt("x", -1)
            val y = shape.optInt("y", -1)
            if (x !in 0 until bounds.outWidth || y !in 0 until bounds.outHeight) return null
            val bitmap = BitmapFactory.decodeByteArray(bytes, 0, bytes.size) ?: return null
            return RemoteCursorShape(bitmap, x, y)
        }
    }
}

internal data class PictureSource(val display: String?, val width: Int, val height: Int)

data class Viewport(val left: Float, val top: Float, val right: Float, val bottom: Float,
                    val zoomed: Boolean, val renderWidth: Int, val renderHeight: Int)
data class DetailTile(val x: Int, val y: Int, val width: Int, val height: Int, val bitmap: Bitmap)

internal class RtcEngine(context: Context) {
    val egl = EglBase.create()
    val eglContext = egl.eglBaseContext
    val factory: PeerConnectionFactory

    init {
        PeerConnectionFactory.initialize(PeerConnectionFactory.InitializationOptions.builder(context).createInitializationOptions())
        factory = PeerConnectionFactory.builder()
            .setVideoDecoderFactory(DefaultVideoDecoderFactory(eglContext))
            .createPeerConnectionFactory()
    }

    fun close() {
        factory.dispose()
        egl.release()
    }
}

internal interface SessionListener {
    fun route(route: Route?)
    fun track(track: VideoTrack?)
    fun picture(picture: Picture)
    fun textResult(serial: Int, applied: Boolean)
    fun clickResult(serial: Int, applied: Boolean, reason: String?)
    fun windowsDesktopReady(ready: Boolean)
    fun displays(catalog: DisplayCatalog?)
    fun patch(bitmap: Bitmap)
    fun detail(tile: DetailTile)
    fun readingStrip(tile: DetailTile?)
    fun clearDetail()
    fun removeDetail(key: Int)
    fun waiting(reason: ConnectionWait)
    fun stats(info: NerdStats)
    fun frameAge(): Int
}

internal class Session(
    context: Context,
    private val scope: CoroutineScope,
    private val engine: RtcEngine,
    private val host: Remote,
    private val listener: SessionListener,
) {
    private val paths = host.routes.map { Path(host, it) }
    private val connectivity = context.getSystemService(ConnectivityManager::class.java)
    private var defaultNetwork: Network? = null
    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            scope.launch {
                val previous = defaultNetwork
                defaultNetwork = network
                if (!closed && previous != null && previous != network) {
                    for (path in paths) if (!path.viable()) path.reset(0) else path.probe()
                }
            }
        }
    }
    private var closed = false
    private var active: Path? = null
    private var serial = System.currentTimeMillis() * 1000
    private var alternative: Path? = null
    private var wins = 0
    private var switched = 0L
    private var current: Picture? = null
    private var inputSerial = 0
    private var displayCatalog: DisplayCatalog? = null
    private var lastSource: PictureSource? = null
    private var working: Bitmap? = null
    private var overviewId = 0
    private var baseId = 0
    private val patchIds = mutableMapOf<Int, Int>()
    private data class DetailStamp(val id: Int, val right: Int, val bottom: Int, val samplesPerCell: Int = 128, val pixels: Int = 0)
    private val detailIds = mutableMapOf<Int, DetailStamp>()
    private var detailPixels = 0
    private var tileCache = false
    private var pipeline = false
    private var keepsViewLease = false
    private var activePixels = 0L
    private data class Assembly(val source: Rect, val step: Int, val image: Bitmap, val regions: Array<Rect?>)
    private val assemblies = mutableMapOf<Int, Assembly>()
    private var lastViewport: Viewport? = null
    private var detailRequest = 0
    private var stripRequest = 0
    private var stripBase = 0
    private var cursorSequence = -1L
    private var cursorShape: RemoteCursorShape? = null
    private var focusUpdate: Job? = null
    private var sentViewport = -1
    private var activated = false
    private var compactFocus = false
    private var viewportReceipt = 0
    private var recovery = Recovery.Initial
    private var recoveryDeadline: Long? = null
    private var reportedWait: ConnectionWait? = null
    private var statsSampler: NerdStatsSampler? = null
    private var statsJob: Job? = null
    private var nextStatsAt = 0L
    private val ticker: Job

    init {
        runCatching { connectivity.registerDefaultNetworkCallback(callback) }
        ticker = scope.launch {
            var nextFeedback = 0L
            while (!closed) {
                paths.forEach { it.tick() }
                select()
                val deadline = recoveryDeadline
                if (deadline != null && now() >= deadline) active?.let { path ->
                    recovery = Recovery.Redialed
                    path.reset()
                    switch(null)
                    select()
                }
                if (now() >= nextFeedback) {
                    nextFeedback = now() + 850
                    active?.let { path ->
                        path.feedback(listener.frameAge())
                    }
                    pollStats()
                }
                if (active == null && paths.all { it.failure != null }) {
                    val reason = paths.mapNotNull { it.failure }.maxOrNull() ?: ConnectionWait.Route
                    if (reportedWait != reason) {
                        reportedWait = reason
                        listener.waiting(reason)
                    }
                }
                delay(250)
            }
        }
    }

    fun close() {
        if (closed) return
        closed = true
        statsSampler = null
        statsJob?.cancel()
        runCatching { connectivity.unregisterNetworkCallback(callback) }
        ticker.cancel()
        focusUpdate?.cancel()
        active?.send("control", message("deactivate"))
        for (path in paths) path.reset()
        active = null
    }

    fun input(event: String, fields: JSONObject, orderedMove: Boolean = false): Boolean =
        sendInput(event, fields, orderedMove) != null

    fun sendText(text: String): Int? = sendInput("text", JSONObject().put("text", text))
    fun sendClick(fields: JSONObject): Int? = sendInput("click", fields)

    fun pictureDisplayed() {
        recovery = Recovery.Playing
        recoveryDeadline = null
    }

    fun setStatsVisible(visible: Boolean) {
        if (closed || visible == (statsSampler != null)) return
        statsSampler = if (visible) NerdStatsSampler() else null
        if (visible) {
            listener.stats(statsState())
            pollStats()
        } else statsJob?.cancel()
    }

    private fun statsState() = NerdStats(current?.mode?.takeIf { it == "video" || it == "patches" }, recovery)

    private fun refreshStatsMode() {
        statsSampler?.let {
            it.resetVideo()
            listener.stats(statsState())
        }
    }

    private fun pollStats() {
        val sampler = statsSampler ?: return
        if (statsJob?.isActive == true || now() < nextStatsAt) return
        nextStatsAt = now() + 2500
        val path = active
        val peer = path?.connection
        if (peer == null) {
            listener.stats(statsState())
            return
        }
        val generation = current?.generation
        val mode = current?.mode
        statsJob = scope.launch {
            val report = withTimeoutOrNull(2000) {
                suspendCancellableCoroutine<RTCStatsReport?> { continuation ->
                    try {
                        peer.getStats { continuation.resume(it) }
                    } catch (_: IllegalStateException) {
                        continuation.resume(null)
                    }
                }
            }
            if (statsSampler === sampler && active === path && path.connection === peer &&
                current?.generation == generation && current?.mode == mode
            ) listener.stats(report?.let { sampler.read(it, statsState()) } ?: statsState())
        }
    }

    private fun sendInput(event: String, fields: JSONObject, orderedMove: Boolean = false): Int? {
        if (!host.canControl || closed) return null
        val path = active?.takeIf { it.viable() } ?: return null
        val picture = current
        val revision = picture?.inputRevision ?: 0
        if ((event != "release" && revision == 0) || (event == "text" && picture?.textInput != true)) return null
        val move = event == "move"
        val fast = move && !(orderedMove && picture?.orderedDrag == true)
        val serial = ++inputSerial
        val sent = path.send(if (fast) "fast" else "control", fields.put("type", "input")
            .put("event", event).put("revision", revision).put("serial", serial),
            maxBuffered = if (move) 2400L else 8192L)
        // A reliable command can be a key or button release. A broken control path
        // must relinquish the lease instead of silently leaving input held.
        if (!move && !sent) path.reset()
        return serial.takeIf { sent }
    }

    fun selectDisplay(id: String) {
        if (!host.canControl) return
        val catalog = displayCatalog ?: return
        val path = active?.takeIf { it.viable() } ?: return
        if (catalog.canSelect && id != catalog.selected && catalog.choices.any { it.id == id }) {
            path.send("control", message("select_display").put("id", id))
        }
    }

    fun focus(viewport: Viewport, settled: Boolean = false) {
        if (lastViewport != viewport) {
            lastViewport = viewport
            activePixels = now()
            if (!tileCache) clearDetail(keepDisplayed = current == null || baseId == 0)
            detailRequest++
        }
        if (!activated || sentViewport == detailRequest) return
        if (settled) {
            focusUpdate?.cancel()
            focusUpdate = null
        }
        scheduleFocus(settled)
    }

    private fun focusMessage(): JSONObject {
        val viewport = lastViewport ?: return message("focus").put("x", 0.5).put("y", 0.5).put("pinned", false)
        val x = (viewport.left + viewport.right) / 2
        val y = (viewport.top + viewport.bottom) / 2
        val detail = JSONObject().put("id", detailRequest).put("zoomed", viewport.zoomed)
            .put("retain", true).put("cache", true).put("pipeline", true).put("reading_strip", true)
            .put("progressive", true)
            .put("render_size", org.json.JSONArray(listOf(viewport.renderWidth, viewport.renderHeight)))
            .put("left", viewport.left.toDouble()).put("top", viewport.top.toDouble())
            .put("right", viewport.right.toDouble()).put("bottom", viewport.bottom.toDouble())
        return message("focus").put("x", x.toDouble()).put("y", y.toDouble()).put("pinned", viewport.zoomed).put("detail", detail)
    }

    private fun scheduleFocus(settled: Boolean) {
        if (focusUpdate?.isActive == true) return
        focusUpdate = scope.launch {
            // A focus message shares the uplink with receipts. Keep only the latest
            // gesture position until there is room for approximately 300 wire bytes.
            val path = active
            val rate = path?.bitrate ?: 350_000.0
            if (!settled && (rate <= 150_000 || (path?.rtt ?: 0.0) >= 180)) {
                // During a fast pan the cached image already follows every finger event.
                // Send the resting position promptly, with a deadline for sustained drags.
                val deadline = now() + 320
                do {
                    val observed = detailRequest
                    delay((deadline - now()).coerceIn(1, 85))
                    if (detailRequest == observed) break
                } while (now() < deadline)
            } else if (!settled) {
                delay((4_800_000 / rate).toLong().coerceIn(40, 200))
            }
            if (path != null) sendFocus(path, settled)
        }
    }

    private fun viewportPacket(view: Viewport): ByteArray =
        ByteBuffer.allocate(31).order(ByteOrder.LITTLE_ENDIAN)
            .put('R'.code.toByte()).put('V'.code.toByte()).putInt(detailRequest)
            .put(if (view.zoomed) 1.toByte() else 0.toByte())
            .putInt(view.renderWidth).putInt(view.renderHeight).putFloat(view.left)
            .putFloat(view.top).putFloat(view.right).putFloat(view.bottom).array()

    private suspend fun sendFocus(path: Path, settled: Boolean = false) {
        var attemptedFast = false
        while (active === path) {
            val request = detailRequest
            if (request == sentViewport) return
            val packet = lastViewport?.takeIf {
                compactFocus && it.renderWidth in 1..65_536 && it.renderHeight in 1..65_536
            }?.let(::viewportPacket)
            if (settled && !attemptedFast && packet != null &&
                path.send("fast", packet, maxBuffered = 128)) {
                attemptedFast = true
                sentViewport = request
                // A dropped fast message still gets a reliable delivery. Drop
                // this retry if the viewer moved again while waiting.
                delay((path.rtt.toLong() + 160).coerceIn(260, 850))
                if (active !== path) return
                if (request != detailRequest) continue
                if (viewportReceipt >= request) return
                sentViewport = -1
            }
            val accepted = if (packet == null) path.send("control", focusMessage(), maxBuffered = 512)
                else path.send("control", packet, maxBuffered = 512)
            if (accepted) {
                sentViewport = request
                return
            }
            delay(35)
        }
    }

    private fun select() {
        val candidate = paths.filter { it.viable() }.minByOrNull { it.score() }
        val playing = active
        if (playing == null || !playing.viable()) {
            // A few missing pongs need not discard a usable decode base. A viable
            // alternative still takes over immediately, and tick resets a silent peer.
            if (candidate == null && keepsViewLease && playing?.awaitingRecovery() == true) return
            if (playing != candidate) switch(candidate)
            return
        }
        if (candidate == null || candidate == playing || candidate.samples < 3 || candidate.score() > playing.score() * .75) {
            alternative = null
            wins = 0
            return
        }
        if (candidate.lastMeasurement == candidate.counted) return
        candidate.counted = candidate.lastMeasurement
        wins = if (alternative == candidate) wins + 1 else 1
        alternative = candidate
        if (wins >= 3 && now() - switched >= 4000) switch(candidate)
    }

    private fun switch(path: Path?) {
        focusUpdate?.cancel()
        focusUpdate = null
        // The host expires an unreachable lease without queuing a control message on the old path.
        active?.takeIf { it.viable() }?.send("control", message("deactivate"))
        active = path
        reportedWait = null
        recoveryDeadline = null
        if (recovery == Recovery.Playing) recovery = Recovery.Waiting
        displayCatalog = null
        listener.displays(null)
        activated = false
        sentViewport = -1
        compactFocus = false
        viewportReceipt = 0
        tileCache = false
        pipeline = false
        keepsViewLease = false
        current = null
        if (statsSampler != null) {
            statsJob?.cancel()
            statsSampler = NerdStatsSampler()
            listener.stats(statsState())
        }
        working = null
        overviewId = 0
        baseId = 0
        cursorSequence = -1
        cursorShape = null
        patchIds.clear()
        clearDetail(keepDisplayed = true)
        wins = 0
        alternative = null
        switched = now()
        listener.route(path?.route)
        if (path != null) {
            listener.track(path.track)
            val activate = message("activate").put("serial", ++serial).put("independent_patches", true)
                .put("fit_handoff", true)
                .put("cursor_shape", true)
            focusUpdate = scope.launch {
                // Both messages share the reliable channel. A congested uplink can
                // reject a local send before WebRTC has queued it for delivery.
                while (!path.send("control", activate)) delay(150)
                sendFocus(path)
                activated = true
            }
        }
    }

    private fun onText(path: Path, data: JSONObject, arrival: Long) {
        when (data.optString("type")) {
            "pong" -> {
                path.pong(data.getInt("id"), data.optString("padding").length)
                select()
            }
            "bandwidth_probe" -> if (path.measureBandwidth(data.getInt("id"), data.getInt("part"),
                data.optString("padding").length, arrival)) {
                path.feedback(if (path == active) listener.frameAge() else 0)
            }
            "cursor" -> if (path == active) {
                val picture = current
                if (picture?.generation == data.optInt("generation") && newCursor(data)) {
                    val pointer = data.optJSONArray("cursor")
                    val updated = picture.copy(pointerX = pointer?.optDouble(0)?.toFloat(), pointerY = pointer?.optDouble(1)?.toFloat())
                    current = updated
                    listener.picture(updated)
                }
            }
            "cursor_shape" -> if (path == active) {
                cursorShape = RemoteCursorShape.decode(data.optJSONObject("shape"))
                current?.copy(cursorShape = cursorShape)?.let { updated ->
                    current = updated
                    listener.picture(updated)
                }
            }
            "waiting" -> if (path == active && reportedWait != ConnectionWait.HostDisplay) {
                reportedWait = ConnectionWait.HostDisplay
                val hadPicture = current != null
                current = null
                recoveryDeadline = null
                if (hadPicture) refreshStatsMode()
                clearDetail(keepDisplayed = true)
                listener.waiting(ConnectionWait.HostDisplay)
            }
            "displays" -> if (path == active) {
                if (host.canControl) listener.windowsDesktopReady(data.optBoolean("desktop_ready", true))
                displayCatalog = DisplayCatalog.parse(data)
                listener.displays(displayCatalog)
            }
            "text_result" -> if (path == active) {
                listener.textResult(data.getInt("serial"), data.getBoolean("applied"))
            }
            "click_result" -> if (path == active) {
                listener.clickResult(
                    data.getInt("serial"), data.getBoolean("applied"),
                    if (data.isNull("reason")) null else data.optString("reason"),
                )
            }
            "status" -> if (path == active) {
                reportedWait = null
                if (recovery == Recovery.Waiting && recoveryDeadline == null) recoveryDeadline = now() + 4000
                tileCache = data.optBoolean("tile_cache", false)
                pipeline = data.optBoolean("detail_pipeline", false)
                compactFocus = data.optBoolean("compact_focus", false)
                keepsViewLease = data.optBoolean("keep_view_lease", false)
                val width = data.getInt("width")
                val height = data.getInt("height")
                val generation = data.getInt("generation")
                val display = data.optString("display").takeUnless { data.isNull("display") }
                val source = PictureSource(display, data.optInt("source_width", width), data.optInt("source_height", height))
                val sourceChanged = lastSource?.let { it != source } == true
                lastSource = source
                if (sourceChanged) {
                    focusUpdate?.cancel()
                    focusUpdate = null
                    lastViewport = null
                    sentViewport = -1
                }
                val mode = data.getString("mode")
                val previous = current
                val newGeneration = generation != previous?.generation
                val holdVideo = !sourceChanged && mode == "patches" && data.optBoolean("hold_video") &&
                    (if (newGeneration) previous?.mode == "video" && listener.frameAge() in 1..3200
                    else previous?.holdVideo == true)
                if (newGeneration) {
                    working = null
                    overviewId = 0
                    baseId = 0
                    cursorSequence = -1
                    patchIds.clear()
                    clearDetail(keepDisplayed = !sourceChanged)
                }
                val (x, y) = if (newCursor(data)) {
                    val pointer = data.optJSONArray("cursor")
                    pointer?.optDouble(0)?.toFloat() to pointer?.optDouble(1)?.toFloat()
                } else current?.let { it.pointerX to it.pointerY } ?: (null to null)
                val picture = Picture(mode, generation, width, height, x, y,
                    source.width, source.height,
                    inputRevision = data.optInt("revision"), textInput = data.optBoolean("text_input"),
                    display = display, holdVideo = holdVideo, orderedDrag = data.optBoolean("ordered_drag"),
                    clickReceipt = data.optBoolean("click_receipt"), nativeCursor = data.optBoolean("native_cursor"),
                    cursorShape = cursorShape)
                current = picture
                if (newGeneration || previous?.mode != mode) refreshStatsMode()
                listener.picture(picture)
                if (!newGeneration && previous?.holdVideo == true && !holdVideo) publishPatch()
            }
        }
    }

    private fun newCursor(data: JSONObject): Boolean {
        if (!data.has("cursor_seq")) return true
        val sequence = data.optLong("cursor_seq", -1)
        if (sequence < cursorSequence) return false
        cursorSequence = sequence
        return true
    }

    private fun clearDetail(keepDisplayed: Boolean = false) {
        stripRequest = 0
        stripBase = 0
        listener.readingStrip(null)
        assemblies.clear()
        detailIds.clear()
        detailPixels = 0
        if (!keepDisplayed) listener.clearDetail()
    }

    private fun removeDetail(key: Int) {
        val stamp = detailIds.remove(key) ?: return
        detailPixels -= stamp.pixels
        listener.removeDetail(key)
    }

    private fun publishPatch() {
        if (current?.holdVideo == true) return
        working?.let { listener.patch(it.copy(Bitmap.Config.ARGB_8888, false)) }
    }

    private fun onPixels(path: Path, payload: ByteArray) {
        val picture = current ?: return
        if (path != active || picture.mode != "patches" || payload.size !in 29..4096) return
        val header = ByteBuffer.wrap(payload).order(ByteOrder.LITTLE_ENDIAN)
        val generation = header.int
        val id = header.int
        val x = header.int
        val y = header.int
        val width = header.int
        val height = header.int
        val kind = header.int
        if (generation != picture.generation) return
        activePixels = now()
        if (kind == 9) {
            if (!pipeline || baseId == 0 || payload.size !in 41..910) return
            val reference = header.int
            if (reference < baseId || (!compactFocus && reference != baseId) ||
                id <= stripRequest || id > detailRequest || lastViewport?.zoomed != true ||
                width !in 1..600 || height !in 1..180 || x < 0 || y < 0 ||
                x > picture.sourceWidth - width || y > picture.sourceHeight - height) return
            val w = header.int
            val h = header.int
            if (w !in 1..minOf(256,width) || h !in 1..minOf(72,height)) return
            val off = header.position()
            val info = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeByteArray(payload, off, payload.size-off, info)
            if (info.outWidth != w || info.outHeight != h) return
            val bitmap = BitmapFactory.decodeByteArray(payload, off, payload.size-off) ?: return
            stripRequest = id
            stripBase = reference
            viewportReceipt = max(viewportReceipt, id)
            listener.readingStrip(DetailTile(x,y,width,height,bitmap))
            return
        }
        if (kind == 5 || (kind == 7 && pipeline)) {
            onCachedDetail(path, picture, header, id, x, y, width, height, kind == 7)
            return
        }
        if (kind == 2) {
            onDetail(path, picture, payload, header, id, x, y, width, height)
            return
        }
        val overview = when (kind) {
            0, 4 -> false
            1, 3, 6, 8 -> true
            else -> return
        }
        if (id <= overviewId || x < 0 || y < 0
            || width !in 1..picture.width || x > picture.width - width
            || height !in 1..picture.height || y > picture.height - height
            || picture.width !in 1..480 || picture.height !in 1..480) return
        val tile = y * picture.width + x
        if (!overview && (working == null || id <= (patchIds[tile] ?: 0))) return
        var invalidated: IntArray? = null
        if (kind == 3 || kind == 4 || kind == 8) {
            if (header.remaining() < 4) return
            val count = header.int
            if (count !in 0..128 || header.remaining() <= count * 4) return
            invalidated = IntArray(count) { header.int }
        } else if (kind == 6) {
            if (!tileCache || picture.sourceWidth !in 1..8192 || picture.sourceHeight !in 1..8192) return
            val columns = (picture.sourceWidth + 127) / 128
            val cells = columns * ((picture.sourceHeight + 127) / 128)
            if (header.remaining() <= (cells + 7) / 8) return
            val mask = ByteArray((cells + 7) / 8).also { header.get(it) }
            invalidated = (0 until cells).filter { mask[it / 8].toInt() and (1 shl (it % 8)) != 0 }
                .map { (it / columns * picture.sourceWidth + it % columns) * 128 }.toIntArray()
        }
        val offset = header.position()
        if (kind == 8) {
            if (!pipeline || x != 0 || y != 0 || width != picture.width || height != picture.height ||
                header.remaining() < 8 || header.int != baseId) return
            val previous = working ?: return
            val moved = movedPreview(header, previous) ?: return
            working = moved
            previous.recycle()
            overviewId = id
            baseId = id
            expireReadingStrip()
            assemblies.clear()
            patchIds.clear()
            invalidated?.forEach(::removeDetail)
            publishPatch()
            path.send("control", message("patch_ack").put("id", id))
            return
        }
        val decoded = BitmapFactory.decodeByteArray(payload, offset, payload.size - offset) ?: return
        try {
            if (overview) {
                // An interrupted link can leave its last sharp picture on screen.
                // Retire that overlay only when its replacement actually decoded.
                if (baseId == 0) listener.clearDetail()
                working?.recycle()
                working = Bitmap.createBitmap(picture.width, picture.height, Bitmap.Config.ARGB_8888)
                overviewId = id
                patchIds.clear()
            }
            val base = working ?: return
            baseId = max(baseId, id)
            expireReadingStrip()
            assemblies.clear()
            if (invalidated != null) {
                for (key in invalidated) removeDetail(key)
            } else if (overview) clearDetail() else invalidateDetail(picture, x, y, width, height)
            Canvas(base).drawBitmap(decoded, null, Rect(x, y, x + width, y + height), Paint(Paint.FILTER_BITMAP_FLAG))
            if (!overview) patchIds[tile] = id
            publishPatch()
            path.send("control", message("patch_ack").put("id", id))
        } finally {
            decoded.recycle()
        }
    }

    private fun expireReadingStrip() {
        if (stripBase != 0 && baseId > stripBase) {
            stripBase = 0
            listener.readingStrip(null)
        }
    }

    private fun movedPreview(data: ByteBuffer, previous: Bitmap): Bitmap? {
        fun word() = data.short.toInt() and 65535
        fun inside(r: Rect) = !r.isEmpty && r.right <= previous.width && r.bottom <= previous.height
        fun rectangle(x: Int, y: Int, w: Int, h: Int) = Rect(x, y, x + w, y + h)
        val moves = word()
        if (moves !in 1..16 || data.remaining() < 12 * moves + 2) return null
        val next = previous.copy(Bitmap.Config.ARGB_8888, true)
        var committed = false
        try {
            val canvas = Canvas(next)
            repeat(moves) {
                val sourceX = word()
                val sourceY = word()
                val destination = rectangle(word(), word(), word(), word())
                val source = rectangle(sourceX, sourceY, destination.width(), destination.height())
                if (!inside(source) || !inside(destination)) return null
                canvas.drawBitmap(previous, source, destination, null)
            }
            val repairs = word()
            if (repairs > 32) return null
            repeat(repairs) {
                if (data.remaining() < 10) return null
                val destination = rectangle(word(), word(), word(), word())
                val length = word()
                if (!inside(destination) || length !in 1..data.remaining()) return null
                val image = BitmapFactory.decodeByteArray(data.array(), data.position(), length) ?: return null
                try {
                    if (image.width != destination.width() || image.height != destination.height()) return null
                    canvas.drawBitmap(image, null, destination, null)
                } finally { image.recycle() }
                data.position(data.position() + length)
            }
            if (data.hasRemaining()) return null
            committed = true
            return next
        } finally { if (!committed) next.recycle() }
    }

    private fun invalidateDetail(picture: Picture, x: Int, y: Int, width: Int, height: Int) {
        val iterator = detailIds.entries.iterator()
        while (iterator.hasNext()) {
            val (key, detail) = iterator.next()
            val left = key % picture.sourceWidth
            val top = key / picture.sourceWidth
            if (left * picture.width < (x + width) * picture.sourceWidth &&
                detail.right * picture.width > x * picture.sourceWidth &&
                top * picture.height < (y + height) * picture.sourceHeight &&
                detail.bottom * picture.height > y * picture.sourceHeight) {
                iterator.remove()
                detailPixels -= detail.pixels
                listener.removeDetail(key)
            }
        }
    }

    private fun onDetail(path: Path, picture: Picture, payload: ByteArray, header: ByteBuffer,
                         id: Int, x: Int, y: Int, width: Int, height: Int) {
        if (payload.size <= 36 || baseId == 0 || header.int != baseId || header.int != detailRequest) return
        if (picture.sourceWidth !in 1..8192 || picture.sourceHeight !in 1..8192 || x < 0 || y < 0 ||
            width !in 1..1152 || height !in 1..1152 || x > picture.sourceWidth - width || y > picture.sourceHeight - height) return
        val key = y * picture.sourceWidth + x
        if (id <= (detailIds[key]?.id ?: 0) || (key !in detailIds && detailIds.size >= 256)) return
        val bitmap = BitmapFactory.decodeByteArray(payload, 36, payload.size - 36) ?: return
        if (bitmap.width > 128 || bitmap.height > 128) {
            bitmap.recycle()
            return
        }
        detailIds[key] = DetailStamp(id, x + width, y + height)
        listener.detail(DetailTile(x, y, width, height, bitmap))
        path.send("control", message("patch_ack").put("id", id))
    }

    private fun onCachedDetail(path: Path, picture: Picture, header: ByteBuffer, id: Int,
                               x: Int, y: Int, width: Int, height: Int, measured: Boolean) {
        if (!tileCache || header.remaining() <= 12 || baseId == 0 || header.int != baseId) return
        // A tile from an earlier gesture still belongs to this capture base.
        if (header.int !in 1..detailRequest) return
        val step = header.int
        val span = 128 * if (measured) max(if (compactFocus) 4 else 2, step) else step
        if (step !in 1..8 || (step and (step - 1)) != 0 || picture.sourceWidth !in 1..8192 || picture.sourceHeight !in 1..8192 ||
            x < 0 || y < 0 || x % 128 != 0 || y % 128 != 0 || width !in 1..span || height !in 1..span ||
            x > picture.sourceWidth - width || y > picture.sourceHeight - height ||
            (width % 128 != 0 && x + width != picture.sourceWidth) ||
            (height % 128 != 0 && y + height != picture.sourceHeight)) return
        val maxW = (width + step - 1) / step
        val maxH = (height + step - 1) / step
        if (measured && header.remaining() <= 24) return
        val wImage = if (measured) header.int else maxW
        val hImage = if (measured) header.int else maxH
        val index = if (measured) header.int else 0
        val count = if (measured) header.int else 1
        val leftPart = if (measured) header.int else 0
        val topPart = if (measured) header.int else 0
        if (wImage !in 1..maxW || hImage !in 1..maxH || count !in 1..64 ||
            index !in 0 until count || leftPart !in 0 until wImage || topPart !in 0 until hImage) return
        val samplesPerCell = minOf(128 / step, 128 * wImage / width, 128 * hImage / height).coerceAtLeast(1)
        fun acknowledge() {
            val ack = message("patch_ack").put("id", id)
            if (measured) ack.put("detail", org.json.JSONArray(listOf(picture.generation, baseId, wImage, hImage)))
            path.send("control", ack)
        }
        val rows = 0 until height step 128
        val columns = 0 until width step 128
        fun needsCell(key: Int): Boolean {
            val old = detailIds[key] ?: return true
            return old.id < id && old.samplesPerCell < samplesPerCell
        }
        // Changed pixels are invalidated on the base before their replacement arrives.
        // A retry for a fully cached batch only needs its acknowledgement.
        if (rows.none { dy -> columns.any { dx -> needsCell((y + dy) * picture.sourceWidth + x + dx) } }) {
            acknowledge()
            return
        }
        android.os.Trace.beginSection("Rill.decodeDetail")
        val part = try {
            BitmapFactory.decodeByteArray(header.array(), header.position(), header.remaining())
        } finally { android.os.Trace.endSection() } ?: return
        val bitmap = if (count == 1) {
            if (measured && (leftPart != 0 || topPart != 0 || part.width != wImage || part.height != hImage)) { part.recycle(); return }
            part
        } else {
            val bounds = Rect(leftPart, topPart, leftPart+part.width, topPart+part.height)
            if (bounds.right > wImage || bounds.bottom > hImage) { part.recycle(); return }
            val source = Rect(x,y,x+width,y+height)
            // A timeout can leave an incomplete group behind. IDs increase on retry.
            if (id !in assemblies && assemblies.size >= 8) {
                val oldest = assemblies.keys.minOrNull() ?: return
                if (id < oldest) { part.recycle(); return }
                assemblies.remove(oldest)
            }
            val group = assemblies.getOrPut(id) {
                Assembly(source, step, Bitmap.createBitmap(wImage,hImage,Bitmap.Config.ARGB_8888), arrayOfNulls(count))
            }
            if (group.source != source || group.step != step || group.image.width != wImage ||
                group.image.height != hImage || group.regions.size != count ||
                group.regions[index] != null || group.regions.any { it != null && Rect.intersects(it,bounds) }) {
                part.recycle(); return
            }
            Canvas(group.image).drawBitmap(part,null,bounds,null)
            part.recycle()
            group.regions[index] = bounds
            if (group.regions.any { it == null }) return
            assemblies.remove(id)
            if (group.regions.sumOf { it!!.width()*it.height() } != wImage*hImage) return
            group.image
        }
        if (bitmap.width > (width + step - 1) / step || bitmap.height > (height + step - 1) / step ||
            detailPixels + bitmap.width * bitmap.height > 9 * 1024 * 1024) {
            bitmap.recycle()
            return
        }
        for (dy in rows) for (dx in columns) {
            val key = (y + dy) * picture.sourceWidth + x + dx
            if (!needsCell(key)) continue
            val old = detailIds[key]
            val w = minOf(128, width - dx)
            val h = minOf(128, height - dy)
            val left = dx * bitmap.width / width
            val top = dy * bitmap.height / height
            val right = max(left + 1, (dx + w) * bitmap.width / width)
            val bottom = max(top + 1, (dy + h) * bitmap.height / height)
            val cell = Bitmap.createBitmap(bitmap, left, top, right - left, bottom - top)
            val pixels = cell.width * cell.height
            detailIds[key] = DetailStamp(id, x + dx + w, y + dy + h, samplesPerCell, pixels)
            detailPixels += pixels - (old?.pixels ?: 0)
            listener.detail(DetailTile(x + dx, y + dy, w, h, cell))
        }
        acknowledge()
    }

    private data class Probe(val sent: Long, val bytes: Int)

    private fun onFastPacket(path: Path, packet: ByteArray) {
        if (path != active) return
        val data = ByteBuffer.wrap(packet).order(ByteOrder.LITTLE_ENDIAN)
        if (compactFocus && packet.size == 6 && data.get() == 'R'.code.toByte() &&
            data.get() == 'A'.code.toByte()) {
            val request = data.int
            if (request in 1..detailRequest) viewportReceipt = max(viewportReceipt, request)
            return
        }
        val picture = current ?: return
        if (!pipeline || packet.size != 16) return
        if (data.int != picture.generation) return
        val seq = data.long
        if (seq <= cursorSequence) return
        cursorSequence = seq
        val x = data.short.toInt() and 65535
        val y = data.short.toInt() and 65535
        val updated = picture.copy(pointerX = if (x == 65535) null else x/65534f, pointerY = if (y == 65535) null else y/65534f)
        current = updated
        listener.picture(updated)
    }
    private data class BandwidthProbe(val id: Int, val sent: Long, var first: Long = 0)

    private inner class Path(private val host: Remote, val route: Route) {
        var failure: ConnectionWait? = null
            private set
        var track: VideoTrack? = null
        var samples = 0
        var counted = 0
        var lastMeasurement = 0
        var rtt = 0.0
        var bitrate = 350_000.0
        private var pc: PeerConnection? = null
        private var attempt: Job? = null
        private var started = 0L
        private var deadline = 0L
        private var heard = 0L
        private var sequence = 0
        private val channels = mutableMapOf<String, DataChannel>()
        private val pending = mutableMapOf<Int, Probe>()
        private val recent = ArrayDeque<Boolean>()
        private var bandwidthProbe: BandwidthProbe? = null
        private var measuredAt = 0L
        private var small = 0.0
        private var big = 0.0
        private var nextProbe = 0L
        private var lastCapacityProbe = 0L
        private var feedbackSequence = 0
        val connection get() = pc

        fun loss() = recent.count { !it } * 100.0 / max(16, recent.size)
        fun measured() = measuredAt > 0 && now() - measuredAt < 16_000
        fun score() = rtt + 32_768_000 / bitrate + loss() * 12
        fun feedback(age: Int) {
            send("fast", message("feedback").put("sequence", ++feedbackSequence)
                .put("bitrate", bitrate.roundToInt()).put("measured", measured())
                .put("rtt", rtt.roundToInt()).put("loss", loss()).put("age", age))
        }
        fun viable() = heard > 0 && now() - heard < 2700 && channels["control"]?.state() == DataChannel.State.OPEN
        fun awaitingRecovery() = heard > 0 && now() - heard < 8500 && channels["control"]?.state() == DataChannel.State.OPEN

        fun tick() {
            val time = now()
            if (closed || attempt?.isActive == true) return
            if (pc == null) {
                if (time >= deadline) attempt = scope.launch { open() }
                return
            }
            // Allow a short outage plus a probe round trip on a previously healthy connection.
            if ((heard == 0L && time - started > 13_000) || (heard > 0 && time - heard > 8500)) {
                reset()
                return
            }
            probe()
        }

        fun probe() {
            val time = now()
            if (time < nextProbe || channels["fast"]?.state() != DataChannel.State.OPEN) return
            val busy = this == active && (time - activePixels < 3000 || current?.mode == "video")
            nextProbe = time + if (busy || heard == 0L) 800 else 1100
            for ((id, probe) in pending.toMap()) {
                if (time - probe.sent >= 2400) {
                    pending.remove(id)
                    record(false)
                }
            }
            val id = ++sequence
            val probeInterval = when {
                !measured() -> 1_600
                this != active -> 10_000
                bitrate <= 96_000 -> 5_200
                bitrate <= 180_000 -> 3_600
                else -> 2_400
            }
            val requestProbe = lastCapacityProbe == 0L || time - lastCapacityProbe >= probeInterval
            val size = if (requestProbe) 940 else 12
            if (requestProbe) bandwidthProbe = BandwidthProbe(id, time)
            if (send("fast", message("ping").put("id", id).put("bytes", size).put("bandwidth_probe", requestProbe))) {
                pending[id] = Probe(time, size)
                if (requestProbe) lastCapacityProbe = time
            }
        }

        fun pong(id: Int, padding: Int) {
            val probe = pending.remove(id) ?: return
            val arrived = now()
            if (heard > 0 && arrived - heard >= 2700) {
                recent.clear()
                pending.clear()
                measuredAt = 0
                lastCapacityProbe = 0
                rtt = 0.0
            }
            heard = arrived
            samples++
            lastMeasurement = id
            record(true)
            val elapsed = (heard - probe.sent).toDouble()
            rtt = average(rtt, elapsed, 0.35)
            if (!measured()) {
                if (padding > 900) big = average(big, elapsed, .5)
                else if (probe.bytes <= 900) small = average(small, elapsed, .4)
                if (small > 0 && big > 0) bitrate = probeRate(928, big - small)
            }
        }

        fun measureBandwidth(id: Int, part: Int, bytes: Int, arrival: Long): Boolean {
            val probe = bandwidthProbe?.takeIf { it.id == id && arrival - it.sent <= 2400 && bytes == 760 } ?: return false
            if (part == 0) {
                probe.first = arrival
            } else if (part == 1 && probe.first > 0) {
                val estimate = probeRate(bytes, (arrival - probe.first).toDouble())
                bitrate = if (measured() && estimate > bitrate) (estimate + bitrate) / 2 else estimate
                measuredAt = arrival
                bandwidthProbe = null
                return true
            }
            return false
        }

        private fun probeRate(bytes: Int, gap: Double) =
            (bytes * 8000.0 / max(1.2, gap)).coerceIn(12_000.0, 7_000_000.0)

        fun send(channel: String, value: JSONObject, maxBuffered: Long = 2400): Boolean =
            send(channel, value.toString().encodeToByteArray(), maxBuffered, binary = false)

        fun send(channel: String, value: ByteArray, maxBuffered: Long, binary: Boolean = true): Boolean {
            val handle = channels[channel] ?: return false
            if (handle.state() != DataChannel.State.OPEN || handle.bufferedAmount() > maxBuffered) return false
            return handle.send(DataChannel.Buffer(ByteBuffer.wrap(value), binary))
        }

        private fun record(value: Boolean) {
            recent.add(value)
            if (recent.size > 24) recent.removeFirst()
        }

        fun reset(wait: Long = 1250) {
            attempt?.cancel()
            attempt = null
            for (channel in channels.values) { channel.unregisterObserver(); channel.close(); channel.dispose() }
            channels.clear()
            val old = pc
            pc = null
            old?.close()
            old?.dispose()
            pending.clear()
            bandwidthProbe = null
            measuredAt = 0
            nextProbe = 0
            lastCapacityProbe = 0
            recent.clear()
            heard = 0
            samples = 0
            rtt = 0.0
            small = 0.0
            big = 0.0
            bitrate = 350_000.0
            track = null
            deadline = now() + wait
        }

        private suspend fun open() {
            failure = null
            started = now()
            try {
                val offered = Api.call(host, route, "offer")
                if (closed) return
                val array = offered.getJSONArray("ice_servers")
                val servers = (0 until array.length()).map { index ->
                    val ice = array.getJSONObject(index)
                    val urls = ice.getJSONArray("urls")
                    PeerConnection.IceServer.builder((0 until urls.length()).map(urls::getString))
                        .setUsername(ice.getString("username")).setPassword(ice.getString("credential"))
                        .createIceServer()
                }
                val config = PeerConnection.RTCConfiguration(servers).apply {
                    sdpSemantics = PeerConnection.SdpSemantics.UNIFIED_PLAN
                    bundlePolicy = PeerConnection.BundlePolicy.MAXBUNDLE
                    if (route.kind == "kamatera") iceTransportsType = PeerConnection.IceTransportsType.RELAY
                }
                val observer = Observer(this)
                val peer = engine.factory.createPeerConnection(config, observer) ?: error("Could not start WebRTC.")
                observer.connection = peer
                pc = peer
                sdp { peer.setRemoteDescription(it, SessionDescription(SessionDescription.Type.OFFER, offered.getString("sdp"))) }
                val answer = sdp { peer.createAnswer(it, MediaConstraints()) } ?: error("The viewer could not answer.")
                sdp { peer.setLocalDescription(it, answer) }
                val end = now() + 1600
                while (peer.iceGatheringState() != PeerConnection.IceGatheringState.COMPLETE && now() < end) delay(25)
                val local = peer.localDescription ?: error("Missing local connection details.")
                Api.call(host, route, "answer", JSONObject().put("session", offered.getString("session")).put("sdp", local.description))
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (problem: Exception) {
                failure = when (problem.message) {
                    "device is not paired", "device session revoked", "This device key is missing. Pair again." ->
                        ConnectionWait.PairAgain
                    "The host identity could not be verified." -> ConnectionWait.IdentityMismatch
                    else -> ConnectionWait.Route
                }
                reset()
            }
        }

        private inner class Observer(private val path: Path) : PeerConnection.Observer {
            var connection: PeerConnection? = null

            override fun onSignalingChange(newState: PeerConnection.SignalingState?) {}
            override fun onIceConnectionChange(newState: PeerConnection.IceConnectionState?) {}
            override fun onIceConnectionReceivingChange(receiving: Boolean) {}
            override fun onIceGatheringChange(newState: PeerConnection.IceGatheringState?) {}
            override fun onIceCandidate(candidate: IceCandidate?) {}
            override fun onIceCandidatesRemoved(candidates: Array<out IceCandidate>?) {}
            override fun onAddStream(stream: MediaStream?) {}
            override fun onRemoveStream(stream: MediaStream?) {}
            override fun onRenegotiationNeeded() {}
            override fun onAddTrack(receiver: RtpReceiver?, mediaStreams: Array<out MediaStream>?) {}

            override fun onConnectionChange(newState: PeerConnection.PeerConnectionState?) {
                if (newState == PeerConnection.PeerConnectionState.FAILED) scope.launch {
                    if (connection != null && connection == pc) path.reset()
                }
            }

            override fun onTrack(transceiver: RtpTransceiver?) {
                val incoming = transceiver?.receiver?.track() as? VideoTrack ?: return
                scope.launch {
                    if (closed || connection != pc) return@launch
                    track = incoming
                    if (path == active) listener.track(incoming)
                }
            }

            override fun onDataChannel(channel: DataChannel?) {
                if (channel == null) return
                val label = channel.label()
                scope.launch {
                    if (closed || connection != pc) { channel.dispose(); return@launch }
                    if (label !in listOf("fast", "control", "pixels")) { channel.dispose(); return@launch }
                    channels[label] = channel
                    channel.registerObserver(object : DataChannel.Observer {
                        override fun onBufferedAmountChange(previousAmount: Long) {}
                        override fun onStateChange() {
                            if (label == "fast") scope.launch {
                                if (!closed && connection == pc) path.probe()
                            }
                        }
                        override fun onMessage(buffer: DataChannel.Buffer) {
                            val arrival = now()
                            val packet = ByteArray(buffer.data.remaining()).also(buffer.data::get)
                            scope.launch {
                                if (closed || connection != pc) return@launch
                                runCatching {
                                    if (buffer.binary && label == "pixels") onPixels(path, packet)
                                    else if (buffer.binary && label == "fast") onFastPacket(path, packet)
                                    else if (!buffer.binary) onText(path, JSONObject(String(packet, Charsets.UTF_8)), arrival)
                                }
                            }
                        }
                    })
                    if (label == "fast") path.probe()
                }
            }
        }
    }

    private suspend fun sdp(apply: (SdpObserver) -> Unit): SessionDescription? = suspendCancellableCoroutine { continuation ->
        apply(object : SdpObserver {
            override fun onCreateSuccess(description: SessionDescription?) { if (continuation.isActive) continuation.resume(description) }
            override fun onSetSuccess() { if (continuation.isActive) continuation.resume(null) }
            override fun onCreateFailure(problem: String?) { failed(problem) }
            override fun onSetFailure(problem: String?) { failed(problem) }
            private fun failed(problem: String?) {
                if (continuation.isActive) continuation.resumeWithException(IllegalStateException(problem ?: "WebRTC negotiation failed."))
            }
        })
    }
}

private fun now() = SystemClock.elapsedRealtime()
private fun average(old: Double, next: Double, ratio: Double) = if (old == 0.0) next else old * (1 - ratio) + next * ratio
