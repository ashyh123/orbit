//! Keeping extensions current. Everything arrives through the same verified
//! path as an install, so an update can only come from the key the extension
//! already has.

use std::time::Duration;

use gpui::{AsyncApp, Context, WeakEntity};

use super::{Hub, Offer};
use crate::extensions::{self, Info, Staged};

/// Long enough to stay out of the way of starting up.
const FIRST_CHECK: Duration = Duration::from_secs(120);
/// Chrome's own interval.
const CHECK_EVERY: Duration = Duration::from_secs(5 * 60 * 60);

/// What a check came to: a failure is never "up to date".
fn check_note(updating: usize, failed: usize) -> String {
    let plural = |count| if count == 1 { "" } else { "s" };
    match (updating, failed) {
        (0, 0) => {
            crate::i18n::t("所有扩展程序均已是最新版本", "Everything is up to date").to_string()
        }
        (0, failed) => crate::i18n::tf(
            || format!("无法更新 {failed} 个扩展程序"),
            || format!("Could not update {failed} extension{}", plural(failed)),
        ),
        (updating, 0) => crate::i18n::tf(
            || format!("正在更新 {updating} 个扩展程序"),
            || format!("Updating {updating} extension{}", plural(updating)),
        ),
        (updating, failed) => crate::i18n::tf(
            || format!("正在更新 {updating} 个扩展程序，{failed} 个无法更新"),
            || {
                format!(
                    "Updating {updating} extension{}, could not update {failed}",
                    plural(updating)
                )
            },
        ),
    }
}

/// Resets [`Hub::checking_updates`] if the async check task is cancelled or
/// exits abnormally before [`Hub::finish_check`] runs.
struct UpdateCheckGuard {
    hub: WeakEntity<Hub>,
    cx: AsyncApp,
    disarmed: bool,
}

impl UpdateCheckGuard {
    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for UpdateCheckGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            let _ = self.hub.update(&mut self.cx, |this, cx| {
                if this.checking_updates {
                    this.checking_updates = false;
                    this.send_manage_state(cx);
                }
            });
        }
    }
}

