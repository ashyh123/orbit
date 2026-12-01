//! Zero-copy off-screen rendering (OSR) screenshot capture from an `IOSurface`.
//!
//! `Webview::capture_osr_frame` retains the current frame's kernel-backed
//! `IOSurface` in O(1) on the main thread and hands back a `Send + 'static`
//! [`OsrFrameHandle`]. All CPU readback, BGRA-to-RGB conversion, optional
//! CSS-pixel downscaling, and JPEG/PNG encoding then happen off the main thread
//! in [`OsrFrameHandle::encode`].

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
use image::{
    codecs::{jpeg::JpegEncoder, png::PngEncoder},
    ExtendedColorType, ImageEncoder as _,
};

use crate::CapturedImage;

#[allow(deprecated)]
use io_surface::{
    IOSurface, IOSurfaceGetBaseAddress, IOSurfaceGetBytesPerRow, IOSurfaceGetHeight,
    IOSurfaceGetWidth, IOSurfaceLock, IOSurfaceLockOptions, IOSurfaceRef, IOSurfaceUnlock,
};

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    #[allow(deprecated)]
    fn CVPixelBufferGetIOSurface(pixel_buffer: CVPixelBufferRef) -> IOSurfaceRef;
}

/// A retained handle to an off-screen frame's `IOSurface`, safe to move to a
/// background thread for readback and image encoding.
pub struct OsrFrameHandle {
    #[allow(deprecated)]
    surface: IOSurface,
    scale_factor: f32,
}

// SAFETY: `IOSurface` is a kernel-backed CoreFoundation object. Retaining and
// releasing it (`CFRetain` / `CFRelease`) and locking it read-only
// (`IOSurfaceLock` / `IOSurfaceUnlock` with `kIOSurfaceLockReadOnly`) are
// thread-safe across threads.
unsafe impl Send for OsrFrameHandle {}

/// RAII guard that unlocks a read-locked `IOSurface` as soon as it is dropped.
struct SurfaceReadGuard {
    #[allow(deprecated)]
    surface: IOSurfaceRef,
}

impl Drop for SurfaceReadGuard {
    fn drop(&mut self) {
        let mut seed: u32 = 0;
        // SAFETY: `self.surface` was successfully locked read-only when this
        // guard was constructed and remains retained by `OsrFrameHandle`.
        #[allow(deprecated)]
        unsafe {
            IOSurfaceUnlock(
                self.surface,
                IOSurfaceLockOptions::kIOSurfaceLockReadOnly,
                &mut seed,
            );
        }
    }
}

impl OsrFrameHandle {
    /// Retains the `IOSurface` backing `pixel_buffer` in O(1). Returns `None`
    /// if the pixel buffer is not IOSurface-backed.
    pub(crate) fn from_pixel_buffer(
        pixel_buffer: &CVPixelBuffer,
        scale_factor: f32,
    ) -> Option<Self> {
        // SAFETY: `pixel_buffer` is a valid retained `CVPixelBuffer`.
        // `CVPixelBufferGetIOSurface` follows the Get rule (returns a borrowed
        // nullable reference), so `wrap_under_get_rule` retains it.
        #[allow(deprecated)]
        let surface = unsafe {
            let raw = CVPixelBufferGetIOSurface(pixel_buffer.as_concrete_TypeRef());
            if raw.is_null() {
                return None;
            }
            IOSurface::wrap_under_get_rule(raw)
        };
        Some(Self {
            surface,
            scale_factor,
        })
    }

    /// Locks the `IOSurface` read-only, converts BGRA pixels to RGB (optionally
    /// downscaling to CSS logical pixels), immediately unlocks the surface, and
    /// encodes the result as JPEG or PNG.
    pub fn encode(
        self,
        scale_css: bool,
        format_jpeg: bool,
        quality: u8,
    ) -> Result<CapturedImage, String> {
        let (rgb, out_w, out_h) = {
            #[allow(deprecated)]
            let surf_ref = self.surface.as_concrete_TypeRef();
            let mut seed: u32 = 0;
            // SAFETY: `surf_ref` is retained by `self.surface`. Locking
            // read-only synchronizes any pending GPU blit before CPU readback.
            #[allow(deprecated)]
            let status = unsafe {
                IOSurfaceLock(
                    surf_ref,
                    IOSurfaceLockOptions::kIOSurfaceLockReadOnly,
                    &mut seed,
                )
            };
            if status != 0 {
                return Err(format!("IOSurfaceLock failed with status {status}"));
            }
            let _guard = SurfaceReadGuard { surface: surf_ref };

            // SAFETY: The surface is locked read-only for the duration of this block.
            #[allow(deprecated)]
            let (width, height, bytes_per_row, base) = unsafe {
                (
                    IOSurfaceGetWidth(surf_ref),
                    IOSurfaceGetHeight(surf_ref),
                    IOSurfaceGetBytesPerRow(surf_ref),
                    IOSurfaceGetBaseAddress(surf_ref) as *const u8,
                )
            };

            if width == 0 || height == 0 || base.is_null() {
                return Err("IOSurface has empty dimensions or null base address".into());
            }
            if bytes_per_row < width.saturating_mul(4) {
                return Err(format!(
                    "IOSurface bytes_per_row ({bytes_per_row}) is smaller than row width ({})",
                    width * 4
                ));
            }

            let byte_len = height
                .checked_mul(bytes_per_row)
                .ok_or_else(|| "IOSurface byte size overflow".to_string())?;
            // SAFETY: `base` points to `height * bytes_per_row` readable bytes
            // while the surface is locked read-only.
            let bgra = unsafe { std::slice::from_raw_parts(base, byte_len) };

            bgra_to_rgb(
                bgra,
                width,
                height,
                bytes_per_row,
                scale_css,
                self.scale_factor,
            )?
        };
        // `_guard` has been dropped and `IOSurface` is now unlocked before encoding.

        encode_rgb(&rgb, out_w, out_h, format_jpeg, quality)
    }
}

