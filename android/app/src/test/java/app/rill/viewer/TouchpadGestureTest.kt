package app.rill.viewer

import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.pointer.PointerId
import androidx.compose.ui.input.pointer.PointerInputChange
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TouchpadGestureTest {
    private data class Finger(val id: Long, val x: Float, val y: Float = 0f, val pressed: Boolean = true)

    private class Sequence {
        private var previous = emptyMap<Long, PointerInputChange>()
        val gesture = TouchpadGesture(changes(0, Finger(1, 0f)).single(), 10f, 500, 26f)

        private fun changes(time: Long, vararg fingers: Finger): List<PointerInputChange> = fingers.map { finger ->
            val old = previous[finger.id]
            val position = Offset(finger.x, finger.y)
            PointerInputChange(PointerId(finger.id), time, position, finger.pressed, 1f,
                old?.uptimeMillis ?: time, old?.position ?: position, old?.pressed ?: false, false)
        }.also { previous = it.associateBy { change -> change.id.value } }

        fun frame(time: Long, vararg fingers: Finger, consumed: Boolean = false): TouchpadAction? {
            val changes = changes(time, *fingers)
            if (consumed) changes.forEach { it.consume() }
            return gesture.update(changes)
        }
    }

    @Test fun jitterWithinSlopStillTaps() {
        val sequence = Sequence()
        assertNull(sequence.frame(20, Finger(1, 5f)))
        assertNull(sequence.frame(40, Finger(1, -5f)))
        assertNull(sequence.frame(60, Finger(1, 5f)))
        assertEquals(TouchpadAction.Click(0), sequence.frame(80, Finger(1, 3f, pressed = false)))
    }

    @Test fun pointerMotionIgnoresSlopAndAFingerShiftOnRelease() {
        val sequence = Sequence()
        assertNull(sequence.frame(20, Finger(1, 8f)))
        val first = sequence.frame(40, Finger(1, 12f)) as TouchpadAction.Move
        assertEquals(2f, first.delta.x, .0001f)
        assertEquals(0f, first.delta.y, .0001f)
        assertEquals(TouchpadAction.Move(Offset(6f, 0f)), sequence.frame(50, Finger(1, 18f)))
        assertNull(sequence.frame(60, Finger(1, 21f, 8f, pressed = false)))
    }

    @Test fun cancelledLongOrDisplacedLiftCannotClick() {
        val cancelled = Sequence()
        assertNull(cancelled.frame(40, Finger(1, 0f, pressed = false), consumed = true))
        assertTrue(cancelled.gesture.cancelled)
        assertNull(Sequence().frame(600, Finger(1, 0f, pressed = false)))
        assertNull(Sequence().frame(40, Finger(1, 30f, pressed = false)))
    }

    @Test fun holdThenMoveStartsDragAndAddingAContactCancelsIt() {
        val sequence = Sequence()
        val drag = sequence.frame(520, Finger(1, 12f)) as TouchpadAction.Move
        assertTrue(drag.startDrag)
        assertEquals(2f, drag.delta.x, .0001f)
        assertEquals(0f, drag.delta.y, .0001f)
        assertNull(sequence.frame(550, Finger(1, 12f), Finger(2, 50f)))
        assertTrue(sequence.gesture.cancelled)
        assertNull(sequence.frame(570, Finger(1, 12f, pressed = false), Finger(2, 50f, pressed = false)))
    }

    @Test fun dragDoesNotJumpWhenTheFingerRollsOnLift() {
        val sequence = Sequence()
        assertNull(sequence.frame(480, Finger(1, 0f, 8f)))
        val first = sequence.frame(520, Finger(1, 12f, 8f)) as TouchpadAction.Move
        assertTrue(first.startDrag)
        assertTrue(first.delta.y in 0f..3f)
        assertEquals(TouchpadAction.Move(Offset(13f, 0f)), sequence.frame(540, Finger(1, 25f, 8f)))
        assertNull(sequence.frame(560, Finger(1, 25f, 19f, pressed = false)))
    }

    @Test fun overlappingTwoFingerTapRightClicksButReplacingAContactDoesNot() {
        val tap = Sequence()
        assertNull(tap.frame(20, Finger(2, 50f), Finger(1, 0f)))
        assertNull(tap.frame(40, Finger(1, 0f), Finger(2, 50f, pressed = false)))
        assertEquals(TouchpadAction.Click(2), tap.frame(60, Finger(1, 0f, pressed = false)))

        val replacement = Sequence()
        assertNull(replacement.frame(20, Finger(1, 0f), Finger(2, 50f)))
        assertNull(replacement.frame(40, Finger(1, 0f, pressed = false), Finger(2, 50f)))
        assertNull(replacement.frame(60, Finger(2, 50f), Finger(3, 75f)))
        assertTrue(replacement.gesture.cancelled)

        val handoff = Sequence()
        assertNull(handoff.frame(20, Finger(1, 0f, pressed = false), Finger(2, 50f)))
        assertTrue(handoff.gesture.cancelled)
    }

    @Test fun parallelScrollKeepsRemainderAndStopsWhenOneFingerLifts() {
        val sequence = Sequence()
        assertNull(sequence.frame(20, Finger(1, 0f), Finger(2, 50f)))
        assertEquals(TouchpadAction.Scroll(120), sequence.frame(40, Finger(2, 50f, 40f), Finger(1, 0f, 40f)))
        assertEquals(TouchpadAction.Scroll(120), sequence.frame(60, Finger(1, 0f, 52f), Finger(2, 50f, 52f)))
        assertNull(sequence.frame(80, Finger(1, 0f, 90f), Finger(2, 50f, 52f, false)))
        assertNull(sequence.frame(100, Finger(1, 0f, 90f, false)))
    }

    @Test fun symmetricAndMovingPinchesZoomWithoutScrollingOrClicking() {
        for (pan in listOf(0f, 40f)) {
            val sequence = Sequence()
            assertNull(sequence.frame(20, Finger(1, 0f), Finger(2, 50f)))
            assertEquals(TouchpadAction.Zoom(Offset(25f, 0f), Offset(0f, pan), 1.96f),
                sequence.frame(40, Finger(1, -24f, pan), Finger(2, 74f, pan)))
            assertEquals(TouchpadAction.Zoom(Offset(25f, pan), Offset(0f, 20f), 1f),
                sequence.frame(60, Finger(1, -24f, pan + 20f), Finger(2, 74f, pan + 20f)))
            assertNull(sequence.frame(80, Finger(1, -24f, pan + 20f), Finger(2, 74f, pan + 20f, false)))
            assertNull(sequence.frame(100, Finger(1, -24f, pan + 20f, false)))
        }
    }

    @Test fun smallParallelMotionCanSettleIntoPinchBeforeTheFirstScrollTick() {
        val sequence = Sequence()
        assertNull(sequence.frame(20, Finger(1, 0f), Finger(2, 50f)))
        assertNull(sequence.frame(40, Finger(1, 0f, 18f), Finger(2, 50f, 18f)))
        assertEquals(TouchpadAction.Zoom(Offset(25f, 0f), Offset(0f, 30f), 2f),
            sequence.frame(60, Finger(1, -25f, 30f), Finger(2, 75f, 30f)))
    }

    @Test fun pureTwistNeverClicksOrZooms() {
        val sequence = Sequence()
        assertNull(sequence.frame(20, Finger(1, 0f), Finger(2, 50f)))
        assertNull(sequence.frame(40, Finger(1, 25f, -25f), Finger(2, 25f, 25f)))
        assertNull(sequence.frame(60, Finger(1, 25f, -25f, false), Finger(2, 25f, 25f, false)))
    }
}
