package app.rill.viewer

import androidx.compose.foundation.background
import androidx.compose.foundation.Canvas
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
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
                           zoomBy: (Float) -> Unit, fit: () -> Unit, fill: () -> Unit, keyboard: () -> Unit) {
    var menu by remember { mutableStateOf(false) }
    BoxWithConstraints(modifier.background(ToolSurface).windowInsetsPadding(WindowInsets.displayCutout.only(
        WindowInsetsSides.Horizontal + if (top) WindowInsetsSides.Top else WindowInsetsSides.Bottom))) {
        val fontScale = LocalDensity.current.fontScale.coerceAtLeast(1f)
        val wide = maxWidth >= (500 * fontScale).dp
        val keyboardAvailable = model.host?.canControl == true && model.picture?.textInput == true
        val keyboardWidth = if (keyboardAvailable) 48 else 0
        val inlineModes = maxWidth >= (230 + keyboardWidth + 85 * fontScale).dp
        val inlineZoom = maxWidth >= (192 + keyboardWidth).dp
        Row(Modifier.fillMaxSize(),
            horizontalArrangement = if (wide) Arrangement.Start else Arrangement.SpaceEvenly,
            verticalAlignment = Alignment.CenterVertically) {
            ToolButton(if (top) R.drawable.rill_collapse else R.drawable.rill_expand, "Hide viewer controls", hide)
            if (wide) Text(model.host?.label.orEmpty(), Modifier.weight(1f).padding(horizontal = 12.dp),
                color = ToolText, style = MaterialTheme.typography.titleSmall, maxLines = 1, overflow = TextOverflow.Ellipsis)
            if (inlineZoom) ToolButton(R.drawable.rill_minus, "Zoom out", { zoomBy(1f / 1.25f) }, zoom > 1f)
            if (wide) Text("${(zoom * 100).roundToInt()}%", color = ToolText, style = MaterialTheme.typography.labelMedium)
            if (inlineZoom) ToolButton(R.drawable.rill_plus, "Zoom in", { zoomBy(1.25f) }, canEnlarge)
            if (inlineModes) {
                ModeButton("Fit", !atFill && zoom == 1f, fit)
                ModeButton("Fill", atFill, fill)
            }
            if (keyboardAvailable) {
                val active = model.remoteInput.keyboardOpen
                ToolButton(R.drawable.rill_keyboard, if (active) "Hide keyboard" else "Show keyboard", keyboard)
            }
            Box {
                ToolButton(R.drawable.rill_more, "Session options", { menu = true })
                DropdownMenu(expanded = menu, onDismissRequest = { menu = false },
                    modifier = Modifier.widthIn(min = 200.dp, max = 300.dp)) {
                    TrackRemotePopupFocus(model.remoteInput)
                    Column(Modifier.padding(horizontal = 16.dp, vertical = 8.dp)) {
                        Text(model.host?.label.orEmpty(), style = MaterialTheme.typography.titleSmall,
                            maxLines = 2, overflow = TextOverflow.Ellipsis)
                        val permission = if (model.host?.canControl == true) "Full control" else "View only"
                        Text("$permission · ${(zoom * 100).roundToInt()}%", style = MaterialTheme.typography.bodySmall)
                        model.path?.let { route ->
                            val stats = listOfNotNull(route.name, model.roundTrip.takeIf { it > 0 }?.let { "$it ms" },
                                model.receivedKbps?.let { "$it kbps in" },
                                model.packetLoss.takeIf { it >= 3 }?.let { "$it% loss" })
                            Text(stats.joinToString(" · "), style = MaterialTheme.typography.bodySmall)
                        }
                    }
                    HorizontalDivider()
                    if (!inlineModes) {
                        DropdownMenuItem(text = { Text("Fit") }, modifier = Modifier.semantics { selected = !atFill && zoom == 1f },
                            onClick = { menu = false; fit() })
                        DropdownMenuItem(text = { Text("Fill") }, modifier = Modifier.semantics { selected = atFill },
                            onClick = { menu = false; fill() })
                    }
                    if (!inlineZoom) {
                        DropdownMenuItem(text = { Text("Zoom out") }, enabled = zoom > 1f,
                            onClick = { menu = false; zoomBy(1f / 1.25f) })
                        DropdownMenuItem(text = { Text("Zoom in") }, enabled = canEnlarge,
                            onClick = { menu = false; zoomBy(1.25f) })
                    }
                    if (!inlineModes) HorizontalDivider()
                    if (model.host?.canControl == true) {
                        val input = model.remoteInput
                        DropdownMenuItem(text = { Text(if (input.touchpad) "Stop controlling mouse" else "Use as touchpad") },
                            onClick = { menu = false; input.changeTouchpad(!input.touchpad) })
                        if (input.touchpad) {
                            DropdownMenuItem(text = { Text(if (input.dragging) "Drop" else "Hold left button") },
                                onClick = { menu = false; input.toggleDrag() })
                            DropdownMenuItem(text = { Text("Right click") },
                                onClick = { menu = false; input.click(2) })
                        }
                        HorizontalDivider()
                    }
                    model.displayCatalog?.takeIf { it.choices.isNotEmpty() }?.let { catalog ->
                        DisplayPicker(catalog) { id ->
                            menu = false
                            model.selectDisplay(id)
                        }
                        HorizontalDivider()
                    }
                    DropdownMenuItem(text = { Text("Disconnect") }, onClick = { menu = false; model.disconnect() })
                }
            }
        }
    }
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
private fun ToolButton(icon: Int, description: String, action: () -> Unit, enabled: Boolean = true) {
    IconButton(onClick = action, enabled = enabled, modifier = Modifier.size(48.dp)) {
        Icon(painterResource(icon), description, Modifier.size(22.dp),
            tint = ToolText.copy(alpha = if (enabled) 1f else .38f))
    }
}

@Composable
private fun ModeButton(label: String, active: Boolean, action: () -> Unit) {
    TextButton(onClick = action, modifier = Modifier.heightIn(min = 48.dp).semantics { selected = active },
        contentPadding = PaddingValues(horizontal = 2.dp)) {
        Text(label, color = if (active) SelectedText else ToolText,
            modifier = Modifier.background(if (active) SelectedTool else Color.Transparent, RoundedCornerShape(8.dp))
                .padding(horizontal = 10.dp, vertical = 4.dp))
    }
}
