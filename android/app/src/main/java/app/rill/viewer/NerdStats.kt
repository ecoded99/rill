package app.rill.viewer

import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import org.webrtc.RTCStatsReport
import java.util.Locale
import kotlin.math.roundToLong

internal enum class Recovery { Initial, Playing, Waiting, Redialed }

internal data class NerdStats(
    val mode: String?,
    val recovery: Recovery,
    val path: IcePath? = null,
    val rttMs: Double? = null,
    val receiveKbps: Double? = null,
    val videoLoss: Double? = null,
    val videoSize: Pair<Long, Long>? = null,
    val decodedFps: Double? = null,
    val droppedFrames: Long? = null,
)

internal enum class IcePath { Direct, Relay }

internal class NerdStatsSampler {
    private data class Traffic(val id: String, val pairId: String?, val timeUs: Double, val bytes: Double?)
    private data class Video(val id: String, val pairId: String?, val timeUs: Double,
                             val received: Double?, val lost: Double?, val decoded: Double?)
    private var traffic: Traffic? = null
    private var video: Video? = null

    fun resetVideo() { video = null }

    fun read(report: RTCStatsReport, stats: NerdStats): NerdStats {
        val entries = report.statsMap
        val inbound = entries.values.firstOrNull {
            it.type == "inbound-rtp" && (it.members["kind"] ?: it.members["mediaType"]) == "video"
        }
        val transports = entries.values.filter { it.type == "transport" }
        val transport = transports.firstOrNull { it.id == inbound?.members?.get("transportId") } ?: transports.singleOrNull()
        val pairId = transport?.members?.get("selectedCandidatePairId") as? String
        val pair = pairId?.let(entries::get)?.takeIf { it.type == "candidate-pair" }?.members
        val local = (pair?.get("localCandidateId") as? String)?.let(entries::get)?.members?.get("candidateType")
        val remote = (pair?.get("remoteCandidateId") as? String)?.let(entries::get)?.members?.get("candidateType")
        val path = when {
            local == "relay" || remote == "relay" -> IcePath.Relay
            direct(local) && direct(remote) -> IcePath.Direct
            else -> null
        }
        val rttMs = number(pair?.get("currentRoundTripTime"))?.times(1000)
        val previousTraffic = traffic
        val currentTraffic = transport?.let { Traffic(it.id, pairId, it.timestampUs, number(it.members["bytesReceived"])) }
        traffic = currentTraffic
        val receiveKbps = if (previousTraffic != null && currentTraffic != null && currentTraffic.id == previousTraffic.id &&
            currentTraffic.pairId == previousTraffic.pairId && currentTraffic.timeUs > previousTraffic.timeUs
        ) delta(currentTraffic.bytes, previousTraffic.bytes)?.let { it * 8000 / (currentTraffic.timeUs - previousTraffic.timeUs) }
        else null
        val network = stats.copy(path = path, rttMs = rttMs, receiveKbps = receiveKbps)

        val previousVideo = video
        video = null
        if (stats.mode != "video" || inbound == null) return network
        val members = inbound.members
        val currentVideo = Video(inbound.id, pairId, inbound.timestampUs, number(members["packetsReceived"]),
            number(members["packetsLost"], Double.NEGATIVE_INFINITY), number(members["framesDecoded"]))
        video = currentVideo
        val width = number(members["frameWidth"], 1.0)?.toLong()
        val height = number(members["frameHeight"], 1.0)?.toLong()
        val size = if (width != null && height != null) width to height else null
        val dropped = number(members["framesDropped"])?.toLong()
        if (previousVideo == null || previousVideo.id != currentVideo.id || previousVideo.pairId != currentVideo.pairId ||
            currentVideo.timeUs <= previousVideo.timeUs
        ) return network.copy(videoSize = size, droppedFrames = dropped)

        val fps = delta(currentVideo.decoded, previousVideo.decoded)?.let { it * 1_000_000 / (currentVideo.timeUs - previousVideo.timeUs) }
        val received = delta(currentVideo.received, previousVideo.received)
        val lost = delta(currentVideo.lost, previousVideo.lost)
        val loss = if (received != null && lost != null && received + lost > 0) lost * 100 / (received + lost) else null
        return network.copy(videoSize = size, decodedFps = fps, videoLoss = loss, droppedFrames = dropped)
    }

    private fun number(value: Any?, minimum: Double = 0.0): Double? =
        (value as? Number)?.toDouble()?.takeIf { it.isFinite() && it >= minimum }

    private fun delta(value: Double?, previous: Double?): Double? =
        if (value != null && previous != null && value >= previous) value - previous else null

    private fun direct(type: Any?) = type == "host" || type == "srflx" || type == "prflx"
}

private fun NerdStats.rows() = listOf(
    "Mode" to when (mode) { "video" -> "Video"; "patches" -> "Patches"; else -> null },
    "Path" to when (path) { IcePath.Direct -> "Direct ICE"; IcePath.Relay -> "TURN relay"; null -> null },
    "Recovery" to when (recovery) {
        Recovery.Initial -> "Connecting"
        Recovery.Playing -> if (mode != null) "Playing" else "Waiting for picture"
        Recovery.Waiting -> "Waiting for picture"
        Recovery.Redialed -> "Reconnecting"
    },
    "ICE RTT" to rttMs?.let { "${it.roundToLong()} ms" },
    "Receive rate" to receiveKbps?.let { "${it.roundToLong()} kbps" },
    "Video packet loss" to videoLoss?.let { String.format(Locale.ROOT, "%.1f%%", it) },
    "Decoded size" to videoSize?.let { (width, height) -> "$width × $height" },
    "Decoded FPS" to decodedFps?.let { String.format(Locale.ROOT, "%.1f", it) },
    "Dropped frames" to droppedFrames?.toString(),
)

@Composable
internal fun NerdStatsPanel(stats: NerdStats?, dismiss: () -> Unit, modifier: Modifier = Modifier) {
    Surface(modifier.width(248.dp), shape = RoundedCornerShape(8.dp), tonalElevation = 4.dp) {
        Column(Modifier.verticalScroll(rememberScrollState()).padding(horizontal = 12.dp, vertical = 4.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Text("Nerd stats", Modifier.weight(1f).semantics { heading() }, style = MaterialTheme.typography.titleSmall)
                TextButton(onClick = dismiss, modifier = Modifier.heightIn(min = 48.dp)) { Text("Close") }
            }
            (stats ?: NerdStats(null, Recovery.Initial)).rows().forEach { (label, value) ->
                if (value != null) {
                    Row(Modifier.fillMaxWidth().padding(vertical = 2.dp).semantics(mergeDescendants = true) {},
                        horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Text(label, Modifier.weight(1f), style = MaterialTheme.typography.bodySmall)
                        Text(value, Modifier.weight(1f, fill = false), style = MaterialTheme.typography.bodySmall)
                    }
                }
            }
            Spacer(Modifier.height(4.dp))
        }
    }
}