impl Hub {
    pub(super) fn schedule_updates(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_CHECK).await;
            loop {
                let alive = this.update(cx, |this, cx| this.check_updates(false, cx));
                if alive.is_err() {
                    return;
                }
                cx.background_executor().timer(CHECK_EVERY).await;
            }
        })
        .detach();
    }

    /// Everything installed, whichever spaces have it: an update is to the
    /// one folder they all run. The main profile's hub does all updating.
    fn installed_infos(&self) -> Vec<Info> {
        extensions::installed_dirs()
            .iter()
            .filter(|dir| !extensions::is_core(dir))
            .filter_map(|dir| extensions::info(dir).ok())
            .collect()
    }

    /// Looks for newer versions, and fetches what it finds. `by_hand` is the
    /// Check for Updates button, which says how it went.
    pub(super) fn check_updates(&mut self, by_hand: bool, cx: &mut Context<Self>) {
        if !self.is_main() {
            if let Some(main) = super::hub(cx) {
                cx.defer(move |cx| main.update(cx, |main, cx| main.check_updates(by_hand, cx)));
            }
            return;
        }
        if self.checking_updates {
            return;
        }
        // What waits for the user is left alone: fetching it again would
        // overwrite the very folder the offer is holding.
        let waiting = match &self.offer {
            Some(Offer::Update { item, .. }) => Some(item.target.clone()),
            _ => None,
        };
        let installed: Vec<_> = self
            .installed_infos()
            .iter()
            .filter(|info| Some(&info.dir) != waiting.as_ref())
            .filter_map(extensions::store_version)
            .collect();
        self.checking_updates = true;
        self.update_note = None;
        self.send_manage_state(cx);
        cx.spawn(async move |this, cx| {
            let mut guard = UpdateCheckGuard {
                hub: this.clone(),
                cx: cx.clone(),
                disarmed: false,
            };
            let fetched = cx
                .background_executor()
                .spawn(async move {
                    let newer = extensions::check_updates(&installed)?;
                    let mut staged = Vec::new();
                    let mut failed = 0;
                    for id in newer {
                        match extensions::stage_from_store(&id) {
                            Ok(update) => staged.push(update),
                            Err(error) => {
                                log::warn!("could not update {id}: {error}");
                                failed += 1;
                            }
                        }
                    }
                    Ok::<_, String>((staged, failed))
                })
                .await;
            guard.disarm();
            this.update(cx, |this, cx| this.finish_check(fetched, by_hand, cx))
                .ok();
        })
        .detach();
    }

    fn finish_check(
        &mut self,
        fetched: Result<(Vec<Staged>, usize), String>,
        by_hand: bool,
        cx: &mut Context<Self>,
    ) {
        self.checking_updates = false;
        let note = match fetched {
            Ok((staged, failed)) => {
                let note = check_note(staged.len(), failed);
                for update in staged {
                    self.take_update(update, cx);
                }
                note
            }
            Err(error) => {
                log::warn!("could not check for updates: {error}");
                crate::i18n::t("无法检查更新", "Could not check for updates").to_string()
            }
        };
        if by_hand {
            self.toast(note.clone(), cx);
        }
        self.update_note = Some(note);
        self.send_manage_state(cx);
    }

    /// Applies an update, unless it can do more than what the user agreed to.
    /// That one waits for them, as Chrome holds such an update back.
    fn take_update(&mut self, update: Staged, cx: &mut Context<Self>) {
        let installed = self
            .installed_infos()
            .into_iter()
            .find(|info| info.dir == update.target);
        // Removed while this was downloading: it stays removed.
        let Some(installed) = installed else {
            extensions::discard(&update);
            return;
        };
        let gained = extensions::new_abilities(&installed, &update.info);
        let any_enabled = extensions::members(&installed.dir).values().any(|&on| on);
        if gained.is_empty() {
            self.apply_update(update, cx);
        } else if self.offer.is_none() && any_enabled {
            self.offer = Some(Offer::Update {
                item: update,
                gained,
            });
            cx.notify();
        } else {
            extensions::discard(&update);
        }
    }

    /// Refreshes cached extension metadata in this hub after an update installed
    /// on disk by the main hub.
    fn refresh_updated_info(&mut self, id: Option<&str>, info: &Info, cx: &mut Context<Self>) {
        let local_info = self.as_here(info.clone());
        let mut changed = false;
        if let Some(ext) = self.extensions.iter_mut().find(|e| e.info.dir == info.dir) {
            ext.info = local_info.clone();
            changed = true;
        }
        if let Some(disabled) = self.disabled.iter_mut().find(|d| d.info.dir == info.dir) {
            disabled.info = local_info;
            if disabled.id.is_none() {
                disabled.id = id.map(str::to_string);
            }
            changed = true;
        }
        if changed {
            self.extensions
                .sort_by_key(|extension| extension.info.name.to_lowercase());
            self.refresh_shortcuts(cx);
            self.send_manage_state(cx);
            cx.notify();
        }
    }

    /// Puts an update in place. Loading over an extension makes Chromium
    /// reload it, keeping its data. One turned off stays out of Chromium, and
    /// has to be loaded when it is next turned on.
    pub(super) fn apply_update(&mut self, update: Staged, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let info = extensions::install_update(&update)?;
                    let any_enabled = extensions::members(&info.dir).values().any(|&on| on);
                    let id = if any_enabled {
                        Some(gpui_cef::extensions::load(&info.dir)?)
                    } else {
                        None
                    };
                    Ok::<_, String>((id, info))
                })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((id, info)) => {
                        let on_in_main = extensions::state_in(&info.dir, &this.key) == Some(true);
                        match &id {
                            Some(id) if on_in_main => {
                                this.forget_pages_of(id, cx);
                                this.add(id.clone(), this.as_here(info.clone()), cx);
                            }
                            Some(id) => {
                                this.set_enabled_in_chromium(id, false, cx);
                                let local_info = this.as_here(info.clone());
                                if let Some(had) =
                                    this.disabled.iter_mut().find(|d| d.info.dir == info.dir)
                                {
                                    had.info = local_info;
                                    if had.id.is_none() {
                                        had.id = Some(id.clone());
                                    }
                                }
                            }
                            // Off everywhere. Spaces that have it run the new
                            // version from when it is next turned on.
                            None => {
                                let local_info = this.as_here(info.clone());
                                if let Some(had) =
                                    this.disabled.iter_mut().find(|d| d.info.dir == info.dir)
                                {
                                    had.info = local_info;
                                }
                            }
                        }
                        let self_id = cx.entity_id();
                        let others: Vec<_> = super::all_hubs(cx)
                            .into_iter()
                            .filter(|hub| hub.entity_id() != self_id)
                            .collect();
                        if !others.is_empty() {
                            cx.defer(move |cx| {
                                for hub in others {
                                    hub.update(cx, |hub, cx| {
                                        hub.refresh_updated_info(id.as_deref(), &info, cx);
                                    });
                                }
                            });
                        }
                    }
                    Err(error) => log::error!("could not apply an update: {error}"),
                }
                this.send_manage_state(cx);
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
    fn a_failed_download_is_not_up_to_date() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            assert_eq!(check_note(0, 0), "Everything is up to date");
            assert_eq!(check_note(0, 2), "Could not update 2 extensions");
            assert_eq!(check_note(1, 0), "Updating 1 extension");
            assert_eq!(
                check_note(2, 1),
                "Updating 2 extensions, could not update 1"
            );
        });
    }
}
