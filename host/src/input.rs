use crate::screen::Geometry;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tokio::sync::oneshot;

const MAX_TEXT_UNITS: usize = 256;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InputResult {
    Applied,
    DisplayChanged,
    CaptureUnavailable,
    OutsideDisplay,
    PointerPositionChanged,
    DesktopUnavailable,
    InputUnavailable,
    WindowsRejected,
}

fn valid_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_UNITS * 4 && text.encode_utf16().count() <= MAX_TEXT_UNITS
        && text.chars().any(|ch| !ch.is_control())
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Input {
    Move {
        x: f32,
        y: f32,
    },
    Button {
        x: f32,
        y: f32,
        button: u8,
        down: bool,
    },
    Click { x: f32, y: f32, button: u8 },
    Scroll {
        x: f32,
        y: f32,
        dy: i32,
    },
    Key {
        key: u16,
        down: bool,
    },
    Text { text: String },
    Release,
}

#[derive(Default)]
pub struct HeldInput {
    keys: HashSet<u16>,
    buttons: HashSet<u8>,
    #[cfg(windows)]
    service: Option<crate::boot::InputProxy>,
}

impl HeldInput {
    #[cfg(windows)]
    pub fn for_service() -> Self {
        Self {
            service: Some(crate::boot::InputProxy::start()),
            keys: HashSet::new(),
            buttons: HashSet::new(),
        }
    }

    pub fn apply(&mut self, action: Input, display: Geometry, synthetic: bool) {
        if synthetic || matches!(&action, Input::Text { .. }) {
            return;
        }
        #[cfg(windows)]
        if let Some(service) = &self.service {
            service.send(action, display);
            return;
        }
        match action {
            Input::Move { x, y } => native::position(display, x, y),
            Input::Button { x, y, button, down } if button < 3 => {
                if native::positioned_button(display, x, y, button, down)
                    || !down && self.buttons.contains(&button) && native::button(button, false)
                {
                    if down {
                        self.buttons.insert(button);
                    } else {
                        self.buttons.remove(&button);
                    }
                }
            }
            Input::Scroll { x, y, dy } => {
                native::scroll(display, x, y, dy.clamp(-480, 480));
            }
            Input::Key { key, down } if (1..=254).contains(&key) => {
                if native::key(key, down) {
                    if down {
                        self.keys.insert(key);
                    } else {
                        self.keys.remove(&key);
                    }
                }
            }
            Input::Release => self.release(),
            _ => {}
        }
    }

    pub(crate) fn apply_text(&mut self, text: String, display: Geometry, synthetic: bool) -> oneshot::Receiver<InputResult> {
        let (reply, receipt) = oneshot::channel();
        if !valid_text(&text) {
            let _ = reply.send(InputResult::WindowsRejected);
            return receipt;
        }
        #[cfg(windows)]
        if let Some(service) = &self.service {
            service.text(text, display, reply);
            return receipt;
        }
        #[cfg(not(windows))]
        let _ = display;
        let result = if synthetic || native::text(&text) {
            InputResult::Applied
        } else {
            InputResult::WindowsRejected
        };
        let _ = reply.send(result);
        receipt
    }

    pub(crate) fn apply_click(&mut self, x: f32, y: f32, button: u8, display: Geometry, synthetic: bool) -> oneshot::Receiver<InputResult> {
        let (reply, receipt) = oneshot::channel();
        if button >= 3 || self.buttons.contains(&button) {
            let _ = reply.send(InputResult::WindowsRejected);
            return receipt;
        }
        if display.point(x, y).is_none() {
            let _ = reply.send(InputResult::OutsideDisplay);
            return receipt;
        }
        #[cfg(windows)]
        if let Some(service) = &self.service {
            service.click(x, y, button, display, reply);
            return receipt;
        }
        let _ = reply.send(if synthetic { InputResult::Applied } else { native::click(display, x, y, button) });
        receipt
    }

    pub fn release(&mut self) {
        #[cfg(windows)]
        if let Some(service) = &self.service {
            service.reset();
            return;
        }
        for key in self.keys.drain() {
            native::key(key, false);
        }
        for button in self.buttons.drain() {
            native::button(button, false);
        }
    }
}

