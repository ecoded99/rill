package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.unit.IntOffset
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

    private class Fixture(scope: CoroutineScope, confirmedClicks: Boolean = false,
                          frame: Picture = Picture("video", 1, 640, 360, clickReceipt = confirmedClicks)) {
        var ready = true
        var picture = frame
        val packets = mutableListOf<Packet>()
        val sentText = mutableListOf<String>()
        val input = RemoteInput(scope, { ready }, { picture },
            { event, fields -> packets.add(Packet(event, fields)) },
            { fields, ordered -> packets.add(Packet("move", fields, ordered)) },
            { sentText.add(it); 3 }, clock = { 0L },
            sendClick = { packets.add(Packet("click", it)); 2 })

        init {
            input.changeTouchpad(true)
            input.setWindowActive(true)
            input.setWindowFocus(true)
        }
    }

    @Test fun tapUsesThePredictedCursorDisplayedToTheViewer() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, .2f, .4f,
            clickReceipt = true, nativeCursor = true))
        val input = fixture.input
        input.move(Offset(.3f, .1f))
        assertEquals(Offset(.5f, .5f), input.displayedPointer)
        input.click(0)
        val click = fixture.packets.last()
        assertEquals("click", click.event)
        assertEquals(.5, click.fields.getDouble("x"), .0001)
        assertEquals(.5, click.fields.getDouble("y"), .0001)
        input.clickResult(2, true)
        input.resetPointer()
    }

    @Test fun gestureLiftSendsTheFinalPositionReliablyAndWaitsForMatchingHostPosition() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, .2f, .4f))
        val input = fixture.input
        val epoch = checkNotNull(input.beginGesture())
        input.move(Offset(.3f, .1f))
        input.finishGesture(epoch, completed = true)
        assertEquals(listOf(false, true), fixture.packets.map { it.orderedMove })
        fixture.picture = fixture.picture.copy(pointerX = .3f, pointerY = .45f)
        input.hostPointerChanged()
        assertEquals(Offset(.5f, .5f), input.displayedPointer)
        fixture.picture = fixture.picture.copy(pointerX = .5f, pointerY = .5f)
        input.hostPointerChanged()
        assertNull(input.pointer)
        fixture.picture = fixture.picture.copy(pointerX = .75f)
        input.hostPointerChanged()
        assertEquals(Offset(.75f, .5f), input.displayedPointer)
    }

    @Test fun hostFeedbackDuringAPressCannotMoveTheClickOrDragOrigin() = runBlocking {
        val anchor = Offset(.3f, .25f)
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, anchor.x, anchor.y,
            clickReceipt = true, nativeCursor = true))
        val input = fixture.input
        val tap = checkNotNull(input.beginGesture())
        fixture.picture = fixture.picture.copy(pointerY = .45f)
        input.hostPointerChanged()
        assertEquals(anchor, input.displayedPointer)
        input.click(0)
        assertEquals(.25, fixture.packets.single().fields.getDouble("y"), .0001)
        input.finishGesture(tap, completed = true)
        input.clickResult(2, true)

        val drag = checkNotNull(input.beginGesture())
        fixture.picture = fixture.picture.copy(pointerY = .6f)
        input.hostPointerChanged()
        assertTrue(input.startDrag(drag))
        input.move(Offset(.1f, 0f))
        input.finishGesture(drag, completed = true)
        assertEquals(listOf("click", "button", "move", "button"), fixture.packets.map { it.event })
        fixture.packets.forEach { assertEquals(.25, it.fields.getDouble("y"), .0001) }
        input.resetPointer()
    }

    @Test fun edgeTapKeepsItsTargetThroughDelayedHostFeedback() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, .75f, .25f,
            clickReceipt = true, nativeCursor = true))
        val input = fixture.input
        val move = checkNotNull(input.beginGesture())
        input.move(Offset(.4f, -.4f))
        input.finishGesture(move, completed = true)
        assertEquals(IntOffset(639, 0), input.displayedPointer?.pointerPixel(fixture.picture))

        // Feedback from the adjacent pixel cannot confirm the edge target.
        fixture.picture = fixture.picture.copy(pointerX = 638.9f / 640, pointerY = .5f / 360)
        input.hostPointerChanged()
        assertEquals(Offset(1f, 0f), input.pointer)

        val tap = checkNotNull(input.beginGesture())
        delay(700)
        assertEquals(IntOffset(639, 0), input.displayedPointer?.pointerPixel(fixture.picture))
        input.click(0)
        val click = fixture.packets.last()
        assertEquals("click", click.event)
        assertEquals(1.0, click.fields.getDouble("x"), .0001)
        assertEquals(0.0, click.fields.getDouble("y"), .0001)
        input.finishGesture(tap, completed = true)
        input.clickResult(2, true)

        fixture.picture = fixture.picture.copy(pointerX = 639.5f / 640)
        input.hostPointerChanged()
        assertNull(input.pointer)
        assertEquals(IntOffset(639, 0), input.displayedPointer?.pointerPixel(fixture.picture))
    }

    @Test fun unconfirmedPositionReturnsToTheHostCursor() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, .2f, .4f))
        val input = fixture.input
        val epoch = checkNotNull(input.beginGesture())
        input.move(Offset(.3f, .1f))
        input.finishGesture(epoch, completed = true)
        withTimeout(2_000) { while (input.pointer != null) delay(16) }
        assertEquals(Offset(.2f, .4f), input.displayedPointer)
    }

    @Test fun slowClickReceiptDoesNotMakeThePointerJumpBack() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, .2f, .6f,
            clickReceipt = true, nativeCursor = true))
        val input = fixture.input
        val gesture = checkNotNull(input.beginGesture())
        val target = input.move(Offset(0f, -.35f))
        input.finishGesture(gesture, completed = true)
        val tap = checkNotNull(input.beginGesture())
        input.click(0)
        input.finishGesture(tap, completed = true)
        delay(800)
        assertEquals(target, input.displayedPointer)
        input.clickResult(2, true)
        fixture.picture = fixture.picture.copy(pointerY = target!!.y)
        input.hostPointerChanged()
        assertNull(input.pointer)
        assertEquals(target, input.displayedPointer)
    }

    @Test fun blockedDesktopStopsLocalPredictionAndRequiresANewGestureAfterUnlock() = runBlocking {
        val original = Offset(.3f, .6f)
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, original.x, original.y,
            clickReceipt = true, nativeCursor = true))
        val input = fixture.input
        val gesture = checkNotNull(input.beginGesture())
        assertTrue(input.startDrag(gesture))
        input.move(Offset(.25f, -.25f))
        input.windowsDesktopReady(false)
        assertFalse(input.dragging)
        assertNull(input.beginGesture())
        assertNull(input.move(Offset(.5f, -.5f)))
        assertEquals(original, input.displayedPointer)
        assertTrue(input.desktopMessage.orEmpty().contains("Waiting for the active Windows desktop"))
        assertEquals(listOf("button", "move", "release"), fixture.packets.map { it.event })
        input.windowsDesktopReady(true)
        assertNull(input.desktopMessage)
        assertFalse(input.acceptsGesture(gesture))
        val resumed = checkNotNull(input.beginGesture())
        assertTrue(input.acceptsGesture(resumed))
        input.finishGesture(resumed, completed = true)
    }

    @Test fun remoteEnterWaitsForTheTextDraftReceipt() = runBlocking {
        val fixture = Fixture(this, frame = Picture("video", 1, 640, 360, textInput = true))
        fixture.input.changeKeyboard(true)
        assertTrue(fixture.input.sendDraft("Example text"))
        fixture.input.navigationKey(13)
        assertEquals(listOf("Example text"), fixture.sentText)
        assertTrue(fixture.packets.isEmpty())
        fixture.input.keyboard.textResult(3, true)
        assertEquals(listOf(true, false), fixture.packets.map { it.fields.getBoolean("down") })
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
        input.click(0)
        input.clickResult(2, false, "pointer_position_changed")
        assertEquals("Windows couldn’t move the pointer to the click target.", input.clickMessage)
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
        val center = camera.followPointer(start, start, pointer, zoom, fill = false, inset = 24f)
        assertTrue(center.x > start.x)
        assertEquals(.8, fixture.packets.single().fields.getDouble("x"), .0001)
        assertEquals(.5, fixture.packets.single().fields.getDouble("y"), .0001)
        assertEquals(376f, camera.screenDelta(pointer - center, zoom).x, .0001f)
        val next = checkNotNull(input.move(camera.sourceDelta(Offset(64f, 0f), zoom)))
        val followed = camera.followPointer(center, pointer, next, zoom, fill = false, inset = 24f)
        input.finishGesture(epoch, completed = true)
        assertEquals(.84, fixture.packets.last().fields.getDouble("x"), .0001)
        assertEquals(376f, camera.screenDelta(next - followed, zoom).x, .0001f)
    }
}
