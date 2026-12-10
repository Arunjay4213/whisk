//! Pure pixel work for icons: alpha handling, high-quality resampling, the
//! placeholder glyph, a visual-similarity test and a tiny PNG writer.
//!
//! No OS calls and no `unsafe`, so this file is unit-tested natively on Linux:
//! `rustc --edition 2024 --test crates/whisk/src/icons/pixels.rs -o /tmp/px && /tmp/px`.
//!
//! Every buffer is BGRA, 4 bytes per pixel, rows top-down with no padding.
//! "Premultiplied" means each colour channel is already multiplied by alpha,
//! which is what Direct2D (`D2D1_ALPHA_MODE_PREMULTIPLIED`) and `AlphaBlend` want.
#![forbid(unsafe_code)]

/// How the alpha channel of a freshly read 32-bit bitmap should be interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaKind {
    /// Every alpha byte is 0: the bitmap carries no alpha (old-style icon, use the AND mask).
    Absent,
    /// Some colour channel is larger than its alpha: straight (non-premultiplied) alpha.
    Straight,
    /// Every colour channel is at most its alpha: already premultiplied (or fully opaque).
    Premultiplied,
}

/// Classifies a BGRA buffer's alpha. Fully opaque buffers count as premultiplied
/// (both interpretations are then identical).
pub fn classify_alpha(px: &[u8]) -> AlphaKind {
    let mut any_alpha = false;
    let mut straight = false;
    for p in px.as_chunks::<4>().0.iter() {
        let a = p[3];
        if a != 0 {
            any_alpha = true;
        }
        if p[0] > a || p[1] > a || p[2] > a {
            straight = true;
        }
    }
    match (any_alpha, straight) {
        (false, _) => AlphaKind::Absent,
        (true, true) => AlphaKind::Straight,
        (true, false) => AlphaKind::Premultiplied,
    }
}

/// Straight alpha to premultiplied, in place, with correct rounding.
pub fn premultiply(px: &mut [u8]) {
    for p in px.as_chunks_mut::<4>().0.iter_mut() {
        let a = u32::from(p[3]);
        for c in &mut p[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
    }
}

/// Sets alpha from an AND mask read as 32-bit pixels: a non-black mask pixel is
/// transparent. Colour of transparent pixels is cleared so the result is premultiplied.
pub fn apply_and_mask(px: &mut [u8], mask: &[u8]) {
    for (p, m) in px.as_chunks_mut::<4>().0.iter_mut().zip(mask.as_chunks::<4>().0.iter()) {
        if m[0] | m[1] | m[2] != 0 {
            p.copy_from_slice(&[0, 0, 0, 0]);
        } else {
            p[3] = 255;
        }
    }
}

/// Converts any classified buffer to premultiplied in place. `mask` is the AND
/// mask (same size) when the source is an icon; `None` for plain bitmaps,
/// which are then treated as opaque when they carry no alpha.
pub fn normalize_to_premultiplied(px: &mut [u8], mask: Option<&[u8]>) {
    match classify_alpha(px) {
        AlphaKind::Premultiplied => {}
        AlphaKind::Straight => premultiply(px),
        AlphaKind::Absent => match mask {
            Some(m) => apply_and_mask(px, m),
            None => px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255),
        },
    }
}

/// True when no pixel is visible.
pub fn is_blank(px: &[u8]) -> bool {
    px.as_chunks::<4>().0.iter().all(|p| p[3] == 0)
}

/// Catmull-Rom cubic (B=0, C=0.5): sharp, little ringing. Good for small icons.
fn cubic(x: f32) -> f32 {
    let x = x.abs();
    if x < 1.0 {
        1.5 * x * x * x - 2.5 * x * x + 1.0
    } else if x < 2.0 {
        -0.5 * x * x * x + 2.5 * x * x - 4.0 * x + 2.0
    } else {
        0.0
    }
}

/// Contribution list for one output sample: first source index and weights.
struct Taps {
    start: usize,
    weights: Vec<f32>,
}

