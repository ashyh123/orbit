//! Moving in from another browser, as Settings › Import, Onboarding, or the
//! CLI asks: reading what was picked, running Login Sessions (Cookies) first
//! so macOS Keychain prompts are handled up front, then applying bookmarks /
//! Arc spaces, history, and extensions.
//!
//! Reading and planning live in `crate::browser_import`. The sidebar is saved
//! in one step and undone in memory if saving fails. Cookies are decrypted
//! locally off the main thread and hot-injected into the target profile's
//! `CefCookieManager` without requiring a restart.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use gpui::{Context, Task};
use serde_json::{json, Value};

use super::{folders::Folder, profile_key, profiles, BrowserWindow, Space, Tab};
use crate::{
    browser_import::{
        self, bookmarks, cookies, history,
        plan::{self, Existing, ExistingFolder, ExistingSpace, FolderRef, Plan},
        safari, Choice, ImportPlacement, Read, SourceBookmarks,
    },
    keychain::{self, KeychainError},
    style::theme_presets,
    Engine,
};

/// How many warnings the UI gets. Arc's sidebar alone can have hundreds.
const MAX_WARNINGS: usize = 40;
const COOKIE_PROFILE_POLL: Duration = Duration::from_millis(25);
const COOKIE_PROFILE_TIMEOUT: Duration = Duration::from_secs(20);

/// What an import added, to take back if it could not be saved.
#[derive(Default)]
struct Added {
    spaces: Vec<u64>,
    tabs: Vec<u64>,
    folders: Vec<(u64, u64)>,
}

/// Whether an import from another browser is under way: see `run_import` and `run_safari_import`.
static IMPORTING: AtomicBool = AtomicBool::new(false);

/// RAII guard for [`IMPORTING`] so the lock is always released when the import
/// task completes, is cancelled/dropped, or unwinds.
struct ImportGuard {
    flag: &'static AtomicBool,
}

impl ImportGuard {
    fn acquire() -> Option<Self> {
        Self::acquire_flag(&IMPORTING)
    }

    fn acquire_flag(flag: &'static AtomicBool) -> Option<Self> {
        (!flag.swap(true, Ordering::SeqCst)).then_some(Self { flag })
    }
}

impl Drop for ImportGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::SeqCst);
    }
}

impl Space {
    fn existing(&self) -> ExistingSpace {
        ExistingSpace {
            id: self.id,
            name: self.name.clone(),
            profile: self.profile.clone(),
            pins: self
                .tabs
                .iter()
                .filter(|tab| tab.pinned)
                .map(|tab| tab.url.clone())
                .collect(),
            folders: self
                .folders
                .iter()
                .map(|folder| ExistingFolder {
                    id: folder.id,
                    parent: folder.parent,
                    name: folder.name.clone(),
                })
                .collect(),
        }
    }
}

/// Structured progress for one step of the import pipeline.
#[derive(Clone, Debug)]
struct StepProgress {
    id: &'static str,
    label: &'static str,
    state: &'static str,
    detail: String,
}

impl StepProgress {
    fn new(id: &'static str, label: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            label,
            state: "pending",
            detail: detail.into(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "label": self.label,
            "state": self.state,
            "detail": self.detail,
        })
    }
}

fn post_steps(target_page: Option<&'static str>, steps: &[StepProgress], cx: &gpui::App) {
    let Some(page) = target_page else {
        return;
    };
    let active_text = steps
        .iter()
        .find(|s| s.state == "running")
        .map(|s| format!("{}: {}", s.label, s.detail))
        .unwrap_or_else(|| crate::i18n::t("正在导入…", "Bringing it over…").to_string());
    let payload: Vec<Value> = steps.iter().map(StepProgress::to_json).collect();
    super::pages::post_import_progress(page, &active_text, payload, cx);
}

fn set_step(steps: &mut [StepProgress], id: &str, state: &'static str, detail: impl Into<String>) {
    if let Some(step) = steps.iter_mut().find(|s| s.id == id) {
        step.state = state;
        step.detail = detail.into();
    }
}

/// What the page or CLI is told when it is done.
#[derive(Default)]
struct Done {
    cookies: usize,
    cookies_skipped: usize,
    bookmarks: usize,
    spaces: usize,
    history: usize,
    extensions: usize,
    created_space_id: Option<u64>,
    warnings: Vec<String>,
}

