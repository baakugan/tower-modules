//! Engine-independent picture work: the Nachbessern crop and paste-back, flattening on white, upright decoding and
//! the local transforms (flips, square crop). Every engine gets the same prepared input and every result gets the
//! same post step.

use crate::recipe::Box4;
use anyhow::{Result, anyhow, bail};
use lab_engine::flatten_white;
use std::path::Path;

/// Crop window for Nachbessern on the 0–1000 grid: the box plus half its size on every side (at least 60 grid
/// units), clamped to the picture.
pub fn fix_crop(b: &Box4) -> Box4 {
    let (h, w) = (b[2] - b[0], b[3] - b[1]);
    let (mh, mw) = ((h / 2).max(60), (w / 2).max(60));
    [b[0].saturating_sub(mh), b[1].saturating_sub(mw), (b[2] + mh).min(1000), (b[3] + mw).min(1000)]
}

/// `b` re-expressed on the 0–1000 grid of crop `c`.
pub fn box_in(b: &Box4, c: &Box4) -> Box4 {
    let f = |v: u16, a: u16, z: u16| (((v - a) as u32 * 1000 + (z - a) as u32 / 2) / (z - a) as u32).min(1000) as u16;
    [f(b[0], c[0], c[2]), f(b[1], c[1], c[3]), f(b[2], c[0], c[2]), f(b[3], c[1], c[3])]
}

fn px(v: u16, n: u32) -> u32 {
    ((v as f64 / 1000.0 * n as f64).round() as u32).min(n)
}

/// A base run's output as RGB on white (an RGBA output would show its old background again in the engine).
fn base_rgb(base: &Path) -> Result<image::RgbImage> {
    let img = image::open(base).map_err(|e| anyhow!("base picture unreadable ({}): {e}", base.display()))?;
    Ok(if img.color().has_alpha() { flatten_white(img.to_rgba8()) } else { img.to_rgb8() })
}

fn png(img: &image::RgbImage) -> Result<Vec<u8>> {
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png)?;
    Ok(out.into_inner())
}

/// What the engine gets for a Nachbessern run: the crop `c` of the base, flattened on white, as PNG.
pub fn fix_input(base: &Path, c: &Box4) -> Result<Vec<u8>> {
    let img = base_rgb(base)?;
    let (w, h) = img.dimensions();
    let (t, l, b, r) = (px(c[0], h), px(c[1], w), px(c[2], h), px(c[3], w));
    anyhow::ensure!(b > t && r > l, "the region is empty");
    png(&image::imageops::crop_imm(&img, l, t, r - l, b - t).to_image())
}

/// Nachbessern paste-back: the render (of crop `c`, or of the whole picture when `c` is None) goes into box `b`
/// (0–1000 of the full picture); every pixel outside `b` is the base's, bit-exact. A feather (1/6 of the box's
/// short side, ≤ 24 px) INSIDE the box hides the seam.
pub fn paste_back(base: &Path, render: &[u8], b: &Box4, c: Option<&Box4>) -> Result<Vec<u8>> {
    let base = base_rgb(base)?;
    let (w, h) = base.dimensions();
    let c = c.copied().unwrap_or([0, 0, 1000, 1000]);
    let (ct, cl, cb, cr) = (px(c[0], h), px(c[1], w), px(c[2], h), px(c[3], w));
    let mut r = image::load_from_memory(render).map_err(|e| anyhow!("render unreadable: {e}"))?.to_rgb8();
    if r.dimensions() != (cr - cl, cb - ct) {
        r = image::imageops::resize(&r, cr - cl, cb - ct, image::imageops::FilterType::Lanczos3);
    }
    let (t, l, bo, ri) = (px(b[0], h).max(ct), px(b[1], w).max(cl), px(b[2], h).min(cb), px(b[3], w).min(cr));
    if bo <= t || ri <= l {
        bail!("the region is empty");
    }
    let mut out = base.clone();
    let feather = (((bo - t).min(ri - l)) / 6).min(24) as f32;
    for y in t..bo {
        for x in l..ri {
            // distance to the nearest box edge in pixels (0 at the border row/column); smoothstep ramp
            let d = (x - l).min(ri - 1 - x).min(y - t).min(bo - 1 - y) as f32;
            let k = if feather <= 0.0 { 1.0 } else { ((d + 1.0) / (feather + 1.0)).min(1.0) };
            let a = k * k * (3.0 - 2.0 * k);
            let (p, q) = (base.get_pixel(x, y).0, r.get_pixel(x - cl, y - ct).0);
            let mix = |i: usize| (p[i] as f32 * (1.0 - a) + q[i] as f32 * a).round() as u8;
            out.put_pixel(x, y, image::Rgb([mix(0), mix(1), mix(2)]));
        }
    }
    png(&out)
}

