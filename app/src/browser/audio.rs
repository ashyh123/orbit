//! Which tabs are making sound: a speaker on the row that mutes the tab, and
//! controls in the sidebar for what is playing in another one.

use gpui::{div, prelude::*, px, rgba, AnyElement, Context, ElementId, Entity, SharedString};
use gpui_cef::{Webview, WebviewEvent};
pub(super) use orbit_browser_core::audio::AudioState;
use orbit_browser_core::audio::{parse_report, PAUSE, REPORT_AGAIN, RESUME};

use super::{BrowserWindow, Tab};
use crate::ui::Labelled;
use crate::{i18n::t, style::*};

impl BrowserWindow {
    /// Follows what a new webview's media elements are doing.
    pub(super) fn watch_audio(tab_id: u64, webview: &Entity<Webview>, cx: &mut Context<Self>) {
        cx.subscribe(webview, move |this, _, event: &WebviewEvent, cx| {
            match event {
                WebviewEvent::Message(message) => {
                    if let Some(report) = parse_report(message) {
                        if this.page_ui.audio.report(tab_id, report) {
                            cx.notify();
                        }
                    }
                }
                // A process that died told nobody it stopped playing.
                WebviewEvent::Crashed(_) => {
                    this.page_ui.audio.forget(tab_id);
                    cx.notify();
                }
                _ => {}
            }
        })
        .detach();
        cx.observe_release(webview, move |this, _, _| {
            this.page_ui.audio.forget(tab_id);
        })
        .detach();
    }

    /// A page came from another window, which is the one that heard from it.
    pub(super) fn ask_audio_again(webview: &Entity<Webview>, cx: &mut Context<Self>) {
        webview.read(cx).eval_in_all_frames(REPORT_AGAIN);
    }

    fn toggle_tab_muted(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let Some(page) = self.page_of(tab_id) else {
            return;
        };
        let page = page.read(cx);
        page.set_audio_muted(!page.is_audio_muted());
        cx.notify();
    }

    /// Mutes or unmutes every tab with a page. Sleeping tabs have no sound
    /// to mute.
    pub(super) fn set_all_muted(&mut self, muted: bool, cx: &mut Context<Self>) {
        for tab in self.all_tabs() {
            if let Some(page) = &tab.webview {
                page.read(cx).set_audio_muted(muted);
            }
        }
        cx.notify();
    }

    fn toggle_playback(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let Some(page) = self.page_of(tab_id) else {
            return;
        };
        if self.page_ui.audio.is_playing(tab_id) {
            page.read(cx).eval_in_all_frames(PAUSE);
            self.page_ui.audio.paused_here(tab_id);
        } else {
            page.read(cx).eval_in_all_frames(RESUME);
        }
        cx.notify();
    }

    /// The speaker on a tab's row, while the tab can be heard or is muted.
    /// Pressing it mutes the tab, or lets it be heard again.
    pub(super) fn render_audio_button(
        &self,
        tab: &Tab,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let muted = tab.webview.as_ref()?.read(cx).is_audio_muted();
        if !muted && !self.page_ui.audio.is_audible(tab.id) {
            return None;
        }
        let id = tab.id;
        Some(
            self.icon_button(
                ElementId::NamedInteger("mute-tab".into(), id),
                if muted { "volume-3" } else { "volume" },
                true,
                cx,
                move |this, _, cx| this.toggle_tab_muted(id, cx),
            )
            .labelled(if muted {
                t("取消静音标签页", "Unmute Tab")
            } else {
                t("静音标签页", "Mute Tab")
            })
            .into_any_element(),
        )
    }

    /// Controls for what is playing in another tab. A call has its own, in the
    /// call window.
    pub(super) fn render_media_controls(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let in_call = |id: u64| {
            self.all_tabs().any(|tab| {
                tab.id == id
                    && tab
                        .webview
                        .as_ref()
                        .is_some_and(|page| page.read(cx).media_access().any())
            })
        };
        // A tab moved to another window stays in `audio` until its page goes.
        let gone = |id: u64| !self.all_tabs().any(|tab| tab.id == id);
        let skip = |id: u64| Some(id) == self.active || in_call(id) || gone(id);
        let id = self.page_ui.audio.player(skip)?;
        let tab = self.all_tabs().find(|tab| tab.id == id)?;
        let title = SharedString::from(tab.title(cx));
        let tab_icon = Self::render_tab_icon(tab, rgba(colors().text_dim).into());
        let playing = self.page_ui.audio.is_playing(id);
        Some(
            glass(div())
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap_2()
                .h(px(36.))
                .pl_2()
                .pr(px(4.))
                .mb(px(4.))
                .rounded(px(10.))
                .text_sm()
                .text_color(rgba(colors().text_dim))
                .child(tab_icon)
                .child(div().flex_1().min_w_0().truncate().child(title))
                .child(
                    self.icon_button(
                        "media-playback",
                        if playing {
                            "player-pause"
                        } else {
                            "player-play"
                        },
                        true,
                        cx,
                        move |this, _, cx| this.toggle_playback(id, cx),
                    )
                    .labelled(if playing {
                        t("暂停", "Pause")
                    } else {
                        t("播放", "Play")
                    }),
                )
                .child(
                    self.icon_button(
                        "media-show-tab",
                        "arrow-right",
                        true,
                        cx,
                        move |this, window, cx| this.activate(id, window, cx),
                    )
                    .labelled(t("显示标签页", "Show Tab")),
                )
                .into_any_element(),
        )
    }
}
