//! Extension items in the page's right-click menu, and keyboard shortcuts.

use std::{cell::RefCell, collections::HashMap};

use gpui::{App, Context, Keystroke};
use gpui_cef::{ContextTarget, MediaKind, MenuEntry, MAX_MENU_COMMAND};
use serde_json::json;

use super::{optional_tab_event_args, Hub};
use crate::{
    browser::BrowserWindow,
    extensions::{
        commands::Command,
        menus::{self as ext_menus, Choice, Menus},
    },
};

fn to_ext_target(target: &ContextTarget) -> ext_menus::ContextTarget {
    ext_menus::ContextTarget {
        page_url: target.page_url.clone(),
        link_url: target.link_url.clone(),
        media_url: target.media_url.clone(),
        media: match target.media {
            MediaKind::None => ext_menus::MediaKind::None,
            MediaKind::Image => ext_menus::MediaKind::Image,
            MediaKind::Video => ext_menus::MediaKind::Video,
            MediaKind::Audio => ext_menus::MediaKind::Audio,
        },
        selection: target.selection.clone(),
        is_editable: target.is_editable,
    }
}

fn from_ext_entry(entry: ext_menus::MenuEntry) -> MenuEntry {
    match entry {
        ext_menus::MenuEntry::Item {
            command,
            label,
            enabled,
        } => MenuEntry::Item {
            command,
            label,
            enabled,
        },
        ext_menus::MenuEntry::Submenu { label, items } => MenuEntry::Submenu {
            label,
            items: items.into_iter().map(from_ext_entry).collect(),
        },
        ext_menus::MenuEntry::Separator => MenuEntry::Separator,
    }
}

/// Where extension items start among a menu's command numbers. Below this is
/// the browser's own.
const FIRST_COMMAND: u32 = 1000;

thread_local! {
    /// Here rather than in the hub because a menu is built from a plain
    /// function, on the main thread, while CEF waits. Partitioned by profile
    /// key so profiles do not see or wipe each other's items.
    static MENUS: RefCell<HashMap<String, Menus>> = RefCell::new(HashMap::new());
    /// Profile key of the window/space currently active for context menus.
    static ACTIVE_PROFILE: RefCell<String> = const { RefCell::new(String::new()) };
    /// What the numbers of the last menu shown stand for, and which profile
    /// owned that menu.
    static SHOWN: RefCell<(String, Vec<Choice>)> =
        const { RefCell::new((String::new(), Vec::new())) };
}

pub(super) fn update_menus<T>(profile: &str, change: impl FnOnce(&mut Menus) -> T) -> T {
    MENUS.with(|menus| change(menus.borrow_mut().entry(profile.to_string()).or_default()))
}

pub(super) fn set_active_menu_profile(profile: &str) {
    ACTIVE_PROFILE.with(|active| {
        let mut slot = active.borrow_mut();
        if slot.as_str() != profile {
            *slot = profile.to_string();
        }
    });
}

fn context_menu_items_for(profile: &str, target: &ContextTarget) -> Vec<MenuEntry> {
    let ext_target = to_ext_target(target);
    let (entries, choices) = MENUS.with(|menus| {
        let menus = menus.borrow();
        match menus.get(profile) {
            Some(profile_menus) => {
                profile_menus.build(&ext_target, FIRST_COMMAND, MAX_MENU_COMMAND)
            }
            None => (Vec::new(), Vec::new()),
        }
    });
    SHOWN.with(|shown| *shown.borrow_mut() = (profile.to_string(), choices));
    entries.into_iter().map(from_ext_entry).collect()
}

/// The rows extensions add to a right-click menu.
pub(in crate::browser) fn context_menu_items(target: &ContextTarget) -> Vec<MenuEntry> {
    let profile = ACTIVE_PROFILE.with(|active| active.borrow().clone());
    context_menu_items_for(&profile, target)
}

fn shown(command: u32) -> Option<(String, Choice)> {
    let index = command.checked_sub(FIRST_COMMAND)? as usize;
    SHOWN.with(|shown| {
        let shown = shown.borrow();
        shown
            .1
            .get(index)
            .cloned()
            .map(|choice| (shown.0.clone(), choice))
    })
}