impl Done {
    fn into_json(mut self) -> Value {
        if self.warnings.len() > MAX_WARNINGS {
            let more = self.warnings.len() - (MAX_WARNINGS - 1);
            self.warnings.truncate(MAX_WARNINGS - 1);
            self.warnings.push(crate::i18n::tf(
                || format!("另有 {more} 项未能导入。"),
                || format!("And {more} more things that stay behind."),
            ));
        }
        json!({
            "cookies": self.cookies,
            "cookiesSkipped": self.cookies_skipped,
            "bookmarks": self.bookmarks,
            "history": self.history,
            "extensions": self.extensions,
            "spaces": self.spaces,
            "createdSpaceId": self.created_space_id,
            "warnings": self.warnings,
        })
    }
}

impl BrowserWindow {
    /// What importing has to keep clear of, with `current` resolved for `placement`.
    fn import_existing(&self, placement: &ImportPlacement) -> Existing {
        let fallback_user_space = if self.spaces[self.current].is_agent_controlled() {
            self.spaces
                .iter()
                .position(|space| !space.is_agent_controlled())
                .unwrap_or(self.current)
        } else {
            self.current
        };
        let current = match placement {
            ImportPlacement::ExistingSpace(id) => self
                .spaces
                .iter()
                .position(|space| space.id == *id && !space.is_agent_controlled())
                .unwrap_or(fallback_user_space),
            ImportPlacement::CurrentSpace | ImportPlacement::NewSpacePerProfile => {
                fallback_user_space
            }
        };
        Existing {
            spaces: self.spaces.iter().map(Space::existing).collect(),
            current,
            favorites: self
                .spaces
                .iter()
                .flat_map(|space| &space.favorites)
                .map(|tab| (tab.url.clone(), tab.profile.clone()))
                .collect(),
        }
    }

    /// Adds a plan to the spaces, in memory, and notes what it added.
    fn apply_import(&mut self, plan: &Plan) -> Added {
        let mut added = Added::default();
        let shown_id = self.spaces.get(self.current).map(|space| space.id);
        let presets = theme_presets();
        for space in &plan.spaces {
            let existing_index = space
                .target
                .and_then(|id| self.spaces.iter().position(|s| s.id == id));
            let index = match existing_index {
                Some(index) => index,
                None => {
                    let theme = presets
                        .iter()
                        .find(|preset| self.spaces.iter().all(|space| space.theme != **preset))
                        .unwrap_or(&presets[self.spaces.len() % presets.len()])
                        .clone();
                    let id = crate::prefs::new_space_id();
                    let mut created = Space::new(id, space.name.clone(), space.icon.clone(), theme);
                    created.profile.clone_from(&space.profile);
                    self.spaces.push(created);
                    added.spaces.push(id);
                    self.spaces.len() - 1
                }
            };
            // `add_tab` and `settle_pins` work on the space showing.
            self.current = index;
            let space_id = self.spaces[index].id;
            let mut ids = Vec::new();
            let folder_id = |folders: &[Folder], ids: &[u64], folder: FolderRef| match folder {
                FolderRef::Existing(id) => folders.iter().any(|f| f.id == id).then_some(id),
                FolderRef::New(at) => ids.get(at).copied(),
            };
            for folder in &space.folders {
                let id = self.next_folder_id();
                let parent = folder
                    .parent
                    .and_then(|parent| folder_id(&self.spaces[index].folders, &ids, parent));
                ids.push(id);
                self.spaces[index].folders.push(Folder {
                    id,
                    parent,
                    name: folder.name.clone(),
                    collapsed: folder.collapsed,
                });
                added.folders.push((space_id, id));
            }
            for pin in &space.pins {
                let id = self.add_tab(pin.url.clone(), pin.title.clone(), "world", true);
                added.tabs.push(id);
                let resolved_folder = pin
                    .folder
                    .and_then(|folder| folder_id(&self.spaces[index].folders, &ids, folder));
                if let Some(tab) = self.tab_mut(id) {
                    tab.folder = resolved_folder;
                }
            }
            self.settle_pins();
        }
        self.current = shown_id
            .and_then(|id| self.spaces.iter().position(|space| space.id == id))
            .unwrap_or_else(|| self.current.min(self.spaces.len().saturating_sub(1)));
        for favorite in &plan.favorites {
            let id = self.next_tab_id();
            let home = self.favorite_home(favorite.profile.as_deref());
            self.spaces[home].favorites.push(Tab {
                profile: favorite.profile.clone(),
                ..Tab::unloaded(id, favorite.url.clone(), favorite.title.clone(), true)
            });
            added.tabs.push(id);
        }
        added
    }

