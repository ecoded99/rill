use crate::screen::{Frame, PixelMove, PixelRect};
use image::{
    RgbImage,
    imageops::{crop_imm, replace},
};

fn frame_moves(old: &Frame, new: &Frame) -> Vec<PixelMove> {
    if let Some(d) = new
        .damage
        .as_ref()
        .filter(|d| old.damage.as_ref().is_some_and(|o| o.serial == d.before))
    {
        if !d.moves.is_empty() && d.moves.len() <= 16 {
            return d.moves.clone();
        }
    }
    // Compositors may report only dirty rectangles for a window drag.
    let (Some(a), Some(b)) = (old.focused_window, new.focused_window) else {
        return vec![];
    };
    let (w, h) = new.pixels.dimensions();
    let bounds = |r: crate::screen::Region| {
        (
            (r.left * w as f32).round() as u32,
            (r.top * h as f32).round() as u32,
            ((r.right - r.left) * w as f32).round() as u32,
            ((r.bottom - r.top) * h as f32).round() as u32,
        )
    };
    let (sx, sy, sw, sh) = bounds(a);
    let (x, y, width, height) = bounds(b);
    if (sx, sy) == (x, y) || (sw, sh) != (width, height) || sw == 0 || sh == 0 {
        return vec![];
    }
    vec![PixelMove {
        sx,
        sy,
        dst: PixelRect { x, y, w: sw, h: sh },
    }]
}

pub fn hinted(old: &Frame, new: &Frame) -> bool {
    !frame_moves(old, new).is_empty()
}

fn word(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&(value as u16).to_le_bytes());
}

// Some compositors report a scroll as damage only. Infer a candidate from changed
// samples, then let the full pixel comparison below verify and repair the prediction.
fn scroll(old: &RgbImage, new: &RgbImage) -> Option<[u32; 6]> {
    let (w, h) = old.dimensions();
    let mut changed = Vec::new();
    let spacing = (w.max(h) / 32).max(3) as usize;
    for y in (0..h).step_by(spacing) {
        for x in (0..w).step_by(spacing) {
            if old.get_pixel(x, y) != new.get_pixel(x, y) {
                changed.push((x, y));
            }
        }
    }
    if changed.len() < 12 {
        return None;
    }
    let extent = (h / 2).min(96) as i32;
    let mut best = (0, 0);
    for shift in -extent..=extent {
        if shift == 0 {
            continue;
        }
        let score = changed
            .iter()
            .filter(|&&(x, y)| {
                let sy = y as i32 - shift;
                (0..h as i32).contains(&sy) && old.get_pixel(x, sy as u32) == new.get_pixel(x, y)
            })
            .count();
        if score > best.0 {
            best = (score, shift);
        }
    }
    if best.0 * 5 < changed.len() * 3 {
        return None;
    }
    let margin = spacing as u32 - 1;
    let left = changed.iter().map(|p| p.0).min()?.saturating_sub(margin);
    let right = (changed.iter().map(|p| p.0).max()? + margin + 1).min(w);
    let top = changed.iter().map(|p| p.1).min()?.saturating_sub(margin);
    let bottom = (changed.iter().map(|p| p.1).max()? + margin + 1).min(h);
    let dy = best.1;
    let height = (bottom - top).checked_sub(dy.unsigned_abs())?;
    (height > 0).then_some([
        left,
        top + (-dy).max(0) as u32,
        left,
        top + dy.max(0) as u32,
        right - left,
        height,
    ])
}