/// Which manifest shortcuts take effect. The browser's own always win, then
/// whichever extension came first, as Chrome leaves a clash unbound.
fn free_shortcuts<'a>(
    extensions: impl Iterator<Item = (&'a str, &'a [Command])>,
    is_taken: impl Fn(&Keystroke) -> bool,
) -> Vec<(Keystroke, String, Command)> {
    let mut bound: Vec<(Keystroke, String, Command)> = Vec::new();
    for (extension, commands) in extensions {
        for command in commands {
            let Some(keystroke) = command
                .keystroke
                .as_deref()
                .and_then(|keys| Keystroke::parse(keys).ok())
            else {
                continue;
            };
            let clashes = bound
                .iter()
                .any(|(other, _, _)| same_keys(other, &keystroke));
            if !clashes && !is_taken(&keystroke) {
                bound.push((keystroke, extension.to_string(), command.clone()));
            }
        }
    }
    bound
}

fn same_keys(a: &Keystroke, b: &Keystroke) -> bool {
    a.modifiers == b.modifiers && a.key == b.key
}

impl Hub {
    /// Catches extension shortcuts wherever the keyboard is. A page takes
    /// keys for itself, so they are also reserved from pages, which hand
    /// them to this: see `refresh_shortcuts`.
    pub(super) fn listen_for_shortcuts(&mut self, cx: &mut Context<Self>) {
        let interceptor = cx.intercept_keystrokes(move |event, window, cx| {
            let hub = if let Some(browser) = window.root::<BrowserWindow>().flatten() {
                let browser = browser.read(cx);
                if browser.is_private() || browser.is_agent() {
                    return;
                }
                browser.space_hub(cx)
            } else {
                let window_id = window.window_handle().window_id();
                super::all_hubs(cx).into_iter().find(|hub| {
                    let hub = hub.read(cx);
                    hub.popup
                        .as_ref()
                        .is_some_and(|p| p.window.window_id() == window_id)
                        || hub.owns_page_window(window_id)
                })
            };
            let Some(hub) = hub else { return };
            let found = hub
                .read(cx)
                .shortcuts
                .iter()
                .find(|(keystroke, _, _)| same_keys(keystroke, &event.keystroke))
                .map(|(_, extension, command)| (extension.clone(), command.clone()));
            let Some((extension, command)) = found else {
                return;
            };
            cx.stop_propagation();
            cx.defer(move |cx| {
                hub.update(cx, |hub, cx| hub.run_command(&extension, &command, cx));
            });
        });
        self._observers.push(interceptor);
    }

    /// Works out the shortcuts anew, for when the extensions change.
    pub(super) fn refresh_shortcuts(&mut self, cx: &mut Context<Self>) {
        let extensions = self
            .extensions
            .iter()
            .map(|extension| (extension.id.as_str(), extension.info.commands.as_slice()));
        self.shortcuts = free_shortcuts(extensions, crate::actions::is_browser_shortcut);
        let self_id = cx.entity_id();
        let mut keys: Vec<String> = self
            .shortcuts
            .iter()
            .filter_map(|(_, _, command)| command.keystroke.clone())
            .collect();
        for other in super::all_hubs(cx) {
            if other.entity_id() == self_id {
                continue;
            }
            for (_, _, command) in &other.read(cx).shortcuts {
                if let Some(key) = &command.keystroke {
                    if !keys.contains(key) {
                        keys.push(key.clone());
                    }
                }
            }
        }
        if let Some(engine) = cx.try_global::<crate::Engine>() {
            engine.0.reserve_shortcuts(&keys);
        }
    }

    /// The user pressed a shortcut, which counts as pressing the extension.
    fn run_command(&mut self, extension: &str, command: &Command, cx: &mut Context<Self>) {
        // A first run's welcome page is no page of the browser's yet: its
        // shortcuts, like its own, wait until it is done.
        if self.first_run_in_front(cx) {
            return;
        }
        if command.opens_action() {
            let anchor = self.default_anchor(cx);
            self.press(extension, anchor, cx);
            return;
        }
        self.grant_active_tab(extension, cx);
        let args = optional_tab_event_args(json!(command.name), self.active_tab_for(extension, cx));
        self.send_event(extension, "commands.onCommand", args, cx);
    }

    fn on_menu_chosen(&mut self, choice: Choice, target: &ContextTarget, cx: &mut App) {
        let ext_target = to_ext_target(target);
        let Some(info) = update_menus(&self.key, |menus| menus.choose(&choice, &ext_target)) else {
            return;
        };
        self.grant_active_tab(&choice.extension, cx);
        let args = optional_tab_event_args(info, self.active_tab_for(&choice.extension, cx));
        self.send_event(&choice.extension, "contextMenus.onClicked", args, cx);
    }
}

