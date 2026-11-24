package app.rill.viewer

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ConnectionFeedbackTest {
    @Test fun fastFirstFrameClearsConnectingWithoutShowingASecondMessage() = runBlocking {
        val grace = CompletableDeferred<Unit>()
        val feedback = ConnectionFeedback(this) { grace.await() }
        feedback.connecting()
        feedback.waiting(ConnectionWait.Image, showingImage = false)
        yield()
        assertEquals("Connecting… Looking for the PC.", feedback.message)
        feedback.clear()
        grace.complete(Unit)
        yield()
        assertNull(feedback.message)
    }

    @Test fun briefInterruptionCancelsItsTimerBeforeTheNextOneStarts() = runBlocking {
        val firstGrace = CompletableDeferred<Unit>()
        val secondGrace = CompletableDeferred<Unit>()
        val timers = ArrayDeque(listOf(firstGrace, secondGrace))
        val feedback = ConnectionFeedback(this) { timers.removeFirst().await() }

        feedback.waiting(ConnectionWait.Image, showingImage = true)
        yield()
        feedback.clear()
        feedback.waiting(ConnectionWait.Image, showingImage = true)
        yield()
        firstGrace.complete(Unit)
        yield()
        assertNull(feedback.message)
        secondGrace.complete(Unit)
        yield()
        assertEquals("Waiting for a fresh image. Showing the last image.", feedback.message)
    }

    @Test fun repeatingWaitsKeepOneDeadlineAndOneExplanationUntilAPictureArrives() = runBlocking {
        val grace = CompletableDeferred<Unit>()
        var timers = 0
        val feedback = ConnectionFeedback(this) {
            timers++
            grace.await()
        }
        repeat(5) {
            feedback.waiting(ConnectionWait.Image, showingImage = true)
            feedback.waiting(ConnectionWait.HostDisplay, showingImage = true)
            feedback.waiting(ConnectionWait.Route, showingImage = true)
            yield()
        }
        assertEquals(1, timers)
        assertNull(feedback.message)
        grace.complete(Unit)
        yield()
        val reconnecting = "Reconnecting… Showing the last image. Check that Rill is sharing on the PC and both devices are online."
        assertEquals(reconnecting, feedback.message)
        feedback.waiting(ConnectionWait.Image, showingImage = true)
        feedback.waiting(ConnectionWait.HostDisplay, showingImage = true)
        assertEquals(reconnecting, feedback.message)
        feedback.clear()
        assertNull(feedback.message)
    }

    @Test fun slowFirstImageAndUnavailableDisplayGetDifferentGuidance() = runBlocking {
        val feedback = ConnectionFeedback(this) {}
        feedback.connecting()
        feedback.waiting(ConnectionWait.Image, showingImage = false)
        yield()
        assertEquals("Waiting for the first image. Connected to the PC.", feedback.message)
        feedback.waiting(ConnectionWait.HostDisplay, showingImage = false)
        assertEquals("Waiting for the PC’s display. Check that it has an active display.", feedback.message)
    }
}