/// Decode a stored original upright (EXIF orientation applied).
pub fn decode_upright(bytes: &[u8]) -> Result<image::DynamicImage> {
    use image::ImageDecoder;
    let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?.into_decoder()?;
    let orient = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec)?;
    img.apply_orientation(orient);
    Ok(img)
}

pub const OPS: &[&str] = &["flip_h", "flip_v", "crop_square"];

/// The largest side a `crop_square` that leaves the picture may have: twice the picture's long side, at most this.
pub const PAD_MAX_PX: i64 = 12_000;

/// A local transform as PNG (a Freisteller's alpha stays): mirror left↔right (`flip_h`) or top↔bottom (`flip_v`),
/// or `crop_square` — the largest square inside box `b`, centred in it; no box = the largest centred square.
/// `b` is `[top, left, bottom, right]` on the picture's 0–1000 grid and may reach past it (< 0, > 1000).
pub fn transform(bytes: &[u8], op: &str, b: Option<&[i32; 4]>) -> Result<Vec<u8>> {
    let img = decode_upright(bytes)?;
    let out = match op {
        "flip_h" => img.fliph(),
        "flip_v" => img.flipv(),
        "crop_square" => square_cut(&img, b)?,
        _ => bail!("unknown op {op}"),
    };
    let mut png = std::io::Cursor::new(Vec::new());
    out.write_to(&mut png, image::ImageFormat::Png)?;
    Ok(png.into_inner())
}

/// `crop_square`: inside the picture a plain crop; past its edge the canvas is padded — white, or transparent on a
/// picture with alpha (a Freisteller) — for a later Bearbeiten run to fill.
fn square_cut(img: &image::DynamicImage, b: Option<&[i32; 4]>) -> Result<image::DynamicImage> {
    use image::imageops::replace;
    let (x, y, s) = square(img.width(), img.height(), b)?;
    if x >= 0 && y >= 0 && x + s as i64 <= img.width() as i64 && y + s as i64 <= img.height() as i64 {
        return Ok(img.crop_imm(x as u32, y as u32, s, s));
    }
    Ok(if img.color().has_alpha() {
        let mut c = image::RgbaImage::new(s, s);
        match img.as_rgba8() {
            Some(src) => replace(&mut c, src, -x, -y),
            None => replace(&mut c, &img.to_rgba8(), -x, -y),
        }
        c.into()
    } else {
        let mut c = image::RgbImage::from_pixel(s, s, image::Rgb([255, 255, 255]));
        match img.as_rgb8() {
            Some(src) => replace(&mut c, src, -x, -y),
            None => replace(&mut c, &img.to_rgb8(), -x, -y),
        }
        c.into()
    })
}

