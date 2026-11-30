package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntSize
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewerCameraTest {
    @Test fun tapMapsThroughPortraitFillAndIgnoresFitBars() {
        val camera = ViewerCamera(IntSize(600, 1000), 16f / 9f)
        val center = Offset(.65f, .5f)
        val zoom = camera.fillScale
        val target = Offset(.72f, .27f)
        val touch = camera.screenOrigin(center, zoom, true) + camera.screenDelta(target, zoom)
        val mapped = checkNotNull(camera.sourceAt(touch, center, zoom, true))
        assertEquals(target.x, mapped.x, .0001f)
        assertEquals(target.y, mapped.y, .0001f)
        assertNull(camera.sourceAt(Offset(300f, 20f), center, 1f, false))
    }

    @Test fun portraitFillUsesTheZoomedVideoSize() {
        val camera = ViewerCamera(IntSize(640, 1080), 16f / 9f)
        val source = IntSize(1920, 1080)
        assertEquals(IntSize(640, 360), camera.videoSize(1f, source))
        assertEquals(source, camera.videoSize(camera.fillScale, source))
        assertEquals(source, camera.videoSize(4f, source))
    }
    @Test fun offCenterPinchKeepsSourcePixelUnderTheMovingCentroid() {
        val camera = ViewerCamera(IntSize(1000, 1600), 16f / 9f)
        val fitted = Offset(camera.width.toFloat(), camera.height.toFloat())
        val windowCenter = Offset(500f, 800f)
        val originalCenter = Offset(.5f, .5f)
        val centroid = Offset(600f, 850f)
        val pan = Offset(70f, 40f)
        val nextCenter = camera.transform(originalCenter, 1f, 2f, centroid, pan, false)
        val before = originalCenter + Offset((centroid.x - windowCenter.x) / fitted.x,
            (centroid.y - windowCenter.y) / fitted.y)
        val after = nextCenter + Offset((centroid.x + pan.x - windowCenter.x) / (2 * fitted.x),
            (centroid.y + pan.y - windowCenter.y) / (2 * fitted.y))
        assertEquals(before.x, after.x, .0001f)
        assertEquals(before.y, after.y, .0001f)
    }

    @Test fun fillKeepsPortraitAndLandscapeCoveredWhenPanningToAnEdge() {
        for (window in listOf(IntSize(800, 1400), IntSize(1400, 800))) {
            val camera = ViewerCamera(window, 16f / 9f)
            val zoom = camera.scale(1f, fill = true)
            val view = camera.viewport(Offset(3f, -2f), zoom, fill = true)
            assertEquals(1f, view.right, .0001f)
            assertEquals(0f, view.top, .0001f)
            assertTrue(view.renderWidth >= window.width && view.renderHeight >= window.height)
        }
    }

    @Test fun swipeHasTheSameScreenTravelInFitFillAndZoomAcrossRotation() {
        val swipe = Offset(72f, -45f)
        for (window in listOf(IntSize(800, 1400), IntSize(1400, 800))) {
            val camera = ViewerCamera(window, 16f / 9f)
            for ((zoom, fill) in listOf(1f to false, camera.fillScale to true, 3f to false)) {
                val point = Offset(.5f, .5f)
                val moved = point + camera.sourceDelta(swipe, zoom)
                val center = camera.followPointer(point, moved, zoom, fill, inset = 24f)
                assertEquals(point, center)
                val rendered = camera.screenDelta(moved - center, zoom)
                assertEquals(swipe.x, rendered.x, .0002f)
                assertEquals(swipe.y, rendered.y, .0002f)
            }
        }
    }

    @Test fun fillFollowsThePointerUntilTheSourceEdgeIsReached() {
        val camera = ViewerCamera(IntSize(800, 1400), 16f / 9f)
        val zoom = camera.fillScale
        val point = Offset(.5f, .5f)
        val nearEdge = Offset(.8f, .5f)
        val followed = camera.followPointer(point, nearEdge, zoom, fill = true, inset = 24f)
        assertTrue(followed.x > point.x)
        assertEquals(376f, camera.screenDelta(nearEdge - followed, zoom).x, .001f)
        val sourceEdge = Offset(1f, .5f)
        val finalCenter = camera.followPointer(followed, sourceEdge, zoom, fill = true, inset = 24f)
        assertEquals(400f, camera.screenDelta(sourceEdge - finalCenter, zoom).x, .001f)
        assertEquals(1f, camera.viewport(finalCenter, zoom, fill = true).right, .0001f)
    }

    @Test fun followRevealsAClippedEdgeOnAnAxisThatCouldFit() {
        val camera = ViewerCamera(IntSize(800, 1000), 16f / 9f)
        val zoom = 2f
        val panned = Offset(.5f, .25f)
        val pointer = Offset(.5f, 1f)
        val center = camera.followPointer(panned, pointer, zoom, fill = false, inset = 24f)
        assertTrue(center.y > panned.y)
        assertEquals(500f, camera.screenDelta(pointer - center, zoom).y, .001f)
    }
}