/// Converts a strided BGRA8888 buffer into packed RGB888, optionally
/// downscaling to CSS logical pixels when `scale_css && scale_factor > 1.05`.
pub(crate) fn bgra_to_rgb(
    bgra: &[u8],
    width: usize,
    height: usize,
    bytes_per_row: usize,
    scale_css: bool,
    scale_factor: f32,
) -> Result<(Vec<u8>, u32, u32), String> {
    if width == 0 || height == 0 {
        return Err("empty frame dimensions".into());
    }
    if bytes_per_row < width * 4 || bgra.len() < height * bytes_per_row {
        return Err("BGRA buffer smaller than declared dimensions and stride".into());
    }

    if scale_css && scale_factor > 1.05 {
        let out_w = ((width as f32) / scale_factor).round().max(1.0) as usize;
        let out_h = ((height as f32) / scale_factor).round().max(1.0) as usize;

        // Fast 2x2 box average when Retina scale factor is ~2.0.
        if (scale_factor - 2.0).abs() <= 0.05 && out_w * 2 <= width && out_h * 2 <= height {
            let mut rgb = Vec::with_capacity(out_w * out_h * 3);
            for y in 0..out_h {
                let row0 = &bgra[(y * 2) * bytes_per_row..];
                let row1 = &bgra[(y * 2 + 1) * bytes_per_row..];
                for x in 0..out_w {
                    let i0 = x * 8;
                    let i1 = i0 + 4;
                    let b =
                        (row0[i0] as u16 + row0[i1] as u16 + row1[i0] as u16 + row1[i1] as u16 + 2)
                            >> 2;
                    let g = (row0[i0 + 1] as u16
                        + row0[i1 + 1] as u16
                        + row1[i0 + 1] as u16
                        + row1[i1 + 1] as u16
                        + 2)
                        >> 2;
                    let r = (row0[i0 + 2] as u16
                        + row0[i1 + 2] as u16
                        + row1[i0 + 2] as u16
                        + row1[i1 + 2] as u16
                        + 2)
                        >> 2;
                    rgb.push(r as u8);
                    rgb.push(g as u8);
                    rgb.push(b as u8);
                }
            }
            return Ok((rgb, out_w as u32, out_h as u32));
        }

        // General bilinear downscale fallback for non-2x scale factors.
        let mut rgb = Vec::with_capacity(out_w * out_h * 3);
        let x_ratio = width as f32 / out_w as f32;
        let y_ratio = height as f32 / out_h as f32;
        let max_x = (width - 1) as f32;
        let max_y = (height - 1) as f32;

        for oy in 0..out_h {
            let sy = ((oy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y);
            let y0 = sy.floor() as usize;
            let y1 = (y0 + 1).min(height - 1);
            let fy = sy - y0 as f32;
            let inv_fy = 1.0 - fy;
            let row0 = &bgra[y0 * bytes_per_row..];
            let row1 = &bgra[y1 * bytes_per_row..];

            for ox in 0..out_w {
                let sx = ((ox as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x);
                let x0 = sx.floor() as usize;
                let x1 = (x0 + 1).min(width - 1);
                let fx = sx - x0 as f32;
                let inv_fx = 1.0 - fx;

                let w00 = inv_fx * inv_fy;
                let w10 = fx * inv_fy;
                let w01 = inv_fx * fy;
                let w11 = fx * fy;

                let i0 = x0 * 4;
                let i1 = x1 * 4;

                let b = row0[i0] as f32 * w00
                    + row0[i1] as f32 * w10
                    + row1[i0] as f32 * w01
                    + row1[i1] as f32 * w11;
                let g = row0[i0 + 1] as f32 * w00
                    + row0[i1 + 1] as f32 * w10
                    + row1[i0 + 1] as f32 * w01
                    + row1[i1 + 1] as f32 * w11;
                let r = row0[i0 + 2] as f32 * w00
                    + row0[i1 + 2] as f32 * w10
                    + row1[i0 + 2] as f32 * w01
                    + row1[i1 + 2] as f32 * w11;

                rgb.push(r.round().clamp(0.0, 255.0) as u8);
                rgb.push(g.round().clamp(0.0, 255.0) as u8);
                rgb.push(b.round().clamp(0.0, 255.0) as u8);
            }
        }
        return Ok((rgb, out_w as u32, out_h as u32));
    }

    // Direct BGRA -> RGB conversion without scaling.
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        let row = &bgra[y * bytes_per_row..y * bytes_per_row + width * 4];
        for px in row.as_chunks::<4>().0 {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
    }
    Ok((rgb, width as u32, height as u32))
}

/// Encodes packed RGB888 bytes into a JPEG or PNG [`CapturedImage`].
pub(crate) fn encode_rgb(
    rgb: &[u8],
    width: u32,
    height: u32,
    format_jpeg: bool,
    quality: u8,
) -> Result<CapturedImage, String> {
    let mut bytes = Vec::new();
    if format_jpeg {
        let q = quality.clamp(1, 100);
        JpegEncoder::new_with_quality(&mut bytes, q)
            .encode(rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|err| format!("JPEG encode failed: {err}"))?;
        Ok(CapturedImage {
            bytes,
            mime: "image/jpeg",
            width,
            height,
        })
    } else {
        PngEncoder::new(&mut bytes)
            .write_image(rgb, width, height, ExtendedColorType::Rgb8)
            .map_err(|err| format!("PNG encode failed: {err}"))?;
        Ok(CapturedImage {
            bytes,
            mime: "image/png",
            width,
            height,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_static<T: Send + 'static>() {}

    #[test]
    fn osr_frame_handle_is_send_static() {
        assert_send_static::<OsrFrameHandle>();
    }

    #[test]
    fn direct_bgra_to_rgb_respects_stride_and_swaps_channels() {
        // 2x2 BGRA image with 4 bytes of padding per row (stride = 12).
        let bgra = vec![
            // Row 0: (R=10,G=20,B=30), (R=40,G=50,B=60), pad
            30, 20, 10, 255, 60, 50, 40, 255, 0, 0, 0, 0,
            // Row 1: (R=70,G=80,B=90), (R=100,G=110,B=120), pad
            90, 80, 70, 255, 120, 110, 100, 255, 0, 0, 0, 0,
        ];
        let (rgb, w, h) = bgra_to_rgb(&bgra, 2, 2, 12, false, 2.0).unwrap();
        assert_eq!((w, h), (2, 2));
        assert_eq!(rgb, vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]);
    }

    #[test]
    fn box_downscale_2x2_averages_four_pixels() {
        // 4x2 BGRA image with stride = 20 (4 bytes padding per row) -> 2x1 RGB at scale 2.0.
        // Left 2x2 block: R = (100+100+200+200)/4 = 150, G = 40, B = 20
        // Right 2x2 block: R = 10, G = 20, B = 30
        let bgra = vec![
            // Row 0
            20, 40, 100, 255, 20, 40, 100, 255, 30, 20, 10, 255, 30, 20, 10, 255, 99, 99, 99, 99,
            // Row 1
            20, 40, 200, 255, 20, 40, 200, 255, 30, 20, 10, 255, 30, 20, 10, 255, 99, 99, 99, 99,
        ];
        let (rgb, w, h) = bgra_to_rgb(&bgra, 4, 2, 20, true, 2.0).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(rgb, vec![150, 40, 20, 10, 20, 30]);
    }

    #[test]
    fn bilinear_downscale_handles_non_2x_scale() {
        // 3x3 uniform BGRA (B=10, G=128, R=240) -> 2x2 at scale 1.5.
        let mut bgra = Vec::new();
        for _ in 0..9 {
            bgra.extend_from_slice(&[10, 128, 240, 255]);
        }
        let (rgb, w, h) = bgra_to_rgb(&bgra, 3, 3, 12, true, 1.5).unwrap();
        assert_eq!((w, h), (2, 2));
        for px in rgb.as_chunks::<3>().0 {
            assert_eq!(px, &[240, 128, 10]);
        }
    }

    #[test]
    fn encode_rgb_produces_valid_jpeg_and_png() {
        let mut bgra = Vec::new();
        for y in 0..8usize {
            for x in 0..8usize {
                bgra.extend_from_slice(&[(x * 30) as u8, (y * 30) as u8, 180, 255]);
            }
        }
        let (rgb, w, h) = bgra_to_rgb(&bgra, 8, 8, 32, true, 2.0).unwrap();
        assert_eq!((w, h), (4, 4));

        let jpeg = encode_rgb(&rgb, w, h, true, 85).unwrap();
        assert_eq!(jpeg.mime, "image/jpeg");
        assert_eq!((jpeg.width, jpeg.height), (4, 4));
        assert!(jpeg.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));
        let decoded_jpeg = image::load_from_memory(&jpeg.bytes).unwrap();
        assert_eq!((decoded_jpeg.width(), decoded_jpeg.height()), (4, 4));

        let png = encode_rgb(&rgb, w, h, false, 0).unwrap();
        assert_eq!(png.mime, "image/png");
        assert_eq!((png.width, png.height), (4, 4));
        assert!(png.bytes.starts_with(&[0x89, b'P', b'N', b'G']));
        let decoded_png = image::load_from_memory(&png.bytes).unwrap();
        assert_eq!((decoded_png.width(), decoded_png.height()), (4, 4));
    }
}
