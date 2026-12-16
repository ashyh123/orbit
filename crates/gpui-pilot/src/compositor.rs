//! Premultiplied RGBA layer compositing and PNG base64 encoding.

use base64::{engine::general_purpose::STANDARD, Engine};
use image::{codecs::png::PngEncoder, ImageEncoder, RgbaImage};

use crate::protocol::PilotError;

/// A captured overlay image positioned relative to the primary window's origin in device pixels.
#[derive(Debug, Clone)]
pub struct CapturedLayer {
    pub image: RgbaImage,
    pub offset_x: i32,
    pub offset_y: i32,
}

/// Composite a premultiplied RGBA overlay onto `base` at `(offset_x, offset_y)`, clipping safely.
pub fn composite(base: &mut RgbaImage, overlay: &CapturedLayer) -> Result<(), PilotError> {
    let (bw, bh) = base.dimensions();
    let (ow, oh) = overlay.image.dimensions();
    if bw == 0 || bh == 0 || ow == 0 || oh == 0 {
        return Err(PilotError::stale_ref(
            "Captured layer has zero dimensions. Observe again.",
        ));
    }

    let bw_i = bw as i64;
    let bh_i = bh as i64;
    let ow_i = ow as i64;
    let oh_i = oh as i64;
    let ox = i64::from(overlay.offset_x);
    let oy = i64::from(overlay.offset_y);

    let start_x = ox.max(0);
    let start_y = oy.max(0);
    let end_x = (ox + ow_i).min(bw_i);
    let end_y = (oy + oh_i).min(bh_i);

    if start_x >= end_x || start_y >= end_y {
        return Ok(());
    }

    for dy in start_y..end_y {
        let sy = (dy - oy) as u32;
        for dx in start_x..end_x {
            let sx = (dx - ox) as u32;
            let src = overlay.image.get_pixel(sx, sy).0;
            let dst = base.get_pixel_mut(dx as u32, dy as u32);
            let inverse = 255 - u16::from(src[3]);
            for (d, s) in dst.0.iter_mut().zip(src.iter()) {
                *d = s.saturating_add(((u16::from(*d) * inverse + 127) / 255) as u8);
            }
        }
    }

    Ok(())
}

/// Composite `overlay` (if present) onto `base` and encode the result as a base64 PNG string.
pub fn encode(mut base: RgbaImage, overlay: Option<CapturedLayer>) -> Result<String, PilotError> {
    if base.width() == 0 || base.height() == 0 {
        return Err(PilotError::stale_ref(
            "Captured base layer has zero dimensions. Observe again.",
        ));
    }
    if let Some(layer) = overlay {
        composite(&mut base, &layer)?;
    }
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(
            &base,
            base.width(),
            base.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(|e| PilotError::failed(e.to_string()))?;
    Ok(STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::code;
    use image::Rgba;

    #[test]
    fn composites_same_size_premultiplied_overlay() {
        let base = RgbaImage::from_pixel(2, 1, Rgba([200, 100, 20, 255]));
        let mut top = RgbaImage::new(2, 1);
        top.put_pixel(1, 0, Rgba([0, 0, 100, 128]));

        let encoded = encode(
            base.clone(),
            Some(CapturedLayer {
                image: top,
                offset_x: 0,
                offset_y: 0,
            }),
        )
        .unwrap();
        let bytes = STANDARD.decode(encoded).unwrap();
        let actual = image::load_from_memory(&bytes).unwrap().to_rgba8();
        assert_eq!(actual.get_pixel(0, 0), base.get_pixel(0, 0));
        assert_eq!(*actual.get_pixel(1, 0), Rgba([100, 50, 110, 255]));
    }

    #[test]
    fn composites_smaller_offset_overlay_and_clips_out_of_bounds() {
        let base = RgbaImage::from_pixel(4, 4, Rgba([10, 20, 30, 255]));
        let top = RgbaImage::from_pixel(3, 3, Rgba([200, 0, 0, 255]));
        let encoded = encode(
            base,
            Some(CapturedLayer {
                image: top.clone(),
                offset_x: 2,
                offset_y: -1,
            }),
        )
        .unwrap();
        let bytes = STANDARD.decode(encoded).unwrap();
        let actual = image::load_from_memory(&bytes).unwrap().to_rgba8();
        // Outside overlay stays base color
        assert_eq!(*actual.get_pixel(1, 0), Rgba([10, 20, 30, 255]));
        assert_eq!(*actual.get_pixel(2, 2), Rgba([10, 20, 30, 255]));
        // Inside clipped overlap (x in 2..4, y in 0..2) takes overlay color
        assert_eq!(*actual.get_pixel(2, 0), Rgba([200, 0, 0, 255]));
        assert_eq!(*actual.get_pixel(3, 1), Rgba([200, 0, 0, 255]));
    }

    #[test]
    fn rejects_zero_sized_base_or_overlay() {
        let base = RgbaImage::from_pixel(2, 2, Rgba([0, 0, 0, 255]));
        assert_eq!(
            encode(
                base,
                Some(CapturedLayer {
                    image: RgbaImage::new(0, 1),
                    offset_x: 0,
                    offset_y: 0,
                }),
            )
            .unwrap_err()
            .code,
            code::STALE_REF
        );
        assert_eq!(
            encode(RgbaImage::new(0, 0), None).unwrap_err().code,
            code::STALE_REF
        );
    }
}