/// The square `(x, y, side)` in pixels of a `w`×`h` picture: the largest one inside box `b`, centred in it. One that
/// leaves the picture must still overlap it and stay within [`PAD_MAX_PX`] / twice the long side.
fn square(w: u32, h: u32, b: Option<&[i32; 4]>) -> Result<(i64, i64, u32)> {
    let (w, h) = (w as i64, h as i64);
    let px = |v: i32, n: i64| (v as f64 / 1000.0 * n as f64).round() as i64;
    let [t, l, bo, r] = b.map_or([0, 0, h, w], |b| [px(b[0], h), px(b[1], w), px(b[2], h), px(b[3], w)]);
    let s = (bo - t).min(r - l);
    anyhow::ensure!(s > 0, "the region is empty");
    let (x, y) = (l + (r - l - s) / 2, t + (bo - t - s) / 2);
    if x < 0 || y < 0 || x + s > w || y + s > h {
        anyhow::ensure!(s <= (2 * w.max(h)).min(PAD_MAX_PX), "the square is larger than the padding limit");
        anyhow::ensure!(x < w && y < h && x + s > 0 && y + s > 0, "the square misses the picture");
    }
    Ok((x, y, s as u32))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::GenericImageView;

    fn write_png(dir: &Path, name: &str, img: &image::RgbImage) -> std::path::PathBuf {
        let p = dir.join(name);
        img.save(&p).unwrap();
        p
    }

    #[test]
    fn crop_and_box_math_match_the_proved_numbers() {
        let b = [382, 66, 488, 958];
        let c = fix_crop(&b);
        assert_eq!(c, [322, 0, 548, 1000]);
        assert_eq!(box_in(&b, &c), [265, 66, 735, 958]);
        assert_eq!(fix_crop(&[0, 0, 1000, 1000]), [0, 0, 1000, 1000]);
    }

    #[test]
    fn paste_back_keeps_every_pixel_outside_the_box() {
        let dir = std::env::temp_dir().join(format!("labd-prep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let base = write_png(&dir, "base.png", &image::RgbImage::from_pixel(100, 50, image::Rgb([10, 20, 30])));
        let render = png(&image::RgbImage::from_pixel(100, 50, image::Rgb([200, 200, 200]))).unwrap();
        let out = image::load_from_memory(&paste_back(&base, &render, &[200, 200, 800, 800], None).unwrap()).unwrap().to_rgb8();
        assert_eq!(out.get_pixel(0, 0).0, [10, 20, 30]);
        assert_eq!(out.get_pixel(99, 49).0, [10, 20, 30]);
        assert_eq!(out.get_pixel(50, 25).0, [200, 200, 200], "the box centre is the render");
        let crop = fix_input(&base, &[0, 0, 500, 500]).unwrap();
        assert_eq!(image::load_from_memory(&crop).unwrap().dimensions(), (50, 25));
        let flipped = image::load_from_memory(&transform(&render, "flip_v", None).unwrap()).unwrap();
        assert_eq!(flipped.dimensions(), (100, 50));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn crop_square_is_the_largest_square_in_the_box_centred() {
        assert_eq!(square(200, 100, None).unwrap(), (50, 0, 100), "no box: the centred square");
        // a box a hair off square (the page rounds to the 0–1000 grid) → the square on its short side, centred
        assert_eq!(square(4000, 3000, Some(&[100, 200, 900, 802])).unwrap(), (804, 300, 2400));
        assert!(square(100, 100, Some(&[0, 0, 4, 1000])).is_err(), "a box under one pixel high is empty");
        let mut img = image::RgbImage::from_pixel(300, 200, image::Rgb([255, 255, 255]));
        img.put_pixel(150, 100, image::Rgb([255, 0, 0]));
        let out = image::load_from_memory(&transform(&png(&img).unwrap(), "crop_square", Some(&[250, 250, 750, 750])).unwrap()).unwrap().to_rgb8();
        assert_eq!(out.dimensions(), (100, 100));
        assert_eq!(out.get_pixel(50, 50).0, [255, 0, 0], "the picture's centre stays the square's centre");
    }

    #[test]
    fn crop_square_past_the_edge_pads_the_canvas() {
        // 300×200 → the square holding the whole picture: 50 px padded above and below
        let whole = [-250, 0, 1250, 1000];
        assert_eq!(square(300, 200, Some(&whole)).unwrap(), (0, -50, 300));
        let mut rgb = image::RgbImage::from_pixel(300, 200, image::Rgb([10, 20, 30]));
        rgb.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        let out = image::load_from_memory(&transform(&png(&rgb).unwrap(), "crop_square", Some(&whole)).unwrap()).unwrap();
        assert!(!out.color().has_alpha(), "an opaque picture pads opaque");
        let out = out.to_rgb8();
        assert_eq!(out.dimensions(), (300, 300));
        assert_eq!((out.get_pixel(150, 10).0, out.get_pixel(150, 290).0), ([255, 255, 255], [255, 255, 255]), "padding is white");
        assert_eq!(out.get_pixel(0, 50).0, [255, 0, 0], "the picture sits 50 px down, unscaled");
        assert_eq!(out.get_pixel(299, 249).0, [10, 20, 30]);

        // a Freisteller with alpha pads transparent
        let rgba = image::RgbaImage::from_pixel(300, 200, image::Rgba([10, 20, 30, 255]));
        let mut buf = std::io::Cursor::new(Vec::new());
        rgba.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        let out = image::load_from_memory(&transform(buf.get_ref(), "crop_square", Some(&whole)).unwrap()).unwrap().to_rgba8();
        assert_eq!((out.get_pixel(150, 10).0[3], out.get_pixel(150, 100).0[3]), (0, 255));

        // limits: at most twice the long side, and the square must still overlap the picture
        assert!(square(300, 200, Some(&[-1000, -1000, 2100, 2100])).is_err(), "over twice the long side");
        assert!(square(300, 200, Some(&[-1000, -1000, 0, 0])).is_err(), "misses the picture");
    }
}
