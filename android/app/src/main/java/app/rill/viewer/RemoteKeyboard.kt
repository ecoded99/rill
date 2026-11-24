package app.rill.viewer

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.view.KeyEvent
import android.view.View
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.view.inputmethod.TextAttribute
import androidx.annotation.RequiresApi
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView

private const val CHUNK_UNITS = 256
private const val QUEUE_LIMIT = 256

internal class RemoteKeyQueue(
    private val sendText: (String) -> Int?,
    private val sendKey: (Int, Boolean) -> Boolean,
    private val releaseKeys: () -> Unit,
) {
    private sealed interface Command {
        data class Key(val code: Int, val down: Boolean) : Command
        data class Stroke(val code: Int, val source: String = "") : Command
        data class Text(val value: String) : Command
    }

    private val commands = ArrayDeque<Command>()
    var pendingText by mutableStateOf<Int?>(null)
        private set
    var unconfirmed by mutableStateOf("")
        private set
    var epoch by mutableStateOf(0)
        private set

    fun commit(text: String) {
        if (text.isEmpty()) return
        if (text.length > CHUNK_UNITS * QUEUE_LIMIT) {
            fail(text)
            return
        }
        val added = mutableListOf<Command>()
        var start = 0
        while (start < text.length && commands.size + added.size < QUEUE_LIMIT) {
            val separator = text.indexOfAny(charArrayOf('\r', '\n', '\t'), start)
            val endOfRun = if (separator < 0) text.length else separator
            var end = minOf(endOfRun, start + CHUNK_UNITS)
            if (end > start) {
                if (end < endOfRun && text[end].isLowSurrogate() && text[end - 1].isHighSurrogate()) end--
                added += Command.Text(text.substring(start, end))
            } else {
                end = start + if (text[start] == '\r' && text.getOrNull(start + 1) == '\n') 2 else 1
                added += Command.Stroke(if (text[start] == '\t') 9 else 13, text.substring(start, end))
            }
            start = end
        }
        if (start < text.length) {
            fail(text)
            return
        }
        for (command in added) {
            val tail = commands.lastOrNull()
            if (command is Command.Text && tail is Command.Text && (pendingText == null || commands.size > 1)
                && tail.value.length + command.value.length <= CHUNK_UNITS) {
                commands.removeLast()
                commands.addLast(Command.Text(tail.value + command.value))
            } else commands.addLast(command)
        }
        drain()
    }

    fun key(code: Int, down: Boolean) = enqueue(Command.Key(code, down))

    fun stroke(code: Int, count: Int = 1) {
        if (count !in 0..QUEUE_LIMIT) {
            fail()
            return
        }
        repeat(count) { if (!enqueue(Command.Stroke(code))) return }
    }

    private fun enqueue(command: Command): Boolean {
        if (commands.size == QUEUE_LIMIT) {
            fail()
            return false
        }
        commands.addLast(command)
        return drain()
    }

    private fun drain(): Boolean {
        while (pendingText == null) {
            val sent = when (val command = commands.firstOrNull() ?: return true) {
                is Command.Key -> sendKey(command.code, command.down)
                is Command.Stroke -> sendKey(command.code, true) && sendKey(command.code, false)
                is Command.Text -> {
                    pendingText = sendText(command.value)
                    if (pendingText != null) return true
                    false
                }
            }
            if (!sent) {
                fail()
                return false
            }
            commands.removeFirst()
        }
        return true
    }

    fun textResult(serial: Int, applied: Boolean) {
        if (serial != pendingText) return
        if (applied) {
            pendingText = null
            commands.removeFirst()
            drain()
        } else fail()
    }

    fun release() {
        rememberUnconfirmed("")
        epoch++
    }

    private fun fail(extra: String = "") {
        rememberUnconfirmed(extra)
        releaseKeys()
    }

    private fun rememberUnconfirmed(extra: String) {
        val remaining = buildString {
            for (command in commands) when (command) {
                is Command.Text -> append(command.value)
                is Command.Stroke -> append(command.source)
                is Command.Key -> Unit
            }
            append(extra)
        }
        unconfirmed += remaining
        commands.clear()
        pendingText = null
    }

    fun clearRecovery() { unconfirmed = "" }
}

@Composable
internal fun RemoteTextRecovery(queue: RemoteKeyQueue, modifier: Modifier) {
    if (queue.unconfirmed.isEmpty()) return
    val context = LocalContext.current
    Surface(modifier.padding(8.dp), shape = MaterialTheme.shapes.medium, tonalElevation = 4.dp) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Text("Text unconfirmed", Modifier.padding(start = 12.dp), style = MaterialTheme.typography.bodySmall)
            TextButton(onClick = {
                runCatching {
                    context.getSystemService(ClipboardManager::class.java)
                        .setPrimaryClip(ClipData.newPlainText("Remote text", queue.unconfirmed))
                }.onSuccess { queue.clearRecovery() }
            }) { Text("Copy unconfirmed text") }
        }
    }
}

@Composable
internal fun RemoteNavigation(input: RemoteInput, modifier: Modifier) {
    val keys = listOf(
        Triple("Tab", "Tab", 9), Triple("Esc", "Escape", 27),
        Triple("←", "Left arrow", 37), Triple("↑", "Up arrow", 38),
        Triple("↓", "Down arrow", 40), Triple("→", "Right arrow", 39),
        Triple("Del", "Forward delete", 46),
    )
    Surface(modifier, color = MaterialTheme.colorScheme.surface) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            for ((label, description, code) in keys) TextButton(
                modifier = Modifier.weight(1f).semantics { contentDescription = description },
                contentPadding = PaddingValues(0.dp), onClick = { input.navigationKey(code) },
            ) { Text(label, maxLines = 1) }
        }
    }
}

