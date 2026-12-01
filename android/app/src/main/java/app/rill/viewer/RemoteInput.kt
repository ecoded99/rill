package app.rill.viewer

import android.os.SystemClock
import android.view.KeyEvent
import android.view.ViewTreeObserver
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject

private const val DESKTOP_PAUSED = "Waiting for the active Windows desktop. Remote control will resume when it is ready."

internal fun Offset.pointerPixel(picture: Picture): IntOffset {
    fun pixel(coordinate: Float, size: Int): Int {
        val extent = size.coerceAtLeast(1)
        return (coordinate.toDouble() * extent).toInt().coerceIn(0, extent - 1)
    }
    return IntOffset(pixel(x, picture.sourceWidth), pixel(y, picture.sourceHeight))
}

internal class RemoteInput(
    private val scope: CoroutineScope,
    private val ready: () -> Boolean,
    private val picture: () -> Picture?,
    private val send: (String, JSONObject) -> Boolean,
    private val sendMove: (JSONObject, Boolean) -> Boolean,
    private val sendText: (String) -> Int?,
    private val clock: () -> Long = SystemClock::elapsedRealtime,
    private val sendClick: (JSONObject) -> Int? = { null },
) {
    var touchpad by mutableStateOf(false)
        private set
    var dragging by mutableStateOf(false)
        private set
    var pointer by mutableStateOf<Offset?>(null)
        private set
    val displayedPointer get() = pointer ?: if (gestureInProgress) gesturePointer else hostPointer()
    private var pointerSettle: Job? = null
    private var gestureInProgress by mutableStateOf(false)
    private var gesturePointer: Offset? = null
    private var gestureMoved = false
    private var nextMove = 0L
    private var moveDirty = false
    private var pendingMove: Job? = null
    private var desktopReady by mutableStateOf(true)
    val desktopMessage get() = if (desktopReady) null else DESKTOP_PAUSED
    private var windowActive = false
    private var activityFocused = false
    private var popupFocused = false
    private var pendingBlur: Job? = null
    private var gestureEpoch = 0L
    private var dragEpoch: Long? = null
    private var pendingClick: Int? = null
    private var clickNotice: Job? = null
    var clickMessage by mutableStateOf<String?>(null)
        private set
    private val heldKeys = mutableSetOf<Int>()
    var keyboardOpen by mutableStateOf(false)
        private set
    var editingText = false
    val keyboard = RemoteKeyQueue(
        sendText = { if (canSend()) sendText(it) else null },
        sendKey = { code, down -> canSend() && send("key", JSONObject().put("key", code).put("down", down)) },
        releaseKeys = ::releaseControls,
    )

    fun changeKeyboard(open: Boolean) {
        if (!open) editingText = false
        keyboardOpen = open
    }

    fun navigationKey(code: Int) {
        keyboard.stroke(code)
    }

    fun sendDraft(text: String): Boolean {
        if (!canSend() || picture()?.textInput != true || text.isEmpty()) return false
        keyboard.commit(text)
        return true
    }

    fun changeTouchpad(enabled: Boolean) {
        if (enabled == touchpad) return
        if (!enabled) {
            release()
            resetPointer()
        }
        touchpad = enabled
    }

    fun setWindowActive(active: Boolean) {
        if (windowActive == active) return
        windowActive = active
        if (!active) {
            activityFocused = false
            popupFocused = false
            pendingBlur?.cancel()
            pendingBlur = null
            release()
        }
    }

    fun setWindowFocus(focused: Boolean, popup: Boolean = false) {
        if (popup) {
            popupFocused = focused
        } else {
            if (activityFocused && !focused) {
                if (dragEpoch != null) endDrag()
                gestureEpoch++
                gestureInProgress = false
                gesturePointer = null
                discardMove()
                if (!dragging) settlePointer()
            }
            activityFocused = focused
        }
        if (activityFocused || popupFocused) {
            pendingBlur?.cancel()
            pendingBlur = null
        } else if (windowActive && pendingBlur == null) {
            // Android reports the old window's loss before the in-app popup gains focus.
            pendingBlur = scope.launch {
                delay(48)
                pendingBlur = null
                release()
            }
        }
    }

    fun windowsDesktopReady(ready: Boolean) {
        if (desktopReady == ready) return
        desktopReady = ready
        if (!ready) {
            release()
            resetPointer()
        }
    }

    private fun canSend() = desktopReady && windowActive && (activityFocused || popupFocused) && ready()

    private fun canTrackGesture() = touchpad && activityFocused && canSend()

    fun beginGesture(): Long? {
        if (!canTrackGesture()) return null
        gesturePointer = displayedPointer
        gestureInProgress = true
        // Keep the shown target steady while the finger is down, even if a
        // delayed host position arrives or the previous move times out.
        pointerSettle?.cancel()
        pointerSettle = null
        return gestureEpoch
    }

    fun acceptsGesture(epoch: Long) = gestureInProgress && epoch == gestureEpoch && canTrackGesture()

    fun finishGesture(epoch: Long, completed: Boolean) {
        if (epoch != gestureEpoch) return
        if (!completed) {
            discardMove()
            if (dragging) release()
        } else if (dragEpoch == epoch) {
            endDrag()
        } else if (gestureMoved) {
            // A final reliable move keeps a dropped fast packet from leaving the
            // real cursor behind after the finger lifts.
            flushMove(ordered = true, force = !hostAtPointer())
        }
        gestureInProgress = false
        gesturePointer = null
        if (!dragging) settlePointer()
        gestureMoved = false
    }

    private fun hostPointer(): Offset? {
        val frame = picture()
        val x = frame?.pointerX ?: return null
        val y = frame.pointerY ?: return null
        return Offset(x, y).takeIf { x in 0f..1f && y in 0f..1f }
    }

    private fun position() = displayedPointer ?: Offset(.5f, .5f)

    private fun buttonTarget() = displayedPointer ?: Offset(.5f, .5f).takeUnless { picture()?.nativeCursor == true }

    private fun hostAtPointer(): Boolean {
        val local = pointer ?: return true
        val actual = hostPointer() ?: return false
        val frame = picture() ?: return false
        return actual.pointerPixel(frame) == local.pointerPixel(frame)
    }

    fun hostPointerChanged() {
        if (pointerSettle != null && hostAtPointer()) resetPointer()
    }

    private fun settlePointer() {
        if (gestureInProgress || dragging || pendingClick != null) return
        pointerSettle?.cancel()
        if (pointer == null || hostAtPointer()) {
            resetPointer()
            return
        }
        pointerSettle = scope.launch {
            delay(650)
            pointer = null
            pointerSettle = null
        }
    }

    private fun coordinates(point: Offset = position()) = JSONObject().put("x", point.x.toDouble()).put("y", point.y.toDouble())

    fun move(delta: Offset): Offset? {
        if (!canSend()) return null
        val point = position()
        val next = Offset((point.x + delta.x).coerceIn(0f, 1f), (point.y + delta.y).coerceIn(0f, 1f))
        if (next == point) return next
        pointerSettle?.cancel()
        pointerSettle = null
        pointer = next
        gestureMoved = true
        moveDirty = true
        val wait = nextMove - clock()
        if (wait <= 0) {
            flushMove()
        } else if (pendingMove == null) {
            pendingMove = scope.launch {
                delay(wait)
                pendingMove = null
                flushMove()
            }
        }
        return next
    }

    private fun flushMove(ordered: Boolean = dragging, force: Boolean = false) {
        val dirty = moveDirty || force
        discardMove()
        if (!dirty || !canSend()) return
        nextMove = clock() + 32
        moveDirty = !sendMove(coordinates(), ordered)
    }

    private fun discardMove() {
        pendingMove?.cancel()
        pendingMove = null
        moveDirty = false
    }

    private fun button(button: Int, down: Boolean, where: Offset = position()) =
        send("button", coordinates(where).put("button", button).put("down", down))

    fun click(button: Int) {
        if (dragging) {
            reportClickFailure("Drop the held mouse button before clicking.")
            return
        }
        if (!canSend()) {
            reportClickFailure(desktopMessage ?: "Wait for a live picture before clicking.")
            return
        }
        val where = buttonTarget()
        if (where == null) {
            reportClickFailure("Move the pointer onto the shared display before clicking.")
            return
        }
        discardMove()
        gestureMoved = false
        pointer = where
        if (picture()?.clickReceipt == true) {
            pointerSettle?.cancel()
            pointerSettle = null
            clickNotice?.cancel()
            clickMessage = null
            pendingClick = sendClick(coordinates(where).put("button", button))
            if (pendingClick == null) reportClickFailure("Couldn’t send the click to Windows.")
            else clickNotice = scope.launch {
                delay(4_000)
                reportClickFailure("Windows didn’t confirm the click.")
            }
            return
        }
        if (!button(button, true, where)) reportClickFailure("Couldn’t send the click to Windows.")
        else if (!button(button, false, where)) {
            release()
            reportClickFailure("Couldn’t send the click to Windows.")
        }
        settlePointer()
    }

    fun clickResult(serial: Int, applied: Boolean, reason: String? = null) {
        if (pendingClick != serial) return
        pendingClick = null
        clickNotice?.cancel()
        if (applied) settlePointer()
        else reportClickFailure(when (reason) {
            "display_changed" -> "The shared display changed. Tap again when the picture updates."
            "capture_unavailable" -> "Rill is waiting for a fresh Windows image. Tap again when the picture updates."
            "outside_display" -> "The pointer is outside the shared display."
            "pointer_position_changed" -> "Windows couldn’t move the pointer to the click target."
            "desktop_unavailable" -> DESKTOP_PAUSED
            "input_unavailable" -> "The Windows input service didn’t confirm the click."
            "windows_rejected" -> "Windows rejected the mouse input."
            else -> "Windows couldn’t apply the click."
        })
    }

    private fun reportClickFailure(message: String) {
        pendingClick = null
        settlePointer()
        clickNotice?.cancel()
        clickMessage = message
        clickNotice = scope.launch { delay(3_000); clickMessage = null }
    }

    fun startDrag(epoch: Long? = null): Boolean {
        if (epoch != null && !acceptsGesture(epoch)) return false
        if (canSend() && !dragging) {
            val where = buttonTarget() ?: return false
            discardMove()
            dragging = button(0, true, where)
            if (dragging) {
                pointer = where
                pointerSettle?.cancel()
                pointerSettle = null
                dragEpoch = epoch
            }
        }
        return dragging
    }

    fun toggleDrag() {
        if (dragging) endDrag() else startDrag()
    }

    private fun endDrag() {
        if (!dragging) return
        // Button-up carries the latest absolute position on the ordered channel.
        discardMove()
        if (!canSend() || !button(0, false)) release()
        dragging = false
        dragEpoch = null
        settlePointer()
    }

    fun scroll(delta: Int) {
        if (canSend() && !dragging) {
            discardMove()
            send("scroll", coordinates().put("dy", delta))
        }
    }

    fun hardwareKey(event: KeyEvent): Boolean {
        if (!touchpad && !keyboardOpen && heldKeys.isEmpty()) return false
        val code = windowsKey(event.keyCode) ?: return false
        if (editingText && (event.action != KeyEvent.ACTION_UP || code !in heldKeys)) return false
        return when (event.action) {
            KeyEvent.ACTION_DOWN -> if (canSend() && keyboard.key(code, true)) { heldKeys.add(code); true } else false
            KeyEvent.ACTION_UP -> if (heldKeys.remove(code)) { keyboard.key(code, false); true } else false
            else -> false
        }
    }

    fun release() {
        pendingClick = null
        clickNotice?.cancel()
        clickMessage = null
        releaseControls()
        keyboard.release()
    }

    fun resetPointer() {
        pointerSettle?.cancel()
        pointerSettle = null
        pointer = null
    }

    private fun releaseControls() {
        gestureEpoch++
        gestureInProgress = false
        gesturePointer = null
        gestureMoved = false
        discardMove()
        send("release", JSONObject())
        dragging = false
        dragEpoch = null
        nextMove = 0
        heldKeys.clear()
        settlePointer()
    }
}