fn taps(src: usize, dst: usize) -> Vec<Taps> {
    let scale = src as f32 / dst as f32;
    // When shrinking, widen the kernel so every source pixel contributes (no aliasing).
    let fs = scale.max(1.0);
    let support = 2.0 * fs;
    (0..dst)
        .map(|o| {
            let center = (o as f32 + 0.5) * scale - 0.5;
            let lo = (center - support).ceil().max(0.0) as usize;
            let hi = ((center + support).floor() as isize).min(src as isize - 1).max(0) as usize;
            let mut weights: Vec<f32> = (lo..=hi).map(|i| cubic((i as f32 - center) / fs)).collect();
            let sum: f32 = weights.iter().sum();
            if sum.abs() > f32::EPSILON {
                weights.iter_mut().for_each(|w| *w /= sum);
            }
            Taps { start: lo, weights }
        })
        .collect()
}

/// Resamples a premultiplied BGRA image to `dw` x `dh` with a separable
/// Catmull-Rom filter. Resampling premultiplied pixels avoids dark fringes at
/// transparent edges. Output channels are clamped so the result stays valid
/// premultiplied data (colour <= alpha).
pub fn resize(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Vec<u8> {
    assert_eq!(src.len(), sw * sh * 4, "source size mismatch");
    if sw == dw && sh == dh {
        return src.to_vec();
    }
    let hx = taps(sw, dw);
    let vy = taps(sh, dh);
    // Horizontal pass: sh rows x dw columns, f32.
    let mut mid = vec![0f32; dw * sh * 4];
    for y in 0..sh {
        let row = &src[y * sw * 4..(y + 1) * sw * 4];
        for (x, t) in hx.iter().enumerate() {
            let mut acc = [0f32; 4];
            for (k, w) in t.weights.iter().enumerate() {
                let p = &row[(t.start + k) * 4..(t.start + k) * 4 + 4];
                for c in 0..4 {
                    acc[c] += f32::from(p[c]) * w;
                }
            }
            mid[(y * dw + x) * 4..(y * dw + x) * 4 + 4].copy_from_slice(&acc);
        }
    }
    // Vertical pass.
    let mut out = vec![0u8; dw * dh * 4];
    for (y, t) in vy.iter().enumerate() {
        for x in 0..dw {
            let mut acc = [0f32; 4];
            for (k, w) in t.weights.iter().enumerate() {
                let i = ((t.start + k) * dw + x) * 4;
                for c in 0..4 {
                    acc[c] += mid[i + c] * w;
                }
            }
            let a = acc[3].round().clamp(0.0, 255.0);
            let o = (y * dw + x) * 4;
            for c in 0..3 {
                out[o + c] = acc[c].round().clamp(0.0, a) as u8;
            }
            out[o + 3] = a as u8;
        }
    }
    out
}

/// Bounding box `(x0, y0, x1, y1)` (exclusive) of pixels with alpha above `threshold`.
pub fn opaque_bounds(px: &[u8], w: usize, h: usize, threshold: u8) -> Option<(usize, usize, usize, usize)> {
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            if px[(y * w + x) * 4 + 3] > threshold {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    (x1 > x0).then_some((x0, y0, x1, y1))
}

/// Mean absolute difference (0..=255) between two premultiplied images after
/// both are reduced to 16x16. Used to decide whether an executable's icon is
/// the same picture as a window's (low-resolution) icon.
pub fn difference(a: &[u8], aw: usize, ah: usize, b: &[u8], bw: usize, bh: usize) -> f32 {
    const N: usize = 16;
    let sa = resize(a, aw, ah, N, N);
    let sb = resize(b, bw, bh, N, N);
    let total: u32 = sa.iter().zip(&sb).map(|(x, y)| u32::from(x.abs_diff(*y))).sum();
    total as f32 / (N * N * 4) as f32
}

/// Signed distance from point `(x, y)` to a rounded rectangle centred at
/// `(cx, cy)` with half extents `(hw, hh)` and corner radius `r` (negative inside).
fn rounded_rect_sd(x: f32, y: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (x - cx).abs() - (hw - r);
    let qy = (y - cy).abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Coverage (0..1) of a pixel by a shape whose signed distance at its centre is `d`.
fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0.0, 1.0)
}

/// Composites premultiplied colour `(b, g, r)` with coverage `a` (0..1) over pixel `p`.
fn blend_over(p: &mut [u8], bgr: [u8; 3], a: f32) {
    if a <= 0.0 {
        return;
    }
    for c in 0..3 {
        let src = f32::from(bgr[c]) * a;
        p[c] = (src + f32::from(p[c]) * (1.0 - a)).round().min(255.0) as u8;
    }
    p[3] = (a * 255.0 + f32::from(p[3]) * (1.0 - a)).round().min(255.0) as u8;
}

/// Neutral placeholder shown until an app's icon arrives: a soft grey rounded
/// tile with a simple window glyph (frame and title bar). Anti-aliased, reads
/// well on dark and light backgrounds, and has the same footprint as a real
/// app icon so rows do not shift when the icon arrives.
pub fn placeholder(size: usize) -> Vec<u8> {
    let s = size as f32;
    let mut px = vec![0u8; size * size * 4];
    let c = s / 2.0;
    let tile_half = s * 0.42;
    let tile_r = s * 0.20;
    let win_hw = s * 0.25;
    let win_hh = s * 0.20;
    let win_r = s * 0.05;
    let stroke = (s / 20.0).max(1.25);
    let bar_y = c - win_hh + stroke + s * 0.05;
    for y in 0..size {
        for x in 0..size {
            let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
            let p = &mut px[(y * size + x) * 4..(y * size + x) * 4 + 4];
            // Tile: mid grey at 30 % so it is visible on both themes without shouting.
            let tile = coverage(rounded_rect_sd(fx, fy, c, c, tile_half, tile_half, tile_r));
            blend_over(p, [0x8c, 0x8c, 0x8c], tile * 0.30);
            // Window frame: an outline (ring) of the inner rounded rectangle.
            let d = rounded_rect_sd(fx, fy, c, c, win_hw, win_hh, win_r);
            let ring = coverage(d) - coverage(d + stroke);
            blend_over(p, [0xd8, 0xd8, 0xd8], ring.max(0.0) * 0.85);
            // Title bar line.
            let inside = coverage(d + stroke * 0.5);
            let bar = coverage((fy - bar_y).abs() - stroke * 0.5) * inside;
            blend_over(p, [0xd8, 0xd8, 0xd8], bar * 0.85);
        }
    }
    px
}

/// Encodes a premultiplied BGRA image as an RGBA PNG (stored deflate blocks:
/// big files, but tiny code). Only used by the icon dump for verification.
pub fn encode_png(px: &[u8], w: usize, h: usize) -> Vec<u8> {
    // Raw scanlines: filter byte 0 then straight RGBA.
    let mut raw = Vec::with_capacity(h * (1 + w * 4));
    for y in 0..h {
        raw.push(0);
        for p in px[y * w * 4..(y + 1) * w * 4].as_chunks::<4>().0.iter() {
            let a = u32::from(p[3]);
            let un = |c: u8| (u32::from(c) * 255 + a / 2).checked_div(a).map_or(0, |v| v.min(255) as u8);
            raw.extend_from_slice(&[un(p[2]), un(p[1]), un(p[0]), p[3]]);
        }
    }
    // zlib stream with stored blocks.
    let mut z = vec![0x78, 0x01];
    let mut chunks = raw.chunks(65535).peekable();
    if raw.is_empty() {
        z.extend_from_slice(&[1, 0, 0, 0xff, 0xff]);
    }
    while let Some(chunk) = chunks.next() {
        let last = chunks.peek().is_none();
        let len = chunk.len() as u16;
        z.push(u8::from(last));
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(chunk);
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&(w as u32).to_be_bytes());
    ihdr.extend_from_slice(&(h as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    out
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// Copies `src` (premultiplied, `sw` x `sh`) onto `dst` (`dw` wide) at
/// `(ox, oy)`, scaled up by an integer `zoom` with nearest neighbour, composited
/// over what is already there. Used to build the verification contact sheet.
#[allow(clippy::too_many_arguments)]
pub fn blit_over(dst: &mut [u8], dw: usize, src: &[u8], sw: usize, sh: usize, ox: usize, oy: usize, zoom: usize) {
    for y in 0..sh * zoom {
        for x in 0..sw * zoom {
            let s = &src[((y / zoom) * sw + x / zoom) * 4..][..4];
            let i = ((oy + y) * dw + ox + x) * 4;
            let Some(d) = dst.get_mut(i..i + 4) else { continue };
            let inv = 255 - u32::from(s[3]);
            for c in 0..4 {
                d[c] = (u32::from(s[c]) + (u32::from(d[c]) * inv + 127) / 255).min(255) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: usize, h: usize, p: [u8; 4]) -> Vec<u8> {
        p.repeat(w * h)
    }

    #[test]
    fn classify() {
        assert_eq!(classify_alpha(&solid(2, 2, [10, 20, 30, 0])), AlphaKind::Absent);
        assert_eq!(classify_alpha(&[200, 200, 200, 100, 0, 0, 0, 255]), AlphaKind::Straight);
        assert_eq!(classify_alpha(&[50, 50, 50, 100, 0, 0, 0, 255]), AlphaKind::Premultiplied);
    }

    #[test]
    fn premultiply_rounds() {
        let mut p = vec![255, 128, 0, 128];
        premultiply(&mut p);
        assert_eq!(p, vec![128, 64, 0, 128]);
    }

    #[test]
    fn mask_makes_transparent() {
        let mut p = vec![10, 20, 30, 0, 40, 50, 60, 0];
        let m = vec![255, 255, 255, 0, 0, 0, 0, 0];
        normalize_to_premultiplied(&mut p, Some(&m));
        assert_eq!(p, vec![0, 0, 0, 0, 40, 50, 60, 255]);
    }

    #[test]
    fn no_alpha_no_mask_is_opaque() {
        let mut p = vec![10, 20, 30, 0];
        normalize_to_premultiplied(&mut p, None);
        assert_eq!(p, vec![10, 20, 30, 255]);
    }

    #[test]
    fn resize_identity_and_solid() {
        let src = solid(32, 32, [40, 80, 120, 200]);
        assert_eq!(resize(&src, 32, 32, 32, 32), src);
        for (dw, dh) in [(40, 40), (60, 60), (20, 20), (16, 16)] {
            let out = resize(&src, 32, 32, dw, dh);
            assert_eq!(out.len(), dw * dh * 4);
            assert!(out.as_chunks::<4>().0.iter().all(|p| *p == [40, 80, 120, 200]), "solid colour drifted at {dw}");
        }
    }

    #[test]
    fn resize_keeps_premultiplied_invariant() {
        // Hard edge between opaque white and transparent: ringing must not create colour > alpha.
        let mut src = vec![0u8; 32 * 32 * 4];
        for y in 0..32 {
            for x in 0..16 {
                src[(y * 32 + x) * 4..][..4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        for size in [40, 60, 24] {
            let out = resize(&src, 32, 32, size, size);
            assert!(out.as_chunks::<4>().0.iter().all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
            assert_eq!(classify_alpha(&out), AlphaKind::Premultiplied);
        }
    }

    #[test]
    fn difference_detects_same_and_different() {
        let red = solid(32, 32, [0, 0, 255, 255]);
        let red_big = solid(48, 48, [0, 0, 255, 255]);
        let blue = solid(48, 48, [255, 0, 0, 255]);
        assert!(difference(&red, 32, 32, &red_big, 48, 48) < 1.0);
        assert!(difference(&red, 32, 32, &blue, 48, 48) > 100.0);
    }

    #[test]
    fn bounds() {
        let mut p = vec![0u8; 8 * 8 * 4];
        p[(2 * 8 + 3) * 4 + 3] = 255;
        p[(5 * 8 + 6) * 4 + 3] = 255;
        assert_eq!(opaque_bounds(&p, 8, 8, 0), Some((3, 2, 7, 6)));
        assert_eq!(opaque_bounds(&vec![0u8; 16], 2, 2, 0), None);
    }

    #[test]
    fn placeholder_is_valid_premultiplied_and_visible() {
        for s in [20, 40, 60] {
            let p = placeholder(s);
            assert_eq!(p.len(), s * s * 4);
            assert!(!is_blank(&p));
            assert!(p.as_chunks::<4>().0.iter().all(|q| q[0] <= q[3] && q[1] <= q[3] && q[2] <= q[3]));
            // Corners stay transparent (rounded tile).
            assert_eq!(p[3], 0);
        }
    }

    #[test]
    fn png_structure() {
        let png = encode_png(&solid(3, 2, [0, 0, 128, 128]), 3, 2);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
        assert!(png.ends_with(&[0xAE, 0x42, 0x60, 0x82]));
    }

    #[test]
    fn blit_composites() {
        let mut dst = solid(4, 4, [0, 0, 0, 255]);
        blit_over(&mut dst, 4, &[0, 0, 128, 128], 1, 1, 1, 1, 2);
        assert_eq!(&dst[(4 + 1) * 4..][..4], &[0, 0, 128, 255]);
        assert_eq!(&dst[0..4], &[0, 0, 0, 255]);
    }
}
