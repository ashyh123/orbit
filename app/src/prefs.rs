//! Small UI preferences that survive a restart, kept as JSON next to the
//! browser profile, and how every JSON file in the profile gets saved.
//!
//! Pure types, parsing, merging, and ID helpers live in
//! [`orbit_core::prefs`] and [`orbit_core::store`]; this module wires them to
//! the active profile directory, background write queue, and GPUI favicon cache.

use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, Weak,
    },
};

use serde_json::{Map, Value};

pub use orbit_core::prefs::{new_space_id, SavedFolder};
pub use orbit_core::store::{
    load_object, save_object, set_aside, version_of, write_atomic, write_versioned,
};
use orbit_core::store::{write_atomic_checked, write_raw_atomic};

pub type SavedPin = orbit_core::prefs::SavedPin<Arc<gpui::RenderImage>>;
pub type SavedSpace = orbit_core::prefs::SavedSpace<Arc<gpui::RenderImage>>;

/// The browser's folder in Application Support, which is also Chromium's
/// profile. See [`crate::brand::profile_dir`].
pub fn profile_dir() -> Option<PathBuf> {
    crate::brand::profile_dir()
}

/// The schema version of `ui-preferences.json` this build writes. See
/// [`write_versioned`] for a file from a newer one.
const VERSION: u64 = 1;

fn path() -> Option<PathBuf> {
    Some(profile_dir()?.join("ui-preferences.json"))
}

/// Makes Chromium's `Default` the main profile again. Run before CEF starts,
/// which reads `Local State` once.
pub fn keep_main_profile_default() {
    let Some(path) = profile_dir().map(|dir| dir.join("Local State")) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut state) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    if !orbit_core::prefs::point_at_default(&mut state) {
        return;
    }
    log::warn!("Chromium had another profile as the main one; it is Default again");
    if let Err(error) = write_atomic_checked(&path, state.to_string().as_bytes(), true) {
        log::error!("could not make Default the main profile: {error}");
    }
}

fn read() -> Map<String, Value> {
    path().map_or_else(Map::new, |path| load_object(&path).into_map())
}

static EDITS: Mutex<()> = Mutex::new(());

fn edit(what: &str, change: impl FnOnce(&mut Map<String, Value>)) {
    let _one_at_a_time = lock(&EDITS);
    let mut prefs = read();
    change(&mut prefs);
    save(prefs, what);
}

fn save(prefs: Map<String, Value>, what: &str) {
    let Some(path) = path() else {
        return;
    };
    if let Err(error) = write_versioned(&path, prefs, VERSION) {
        log::warn!("could not save {what}: {error}");
    }
}

pub fn sidebar_width() -> Option<f32> {
    read()
        .get("sidebar_width")?
        .as_f64()
        .map(|width| width as f32)
}

pub fn set_sidebar_width(width: f32) {
    edit("the sidebar width", |prefs| {
        prefs.insert("sidebar_width".into(), Value::from(width.round() as f64));
    });
}

pub fn extension_panel_width() -> Option<f32> {
    read()
        .get("extension_panel_width")?
        .as_f64()
        .map(|width| width as f32)
}

pub fn set_extension_panel_width(width: f32) {
    edit("the extension panel width", |prefs| {
        prefs.insert(
            "extension_panel_width".into(),
            Value::from(width.round() as f64),
        );
    });
}

