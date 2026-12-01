use crate::screen::{CursorShape, Geometry};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{ffi::c_void, mem::size_of, ptr::null_mut, sync::Arc};
use windows::Win32::{
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
        DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, SelectObject,
    },
    UI::WindowsAndMessaging::{
        CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo,
        GetPhysicalCursorPos, HICON, ICONINFO,
    },
};

#[derive(Default)]
pub(crate) struct CursorSampler {
    handle: usize,
    shape: Option<Arc<CursorShape>>,
}

impl CursorSampler {
    pub fn sample(&mut self, geometry: Geometry) -> (Option<(f32, f32)>, Option<Arc<CursorShape>>) {
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetCursorInfo(&mut info) }.is_err() || info.flags.0 & CURSOR_SHOWING.0 == 0 {
            return (None, None);
        }
        let mut point = info.ptScreenPos;
        let _ = unsafe { GetPhysicalCursorPos(&mut point) };
        let position = geometry.relative_position(point.x, point.y);
        if position.is_none() {
            return (None, None);
        }
        let handle = info.hCursor.0 as usize;
        if self.handle != handle {
            self.handle = handle;
            self.shape = capture_shape(HICON(info.hCursor.0)).map(Arc::new);
        }
        (position, self.shape.clone())
    }
}

fn capture_shape(cursor: HICON) -> Option<CursorShape> {
    unsafe {
        let mut icon = ICONINFO::default();
        GetIconInfo(cursor, &mut icon).ok()?;
        let mut bitmap = BITMAP::default();
        let monochrome = icon.hbmColor.is_invalid();
        let source = if monochrome {
            icon.hbmMask
        } else {
            icon.hbmColor
        };
        let size = GetObjectW(
            source.into(),
            size_of::<BITMAP>() as i32,
            Some((&mut bitmap as *mut BITMAP).cast()),
        );
        let _ = DeleteObject(icon.hbmMask.into());
        if !monochrome {
            let _ = DeleteObject(icon.hbmColor.into());
        }
        let width = bitmap.bmWidth;
        let height = if monochrome {
            bitmap.bmHeight / 2
        } else {
            bitmap.bmHeight
        };
        if size == 0
            || !(1..=128).contains(&width)
            || !(1..=128).contains(&height)
            || icon.xHotspot >= width as u32
            || icon.yHotspot >= height as u32
        {
            return None;
        }
        let rgba = render(cursor, width, height)?;
        let webp = webp::Encoder::from_rgba(&rgba, width as u32, height as u32).encode_lossless();
        if webp.len() > 6 * 1024 {
            return None;
        }
        Some(CursorShape {
            x: icon.xHotspot,
            y: icon.yHotspot,
            webp: STANDARD.encode(&*webp),
        })
    }
}

fn render(cursor: HICON, width: i32, height: i32) -> Option<Vec<u8>> {
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = null_mut();
        let result = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .ok()
            .and_then(|bitmap| {
                let previous = SelectObject(dc, bitmap.into());
                let result = if previous.is_invalid() || bits.is_null() {
                    None
                } else {
                    let length = (width * height * 4) as usize;
                    let draw = |background| {
                        bits.cast::<u8>().write_bytes(background, length);
                        DrawIconEx(dc, 0, 0, cursor, width, height, 0, None, DI_NORMAL).ok()?;
                        let _ = GdiFlush();
                        Some(std::slice::from_raw_parts(bits.cast::<u8>(), length).to_vec())
                    };
                    let result = draw(0)
                        .zip(draw(255))
                        .map(|(black, white)| recover_rgba(black, &white));
                    SelectObject(dc, previous);
                    result
                };
                let _ = DeleteObject(bitmap.into());
                result
            });
        let _ = DeleteDC(dc);
        result
    }
}

fn recover_rgba(mut black: Vec<u8>, white: &[u8]) -> Vec<u8> {
    // Drawing over two backgrounds recovers transparency for both alpha and mask cursors.
    for (dark, light) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)) {
        if (0..3).any(|i| light[i] < dark[i]) {
            // A legacy XOR cursor can invert the desktop. Use a visible neutral pixel.
            dark.copy_from_slice(&[160, 160, 160, 255]);
            continue;
        }
        let alpha = 255 - (0..3).map(|i| light[i] - dark[i]).max().unwrap();
        if alpha != 0 {
            for channel in &mut dark[..3] {
                *channel = (u16::from(*channel) * 255 / u16::from(alpha)).min(255) as u8;
            }
        }
        dark.swap(0, 2);
        dark[3] = alpha;
    }
    black
}

#[test]
fn cursor_pixels_keep_color_and_transparency_with_legacy_masks() {
    let black = vec![0, 0, 0, 0, 10, 20, 100, 0, 255, 255, 255, 0, 0, 0, 0, 0];
    let white = [255, 255, 255, 0, 137, 147, 227, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(
        recover_rgba(black, &white),
        [
            0, 0, 0, 0, 199, 39, 19, 128, 160, 160, 160, 255, 0, 0, 0, 255
        ]
    );
}

#[test]
fn offscreen_windows_cursor_round_trips_with_its_hotspot() {
    use windows::Win32::UI::WindowsAndMessaging::{CreateCursor, DestroyCursor};

    let mut and_mask = [255u8; 32 * 32 / 8];
    let mut xor_mask = [0u8; 32 * 32 / 8];
    and_mask[0] = 0b0011_1111;
    xor_mask[0] = 0b1000_0000;
    let cursor = unsafe {
        CreateCursor(
            None,
            4,
            5,
            32,
            32,
            and_mask.as_ptr().cast(),
            xor_mask.as_ptr().cast(),
        )
    }
    .unwrap();
    let shape = capture_shape(HICON(cursor.0));
    unsafe { DestroyCursor(cursor) }.unwrap();
    let shape = shape.unwrap();
    assert_eq!((shape.x, shape.y), (4, 5));
    let bytes = STANDARD.decode(shape.webp).unwrap();
    let image = webp::Decoder::new(&bytes).decode().unwrap();
    assert_eq!((image.width(), image.height()), (32, 32));
    assert_eq!(
        &image[..12],
        &[255, 255, 255, 255, 0, 0, 0, 255, 0, 0, 0, 0]
    );
}