@Composable
internal fun TrackRemotePopupFocus(input: RemoteInput) {
    val view = LocalView.current
    DisposableEffect(input, view) {
        val listener = ViewTreeObserver.OnWindowFocusChangeListener { input.setWindowFocus(it, popup = true) }
        view.viewTreeObserver.addOnWindowFocusChangeListener(listener)
        input.setWindowFocus(view.hasWindowFocus(), popup = true)
        onDispose {
            view.viewTreeObserver.removeOnWindowFocusChangeListener(listener)
            input.setWindowFocus(false, popup = true)
        }
    }
}

internal fun windowsKey(key: Int): Int? = when (key) {
    in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z -> 'A'.code + key - KeyEvent.KEYCODE_A
    in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9 -> '0'.code + key - KeyEvent.KEYCODE_0
    in KeyEvent.KEYCODE_F1..KeyEvent.KEYCODE_F12 -> 112 + key - KeyEvent.KEYCODE_F1
    in KeyEvent.KEYCODE_NUMPAD_0..KeyEvent.KEYCODE_NUMPAD_9 -> 96 + key - KeyEvent.KEYCODE_NUMPAD_0
    KeyEvent.KEYCODE_DEL -> 8
    KeyEvent.KEYCODE_TAB -> 9
    KeyEvent.KEYCODE_ENTER, KeyEvent.KEYCODE_NUMPAD_ENTER -> 13
    KeyEvent.KEYCODE_ESCAPE -> 27
    KeyEvent.KEYCODE_SPACE -> 32
    KeyEvent.KEYCODE_PAGE_UP -> 33
    KeyEvent.KEYCODE_PAGE_DOWN -> 34
    KeyEvent.KEYCODE_MOVE_END -> 35
    KeyEvent.KEYCODE_MOVE_HOME -> 36
    KeyEvent.KEYCODE_DPAD_LEFT -> 37
    KeyEvent.KEYCODE_DPAD_UP -> 38
    KeyEvent.KEYCODE_DPAD_RIGHT -> 39
    KeyEvent.KEYCODE_DPAD_DOWN -> 40
    KeyEvent.KEYCODE_INSERT -> 45
    KeyEvent.KEYCODE_FORWARD_DEL -> 46
    KeyEvent.KEYCODE_META_LEFT -> 91
    KeyEvent.KEYCODE_META_RIGHT -> 92
    KeyEvent.KEYCODE_SHIFT_LEFT -> 160
    KeyEvent.KEYCODE_SHIFT_RIGHT -> 161
    KeyEvent.KEYCODE_CTRL_LEFT -> 162
    KeyEvent.KEYCODE_CTRL_RIGHT -> 163
    KeyEvent.KEYCODE_ALT_LEFT -> 164
    KeyEvent.KEYCODE_ALT_RIGHT -> 165
    KeyEvent.KEYCODE_SEMICOLON -> 186
    KeyEvent.KEYCODE_EQUALS -> 187
    KeyEvent.KEYCODE_COMMA -> 188
    KeyEvent.KEYCODE_MINUS -> 189
    KeyEvent.KEYCODE_PERIOD -> 190
    KeyEvent.KEYCODE_SLASH -> 191
    KeyEvent.KEYCODE_GRAVE -> 192
    KeyEvent.KEYCODE_LEFT_BRACKET -> 219
    KeyEvent.KEYCODE_BACKSLASH -> 220
    KeyEvent.KEYCODE_RIGHT_BRACKET -> 221
    KeyEvent.KEYCODE_APOSTROPHE -> 222
    else -> null
}