pub fn encode(
    old: &Frame,
    new: &Frame,
    prev: &RgbImage,
    current: &RgbImage,
    budget: usize,
) -> Option<Vec<u8>> {
    if old.geometry != new.geometry || prev.dimensions() != current.dimensions() {
        return None;
    }
    let (w, h) = prev.dimensions();
    let (sw, sh) = new.pixels.dimensions();
    let scale = |x: u32, small: u32, full: u32| (x * small + full / 2) / full;
    let mut predicted = prev.clone();
    let mut moves = Vec::new();
    for m in frame_moves(old, new) {
        let dst = m.dst;
        let (sx, sy, x, y) = (
            scale(m.sx, w, sw),
            scale(m.sy, h, sh),
            scale(dst.x, w, sw),
            scale(dst.y, h, sh),
        );
        let width = scale(dst.w, w, sw).min(w.saturating_sub(x.max(sx)));
        let height = scale(dst.h, h, sh).min(h.saturating_sub(y.max(sy)));
        if width == 0 || height == 0 || (sx, sy) == (x, y) {
            continue;
        }
        moves.push([sx, sy, x, y, width, height]);
    }
    if moves.is_empty() {
        moves.push(scroll(prev, current)?);
    }
    for &[sx, sy, x, y, width, height] in &moves {
        let src = crop_imm(prev, sx, sy, width, height).to_image();
        replace(&mut predicted, &src, x.into(), y.into());
    }
    // Verify every remaining preview pixel against this peer's acknowledged source.
    // Moves always read from the previous image, even when their rectangles overlap.
    let mut repairs: Vec<PixelRect> = Vec::new();
    for y in (0..h).step_by(8) {
        let rows = 8.min(h - y);
        let mut x = 0;
        while x < w {
            let differs = |col: u32| {
                (y..y + rows).any(|row| {
                    let start = ((row * w + col) * 3) as usize;
                    let end = start + (8.min(w - col) * 3) as usize;
                    predicted.as_raw()[start..end] != current.as_raw()[start..end]
                })
            };
            if !differs(x) {
                x += 8;
                continue;
            }
            let start = x;
            x += 8;
            while x < w && differs(x) {
                x += 8
            }
            let width = x.min(w) - start;
            if let Some(last) = repairs
                .iter_mut()
                .rev()
                .find(|r| r.x == start && r.w == width && r.y + r.h == y)
            {
                last.h += rows
            } else {
                repairs.push(PixelRect {
                    x: start,
                    y,
                    w: width,
                    h: rows,
                });
            }
            if repairs.len() > 32 {
                return None;
            }
        }
    }
    let mut out = Vec::new();
    word(&mut out, moves.len() as u32);
    for rect in moves {
        for v in rect {
            word(&mut out, v);
        }
    }
    word(&mut out, repairs.len() as u32);
    for r in repairs {
        let tile = crop_imm(current, r.x, r.y, r.w, r.h).to_image();
        let data = webp::Encoder::from_rgb(tile.as_raw(), r.w, r.h).encode_lossless();
        if out.len() + 10 + data.len() + 4 >= budget {
            return None;
        }
        for v in [r.x, r.y, r.w, r.h, data.len() as u32] {
            word(&mut out, v);
        }
        out.extend_from_slice(&data);
    }
    (out.len() + 4 < budget).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::{Damage, Geometry};
    use image::Rgb;
    use std::time::Instant;

    fn frame(image: &RgbImage, before: u64, moves: Vec<PixelMove>) -> Frame {
        Frame {
            geometry: Geometry {
                left: 0,
                top: 0,
                width: image.width(),
                height: image.height(),
                revision: 1,
                source: crate::screen::AUTO_DISPLAY,
            },
            damage: Some(Damage {
                before,
                serial: before + 1,
                moves,
                dirty: vec![],
            }),
            captured: Instant::now(),
            cursor: None,
            console_desktop: None,
            cursor_shape: None,
            activity: None,
            focused_window: None,
            pixels: image.clone().into(),
        }
    }

    #[test]
    fn scrolls_and_overlapping_moves_reconstruct_from_one_reference() {
        let old = RgbImage::from_fn(96, 64, |x, y| Rgb([x as u8, y as u8, (x ^ y) as u8]));
        let prior = frame(&old, 0, vec![]);
        let move_rect = |sx, sy, x, y, w, h| PixelMove {
            sx,
            sy,
            dst: PixelRect { x, y, w, h },
        };
        for hints in [
            vec![],
            vec![move_rect(0, 0, 0, 8, 96, 56), move_rect(0, 8, 0, 0, 96, 8)],
        ] {
            let mut new = old.clone();
            for m in [move_rect(0, 0, 0, 8, 96, 56), move_rect(0, 8, 0, 0, 96, 8)] {
                let r = m.dst;
                replace(
                    &mut new,
                    &crop_imm(&old, m.sx, m.sy, r.w, r.h).to_image(),
                    r.x.into(),
                    r.y.into(),
                );
            }
            new.put_pixel(14, 15, Rgb([250, 5, 2]));
            let current = frame(&new, 1, hints);
            assert!(encode(&prior, &current, &old, &new, 8).is_none());
            let packet = encode(&prior, &current, &old, &new, 4096).unwrap();
            let mut offset = 0;
            let word = |offset: &mut usize| {
                let value = u16::from_le_bytes(packet[*offset..*offset + 2].try_into().unwrap());
                *offset += 2;
                u32::from(value)
            };
            let mut actual = old.clone();
            for _ in 0..word(&mut offset) {
                let [sx, sy, x, y, w, h] = std::array::from_fn(|_| word(&mut offset));
                replace(
                    &mut actual,
                    &crop_imm(&old, sx, sy, w, h).to_image(),
                    x.into(),
                    y.into(),
                );
            }
            for _ in 0..word(&mut offset) {
                let [x, y, w, h, len] = std::array::from_fn(|_| word(&mut offset));
                let part = webp::Decoder::new(&packet[offset..offset + len as usize])
                    .decode()
                    .unwrap();
                let image = RgbImage::from_raw(w, h, part.to_vec()).unwrap();
                replace(&mut actual, &image, x.into(), y.into());
                offset += len as usize;
            }
            assert_eq!(offset, packet.len());
            assert_eq!(actual, new);
        }
        assert!(scroll(&old, &old).is_none());
    }
}
