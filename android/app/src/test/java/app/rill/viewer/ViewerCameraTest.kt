package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntSize
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewerCameraTest {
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
}
