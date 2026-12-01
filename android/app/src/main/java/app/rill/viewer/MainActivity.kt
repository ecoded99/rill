package app.rill.viewer

import android.app.Application
import android.content.Context
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.SurfaceTexture
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.WindowManager
import android.view.TextureView
import android.view.KeyEvent
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.calculateCentroid
import androidx.compose.foundation.gestures.calculateCentroidSize
import androidx.compose.foundation.gestures.calculatePan
import androidx.compose.foundation.gestures.calculateZoom
import androidx.compose.ui.geometry.Offset
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.drawscope.clipRect
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.PointerInputScope
import androidx.compose.ui.input.pointer.positionChanged
import androidx.compose.ui.layout.layout
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.listSaver
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.onClick
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.webrtc.EglBase
import org.webrtc.EglRenderer
import org.webrtc.GlRectDrawer
import org.webrtc.ThreadUtils
import org.webrtc.VideoTrack
import java.util.concurrent.CountDownLatch
import kotlin.math.ceil
import kotlin.math.abs
import kotlin.math.roundToInt

class MainActivity : ComponentActivity() {
    private val viewer by viewModels<ViewerModel>()
    private var inputResumed = false

    override fun dispatchKeyEvent(event: KeyEvent): Boolean =
        viewer.remoteInput.hardwareKey(event) || super.dispatchKeyEvent(event)

    override fun onResume() {
        super.onResume()
        inputResumed = true
        viewer.remoteInput.setWindowActive(true)
        viewer.remoteInput.setWindowFocus(hasWindowFocus())
        viewer.setStatsForeground(true)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (inputResumed) viewer.remoteInput.setWindowFocus(hasFocus)
    }

    override fun onPause() {
        inputResumed = false
        viewer.remoteInput.setWindowActive(false)
        viewer.setStatsForeground(false)
        super.onPause()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        viewer.remoteInput.release()
        super.onConfigurationChanged(newConfig)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        setContent {
            val dark = isSystemInDarkTheme()
            MaterialTheme(colorScheme = if (dark) darkColorScheme(
                primary = Color(0xff6ce3c5), onPrimary = Color(0xff10342c),
                background = Color(0xff101619), onBackground = Color(0xffe8eeed),
                surface = Color(0xff182225), onSurface = Color(0xffedf3f1),
                surfaceVariant = Color(0xff243438), onSurfaceVariant = Color(0xffadbec0),
                outline = Color(0xff576c71),
            ) else lightColorScheme(
                primary = Color(0xff006451), onPrimary = Color.White,
                background = Color(0xffeff5f3), onBackground = Color(0xff172622),
                surface = Color.White, onSurface = Color(0xff172622),
                surfaceVariant = Color(0xffe0ebe7), onSurfaceVariant = Color(0xff3c5450),
                outline = Color(0xff627873),
            )) {
                Surface(Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
                    if (viewer.host != null) Viewer(viewer) else Box(Modifier.fillMaxSize()) {
                        Devices(viewer)
                        RemoteTextRecovery(viewer.remoteInput.keyboard,
                            Modifier.align(Alignment.BottomCenter).safeDrawingPadding())
                    }
                }
            }
        }
    }
}

internal class ViewerModel(private val app: Application) : AndroidViewModel(app), SessionListener {
    private val saved = SavedHosts(app)
    var hosts by mutableStateOf(saved.load())
        private set
    var host by mutableStateOf<Remote?>(null)
        private set
    var pairError by mutableStateOf("")
        private set
    var pairing by mutableStateOf(false)
        private set
    val connectionFeedback = ConnectionFeedback(viewModelScope)
    private var freshFrame = false
    var picture by mutableStateOf<Picture?>(null)
        private set
    var displayCatalog by mutableStateOf<DisplayCatalog?>(null)
        private set
    var bitmap by mutableStateOf<Bitmap?>(null)
        private set
    var showBitmap by mutableStateOf(false)
        private set
    val detailTiles = mutableStateMapOf<Int, DetailTile>()
    var readingStrip by mutableStateOf<DetailTile?>(null)
        private set
    var track by mutableStateOf<VideoTrack?>(null)
        private set
    var path by mutableStateOf<Route?>(null)
        private set
    internal var stats by mutableStateOf<NerdStats?>(null)
        private set
    private var statsRequested = false
    private var statsForeground = false
    private var engine: RtcEngine? = null
    private var session: Session? = null
    internal val remoteInput = RemoteInput(
        scope = viewModelScope,
        ready = { host?.canControl == true && path != null && displayReady && hasPicture && (picture?.inputRevision ?: 0) != 0 },
        picture = { picture },
        send = { event, fields -> session?.input(event, fields) == true },
        sendMove = { fields, dragging -> session?.input("move", fields, orderedMove = dragging) == true },
        sendText = { session?.sendText(it) },
        sendClick = { session?.sendClick(it) },
    )
    @Volatile private var lastFrame = 0L
    private var displayReady = false
    private var hasPicture = false

