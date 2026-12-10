//! Zero-copy off-screen rendering (OSR) screenshot capture from an `IOSurface`.
//!
//! `Webview::capture_osr_frame` retains the current frame's kernel-backed
//! `IOSurface` in O(1) on the main thread and hands back a `Send + 'static`
//! [`OsrFrameHandle`]. All CPU readback, BGRA-to-RGB conversion, optional
//! CSS-pixel downscaling, and JPEG/PNG encoding then happen off the main thread
//! in [`OsrFrameHandle::encode`].

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
};

use gpui::RenderImage;
use image::{
    codecs::{
        jpeg::JpegEncoder,
        png::{CompressionType, FilterType, PngEncoder},
    },
    ExtendedColorType, ImageEncoder as _,
};

use crate::CapturedImage;

#[cfg(target_os = "macos")]
mod macos_io {
    use std::{ffi::c_void, ptr};

    pub(super) use core_foundation::{
        base::{kCFAllocatorDefault, CFRelease, CFTypeRef, TCFType},
        data::{CFDataCreateMutable, CFDataGetBytePtr, CFDataGetLength, CFMutableDataRef},
        dictionary::CFDictionary,
        number::CFNumber,
        string::{CFString, CFStringRef},
    };
    pub(super) use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef};
    #[allow(deprecated)]
    pub(super) use io_surface::{
        IOSurface, IOSurfaceGetBaseAddress, IOSurfaceGetBytesPerRow, IOSurfaceGetHeight,
        IOSurfaceGetWidth, IOSurfaceLock, IOSurfaceLockOptions, IOSurfaceRef, IOSurfaceUnlock,
    };

    #[link(name = "CoreVideo", kind = "framework")]
    extern "C" {
        #[allow(deprecated)]
        pub(super) fn CVPixelBufferGetIOSurface(pixel_buffer: CVPixelBufferRef) -> IOSurfaceRef;
    }

    #[link(name = "IOSurface", kind = "framework")]
    extern "C" {
        #[allow(deprecated)]
        pub(super) fn IOSurfaceGetID(buffer: IOSurfaceRef) -> u32;
        #[allow(deprecated)]
        pub(super) fn IOSurfaceGetSeed(buffer: IOSurfaceRef) -> u32;
    }

    type CGColorSpaceRef = *const c_void;
    type CGDataProviderRef = *const c_void;
    type CGImageRef = *const c_void;
    type CGImageDestinationRef = *const c_void;

    const K_CG_BITMAP_BYTE_ORDER_DEFAULT: u32 = 0;
    const K_CG_IMAGE_ALPHA_NONE: u32 = 0;
    const K_CG_RENDERING_INTENT_DEFAULT: u32 = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        fn CGDataProviderCreateWithData(
            info: *mut c_void,
            data: *const c_void,
            size: usize,
            release_data: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize)>,
        ) -> CGDataProviderRef;
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
            provider: CGDataProviderRef,
            decode: *const f64,
            should_interpolate: bool,
            intent: u32,
        ) -> CGImageRef;
    }

    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        static kCGImageDestinationLossyCompressionQuality: CFStringRef;
        fn CGImageDestinationCreateWithData(
            data: CFMutableDataRef,
            type_: CFStringRef,
            count: usize,
            options: *const c_void,
        ) -> CGImageDestinationRef;
        fn CGImageDestinationAddImage(
            dest: CGImageDestinationRef,
            image: CGImageRef,
            properties: *const c_void,
        );
        fn CGImageDestinationFinalize(dest: CGImageDestinationRef) -> bool;
    }

    /// RAII guard that calls `CFRelease` on an owned CoreFoundation object when dropped.
    struct CfOwned(CFTypeRef);

    impl CfOwned {
        /// Wraps a newly created CoreFoundation object pointer, returning `None` if null.
        ///
        /// # Safety
        /// `ptr` must either be null or a valid retained CoreFoundation object owned by the caller.
        unsafe fn from_raw(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() {
                None
            } else {
                Some(Self(ptr))
            }
        }

        fn as_ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfOwned {
        fn drop(&mut self) {
            // SAFETY: `self.0` is a non-null owned CoreFoundation object.
            unsafe {
                CFRelease(self.0);
            }
        }
    }

    /// RAII guard that unlocks a read-locked `IOSurface` as soon as it is dropped.
    pub(super) struct SurfaceReadGuard {
        #[allow(deprecated)]
        pub(super) surface: IOSurfaceRef,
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

    /// Encodes packed RGB888 bytes into a JPEG using Apple's `CoreGraphics` +
    /// `ImageIO` hardware/SIMD encoder, returning `None` if ImageIO cannot encode.
    pub(super) fn encode_jpeg_imageio(
        rgb: &[u8],
        width: u32,
        height: u32,
        quality: u8,
    ) -> Option<Vec<u8>> {
        let expected_len = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(3)?;
        if width == 0 || height == 0 || rgb.len() < expected_len {
            return None;
        }

        // SAFETY: `rgb` remains borrowed and immutable for the entire function scope,
        // outliving `provider` and `cg_image` which are released by `CfOwned` drops.
        unsafe {
            let color_space = CfOwned::from_raw(CGColorSpaceCreateDeviceRGB())?;
            let provider = CfOwned::from_raw(CGDataProviderCreateWithData(
                ptr::null_mut(),
                rgb.as_ptr().cast::<c_void>(),
                expected_len,
                None,
            ))?;
            let cg_image = CfOwned::from_raw(CGImageCreate(
                width as usize,
                height as usize,
                8,
                24,
                width as usize * 3,
                color_space.as_ptr(),
                K_CG_BITMAP_BYTE_ORDER_DEFAULT | K_CG_IMAGE_ALPHA_NONE,
                provider.as_ptr(),
                ptr::null(),
                false,
                K_CG_RENDERING_INTENT_DEFAULT,
            ))?;

            let out_data = CfOwned::from_raw(CFDataCreateMutable(kCFAllocatorDefault, 0).cast())?;
            let jpeg_uti = CFString::new("public.jpeg");
            let dest = CfOwned::from_raw(CGImageDestinationCreateWithData(
                out_data.as_ptr() as CFMutableDataRef,
                jpeg_uti.as_concrete_TypeRef(),
                1,
                ptr::null(),
            ))?;

            let q_f64 = f64::from(quality.clamp(1, 100)) / 100.0;
            let q_num = CFNumber::from(q_f64);
            let quality_key =
                CFString::wrap_under_get_rule(kCGImageDestinationLossyCompressionQuality);
            let props =
                CFDictionary::from_CFType_pairs(&[(quality_key.as_CFType(), q_num.as_CFType())]);

            CGImageDestinationAddImage(
                dest.as_ptr(),
                cg_image.as_ptr(),
                props.as_concrete_TypeRef().cast(),
            );
            if !CGImageDestinationFinalize(dest.as_ptr()) {
                return None;
            }

            let len = CFDataGetLength(out_data.as_ptr() as CFMutableDataRef);
            if len <= 0 {
                return None;
            }
            let ptr = CFDataGetBytePtr(out_data.as_ptr() as CFMutableDataRef);
            if ptr.is_null() {
                return None;
            }
            Some(std::slice::from_raw_parts(ptr, len as usize).to_vec())
        }
    }
}

#[cfg(target_os = "macos")]
use macos_io::*;

type FrameCacheKey = (u32, u32, bool, Option<u32>, bool, u8);
type FrameCache = Mutex<VecDeque<(FrameCacheKey, Arc<CapturedImage>)>>;

fn frame_cache_key(
    surface_id: u32,
    seed: u32,
    scale_css: bool,
    scale_factor: f32,
    format_jpeg: bool,
    quality: u8,
) -> FrameCacheKey {
    (
        surface_id,
        seed,
        scale_css,
        scale_css.then(|| scale_factor.to_bits()),
        format_jpeg,
        quality,
    )
}

const FRAME_CACHE_CAPACITY: usize = 16;

fn frame_cache() -> &'static FrameCache {
    static CACHE: OnceLock<FrameCache> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(VecDeque::with_capacity(FRAME_CACHE_CAPACITY)))
}

