package app.rill.viewer

import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

internal enum class ConnectionWait { Image, HostDisplay, Route, PairAgain, IdentityMismatch }

internal class ConnectionFeedback(
    private val scope: CoroutineScope,
    private val settle: suspend () -> Unit = { delay(750) },
) {
    var message by mutableStateOf<String?>(null)
        private set
    private var reason: ConnectionWait? = null
    private var hasImage = false
    private var visibleWait = false
    private var reveal: Job? = null

    fun connecting() {
        clear()
        message = "Connecting… Looking for the PC."
    }

    fun waiting(next: ConnectionWait, showingImage: Boolean) {
        val previous = reason
        // Keep the most useful explanation until pixels arrive. A route or status
        // change on its own can neither resolve the wait nor restart the timer.
        val strongest = if (previous == null || next > previous) next else previous
        if (strongest == previous && showingImage == hasImage) return
        reason = strongest
        hasImage = showingImage
        if (visibleWait) {
            updateMessage()
        } else if (reveal == null) {
            reveal = scope.launch {
                settle()
                visibleWait = true
                updateMessage()
            }
        }
    }

    fun clear() {
        reveal?.cancel()
        reveal = null
        reason = null
        visibleWait = false
        hasImage = false
        message = null
    }

    private fun updateMessage() {
        message = when (reason) {
            ConnectionWait.Image -> if (hasImage) "Waiting for a fresh image. Showing the last image."
                else "Waiting for the first image. Connected to the PC."
            ConnectionWait.HostDisplay -> if (hasImage) "Waiting for the PC’s display. Showing the last image."
                else "Waiting for the PC’s display. Check that it has an active display."
            ConnectionWait.Route -> {
                val stale = if (hasImage) " Showing the last image." else ""
                "Reconnecting…$stale Check that Rill is sharing on the PC and both devices are online."
            }
            ConnectionWait.PairAgain -> "Pair this PC again. It no longer recognizes this device."
            ConnectionWait.IdentityMismatch -> "The PC’s identity could not be verified. Check the PC before pairing again."
            null -> null
        }
    }
}
