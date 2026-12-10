//! Each space can have a profile of its own, so its tabs sign in separately.
//!
//! A profile is a folder beside Chromium's `Default`, opened as a CEF request
//! context. It loads in the background the first time a page needs it, so
//! `activate` waits for it (see [`BrowserWindow::profile_ready_for`]).
//!
//! Each profile has extensions of its own, as Arc's spaces do. What Chromium
//! does, as tried on CEF 156:
//! - `--load-extension` loads every extension into every profile as it opens,
//!   each copy with its own storage. Orbit's own extension in each profile
//!   turns off there what that profile does not have (see
//!   `extensions::Members` and the hub per profile in `extensions.rs`).
//! - `Extensions.loadUnpacked` on the DevTools pipe acts on the main profile
//!   only, from any session. So an extension added to another profile's
//!   space starts there at the next launch, and Orbit offers a restart.
//! - The Web Store page gets `chrome.webstorePrivate` in a profile other than
//!   the main one, which would install behind Orbit's back; a page script
//!   takes it away (`page_scripts/web_store.js`).
//!
//! The space editor still asks the running browser whether extensions reached
//! a profile: it opens a page only Orbit's own extension can serve there.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use gpui::{prelude::*, Context, Window};
use gpui_cef::{Webview, WebviewOptions};

use super::{page_ui, BrowserWindow, Tab};

/// Isolation mode for an agent-controlled space's browser profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentProfileMode {
    /// Fresh in-memory `EphemeralStore` per agent space (default).
    Ephemeral,
    /// Legacy shared `agents-profile` on disk.
    Persistent,
    /// Temporary copy of an existing space's session files, deleted on finish/drop.
    CloneSpace(u64),
}

/// How often to look again at a profile that is still loading.
const PROFILE_POLL: Duration = Duration::from_millis(25);
/// How long a profile gets to load before Orbit says it could not open it.
const PROFILE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the check for extensions gives a page to load.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The profile the Agents space keeps its sign-ins in (see `agent.rs`). Its
/// folder is not `profile-` and a name, as every other profile's is, so no
/// space of the person's can share it, whatever they call their profiles.
pub(super) const AGENTS: &str = "\u{0}agents";
const AGENTS_FOLDER: &str = "agents-profile";
/// Internal prefix for temporary cloned profiles created by `AgentProfileMode::CloneSpace`.
pub(super) const AGENT_CLONE_PREFIX: &str = "\u{0}agent-clone-";

/// Whether `name` is an internal profile (such as `AGENTS` or `CloneSpace`)
/// that must never appear in user profile lists.
pub(super) fn is_internal(name: &str) -> bool {
    name.starts_with('\u{0}')
}

/// Whether `name` is an internal temporary profile created for `CloneSpace`.
pub(super) fn is_agent_clone(name: &str) -> bool {
    name.starts_with(AGENT_CLONE_PREFIX)
}

/// Allocates a unique internal profile name for a cloned agent space.
pub(super) fn new_clone_profile_name(space_id: u64) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    format!("{AGENT_CLONE_PREFIX}{space_id}-{pid}-{seq}")
}

/// How long a retired clone folder is left before it is deleted. CEF closes a
/// tab's browser, and lets go of its profile's files, after the tab is gone,
/// so deleting at once can pull the folder out from under a page still
/// writing to it, and leave half a profile recreated behind.
const CLONE_RETIRE_GRACE: Duration = Duration::from_secs(10);
/// The start of a clone profile's folder name: `agent-clone-{space}-{pid}-{seq}`
/// (see [`new_clone_profile_name`] and [`folder_name`]).
const CLONE_FOLDER_PREFIX: &str = "agent-clone-";