    val eglContext get() = engine?.eglContext

    fun pair(code: String, label: String) {
        if (pairing) return
        pairError = ""
        pairing = true
        viewModelScope.launch {
            try {
                val remote = Api.pair(code, label.trim().ifEmpty { "Android viewer" })
                hosts = listOf(remote) + hosts.filter { it.id != remote.id }
                saved.save(hosts)
                connect(remote)
            } catch (error: Exception) {
                pairError = error.message ?: "Pairing failed."
            } finally {
                pairing = false
            }
        }
    }

    fun forget(remote: Remote) {
        viewModelScope.launch {
            withContext(Dispatchers.IO) { runCatching { Api.forget(remote) } }
            hosts = hosts.filter { it.id != remote.id }
            saved.save(hosts)
        }
    }

    fun connect(remote: Remote) {
        disconnect()
        val rtc = engine ?: RtcEngine(app).also { engine = it }
        host = remote
        remoteInput.changeTouchpad(remote.canControl)
        connectionFeedback.connecting()
        session = Session(app, viewModelScope, rtc, remote, this)
    }

    fun disconnect() {
        requestStats(false)
        if (remoteInput.touchpad) remoteInput.changeTouchpad(false) else remoteInput.release()
        remoteInput.resetPointer()
        remoteInput.changeKeyboard(false)
        session?.close()
        session = null
        host = null
        track = null
        picture = null
        displayCatalog = null
        bitmap = null
        clearDetail()
        path = null
        connectionFeedback.clear()
        freshFrame = false
        showBitmap = false
        lastFrame = 0
        displayReady = false
        hasPicture = false
    }

    fun focus(viewport: Viewport, settled: Boolean = false) = session?.focus(viewport, settled)

    fun selectDisplay(id: String) {
        remoteInput.release()
        session?.selectDisplay(id)
    }

    override fun displays(catalog: DisplayCatalog?) { displayCatalog = catalog }

    fun videoDisplayed(source: VideoTrack?) {
        if (source !== track || !displayReady || picture?.mode != "video" || path == null) return
        lastFrame = SystemClock.elapsedRealtime()
        if (showBitmap) {
            clearDetail()
            showBitmap = false
        }
        pictureDisplayed()
    }

    override fun route(route: Route?) {
        remoteInput.release()
        path = route
        lastFrame = 0
        displayReady = false
        freshFrame = false
        connectionFeedback.waiting(if (route == null) ConnectionWait.Route else ConnectionWait.Image, hasPicture)
    }

