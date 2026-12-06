//! Live webpage preview capture, thumbnail preparation, and disk persistence
//! for Space cards in the Spaces Overview Gallery.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{Context, RenderImage, Window};

use super::BrowserWindow;

const PREVIEW_DIR: &str = "space-previews";
const THUMB_MAX_W: u32 = 640;
const THUMB_MAX_H: u32 = 400;
const PREVIEW_ASPECT: f32 = 0.625;
const JPEG_QUALITY: u8 = 78;
const RECAPTURE_COOLDOWN: Duration = Duration::from_secs(4);
const PREVIEW_OPEN_TIMEOUT: Duration = Duration::from_millis(220);

fn crop_and_resize_preview(bytes: &[u8]) -> Option<image::DynamicImage> {
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    if w == 0 || h == 0 {
        return None;
    }

    let max_h = ((w as f32) * PREVIEW_ASPECT).round().max(1.0) as u32;
    let cropped = if h > max_h {
        img.crop_imm(0, 0, w, max_h)
    } else {
        img
    };

    Some(
        if cropped.width() > THUMB_MAX_W || cropped.height() > THUMB_MAX_H {
            cropped.resize(
                THUMB_MAX_W,
                THUMB_MAX_H,
                image::imageops::FilterType::Triangle,
            )
        } else {
            cropped
        },
    )
}

fn encode_preview_jpeg(img: &image::DynamicImage) -> Option<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut jpeg_bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, JPEG_QUALITY)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(jpeg_bytes)
}

fn image_to_render_image(img: &image::DynamicImage) -> Arc<RenderImage> {
    let mut bgra = img.to_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(bgra)]))
}

/// Decodes a captured page screenshot, top-crops it to at most 16:10,
/// downscales (never upscales) to fit within [`THUMB_MAX_W`]×[`THUMB_MAX_H`],
/// and encodes a JPEG copy without allocating a GPUI [`RenderImage`].
pub(super) fn prepare_preview_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let resized = crop_and_resize_preview(bytes)?;
    encode_preview_jpeg(&resized)
}

/// Decodes a captured page screenshot, top-crops it to at most 16:10,
/// downscales (never upscales) to fit within [`THUMB_MAX_W`]×[`THUMB_MAX_H`],
/// encodes a JPEG copy for disk persistence, and returns a GPUI BGRA
/// [`RenderImage`] alongside the JPEG bytes.
pub(super) fn decode_and_prepare_preview(bytes: &[u8]) -> Option<(Arc<RenderImage>, Vec<u8>)> {
    let resized = crop_and_resize_preview(bytes)?;
    let jpeg_bytes = encode_preview_jpeg(&resized)?;
    let render_image = image_to_render_image(&resized);
    Some((render_image, jpeg_bytes))
}

/// Decodes an already-prepared thumbnail from disk into a GPUI BGRA
/// [`RenderImage`].
pub(super) fn decode_disk_preview(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let img = image::load_from_memory(bytes).ok()?;
    Some(image_to_render_image(&img))
}

fn preview_dir() -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join(PREVIEW_DIR))
}

fn preview_path(space_id: u64) -> Option<PathBuf> {
    Some(preview_dir()?.join(format!("{space_id}.jpg")))
}

/// Returns `(exists, byte_len)` for the persisted preview JPEG of `space_id`.
pub(crate) fn preview_file_info(space_id: u64) -> (bool, u64) {
    let Some(path) = preview_path(space_id) else {
        return (false, 0);
    };
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => (true, meta.len()),
        _ => (false, 0),
    }
}

fn save_preview_bytes_at(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let tmp = path.with_extension("jpg.tmp");
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|error| {
            let _ = std::fs::remove_file(&tmp);
            error.to_string()
        })
}

fn save_preview_bytes(space_id: u64, bytes: &[u8]) -> Result<(), String> {
    let path = preview_path(space_id).ok_or_else(|| "no profile directory".to_string())?;
    save_preview_bytes_at(&path, bytes)
}

