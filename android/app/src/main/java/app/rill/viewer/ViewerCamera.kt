package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntSize
import kotlin.math.roundToInt

internal class ViewerCamera(val window: IntSize, aspect: Float) {
    val width = minOf(window.width, (window.height * aspect).roundToInt()).coerceAtLeast(1)
    val height = minOf(window.height, (window.width / aspect).roundToInt()).coerceAtLeast(1)
    val fillScale = maxOf(window.width.toFloat() / width, window.height.toFloat() / height, 1f)
    private val maximum = maxOf(4f, fillScale)

    fun scale(requested: Float, fill: Boolean) = if (fill) fillScale else requested.coerceIn(1f, maximum)
    fun canEnlarge(scale: Float) = scale < maximum

    private fun center(value: Float, clip: Int, fitted: Int, zoom: Float, fill: Boolean): Float {
        // Keep Fill covered on both axes. Manual zoom can retain the original
        // letterbox margin so the touched pixel stays under an off-center pinch.
        val visible = if (fill) clip else fitted
        val travel = (1f - visible / (fitted * zoom)).coerceAtLeast(0f) / 2f
        return value.coerceIn(.5f - travel, .5f + travel)
    }

    fun centerAt(point: Offset, zoom: Float, fill: Boolean) = Offset(
        center(point.x, window.width, width, zoom, fill), center(point.y, window.height, height, zoom, fill),
    )

    fun sourceDelta(screenDelta: Offset, zoom: Float) =
        Offset(screenDelta.x / (width * zoom), screenDelta.y / (height * zoom))

    fun screenDelta(sourceDelta: Offset, zoom: Float) =
        Offset(sourceDelta.x * width * zoom, sourceDelta.y * height * zoom)

    fun screenOrigin(point: Offset, zoom: Float, fill: Boolean): Offset =
        Offset(window.width / 2f, window.height / 2f) - screenDelta(centerAt(point, zoom, fill), zoom)

    fun sourceAt(touch: Offset, point: Offset, zoom: Float, fill: Boolean): Offset? {
        val source = sourceDelta(touch - screenOrigin(point, zoom, fill), zoom)
        return source.takeIf { it.x in 0f..1f && it.y in 0f..1f }
    }

    fun videoSize(zoom: Float, source: IntSize?): IntSize {
        val projected = screenDelta(Offset(1f, 1f), zoom)
        val sampling = minOf(1f, (source?.width ?: projected.x.toInt()) / projected.x,
            (source?.height ?: projected.y.toInt()) / projected.y,
            3840f / maxOf(projected.x, projected.y))
        return IntSize((projected.x * sampling).roundToInt().coerceAtLeast(1),
            (projected.y * sampling).roundToInt().coerceAtLeast(1))
    }

    fun followPointer(point: Offset, pointer: Offset, zoom: Float, fill: Boolean, inset: Float): Offset {
        val current = centerAt(point, zoom, fill)
        fun follow(center: Float, cursor: Float, clip: Int, fitted: Int): Float {
            val rendered = fitted * zoom
            val edge = if (rendered > clip) inset.coerceAtMost(clip / 4f) else 0f
            val reach = (clip / 2f - edge) / rendered
            return center.coerceIn(cursor - reach, cursor + reach)
        }
        return centerAt(Offset(follow(current.x, pointer.x, window.width, width),
            follow(current.y, pointer.y, window.height, height)), zoom, fill)
    }

    fun transform(point: Offset, old: Float, next: Float, at: Offset, drag: Offset, fill: Boolean): Offset {
        val current = centerAt(point, old, fill)
        fun shifted(value: Float, touch: Float, movement: Float, clip: Int, fitted: Int): Float {
            val offset = touch - clip / 2f
            val projected = fitted * next
            if (old == next && projected <= clip) {
                // An anchored pinch can leave one edge clipped even when this axis
                // fits. Allow the drag to uncover that edge, then stop at the margin.
                val halfView = clip / (2f * projected)
                val visible = value.coerceIn(1f - halfView, halfView)
                return (value - movement / projected).coerceIn(minOf(value, visible), maxOf(value, visible))
            }
            return value + offset / (fitted * old) - (offset + movement) / projected
        }
        return centerAt(Offset(shifted(current.x, at.x, drag.x, window.width, width),
            shifted(current.y, at.y, drag.y, window.height, height)), next, fill && old == next)
    }

    fun viewport(point: Offset, zoom: Float, fill: Boolean): Viewport {
        val center = centerAt(point, zoom, fill)
        val halfW = window.width / (2f * width * zoom)
        val halfH = window.height / (2f * height * zoom)
        return Viewport((center.x - halfW).coerceIn(0f, 1f), (center.y - halfH).coerceIn(0f, 1f),
            (center.x + halfW).coerceIn(0f, 1f), (center.y + halfH).coerceIn(0f, 1f),
            zoom > 1f, (width * zoom).roundToInt(), (height * zoom).roundToInt())
    }
}