@Composable
internal fun RemoteIme(input: RemoteInput, modifier: Modifier) {
    AndroidView(factory = { RemoteImeView(it, input) }, modifier = modifier,
        update = { it.updateEpoch(input.keyboard.epoch) })
}

internal class RemoteImeView(context: Context, private val input: RemoteInput) : View(context) {
    private val ime = context.getSystemService(InputMethodManager::class.java)
    private var epoch = input.keyboard.epoch
    private var connection: BaseInputConnection? = null
    private var composingBackspace = false

    init {
        isFocusableInTouchMode = true
        importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        input.imeView = this
        requestFocus()
        post {
            if (isAttachedToWindow && input.imeView === this && input.keyboardOpen) {
                ime.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
            }
        }
    }

    override fun onDetachedFromWindow() {
        if (input.imeView === this) {
            if (input.keyboardOpen) hideIme()
            input.imeView = null
        }
        connection = null
        super.onDetachedFromWindow()
    }

    private fun hideIme() {
        windowToken?.let { ime.hideSoftInputFromWindow(it, 0) }
    }

    fun dismiss() {
        finishComposition()
        // Hide while the editor still belongs to the window. AndroidView may detach it
        // before its release callback runs, at which point its window token is gone.
        hideIme()
    }

    fun finishComposition() {
        connection?.takeIf { it.editable?.isNotEmpty() == true }?.finishComposingText()
    }

    fun handleComposingKey(event: KeyEvent): Boolean {
        val editor = connection ?: return false
        if (event.keyCode == KeyEvent.KEYCODE_DEL) {
            if (event.action == KeyEvent.ACTION_UP && composingBackspace) {
                composingBackspace = false
                return true
            }
            if (event.action == KeyEvent.ACTION_DOWN) {
                composingBackspace = editor.editable?.isNotEmpty() == true &&
                    editor.deleteSurroundingTextInCodePoints(1, 0)
                return composingBackspace
            }
        }
        if (event.action == KeyEvent.ACTION_DOWN) finishComposition()
        return false
    }

    fun updateEpoch(value: Int) {
        if (value == epoch) return
        epoch = value
        composingBackspace = false
        ime.restartInput(this)
    }

    override fun onCheckIsTextEditor() = true

    override fun onCreateInputConnection(info: EditorInfo): BaseInputConnection {
        info.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
        info.imeOptions = EditorInfo.IME_ACTION_NONE or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        info.initialSelStart = 0
        info.initialSelEnd = 0
        val createdAt = epoch
        return object : BaseInputConnection(this, true) {
            private val composing = SpannableStringBuilder().also { Selection.setSelection(it, 0) }
            override fun getEditable(): Editable = composing

            private fun active() = isAttachedToWindow && input.keyboardOpen &&
                input.keyboard.epoch == createdAt && connection === this

            private fun commit(text: String): Boolean {
                if (!active()) return false
                removeComposingSpans(composing)
                composing.clear()
                Selection.setSelection(composing, 0)
                reportSelection()
                input.keyboard.commit(text)
                return true
            }

            override fun commitText(text: CharSequence?, newCursorPosition: Int) =
                commit(text?.toString().orEmpty())

            @RequiresApi(34)
            override fun replaceText(start: Int, end: Int, text: CharSequence, newCursorPosition: Int,
                                     textAttribute: TextAttribute?): Boolean {
                val from = minOf(start, end)
                val to = maxOf(start, end)
                if (!active() || from < 0 || to > composing.length) return false
                val replacement = composing.replace(from, to, text).toString()
                return commit(replacement)
            }

            override fun finishComposingText() = commit(composing.toString())

            override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
                if (!active()) return false
                val updated = super.setComposingText(text, newCursorPosition)
                reportSelection()
                return updated
            }

            private fun reportSelection() = ime.updateSelection(this@RemoteImeView,
                Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing),
                getComposingSpanStart(composing), getComposingSpanEnd(composing))

            private fun delete(before: Int, after: Int, codePoints: Boolean): Boolean {
                if (!active()) return false
                if (composing.isEmpty()) {
                    input.keyboard.stroke(8, before)
                    input.keyboard.stroke(46, after)
                    return true
                }
                val start = minOf(Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing))
                    .coerceIn(0, composing.length)
                val end = maxOf(Selection.getSelectionStart(composing), Selection.getSelectionEnd(composing))
                    .coerceIn(start, composing.length)
                val left = if (codePoints) Character.offsetByCodePoints(composing, start,
                    -before.coerceIn(0, Character.codePointCount(composing, 0, start)))
                    else start - before.coerceIn(0, start)
                val right = if (codePoints) Character.offsetByCodePoints(composing, end,
                    after.coerceIn(0, Character.codePointCount(composing, end, composing.length)))
                    else end + after.coerceIn(0, composing.length - end)
                composing.delete(end, right)
                composing.delete(left, start)
                reportSelection()
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int) =
                delete(beforeLength, afterLength, false)

            override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int) =
                delete(beforeLength, afterLength, true)

            override fun performEditorAction(actionCode: Int): Boolean {
                if (!active()) return false
                finishComposingText()
                input.keyboard.stroke(if (actionCode == EditorInfo.IME_ACTION_NEXT) 9 else 13)
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                return active() && input.hardwareKey(event)
            }
        }.also { connection = it }
    }
}
