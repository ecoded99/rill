package app.rill.viewer

import android.content.ClipData
import android.content.ClipboardManager
import android.view.inputmethod.EditorInfo
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.focus.onFocusChanged
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.PlatformTextInputInterceptor
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp

private const val CHUNK_UNITS = 256
private const val QUEUE_LIMIT = 256
@OptIn(ExperimentalComposeUiApi::class)
private val windowedKeyboard = PlatformTextInputInterceptor { request, next ->
    next.startInputMethod { info ->
        request.createInputConnection(info).also {
            info.imeOptions = info.imeOptions or EditorInfo.IME_FLAG_NO_FULLSCREEN
        }
    }
}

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
@OptIn(ExperimentalComposeUiApi::class)
internal fun RemoteTextEntry(input: RemoteInput, draft: String, edit: (String) -> Unit, modifier: Modifier,
                             close: (() -> Unit)?) {
    val focus = remember { FocusRequester() }
    val ime = LocalSoftwareKeyboardController.current
    val send = { if (input.sendDraft(draft)) edit("") }
    LaunchedEffect(focus) {
        focus.requestFocus()
        ime?.show()
    }
    DisposableEffect(input) {
        onDispose { input.editingText = false }
    }
    Surface(modifier, color = MaterialTheme.colorScheme.surfaceContainer) {
        Row(Modifier.padding(horizontal = 6.dp), verticalAlignment = Alignment.CenterVertically) {
            if (close != null) IconButton(onClick = close) {
                Icon(painterResource(R.drawable.rill_keyboard), contentDescription = "Hide remote keyboard")
            }
            InterceptPlatformTextInput(windowedKeyboard) {
                OutlinedTextField(
                    value = draft,
                    onValueChange = edit,
                    modifier = Modifier.weight(1f)
                        .focusRequester(focus)
                        .onFocusChanged { input.editingText = it.isFocused },
                    label = { Text("Remote text", maxLines = 1) },
                    singleLine = true,
                    keyboardOptions = KeyboardOptions(imeAction = ImeAction.Send),
                    keyboardActions = KeyboardActions(onSend = { send() }),
                )
            }
            TextButton(onClick = send, enabled = draft.isNotEmpty()) { Text("Send") }
            IconButton(
                onClick = { input.navigationKey(8) },
                modifier = Modifier.size(48.dp).semantics { contentDescription = "Windows Backspace" },
            ) { Text("⌫", style = MaterialTheme.typography.titleLarge) }
            IconButton(
                onClick = {
                    if (draft.isEmpty()) input.navigationKey(13)
                    else if (input.sendDraft(draft)) {
                        edit("")
                        input.navigationKey(13)
                    }
                },
                modifier = Modifier.size(48.dp).semantics { contentDescription = "Windows Enter" },
            ) { Text("↵", style = MaterialTheme.typography.titleLarge) }
        }
    }
}