fn load_preview_from_path(path: &Path) -> Option<Arc<RenderImage>> {
    let bytes = std::fs::read(path).ok()?;
    decode_disk_preview(&bytes)
}

fn load_preview_from_disk(space_id: u64) -> Option<Arc<RenderImage>> {
    let path = preview_path(space_id)?;
    load_preview_from_path(&path)
}

fn delete_preview_file(space_id: u64) {
    if let Some(path) = preview_path(space_id) {
        let _ = std::fs::remove_file(path);
    }
}

fn capture_target_raw(target_id: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;

    let encoded = gpui_cef::extensions::capture_page(target_id, "jpeg", Some(JPEG_QUALITY)).ok()?;
    base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .ok()
}

fn persist_if_not_private(space_id: u64, private: bool, jpeg_bytes: &[u8]) {
    if !private {
        if let Err(error) = save_preview_bytes(space_id, jpeg_bytes) {
            log::warn!("failed to save space preview for {space_id}: {error}");
        }
    }
}

fn capture_target_to_jpeg(target_id: &str, space_id: u64, private: bool) -> Option<Vec<u8>> {
    let raw = capture_target_raw(target_id)?;
    let jpeg_bytes = prepare_preview_jpeg(&raw)?;
    persist_if_not_private(space_id, private, &jpeg_bytes);
    Some(jpeg_bytes)
}

fn capture_target_to_preview(
    target_id: &str,
    space_id: u64,
    private: bool,
) -> Option<(Arc<RenderImage>, Vec<u8>)> {
    let raw = capture_target_raw(target_id)?;
    let (img, jpeg_bytes) = decode_and_prepare_preview(&raw)?;
    persist_if_not_private(space_id, private, &jpeg_bytes);
    Some((img, jpeg_bytes))
}

impl BrowserWindow {
    /// Stores a decoded Space preview in memory, evicting any replaced
    /// [`RenderImage`] from GPUI's texture atlas.
    pub(super) fn set_space_preview(
        &mut self,
        space_id: u64,
        img: Arc<RenderImage>,
        cx: &mut Context<Self>,
    ) {
        if let Some(old) = self.space_previews.insert(space_id, img) {
            cx.drop_image(old, None);
        }
    }

    /// Drops all decoded Space preview [`RenderImage`]s from memory and GPUI's
    /// texture atlas.
    pub(super) fn clear_space_previews_in_memory(&mut self, cx: &mut Context<Self>) {
        for (_, img) in self.space_previews.drain() {
            cx.drop_image(img, None);
        }
    }

    /// Drops all decoded Space preview [`RenderImage`]s when Spaces Overview
    /// is closed.
    pub(super) fn clear_space_previews_if_not_overview(&mut self, cx: &mut Context<Self>) {
        if !self.spaces_overview {
            self.clear_space_previews_in_memory(cx);
        }
    }

