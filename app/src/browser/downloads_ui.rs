//! The sidebar's rows for downloads under way, and the notice when one ends.

use std::time::Instant;

use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};
use gpui_cef::{DownloadAction, DownloadState};

use super::BrowserWindow;
use crate::downloads::{Downloads, Item, Notice};
use crate::ui::Labelled;

impl BrowserWindow {
    /// Keeps this window's sidebar up to date. Only the window in front says
    /// when a download ends.
    pub(super) fn watch_downloads(window: &mut Window, cx: &mut Context<Self>) {
        let downloads = Downloads::global(cx);
        cx.observe(&downloads, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(
            &downloads,
            window,
            |this, _, (notice, private), window, cx| {
                if window.is_window_active() && *private == this.is_private() {
                    this.show_toast(notice_text(notice), cx);
                }
            },
        )
        .detach();
    }

    fn control_download(&self, key: u64, action: DownloadAction, cx: &mut Context<Self>) {
        Downloads::global(cx).update(cx, |downloads, cx| downloads.control(key, action, cx));
    }

    fn render_download(&self, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let key = item.key;
        let paused = item.state == DownloadState::Paused;
        let id = |name: &'static str| SharedString::from(format!("download-{name}-{key}"));
        let controls = if item.is_active() {
            let (name, action) = if paused {
                ("player-play", DownloadAction::Resume)
            } else {
                ("player-pause", DownloadAction::Pause)
            };
            vec![
                self.icon_button(id("pause"), name, true, cx, move |this, _, cx| {
                    this.control_download(key, action, cx)
                })
                .labelled(if paused {
                    crate::i18n::t("继续下载", "Resume Download")
                } else {
                    crate::i18n::t("暂停下载", "Pause Download")
                }),
                self.icon_button(id("cancel"), "x", true, cx, move |this, _, cx| {
                    this.control_download(key, DownloadAction::Cancel, cx)
                })
                .labelled(crate::i18n::t("取消下载", "Cancel Download")),
            ]
        } else {
            vec![self
                .icon_button(id("reveal"), "folder", true, cx, move |_, _, cx| {
                    Downloads::global(cx).read(cx).reveal(key, cx)
                })
                .labelled(crate::i18n::t("在访达中显示", "Show in Finder"))]
        };
        crate::ui::render_download_row(
            id("row"),
            item,
            false,
            controls.into_iter().map(|c| c.into_any_element()).collect(),
            cx.listener(|this, _, window, cx| this.open_own_page("downloads", window, cx)),
        )
    }

    /// What is downloading, and what just finished. Nothing at all otherwise.
    pub(super) fn render_downloads(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let items: Vec<Item> = Downloads::global(cx)
            .read(cx)
            .list()
            .in_sidebar(Instant::now(), self.is_private())
            .cloned()
            .collect();
        (!items.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(2.))
                .children(items.iter().map(|item| self.render_download(item, cx)))
                .into_any_element()
        })
    }
}

fn notice_text(notice: &Notice) -> String {
    match notice {
        Notice::Finished(name) => {
            crate::i18n::tf(|| format!("{name} 已下载"), || format!("{name} downloaded"))
        }
        Notice::Failed(name) => crate::i18n::tf(
            || format!("{name} 下载失败"),
            || format!("{name} failed to download"),
        ),
    }
}