    override fun track(track: VideoTrack?) { this.track = track }
    override fun textResult(serial: Int, applied: Boolean) = remoteInput.keyboard.textResult(serial, applied)
    override fun clickResult(serial: Int, applied: Boolean, reason: String?) =
        remoteInput.clickResult(serial, applied, reason)
    override fun picture(picture: Picture) {
        val previous = this.picture
        val inputChanged = previous != null &&
            (previous.display != picture.display || previous.inputRevision != picture.inputRevision)
        val sourceChanged = previous != null && previous.source != picture.source
        if (sourceChanged) {
            remoteInput.resetPointer()
            hasPicture = false
            bitmap = null
            showBitmap = false
            clearDetail()
        }
        val streamChanged = picture.generation != previous?.generation || picture.mode != previous?.mode
        val needsImage = sourceChanged || if (streamChanged) {
            !picture.holdVideo
        } else {
            picture.mode == "video" && frameAge() > 3200
        }
        if (streamChanged) lastFrame = 0
        if (inputChanged || sourceChanged) remoteInput.release()
        if (needsImage && (freshFrame || sourceChanged)) {
            freshFrame = false
            connectionFeedback.waiting(ConnectionWait.Image, hasPicture)
        }
        this.picture = picture
        displayReady = true
    }
    override fun patch(bitmap: Bitmap) {
        this.bitmap = bitmap
        showBitmap = true
        lastFrame = SystemClock.elapsedRealtime()
        pictureDisplayed()
    }
    private fun pictureDisplayed() {
        hasPicture = true
        if (!freshFrame) {
            freshFrame = true
            connectionFeedback.clear()
        }
        session?.pictureDisplayed()
    }
    override fun detail(tile: DetailTile) {
        val width = picture?.sourceWidth ?: return
        detailTiles[tile.y * width + tile.x] = tile
    }
    override fun readingStrip(tile: DetailTile?) { readingStrip = tile }
    override fun clearDetail() { detailTiles.clear(); readingStrip = null }
    override fun removeDetail(key: Int) { detailTiles.remove(key) }
    override fun waiting(reason: ConnectionWait) {
        if (displayReady) remoteInput.release()
        freshFrame = false
        displayReady = false
        lastFrame = 0
        connectionFeedback.waiting(reason, hasPicture)
    }
    internal fun requestStats(visible: Boolean) {
        statsRequested = visible
        updateStatsVisibility()
    }

    internal fun setStatsForeground(foreground: Boolean) {
        statsForeground = foreground
        updateStatsVisibility()
    }

    private fun updateStatsVisibility() {
        val visible = statsRequested && statsForeground
        session?.setStatsVisible(visible)
        if (!visible) stats = null
    }

    override fun stats(info: NerdStats) { stats = info }
    override fun frameAge() = if (picture?.mode == "video" && lastFrame > 0)
        (SystemClock.elapsedRealtime() - lastFrame).coerceAtMost(10_000).toInt() else 0

    override fun onCleared() {
        disconnect()
        engine?.close()
    }
}

private val centerSaver = listSaver<Offset, Float>(
    save = { listOf(it.x, it.y) }, restore = { Offset(it[0], it[1]) },
)