/// Whether links from other apps open in a little window rather than a tab.
pub fn little_links() -> bool {
    read()
        .get("little_links")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn set_little_links(little: bool) {
    edit("where links open", |prefs| {
        prefs.insert("little_links".into(), Value::Bool(little));
    });
}

/// Where a pinned site's icon is kept: one PNG per URL.
fn favicon_path(url: &str) -> Option<PathBuf> {
    Some(
        profile_dir()?
            .join("pin-icons")
            .join(orbit_core::prefs::favicon_filename(url)),
    )
}

pub fn read_pins(pins: Option<&Value>) -> Vec<SavedPin> {
    orbit_core::prefs::read_pins_with(pins, crate::extensions::current_address, |saved| {
        favicon_path(saved).and_then(|path| load_favicon(&path))
    })
}

pub fn read_spaces(spaces: &[Value]) -> Vec<SavedSpace> {
    orbit_core::prefs::read_spaces_with(spaces, crate::extensions::current_address, |saved| {
        favicon_path(saved).and_then(|path| load_favicon(&path))
    })
}

pub fn adopt_shared_favorites(spaces: &mut [SavedSpace], favorites: Vec<SavedPin>, current: usize) {
    orbit_core::prefs::adopt_shared_favorites(spaces, favorites, current);
}

/// The saved spaces and favorites, as they are in the file, to take elsewhere.
pub fn portable() -> Value {
    let prefs = read();
    serde_json::json!({
        "spaces": prefs.get("spaces").cloned().unwrap_or_else(|| Value::Array(Vec::new())),
        "favorites": prefs.get("favorites").cloned().unwrap_or_else(|| Value::Array(Vec::new())),
    })
}

/// The saved spaces, and which one was showing.
pub fn spaces() -> (Vec<SavedSpace>, usize) {
    if let Some(pending) = lock(&PENDING_SPACES).as_ref() {
        return (pending.spaces.clone(), pending.current);
    }
    orbit_core::prefs::parse_spaces(&read(), crate::extensions::current_address, |saved| {
        favicon_path(saved).and_then(|path| load_favicon(&path))
    })
}

/// Each space's id and look, and which one was showing: what a window needs
/// before it has anything in it, without reading every pin's icon.
pub fn space_looks() -> (Vec<(u64, orbit_core::theme::SpaceTheme)>, usize) {
    let looks = |spaces: Vec<SavedSpace>| -> Vec<_> {
        spaces
            .into_iter()
            .map(|space| (space.id, space.theme))
            .collect()
    };
    if let Some(pending) = lock(&PENDING_SPACES).as_ref() {
        return (looks(pending.spaces.clone()), pending.current);
    }
    let (spaces, current) =
        orbit_core::prefs::parse_spaces_only(&read(), crate::extensions::current_address, |_| {
            None::<Arc<gpui::RenderImage>>
        });
    (looks(spaces), current)
}

struct PendingSpaces {
    generation: u64,
    spaces: Vec<SavedSpace>,
    current: usize,
}

static PENDING_SPACES: Mutex<Option<PendingSpaces>> = Mutex::new(None);
static SPACES_SAVES: AtomicU64 = AtomicU64::new(0);
static SPACES_WRITTEN: Mutex<u64> = Mutex::new(0);
static FLUSHING_SPACES: Mutex<()> = Mutex::new(());

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn next_spaces_save() -> u64 {
    SPACES_SAVES.fetch_add(1, Ordering::SeqCst) + 1
}

/// Saves the spaces now. Says if it could not, so an import can undo itself.
pub fn set_spaces(spaces: &[SavedSpace], current: usize) -> Result<(), String> {
    let generation = next_spaces_save();
    let mut pending = lock(&PENDING_SPACES);
    if pending
        .as_ref()
        .is_some_and(|pending| pending.generation < generation)
    {
        *pending = None;
    }
    drop(pending);
    write_spaces(generation, spaces, current)
}

/// Saves the spaces in a moment, off the main thread.
pub fn queue_spaces(spaces: Vec<SavedSpace>, current: usize) -> bool {
    let generation = next_spaces_save();
    let mut pending = lock(&PENDING_SPACES);
    let first = pending.is_none();
    *pending = Some(PendingSpaces {
        generation,
        spaces,
        current,
    });
    first
}

/// Writes the spaces [`queue_spaces`] left waiting, if any.
pub fn flush_spaces() {
    let _until_written = lock(&FLUSHING_SPACES);
    let Some(pending) = lock(&PENDING_SPACES).take() else {
        return;
    };
    if let Err(error) = write_spaces(pending.generation, &pending.spaces, pending.current) {
        log::warn!("could not save spaces: {error}");
    }
}

fn write_spaces(generation: u64, spaces: &[SavedSpace], current: usize) -> Result<(), String> {
    let path = path().ok_or("no home folder")?;
    write_spaces_at(&path, generation, spaces, current)
}

fn write_spaces_at(
    path: &Path,
    generation: u64,
    spaces: &[SavedSpace],
    current: usize,
) -> Result<(), String> {
    let mut written = lock(&SPACES_WRITTEN);
    if generation < *written {
        return Ok(());
    }
    *written = generation;
    let pins = spaces
        .iter()
        .flat_map(|space| space.pins.iter().chain(&space.favorites));
    for pin in pins {
        save_pin_icon(pin);
    }
    let _one_at_a_time = lock(&EDITS);
    let mut prefs = load_object(path).into_map();
    let before = prefs.clone();
    orbit_core::prefs::put_spaces(&mut prefs, spaces, current);
    if prefs == before {
        return Ok(());
    }
    write_versioned(path, prefs, VERSION).map_err(|error| error.to_string())
}

static SAVED_ICONS: Mutex<Option<HashMap<PathBuf, Weak<gpui::RenderImage>>>> = Mutex::new(None);

fn icon_is_saved(path: &Path, icon: &Arc<gpui::RenderImage>) -> bool {
    let known = lock(&SAVED_ICONS);
    let saved = known.as_ref().and_then(|known| known.get(path));
    saved.is_some_and(|saved| Weak::ptr_eq(saved, &Arc::downgrade(icon)))
}

fn note_icon_saved(path: PathBuf, icon: &Arc<gpui::RenderImage>) {
    lock(&SAVED_ICONS)
        .get_or_insert_with(HashMap::new)
        .insert(path, Arc::downgrade(icon));
}

fn save_pin_icon(pin: &SavedPin) {
    let (Some(icon), Some(path)) = (&pin.favicon, favicon_path(&pin.url)) else {
        return;
    };
    if icon_is_saved(&path, icon) {
        return;
    }
    match save_favicon(icon, &path) {
        Ok(()) => note_icon_saved(path, icon),
        Err(error) => {
            log::warn!("could not save a pinned site's icon: {error}");
            log::debug!("the icon not saved was for {}", pin.url);
        }
    }
}

/// gpui images are BGRA; PNGs are RGBA.
fn save_favicon(favicon: &gpui::RenderImage, path: &Path) -> Result<(), String> {
    let size = favicon.size(0);
    let mut pixels = favicon.as_bytes(0).ok_or("no image data")?.to_vec();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let image = image::RgbaImage::from_raw(size.width.0 as u32, size.height.0 as u32, pixels)
        .ok_or("image data does not match its size")?;
    let mut png = io::Cursor::new(Vec::new());
    image
        .write_to(&mut png, image::ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    let png = png.into_inner();
    if fs::read(path).is_ok_and(|old| old == png) {
        return Ok(());
    }
    write_raw_atomic(path, &png).map_err(|error| error.to_string())
}

fn load_favicon(path: &Path) -> Option<Arc<gpui::RenderImage>> {
    let mut image = image::open(path).ok()?.to_rgba8();
    for pixel in image.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let icon = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(image)]));
    note_icon_saved(path.to_path_buf(), &icon);
    Some(icon)
}