    /// Loads persisted and ephemeral Space preview thumbnails into memory on
    /// demand when Spaces Overview is opening or open.
    pub(super) fn load_saved_space_previews(&mut self, cx: &mut Context<Self>) {
        if !self.spaces_overview && !self.overview_opening {
            return;
        }
        let window_private = self.is_private();
        let mut ephemeral_to_decode: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut disk_to_load: Vec<u64> = Vec::new();
        for space in &self.spaces {
            if self.space_previews.contains_key(&space.id) {
                continue;
            }
            if let Some(jpeg_bytes) = self.ephemeral_space_preview_jpegs.get(&space.id) {
                ephemeral_to_decode.push((space.id, jpeg_bytes.clone()));
            } else if !window_private && space.should_persist() {
                disk_to_load.push(space.id);
            }
        }
        if ephemeral_to_decode.is_empty() && disk_to_load.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let mut results: Vec<(u64, Arc<RenderImage>)> = Vec::new();
                    for (id, bytes) in ephemeral_to_decode {
                        if let Some(img) = decode_disk_preview(&bytes) {
                            results.push((id, img));
                        }
                    }
                    for id in disk_to_load {
                        if let Some(img) = load_preview_from_disk(id) {
                            results.push((id, img));
                        }
                    }
                    results
                })
                .await;
            if loaded.is_empty() {
                return;
            }
            this.update(cx, |this, cx| {
                // Drop decoded images without inserting if Overview closed
                // before background decoding finished.
                if !this.spaces_overview && !this.overview_opening {
                    return;
                }
                for (id, img) in loaded {
                    if !this.space_previews.contains_key(&id) {
                        this.set_space_preview(id, img, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Captures the active tab's rendered page for `space_id` as a compressed
    /// JPEG (persisted to disk for persistent spaces, or stored in
    /// `ephemeral_space_preview_jpegs` for ephemeral spaces). Decodes into
    /// `space_previews` only when Spaces Overview is open or opening.
    ///
    /// Returns the synchronous time spent on the UI thread in milliseconds.
    pub(super) fn capture_active_space_preview(
        &mut self,
        space_id: u64,
        force: bool,
        cx: &mut Context<Self>,
    ) -> f64 {
        let Some(tab) = self.active_tab() else {
            return 0.0;
        };
        if tab.crashed.is_some() {
            return 0.0;
        }
        let Some(webview) = tab.webview.clone() else {
            return 0.0;
        };
        let url = tab.url(cx);
        if !force
            && self
                .preview_captured_at
                .get(&space_id)
                .is_some_and(|(prev_url, at)| prev_url == &url && at.elapsed() < RECAPTURE_COOLDOWN)
        {
            return 0.0;
        }
        let start = Instant::now();
        let span = gpui_cef::perf::SignpostSpan::begin("space_preview");
        let private = self.is_private() || !self.space_should_persist(space_id);
        let osr_captured;

        if let Some(handle) = webview.read(cx).capture_osr_frame() {
            osr_captured = true;
            self.preview_captured_at
                .insert(space_id, (url, Instant::now()));
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move {
                        let encoded = handle.encode(true, true, JPEG_QUALITY).ok()?;
                        let jpeg_bytes = prepare_preview_jpeg(&encoded.bytes)?;
                        persist_if_not_private(space_id, private, &jpeg_bytes);
                        Some(jpeg_bytes)
                    })
                    .await;
                if let Some(jpeg_bytes) = captured {
                    this.update(cx, |this, cx| {
                        if private {
                            this.ephemeral_space_preview_jpegs
                                .insert(space_id, jpeg_bytes.clone());
                        }
                        if this.spaces_overview || this.overview_opening {
                            if let Some(img) = decode_disk_preview(&jpeg_bytes) {
                                this.set_space_preview(space_id, img, cx);
                                cx.notify();
                            }
                        }
                    })
                    .ok();
                }
            })
            .detach();
        } else {
            osr_captured = false;
            if let Some(target_id) = webview.read(cx).target_id() {
                self.preview_captured_at
                    .insert(space_id, (url, Instant::now()));
                cx.spawn(async move |this, cx| {
                    let captured = cx
                        .background_executor()
                        .spawn(async move { capture_target_to_jpeg(&target_id, space_id, private) })
                        .await;
                    if let Some(jpeg_bytes) = captured {
                        this.update(cx, |this, cx| {
                            if private {
                                this.ephemeral_space_preview_jpegs
                                    .insert(space_id, jpeg_bytes.clone());
                            }
                            if this.spaces_overview || this.overview_opening {
                                if let Some(img) = decode_disk_preview(&jpeg_bytes) {
                                    this.set_space_preview(space_id, img, cx);
                                    cx.notify();
                                }
                            }
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }

        let sync_ms = start.elapsed().as_secs_f64() * 1000.0;
        span.finish(&format!("osr={osr_captured} sync={sync_ms:.1}ms"));
        if gpui_cef::perf::jsonl_enabled() {
            gpui_cef::perf::record_event(
                "space_preview",
                serde_json::json!({
                    "space_id": space_id,
                    "osr_captured": osr_captured,
                    "sync_ms": sync_ms,
                }),
            );
        }
        sync_ms
    }

    /// Toggles the Spaces Overview Gallery, capturing a fresh preview of the
    /// active space before hiding the webview (bounded by
    /// [`PREVIEW_OPEN_TIMEOUT`] on windowed CEF so opening stays snappy).
    pub(super) fn open_spaces_overview_with_capture(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.spaces_overview {
            self.close_spaces_overview(window, cx);
            return;
        }
        if self.overview_opening {
            return;
        }
        self.close_hub(cx);
        self.close_extensions_popover(cx);
        // Snapshot any background ephemeral Agent Spaces into memory (zero-copy
        // OSR IOSurface, never written to disk) so Spaces Overview shows live
        // previews for them immediately.
        let bg_agent_captures: Vec<(u64, bool, gpui_cef::OsrFrameHandle)> = self
            .spaces
            .iter()
            .filter(|space| space.is_agent_controlled() && space.id != self.space().id)
            .filter_map(|space| {
                let active_id = space
                    .control
                    .as_ref()
                    .and_then(|c| c.active_tab)
                    .or(space.last_active);
                let tab = active_id
                    .and_then(|id| space.tabs.iter().find(|t| t.id == id))
                    .or_else(|| space.tabs.first())?;
                let handle = tab.webview.as_ref()?.read(cx).capture_osr_frame()?;
                let private = self.is_private() || !space.should_persist();
                Some((space.id, private, handle))
            })
            .collect();
        for (agent_sid, bg_private, handle) in bg_agent_captures {
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move {
                        let encoded = handle.encode(true, true, JPEG_QUALITY).ok()?;
                        let (img, jpeg_bytes) = decode_and_prepare_preview(&encoded.bytes)?;
                        persist_if_not_private(agent_sid, bg_private, &jpeg_bytes);
                        Some((img, jpeg_bytes))
                    })
                    .await;
                if let Some((img, jpeg_bytes)) = captured {
                    this.update(cx, |this, cx| {
                        if bg_private {
                            this.ephemeral_space_preview_jpegs
                                .insert(agent_sid, jpeg_bytes);
                        }
                        if this.spaces_overview || this.overview_opening {
                            this.set_space_preview(agent_sid, img, cx);
                            cx.notify();
                        }
                    })
                    .ok();
                }
            })
            .detach();
        }

        let active = self.active_tab().and_then(|tab| {
            if tab.crashed.is_some() {
                return None;
            }
            let webview = tab.webview.clone()?;
            Some((tab.url(cx), webview))
        });
        let Some((url, webview)) = active else {
            self.enter_spaces_overview_now(window, cx);
            return;
        };

        let space_id = self.space().id;
        let private = self.is_private() || !self.space_should_persist(space_id);

        if let Some(handle) = webview.read(cx).capture_osr_frame() {
            self.preview_captured_at
                .insert(space_id, (url, Instant::now()));
            self.enter_spaces_overview_now(window, cx);
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move {
                        let encoded = handle.encode(true, true, JPEG_QUALITY).ok()?;
                        let (img, jpeg_bytes) = decode_and_prepare_preview(&encoded.bytes)?;
                        persist_if_not_private(space_id, private, &jpeg_bytes);
                        Some((img, jpeg_bytes))
                    })
                    .await;
                if let Some((img, jpeg_bytes)) = captured {
                    this.update(cx, |this, cx| {
                        if private {
                            this.ephemeral_space_preview_jpegs
                                .insert(space_id, jpeg_bytes);
                        }
                        if this.spaces_overview || this.overview_opening {
                            this.set_space_preview(space_id, img, cx);
                            cx.notify();
                        }
                    })
                    .ok();
                }
            })
            .detach();
            return;
        }

        if let Some(target_id) = webview.read(cx).target_id() {
            self.preview_captured_at
                .insert(space_id, (url, Instant::now()));
            self.overview_opening = true;

            let (tx, rx) =
                futures::channel::oneshot::channel::<Option<(Arc<RenderImage>, Vec<u8>)>>();
            let bg_capture = cx.background_executor().spawn(async move {
                let captured = capture_target_to_preview(&target_id, space_id, private);
                let _ = tx.send(captured.clone());
                captured
            });

            cx.spawn_in(window, async move |this, cx| {
                let timer = cx.background_executor().timer(PREVIEW_OPEN_TIMEOUT);
                futures::pin_mut!(rx, timer);
                match futures::future::select(rx, timer).await {
                    futures::future::Either::Left((Ok(Some((img, jpeg_bytes))), _)) => {
                        this.update_in(cx, |this, window, cx| {
                            if private {
                                this.ephemeral_space_preview_jpegs
                                    .insert(space_id, jpeg_bytes);
                            }
                            if this.spaces_overview || this.overview_opening {
                                this.set_space_preview(space_id, img, cx);
                            }
                            if this.overview_opening {
                                this.enter_spaces_overview_now(window, cx);
                            } else {
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    futures::future::Either::Left((_, _)) => {
                        this.update_in(cx, |this, window, cx| {
                            if this.overview_opening {
                                this.enter_spaces_overview_now(window, cx);
                            }
                        })
                        .ok();
                    }
                    futures::future::Either::Right((_, _)) => {
                        this.update_in(cx, |this, window, cx| {
                            if this.overview_opening {
                                this.enter_spaces_overview_now(window, cx);
                            }
                        })
                        .ok();
                        if let Some((img, jpeg_bytes)) = bg_capture.await {
                            this.update_in(cx, |this, _window, cx| {
                                if private {
                                    this.ephemeral_space_preview_jpegs
                                        .insert(space_id, jpeg_bytes);
                                }
                                if this.spaces_overview || this.overview_opening {
                                    this.set_space_preview(space_id, img, cx);
                                    cx.notify();
                                }
                            })
                            .ok();
                        }
                    }
                }
            })
            .detach();
            return;
        }

        self.enter_spaces_overview_now(window, cx);
    }

    /// Removes the cached preview and deletes its persisted JPEG file.
    pub(super) fn remove_space_preview(&mut self, space_id: u64, cx: &mut Context<Self>) {
        if let Some(old) = self.space_previews.remove(&space_id) {
            cx.drop_image(old, None);
        }
        self.ephemeral_space_preview_jpegs.remove(&space_id);
        self.preview_captured_at.remove(&space_id);
        if !self.is_private() {
            cx.background_executor()
                .spawn(async move {
                    delete_preview_file(space_id);
                })
                .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn encode_png(img: &image::RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(img.clone())
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
            .expect("encode png");
        bytes
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "orbit-space-preview-{label}-{}-{n}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn tall_png_is_top_cropped_downscaled_swapped_to_bgra_and_encoded_as_jpeg() {
        let img = image::RgbaImage::from_fn(1600, 1200, |_, y| {
            if y < 600 {
                image::Rgba([240, 100, 20, 255])
            } else {
                image::Rgba([10, 20, 200, 255])
            }
        });
        let png = encode_png(&img);

        let (render_img, jpeg_bytes) =
            decode_and_prepare_preview(&png).expect("decode_and_prepare_preview should succeed");

        let size = render_img.size(0);
        assert_eq!(size.width.0, THUMB_MAX_W as i32);
        assert_eq!(size.height.0, THUMB_MAX_H as i32);
        assert!(
            jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
            "expected JPEG magic header"
        );

        let bytes = render_img.as_bytes(0).expect("render image frame bytes");
        let w = size.width.0 as usize;
        // Sample inside the preserved top half (y = 50 of 400, x = 190 of 640).
        let idx = (50 * w + 190) * 4;
        let (b, g, r, a) = (bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]);
        assert!((i32::from(b) - 20).abs() <= 4, "expected B≈20, got {b}");
        assert!((i32::from(g) - 100).abs() <= 4, "expected G≈100, got {g}");
        assert!((i32::from(r) - 240).abs() <= 4, "expected R≈240, got {r}");
        assert_eq!(a, 255);
    }

    #[test]
    fn prepare_preview_jpeg_resizes_to_640x400_without_render_image() {
        let img = image::RgbaImage::from_pixel(1600, 1000, image::Rgba([30, 140, 210, 255]));
        let png = encode_png(&img);

        let jpeg_bytes = prepare_preview_jpeg(&png).expect("prepare_preview_jpeg should succeed");
        assert!(
            jpeg_bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
            "expected JPEG magic header"
        );

        let decoded = decode_disk_preview(&jpeg_bytes).expect("decode_disk_preview should succeed");
        let size = decoded.size(0);
        assert_eq!(size.width.0, 640);
        assert_eq!(size.height.0, 400);
    }

    #[test]
    fn jpeg_only_disk_round_trip_preserves_dimensions_and_color() {
        let dir = TempDir::new("jpeg-only-roundtrip");
        let path = dir.0.join("99.jpg");

        let img = image::RgbaImage::from_pixel(1280, 800, image::Rgba([50, 180, 90, 255]));
        let png = encode_png(&img);
        let jpeg_bytes = prepare_preview_jpeg(&png).expect("prepare jpeg");

        save_preview_bytes_at(&path, &jpeg_bytes).expect("save jpeg");
        let loaded = load_preview_from_path(&path).expect("load jpeg");
        let size = loaded.size(0);
        assert_eq!(size.width.0, 640);
        assert_eq!(size.height.0, 400);
    }

    #[test]
    fn small_image_is_not_upscaled() {
        let img = image::RgbaImage::from_pixel(320, 200, image::Rgba([80, 160, 220, 255]));
        let png = encode_png(&img);

        let (render_img, _jpeg_bytes) =
            decode_and_prepare_preview(&png).expect("decode_and_prepare_preview should succeed");

        let size = render_img.size(0);
        assert_eq!(size.width.0, 320);
        assert_eq!(size.height.0, 200);
    }

    #[test]
    fn disk_round_trip_saves_and_loads_preview() {
        let dir = TempDir::new("roundtrip");
        let path = dir.0.join("nested").join("42.jpg");

        let img = image::RgbaImage::from_pixel(320, 200, image::Rgba([210, 90, 40, 255]));
        let png = encode_png(&img);
        let (_render_img, jpeg_bytes) = decode_and_prepare_preview(&png).expect("prepare preview");

        save_preview_bytes_at(&path, &jpeg_bytes).expect("save preview bytes");
        assert!(path.exists());

        let loaded = load_preview_from_path(&path).expect("load preview from disk");
        let size = loaded.size(0);
        assert_eq!(size.width.0, 320);
        assert_eq!(size.height.0, 200);

        let bytes = loaded.as_bytes(0).expect("loaded frame bytes");
        let idx = (100 * 320 + 160) * 4;
        let (b, g, r, a) = (bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]);
        // JPEG compression is lossy, so allow a small tolerance.
        assert!((i32::from(b) - 40).abs() <= 12, "expected B≈40, got {b}");
        assert!((i32::from(g) - 90).abs() <= 12, "expected G≈90, got {g}");
        assert!((i32::from(r) - 210).abs() <= 12, "expected R≈210, got {r}");
        assert_eq!(a, 255);
    }
}
