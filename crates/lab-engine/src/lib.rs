//! The machine-wide image lab engine (ADR 0066): wire types, codes, the async client and the picture helpers
//! the app frontends use. The daemon itself is the `tower-labd` binary of this crate.

#[cfg(feature = "client")]
pub mod client;
pub mod codes;
pub mod wire;

/// Flatten RGBA onto white: fully transparent pixels snap to white, partial-alpha edges blend.
pub fn flatten_white(img: image::RgbaImage) -> image::RgbImage {
    let (w, h) = img.dimensions();
    image::RgbImage::from_vec(
        w,
        h,
        img.into_raw()
            .as_chunks::<4>().0.iter()
            .flat_map(|p| {
                if p[3] == 0 {
                    return [255u8, 255, 255];
                }
                let a = p[3] as u32;
                [0, 1, 2].map(|c| ((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8)
            })
            .collect(),
    )
    .expect("pixel count")
}

#[cfg(test)]
mod tests {
    #[test]
    fn flatten_snaps_transparent_to_white() {
        let img = image::RgbaImage::from_vec(2, 1, vec![0, 0, 0, 0, 0, 0, 0, 255]).unwrap();
        assert_eq!(super::flatten_white(img).into_raw(), vec![255, 255, 255, 0, 0, 0]);
    }
}