impl Drop for HeldInput {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(windows)]
mod native {
    use super::{Geometry, InputResult};
    use std::mem::size_of;
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint},
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{GetPhysicalCursorPos, SetPhysicalCursorPos},
        },
    };

    pub fn position(display: Geometry, x: f32, y: f32) {
        let _ = place_pointer(display, x, y);
    }

    fn place_pointer(display: Geometry, x: f32, y: f32) -> Result<(), InputResult> {
        let (x, y) = display.point(x, y).ok_or(InputResult::OutsideDisplay)?;
        let on_monitor = unsafe {
            // Match the capture thread's coordinate space for the monitor hit test.
            let previous = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            if previous.0.is_null() {
                return Err(InputResult::WindowsRejected);
            }
            let monitor = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL);
            SetThreadDpiAwarenessContext(previous);
            !monitor.0.is_null()
        };
        if !on_monitor {
            return Err(InputResult::OutsideDisplay);
        }
        let mut actual = POINT::default();
        unsafe {
            // Physical coordinates are independent of the input thread's DPI context.
            SetPhysicalCursorPos(x, y).map_err(|_| InputResult::WindowsRejected)?;
            GetPhysicalCursorPos(&mut actual).map_err(|_| InputResult::WindowsRejected)?;
        }
        // Windows can confine the cursor even when the positioning call succeeds.
        if (actual.x, actual.y) != (x, y) {
            return Err(InputResult::PointerPositionChanged);
        }
        Ok(())
    }

    fn button_flags(button: u8, down: bool) -> MOUSE_EVENT_FLAGS {
        match (button, down) {
            (0, true) => MOUSEEVENTF_LEFTDOWN,
            (0, false) => MOUSEEVENTF_LEFTUP,
            (1, true) => MOUSEEVENTF_MIDDLEDOWN,
            (1, false) => MOUSEEVENTF_MIDDLEUP,
            (2, true) => MOUSEEVENTF_RIGHTDOWN,
            (2, false) => MOUSEEVENTF_RIGHTUP,
            _ => unreachable!("validated mouse button"),
        }
    }

    pub fn click(display: Geometry, x: f32, y: f32, button: u8) -> InputResult {
        if let Err(reason) = place_pointer(display, x, y) {
            return reason;
        }
        let input = [mouse_event(button_flags(button, true), 0), mouse_event(button_flags(button, false), 0)];
        let sent = unsafe { SendInput(&input, size_of::<INPUT>() as i32) };
        if sent == 1 { self::button(button, false); }
        if sent == input.len() as u32 { InputResult::Applied } else { InputResult::WindowsRejected }
    }

    pub fn button(button: u8, down: bool) -> bool {
        button < 3 && send(mouse_event(button_flags(button, down), 0))
    }

    pub fn positioned_button(display: Geometry, x: f32, y: f32, button: u8, down: bool) -> bool {
        place_pointer(display, x, y).is_ok() && self::button(button, down)
    }

    pub fn scroll(display: Geometry, x: f32, y: f32, dy: i32) {
        if place_pointer(display, x, y).is_ok() {
            send(mouse_event(MOUSEEVENTF_WHEEL, dy as u32));
        }
    }

    fn mouse_event(flags: MOUSE_EVENT_FLAGS, data: u32) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    mouseData: data,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        }
    }

    pub fn key(key: u16, down: bool) -> bool {
        let scan = unsafe { MapVirtualKeyW(u32::from(key), MAPVK_VK_TO_VSC_EX) };
        let mut flags = if scan == 0 {
            KEYBD_EVENT_FLAGS(0)
        } else {
            KEYEVENTF_SCANCODE
        };
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        if scan & 0xff00 == 0xe000 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        send(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: if scan == 0 {
                        VIRTUAL_KEY(key)
                    } else {
                        VIRTUAL_KEY(0)
                    },
                    wScan: (scan & 0xff) as u16,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        })
    }

    pub fn text(text: &str) -> bool {
        let units = text.chars().filter(|ch| !ch.is_control()).flat_map(|ch| {
                let mut units = [0; 2];
                let count = ch.encode_utf16(&mut units).len();
                units.into_iter().take(count)
            });
        let inputs: Vec<_> = units.flat_map(|unit| {
            [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP].map(|flags| INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT {
                    wScan: unit, dwFlags: flags, ..Default::default()
                } },
            })
        }).collect();
        !inputs.is_empty() && unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize == inputs.len() }
    }

    fn send(input: INPUT) -> bool {
        unsafe { SendInput(&[input], size_of::<INPUT>() as i32) == 1 }
    }
}

#[cfg(test)]
#[test]
fn text_limit_counts_windows_utf16_units() {
    assert!(valid_text(&"x".repeat(256)));
    assert!(valid_text(&"🙂".repeat(128)));
    assert!(!valid_text(&"🙂".repeat(129)));
    assert!(!valid_text(""));
    assert!(!valid_text("\n\t"));
}

#[cfg(not(windows))]
mod native {
    use super::{Geometry, InputResult};
    pub fn position(_: Geometry, _: f32, _: f32) {}
    pub fn positioned_button(_: Geometry, _: f32, _: f32, _: u8, _: bool) -> bool {
        false
    }
    pub fn click(_: Geometry, _: f32, _: f32, _: u8) -> InputResult { InputResult::WindowsRejected }
    pub fn button(_: u8, _: bool) -> bool {
        false
    }
    pub fn scroll(_: Geometry, _: f32, _: f32, _: i32) {}
    pub fn text(_: &str) -> bool { false }
    pub fn key(_: u16, _: bool) -> bool {
        false
    }
}