/// Deletes a `CloneSpace` profile folder once CEF has had time to let go of
/// it. A folder left behind, by a quit before the grace ran out or a crash, is
/// swept at the next launch ([`sweep_orphan_clone_folders`]).
pub(super) fn retire_clone_folder(dir: PathBuf) {
    let spawned = std::thread::Builder::new()
        .name("retire-clone-profile".into())
        .spawn(move || {
            std::thread::sleep(CLONE_RETIRE_GRACE);
            remove_clone_folder(&dir);
        });
    if let Err(err) = spawned {
        log::warn!("could not schedule clone profile cleanup: {err}");
    }
}

fn remove_clone_folder(dir: &Path) {
    if let Err(err) = fs::remove_dir_all(dir) {
        if err.kind() != io::ErrorKind::NotFound {
            log::warn!(
                "failed to clean up temp agent profile {}: {err}",
                dir.display()
            );
        }
    }
}

/// The process that made a clone folder, from its name.
fn clone_folder_owner(folder: &str) -> Option<u32> {
    folder
        .strip_prefix(CLONE_FOLDER_PREFIX)?
        .split('-')
        .nth(1)?
        .parse()
        .ok()
}

/// Deletes the clone folders under `root` whose process is gone, and returns
/// how many. One whose owner cannot be read from its name is left alone, as is
/// one of a running Sedna (this one or another), which may still have it open.
fn sweep_clone_folders_in(root: &Path, is_alive: impl Fn(u32) -> bool) -> usize {
    let Ok(entries) = fs::read_dir(root) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(owner) = name.to_str().and_then(clone_folder_owner) else {
            continue;
        };
        if is_alive(owner) || !entry.path().is_dir() {
            continue;
        }
        remove_clone_folder(&entry.path());
        removed += 1;
    }
    removed
}

/// Sweeps the clone folders a Sedna that has gone left behind.
pub(crate) fn sweep_orphan_clone_folders() {
    let Some(root) = crate::prefs::profile_dir() else {
        return;
    };
    let me = std::process::id();
    let removed = sweep_clone_folders_in(&root, |pid| pid == me || process_alive(pid));
    if removed > 0 {
        log::info!("removed {removed} leftover agent clone profile(s)");
    }
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return true;
        };
        // SAFETY: signal 0 sends nothing; it only asks whether the process is
        // there. EPERM means it is, and belongs to someone else.
        unsafe {
            libc::kill(pid, 0) == 0
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
    #[cfg(not(unix))]
    {
        // No check off Unix yet: leave every folder, never delete a live one.
        let _ = pid;
        true
    }
}

/// A profile's folder name, from its name. It goes in a path, and the name may
/// come from another browser's files, so anything but letters and digits goes.
pub(super) fn folder_name(name: &str) -> String {
    if name == AGENTS {
        return AGENTS_FOLDER.to_string();
    }
    if let Some(suffix) = name.strip_prefix(AGENT_CLONE_PREFIX) {
        let slug: String = suffix
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !slug.is_empty() {
            return format!("agent-clone-{slug}");
        }
    }
    let slug: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches('-');
    format!("profile-{}", if slug.is_empty() { "unnamed" } else { slug })
}

/// Essential session files copied by `AgentProfileMode::CloneSpace`.
const CLONE_FILES: &[&str] = &[
    "Cookies",
    "Cookies-journal",
    "Preferences",
    "Network/Cookies",
    "Network/Cookies-journal",
];

/// Essential storage directories copied recursively by `AgentProfileMode::CloneSpace`.
const CLONE_DIRS: &[&str] = &["Local Storage", "Session Storage"];

fn should_skip_clone_entry(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "lock"
            | "singletonlock"
            | "singletonsocket"
            | "singletoncookie"
            | "cache"
            | "code cache"
            | "gpucache"
            | "grshadercache"
            | "shadercache"
            | "service worker"
    ) || lower.ends_with(".lock")
        || lower.ends_with(".tmp")
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> io::Result<usize> {
    fs::create_dir_all(dst)?;
    let mut copied = 0usize;
    let entries = match fs::read_dir(src) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(err) => return Err(err),
    };
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let name_str = file_name.to_string_lossy();
        if should_skip_clone_entry(&name_str) {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&file_name);
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            copied += copy_dir_filtered(&src_path, &dst_path).unwrap_or(0);
        } else if meta.is_file() && fs::copy(&src_path, &dst_path).is_ok() {
            copied += 1;
        }
    }
    Ok(copied)
}

