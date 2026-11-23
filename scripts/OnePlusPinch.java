package app.rill.qa.pinchfixture;

import android.app.Instrumentation;
import android.app.UiAutomation;
import android.os.Bundle;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.MotionEvent;

/** Inject two fingers from a separate test process while Rill continues streaming. */
public class OnePlusPinch extends Instrumentation {
    private Bundle parameters;

    @Override public void onCreate(Bundle arguments) {
        super.onCreate(arguments);
        parameters = arguments;
        start();
    }

    @Override public void onStart() {
        Bundle result = new Bundle();
        try {
            int x = Integer.parseInt(parameters.getString("x"));
            int y = Integer.parseInt(parameters.getString("y"));
            UiAutomation ui = getUiAutomation();
            long start = SystemClock.uptimeMillis();
            send(ui, start, MotionEvent.ACTION_DOWN, x, y, 24, 1);
            send(ui, start, MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), x, y, 24, 2);
            for (int radius = 26; radius <= 160; radius += 2) {
                SystemClock.sleep(10);
                send(ui, start, MotionEvent.ACTION_MOVE, x, y, radius, 2);
            }
            send(ui, start, MotionEvent.ACTION_POINTER_UP | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT), x, y, 160, 2);
            send(ui, start, MotionEvent.ACTION_UP, x, y, 160, 1);
            result.putString("gesture", "delivered");
            finish(-1, result);
        } catch (Exception error) {
            result.putString("gesture_error", error.toString());
            finish(0, result);
        }
    }

    private static void send(UiAutomation ui, long start, int action, int x, int y, int radius, int count) {
        MotionEvent.PointerProperties[] properties = new MotionEvent.PointerProperties[count];
        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[count];
        for (int finger = 0; finger < count; finger++) {
            properties[finger] = new MotionEvent.PointerProperties();
            properties[finger].id = finger;
            properties[finger].toolType = MotionEvent.TOOL_TYPE_FINGER;
            coords[finger] = new MotionEvent.PointerCoords();
            coords[finger].x = x + (finger == 0 ? -radius : radius);
            coords[finger].y = y;
            coords[finger].pressure = 1;
            coords[finger].size = 1;
        }
        MotionEvent event = MotionEvent.obtain(start, SystemClock.uptimeMillis(), action, count,
                properties, coords, 0, 0, 1, 1, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        try {
            if (!ui.injectInputEvent(event, true)) throw new IllegalStateException("Touch event rejected");
        } finally {
            event.recycle();
        }
    }
}