    /// Takes an import back out, to the state it found.
    fn undo_import(&mut self, added: Added) {
        let shown_id = self.spaces.get(self.current).map(|space| space.id);
        self.spaces
            .retain(|space| !added.spaces.contains(&space.id));
        self.current = shown_id
            .and_then(|id| self.spaces.iter().position(|space| space.id == id))
            .unwrap_or_else(|| self.current.min(self.spaces.len().saturating_sub(1)));
        for space in &mut self.spaces {
            space.tabs.retain(|tab| !added.tabs.contains(&tab.id));
            space.favorites.retain(|tab| !added.tabs.contains(&tab.id));
            space
                .folders
                .retain(|folder| !added.folders.contains(&(space.id, folder.id)));
        }
    }

    /// Why this window can't take an import, if it can't. A private window
    /// has none of the saved spaces, and an agent's has only its own, so
    /// saving either one's sidebar would replace the person's spaces with
    /// what little it has.
    pub(crate) fn refuses_import(&self) -> Option<&'static str> {
        if self.is_private() {
            Some(crate::i18n::t(
                "请在普通窗口中导入，而非无痕窗口。",
                "Import from a normal window, not a private one.",
            ))
        } else if self.is_agent() {
            Some(crate::i18n::t(
                "请在您自己的窗口中导入，而非智能体窗口。",
                "Import from one of your own windows, not an agent's.",
            ))
        } else {
            None
        }
    }

    /// Builds a read-only [`Plan`] against the current spaces.
    fn build_plan(&self, read: &Read, placement: &ImportPlacement) -> Result<Plan, String> {
        if let Some(why) = self.refuses_import() {
            return Err(why.to_string());
        }
        let existing = self.import_existing(placement);
        let mut plan = Plan::default();
        plan::plan_sources(
            &read.source_spaces,
            &read.bookmarks,
            placement,
            &existing,
            &mut plan,
        );
        if let Some(sidebar) = &read.arc {
            plan::plan_arc(sidebar, &read.arc_names, &existing, &mut plan);
        }
        Ok(plan)
    }

    /// Applies a previously planned sidebar update and saves it atomically.
    fn commit_plan(
        &mut self,
        plan: &mut Plan,
        done: &mut Done,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(why) = self.refuses_import() {
            return Err(why.to_string());
        }
        let added = self.apply_import(plan);
        if let Err(error) = self.write_spaces(cx) {
            self.undo_import(added);
            log::warn!("could not save the import: {error}");
            return Err(crate::i18n::t(
                "无法保存，因此未做任何更改。",
                "Couldn't save, so nothing changed.",
            )
            .to_string());
        }
        done.created_space_id = added.spaces.first().copied();
        cx.notify();
        done.bookmarks = plan.pins();
        done.spaces = added.spaces.len().max(plan.new_spaces());
        done.warnings.append(&mut plan.warnings);
        Ok(())
    }

    /// Switches this window to `space_id` if it exists (used by "Open Imported Space").
    pub(super) fn switch_to_space_id(
        &mut self,
        space_id: u64,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.spaces.iter().position(|space| space.id == space_id) {
            self.enter_space(index, None, window, cx);
        }
    }

    /// Imports what the user picked (from Settings › Import, Onboarding, or CLI).
    /// Runs Login Sessions (Cookies) FIRST so macOS Keychain prompts are handled
    /// immediately, then applies bookmarks/spaces, history, and extensions.
    pub(crate) fn run_import(
        &mut self,
        choice: Choice,
        target_page: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        if let Some(why) = self.refuses_import() {
            return Task::ready(Err(why.into()));
        }
        let Some(guard) = ImportGuard::acquire() else {
            return Task::ready(Err(crate::i18n::t(
                "已有导入任务正在进行中。",
                "An import is already under way.",
            )
            .into()));
        };
        let task = self.import_chosen(choice, target_page, cx);
        cx.spawn(async move |_, _| {
            let _guard = guard;
            task.await
        })
    }

    fn import_chosen(
        &mut self,
        choice: Choice,
        target_page: Option<&'static str>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        cx.spawn(async move |this, cx| {
            let wants_cookies = choice.cookies;
            let wants_bookmarks = choice.bookmarks;
            let wants_history = choice.history;
            let wants_extensions = choice.extensions;
            let placement = choice.placement.clone();

            // Build initial step checklist (Cookies FIRST).
            let mut steps = Vec::new();
            if wants_cookies {
                steps.push(StepProgress::new(
                    "cookies",
                    crate::i18n::t("登录会话 (Cookie)", "Login Sessions (Cookies)"),
                    crate::i18n::t("准备中…", "Preparing…"),
                ));
            }
            if wants_bookmarks || placement == ImportPlacement::NewSpacePerProfile {
                steps.push(StepProgress::new(
                    "bookmarks",
                    crate::i18n::t("书签与空间", "Bookmarks & Spaces"),
                    crate::i18n::t("排队中", "Queued"),
                ));
            }
            if wants_history {
                steps.push(StepProgress::new(
                    "history",
                    crate::i18n::t("浏览历史", "Browsing History"),
                    crate::i18n::t("排队中", "Queued"),
                ));
            }
            if wants_extensions {
                steps.push(StepProgress::new(
                    "extensions",
                    crate::i18n::t("扩展程序", "Extensions"),
                    crate::i18n::t("排队中", "Queued"),
                ));
            }
            cx.update(|cx| post_steps(target_page, &steps, cx));

            let read = cx
                .background_executor()
                .spawn(async move {
                    let mut sources = browser_import::scan();
                    for (dir, browser_key) in &choice.custom_dirs {
                        let known = browser_key.as_deref().and_then(|key| {
                            browser_import::BROWSERS
                                .iter()
                                .find(|b| b.key.eq_ignore_ascii_case(key))
                                .copied()
                        });
                        sources.extend(browser_import::scan_custom_chromium(dir, known));
                    }
                    browser_import::read_chosen(&sources, &choice)
                })
                .await;

            let mut done = Done {
                warnings: read.warnings.clone(),
                ..Done::default()
            };

            // Compute target profile mapping before executing Step 1 (Cookies) so
            // cookies land in the exact Orbit profile chosen by the user.
            let mut plan = this
                .update(cx, |this, _| this.build_plan(&read, &placement))
                .map_err(|_| crate::i18n::t("窗口已关闭。", "The window closed.").to_string())??;

            let default_profile = this
                .update(cx, |this, _| {
                    let existing = this.import_existing(&placement);
                    existing
                        .spaces
                        .get(existing.current)
                        .and_then(|s| s.profile.clone())
                })
                .map_err(|_| crate::i18n::t("窗口已关闭。", "The window closed.").to_string())?;

            let arc_profiles_map = plan.arc_profiles.clone();
            let source_profiles_map = plan.source_profiles.clone();
            let resolve_profile = |source_id: &str, arc: &Option<browser_import::arc::ArcProfile>| {
                if let Some(arc) = arc {
                    arc_profiles_map
                        .get(arc)
                        .cloned()
                        .unwrap_or_else(|| default_profile.clone())
                } else {
                    source_profiles_map
                        .get(source_id)
                        .cloned()
                        .unwrap_or_else(|| default_profile.clone())
                }
            };

            // -----------------------------------------------------------------
            // Step 1: Login Sessions (Cookies) — FIRST so Keychain prompts happen up front.
            // -----------------------------------------------------------------
            if wants_cookies {
                if read.cookies.is_empty() {
                    set_step(
                        &mut steps,
                        "cookies",
                        "done",
                        crate::i18n::t("所选内容中未找到 Cookie", "No cookies found in selection"),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                } else {
                    set_step(
                        &mut steps,
                        "cookies",
                        "running",
                        crate::i18n::t(
                            "正在等待 macOS 钥匙串访问权限…",
                            "Waiting for macOS Keychain access…",
                        ),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));

                    let cookie_jobs: Vec<(browser_import::CookiesFrom, Option<String>)> = read
                        .cookies
                        .iter()
                        .cloned()
                        .map(|src| {
                            let prof = resolve_profile(&src.source_id, &src.arc);
                            (src, prof)
                        })
                        .collect();

                    // Kick off non-Main profile loading in parallel with decryption.
                    let target_paths: Vec<PathBuf> = cookie_jobs
                        .iter()
                        .filter_map(|(_, prof)| prof.as_deref().and_then(profiles::folder))
                        .collect();
                    if !target_paths.is_empty() {
                        cx.update(|_| {
                            for path in &target_paths {
                                let _ = gpui_cef::profile_ready(path);
                            }
                        });
                    }

                    // Decrypt off the main thread; query Keychain at most once per source browser.
                    let decrypted = cx
                        .background_executor()
                        .spawn(async move {
                            type KeyCache = HashMap<
                                (&'static str, &'static str),
                                Result<Option<[u8; 16]>, String>,
                            >;
                            let mut key_cache: KeyCache = HashMap::new();
                            let mut batches: Vec<(
                                Option<String>,
                                String,
                                Vec<gpui_cef::CookieSpec>,
                            )> = Vec::new();
                            let mut skipped = 0usize;
                            let mut warnings = Vec::new();

                            for (src, target_profile) in cookie_jobs {
                                if src.firefox {
                                    match cookies::read_firefox_cookies(&src.dir) {
                                        Ok(outcome) => {
                                            skipped += outcome.skipped;
                                            if !outcome.cookies.is_empty() {
                                                batches.push((
                                                    target_profile,
                                                    src.label,
                                                    outcome
                                                        .cookies
                                                        .into_iter()
                                                        .map(to_cef_cookie)
                                                        .collect(),
                                                ));
                                            }
                                        }
                                        Err(error) => {
                                            warnings.push(crate::i18n::tf(
                                                || {
                                                    format!(
                                                        "无法读取来自 {} 的 Cookie：{error}",
                                                        src.label
                                                    )
                                                },
                                                || {
                                                    format!(
                                                        "Cookies from {} couldn't be read: {error}",
                                                        src.label
                                                    )
                                                },
                                            ));
                                        }
                                    }
                                    continue;
                                }

                                let Some(item @ (service, account)) = src.keychain else {
                                    continue;
                                };
                                let key_entry = key_cache.entry(item).or_insert_with(|| {
                                    match keychain::read_browser_secret(service, account) {
                                        Ok(Some(secret)) => {
                                            cookies::derive_chromium_key(&secret).map(Some)
                                        }
                                        Ok(None) => Ok(None),
                                        Err(KeychainError::UserDenied) => Err(crate::i18n::tf(
                                            || {
                                                format!(
                                                    "已跳过来自 {} 的 Cookie：macOS 钥匙串访问被拒绝。",
                                                    src.browser_name
                                                )
                                            },
                                            || {
                                                format!(
                                                    "Skipped cookies from {}: macOS Keychain access was denied.",
                                                    src.browser_name
                                                )
                                            },
                                        )),
                                        Err(KeychainError::OsStatus(code)) => Err(crate::i18n::tf(
                                            || {
                                                format!(
                                                    "无法解锁 {} 钥匙串项目（状态码 {code}）。",
                                                    src.browser_name
                                                )
                                            },
                                            || {
                                                format!(
                                                    "Couldn't unlock {} Keychain item (status {code}).",
                                                    src.browser_name
                                                )
                                            },
                                        )),
                                    }
                                });

                                match key_entry {
                                    Ok(Some(key)) => {
                                        match cookies::read_chromium_cookies(&src.dir, key) {
                                            Ok(outcome) => {
                                                skipped += outcome.skipped;
                                                if !outcome.cookies.is_empty() {
                                                    batches.push((
                                                        target_profile,
                                                        src.label,
                                                        outcome
                                                            .cookies
                                                            .into_iter()
                                                            .map(to_cef_cookie)
                                                            .collect(),
                                                    ));
                                                }
                                            }
                                            Err(error) => {
                                                warnings.push(crate::i18n::tf(
                                                    || {
                                                        format!(
                                                            "无法读取来自 {} 的 Cookie：{error}",
                                                            src.label
                                                        )
                                                    },
                                                    || {
                                                        format!(
                                                            "Cookies from {} couldn't be read: {error}",
                                                            src.label
                                                        )
                                                    },
                                                ));
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        warnings.push(crate::i18n::tf(
                                            || {
                                                format!(
                                                    "未找到 {} ({service}) 的钥匙串密钥，已跳过其 Cookie。",
                                                    src.label
                                                )
                                            },
                                            || {
                                                format!(
                                                    "No Keychain key found for {} ({service}), so its cookies were skipped.",
                                                    src.label
                                                )
                                            },
                                        ));
                                    }
                                    Err(msg) => {
                                        if !warnings.contains(msg) {
                                            warnings.push(msg.clone());
                                        }
                                    }
                                }
                            }
                            (batches, skipped, warnings)
                        })
                        .await;

                    let (batches, mut skipped, cookie_warnings) = decrypted;
                    let had_cookie_warnings = !cookie_warnings.is_empty();
                    done.warnings.extend(cookie_warnings);

                    if !batches.is_empty() {
                        set_step(
                            &mut steps,
                            "cookies",
                            "running",
                            crate::i18n::t("正在导入登录会话…", "Injecting login sessions…"),
                        );
                        cx.update(|cx| post_steps(target_page, &steps, cx));

                        // Wait for any target per-space profiles to finish initializing.
                        for path in &target_paths {
                            let mut waited = Duration::ZERO;
                            while waited < COOKIE_PROFILE_TIMEOUT {
                                let ready = cx.update(|_| gpui_cef::profile_ready(path));
                                if ready {
                                    break;
                                }
                                cx.background_executor().timer(COOKIE_PROFILE_POLL).await;
                                waited += COOKIE_PROFILE_POLL;
                            }
                        }

                        // Inject into CEF on the main thread.
                        cx.update(|cx| {
                            let runtime = &cx.global::<Engine>().0;
                            for (target_profile, label, specs) in batches {
                                let path = target_profile.as_deref().and_then(profiles::folder);
                                let total = specs.len();
                                match runtime.set_cookies_for_profile(path.as_deref(), &specs) {
                                    Ok(accepted) => {
                                        done.cookies += accepted;
                                        skipped += total.saturating_sub(accepted);
                                    }
                                    Err(error) => {
                                        skipped += total;
                                        done.warnings.push(crate::i18n::tf(
                                            || format!("无法导入来自 {label} 的 Cookie：{error}"),
                                            || format!("Couldn't inject cookies from {label}: {error}"),
                                        ));
                                    }
                                }
                            }
                        });
                    }

                    done.cookies_skipped = skipped;
                    let detail = if done.cookies > 0 {
                        if skipped > 0 {
                            crate::i18n::tf(
                                || format!("已导入 {} 项（跳过 {skipped} 项）", done.cookies),
                                || format!("{} imported ({skipped} skipped)", done.cookies),
                            )
                        } else {
                            crate::i18n::tf(
                                || format!("已导入 {} 项", done.cookies),
                                || format!("{} imported", done.cookies),
                            )
                        }
                    } else if had_cookie_warnings {
                        crate::i18n::t("已跳过（详见警告）", "Skipped (see warnings)").into()
                    } else {
                        crate::i18n::t("未找到有效 Cookie", "No active cookies found").into()
                    };
                    set_step(
                        &mut steps,
                        "cookies",
                        if had_cookie_warnings && done.cookies == 0 {
                            "warning"
                        } else {
                            "done"
                        },
                        detail,
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                }
            }

            // -----------------------------------------------------------------
            // Step 2: Bookmarks & Spaces (commit planned Spaces + pins)
            // -----------------------------------------------------------------
            if wants_bookmarks || placement == ImportPlacement::NewSpacePerProfile {
                set_step(
                    &mut steps,
                    "bookmarks",
                    "running",
                    crate::i18n::t("正在保存到侧边栏…", "Saving to sidebar…"),
                );
                cx.update(|cx| post_steps(target_page, &steps, cx));

                this.update(cx, |this, cx| this.commit_plan(&mut plan, &mut done, cx))
                    .map_err(|_| crate::i18n::t("窗口已关闭。", "The window closed.").to_string())??;

                let detail = match (done.spaces, done.bookmarks) {
                    (0, 0) => crate::i18n::t("没有需要添加的新内容", "Nothing new to add").into(),
                    (s, 0) => crate::i18n::tf(
                        || format!("已创建 {s} 个空间"),
                        || format!("{s} space(s) created"),
                    ),
                    (0, b) => crate::i18n::tf(
                        || format!("已添加 {b} 个书签"),
                        || format!("{b} bookmarks added"),
                    ),
                    (s, b) => crate::i18n::tf(
                        || format!("已创建 {s} 个空间，已添加 {b} 个书签"),
                        || format!("{s} space(s), {b} bookmarks added"),
                    ),
                };
                set_step(&mut steps, "bookmarks", "done", detail);
                cx.update(|cx| post_steps(target_page, &steps, cx));
            }

            // -----------------------------------------------------------------
            // Step 3: History
            // -----------------------------------------------------------------
            if wants_history {
                let history_sources: Vec<history::Source> = read
                    .history
                    .iter()
                    .map(|from| {
                        let profile = resolve_profile(&from.source_id, &from.arc);
                        history::Source {
                            profile: profile_key(profile.as_deref()),
                            dir: from.dir.clone(),
                            label: from.label.clone(),
                            firefox: from.firefox,
                        }
                    })
                    .collect();
                if history_sources.is_empty() {
                    set_step(
                        &mut steps,
                        "history",
                        "done",
                        crate::i18n::t("未找到浏览历史", "No history found"),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                } else {
                    set_step(
                        &mut steps,
                        "history",
                        "running",
                        crate::i18n::t("正在索引浏览历史…", "Indexing browsing history…"),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                    let outcome = cx
                        .background_executor()
                        .spawn(async move { history::import(&history_sources) })
                        .await;
                    done.history = outcome.visits;
                    let had_fail = !outcome.failed.is_empty();
                    if had_fail {
                        done.warnings.push(crate::i18n::tf(
                            || {
                                format!(
                                    "无法读取来自 {} 的浏览历史。请退出该浏览器后重新导入：不会重复导入。",
                                    outcome.failed.join(", ")
                                )
                            },
                            || {
                                format!(
                                    "The history from {} couldn't be read. Quit it and import again: nothing gets doubled.",
                                    outcome.failed.join(", ")
                                )
                            },
                        ));
                    }
                    set_step(
                        &mut steps,
                        "history",
                        if had_fail && done.history == 0 {
                            "warning"
                        } else {
                            "done"
                        },
                        crate::i18n::tf(
                            || format!("已索引 {} 条访问记录", done.history),
                            || format!("{} visits indexed", done.history),
                        ),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                }
            }

            // -----------------------------------------------------------------
            // Step 4: Extensions
            // -----------------------------------------------------------------
            if wants_extensions {
                if read.extensions.is_empty() {
                    set_step(
                        &mut steps,
                        "extensions",
                        "done",
                        crate::i18n::t("未找到应用商店扩展程序", "No Web Store extensions found"),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                } else {
                    let ids = read.extensions.clone();
                    set_step(
                        &mut steps,
                        "extensions",
                        "running",
                        crate::i18n::tf(
                            || format!("正在安装 {} 个扩展程序…", ids.len()),
                            || format!("Installing {} extension(s)…", ids.len()),
                        ),
                    );
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                    match cx.update(|cx| super::extensions::import_from_store(ids, cx)) {
                        Some(task) => {
                            let (count, failed) = task.await;
                            done.extensions = count;
                            let had_fail = !failed.is_empty();
                            done.warnings.extend(failed);
                            set_step(
                                &mut steps,
                                "extensions",
                                if had_fail && count == 0 {
                                    "warning"
                                } else {
                                    "done"
                                },
                                crate::i18n::tf(
                                    || format!("已安装 {count} 个"),
                                    || format!("{count} installed"),
                                ),
                            );
                        }
                        None => {
                            done.warnings.push(
                                crate::i18n::t(
                                    "暂时无法添加扩展程序，请稍后再试。",
                                    "Extensions couldn't be added yet. Try again in a moment.",
                                )
                                .into(),
                            );
                            set_step(
                                &mut steps,
                                "extensions",
                                "warning",
                                crate::i18n::t("当前不可用", "Unavailable right now"),
                            );
                        }
                    }
                    cx.update(|cx| post_steps(target_page, &steps, cx));
                }
            }

            Ok(done.into_json())
        })
    }

    /// Imports the .zip Safari exported: its bookmarks into one pinned
    /// folder in the space showing, saved at once, then its history into that
    /// space's profile.
    pub(super) fn run_safari_import(
        &mut self,
        zip: PathBuf,
        target_page: &'static str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        if let Some(why) = self.refuses_import() {
            return Task::ready(Err(why.into()));
        }
        let Some(guard) = ImportGuard::acquire() else {
            return Task::ready(Err(crate::i18n::t(
                "已有导入任务正在进行中。",
                "An import is already under way.",
            )
            .into()));
        };
        let saves_passwords = gpui_cef::saves_passwords();
        cx.spawn(async move |this, cx| {
            let _guard = guard;
            let export = cx
                .background_executor()
                .spawn(async move { safari::read_export(&zip, saves_passwords) })
                .await?;
            let mut done = Done {
                warnings: export.warnings,
                ..Done::default()
            };
            let mut read = Read::default();
            if !export.bookmarks.items.is_empty() {
                read.bookmarks.push(SourceBookmarks {
                    source_id: browser_import::SAFARI.key.into(),
                    space_name: browser_import::SAFARI.name.into(),
                    folder_name: bookmarks::folder_name(browser_import::SAFARI.name),
                    items: export.bookmarks.items,
                });
            }
            done.warnings.extend(export.bookmarks.warnings);
            let profile = this
                .update(cx, |this, cx| {
                    let mut plan = this.build_plan(&read, &ImportPlacement::CurrentSpace)?;
                    this.commit_plan(&mut plan, &mut done, cx)?;
                    Ok::<_, String>(profile_key(this.space().profile.as_deref()))
                })
                .map_err(|_| crate::i18n::t("窗口已关闭。", "The window closed.").to_string())??;

            let pages = export.history;
            if !pages.is_empty() {
                cx.update(|cx| {
                    super::pages::post_import_step(
                        target_page,
                        "safari",
                        crate::i18n::t("正在导入浏览历史…", "Bringing over your history…"),
                        cx,
                    )
                });
                let imported = cx
                    .background_executor()
                    .spawn(async move { history::import_visited(&profile, &pages) })
                    .await;
                match imported {
                    Ok(visits) => done.history = visits,
                    Err(error) => {
                        log::warn!("could not import Safari's history: {error}");
                        done.warnings.push(
                            crate::i18n::t(
                                "无法保存 Safari 浏览历史。请重新导入该文件：不会重复导入。",
                                "Safari's history couldn't be saved. Import the file again: nothing gets doubled.",
                            )
                            .into(),
                        );
                    }
                }
            }
            let mut reply = done.into_json();
            reply["passwords"] = 0.into();
            Ok(reply)
        })
    }
}

fn to_cef_cookie(cookie: cookies::ImportedCookie) -> gpui_cef::CookieSpec {
    gpui_cef::CookieSpec {
        url: cookie.url,
        name: cookie.name,
        value: cookie.value,
        domain: cookie.domain,
        path: cookie.path,
        secure: cookie.secure,
        http_only: cookie.http_only,
        expires: cookie.expires,
        same_site: match cookie.same_site {
            cookies::SameSite::Unspecified => gpui_cef::SameSite::Unspecified,
            cookies::SameSite::None => gpui_cef::SameSite::None,
            cookies::SameSite::Lax => gpui_cef::SameSite::Lax,
            cookies::SameSite::Strict => gpui_cef::SameSite::Strict,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_guard_prevents_reentry_and_releases_on_drop_and_unwind() {
        static TEST_IMPORTING: AtomicBool = AtomicBool::new(false);

        let guard = ImportGuard::acquire_flag(&TEST_IMPORTING).expect("first acquire succeeds");
        assert!(TEST_IMPORTING.load(Ordering::SeqCst));
        assert!(ImportGuard::acquire_flag(&TEST_IMPORTING).is_none());

        drop(guard);
        assert!(!TEST_IMPORTING.load(Ordering::SeqCst));

        // Unwinding (or dropping a cancelled async task) must also release the flag.
        let panicked = std::panic::catch_unwind(|| {
            let _guard = ImportGuard::acquire_flag(&TEST_IMPORTING).expect("re-acquire succeeds");
            assert!(TEST_IMPORTING.load(Ordering::SeqCst));
            panic!("simulated import failure");
        });
        assert!(panicked.is_err());
        assert!(!TEST_IMPORTING.load(Ordering::SeqCst));

        let final_guard = ImportGuard::acquire_flag(&TEST_IMPORTING);
        assert!(final_guard.is_some());
    }
}