/// Copies essential session files (`Cookies`, `Cookies-journal`, `Local Storage`,
/// `Session Storage`, `Preferences`) from `source_dir` into `dest_dir`, skipping
/// lock files and caches. Handles Chromium's `Default/` subdirectory when cloning
/// the main profile root.
pub(crate) fn copy_profile_session_files(source_dir: &Path, dest_dir: &Path) -> io::Result<usize> {
    fs::create_dir_all(dest_dir)?;
    let effective_src = if source_dir.join("Default").is_dir()
        && !source_dir.join("Cookies").exists()
        && !source_dir.join("Network").join("Cookies").exists()
    {
        source_dir.join("Default")
    } else {
        source_dir.to_path_buf()
    };

    let mut copied = 0usize;
    for rel in CLONE_FILES {
        let src = effective_src.join(rel);
        if src.is_file() {
            let dst = dest_dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::copy(&src, &dst).is_ok() {
                copied += 1;
            }
        }
    }
    for rel in CLONE_DIRS {
        let src = effective_src.join(rel);
        if src.is_dir() {
            let dst = dest_dir.join(rel);
            copied += copy_dir_filtered(&src, &dst).unwrap_or(0);
        }
    }
    Ok(copied)
}

/// Where a profile keeps its data. It has to sit directly in the profile root:
/// see [`WebviewOptions::profile`].
pub fn folder(name: &str) -> Option<PathBuf> {
    Some(crate::prefs::profile_dir()?.join(folder_name(name)))
}

/// Whether two profiles are one. Names that differ only in case or punctuation
/// share a folder, so they are the same profile.
pub fn same(a: Option<&str>, b: Option<&str>) -> bool {
    a.map(folder_name) == b.map(folder_name)
}

/// Canonical key for matching a `SpareAgentTab`'s profile.
/// Main/Default (`None`) maps to `""`; named profiles map to `folder_name(name)`
/// so case/punctuation variants that share a folder also share a spare tab.
pub(super) fn spare_profile_key(profile: Option<&str>) -> String {
    profile.map(folder_name).unwrap_or_default()
}

/// Whether a tab in an agent-controlled space is eligible to claim or pre-warm
/// a `SpareAgentTab` (persistent/Main profile only; never private windows,
/// `Ephemeral`, or `CloneSpace` temporary stores).
pub(super) fn is_spare_tab_eligible(
    is_private_window: bool,
    profile_mode: &AgentProfileMode,
    tab_profile: Option<&str>,
) -> bool {
    !is_private_window
        && *profile_mode == AgentProfileMode::Persistent
        && !tab_profile.is_some_and(is_agent_clone)
}

/// The profile a new tab with this address loads in: its space's, except that
/// Orbit's own pages stay in the main profile, where Orbit listens to them.
/// They are the only pages of an extension under the bridge's folder.
pub fn for_page(url: &str, space: Option<&str>) -> Option<String> {
    if url.starts_with("chrome-extension://") && url.contains("/orbit_bridge/") {
        return None;
    }
    space.map(str::to_string)
}

/// A name for a new profile that no other profile shares a folder with.
fn unused_name(wanted: &str, taken: &[String]) -> String {
    let free = |name: &str| !taken.iter().any(|other| same(Some(name), Some(other)));
    if free(wanted) {
        return wanted.to_string();
    }
    (2..)
        .map(|number| format!("{wanted} {number}"))
        .find(|name| free(name))
        .expect("numbers do not run out")
}

