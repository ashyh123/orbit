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
const THUMB_MAX_W: u32 = 1280;
const THUMB_MAX_H: u32 = 800;
const PREVIEW_ASPECT: f32 = 0.625;
const JPEG_QUALITY: u8 = 78;
const SETTLE_DELAY: Duration = Duration::from_millis(500);
const RECAPTURE_COOLDOWN: Duration = Duration::from_secs(4);
const PREVIEW_OPEN_TIMEOUT: Duration = Duration::from_millis(220);

/// Decodes a captured page screenshot, top-crops it to at most 16:10,
/// downscales (never upscales) to fit within [`THUMB_MAX_W`]×[`THUMB_MAX_H`],
/// encodes a JPEG copy for disk persistence, and returns a GPUI BGRA
/// [`RenderImage`] alongside the JPEG bytes.
pub(super) fn decode_and_prepare_preview(bytes: &[u8]) -> Option<(Arc<RenderImage>, Vec<u8>)> {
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

    let resized = if cropped.width() > THUMB_MAX_W || cropped.height() > THUMB_MAX_H {
        cropped.resize(
            THUMB_MAX_W,
            THUMB_MAX_H,
            image::imageops::FilterType::Triangle,
        )
    } else {
        cropped
    };

    let rgb = resized.to_rgb8();
    let mut jpeg_bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg_bytes, JPEG_QUALITY)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;

    let mut bgra = resized.to_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let render_image = Arc::new(RenderImage::new(vec![image::Frame::new(bgra)]));
    Some((render_image, jpeg_bytes))
}

/// Decodes an already-prepared thumbnail from disk into a GPUI BGRA
/// [`RenderImage`].
pub(super) fn decode_disk_preview(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let img = image::load_from_memory(bytes).ok()?;
    let mut bgra = img.to_rgba8();
    for pixel in bgra.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(bgra)])))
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
    crate::prefs::write_atomic(path, bytes).map_err(|error| error.to_string())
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

fn capture_target_to_preview(
    target_id: &str,
    space_id: u64,
    private: bool,
) -> Option<Arc<RenderImage>> {
    use base64::Engine as _;

    let encoded = gpui_cef::extensions::capture_page(target_id, "jpeg", Some(JPEG_QUALITY)).ok()?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(encoded.as_bytes())
        .ok()?;
    let (img, jpeg_bytes) = decode_and_prepare_preview(&raw)?;
    if !private {
        if let Err(error) = save_preview_bytes(space_id, &jpeg_bytes) {
            log::warn!("failed to save space preview for {space_id}: {error}");
        }
    }
    Some(img)
}