impl BrowserWindow {
    /// Passes on a chosen right-click row if it is an extension's, and says
    /// whether it was.
    pub(in crate::browser) fn on_extension_menu_command(
        &mut self,
        command: u32,
        target: &ContextTarget,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((profile, choice)) = shown(command) else {
            return false;
        };
        if let Some(hub) = super::hub_for_key(&profile, cx).or_else(|| self.space_hub(cx)) {
            let target = target.clone();
            // After this update: the hub reaches back into this window.
            cx.defer(move |cx| {
                hub.update(cx, |hub, cx| hub.on_menu_chosen(choice, &target, cx));
            });
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, keys: &str) -> Command {
        Command {
            name: name.into(),
            keystroke: Some(keys.into()),
        }
    }

    #[test]
    fn the_first_extension_keeps_a_shortcut_two_want() {
        let (a, b) = (
            vec![command("one", "secondary-shift-y")],
            vec![
                command("two", "shift-secondary-y"),
                command("three", "alt-shift-m"),
            ],
        );
        let bound = free_shortcuts(
            [("a", a.as_slice()), ("b", b.as_slice())].into_iter(),
            |_| false,
        );
        let names: Vec<_> = bound
            .iter()
            .map(|(_, extension, command)| (extension.as_str(), command.name.as_str()))
            .collect();
        assert_eq!(names, [("a", "one"), ("b", "three")]);
    }

    #[test]
    fn an_extension_never_gets_a_shortcut_of_the_browsers() {
        let commands = vec![
            command("tab", "secondary-t"),
            command("own", "secondary-shift-y"),
        ];
        let reserved = Keystroke::parse("secondary-t").unwrap();
        let bound = free_shortcuts([("a", commands.as_slice())].into_iter(), |keys| {
            same_keys(keys, &reserved)
        });
        assert_eq!(bound.len(), 1);
        assert_eq!(bound[0].2.name, "own");
    }

    #[test]
    fn a_number_from_a_menu_finds_its_item_or_nothing() {
        SHOWN.with(|shown| {
            *shown.borrow_mut() = (String::new(), Vec::new());
        });
        assert_eq!(shown(FIRST_COMMAND), None);
        assert_eq!(shown(5), None);
    }

    #[test]
    fn menus_are_partitioned_by_profile() {
        let profile_a = "test-menu-profile-a";
        let profile_b = "test-menu-profile-b";
        let target = ContextTarget {
            page_url: "https://example.com/".into(),
            ..Default::default()
        };

        update_menus(profile_a, |menus| {
            menus
                .create(
                    "ext-shared",
                    "Shared",
                    &json!({ "id": "a1", "title": "Profile A Item", "contexts": ["page"] }),
                )
                .unwrap();
        });
        update_menus(profile_b, |menus| {
            menus
                .create(
                    "ext-shared",
                    "Shared",
                    &json!({ "id": "b1", "title": "Profile B Item", "contexts": ["page"] }),
                )
                .unwrap();
        });

        let a_items = context_menu_items_for(profile_a, &target);
        assert_eq!(
            a_items,
            vec![MenuEntry::Item {
                command: FIRST_COMMAND,
                label: "Profile A Item".into(),
                enabled: true,
            }]
        );
        let b_items = context_menu_items_for(profile_b, &target);
        assert_eq!(
            b_items,
            vec![MenuEntry::Item {
                command: FIRST_COMMAND,
                label: "Profile B Item".into(),
                enabled: true,
            }]
        );

        set_active_menu_profile(profile_a);
        let active_items = context_menu_items(&target);
        assert_eq!(active_items, a_items);
        let (shown_profile, shown_choice) = shown(FIRST_COMMAND).unwrap();
        assert_eq!(shown_profile, profile_a);
        assert_eq!(shown_choice.extension, "ext-shared");

        // Removing the extension in Profile A must not wipe Profile B's items.
        update_menus(profile_a, |menus| menus.remove_all("ext-shared"));
        assert!(context_menu_items_for(profile_a, &target).is_empty());
        assert_eq!(context_menu_items_for(profile_b, &target), b_items);

        // Clean up thread-local state.
        update_menus(profile_b, |menus| menus.remove_all("ext-shared"));
        set_active_menu_profile("");
        SHOWN.with(|shown| {
            *shown.borrow_mut() = (String::new(), Vec::new());
        });
    }
}