internal fun Modifier.remoteTouchpad(
    input: RemoteInput,
    camera: ViewerCamera,
    move: State<(Offset) -> Unit>,
    zoom: State<(TouchpadAction.Zoom) -> Unit>,
    settled: State<() -> Unit>,
) = pointerInput(input, camera) {
    awaitEachGesture {
        val first = awaitFirstDown()
        val epoch = input.beginGesture() ?: return@awaitEachGesture
        first.consume()
        val gesture = TouchpadGesture(first, viewConfiguration.touchSlop,
            viewConfiguration.longPressTimeoutMillis, 26.dp.toPx(), heldDrag = input.dragging)
        var completed = false
        var zoomed = false
        try {
            do {
                val event = awaitPointerEvent()
                if (!input.acceptsGesture(epoch)) return@awaitEachGesture
                when (val action = gesture.update(event.changes)) {
                    is TouchpadAction.Move -> {
                        if (action.startDrag && !input.dragging && !input.startDrag(epoch)) return@awaitEachGesture
                        move.value(action.delta)
                    }
                    is TouchpadAction.Scroll -> input.scroll(action.delta)
                    is TouchpadAction.Click -> input.click(action.button)
                    is TouchpadAction.Zoom -> {
                        zoom.value(action)
                        zoomed = true
                    }
                    null -> Unit
                }
                if (gesture.cancelled) return@awaitEachGesture
                event.changes.forEach { it.consume() }
            } while (event.changes.any { it.pressed })
            completed = true
        } finally {
            input.finishGesture(epoch, completed)
            if (completed && zoomed) settled.value()
        }
    }
}