impl BrowserWindow {
    /// Loads persisted Space preview thumbnails from disk on startup.
    pub(super) fn load_saved_space_previews(&mut self, cx: &mut Context<Self>) {
        if self.is_private() {
            return;
        }
        let space_ids: Vec<u64> = self.spaces.iter().map(|s| s.id).collect();
        if space_ids.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    space_ids
                        .into_iter()
                        .filter_map(|id| load_preview_from_disk(id).map(|img| (id, img)))
                        .collect::<Vec<_>>()
                })
                .await;
            if loaded.is_empty() {
                return;
            }
            this.update(cx, |this, cx| {
                for (id, img) in loaded {
                    this.space_previews.entry(id).or_insert(img);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Schedules a debounced capture of the active space once the page settles.
    pub(super) fn schedule_space_preview_capture(&mut self, space_id: u64, cx: &mut Context<Self>) {
        if self.spaces_overview || self.space().id != space_id {
            return;
        }
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.crashed.is_some() {
            return;
        }
        let Some(webview) = tab.webview.as_ref() else {
            return;
        };
        if webview.read(cx).is_loading() {
            return;
        }
        let url = tab.url(cx);
        if self
            .preview_captured_at
            .get(&space_id)
            .is_some_and(|(prev_url, at)| prev_url == &url && at.elapsed() < RECAPTURE_COOLDOWN)
        {
            return;
        }

        self.preview_capture_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE_DELAY).await;
            this.update(cx, |this, cx| {
                if !this.spaces_overview && this.space().id == space_id {
                    this.capture_active_space_preview(space_id, false, cx);
                }
            })
            .ok();
        }));
    }

    /// Captures the active tab's rendered page for `space_id`, updating the
    /// in-memory preview cache and persisting to disk for non-private windows.
    pub(super) fn capture_active_space_preview(
        &mut self,
        space_id: u64,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tab) = self.active_tab() else {
            return;
        };
        if tab.crashed.is_some() {
            return;
        }
        let Some(webview) = tab.webview.clone() else {
            return;
        };
        let url = tab.url(cx);
        if !force
            && self
                .preview_captured_at
                .get(&space_id)
                .is_some_and(|(prev_url, at)| prev_url == &url && at.elapsed() < RECAPTURE_COOLDOWN)
        {
            return;
        }
        let private = self.is_private() || !self.space_should_persist(space_id);

        if let Some(handle) = webview.read(cx).capture_osr_frame() {
            self.preview_captured_at
                .insert(space_id, (url, Instant::now()));
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move {
                        let encoded = handle.encode(true, true, JPEG_QUALITY).ok()?;
                        let (img, jpeg_bytes) = decode_and_prepare_preview(&encoded.bytes)?;
                        if !private {
                            if let Err(error) = save_preview_bytes(space_id, &jpeg_bytes) {
                                log::warn!("failed to save space preview for {space_id}: {error}");
                            }
                        }
                        Some(img)
                    })
                    .await;
                if let Some(img) = captured {
                    this.update(cx, |this, cx| {
                        this.space_previews.insert(space_id, img);
                        cx.notify();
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
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move { capture_target_to_preview(&target_id, space_id, private) })
                    .await;
                if let Some(img) = captured {
                    this.update(cx, |this, cx| {
                        this.space_previews.insert(space_id, img);
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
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
        // Snapshot any background ephemeral Agent Spaces into memory (zero-copy
        // OSR IOSurface, never written to disk) so Spaces Overview shows live
        // previews for them immediately.
        let bg_agent_captures: Vec<(u64, gpui_cef::OsrFrameHandle)> = self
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
                Some((space.id, handle))
            })
            .collect();
        for (agent_sid, handle) in bg_agent_captures {
            cx.spawn(async move |this, cx| {
                let captured = cx
                    .background_executor()
                    .spawn(async move {
                        let encoded = handle.encode(true, true, JPEG_QUALITY).ok()?;
                        let (img, _) = decode_and_prepare_preview(&encoded.bytes)?;
                        Some(img)
                    })
                    .await;
                if let Some(img) = captured {
                    this.update(cx, |this, cx| {
                        this.space_previews.insert(agent_sid, img);
                        cx.notify();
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
                        if !private {
                            if let Err(error) = save_preview_bytes(space_id, &jpeg_bytes) {
                                log::warn!("failed to save space preview for {space_id}: {error}");
                            }
                        }
                        Some(img)
                    })
                    .await;
                if let Some(img) = captured {
                    this.update(cx, |this, cx| {
                        this.space_previews.insert(space_id, img);
                        cx.notify();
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

            let (tx, rx) = futures::channel::oneshot::channel::<Option<Arc<RenderImage>>>();
            let bg_capture = cx.background_executor().spawn(async move {
                let img = capture_target_to_preview(&target_id, space_id, private);
                let _ = tx.send(img.clone());
                img
            });

            cx.spawn_in(window, async move |this, cx| {
                let timer = cx.background_executor().timer(PREVIEW_OPEN_TIMEOUT);
                futures::pin_mut!(rx, timer);
                match futures::future::select(rx, timer).await {
                    futures::future::Either::Left((Ok(Some(img)), _)) => {
                        this.update_in(cx, |this, window, cx| {
                            this.space_previews.insert(space_id, img);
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
                        if let Some(img) = bg_capture.await {
                            this.update_in(cx, |this, _window, cx| {
                                this.space_previews.insert(space_id, img);
                                cx.notify();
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
        self.space_previews.remove(&space_id);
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
        // Sample inside the preserved top half (y = 100 of 800, x = 380 of 1280).
        let idx = (100 * w + 380) * 4;
        let (b, g, r, a) = (bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]);
        assert!((i32::from(b) - 20).abs() <= 4, "expected B≈20, got {b}");
        assert!((i32::from(g) - 100).abs() <= 4, "expected G≈100, got {g}");
        assert!((i32::from(r) - 240).abs() <= 4, "expected R≈240, got {r}");
        assert_eq!(a, 255);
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