/// What the space dialog adds about a profile whose extensions were looked
/// for: nothing while that is not known, or they are there.
pub(super) fn note(extensions: Option<bool>) -> Option<&'static str> {
    (extensions == Some(false)).then_some(crate::i18n::t(
        "扩展程序无法访问此配置文件，请在“主配置”空间中使用它们。",
        "Extensions don't reach this profile, so use them in a space on Main.",
    ))
}

impl BrowserWindow {
    /// Whether a tab's profile can take a page yet. If it is still loading,
    /// the tab shows once it has.
    pub(super) fn profile_ready_for(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let tab = self.all_tabs().find(|tab| tab.id == id);
        let Some(tab) = tab.filter(|tab| tab.webview.is_none()) else {
            return true;
        };
        if self.agent_ephemeral_store_for_tab(id).is_some() {
            return true;
        }
        // Its extensions start with it.
        self.start_extensions_for(tab.profile.as_deref(), cx);
        let Some(path) = tab.profile.as_deref().and_then(folder) else {
            return true;
        };
        if gpui_cef::profile_ready(&path) {
            return true;
        }
        // Whatever was asked for last is what shows.
        if self.waiting_for_profile.replace(id).is_some() {
            return false;
        }
        cx.spawn_in(window, async move |this, cx| {
            let mut waited = Duration::ZERO;
            loop {
                cx.background_executor().timer(PROFILE_POLL).await;
                waited += PROFILE_POLL;
                let waiting = this.update_in(cx, |this, window, cx| {
                    let Some(id) = this.waiting_for_profile else {
                        return false;
                    };
                    let tab = this.all_tabs().find(|tab| tab.id == id);
                    let path = tab.and_then(|tab| tab.profile.as_deref().and_then(folder));
                    let ready = path.is_none_or(|path| gpui_cef::profile_ready(&path));
                    if !ready && waited < PROFILE_TIMEOUT {
                        return true;
                    }
                    this.waiting_for_profile = None;
                    if ready && this.links.splits.together(this.active, id) {
                        // The other half of a split: it loads as the split
                        // draws, and the keyboard stays where it is.
                        cx.notify();
                    } else if ready {
                        this.activate(id, window, cx);
                    } else {
                        this.show_toast(
                            crate::i18n::t("无法打开该配置文件", "Couldn't open that profile"),
                            cx,
                        );
                    }
                    false
                });
                if !waiting.unwrap_or(false) {
                    return;
                }
            }
        })
        .detach();
        false
    }