fn cache_lookup(key: FrameCacheKey) -> Option<Arc<CapturedImage>> {
    let mut cache = frame_cache().lock().unwrap_or_else(|e| e.into_inner());
    let pos = cache.iter().position(|(k, _)| *k == key)?;
    let entry = cache.remove(pos)?;
    let image = Arc::clone(&entry.1);
    cache.push_back(entry);
    Some(image)
}

fn cache_insert(key: FrameCacheKey, image: Arc<CapturedImage>) {
    let mut cache = frame_cache().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = cache.iter().position(|(k, _)| *k == key) {
        cache.remove(pos);
    }
    while cache.len() >= FRAME_CACHE_CAPACITY {
        cache.pop_front();
    }
    cache.push_back((key, image));
}

enum OsrFrameBacking {
    #[cfg(target_os = "macos")]
    #[allow(deprecated)]
    IoSurface {
        surface: IOSurface,
        /// Retained alongside `surface` (and dropped after it) so
        /// `CVPixelBufferPool` cannot recycle the buffer while a background
        /// thread is reading the `IOSurface`.
        _pixel_buffer: CVPixelBuffer,
    },
    Cpu(Arc<RenderImage>),
}

/// A retained handle to an off-screen frame (`IOSurface` on macOS or CPU
/// `RenderImage` on all platforms), safe to move to a background thread for
/// readback and image encoding.
pub struct OsrFrameHandle {
    backing: OsrFrameBacking,
    scale_factor: f32,
}

