package app.rill.viewer

import androidx.compose.foundation.background
import androidx.compose.foundation.Canvas
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest

private val ToolSurface = Color(0xff202527)
private val ToolText = Color(0xfff1f5f4)
private val SelectedTool = Color(0xff344b45)
private val SelectedText = Color(0xffa2f3d9)

@Composable
internal fun ViewerControls(model: ViewerModel, top: Boolean, hide: () -> Unit, modifier: Modifier,
                           zoom: Float, atFill: Boolean, canEnlarge: Boolean,
                           zoomBy: (Float) -> Unit, fit: () -> Unit, fill: () -> Unit, keyboard: () -> Unit,
                           statsOpen: Boolean, toggleStats: () -> Unit) {
    var menu by remember { mutableStateOf(false) }
    var monitorMenu by remember { mutableStateOf(false) }
    var touchHelp by rememberSaveable { mutableStateOf(false) }
    BoxWithConstraints(modifier.background(ToolSurface).windowInsetsPadding(WindowInsets.displayCutout.only(
        WindowInsetsSides.Horizontal + if (top) WindowInsetsSides.Top else WindowInsetsSides.Bottom))) {
        val fontScale = LocalDensity.current.fontScale.coerceAtLeast(1f)
        val wide = maxWidth >= (500 * fontScale).dp
        val canControl = model.host?.canControl == true
        val keyboardAvailable = canControl && model.picture?.textInput == true
        val keyboardWidth = if (keyboardAvailable) 48 else 0
        val catalog = model.displayCatalog?.takeIf { it.choices.isNotEmpty() }
        val currentMonitor = catalog?.choices?.find { it.id == catalog.selected }
        val inlineMonitor = canControl && catalog?.canSelect == true && catalog.choices.size > 1 &&
            maxWidth >= (144 + keyboardWidth).dp
        val buttonWidth = 96 + keyboardWidth + if (inlineMonitor) 48 else 0
        val modeWidth = 116 * fontScale
        val inlineModes = maxWidth >= (buttonWidth + modeWidth + 16).dp
        val inlineFit = maxWidth >= (buttonWidth + 56 * fontScale + 16).dp
        val viewWidth = if (inlineModes) modeWidth else if (inlineFit) 56 * fontScale else 0f
        val inlineZoom = maxWidth >= (buttonWidth + 96 + viewWidth + 16).dp
        Row(Modifier.fillMaxSize(),
            horizontalArrangement = if (wide) Arrangement.Start else Arrangement.SpaceEvenly,
            verticalAlignment = Alignment.CenterVertically) {
            ToolButton(if (top) R.drawable.rill_collapse else R.drawable.rill_expand, "Hide viewer controls", hide)
            if (wide) Text(model.host?.label.orEmpty(), Modifier.weight(1f).padding(horizontal = 12.dp),
                color = ToolText, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (inlineZoom) ToolButton(R.drawable.rill_minus, "Zoom out", { zoomBy(1f / 1.25f) }, zoom > 1f)
            if (wide && inlineZoom) Text("${(zoom * 100).roundToInt()}%", color = ToolText,
                style = MaterialTheme.typography.labelMedium)
            if (inlineZoom) ToolButton(R.drawable.rill_plus, "Zoom in", { zoomBy(1.25f) }, canEnlarge)
            if (inlineFit) ModeButton("Fit", !atFill && zoom == 1f, fit)
            if (inlineModes) ModeButton("Fill", atFill, fill)
            if (keyboardAvailable) {
                val active = model.remoteInput.keyboardOpen
                ToolButton(R.drawable.rill_keyboard, if (active) "Hide remote keyboard" else "Show remote keyboard",
                    keyboard, active = active)
            }
            if (inlineMonitor) {
                Box {
                    val description = currentMonitor?.let { "Switch monitor, current ${it.label}" } ?: "Switch monitor"
                    ToolButton(R.drawable.rill_monitor, description, { monitorMenu = true })
                    DropdownMenu(expanded = monitorMenu, onDismissRequest = { monitorMenu = false },
                        modifier = Modifier.widthIn(min = 200.dp, max = 300.dp)) {
                        DisplayPicker(catalog) { id ->
                            monitorMenu = false
                            model.selectDisplay(id)
                        }
                    }
                }
            }
            Box {
                ToolButton(R.drawable.rill_more, "Session options", { menu = true })
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false },
                    modifier = Modifier.widthIn(min = 200.dp, max = 300.dp)) {
                    TrackRemotePopupFocus(model.remoteInput)
                    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                        Text(model.host?.label.orEmpty(), style = MaterialTheme.typography.titleSmall,
                            maxLines = 2, overflow = TextOverflow.Ellipsis)
                        val permission = if (canControl) "Full control" else "View only"
                        val mode = when {
                            !canControl -> ""
                            model.remoteInput.touchpad -> " · Touchpad"
                            else -> " · Viewing"
                        }
                        Text("$permission$mode · ${(zoom * 100).roundToInt()}%", style = MaterialTheme.typography.bodySmall)
                        model.path?.let { route ->
                            Text(route.name, style = MaterialTheme.typography.bodySmall)
                        }
                    }
                    HorizontalDivider()
                    if (!inlineFit) {
                        DropdownMenuItem(text = { Text("Fit") }, modifier = Modifier.semantics { selected = !atFill && zoom == 1f },
                            onClick = { menu = false; fit() })
                    }
                    if (!inlineModes) {
                        DropdownMenuItem(text = { Text("Fill") }, modifier = Modifier.semantics { selected = atFill },
                            onClick = { menu = false; fill() })
                    }
                    if (!inlineZoom) {
                        DropdownMenuItem(text = { Text("Zoom out") }, enabled = zoom > 1f,
                            onClick = { menu = false; zoomBy(1f / 1.25f) })
                        DropdownMenuItem(text = { Text("Zoom in") }, enabled = canEnlarge,
                            onClick = { menu = false; zoomBy(1.25f) })
                    }
                    if (!inlineModes || !inlineZoom) HorizontalDivider()
                    if (canControl) {
                        val input = model.remoteInput
                        DropdownMenuItem(text = { Text(if (input.touchpad) "Switch to viewing" else "Use as touchpad") },
                            onClick = { menu = false; input.changeTouchpad(!input.touchpad) })
                        if (input.touchpad) {
                            DropdownMenuItem(text = { Text("Click at pointer") },
                                onClick = { input.click(0); menu = false })
                            DropdownMenuItem(text = { Text(if (input.dragging) "Drop" else "Hold left button") },
                                onClick = { menu = false; input.toggleDrag() })
                            DropdownMenuItem(text = { Text("Right click") },
                                onClick = { menu = false; input.click(2) })
                        }
                        HorizontalDivider()
                    }
                    DropdownMenuItem(text = { Text("Touch help") }, onClick = { menu = false; touchHelp = true })
                    if (!inlineMonitor && catalog != null) {
                        HorizontalDivider()
                        DisplayPicker(catalog) { id ->
                            menu = false
                            model.selectDisplay(id)
                        }
                    }
                    HorizontalDivider()
                    DropdownMenuItem(text = { Text(if (statsOpen) "Hide nerd stats" else "Show nerd stats") },
                        onClick = { menu = false; toggleStats() })
                    DropdownMenuItem(text = { Text("Disconnect") }, onClick = { menu = false; model.disconnect() })
                }
            }
        }
    }
    if (touchHelp) TouchHelp(model.host?.canControl == true) { touchHelp = false }
}