/// Loads a cached favicon PNG for `url` if one exists.
pub fn load_cached_favicon(url: &str) -> Option<Arc<gpui::RenderImage>> {
    favicon_path(url).and_then(|path| load_favicon(&path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named_space(id: u64, name: &str) -> SavedSpace {
        SavedSpace {
            id,
            name: name.into(),
            icon: String::new(),
            theme: orbit_core::theme::theme_preset(0),
            pins: Vec::new(),
            favorites: Vec::new(),
            folders: Vec::new(),
            pins_collapsed: false,
            profile: None,
        }
    }

    #[test]
    fn an_older_save_of_the_spaces_never_lands_over_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("orbit-prefs-order-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        let (older, newer) = (next_spaces_save(), next_spaces_save());
        write_spaces_at(&path, newer, &[named_space(1, "Newer")], 0).unwrap();
        write_spaces_at(&path, older, &[named_space(1, "Older")], 0).unwrap();
        let (spaces, _) = orbit_core::prefs::parse_spaces(
            &load_object(&path).into_map(),
            |u| u.to_string(),
            |_| None,
        );
        assert_eq!(spaces[0].name, "Newer");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_waiting_save_of_the_spaces_is_replaced_by_the_next() {
        assert!(queue_spaces(vec![named_space(1, "First")], 0));
        assert!(!queue_spaces(vec![named_space(1, "Second")], 0));
        let (spaces, _) = spaces();
        assert_eq!(spaces[0].name, "Second");
        let taken = lock(&PENDING_SPACES).take().unwrap();
        assert_eq!(taken.spaces[0].name, "Second");
    }

    #[test]
    fn an_icon_is_written_only_when_it_is_a_new_one() {
        let dir = std::env::temp_dir().join(format!("orbit-prefs-icons-{}", std::process::id()));
        fs::remove_dir_all(&dir).ok();
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("icon.png");
        let pixels = image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255]));
        let icon = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)]));
        assert!(!icon_is_saved(&path, &icon));
        note_icon_saved(path.clone(), &icon);
        assert!(icon_is_saved(&path, &icon));
        let again = Arc::new(gpui::RenderImage::new(vec![image::Frame::new(
            image::RgbaImage::from_pixel(2, 2, image::Rgba([1, 2, 3, 255])),
        )]));
        assert!(!icon_is_saved(&path, &again));
        save_favicon(&again, &path).unwrap();
        let read = load_favicon(&path).unwrap();
        assert!(icon_is_saved(&path, &read));
        fs::remove_dir_all(&dir).ok();
    }
}