@Composable
private fun Viewer(model: ViewerModel) {
    var toolsOpen by rememberSaveable { mutableStateOf(true) }
    var statsOpen by remember { mutableStateOf(false) }
    var draft by remember(model.host?.id) { mutableStateOf("") }
    val input = model.remoteInput
    val softwareKeyboard = LocalSoftwareKeyboardController.current
    fun closeKeyboard() {
        softwareKeyboard?.hide()
        input.changeKeyboard(false)
    }
    val showStats = statsOpen && !input.keyboardOpen && input.keyboard.unconfirmed.isEmpty()
    DisposableEffect(model, showStats) {
        model.requestStats(showStats)
        onDispose { model.requestStats(false) }
    }
    LaunchedEffect(input.keyboard.pendingText) {
        val serial = input.keyboard.pendingText ?: return@LaunchedEffect
        delay(6_000)
        input.keyboard.textResult(serial, false)
    }
    val context = LocalContext.current
    DisposableEffect(context) {
        val window = (context as ComponentActivity).window
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        val previousBehavior = controller.systemBarsBehavior
        val previousCutout = if (Build.VERSION.SDK_INT >= 28) window.attributes.layoutInDisplayCutoutMode else 0
        if (Build.VERSION.SDK_INT >= 28) window.attributes = window.attributes.apply {
            layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
        controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        controller.hide(WindowInsetsCompat.Type.systemBars())
        onDispose {
            controller.show(WindowInsetsCompat.Type.systemBars())
            controller.systemBarsBehavior = previousBehavior
            if (Build.VERSION.SDK_INT >= 28) window.attributes = window.attributes.apply {
                layoutInDisplayCutoutMode = previousCutout
            }
        }
    }
    BackHandler {
        if (input.keyboardOpen) closeKeyboard()
        else if (statsOpen) statsOpen = false
        else if (model.remoteInput.touchpad && !toolsOpen) toolsOpen = true
        else if (toolsOpen) toolsOpen = false else model.disconnect()
    }
    var requestedZoom by rememberSaveable { mutableFloatStateOf(1f) }
    var fillMode by rememberSaveable { mutableStateOf(false) }
    var center by rememberSaveable(stateSaver = centerSaver) { mutableStateOf(Offset(.5f, .5f)) }
    val picture = model.picture
    val display = picture?.display
    var cameraDisplay by rememberSaveable { mutableStateOf(display) }
    BoxWithConstraints(Modifier.fillMaxSize().imePadding().clipToBounds().background(Color(0xff272b2d))
        .semantics { testTagsAsResourceId = true },
        contentAlignment = Alignment.Center) {
        val aspect = picture?.let { it.sourceWidth.coerceAtLeast(1).toFloat() / it.sourceHeight.coerceAtLeast(1) } ?: (16f / 9)
        val density = LocalDensity.current
        val topBar = constraints.maxWidth > constraints.maxHeight
        val cutout = WindowInsets.displayCutout.asPaddingValues()
        val dockHeight = if (!toolsOpen && !input.keyboardOpen) 0.dp else with(density) { maxOf(48.dp, 28.sp.toDp() + 12.dp) } +
            (if (topBar) cutout.calculateTopPadding() else cutout.calculateBottomPadding())
        val navigationHeight = if (input.keyboardOpen && maxHeight >= 280.dp) 44.dp else 0.dp
        val textHeight = if (input.keyboardOpen) {
            with(density) { maxOf(60.dp, 32.sp.toDp() + 20.dp) } + navigationHeight
        } else 0.dp
        val controlsHeight = dockHeight + textHeight
        val canvas = IntSize(constraints.maxWidth,
            (constraints.maxHeight - with(density) { controlsHeight.roundToPx() }).coerceAtLeast(1))
        val camera = remember(canvas, aspect) { ViewerCamera(canvas, aspect) }
        val zoom by remember(camera) { derivedStateOf { camera.scale(requestedZoom, fillMode) } }
        val viewport = remember(camera) { derivedStateOf { camera.viewport(center, zoom, fillMode) } }
        fun reset(fill: Boolean) {
            center = Offset(.5f, .5f)
            fillMode = fill
            requestedZoom = 1f
        }
        fun transform(at: Offset, drag: Offset, factor: Float) {
            val old = zoom
            val next = camera.scale(old * factor, false)
            center = camera.transform(center, old, next, at, drag, fillMode)
            if (old != next) {
                fillMode = false
                requestedZoom = next
            }
        }
        val inset = with(density) { 24.dp.toPx() }
        val movePointer = rememberUpdatedState<(Offset) -> Unit> { delta ->
            input.move(camera.sourceDelta(delta, zoom))?.let { pointer ->
                center = camera.followPointer(center, pointer, zoom, fillMode, inset)
            }
        }
        val pinch = rememberUpdatedState<(TouchpadAction.Zoom) -> Unit> { action ->
            transform(action.at, action.pan, action.factor)
        }
        val settlePinch = rememberUpdatedState<() -> Unit> { model.focus(viewport.value, settled = true) }
        LaunchedEffect(display) {
            if (display != null && display != cameraDisplay) {
                reset(false)
                cameraDisplay = display
            }
        }
        LaunchedEffect(model, viewport, picture?.display, picture?.inputRevision) {
            snapshotFlow { viewport.value }.collect { model.focus(it) }
        }
        Box(Modifier.fillMaxSize().padding(top = if (topBar) dockHeight else 0.dp,
            bottom = textHeight + if (topBar) 0.dp else dockHeight).clipToBounds().testTag("viewer-" + model.host?.id).semantics {
                contentDescription = "Desktop viewer"
                onClick(label = if (toolsOpen) "Hide viewer controls" else "Show viewer controls") {
                    toolsOpen = !toolsOpen
                    true
                }
            }, contentAlignment = Alignment.Center) {
            val egl = model.eglContext
            if (egl != null) Video(model, egl, Modifier.matchParentSize().layout { measurable, constraints ->
                val projected = camera.screenDelta(Offset(1f, 1f), zoom)
                // Measure the video at its zoomed size, bounded by the source and texture size.
                val buffer = camera.videoSize(zoom, picture?.let { IntSize(it.sourceWidth, it.sourceHeight) })
                val video = measurable.measure(Constraints.fixed(buffer.width, buffer.height))
                layout(constraints.maxWidth, constraints.maxHeight) {
                    val origin = camera.screenOrigin(center, zoom, fillMode)
                    video.placeWithLayer(0, 0) {
                        transformOrigin = TransformOrigin(0f, 0f)
                        scaleX = projected.x / buffer.width
                        scaleY = projected.y / buffer.height
                        translationX = origin.x
                        translationY = origin.y
                    }
                }
            })
            if (picture != null) {
                if (model.showBitmap) {
                    val sourceW = picture.sourceWidth
                    val sourceH = picture.sourceHeight
                    val tileBounds by remember(viewport, sourceW, sourceH) {
                        derivedStateOf(structuralEqualityPolicy()) {
                            val v = viewport.value
                            // Re-record the layer only when a new row or column can enter view.
                            val cell = 128
                            IntRect((v.left * sourceW).toInt() / cell * cell,
                                (v.top * sourceH).toInt() / cell * cell,
                                ceil(v.right * sourceW / cell).toInt() * cell,
                                ceil(v.bottom * sourceH / cell).toInt() * cell)
                        }
                    }
                    Canvas(Modifier.matchParentSize().semantics { contentDescription = "Remote screen" }) {
                        android.os.Trace.beginSection("Rill.drawDetail")
                        try {
                            val origin = camera.screenOrigin(center, zoom, fillMode)
                            val projected = camera.screenDelta(Offset(1f, 1f), zoom)
                            fun projectX(x: Int) = (origin.x + x * projected.x / sourceW).roundToInt()
                            fun projectY(y: Int) = (origin.y + y * projected.y / sourceH).roundToInt()
                            val pictureOrigin = IntOffset(projectX(0), projectY(0))
                            model.bitmap?.let { bitmap ->
                                drawImage(bitmap.asImageBitmap(), dstOffset = pictureOrigin,
                                    dstSize = IntSize(projectX(sourceW) - pictureOrigin.x, projectY(sourceH) - pictureOrigin.y))
                            }
                            val bounds = tileBounds
                            for (tile in model.detailTiles.values) {
                                if (tile.x >= bounds.right || tile.x + tile.width <= bounds.left ||
                                    tile.y >= bounds.bottom || tile.y + tile.height <= bounds.top) continue
                                val left = projectX(tile.x)
                                val top = projectY(tile.y)
                                val right = projectX(tile.x + tile.width)
                                val bottom = projectY(tile.y + tile.height)
                                if (right > left && bottom > top) drawImage(tile.bitmap.asImageBitmap(),
                                    dstOffset = IntOffset(left, top), dstSize = IntSize(right - left, bottom - top))
                            }
                            // Paint the transient preview only over cells that still lack its
                            // spatial detail. A cached sharp cell always wins, even on a return pan.
                            model.readingStrip?.let { strip ->
                                val origin = IntOffset(projectX(strip.x), projectY(strip.y))
                                val endX = strip.x + strip.width
                                val endY = strip.y + strip.height
                                val target = IntSize(projectX(endX)-origin.x, projectY(endY)-origin.y)
                                for (y in strip.y/128*128 until endY step 128) {
                                    for (x in strip.x/128*128 until endX step 128) {
                                        val cell = model.detailTiles[y*sourceW+x]
                                        if (cell != null && cell.bitmap.width*strip.width >= strip.bitmap.width*cell.width &&
                                            cell.bitmap.height*strip.height >= strip.bitmap.height*cell.height) continue
                                        clipRect(projectX(x).toFloat(), projectY(y).toFloat(),
                                            projectX(x+128).toFloat(), projectY(y+128).toFloat()) {
                                            drawImage(strip.bitmap.asImageBitmap(), dstOffset=origin, dstSize=target)
                                        }
                                    }
                                }
                            }
                        } finally { android.os.Trace.endSection() }
                    }
                }
                WindowsPointer(picture, camera, center, zoom, fillMode, Modifier.matchParentSize())
            }
            if (model.host?.canControl == true && input.touchpad) {
                Box(Modifier.matchParentSize().remoteTouchpad(input, camera, movePointer, pinch, settlePinch))
            } else Box(Modifier.matchParentSize()
                .pointerInput(camera, picture?.display, picture?.inputRevision) {
                    detectTapGestures(onTap = { toolsOpen = !toolsOpen }, onDoubleTap = { point ->
                        if (zoom > 1f) reset(false) else transform(point, Offset.Zero, 2f)
                        model.focus(viewport.value, settled = true)
                    })
                }
                .pointerInput(camera, picture?.display, picture?.inputRevision) {
                    detectViewerTransform(::transform) { model.focus(viewport.value, settled = true) }
                })
            PanIndicators(viewport, Modifier.matchParentSize())
            (model.connectionFeedback.message ?: input.clickMessage)?.let { message ->
                Surface(
                    modifier = Modifier.align(Alignment.BottomCenter).safeDrawingPadding().padding(12.dp),
                    color = Color(0xff202527), contentColor = Color.White, shape = RoundedCornerShape(12.dp),
                ) {
                    Text(message, Modifier.padding(horizontal = 14.dp, vertical = 8.dp)
                        .semantics { liveRegion = LiveRegionMode.Polite }, style = MaterialTheme.typography.bodySmall)
                }
            }
        }
        if (input.keyboardOpen && model.host?.canControl == true) {
            Column(Modifier.align(Alignment.BottomCenter).fillMaxWidth().height(textHeight)) {
                if (navigationHeight > 0.dp) RemoteNavigation(input, Modifier.fillMaxWidth().height(navigationHeight))
                RemoteTextEntry(input, draft, { draft = it }, Modifier.fillMaxWidth().weight(1f))
            }
        }
        RemoteTextRecovery(input.keyboard,
            Modifier.align(Alignment.TopCenter).padding(top = if (topBar) dockHeight else 0.dp))
        if (showStats) NerdStatsPanel(model.stats, { statsOpen = false }, Modifier.align(Alignment.TopEnd)
            .padding(top = if (topBar) controlsHeight else 0.dp)
            .safeDrawingPadding().padding(8.dp)
            .heightIn(max = ((maxHeight - controlsHeight) * .72f).coerceAtLeast(0.dp)))
        if (toolsOpen || input.keyboardOpen) ViewerControls(model, topBar, { toolsOpen = false; closeKeyboard() },
            Modifier.align(if (topBar) Alignment.TopCenter else Alignment.BottomCenter)
                .padding(bottom = if (topBar) 0.dp else textHeight).fillMaxWidth().height(dockHeight),
            zoom, fillMode, camera.canEnlarge(zoom),
            zoomBy = {
                transform(Offset(camera.window.width / 2f, camera.window.height / 2f), Offset.Zero, it)
                if (!camera.canEnlarge(zoom)) model.focus(viewport.value, settled = true)
            },
            fit = { reset(false) }, fill = { reset(true) },
            keyboard = { if (input.keyboardOpen) closeKeyboard() else input.changeKeyboard(true) },
            statsOpen = statsOpen, toggleStats = { statsOpen = !statsOpen })
    }
}

@Composable
private fun WindowsPointer(picture: Picture, camera: ViewerCamera, center: Offset, zoom: Float,
                           fillMode: Boolean, modifier: Modifier) {
    val x = picture.pointerX ?: return
    val y = picture.pointerY ?: return
    if (x !in 0f..1f || y !in 0f..1f) return
    val shape = picture.cursorShape
    val image = remember(shape) { shape?.bitmap?.asImageBitmap() }
    Canvas(modifier) {
        val point = camera.screenOrigin(center, zoom, fillMode) + camera.screenDelta(Offset(x, y), zoom)
        if (shape != null && image != null) {
            val edge = maxOf(image.width, image.height)
            val scale = (camera.screenDelta(Offset(1f, 0f), zoom).x / picture.sourceWidth.coerceAtLeast(1))
                .coerceIn(16.dp.toPx() / edge, 48.dp.toPx() / edge)
            drawImage(image, dstOffset = IntOffset((point.x - shape.hotspotX * scale).roundToInt(),
                (point.y - shape.hotspotY * scale).roundToInt()),
                dstSize = IntSize((image.width * scale).roundToInt().coerceAtLeast(1),
                    (image.height * scale).roundToInt().coerceAtLeast(1)))
        } else {
            val unit = 1.dp.toPx()
            val arrow = Path().apply {
                moveTo(point.x, point.y)
                lineTo(point.x, point.y + 13 * unit)
                lineTo(point.x + 3.5f * unit, point.y + 10 * unit)
                lineTo(point.x + 6 * unit, point.y + 15 * unit)
                lineTo(point.x + 8 * unit, point.y + 14 * unit)
                lineTo(point.x + 5.5f * unit, point.y + 9 * unit)
                lineTo(point.x + 10 * unit, point.y + 9 * unit)
                close()
            }
            drawPath(arrow, Color.Black, style = Stroke(2.dp.toPx()))
            drawPath(arrow, Color.White)
        }
    }
}

private suspend fun PointerInputScope.detectViewerTransform(
    transform: (Offset, Offset, Float) -> Unit,
    settled: () -> Unit,
) {
    awaitEachGesture {
        awaitFirstDown(requireUnconsumed = false)
        var dragging = false
        var pendingPan = Offset.Zero
        var pendingZoom = 1f
        var anchor: Offset? = null
        var mappedAnchor = Offset.Zero
        do {
            val event = awaitPointerEvent()
            if (event.changes.any { it.isConsumed }) break
            val pan = event.calculatePan()
            val factor = event.calculateZoom()
            if (pan != Offset.Zero || factor != 1f) {
                val previous = event.calculateCentroid(useCurrent = false)
                if (dragging) {
                    transform(previous, pan, factor)
                } else {
                    val start = anchor ?: previous
                    if (anchor == null) {
                        anchor = start
                        mappedAnchor = start
                    }
                    mappedAnchor = previous + (mappedAnchor - previous) * factor + pan
                    pendingPan += pan
                    pendingZoom *= factor
                    val pinchDistance = abs(1f - pendingZoom) * event.calculateCentroidSize(useCurrent = false)
                    if (maxOf(pendingPan.getDistance(), pinchDistance) > viewConfiguration.touchSlop) {
                        // Wait for an intentional gesture, then apply the distance
                        // travelled from the first contact, even if another finger joined.
                        transform(start, mappedAnchor - start, pendingZoom)
                        dragging = true
                    }
                }
            }
            val multiple = event.changes.count { it.pressed } > 1
            event.changes.forEach {
                if ((dragging && it.positionChanged()) || (multiple && it.pressed && !it.previousPressed)) it.consume()
            }
        } while (event.changes.any { it.pressed })
        if (dragging) settled()
    }
}

@Composable
private fun Video(model: ViewerModel, egl: EglBase.Context, modifier: Modifier = Modifier) {
    key(egl) {
        AndroidView(
            factory = { VideoTexture(it, egl) },
            modifier = modifier,
            onRelease = VideoTexture::release,
            update = { it.bind(model.track, model::videoDisplayed) },
        )
    }
}

private class VideoTexture(context: Context, egl: EglBase.Context) :
    TextureView(context), TextureView.SurfaceTextureListener {
    private val renderer = EglRenderer("RillVideo")
    private var track: VideoTrack? = null
    private var onDisplayed: ((VideoTrack) -> Unit)? = null
    private var lastUpdate = 0L

    init {
        renderer.init(egl, EglBase.CONFIG_PLAIN, GlRectDrawer())
        contentDescription = "Remote screen"
        surfaceTextureListener = this
    }

    fun bind(source: VideoTrack?, displayed: (VideoTrack) -> Unit) {
        onDisplayed = displayed
        if (source === track) return
        runCatching { track?.removeSink(renderer) }
        track = source
        lastUpdate = 0L
        runCatching { source?.addSink(renderer) }
    }

    override fun onSurfaceTextureAvailable(texture: SurfaceTexture, width: Int, height: Int) {
        onSurfaceTextureSizeChanged(texture, width, height)
        renderer.createEglSurface(texture)
    }

    override fun onSurfaceTextureSizeChanged(texture: SurfaceTexture, width: Int, height: Int) {
        if (height > 0) renderer.setLayoutAspectRatio(width.toFloat() / height)
    }

    override fun onSurfaceTextureDestroyed(texture: SurfaceTexture): Boolean {
        val released = CountDownLatch(1)
        renderer.releaseEglSurface(released::countDown)
        ThreadUtils.awaitUninterruptibly(released)
        return true
    }

    override fun onSurfaceTextureUpdated(texture: SurfaceTexture) {
        val source = track ?: return
        val now = SystemClock.elapsedRealtime()
        if (now - lastUpdate >= 250) {
            lastUpdate = now
            onDisplayed?.invoke(source)
        }
    }

    fun release() {
        runCatching { track?.removeSink(renderer) }
        track = null
        onDisplayed = null
        surfaceTextureListener = null
        renderer.release()
    }
}
