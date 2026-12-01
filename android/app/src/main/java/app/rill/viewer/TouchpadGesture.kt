package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.PointerInputChange
import kotlin.math.abs

internal sealed interface TouchpadAction {
    data class Move(val delta: Offset, val startDrag: Boolean = false) : TouchpadAction
    data class Scroll(val delta: Int) : TouchpadAction
    data class Click(val button: Int) : TouchpadAction
    data class Zoom(val at: Offset, val pan: Offset, val factor: Float) : TouchpadAction
}

internal class TouchpadGesture(
    private val first: PointerInputChange,
    private val slop: Float,
    private val holdMillis: Long,
    private val scrollStep: Float,
    heldDrag: Boolean = false,
) {
    private enum class Mode { Pending, Move, Scroll, Zoom, Ignore }

    private var mode = Mode.Pending
    private var dragging = heldDrag
    private val origins = mutableMapOf(first.id to first.position)
    private var pairCenter = Offset.Zero
    private var pairSpan = Offset.Zero
    private var tapPossible = true
    private var scroll = 0f
    var cancelled = false
        private set

    fun update(event: List<PointerInputChange>): TouchpadAction? {
        if (cancelled) return null
        val changes = event.filter { it.pressed || it.previousPressed }
        if (changes.isEmpty()) return null
        val newContacts = changes.filter { it.pressed && !it.previousPressed }
        val pairing = origins.size == 1 && newContacts.size == 1
        newContacts.forEach { origins[it.id] = it.position }
        val pressed = changes.count { it.pressed }
        if (changes.any { it.isConsumed } || origins.size > 2 || (pairing && pressed != 2) ||
            (mode == Mode.Move && origins.size != 1)) {
            cancelled = true
            return null
        }

        val heldMillis = changes.first().uptimeMillis - first.uptimeMillis
        val action = if (origins.size == 1) updatePointer(changes.single(), heldMillis)
            else updatePair(changes, pressed, pairing)
        if (action != null) return action
        if (pressed == 0 && mode == Mode.Pending && tapPossible && heldMillis < holdMillis) {
            return TouchpadAction.Click(if (origins.size == 1) 0 else 2)
        }
        return null
    }

    private fun updatePointer(change: PointerInputChange, heldMillis: Long): TouchpadAction? {
        val displacement = change.position - first.position
        val distance = displacement.getDistance()
        if (mode == Mode.Pending && distance > slop) {
            if (!change.pressed) {
                tapPossible = false
                return null
            }
            mode = Mode.Move
            val startDrag = !dragging && heldMillis >= holdMillis
            dragging = dragging || startDrag
            // The movement used to recognize a drag can include the finger shifting as it presses.
            val delta = if (dragging) displacement * ((distance - slop) / distance) else displacement
            return TouchpadAction.Move(delta, startDrag)
        }
        val delta = change.position - change.previousPosition
        // A drag ends at the last pressed sample. Lifting the finger can shift its reported center.
        return if (mode == Mode.Move && (change.pressed || !dragging) && delta != Offset.Zero) {
            TouchpadAction.Move(delta)
        } else null
    }

    private fun updatePair(changes: List<PointerInputChange>, pressed: Int, pairing: Boolean): TouchpadAction? {
        if (mode == Mode.Ignore) return null
        if (changes.any { (it.position - origins.getValue(it.id)).getDistance() > slop }) tapPossible = false
        if (pressed != 2) return null

        val a = changes.first { it.id == first.id }
        val b = changes.first { it.id != first.id }
        val center = (a.position + b.position) / 2f
        val span = b.position - a.position
        if (pairing) {
            pairCenter = center
            pairSpan = span
            return null
        }

        val travel = center - pairCenter
        val distance = span.getDistance()
        if (mode == Mode.Zoom) {
            val previous = (b.previousPosition - a.previousPosition).getDistance()
            val at = (a.previousPosition + b.previousPosition) / 2f
            return zoom(at, center - at, previous, distance)
        }
        if ((span - pairSpan).getDistance() / 2f > slop) {
            val startDistance = pairSpan.getDistance()
            if (mode == Mode.Pending && abs(distance - startDistance) / 2f > slop) {
                mode = Mode.Zoom
                return zoom(pairCenter, travel, startDistance, distance)
            }
            // A twist or a change of intent after scrolling cannot start a click or zoom.
            mode = Mode.Ignore
            return null
        }
        if (mode == Mode.Pending) {
            // Keep a moving pinch eligible until a vertical swipe actually scrolls.
            if (abs(travel.y) <= maxOf(slop, abs(travel.x)) || abs(travel.y) < scrollStep) return null
            mode = Mode.Scroll
            scroll = travel.y
        } else {
            scroll += center.y - (a.previousPosition.y + b.previousPosition.y) / 2f
        }
        val steps = (scroll / scrollStep).toInt().coerceIn(-4, 4)
        scroll -= steps * scrollStep
        return if (steps == 0) null else TouchpadAction.Scroll(steps * 120)
    }

    private fun zoom(at: Offset, pan: Offset, previous: Float, distance: Float): TouchpadAction.Zoom? {
        if (previous <= 0f || distance <= 0f) return null
        val factor = distance / previous
        return if (pan != Offset.Zero || factor != 1f) TouchpadAction.Zoom(at, pan, factor) else null
    }
}
