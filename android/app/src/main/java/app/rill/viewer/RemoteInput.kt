package app.rill.viewer

import android.os.SystemClock
import android.view.KeyEvent
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import org.json.JSONObject
import kotlin.math.abs

private const val MAX_REMOTE_TEXT_UNITS = 256

internal class RemoteInput(
    private val ready: () -> Boolean,
    private val picture: () -> Picture?,
    private val send: (String, JSONObject) -> Boolean,
    private val sendText: (String) -> Int?,
) {
    var touchpad by mutableStateOf(false)
        private set
    var dragging by mutableStateOf(false)
        private set
    var pointer by mutableStateOf<Offset?>(null)
        private set
    private var nextMove = 0L
    private val heldKeys = mutableSetOf<Int>()
    var draft by mutableStateOf("")
        private set
    var pendingText by mutableStateOf<Int?>(null)
        private set
    var textNotice by mutableStateOf<String?>(null)
        private set

    fun changeTouchpad(enabled: Boolean) {
        if (enabled == touchpad) return
        if (!enabled) release()
        touchpad = enabled
    }

    private fun position(): Offset {
        pointer?.let { return it }
        val frame = picture()
        return Offset(frame?.pointerX ?: .5f, frame?.pointerY ?: .5f)
    }

    private fun coordinates() = JSONObject().put("x", position().x.toDouble()).put("y", position().y.toDouble())

    fun move(delta: Offset, width: Float, height: Float) {
        if (!ready()) return
        val point = position()
        pointer = Offset((point.x + delta.x / width.coerceAtLeast(1f)).coerceIn(0f, 1f),
            (point.y + delta.y / height.coerceAtLeast(1f)).coerceIn(0f, 1f))
        val now = SystemClock.elapsedRealtime()
        if (now >= nextMove) {
            nextMove = now + 32
            flushMove()
        }
    }

    fun flushMove() {
        if (ready() && pointer != null) send("move", coordinates())
    }

    private fun button(button: Int, down: Boolean) = send("button", coordinates().put("button", button).put("down", down))

    fun click(button: Int) {
        if (ready() && !dragging && button(button, true)) button(button, false)
    }

    fun startDrag(): Boolean {
        if (ready() && !dragging) dragging = button(0, true)
        return dragging
    }

    fun toggleDrag() {
        if (dragging) {
            if (!button(0, false)) release()
            dragging = false
        } else startDrag()
    }

    fun scroll(delta: Int) {
        if (ready() && !dragging) send("scroll", coordinates().put("dy", delta))
    }

    val draftTooLong: Boolean get() = draft.length > MAX_REMOTE_TEXT_UNITS
    val canSendDraft: Boolean get() = draft.isNotEmpty() && !draftTooLong && pendingText == null
    val draftLength: String get() = "${draft.length} / $MAX_REMOTE_TEXT_UNITS UTF-16 units"

    fun editDraft(value: String) {
        if (pendingText != null) return
        draft = value
        textNotice = null
    }

    fun submitDraft() {
        if (!canSendDraft) return
        pendingText = if (ready()) sendText(draft) else null
        textNotice = if (pendingText != null) "Waiting for Windows to confirm…"
            else "Could not send text. Your draft is still here."
    }

    fun textResult(serial: Int, applied: Boolean) {
        if (pendingText != serial) return
        pendingText = null
        if (applied) draft = ""
        textNotice = if (applied) "Text sent to Windows."
            else "Text unconfirmed. Check the remote window before retrying."
    }

    fun clearDraft() {
        pendingText = null
        draft = ""
        textNotice = null
    }

    private fun key(code: Int, down: Boolean) = send("key", JSONObject().put("key", code).put("down", down))

    fun tapKey(code: Int) {
        if (ready() && key(code, true)) key(code, false)
    }

    fun hardwareKey(event: KeyEvent): Boolean {
        if (!touchpad) return false
        val code = windowsKey(event.keyCode) ?: return false
        return when (event.action) {
            KeyEvent.ACTION_DOWN -> if (ready() && key(code, true)) { heldKeys.add(code); true } else false
            KeyEvent.ACTION_UP -> if (heldKeys.remove(code)) { key(code, false); true } else false
            else -> false
        }
    }

    fun release() {
        send("release", JSONObject())
        dragging = false
        pointer = null
        nextMove = 0
        heldKeys.clear()
        pendingText?.let { textResult(it, false) }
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

internal fun Modifier.remoteTouchpad(input: RemoteInput, width: Float, height: Float) = pointerInput(input, width, height) {
    awaitEachGesture {
        val first = awaitFirstDown()
        first.consume()
        var fingers = 1
        var travel = 0f
        var scroll = 0f
        var started = false
        var dragging = false
        val scrollStep = 26.dp.toPx()
        try {
            do {
                val event = awaitPointerEvent()
                val pressed = event.changes.count { it.pressed }
                fingers = maxOf(fingers, pressed)
                val delta = event.calculatePan()
                travel += delta.getDistance()
                val justStarted = !started && travel > viewConfiguration.touchSlop
                if (justStarted) started = true
                if (started && fingers == 1 && pressed == 1) {
                    if (justStarted && !input.dragging && event.changes.first().uptimeMillis - first.uptimeMillis >=
                        viewConfiguration.longPressTimeoutMillis && input.startDrag()) dragging = true
                    input.move(delta, width, height)
                } else if (started && fingers == 2 && pressed == 2) {
                    scroll += delta.y
                    if (abs(scroll) >= scrollStep) {
                        val steps = (scroll / scrollStep).toInt().coerceIn(-4, 4)
                        input.scroll(steps * 120)
                        scroll -= steps * scrollStep
                    }
                }
                event.changes.forEach { it.consume() }
            } while (event.changes.any { it.pressed })
            if (started) input.flushMove()
            else if (fingers <= 2) input.click(if (fingers == 1) 0 else 2)
        } finally {
            if (dragging && input.dragging) input.toggleDrag()
        }
    }
}

@Composable
internal fun RemoteKeyboard(input: RemoteInput, canType: Boolean, close: () -> Unit) {
    val focus = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    AlertDialog(onDismissRequest = close, title = { Text("Remote keyboard") }, text = {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            if (canType) {
                OutlinedTextField(input.draft, input::editDraft, Modifier.fillMaxWidth().focusRequester(focus),
                    label = { Text("Text to send") }, singleLine = true,
                    readOnly = input.pendingText != null,
                    isError = input.draftTooLong,
                    supportingText = {
                        Text(if (input.draftTooLong) "Shorten text before sending. ${input.draftLength}."
                            else input.draftLength)
                    },
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                    keyboardActions = KeyboardActions(onSend = { input.submitDraft() }))
                LaunchedEffect(Unit) { focus.requestFocus(); keyboard?.show() }
            }
            input.textNotice?.let { Text(it) }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                TextButton(onClick = { input.tapKey(8) }) { Text("Delete") }
                TextButton(onClick = { input.tapKey(9) }) { Text("Tab") }
            }
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceEvenly) {
                TextButton(onClick = { input.tapKey(13) }) { Text("Enter") }
                TextButton(onClick = { input.tapKey(27) }) { Text("Esc") }
            }
        }
    }, confirmButton = {
        if (canType) TextButton(onClick = input::submitDraft,
            enabled = input.canSendDraft) { Text("Send") }
    }, dismissButton = { TextButton(onClick = close) { Text("Close") } })
}
