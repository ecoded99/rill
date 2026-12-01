package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntSize
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RemoteInputTest {
    private data class Packet(val event: String, val fields: JSONObject, val orderedMove: Boolean = false)

    private class Fixture(scope: CoroutineScope, confirmedClicks: Boolean = false) {
        var ready = true
        val packets = mutableListOf<Packet>()
        val input = RemoteInput(scope, { ready }, { Picture("video", 1, 640, 360, clickReceipt = confirmedClicks) },
            { event, fields -> packets.add(Packet(event, fields)) },
            { fields, ordered -> packets.add(Packet("move", fields, ordered)) }, { null }, clock = { 0L },
            sendClick = { packets.add(Packet("click", it)); 2 })

        init {
            input.changeTouchpad(true)
            input.setWindowActive(true)
            input.setWindowFocus(true)
        }
    }

    @Test fun tapUsesPointerCoordinatesAfterReleaseAndReportsRejectedClick() = runBlocking {
        val fixture = Fixture(this, confirmedClicks = true)
        val input = fixture.input
        input.move(Offset(-.25f, .25f))
        input.release()
        fixture.packets.clear()
        input.click(0)
        assertEquals("click", fixture.packets.single().event)
        assertEquals(.25, fixture.packets.single().fields.getDouble("x"), .0001)
        assertEquals(.75, fixture.packets.single().fields.getDouble("y"), .0001)
        input.clickResult(1, false)
        assertNull(input.clickMessage)
        input.clickResult(2, false)
        assertEquals("Windows couldn’t apply the click.", input.clickMessage)
        input.click(0)
        input.clickResult(2, false, "input_unavailable")
        assertEquals("The Windows input service didn’t confirm the click.", input.clickMessage)
        input.release()
    }

    @Test fun dragOrdersButtonDownAndMotionAndCarriesCoalescedPositionOnUp() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val epoch = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag(epoch))
        input.move(Offset(0.1f, 0.1f))
        input.move(Offset(0.6f, -0.1f))
        input.finishGesture(epoch, completed = true)
        assertEquals(listOf("button", "move", "button"), fixture.packets.map { it.event })
        assertTrue(fixture.packets[0].fields.getBoolean("down"))
        assertTrue(fixture.packets[1].orderedMove)
        assertFalse(fixture.packets[2].fields.getBoolean("down"))
        assertEquals(1.0, fixture.packets[2].fields.getDouble("x"), 0.0001)
        assertEquals(0.5, fixture.packets[2].fields.getDouble("y"), 0.0001)
        assertFalse(input.dragging)
    }

    @Test fun pendingMovePublishesLatestPositionWhileFingerIsStillDown() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        input.move(Offset(0.1f, 0f))
        input.move(Offset(0.1f, 0f))
        input.move(Offset(0.1f, 0f))
        assertEquals(1, fixture.packets.size)
        withTimeout(1000) { while (fixture.packets.size < 2) delay(5) }
        assertFalse(fixture.packets.last().orderedMove)
        assertEquals(0.8, fixture.packets.last().fields.getDouble("x"), 0.0001)
    }

    @Test fun focusLossDropsQueuedMotionAndInvalidatesTheGestureAcrossResume() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val before = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag())
        input.move(Offset(0.1f, 0f))
        input.move(Offset(0.1f, 0f))
        input.setWindowActive(false)
        assertNull(input.beginGesture())
        input.click(0)
        input.setWindowActive(true)
        input.setWindowFocus(true)
        assertFalse(input.acceptsGesture(before))
        assertTrue(input.startDrag())
        input.finishGesture(before, completed = false)
        assertTrue(input.dragging)
        input.toggleDrag()
        delay(40)
        assertEquals(listOf("button", "move", "release", "button", "button"), fixture.packets.map { it.event })
    }

    @Test fun unavailableRouteOrViewPermissionRejectsInputAndRecoveryNeedsANewTouch() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val before = checkNotNull(input.beginGesture())
        fixture.ready = false
        input.release()
        assertNull(input.beginGesture())
        input.click(2)
        input.scroll(120)
        assertFalse(input.startDrag())
        assertNull(input.move(Offset(0.2f, 0.4f)))
        fixture.ready = true
        assertFalse(input.acceptsGesture(before))
        assertTrue(input.acceptsGesture(checkNotNull(input.beginGesture())))
        assertEquals(listOf("release"), fixture.packets.map { it.event })
    }

    @Test fun explicitHoldSurvivesOrdinaryLiftButCancellationReleasesIt() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val epoch = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag())
        input.finishGesture(epoch, completed = true)
        assertTrue(input.dragging)
        input.finishGesture(epoch, completed = false)
        assertFalse(input.dragging)
        assertEquals(listOf("button", "release"), fixture.packets.map { it.event })
    }

    @Test fun inputReleaseClearsExplicitHoldAndPreservesPointerUntilSourceChanges() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val before = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag())
        input.move(Offset(0.1f, 0f))
        input.release()
        assertFalse(input.dragging)
        assertEquals(Offset(.6f, .5f), input.pointer)
        input.resetPointer()
        assertNull(input.pointer)
        assertFalse(input.acceptsGesture(before))
        assertTrue(input.acceptsGesture(checkNotNull(input.beginGesture())))
        assertEquals(listOf("button", "move", "release"), fixture.packets.map { it.event })
    }

    @Test fun inAppPopupPreservesExplicitHoldAndExternalBlurReleasesIt() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val before = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag())
        input.setWindowFocus(false)
        input.setWindowFocus(true, popup = true)
        assertNull(input.beginGesture())
        assertTrue(input.dragging)
        input.toggleDrag()
        assertFalse(input.dragging)
        assertTrue(input.startDrag())
        input.setWindowFocus(false, popup = true)
        withTimeout(1000) { while (input.dragging) delay(5) }
        input.setWindowFocus(true)
        assertFalse(input.acceptsGesture(before))
        assertEquals(listOf("button", "button", "button", "release"), fixture.packets.map { it.event })
    }

    @Test fun zoomedPointerPansThePictureWithoutChangingTheRemoteMove() = runBlocking {
        val fixture = Fixture(this)
        val input = fixture.input
        val camera = ViewerCamera(IntSize(800, 680), 16f / 9f)
        val epoch = checkNotNull(input.beginGesture())
        val zoom = 2f
        val start = Offset(.5f, .5f)
        val pointer = checkNotNull(input.move(camera.sourceDelta(Offset(480f, 0f), zoom)))
        val center = camera.followPointer(start, pointer, zoom, fill = false, inset = 24f)
        assertTrue(center.x > start.x)
        assertEquals(.8, fixture.packets.single().fields.getDouble("x"), .0001)
        assertEquals(.5, fixture.packets.single().fields.getDouble("y"), .0001)
        assertEquals(376f, camera.screenDelta(pointer - center, zoom).x, .0001f)
        val next = checkNotNull(input.move(camera.sourceDelta(Offset(64f, 0f), zoom)))
        val followed = camera.followPointer(center, next, zoom, fill = false, inset = 24f)
        input.finishGesture(epoch, completed = true)
        assertEquals(.84, fixture.packets.last().fields.getDouble("x"), .0001)
        assertEquals(376f, camera.screenDelta(next - followed, zoom).x, .0001f)
    }
}