    /// Loads a tab out of sight, as `profile_ready_for` would show it: now,
    /// or once its profile has loaded. Nothing comes to the front, then or
    /// later, and a tab waiting to show is left to.
    pub(super) fn load_hidden_when_ready(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.all_tabs().find(|tab| tab.id == id);
        let Some(tab) = tab.filter(|tab| tab.webview.is_none()) else {
            return;
        };
        // Its extensions start with it.
        self.start_extensions_for(tab.profile.as_deref(), cx);
        let path = tab.profile.as_deref().and_then(folder);
        let Some(path) = path.filter(|path| !gpui_cef::profile_ready(path)) else {
            self.load_tab(id, true, window, cx);
            cx.notify();
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut waited = Duration::ZERO;
            while !gpui_cef::profile_ready(&path) {
                if waited >= PROFILE_TIMEOUT {
                    // Left unloaded: it loads when it is picked.
                    return;
                }
                cx.background_executor().timer(PROFILE_POLL).await;
                waited += PROFILE_POLL;
            }
            this.update_in(cx, |this, window, cx| {
                // Still as it was: moved to another profile meanwhile, or
                // put to sleep, it loads when it is picked.
                let tab = this.all_tabs().find(|tab| tab.id == id);
                let same = tab.is_some_and(|tab| {
                    tab.webview.is_none()
                        && tab.resume_url.is_none()
                        && tab.profile.as_deref().and_then(folder).as_ref() == Some(&path)
                });
                if same {
                    this.load_tab(id, true, window, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Loads an OSR agent tab in the background (`hidden: false` so CEF keeps
    /// painting off-screen frames without touching the active space). If its
    /// profile is still initializing, spawns a short poll and loads once ready.
    pub(super) fn load_osr_tab_when_ready(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Entity<Webview>> {
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        if let Some(webview) = &tab.webview {
            return Some(webview.clone());
        }
        if let Some(store) = self.agent_ephemeral_store_for_tab(id) {
            let url = {
                let tab = self.tab_mut(id)?;
                tab.resume_url.take().unwrap_or_else(|| tab.url.clone())
            };
            let options = WebviewOptions {
                hidden: false,
                windowed: false,
                engine: gpui_cef::Engine::Chromium,
                ephemeral: true,
                ephemeral_store: Some(store),
                profile: None,
                context_menu: Some(page_ui::context_menu),
                initial_bounds: Some(self.agent_osr_bounds(window)),
                ..Self::page_options(&url)
            };
            let webview = cx.new(|cx| Webview::new(window, cx, options));
            Self::watch_webview(id, &webview, window, cx);
            if let Some(tab) = self.tab_mut(id) {
                tab.webview = Some(webview.clone());
            }
            cx.notify();
            return Some(webview);
        }
        self.start_extensions_for(tab.profile.as_deref(), cx);
        let path = tab.profile.as_deref().and_then(folder);
        let Some(path) = path.filter(|path| !gpui_cef::profile_ready(path)) else {
            let webview = self.load_tab(id, false, window, cx);
            cx.notify();
            return webview;
        };
        cx.spawn_in(window, async move |this, cx| {
            let mut waited = Duration::ZERO;
            while !gpui_cef::profile_ready(&path) {
                if waited >= PROFILE_TIMEOUT {
                    return;
                }
                cx.background_executor().timer(PROFILE_POLL).await;
                waited += PROFILE_POLL;
            }
            this.update_in(cx, |this, window, cx| {
                let tab = this.all_tabs().find(|tab| tab.id == id);
                let same = tab.is_some_and(|tab| {
                    tab.webview.is_none()
                        && tab.profile.as_deref().and_then(folder).as_ref() == Some(&path)
                });
                if same {
                    this.load_tab(id, false, window, cx);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        None
    }

    /// Puts a tab in a space's profile. Its page cannot come along: it
    /// unloads, to load again in the new profile, from the address it had.
    /// Says whether a page was lost.
    pub(super) fn change_tab_profile(
        &mut self,
        tab: &mut Tab,
        profile: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let profile = for_page(&tab.url(cx), profile.as_deref());
        if same(tab.profile.as_deref(), profile.as_deref()) {
            return false;
        }
        if !tab.pinned {
            tab.url = tab.url(cx);
            tab.title = tab.title(cx);
        } else if tab.webview.is_some() {
            tab.resume_url = Some(tab.url(cx));
        }
        tab.profile = profile;
        let Some(webview) = tab.webview.take() else {
            return false;
        };
        webview.read(cx).set_hidden(true);
        self.floated.remove(&tab.id);
        if self.active == Some(tab.id) {
            self.reload_in_profile = Some(tab.id);
        }
        true
    }

    /// Loads the tab showing again, if a change of profile took its page.
    pub(super) fn reload_moved_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.reload_in_profile.take() else {
            return;
        };
        if self.active != Some(id) {
            return;
        }
        let this = cx.entity();
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| this.activate(id, window, cx));
        });
    }

    /// Every profile in use, main first.
    pub(super) fn known_profiles(&self) -> Vec<Option<String>> {
        let spaces = self.spaces.iter().filter_map(|space| space.profile.clone());
        let favorites = self.spaces.iter().flat_map(|space| &space.favorites);
        let favorites = favorites.filter_map(|tab| tab.profile.clone());
        let mut known: Vec<String> = Vec::new();
        for name in spaces.chain(favorites) {
            if is_internal(&name) {
                continue;
            }
            if !known.iter().any(|other| same(Some(other), Some(&name))) {
                known.push(name);
            }
        }
        known.sort_by_key(|name| name.to_lowercase());
        std::iter::once(None)
            .chain(known.into_iter().map(Some))
            .collect()
    }

    /// Moves the current space to a profile. Its tabs unload, and sign in
    /// there the next time they open.
    pub(super) fn set_space_profile(
        &mut self,
        profile: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if same(self.space().profile.as_deref(), profile.as_deref()) {
            return;
        }
        let mut tabs = std::mem::take(&mut self.spaces[self.current].tabs);
        for tab in &mut tabs {
            self.change_tab_profile(tab, profile.clone(), cx);
        }
        let mut favorites = std::mem::take(&mut self.spaces[self.current].favorites);
        for tab in &mut favorites {
            self.change_tab_profile(tab, profile.clone(), cx);
        }
        let space = &mut self.spaces[self.current];
        space.tabs = tabs;
        space.favorites = favorites;
        space.profile = profile;
        self.save_spaces(cx);
        self.check_extensions_reach(window, cx);
        self.show_toast(
            crate::i18n::t(
                "配置文件已切换，已打开的标签页将在其中重新加载。",
                "Profile changed. Open tabs reload in it.",
            ),
            cx,
        );
    }

    /// A new profile for the current space, named after it.
    pub(super) fn new_space_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let taken: Vec<String> = self.known_profiles().into_iter().flatten().collect();
        let name = unused_name(self.space().name.trim(), &taken);
        self.set_space_profile(Some(name), window, cx);
    }

    /// Finds out whether extensions reached the current space's profile, by
    /// asking it for a page only Orbit's own extension has. See the top of this
    /// file for why it has to be asked.
    pub(super) fn check_extensions_reach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(profile) = self.space().profile.clone() else {
            return;
        };
        let (Some(path), Some(base)) = (folder(&profile), Self::core_page_base()) else {
            return;
        };
        if self.profile_extensions.contains_key(&profile) {
            return;
        }
        self.profile_extensions.insert(profile.clone(), None);
        let url = format!("{base}{}", crate::extensions::PROBE_PATH);
        cx.spawn_in(window, async move |this, cx| {
            let mut waited = Duration::ZERO;
            while !gpui_cef::profile_ready(&path) && waited < PROFILE_TIMEOUT {
                cx.background_executor().timer(PROFILE_POLL).await;
                waited += PROFILE_POLL;
            }
            let probe = this.update_in(cx, |_, window, cx| {
                cx.new(|cx| {
                    Webview::new(
                        window,
                        cx,
                        WebviewOptions {
                            frame_rate: 1,
                            profile: Some(path),
                            ..WebviewOptions::url(url)
                        },
                    )
                })
            });
            let Ok(probe) = probe else { return };
            let mut reached = false;
            let mut waited = Duration::ZERO;
            while !reached && waited < PROBE_TIMEOUT {
                cx.background_executor().timer(PROFILE_POLL).await;
                waited += PROFILE_POLL;
                reached =
                    probe.read_with(cx, |page, _| page.title() == crate::extensions::PROBE_TITLE);
            }
            this.update(cx, |this, cx| {
                this.profile_extensions.insert(profile, Some(reached));
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_cannot_leave_the_root() {
        for hostile in ["../../etc", "..", "a/b", "/etc/passwd", "a\\b", "\0x"] {
            let name = folder_name(hostile);
            assert!(name.starts_with("profile-"), "{name}");
            assert!(!name.contains(['/', '\\', '.', '\0']), "{name}");
        }
        assert_eq!(folder_name(".."), "profile-unnamed");
    }

    #[test]
    fn a_profile_folder_sits_directly_in_the_root() {
        // CEF keeps anything deeper in memory only.
        let name = folder_name("Client Work/Archive");
        assert_eq!(name, "profile-client-work-archive");
        assert_eq!(std::path::Path::new(&name).components().count(), 1);
    }

    #[test]
    fn names_can_be_in_any_language() {
        assert_eq!(folder_name("Företag"), "profile-företag");
    }

    #[test]
    fn names_that_differ_only_in_case_are_one_profile() {
        assert!(same(Some("Work"), Some("WORK")));
        assert!(same(Some("Client work"), Some("client-work")));
        assert!(!same(Some("Work"), Some("Home")));
        assert!(!same(None, Some("Main")));
        assert!(same(None, None));
    }

    #[test]
    fn a_new_profile_takes_a_folder_of_its_own() {
        let taken = ["Work".to_string(), "work 2".to_string()];
        assert_eq!(unused_name("Home", &taken), "Home");
        assert_eq!(unused_name("WORK", &taken), "WORK 3");
    }

    #[test]
    fn only_orbit_s_own_pages_stay_in_the_main_profile() {
        assert_eq!(
            for_page(
                "chrome-extension://abc/orbit_bridge/welcome.html",
                Some("Work")
            ),
            None
        );
        assert_eq!(
            for_page("chrome-extension://abc/popup.html", Some("Work")).as_deref(),
            Some("Work")
        );
        assert_eq!(
            for_page("https://a.example/", Some("Work")).as_deref(),
            Some("Work")
        );
        assert_eq!(for_page("https://a.example/", None), None);
    }

    #[test]
    fn the_editor_never_promises_extensions_it_has_not_seen() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert!(note(None).is_none() && note(Some(true)).is_none());
            assert!(note(Some(false)).is_some_and(|text| text.contains("don't reach")));
        });
    }

    #[test]
    fn clone_profile_folder_sits_directly_in_root_and_is_unique() {
        let a = new_clone_profile_name(42);
        let b = new_clone_profile_name(42);
        assert_ne!(a, b);
        assert!(is_agent_clone(&a));
        assert!(!is_agent_clone("Work"));
        let folder_a = folder_name(&a);
        assert!(folder_a.starts_with("agent-clone-42-"), "{folder_a}");
        assert_eq!(Path::new(&folder_a).components().count(), 1);
    }

    #[test]
    fn sweep_removes_only_clone_folders_of_processes_that_are_gone() {
        let root = std::env::temp_dir().join(format!(
            "orbit-clone-sweep-{}-{}",
            std::process::id(),
            new_clone_profile_name(1).replace('\u{0}', "")
        ));
        let gone = root.join(folder_name(&format!("{AGENT_CLONE_PREFIX}3-111-1")));
        let alive = root.join(folder_name(&format!("{AGENT_CLONE_PREFIX}4-222-1")));
        let unreadable = root.join("agent-clone-junk");
        let user = root.join("profile-work");
        for dir in [&gone, &alive, &unreadable, &user] {
            fs::create_dir_all(dir).unwrap();
        }
        assert_eq!(clone_folder_owner("agent-clone-3-111-1"), Some(111));

        let removed = sweep_clone_folders_in(&root, |pid| pid == 222);

        assert_eq!(removed, 1);
        assert!(!gone.exists());
        assert!(alive.exists() && unreadable.exists() && user.exists());
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn copy_profile_session_files_copies_essentials_and_skips_locks_and_caches() {
        let base = std::env::temp_dir().join(format!(
            "orbit-clone-test-{}-{}",
            std::process::id(),
            new_clone_profile_name(1).replace('\u{0}', "")
        ));
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("Default/Network")).unwrap();
        fs::create_dir_all(src.join("Default/Local Storage/leveldb")).unwrap();
        fs::create_dir_all(src.join("Default/Session Storage")).unwrap();
        fs::create_dir_all(src.join("Default/Cache")).unwrap();

        fs::write(src.join("Default/Cookies"), b"cookie-db").unwrap();
        fs::write(src.join("Default/Cookies-journal"), b"journal").unwrap();
        fs::write(src.join("Default/Network/Cookies"), b"net-cookies").unwrap();
        fs::write(src.join("Default/Preferences"), b"{}").unwrap();
        fs::write(src.join("Default/Local Storage/leveldb/000001.ldb"), b"ls").unwrap();
        fs::write(src.join("Default/Local Storage/leveldb/LOCK"), b"lock").unwrap();
        fs::write(src.join("Default/Session Storage/000001.log"), b"ss").unwrap();
        fs::write(src.join("Default/Cache/big.bin"), b"cache").unwrap();
        fs::write(src.join("Default/SingletonLock"), b"lock").unwrap();

        let count = copy_profile_session_files(&src, &dst).unwrap();
        assert!(count >= 6, "expected >= 6 copied files, got {count}");
        assert_eq!(fs::read(dst.join("Cookies")).unwrap(), b"cookie-db");
        assert_eq!(fs::read(dst.join("Cookies-journal")).unwrap(), b"journal");
        assert_eq!(
            fs::read(dst.join("Network/Cookies")).unwrap(),
            b"net-cookies"
        );
        assert_eq!(fs::read(dst.join("Preferences")).unwrap(), b"{}");
        assert_eq!(
            fs::read(dst.join("Local Storage/leveldb/000001.ldb")).unwrap(),
            b"ls"
        );
        assert_eq!(
            fs::read(dst.join("Session Storage/000001.log")).unwrap(),
            b"ss"
        );
        assert!(!dst.join("Local Storage/leveldb/LOCK").exists());
        assert!(!dst.join("Cache").exists());
        assert!(!dst.join("SingletonLock").exists());

        fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn spare_profile_key_matches_equivalent_profiles_and_distinguishes_main() {
        assert_eq!(spare_profile_key(None), "");
        assert_eq!(spare_profile_key(Some(AGENTS)), "agents-profile");
        assert_eq!(
            spare_profile_key(Some("Client Work")),
            spare_profile_key(Some("client-work"))
        );
        assert_ne!(spare_profile_key(None), spare_profile_key(Some("Work")));
    }

    #[test]
    fn spare_tab_eligibility_excludes_private_ephemeral_and_clone_profiles() {
        assert!(is_spare_tab_eligible(
            false,
            &AgentProfileMode::Persistent,
            None
        ));
        assert!(is_spare_tab_eligible(
            false,
            &AgentProfileMode::Persistent,
            Some("Work")
        ));
        assert!(is_spare_tab_eligible(
            false,
            &AgentProfileMode::Persistent,
            Some(AGENTS)
        ));
        // Private windows never use spare tabs.
        assert!(!is_spare_tab_eligible(
            true,
            &AgentProfileMode::Persistent,
            None
        ));
        // Ephemeral and CloneSpace stores never share or pre-warm spare tabs.
        assert!(!is_spare_tab_eligible(
            false,
            &AgentProfileMode::Ephemeral,
            None
        ));
        assert!(!is_spare_tab_eligible(
            false,
            &AgentProfileMode::CloneSpace(42),
            None
        ));
        let clone_name = new_clone_profile_name(42);
        assert!(!is_spare_tab_eligible(
            false,
            &AgentProfileMode::Persistent,
            Some(&clone_name)
        ));
    }

    #[test]
    fn internal_profiles_include_agents_and_clone_only() {
        let clone_name = new_clone_profile_name(7);
        assert!(is_internal(AGENTS));
        assert!(is_internal(&clone_name));
        assert!(!is_agent_clone(AGENTS));
        assert!(is_agent_clone(&clone_name));
        assert!(!is_internal("Work"));
        assert!(!is_internal("agents"));
        assert!(!same(Some(&clone_name), None));
        assert_eq!(for_page("https://example.com/", None), None);
    }
}