@Composable
private fun TouchHelp(canControl: Boolean, dismiss: () -> Unit) {
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Touch help") },
        text = {
            Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                if (canControl) {
                    Text("Touchpad gestures", style = MaterialTheme.typography.titleSmall)
                    Text("Tap the item on the picture to click it. Swipe with one finger to move the pointer. Tap with two fingers to right-click at the pointer.")
                    Text("Slide two fingers together up or down to scroll. Pinch to zoom. Hold one finger briefly, then move it to drag.")
                    Text("Press Android Back to show hidden controls. In Session options, choose Switch to viewing to pan with one finger.")
                }
                Text("Viewing gestures", style = MaterialTheme.typography.titleSmall)
                Text("Tap to show or hide controls. Drag to pan. Pinch or double-tap to zoom. Double-tap while zoomed to return to Fit.")
                Text("Fit shows the whole desktop. Fill uses the available space. Drag to reveal the edges.")
            }
        },
        confirmButton = { TextButton(onClick = dismiss) { Text("Done") } },
    )
}

@Composable
internal fun PanIndicators(viewport: State<Viewport>, modifier: Modifier) {
    val opacity = remember { Animatable(0f) }
    LaunchedEffect(viewport) {
        snapshotFlow { viewport.value }.collectLatest { view ->
            if (view.zoomed) {
                opacity.snapTo(1f)
                delay(650)
                opacity.animateTo(0f, tween(180))
            } else opacity.snapTo(0f)
        }
    }
    Canvas(modifier) {
        if (opacity.value == 0f) return@Canvas
        val view = viewport.value
        val inset = 3.dp.toPx()
        val line = 2.dp.toPx()
        fun thumb(from: Offset, to: Offset) {
            drawLine(Color.Black.copy(alpha = .55f * opacity.value), from, to, line + 1.dp.toPx(), StrokeCap.Round)
            drawLine(Color.White.copy(alpha = .75f * opacity.value), from, to, line, StrokeCap.Round)
        }
        if (view.right - view.left < .999f) {
            val track = size.width - 2 * inset
            thumb(Offset(inset + view.left * track, size.height - inset), Offset(inset + view.right * track, size.height - inset))
        }
        if (view.bottom - view.top < .999f) {
            val track = size.height - 2 * inset
            thumb(Offset(size.width - inset, inset + view.top * track), Offset(size.width - inset, inset + view.bottom * track))
        }
    }
}

@Composable
private fun ToolButton(icon: Int, description: String, action: () -> Unit, enabled: Boolean = true,
                       active: Boolean? = null) {
    IconButton(onClick = action, enabled = enabled,
        modifier = Modifier.size(48.dp).semantics { if (active != null) selected = active },
        colors = IconButtonDefaults.iconButtonColors(
            containerColor = if (active == true) SelectedTool else Color.Transparent,
        )) {
        Icon(painterResource(icon), description, Modifier.size(22.dp),
            tint = if (active == true) SelectedText else ToolText.copy(alpha = if (enabled) 1f else .38f))
    }
}

@Composable
private fun ModeButton(label: String, active: Boolean, action: () -> Unit) {
    TextButton(onClick = action, modifier = Modifier.sizeIn(minWidth = 48.dp, minHeight = 48.dp)
        .semantics { selected = active },
        contentPadding = PaddingValues(horizontal = 2.dp)) {
        Text(label, color = if (active) SelectedText else ToolText,
            modifier = Modifier.background(if (active) SelectedTool else Color.Transparent, RoundedCornerShape(8.dp))
                .padding(horizontal = 10.dp, vertical = 4.dp))
    }
}