// SAFETY: `IOSurface` and `CVPixelBuffer` are CoreFoundation objects whose
// retain/release (`CFRetain` / `CFRelease`) are thread-safe across threads;
// locking `IOSurface` read-only (`IOSurfaceLock` / `IOSurfaceUnlock` with
// `kIOSurfaceLockReadOnly`) is thread-safe, and `_pixel_buffer` is only kept
// alive so `CVPixelBufferPool` does not recycle the buffer during readback.
// `Arc<RenderImage>` is `Send + Sync`.
unsafe impl Send for OsrFrameHandle {}

impl OsrFrameHandle {
    /// Wraps a CPU-backed [`RenderImage`] for off-main-thread encoding.
    pub(crate) fn from_render_image(image: Arc<RenderImage>, scale_factor: f32) -> Self {
        Self {
            backing: OsrFrameBacking::Cpu(image),
            scale_factor,
        }
    }

    /// Retains the `IOSurface` and parent `CVPixelBuffer` in O(1). Returns
    /// `None` if the pixel buffer is not IOSurface-backed.
    #[cfg(target_os = "macos")]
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
            backing: OsrFrameBacking::IoSurface {
                surface,
                _pixel_buffer: pixel_buffer.clone(),
            },
            scale_factor,
        })
    }

    /// Returns the kernel `IOSurfaceID` for this frame's backing surface, or
    /// `0` for CPU-backed frames.
    pub fn surface_id(&self) -> u32 {
        match &self.backing {
            #[cfg(target_os = "macos")]
            OsrFrameBacking::IoSurface { surface, .. } => {
                // SAFETY: `surface` is a valid retained `IOSurface`.
                #[allow(deprecated)]
                unsafe {
                    IOSurfaceGetID(surface.as_concrete_TypeRef())
                }
            }
            OsrFrameBacking::Cpu(_) => 0,
        }
    }

    /// Returns the mutation seed of this frame's backing `IOSurface`, or `0`
    /// for CPU-backed frames.
    pub fn seed(&self) -> u32 {
        match &self.backing {
            #[cfg(target_os = "macos")]
            OsrFrameBacking::IoSurface { surface, .. } => {
                // SAFETY: `surface` is a valid retained `IOSurface`.
                #[allow(deprecated)]
                unsafe {
                    IOSurfaceGetSeed(surface.as_concrete_TypeRef())
                }
            }
            OsrFrameBacking::Cpu(_) => 0,
        }
    }

    /// Clears the global encoded frame cache immediately (e.g. on memory pressure).
    pub fn clear_cache() {
        let mut cache = frame_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.clear();
    }

    /// Returns a cached encoded image when the same `(surface_id, seed)` and
    /// encoding parameters were already captured, avoiding `IOSurfaceLock` and
    /// pixel work; otherwise encodes and caches the result keyed by the seed
    /// observed atomically inside `IOSurfaceLock`.
    pub fn encode_cached(
        self,
        scale_css: bool,
        format_jpeg: bool,
        quality: u8,
    ) -> Result<Arc<CapturedImage>, String> {
        let surface_id = self.surface_id();
        if surface_id != 0 {
            let scale_factor = self.scale_factor;
            let pre_key = frame_cache_key(
                surface_id,
                self.seed(),
                scale_css,
                scale_factor,
                format_jpeg,
                quality,
            );
            if let Some(cached) = cache_lookup(pre_key) {
                return Ok(cached);
            }
            let (encoded, locked_seed) = self.encode_with_seed(scale_css, format_jpeg, quality)?;
            let encoded = Arc::new(encoded);
            let key = frame_cache_key(
                surface_id,
                locked_seed,
                scale_css,
                scale_factor,
                format_jpeg,
                quality,
            );
            cache_insert(key, Arc::clone(&encoded));
            return Ok(encoded);
        }
        Ok(Arc::new(self.encode(scale_css, format_jpeg, quality)?))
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
        self.encode_with_seed(scale_css, format_jpeg, quality)
            .map(|(image, _)| image)
    }

    fn encode_with_seed(
        self,
        scale_css: bool,
        format_jpeg: bool,
        quality: u8,
    ) -> Result<(CapturedImage, u32), String> {
        let ((rgb, out_w, out_h), locked_seed) = match &self.backing {
            #[cfg(target_os = "macos")]
            OsrFrameBacking::IoSurface { surface, .. } => {
                #[allow(deprecated)]
                let surf_ref = surface.as_concrete_TypeRef();
                let mut seed: u32 = 0;
                // SAFETY: `surf_ref` is retained by `surface` and its parent
                // `_pixel_buffer` stays alive in `self.backing` until after
                // `_guard` unlocks. Locking read-only synchronizes any pending
                // GPU blit before CPU readback.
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

                (
                    bgra_to_rgb(
                        bgra,
                        width,
                        height,
                        bytes_per_row,
                        scale_css,
                        self.scale_factor,
                    )?,
                    seed,
                )
            }
            OsrFrameBacking::Cpu(image) => {
                let size = image.size(0);
                let width = usize::try_from(size.width.0)
                    .map_err(|_| "CPU RenderImage has negative width".to_string())?;
                let height = usize::try_from(size.height.0)
                    .map_err(|_| "CPU RenderImage has negative height".to_string())?;
                let bgra = image
                    .as_bytes(0)
                    .ok_or_else(|| "CPU RenderImage has no frame 0 bytes".to_string())?;
                let bytes_per_row = width
                    .checked_mul(4)
                    .ok_or_else(|| "CPU RenderImage row size overflow".to_string())?;
                (
                    bgra_to_rgb(
                        bgra,
                        width,
                        height,
                        bytes_per_row,
                        scale_css,
                        self.scale_factor,
                    )?,
                    0,
                )
            }
        };

        let image = encode_rgb(&rgb, out_w, out_h, format_jpeg, quality)?;
        Ok((image, locked_seed))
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
    }

    // Direct BGRA -> RGB conversion, then bilinear resize if non-2x scaled.
    let mut rgb = vec![0u8; width * height * 3];
    for (y, dst_row) in rgb.chunks_exact_mut(width * 3).enumerate() {
        let row = &bgra[y * bytes_per_row..y * bytes_per_row + width * 4];
        for (px, dst) in row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<3>().0.iter_mut())
        {
            dst[0] = px[2];
            dst[1] = px[1];
            dst[2] = px[0];
        }
    }
    if scale_css && scale_factor > 1.05 {
        let out_w = ((width as f32) / scale_factor).round().max(1.0) as u32;
        let out_h = ((height as f32) / scale_factor).round().max(1.0) as u32;
        let src = image::RgbImage::from_raw(width as u32, height as u32, rgb)
            .ok_or_else(|| "failed to build RGB image for resize".to_string())?;
        let resized =
            image::imageops::resize(&src, out_w, out_h, image::imageops::FilterType::Triangle);
        return Ok((resized.into_raw(), out_w, out_h));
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
    if format_jpeg {
        let q = quality.clamp(1, 100);
        #[cfg(target_os = "macos")]
        let encoded = encode_jpeg_imageio(rgb, width, height, q);
        #[cfg(not(target_os = "macos"))]
        let encoded: Option<Vec<u8>> = None;
        let bytes = match encoded {
            Some(encoded) => encoded,
            None => {
                let mut fallback = Vec::new();
                JpegEncoder::new_with_quality(&mut fallback, q)
                    .encode(rgb, width, height, ExtendedColorType::Rgb8)
                    .map_err(|err| format!("JPEG encode failed: {err}"))?;
                fallback
            }
        };
        Ok(CapturedImage {
            bytes,
            mime: "image/jpeg",
            width,
            height,
        })
    } else {
        let mut bytes = Vec::new();
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Fast, FilterType::Sub)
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

    #[cfg(target_os = "macos")]
    #[test]
    fn imageio_jpeg_header_and_decode_roundtrip_verifies_dimensions_and_pixels() {
        let width = 8u32;
        let height = 6u32;
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..(width * height) {
            // Solid bright green block so lossy JPEG preserves channel dominance cleanly.
            rgb.extend_from_slice(&[20, 220, 40]);
        }

        let jpeg_bytes = encode_jpeg_imageio(&rgb, width, height, 95)
            .expect("ImageIO should encode 8x6 RGB888 JPEG");
        assert!(jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]));

        let decoded = image::load_from_memory(&jpeg_bytes)
            .expect("ImageIO JPEG should decode cleanly")
            .to_rgb8();
        assert_eq!((decoded.width(), decoded.height()), (width, height));
        let px = decoded.get_pixel(4, 3);
        assert!(px[0] < 40, "expected low red, got {}", px[0]);
        assert!(px[1] > 190, "expected high green, got {}", px[1]);
        assert!(px[2] < 60, "expected low blue, got {}", px[2]);
    }

    #[test]
    fn seed_cache_hits_evicts_at_16_and_clears() {
        OsrFrameHandle::clear_cache();

        let make_img = |marker: u8| {
            Arc::new(CapturedImage {
                bytes: vec![marker],
                mime: "image/jpeg",
                width: 1,
                height: 1,
            })
        };

        // Insert 17 distinct keys; entry 1 should be evicted when entry 17 arrives.
        for id in 1..=17u32 {
            cache_insert(
                frame_cache_key(id, 100, true, 2.0, true, 85),
                make_img(id as u8),
            );
        }

        assert!(
            cache_lookup(frame_cache_key(1, 100, true, 2.0, true, 85)).is_none(),
            "oldest entry should have been evicted"
        );
        let hit = cache_lookup(frame_cache_key(17, 100, true, 2.0, true, 85))
            .expect("newest entry should hit");
        assert_eq!(hit.bytes, vec![17]);

        // Different seed must miss.
        assert!(cache_lookup(frame_cache_key(17, 101, true, 2.0, true, 85)).is_none());

        // clear_cache empties everything immediately.
        OsrFrameHandle::clear_cache();
        assert!(cache_lookup(frame_cache_key(17, 100, true, 2.0, true, 85)).is_none());
    }

    #[test]
    fn frame_cache_key_differentiates_scale_factor_only_when_scaling_css() {
        OsrFrameHandle::clear_cache();

        let make_img = |marker: u8, width: u32| {
            Arc::new(CapturedImage {
                bytes: vec![marker],
                mime: "image/jpeg",
                width,
                height: 1,
            })
        };

        let key_2x = frame_cache_key(42, 7, true, 2.0, true, 85);
        let key_1_5x = frame_cache_key(42, 7, true, 1.5, true, 85);
        assert_ne!(key_2x, key_1_5x);

        cache_insert(key_2x, make_img(2, 50));
        cache_insert(key_1_5x, make_img(15, 67));

        assert_eq!(cache_lookup(key_2x).unwrap().bytes, vec![2]);
        assert_eq!(cache_lookup(key_1_5x).unwrap().bytes, vec![15]);

        // When `scale_css` is false, `scale_factor` does not affect output pixels
        // so both scale factors share the same cache key (`None` scale bits).
        let unscaled_2x = frame_cache_key(42, 7, false, 2.0, true, 85);
        let unscaled_1x = frame_cache_key(42, 7, false, 1.0, true, 85);
        assert_eq!(unscaled_2x, unscaled_1x);
        cache_insert(unscaled_2x, make_img(99, 100));
        assert_eq!(cache_lookup(unscaled_1x).unwrap().bytes, vec![99]);

        OsrFrameHandle::clear_cache();
    }

    #[test]
    fn cpu_render_image_encodes_to_jpeg_and_png() {
        let width = 8u32;
        let height = 6u32;
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            // BGRA: B=40, G=220, R=20, A=255
            bgra.extend_from_slice(&[40, 220, 20, 255]);
        }
        let buffer = image::ImageBuffer::from_raw(width, height, bgra).unwrap();
        let render_image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));

        let jpeg_handle = OsrFrameHandle::from_render_image(Arc::clone(&render_image), 2.0);
        assert_eq!(jpeg_handle.surface_id(), 0);
        assert_eq!(jpeg_handle.seed(), 0);
        let jpeg = jpeg_handle.encode(true, true, 90).unwrap();
        assert_eq!(jpeg.mime, "image/jpeg");
        assert_eq!((jpeg.width, jpeg.height), (4, 3));
        assert!(jpeg.bytes.starts_with(&[0xFF, 0xD8, 0xFF]));

        let png_handle = OsrFrameHandle::from_render_image(render_image, 1.0);
        let png = png_handle.encode(false, false, 0).unwrap();
        assert_eq!(png.mime, "image/png");
        assert_eq!((png.width, png.height), (8, 6));
        assert!(png.bytes.starts_with(&[0x89, b'P', b'N', b'G']));
    }
}
