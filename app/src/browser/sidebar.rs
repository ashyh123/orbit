//! Sidebar layout, peeking, slide animation, drag resize, filter bar,
//! tab rows, favorites grid, and recent records footer.

use super::*;

pub(super) struct SidebarState {
    pub(super) show_sidebar: bool,
    /// The sidebar is hidden but floating over the page for now, because the
    /// pointer went to the window's left edge.
    pub(super) peeking: bool,
    /// A pending peek in or out (see `peek_on_mouse_move`).
    pub(super) peek_task: Option<Task<()>>,
    /// The width the sidebar was dragged to, and is saved at.
    pub(super) sidebar_width: f32,
    /// The width it is drawn at: the dragged width, narrowed when the window
    /// is too small to also give the page `PAGE_MIN_WIDTH`. Set each render.
    pub(super) visible_sidebar_width: f32,
    /// While the sidebar's edge is being dragged: how far right of the
    /// sidebar's width the pointer grabbed it, so the edge stays under it.
    pub(super) sidebar_drag: Option<f32>,
    /// How far the sidebar is out, moving: kept open or peeking.
    pub(super) sidebar_slide: Option<SidebarSlide>,
    /// How much room the page makes for the sidebar, moving: only when it is
    /// kept open. A peeking sidebar floats over the page instead.
    pub(super) dock_slide: Option<SidebarSlide>,
    /// A windowed page held at its widest while the sidebar slides, so it
    /// moves instead of relaying out every frame.
    pub(super) held_page: Option<Entity<Webview>>,
    /// The inline sidebar filter's field, while it is open.
    pub(super) sidebar_filter_input: Option<Entity<TextInput>>,
    /// What the sidebar is filtered by: the field's committed text, so
    /// pinyin still being composed filters nothing.
    pub(super) sidebar_filter: String,
    pub(super) sidebar_filter_focus: FocusHandle,
    /// Whether the bottom-anchored Recent footer in the sidebar is expanded.
    pub(super) recent_open: bool,
    /// URLs cleared from the sidebar Recent footer (without erasing Cmd+Shift+T
    /// or full browser history).
    pub(super) recent_cleared_urls: BoundedUrlSet,
    /// Whether the bottom-left agent task slot is expanded when tasks are active.
    pub(super) task_slot_expanded: bool,
    /// Whether the collapsed or nested task history drawer is open.
    pub(super) task_history_open: bool,
}

/// How many favorites fit in a row, and how tall their tiles are.
pub(super) const FAVORITE_COLUMNS: usize = 4;
pub(super) const FAVORITE_HEIGHT: f32 = 44.;
/// How wide a tab's right-click menu is.
pub(super) const TAB_MENU_WIDTH: f32 = 188.;

/// How narrow and how wide the sidebar can be dragged.
pub(super) const SIDEBAR_MIN_WIDTH: f32 = 200.;
pub(super) const SIDEBAR_MAX_WIDTH: f32 = 400.;
/// The sidebar never gets so wide that the page is narrower than this.
pub(in crate::browser) const PAGE_MIN_WIDTH: f32 = 400.;
/// Horizontal padding inside the sidebar container and the top toolbar.
pub(super) const SIDEBAR_PAD_X: f32 = 10.;
/// GPUI-owned divider strip between the docked sidebar and the page webview so
/// native CEF views never swallow pointer hover/drag on the sidebar border.
pub(super) const SIDEBAR_DIVIDER_GAP: f32 = 6.;
/// Where the sidebar resize handle spans horizontally.
/// Docked, the handle straddles `sidebar_width` (`[W - SIDEBAR_RESIZE_INSIDE,
/// W + SIDEBAR_DIVIDER_GAP]`). Floating, it stays inside `[card_right -
/// SIDEBAR_RESIZE_INSIDE, card_right]`) to avoid windowed CEF occlusion.
pub(super) fn sidebar_resize_hit_span(
    card_left: f32,
    sidebar_width: f32,
    floating: bool,
) -> (f32, f32) {
    let right = card_left + sidebar_width;
    let extra_right = if floating { 0. } else { SIDEBAR_DIVIDER_GAP };
    (
        right - SIDEBAR_RESIZE_INSIDE,
        SIDEBAR_RESIZE_INSIDE + extra_right,
    )
}

/// Computes the sidebar rectangle `(left, top, width, height)` in window
/// coordinates for the current slide progress.
///
/// Both docked and temporary peeking sidebars sit flush against the window's
/// left, top, and bottom edges (`left = 0` when fully shown, `top = 0`,
/// `height = viewport_height`); the only difference when peeking is that the
/// sidebar overlays the page without pushing `page_left`.
pub(super) fn sidebar_card_rect(
    viewport_height: f32,
    sidebar_width: f32,
    shown: f32,
) -> (f32, f32, f32, f32) {
    let left = -sidebar_width * (1. - shown);
    (left, 0., sidebar_width, viewport_height.max(0.))
}

/// Horizontal origin (`x`) of the unified sidebar toggle button in window
/// coordinates, shared by the top toolbar (collapsed) and the sidebar titlebar
/// (peeking or docked) so the button never duplicates or shifts across states.
pub(super) fn sidebar_toggle_left(fullscreen: bool) -> f32 {
    if fullscreen {
        SIDEBAR_PAD_X
    } else {
        TRAFFIC_LIGHTS_WIDTH
    }
}

/// How close to the window's left edge the pointer has to be to peek.
pub(super) const PEEK_EDGE: f32 = 16.;
/// How long the pointer rests on the edge before the sidebar peeks out.
pub(super) const PEEK_OPEN_DELAY: Duration = Duration::from_millis(90);
/// How long after the pointer leaves a peeking sidebar it goes away.
pub(super) const PEEK_CLOSE_DELAY: Duration = Duration::from_millis(150);

/// Corner radius shared by floating dialogs and prompts.
pub(in crate::browser) const FLOATING_SIDEBAR_RADIUS: f32 = 12.;
/// How long the peeking sidebar takes to float in.
pub(crate) const PEEK_SLIDE_IN: Duration = Duration::from_millis(210);
/// How long it takes to go away again: sooner, as nobody is waiting for it.
pub(super) const PEEK_SLIDE_OUT: Duration = Duration::from_millis(140);
/// How much of the page shows through the peeking sidebar: none, as text
/// under the tabs made both hard to read.
pub(super) const FLOATING_SIDEBAR_PAGE_OPACITY: f32 = 0.;

/// The page's margin from the window's edges while the sidebar is out.
pub(super) const PAGE_MARGIN: f32 = 10.;
/// How round the page's corners are while the sidebar is out.
pub(super) const PAGE_RADIUS: f32 = 12.;

/// How long the sidebar takes to slide in or out.
pub(super) const SIDEBAR_SLIDE: Duration = Duration::from_millis(260);

/// A sidebar slide in progress. `from` is where it started, so toggling again
/// mid-slide reverses smoothly from wherever it is.
pub(super) struct SidebarSlide {
    pub(super) start: Instant,
    pub(super) from: f32,
}

/// The peeking sidebar floating in: it sets off gently, where an ease-out
/// would jump a tenth of the way in its first frame, and lands softly.
pub(crate) fn ease_peek_in(t: f32) -> f32 {
    cubic_bezier(0.25, 0.1, 0., 1., t)
}

/// And floating out: it gathers speed on its way off the window.
pub(super) fn ease_peek_out(t: f32) -> f32 {
    cubic_bezier(0.4, 0., 1., 1., t)
}

/// CSS's `cubic-bezier(x1, y1, x2, y2)` at `t`, both from 0 to 1.
pub(super) fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    // The curve at `s`, for control points 0, `a`, `b` and 1.
    let at = |a: f32, b: f32, s: f32| {
        let r = 1. - s;
        3. * r * r * s * a + 3. * r * s * s * b + s * s * s
    };
    // Which `s` puts the curve at `t` across: halving finds it to well under
    // a pixel of slide.
    let (mut low, mut high) = (0., 1.);
    for _ in 0..20 {
        let middle = (low + high) / 2.;
        if at(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, (low + high) / 2.)
}

/// Fast out of the gate, gentle at the end.
pub(super) fn ease_out_cubic(t: f32) -> f32 {
    1. - (1. - t).powi(3)
}

/// Where the sidebar is being drawn.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SidebarLayout {
    /// Beside the page, under the traffic lights.
    Window,
    /// Floating over the inset island while collapsed, matching the inset
    /// traffic lights and top toolbar toggle.
    Peeking,
    /// Beside the page in fullscreen, which has no traffic lights.
    Fullscreen,
}

pub(super) fn clear_sidebar_transient_for_layout<T, D>(
    layout: crate::settings::TabBarLayout,
    peeking: &mut bool,
    peek_task: &mut Option<T>,
    sidebar_drag: &mut Option<D>,
) -> bool {
    if layout != crate::settings::TabBarLayout::Top {
        return false;
    }
    let changed = *peeking || peek_task.is_some() || sidebar_drag.is_some();
    *peeking = false;
    *peek_task = None;
    *sidebar_drag = None;
    changed
}

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_recent_candidates_from_sources(
    is_private: bool,
    closed: &[ClosedEntry],
    archived: Vec<(String, String)>,
    history: Vec<(String, String)>,
    seen_urls: &mut HashSet<String>,
    cleared_urls: &BoundedUrlSet,
    filter_query: Option<&str>,
    limit: usize,
) -> Vec<(String, String)> {
    let mut records: Vec<(String, String)> = Vec::new();
    let mut push_record = |url: String, title: String| {
        if records.len() >= limit || url.is_empty() {
            return;
        }
        if cleared_urls.contains(&url) || !seen_urls.insert(url.clone()) {
            return;
        }
        let display_title = if title.trim().is_empty() {
            display_host(&url)
        } else {
            title
        };
        let matches = match filter_query {
            Some(query) => {
                display_title.to_lowercase().contains(query) || url.to_lowercase().contains(query)
            }
            None => true,
        };
        if matches {
            records.push((url, display_title));
        }
    };

    for entry in closed.iter().rev() {
        push_record(entry.url.clone(), entry.title.clone());
    }
    if !is_private {
        for (url, title) in archived {
            push_record(url, title);
        }
        for (url, title) in history {
            push_record(url, title);
        }
    }
    records
}

pub(super) fn sidebar_filter_clear_label(has_text: bool) -> &'static str {
    if has_text {
        t("清空筛选条件", "Clear filter")
    } else {
        t("关闭筛选", "Close filter")
    }
}

pub(super) fn reset_sidebar_filter_state<T>(
    filter_input: &mut Option<T>,
    filter_text: &mut String,
) -> bool {
    let had_filter = filter_input.is_some() || !filter_text.is_empty();
    *filter_input = None;
    filter_text.clear();
    had_filter
}

pub(super) fn should_show_empty_filter_state(
    filtering: bool,
    has_matching_tabs: bool,
    has_matching_tasks: bool,
    has_matching_recent: bool,
) -> bool {
    filtering && !has_matching_tabs && !has_matching_tasks && !has_matching_recent
}

fn task_matches_query(task: &super::agent::ActiveAgentTask, query: &str) -> bool {
    task.task_title.to_lowercase().contains(query)
        || task.agent_name.to_lowercase().contains(query)
        || task.doing.to_lowercase().contains(query)
        || task.last_step.to_lowercase().contains(query)
}

fn task_history_matches_query(entry: &crate::task_history::TaskRunRecord, query: &str) -> bool {
    entry.title.to_lowercase().contains(query)
        || entry.agent_name.to_lowercase().contains(query)
        || entry.summary.to_lowercase().contains(query)
}

fn sidebar_footer_pill(
    id: &'static str,
    aria_label: &'static str,
    label: &'static str,
    pad_x: f32,
) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(aria_label)
        .flex_shrink_0()
        .px(px(pad_x))
        .py(px(2.))
        .rounded_full()
        .cursor_pointer()
        .text_xs()
        .text_color(rgba(colors().text_faint))
        .hover(|style| {
            style
                .bg(rgba(colors().glass_hover))
                .text_color(rgba(colors().text))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label)
}

#[derive(Debug, PartialEq, Eq)]
enum FilterAction {
    Close,
    Activate(u64),
    KeepOpen,
}

/// Use the same per-tab match as the rendered rows. A split partner may be
/// shown alongside a match, but only counts if it matches in its own right.
fn sidebar_filter_action(
    key: &gpui::Keystroke,
    committed: Option<&str>,
    tabs: impl Iterator<Item = (u64, String, String)>,
) -> Option<FilterAction> {
    let query = committed?.trim();
    match FieldKey::of(key)? {
        FieldKey::Cancel => Some(FilterAction::Close),
        FieldKey::Submit { .. } if query.is_empty() || key.modifiers.modified() => {
            Some(FilterAction::KeepOpen)
        }
        FieldKey::Submit { .. } => {
            let mut matches =
                tabs.filter(|(_, label, url)| super::tabs::tab_matches_query(label, url, query));
            Some(match matches.next() {
                Some((id, ..)) if matches.next().is_none() => FilterAction::Activate(id),
                _ => FilterAction::KeepOpen,
            })
        }
    }
}

impl BrowserWindow {
    pub(super) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        if self.has_no_sidebar() {
            return;
        }
        // Toggling while peeking keeps the sidebar out for good.
        // The page then makes room for it, from under the floating sidebar.
        let (from, _) = self.sidebar_progress();
        let (dock_from, _) = self.dock_progress();
        self.sidebar.peeking = false;
        self.sidebar.peek_task = None;
        self.sidebar.show_sidebar = !self.sidebar.show_sidebar;
        self.sidebar.dock_slide = Some(SidebarSlide {
            start: Instant::now(),
            from: dock_from,
        });
        self.start_sidebar_slide(from, cx);
    }

    /// Whether the sidebar is out: kept open, or peeking.
    pub(super) fn sidebar_visible(&self) -> bool {
        self.sidebar.show_sidebar || self.sidebar.peeking
    }

    /// A window that has no sidebar at all, shown or to bring out: a first
    /// run, and an agent's window.
    pub(super) fn has_no_sidebar(&self) -> bool {
        self.onboarding || self.is_agent()
    }

    /// Floats the hidden sidebar out over the page, or puts it back, with
    /// the same slide as Cmd-S. The page stays where it is.
    pub(super) fn set_peeking(&mut self, peeking: bool, cx: &mut Context<Self>) {
        log::debug!(target: "input", "peek {peeking}: was {}, kept {}", self.sidebar.peeking, self.sidebar.show_sidebar);
        if self.sidebar.peeking != peeking && !self.sidebar.show_sidebar {
            let (from, _) = self.sidebar_progress();
            self.sidebar.peeking = peeking;
            self.start_sidebar_slide(from, cx);
        }
    }

    /// Slides from `from`, where the sidebar was before its state changed,
    /// to wherever the new state puts it.
    pub(super) fn start_sidebar_slide(&mut self, from: f32, cx: &mut Context<Self>) {
        self.sidebar.sidebar_slide = Some(SidebarSlide {
            start: Instant::now(),
            from,
        });
        cx.notify();
    }

    /// With the sidebar hidden, resting the pointer on the window's left
    /// edge brings it out, and moving away puts it back, as in Arc. Both wait
    /// a moment, so brushing past the edge does nothing and the sidebar does
    /// not flicker.
    pub(super) fn peek_on_mouse_move(
        &mut self,
        x: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_top_tabs() || !self.chrome_visibility(window.is_fullscreen()).allow_sidebar {
            return;
        }
        if self.sidebar.show_sidebar
            || self.sidebar.sidebar_drag.is_some()
            || self.dragging_tab.is_some()
        {
            return;
        }
        let peeking = self.sidebar.peeking;
        let wanted = if peeking {
            // Keep it out while the pointer is over it, or close to it.
            x <= self.sidebar.visible_sidebar_width + 24.
        } else {
            x <= PEEK_EDGE
        };
        if wanted == peeking {
            // Already where the pointer wants it: drop any pending change.
            self.sidebar.peek_task = None;
            return;
        }
        if self.sidebar.peek_task.is_some() {
            return;
        }
        let delay = if wanted {
            PEEK_OPEN_DELAY
        } else {
            PEEK_CLOSE_DELAY
        };
        self.sidebar.peek_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.sidebar.peek_task = None;
                this.set_peeking(wanted, cx);
            })
            .ok();
        }));
    }

    /// Cmd-M. The command bar is a window of its own, which macOS would leave
    /// How far the sidebar is out, from 0 (hidden) to 1 (shown), and whether
    /// it is still moving.
    pub(super) fn sidebar_progress(&self) -> (f32, bool) {
        if !self.chrome_visibility(false).allow_sidebar {
            return (0., false);
        }
        // Peeking in or out, with the page staying put: no Cmd-S slide of
        // the page is under way.
        let floating = !self.sidebar.show_sidebar && self.sidebar.dock_slide.is_none();
        let (duration, ease): (Duration, fn(f32) -> f32) = if !floating {
            (SIDEBAR_SLIDE, ease_out_cubic)
        } else if self.sidebar.peeking {
            (PEEK_SLIDE_IN, ease_peek_in)
        } else {
            (PEEK_SLIDE_OUT, ease_peek_out)
        };
        Self::slide_progress(
            self.sidebar.sidebar_slide.as_ref(),
            self.sidebar_visible(),
            duration,
            ease,
        )
    }

    /// How much room the page makes for the sidebar, from 0 (none: it fills
    /// the window, and a peeking sidebar floats over it) to 1 (kept open
    /// beside it), and whether that is still changing.
    pub(super) fn dock_progress(&self) -> (f32, bool) {
        if !self.chrome_visibility(false).allow_sidebar {
            return (0., false);
        }
        Self::slide_progress(
            self.sidebar.dock_slide.as_ref(),
            self.sidebar.show_sidebar,
            SIDEBAR_SLIDE,
            ease_out_cubic,
        )
    }

    pub(super) fn slide_progress(
        slide: Option<&SidebarSlide>,
        shown: bool,
        duration: Duration,
        ease: fn(f32) -> f32,
    ) -> (f32, bool) {
        let target = if shown { 1. } else { 0. };
        let Some(slide) = slide else {
            return (target, false);
        };
        let elapsed = slide.start.elapsed().as_secs_f32() / duration.as_secs_f32();
        if elapsed >= 1. {
            return (target, false);
        }
        let eased = ease(elapsed);
        (slide.from + (target - slide.from) * eased, true)
    }

    // Tabs

    /// The widest the sidebar can be in this window and still leave the page
    /// its minimum width.
    pub(super) fn sidebar_max_width(window: &Window) -> f32 {
        let window_width = f32::from(window.viewport_size().width);
        // The page keeps `MAIN_ISLAND_INSET` margin from the window's right edge.
        (window_width - PAGE_MIN_WIDTH - SIDEBAR_DIVIDER_GAP - MAIN_ISLAND_INSET)
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH)
    }

    pub(super) fn finish_sidebar_resize(&mut self, cx: &mut Context<Self>) {
        if self.sidebar.sidebar_drag.take().is_some() {
            crate::prefs::set_sidebar_width(self.sidebar.sidebar_width);
            cx.notify();
        }
    }

    pub(in crate::browser) fn extension_panel_max_width(&self, window: &Window) -> f32 {
        let docked_sidebar = if self.sidebar.show_sidebar
            && !self.is_top_tabs()
            && !self.is_agent()
            && !window.is_fullscreen()
        {
            self.sidebar.visible_sidebar_width + SIDEBAR_DIVIDER_GAP
        } else {
            0.0
        };
        extensions::extension_panel_max_width(
            f32::from(window.viewport_size().width),
            docked_sidebar,
        )
    }

    pub(super) fn finish_extension_panel_resize(&mut self, cx: &mut Context<Self>) {
        if self.extension_panel_drag.take().is_some() {
            crate::prefs::set_extension_panel_width(self.extension_panel_width);
            cx.notify();
        }
    }

    pub(in crate::browser) fn set_extension_panel_collapsed(
        &mut self,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) {
        if self.extension_panel_collapsed == collapsed {
            return;
        }
        self.extension_panel_collapsed = collapsed;
        if collapsed {
            self.extension_panel_drag = None;
        }
        cx.notify();
    }

    /// Resize handle along the sidebar's right border.
    ///
    /// Docked, it straddles `W` inside GPUI-owned space (`[W -
    /// SIDEBAR_RESIZE_INSIDE, W + SIDEBAR_DIVIDER_GAP]`). Floating, it stays
    /// strictly inside `card` (`[card.right() - SIDEBAR_RESIZE_INSIDE,
    /// card.right()]`) and spans `card.origin.y .. card.origin.y +
    /// card.size.height` so native CEF never swallows hover or drag.
    /// Double-click resets the width.
    pub(super) fn render_sidebar_resize_handle(
        &self,
        card: Bounds<Pixels>,
        floating: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let card_left = f32::from(card.origin.x);
        let (left, width) =
            sidebar_resize_hit_span(card_left, self.sidebar.visible_sidebar_width, floating);
        let dragging = self.sidebar.sidebar_drag.is_some();
        let pill_left = SIDEBAR_RESIZE_INSIDE + (SIDEBAR_DIVIDER_GAP - 3.) / 2.;
        div()
            .id("sidebar-resize")
            .group("sidebar-resize-handle")
            .absolute()
            .top(card.origin.y)
            .h(card.size.height)
            .left(px(left))
            .w(px(width))
            .occlude()
            .cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    cx.stop_propagation();
                    this.sidebar.peek_task = None;
                    if event.click_count == 2 {
                        this.sidebar.sidebar_drag = None;
                        this.sidebar.sidebar_width = SIDEBAR_WIDTH;
                        crate::prefs::set_sidebar_width(SIDEBAR_WIDTH);
                    } else {
                        this.sidebar.sidebar_drag =
                            Some(f32::from(event.position.x) - this.sidebar.visible_sidebar_width);
                    }
                    cx.notify();
                }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .absolute()
                            .when(!floating, |pill| pill.left(px(pill_left)))
                            .when(floating, |pill| pill.right(px(2.)))
                            .w(px(3.))
                            .h(px(36.))
                            .rounded_full()
                            .bg(rgba(ring_active()))
                            .opacity(if dragging { 1. } else { 0. })
                            .group_hover("sidebar-resize-handle", |pill| pill.opacity(1.)),
                    ),
            )
    }

    // The command bar

    pub(super) fn apply_tab_bar_layout_change(&mut self, cx: &mut Context<Self>) {
        clear_sidebar_transient_for_layout(
            crate::settings::current().tab_bar_layout,
            &mut self.sidebar.peeking,
            &mut self.sidebar.peek_task,
            &mut self.sidebar.sidebar_drag,
        );
        cx.notify();
    }

    pub(super) fn open_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = t("筛选标签页与历史记录...", "Filter tabs & history...");
        let input = browser_field(
            placeholder,
            String::new(),
            false,
            &self.sidebar.sidebar_filter_focus,
            cx,
        );
        cx.subscribe(&input, |this, input, _: &text_input::Changed, cx| {
            // Pinyin being composed leaves the filter as it was.
            if let Some(query) = input.read(cx).committed_text() {
                this.sidebar.sidebar_filter = query.to_string();
            }
            cx.notify();
        })
        .detach();
        self.sidebar.sidebar_filter_input = Some(input);
        window.focus(&self.sidebar.sidebar_filter_focus, cx);
        cx.notify();
    }

    pub(super) fn close_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.sidebar_filter_input = None;
        self.sidebar.sidebar_filter.clear();
        window.focus(&self.root_focus, cx);
        cx.notify();
    }

    pub(super) fn reset_sidebar_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !reset_sidebar_filter_state(
            &mut self.sidebar.sidebar_filter_input,
            &mut self.sidebar.sidebar_filter,
        ) {
            return;
        }
        if self.sidebar.sidebar_filter_focus.is_focused(window) {
            window.focus(&self.root_focus, cx);
        }
    }

    pub(super) fn clear_sidebar_filter_query(&mut self, cx: &mut Context<Self>) {
        if let Some(input) = self.sidebar.sidebar_filter_input.clone() {
            input.update(cx, |input, cx| input.set_text("", false, cx));
        } else {
            self.sidebar.sidebar_filter.clear();
            cx.notify();
        }
    }

    fn on_sidebar_filter_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.sidebar.sidebar_filter_input.as_ref() else {
            return;
        };
        let Some(action) = sidebar_filter_action(
            &event.keystroke,
            input.read(cx).committed_text(),
            self.tabs()
                .iter()
                .map(|tab| (tab.id, tab.label(cx), tab.url(cx))),
        ) else {
            return;
        };
        cx.stop_propagation();
        match action {
            FilterAction::Close => {
                self.close_sidebar_filter(window, cx);
                self.focus_page(window, cx);
            }
            FilterAction::Activate(id) => {
                self.close_sidebar_filter(window, cx);
                self.activate(id, window, cx);
            }
            FilterAction::KeepOpen => {}
        }
    }

    pub(super) fn render_sidebar_filter_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.sidebar.sidebar_filter_input.clone()?;
        let has_text = !input.read(cx).text().is_empty();
        Some(
            div()
                .id("sidebar-filter-bar")
                .role(Role::Group)
                .aria_label(t("筛选标签页和历史记录", "Filter tabs and history"))
                .on_key_down(cx.listener(Self::on_sidebar_filter_key))
                .flex()
                .flex_shrink_0()
                .items_center()
                .gap(px(6.))
                .h(px(30.))
                .pl(px(10.))
                .pr(px(4.))
                .mb(px(4.))
                .rounded_full()
                .bg(rgba(colors().glass))
                .border_1()
                .border_color(rgba(colors().stroke))
                .text_xs()
                .child(icon("search", rgba(colors().text_faint)))
                .child(input.clone())
                .child(
                    div()
                        .id("sidebar-filter-clear")
                        .role(Role::Button)
                        .aria_label(sidebar_filter_clear_label(has_text))
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .size(px(22.))
                        .rounded_full()
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            if has_text {
                                input.update(cx, |input, cx| input.set_text("", false, cx));
                                window.focus(&this.sidebar.sidebar_filter_focus, cx);
                            } else {
                                this.close_sidebar_filter(window, cx);
                            }
                        }))
                        .child(icon("x", rgba(colors().text_dim))),
                )
                .into_any_element(),
        )
    }

    /// What a tab shows in place of its icon while its page loads: an arc
    /// that turns.
    pub(super) fn render_loading_mark(id: u64, color: gpui::Hsla) -> AnyElement {
        gpui::svg()
            .path("icons/loader.svg")
            .size(px(16.))
            .flex_shrink_0()
            .text_color(color)
            .with_animation(
                ElementId::NamedInteger("tab-loading".into(), id),
                Animation::new(Duration::from_millis(850))
                    .repeat()
                    .with_max_fps(MOTION_FPS),
                |arc, turned| {
                    arc.with_transformation(gpui::Transformation::rotate(gpui::percentage(turned)))
                },
            )
            .into_any_element()
    }

    /// The page's favicon, or the tab's Tabler icon until one has loaded.
    pub(super) fn render_tab_icon(tab: &Tab, color: gpui::Hsla) -> AnyElement {
        match tab.favicon.as_ref() {
            Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                .size(px(16.))
                .flex_shrink_0()
                .rounded(px(3.))
                .into_any_element(),
            None => icon(tab.icon, color).into_any_element(),
        }
    }

    /// A tab in the sidebar. The active one is raised into a glass pane. On
    /// hover a Today tab offers to close, and a pinned tab to unload, while
    /// it is loaded, and to go away.
    pub(super) fn render_tab_row(&self, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        // Two tabs that show together share a row, a half each.
        let partner = self
            .row_partner(tab.id)
            .and_then(|partner| self.all_tabs().find(|other| other.id == partner));
        match partner {
            Some(partner) => self.render_split_row(tab, partner, cx),
            // With another tab held over it, the row shows the split to be.
            None if self.split_target() == Some(tab.id) => self.render_split_preview_row(tab, cx),
            None => self.render_lone_tab_row(tab, cx).into_any_element(),
        }
    }

    pub(super) fn render_lone_tab_row(
        &self,
        tab: &Tab,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let id = tab.id;
        let selected = self.shows_tab(id);
        let loaded = tab.webview.is_some();
        let group = SharedString::from(format!("tab-{id}"));
        let label_color = if selected {
            rgba(colors().text)
        } else if loaded || !tab.pinned {
            rgba(colors().text_dim)
        } else {
            // A pinned tab that is not loaded yet.
            rgba(colors().text_faint)
        };

        let row = if selected {
            glass(div()).bg(rgba(pill_active_bg()))
        } else {
            div().border_1().border_color(gpui::transparent_black())
        };
        let dragged = DraggedTab {
            id,
            title: SharedString::from(tab.label(cx)),
            icon: tab.icon,
            favicon: tab.favicon.clone(),
            ground: self.space().theme.tint().0,
            joining: self.tab_joining(),
        };
        let can_split = !selected && self.active.is_some();
        let row = Self::tab_drop_zone(row, DropSlot::Tab(id), cx);
        row.id(ElementId::NamedInteger("tab".into(), id))
            .role(Role::Tab)
            .aria_label(self.tab_accessible_label(tab, cx))
            .aria_selected(selected)
            .on_drag(dragged, {
                // Where in it the pointer has hold of it: what a drag's
                // moves carry is this value, not the view made here.
                let held = self.tab_grab();
                move |dragged, grab, _, cx| {
                    held.set(grab);
                    cx.new(|_| dragged.clone())
                }
            })
            // The dragged tab shows faded where it would land.
            .when(self.dragging_tab == Some(id), |row| row.opacity(0.35))
            // Lit while another tab is held over it, to split with it.
            .when(self.split_target() == Some(id), |row| {
                row.bg(rgba(colors().glass_active))
                    .border_1()
                    .border_color(rgba(colors().text_faint))
            })
            .group(group.clone())
            .flex()
            .items_center()
            .gap_2()
            .h(px(SIDEBAR_ROW_HEIGHT))
            .pl(px(10.))
            .pr(px(4.))
            .rounded(px(SIDEBAR_ROW_RADIUS))
            .text_sm()
            .text_color(label_color)
            .when(!selected, |this| {
                this.cursor_pointer()
                    .hover(|style| style.bg(rgba(colors().glass_hover)))
                    .active(|style| style.bg(rgba(colors().glass_active)))
            })
            .on_click(
                cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                    // A click in the name being typed is not a click on the tab.
                    if this.is_renaming_tab(id) {
                        return;
                    }
                    log::debug!(target: "input", "tab {id} clicked");
                    if event.click_count() == 2 {
                        this.start_tab_rename(id, window, cx);
                    } else {
                        this.activate(id, window, cx);
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, window, cx| {
                    this.open_tab_menu(id, event, window, cx)
                }),
            )
            .when(self.tab_menu_is_on(id), |row| {
                row.bg(rgba(colors().glass_hover))
            })
            // A turning arc where the icon is while the tab's page loads.
            .child(match tab.webview.as_ref() {
                Some(page) if page.read(cx).is_loading() => {
                    Self::render_loading_mark(id, label_color.into())
                }
                _ => Self::render_tab_icon(tab, label_color.into()),
            })
            .child(self.render_tab_label(tab, cx))
            .children(self.render_request_mark(tab, cx))
            .children(Self::render_call_indicator(tab, cx))
            .children(Self::render_pinned_context_indicator(tab, cx))
            .children(self.render_crash_mark(tab, cx))
            .children(self.render_unread_badge(tab, cx))
            .children(self.render_audio_button(tab, cx))
            // Like a pinned tab's, these take no room until the pointer is
            // on the row, so a title is not cut short by buttons it can't see.
            .when(
                !tab.pinned && self.hovered_tab == Some(id) && self.dragging_tab.is_none(),
                |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .when(can_split, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("split-tab".into(), id),
                                        "layout-columns",
                                        cx,
                                        move |this, window, cx| this.add_to_split(id, window, cx),
                                    )
                                    .labelled(t("添加到分屏视图", "Add to Split View")),
                                )
                            })
                            .child(
                                self.tab_button(
                                    ElementId::NamedInteger("close-tab".into(), id),
                                    "x",
                                    cx,
                                    move |this, window, cx| this.close_tab(id, window, cx),
                                )
                                .labelled(t("关闭标签页", "Close Tab")),
                            ),
                    )
                },
            )
            // Two buttons would cut long titles short, so they take no room
            // until they show. `group_hover` can't do that: it is not applied
            // during layout.
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered {
                    this.hovered_tab = Some(id);
                } else if this.hovered_tab == Some(id) {
                    this.hovered_tab = None;
                }
                cx.notify();
            }))
            .when(
                tab.pinned && self.hovered_tab == Some(id) && self.dragging_tab.is_none(),
                |this| {
                    // One element, so the row's gap does not come between the
                    // two: their tiles sit as far apart as from the row's edge.
                    this.child(
                        div()
                            .flex()
                            .flex_shrink_0()
                            .items_center()
                            .when(can_split, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("split-pin".into(), id),
                                        "layout-columns",
                                        cx,
                                        move |this, window, cx| this.add_to_split(id, window, cx),
                                    )
                                    .labelled(t("添加到分屏视图", "Add to Split View")),
                                )
                            })
                            .when(loaded, |buttons| {
                                buttons.child(
                                    self.tab_button(
                                        ElementId::NamedInteger("unload-tab".into(), id),
                                        "minus",
                                        cx,
                                        move |this, window, cx| this.close_tab(id, window, cx),
                                    )
                                    .labelled(t("休眠标签页", "Unload Tab")),
                                )
                            })
                            .child(
                                self.tab_button(
                                    ElementId::NamedInteger("remove-pin".into(), id),
                                    "x",
                                    cx,
                                    move |this, window, cx| this.remove_tab_asking(id, window, cx),
                                )
                                .labelled(t("取消固定", "Remove Pin")),
                            ),
                    )
                },
            )
    }

    /// What a screen reader calls a tab: its name in the sidebar, or its
    /// address when it has none.
    pub(super) fn tab_accessible_label(&self, tab: &Tab, cx: &App) -> SharedString {
        let label = self.row_title(tab, cx);
        if label.trim().is_empty() {
            SharedString::from(tab.url(cx))
        } else {
            SharedString::from(label)
        }
    }

    /// The space's favorites: a grid of icons above its pins, four to a row.
    /// While a tab is dragged with none yet,
    /// there is somewhere to drop it.
    pub(super) fn render_favorites(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let favorites = &self.space().favorites;
        if favorites.is_empty() {
            return self.dragging_tab.is_some().then(|| {
                Self::tab_drop_zone(
                    div()
                        .flex()
                        .flex_shrink_0()
                        .items_center()
                        .justify_center()
                        .h(px(FAVORITE_HEIGHT))
                        .mb(px(4.))
                        .rounded(px(CONTROL_RADIUS))
                        .border_1()
                        .border_color(rgba(colors().stroke))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child(t("拖放到此处以添加到收藏夹", "Drop here for Favorites")),
                    DropSlot::FavoritesEnd,
                    cx,
                )
                .into_any_element()
            });
        }
        let columns = favorites.len().min(FAVORITE_COLUMNS) as u16;
        Some(
            div()
                .id("favorites")
                .role(Role::TabList)
                .aria_label(t("收藏夹", "Favorites"))
                .grid()
                .grid_cols(columns)
                .flex_shrink_0()
                .gap(px(6.))
                .mb(px(4.))
                .children(favorites.iter().map(|tab| self.render_favorite(tab, cx)))
                .into_any_element(),
        )
    }

    /// A favorite: the site's icon on a tile, faint until it is loaded.
    pub(super) fn render_favorite(&self, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let id = tab.id;
        let selected = self.active == Some(id);
        let shown_icon: AnyElement = match tab.favicon.as_ref() {
            Some(favicon) => gpui::img(ImageSource::Render(favicon.clone()))
                .size(px(20.))
                .rounded(px(4.))
                .into_any_element(),
            None => icon(tab.icon, rgba(colors().text_dim)).into_any_element(),
        };
        let tile = if selected {
            glass(div()).bg(rgba(pill_active_bg()))
        } else {
            div()
                .border_1()
                .border_color(gpui::transparent_black())
                .bg(rgba(colors().glass))
        };
        let dragged = DraggedTab {
            id,
            title: SharedString::from(tab.label(cx)),
            icon: tab.icon,
            favicon: tab.favicon.clone(),
            ground: self.space().theme.tint().0,
            joining: self.tab_joining(),
        };
        Self::tab_drop_zone(tile, DropSlot::Favorite(id), cx)
            .id(ElementId::NamedInteger("favorite".into(), id))
            .role(Role::Tab)
            .aria_label(self.tab_accessible_label(tab, cx))
            .aria_selected(selected)
            .on_drag(dragged, {
                // Where in it the pointer has hold of it: what a drag's
                // moves carry is this value, not the view made here.
                let held = self.tab_grab();
                move |dragged, grab, _, cx| {
                    held.set(grab);
                    cx.new(|_| dragged.clone())
                }
            })
            .when(self.dragging_tab == Some(id), |tile| tile.opacity(0.35))
            .relative()
            .flex()
            .items_center()
            .justify_center()
            .min_w_0()
            .h(px(FAVORITE_HEIGHT))
            .rounded(px(CONTROL_RADIUS))
            .cursor_pointer()
            .when(!selected, |tile| {
                tile.hover(|style| style.bg(rgba(colors().glass_hover)))
                    .active(|style| style.bg(rgba(colors().glass_active)))
            })
            .when(self.tab_menu_is_on(id), |tile| {
                tile.bg(rgba(colors().glass_active))
            })
            .on_click(cx.listener(move |this, _, window, cx| this.activate(id, window, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event, window, cx| {
                    this.open_tab_menu(id, event, window, cx)
                }),
            )
            .child(
                div()
                    .when(tab.webview.is_none() || tab.crashed.is_some(), |unloaded| {
                        unloaded.opacity(0.6)
                    })
                    .child(shown_icon),
            )
            .children(
                self.render_request_mark(tab, cx)
                    .map(|mark| div().absolute().top(px(5.)).right(px(5.)).child(mark))
                    // The unread count takes the same corner, when nothing
                    // more pressing is there.
                    .or_else(|| {
                        self.render_unread_badge(tab, cx)
                            .map(|badge| div().absolute().top(px(3.)).right(px(3.)).child(badge))
                    }),
            )
    }

    pub(super) fn render_sidebar(
        &self,
        layout: SidebarLayout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let show_sidebar_toast = toast_placement(
            self.toast.is_some(),
            self.page_is_windowed(cx),
            self.is_top_tabs(),
        ) == ToastPlacement::Sidebar;
        let toast_line = show_sidebar_toast
            .then(|| self.toast.clone())
            .flatten()
            .map(|toast| {
                div()
                    .id("sidebar-toast")
                    .role(Role::Status)
                    .aria_label(toast.clone())
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .h(px(28.))
                    .px_2()
                    .text_xs()
                    .text_color(rgba(colors().text))
                    .child(toast)
            });

        div()
            .id("sidebar-panel")
            .role(Role::Group)
            .aria_label(t("侧边栏", "Sidebar"))
            .flex()
            .flex_col()
            // Without flex_shrink_0 the sidebar gets squeezed: the webview element
            // reports no intrinsic width, so the flex_1 sibling takes the space.
            .flex_shrink_0()
            .w(px(self.sidebar.visible_sidebar_width))
            .h_full()
            .pl(px(SIDEBAR_PAD_X))
            .pr(px(SIDEBAR_PAD_X))
            .pb(px(10.))
            .gap(px(2.))
            .drag_over::<gpui::ExternalPaths>(|style, _, _, _| style.bg(rgba(colors().glass_hover)))
            .on_drop(cx.listener(Self::open_dropped_files))
            .child(self.render_titlebar(layout, cx))
            .children(self.render_sidebar_filter_bar(cx))
            .children(self.render_favorites(cx))
            .child(self.render_space_tabs(cx))
            .children(self.render_task_history_slot(cx))
            .children(self.render_downloads(cx))
            .children(self.render_sharing(cx))
            .children(self.render_media_controls(cx))
            .children(toast_line)
            .children(self.render_space_switcher_strip(cx))
            .children(self.render_tab_menu(window, cx))
            .children(self.render_folder_menu(cx))
    }

    /// Collects deduplicated recent records (closed tabs, archived tabs, and
    /// profile history), excluding open tabs and URLs cleared from the sidebar
    /// Recent footer.
    pub(super) fn collect_recent_candidates(
        &self,
        apply_filter: bool,
        limit: usize,
        cx: &App,
    ) -> Vec<(String, String)> {
        let mut seen_urls: HashSet<String> = self.all_tabs().map(|tab| tab.url(cx)).collect();
        let filter_query = apply_filter
            .then(|| self.sidebar.sidebar_filter.trim().to_lowercase())
            .filter(|q| !q.is_empty());
        let (archived_entries, history_entries) = if self.is_private() {
            (Vec::new(), Vec::new())
        } else {
            let profile = profile_key(self.space().profile.as_deref());
            let history_limit = if filter_query.is_some() { 200 } else { 10 };
            let archived_limit = if filter_query.is_some() { 50 } else { 8 };
            let history = crate::history::History::global(cx)
                .read(cx)
                .recent(&profile, history_limit)
                .into_iter()
                .map(|entry| (entry.url, entry.title))
                .collect();
            let archived = crate::archive::recent(archived_limit)
                .into_iter()
                .map(|item| (item.url, item.title))
                .collect();
            (archived, history)
        };

        collect_recent_candidates_from_sources(
            self.is_private(),
            self.closed_history.entries(),
            archived_entries,
            history_entries,
            &mut seen_urls,
            &self.sidebar.recent_cleared_urls,
            filter_query.as_deref(),
            limit,
        )
    }

    /// Clears the sidebar Recent footer without erasing `Cmd+Shift+T` or full
    /// browser history.
    pub(super) fn clear_recent_records(&mut self, cx: &mut Context<Self>) {
        for (url, _) in self.collect_recent_candidates(false, usize::MAX, cx) {
            self.sidebar
                .recent_cleared_urls
                .insert(url, RECENT_CLEARED_URLS_CAP);
        }
        self.sidebar.recent_open = false;
        cx.notify();
    }

    /// Bottom-left unified agent task & history slot. Falls back to
    /// [`Self::render_recent_records`] when agents are disabled and there are
    /// no active tasks or recorded history entries.
    pub(super) fn render_task_history_slot(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let query = self.sidebar.sidebar_filter.trim().to_lowercase();
        let filtering = !query.is_empty();
        let agents_enabled = crate::settings::current().agents;

        let all_active = self.active_agent_tasks();
        let all_history: Vec<crate::task_history::TaskRunRecord> = if self.is_private() {
            Vec::new()
        } else {
            crate::task_history::current().recent(5).to_vec()
        };

        if !filtering && !agents_enabled && all_active.is_empty() && all_history.is_empty() {
            return self.render_recent_records(cx);
        }

        let active: Vec<super::agent::ActiveAgentTask> = if filtering {
            all_active
                .into_iter()
                .filter(|task| task_matches_query(task, &query))
                .collect()
        } else {
            all_active
        };
        let history: Vec<crate::task_history::TaskRunRecord> = if filtering {
            all_history
                .into_iter()
                .filter(|entry| task_history_matches_query(entry, &query))
                .collect()
        } else {
            all_history
        };

        let task_section = if active.is_empty() && history.is_empty() {
            None
        } else if active.is_empty() {
            Some(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(rgba(colors().stroke))
                    .child(self.render_task_history_drawer(&history, filtering, cx))
                    .into_any_element(),
            )
        } else {
            let blocked_count = active
                .iter()
                .filter(|task| task.needs_user || task.pending_approval)
                .count();
            let active_count = active.len();
            let accent = if blocked_count > 0 {
                super::agent::AGENT_WAIT
            } else {
                super::agent::AGENT_AURORA_A
            };
            let header_label = if blocked_count > 0 {
                tf(
                    || format!("待处理（{blocked_count}）"),
                    || format!("Needs Attention ({blocked_count})"),
                )
            } else {
                tf(
                    || format!("任务动态（{active_count}）"),
                    || format!("Active Tasks ({active_count})"),
                )
            };
            let expanded = self.sidebar.task_slot_expanded || filtering;

            let header = div()
                .id("task-slot-toggle")
                .role(Role::Button)
                .aria_label(t("展开或收起任务动态", "Toggle active agent tasks"))
                .h(px(26.))
                .px(px(6.))
                .rounded_full()
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .hover(|style| style.bg(rgba(colors().glass_hover)))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.sidebar.task_slot_expanded = !this.sidebar.task_slot_expanded;
                    cx.notify();
                }))
                .child(icon(
                    if expanded {
                        "chevron-down"
                    } else {
                        "chevron-right"
                    },
                    rgba(accent),
                ))
                .child(div().size(px(6.)).rounded_full().bg(rgba(accent)))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgba(accent))
                        .child(header_label),
                );

            let cards: Vec<_> = active
                .into_iter()
                .map(|task| {
                    let space_id = task.space_id;
                    let blocked = task.needs_user || task.pending_approval;
                    let detail = if !task.doing.trim().is_empty() {
                        task.doing.to_string()
                    } else if !task.last_step.trim().is_empty() {
                        task.last_step.to_string()
                    } else {
                        task.agent_name.clone()
                    };
                    let step_badge = (task.step_count > 0).then(|| match task.step_total {
                        Some(total) => format!("{}/{}", task.step_count, total),
                        None => task.step_count.to_string(),
                    });
                    let border = if blocked {
                        super::agent::with_alpha(super::agent::AGENT_WAIT, 0x80)
                    } else {
                        colors().stroke
                    };
                    let bg = if blocked {
                        super::agent::with_alpha(super::agent::AGENT_WAIT, 0x16)
                    } else {
                        colors().glass
                    };
                    let dot = if blocked {
                        super::agent::AGENT_WAIT
                    } else if task.is_paused {
                        colors().text_faint
                    } else {
                        super::agent::AGENT_AURORA_A
                    };
                    div()
                        .id(ElementId::NamedInteger(
                            "sidebar-agent-task".into(),
                            space_id,
                        ))
                        .role(Role::Button)
                        .aria_label(task.task_title.clone())
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rgba(border))
                        .bg(rgba(bg))
                        .cursor_pointer()
                        .hover(|style| style.bg(rgba(colors().glass_hover)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.jump_to_agent_space(space_id, window, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().flex_none().size(px(6.)).rounded_full().bg(rgba(dot)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgba(colors().text))
                                        .child(task.task_title),
                                )
                                .when_some(step_badge, |row, badge| {
                                    row.child(
                                        div()
                                            .flex_none()
                                            .text_size(px(10.))
                                            .text_color(rgba(colors().text_faint))
                                            .child(badge),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .pl(px(12.))
                                .truncate()
                                .text_size(px(11.))
                                .text_color(rgba(if blocked {
                                    super::agent::AGENT_WAIT
                                } else {
                                    colors().text_dim
                                }))
                                .child(detail),
                        )
                })
                .collect();

            Some(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap(px(4.))
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(rgba(colors().stroke))
                    .child(header)
                    .when(expanded, |section| {
                        section.children(cards).when(
                            !history.is_empty() && !self.is_private(),
                            |section| {
                                section
                                    .child(self.render_task_history_drawer(&history, filtering, cx))
                            },
                        )
                    })
                    .into_any_element(),
            )
        };

        if !filtering {
            return task_section;
        }

        let recent_section = self.render_recent_records(cx);
        match (task_section, recent_section) {
            (Some(tasks), Some(recent)) => Some(
                div()
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .gap(px(4.))
                    .child(tasks)
                    .child(recent)
                    .into_any_element(),
            ),
            (Some(tasks), None) => Some(tasks),
            (None, Some(recent)) => Some(recent),
            (None, None) => None,
        }
    }

    fn render_task_history_drawer(
        &self,
        history: &[crate::task_history::TaskRunRecord],
        filtering: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let count = history.len();
        let expanded = self.sidebar.task_history_open || filtering;
        let now_ms = crate::task_history::now_ms();
        let zh = crate::i18n::is_zh();

        let header = div()
            .h(px(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .child(
                div()
                    .id("task-history-toggle")
                    .role(Role::Button)
                    .aria_label(t("展开或收起任务历史", "Toggle task history"))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(4.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(colors().glass_hover))
                            .text_color(rgba(colors().text_dim))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar.task_history_open = !this.sidebar.task_history_open;
                        cx.notify();
                    }))
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        rgba(colors().text_faint),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_faint))
                            .child(tf(
                                || format!("任务历史（{count}）"),
                                || format!("Task History ({count})"),
                            )),
                    ),
            )
            .when(expanded, |row| {
                row.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .flex_shrink_0()
                        .child(
                            sidebar_footer_pill(
                                "task-history-view-all",
                                t("查看全部任务历史", "View all task history"),
                                t("查看全部", "View All"),
                                5.,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.open_hub_tab(super::hub::HubTab::Agents, window, cx);
                                },
                            )),
                        )
                        .child(
                            sidebar_footer_pill(
                                "task-history-clear",
                                t("清除任务历史", "Clear task history"),
                                t("清除", "Clear"),
                                5.,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                crate::task_history::clear();
                                this.sidebar.task_history_open = false;
                                cx.notify();
                            })),
                        ),
                )
            });

        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(header)
            .when(expanded, |section| {
                section.children(history.iter().enumerate().map(|(idx, entry)| {
                    let first_url = entry.urls.first().map(|u| u.url.clone());
                    let age =
                        crate::task_history::format_relative_age(entry.finished_at_ms, now_ms, zh);
                    let title = entry.title.clone();
                    div()
                        .id(ElementId::NamedInteger(
                            "task-history-item".into(),
                            idx as u64,
                        ))
                        .role(Role::Button)
                        .aria_label(title.clone())
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .px(px(8.))
                        .rounded_full()
                        .text_xs()
                        .text_color(rgba(colors().text_dim))
                        .when(first_url.is_some(), |row| {
                            row.cursor_pointer().hover(|style| {
                                style
                                    .bg(rgba(colors().glass_hover))
                                    .text_color(rgba(colors().text))
                            })
                        })
                        .when_some(first_url, |row, url| {
                            row.on_click(cx.listener(move |this, _, window, cx| {
                                this.open_tab(url.clone(), window, cx);
                            }))
                        })
                        .child(icon("history", rgba(colors().text_faint)))
                        .child(div().flex_1().min_w_0().truncate().child(title))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.))
                                .text_color(rgba(colors().text_faint))
                                .child(age),
                        )
                }))
            })
    }

    /// Bottom-anchored, collapsed-by-default Recent footer: expands on click
    /// (or while filtering) to show up to 5 records alongside a `Clear` button,
    /// and hides completely when empty.
    pub(super) fn render_recent_records(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let records = self.collect_recent_candidates(true, 5, cx);
        if records.is_empty() {
            return None;
        }
        let filtering = !self.sidebar.sidebar_filter.trim().is_empty();
        let expanded = self.sidebar.recent_open || filtering;
        let count = records.len();

        let header = div()
            .h(px(26.))
            .px(px(6.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .child(
                div()
                    .id("recent-records-toggle")
                    .role(Role::Button)
                    .aria_label(t("展开或收起最近记录", "Toggle recent records"))
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(4.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(colors().glass_hover))
                            .text_color(rgba(colors().text_dim))
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sidebar.recent_open = !this.sidebar.recent_open;
                        cx.notify();
                    }))
                    .child(icon(
                        if expanded {
                            "chevron-down"
                        } else {
                            "chevron-right"
                        },
                        rgba(colors().text_faint),
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgba(colors().text_faint))
                            .child(tf(
                                || format!("最近记录（{count}）"),
                                || format!("Recent ({count})"),
                            )),
                    ),
            )
            .when(expanded, |row| {
                row.child(
                    sidebar_footer_pill(
                        "recent-records-clear",
                        t("清除最近记录", "Clear recent records"),
                        t("清除", "Clear"),
                        6.,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.clear_recent_records(cx);
                    })),
                )
            });

        Some(
            div()
                .flex()
                .flex_col()
                .flex_shrink_0()
                .gap(px(2.))
                .pt(px(6.))
                .border_t_1()
                .border_color(rgba(colors().stroke))
                .child(header)
                .when(expanded, |section| {
                    section.children(records.into_iter().enumerate().map(|(idx, (url, title))| {
                        let open_url = url.clone();
                        div()
                            .id(ElementId::NamedInteger("recent-record".into(), idx as u64))
                            .role(Role::Button)
                            .aria_label(title.clone())
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .h(px(28.))
                            .px(px(8.))
                            .rounded_full()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgba(colors().text_dim))
                            .hover(|style| {
                                style
                                    .bg(rgba(colors().glass_hover))
                                    .text_color(rgba(colors().text))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_tab(open_url.clone(), window, cx);
                            }))
                            .child(icon("world", rgba(colors().text_faint)))
                            .child(div().flex_1().min_w_0().truncate().child(title))
                    }))
                })
                .into_any_element(),
        )
    }

    /// The current space: its pinned tabs, a divider that clears Today,
    /// Today's tabs, and the `+` pill button.
    pub(super) fn render_space_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let today = &self.tabs()[self.pinned_count()..];
        let shown_pins = self.pin_rows();
        let offset = self.space_offset();
        let query = self.sidebar.sidebar_filter.trim().to_lowercase();
        let filtering = !query.is_empty();
        let tab_matches = |tab: &Tab, cx: &App| {
            super::tabs::tab_matches_query(&tab.label(cx), &tab.url(cx), &query)
        };
        let row_matches = |tab: &Tab, cx: &App| {
            !filtering
                || tab_matches(tab, cx)
                || self
                    .row_partner(tab.id)
                    .and_then(|id| self.tabs().iter().find(|tab| tab.id == id))
                    .is_some_and(|partner| tab_matches(partner, cx))
        };
        let can_clear = !self.clearable_today_tab_ids(cx).is_empty();
        let has_matching_tabs = !filtering
            || self.tabs()[..self.pinned_count()]
                .iter()
                .any(|tab| self.has_own_row(tab.id) && row_matches(tab, cx))
            || today
                .iter()
                .any(|tab| self.has_own_row(tab.id) && row_matches(tab, cx));
        let empty_filter_results = if filtering && !has_matching_tabs {
            let has_matching_tasks = self
                .active_agent_tasks()
                .iter()
                .any(|task| task_matches_query(task, &query))
                || (!self.is_private()
                    && crate::task_history::current()
                        .recent(5)
                        .iter()
                        .any(|entry| task_history_matches_query(entry, &query)));
            let has_matching_recent = !self.collect_recent_candidates(true, 1, cx).is_empty();
            should_show_empty_filter_state(
                filtering,
                has_matching_tabs,
                has_matching_tasks,
                has_matching_recent,
            )
        } else {
            false
        };

        let tabs = div()
            .id("space-tabs")
            .role(Role::TabList)
            .aria_label(t("标签页", "Tabs"))
            .overflow_y_scroll()
            .relative()
            .left(px(offset))
            .opacity((1. - offset.abs() / 160.).clamp(0.25, 1.))
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap(px(2.))
            // Above the first pin, a place to drop a tab while one is dragged.
            // It lies over the rows' edge and takes no room of its own: the
            // list stays where it is when a drag begins.
            .when(cx.has_active_drag(), |this| {
                this.child(Self::edge_drop_zone(DropSlot::PinnedStart, 0., cx))
            })
            .when(!filtering, |this| {
                this.children(self.render_pin_rows(&shown_pins, cx))
            })
            .when(filtering, |this| {
                this.children(self.tabs()[..self.pinned_count()].iter().filter_map(|tab| {
                    if self.has_own_row(tab.id) && row_matches(tab, cx) {
                        Some(self.render_tab_row(tab, cx))
                    } else {
                        None
                    }
                }))
            })
            // Below every folder, a tab can drop back out of them.
            .when(cx.has_active_drag() && !shown_pins.is_empty(), |this| {
                this.child(Self::edge_drop_zone(DropSlot::PinnedEnd, -5., cx))
            })
            // While a tab is dragged there is somewhere to drop it to pin it,
            // even with nothing pinned yet or the pins folded away.
            .when(
                shown_pins.is_empty() && self.dragging_tab.is_some(),
                |this| {
                    this.child(Self::tab_drop_zone(
                        div()
                            .flex()
                            .items_center()
                            .h(px(SIDEBAR_ROW_HEIGHT))
                            .px_2()
                            .rounded(px(SIDEBAR_ROW_RADIUS))
                            .border_1()
                            .border_color(rgba(colors().stroke))
                            .text_xs()
                            .text_color(rgba(colors().text_faint))
                            .child(t("拖放到此处以固定", "Drop here to pin")),
                        DropSlot::PinnedStart,
                        cx,
                    ))
                },
            )
            .when(
                !shown_pins.is_empty() || today.iter().any(|tab| Some(tab.id) != self.active),
                |this| {
                    this.child(Self::tab_drop_zone(
                        // The tab showing stays, so it alone is nothing to clear.
                        self.render_today_divider(can_clear, cx),
                        DropSlot::TodayStart,
                        cx,
                    ))
                },
            )
            .children(today.iter().filter_map(|tab| {
                if self.has_own_row(tab.id) && row_matches(tab, cx) {
                    Some(self.render_tab_row(tab, cx))
                } else {
                    None
                }
            }))
            .when(empty_filter_results, |this| {
                this.child(
                    div()
                        .id("sidebar-filter-empty")
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .px(px(12.))
                        .py(px(20.))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .child(div().text_center().child(t(
                            "没有匹配的标签页或历史记录",
                            "No matching tabs or history",
                        )))
                        .child(
                            div()
                                .id("sidebar-filter-empty-clear")
                                .role(Role::Button)
                                .aria_label(t("清空筛选条件", "Clear filter"))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded_full()
                                .bg(rgba(colors().glass))
                                .border_1()
                                .border_color(rgba(colors().stroke))
                                .text_xs()
                                .text_color(rgba(colors().text_dim))
                                .cursor_pointer()
                                .hover(|style| {
                                    style
                                        .bg(rgba(colors().glass_hover))
                                        .text_color(rgba(colors().text))
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.clear_sidebar_filter_query(cx);
                                }))
                                .child(t("清空筛选条件", "Clear filter")),
                        ),
                )
            })
            // Directly below open tabs: full-width rounded `+` pill button.
            .child(Self::tab_drop_zone(
                div()
                    .id("new-tab")
                    .role(Role::Button)
                    .aria_label(t("新建标签页", "New Tab"))
                    .mt(px(4.))
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .h(px(SIDEBAR_ROW_HEIGHT))
                    .rounded(px(SIDEBAR_ROW_RADIUS))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .text_sm()
                    .text_color(rgba(colors().text_dim))
                    .cursor_pointer()
                    .hover(|style| {
                        style
                            .bg(rgba(colors().glass_hover))
                            .border_color(rgba(colors().stroke))
                            .text_color(rgba(colors().text))
                    })
                    .active(|style| style.bg(rgba(colors().glass_active)))
                    .on_click(cx.listener(|this, _, window, cx| this.open_new_tab_home(window, cx)))
                    .child(icon("plus", rgba(colors().text_dim))),
                DropSlot::TodayEnd,
                cx,
            ))
            .child(Self::tab_drop_zone(
                div()
                    .flex_1()
                    .min_h(px(12.))
                    .on_mouse_down(MouseButton::Left, window_drag_handle),
                DropSlot::TodayEnd,
                cx,
            ));
        // The swipe is heard by a frame that stays put. Heard by the tabs
        // themselves, they slid out from under the pointer mid-swipe and never
        // learned that the fingers had lifted.
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .on_scroll_wheel(cx.listener(Self::on_sidebar_scroll))
            .child(tabs)
    }

    /// The line between pinned tabs and Today, with Arc's button that clears
    /// Today.
    pub(super) fn render_today_divider(&self, can_clear: bool, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .gap_2()
            .h(px(22.))
            .my_1()
            .px_2()
            .child(div().flex_1().h(px(1.)).bg(rgba(colors().stroke)))
            .when(can_clear, |row| {
                row.child(
                    div()
                        .id("clear-today")
                        .role(Role::Button)
                        .aria_label(t("清除今日标签页", "Clear Today's Tabs"))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .text_xs()
                        .text_color(rgba(colors().text_faint))
                        .cursor_pointer()
                        .hover(|style| {
                            style
                                .bg(rgba(colors().glass_hover))
                                .text_color(rgba(colors().text))
                        })
                        .on_click(
                            cx.listener(|this, _, window, cx| this.clear_unpinned(window, cx)),
                        )
                        .child(t("↓ 清除", "↓ Clear")),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browser::closed_tabs::{CloseId, ClosedEntry};
    use std::collections::HashSet;

    #[test]
    fn recent_filter_merges_closed_archive_history_and_deduplicates_open_tabs() {
        let closed = vec![
            ClosedEntry {
                close_id: CloseId(1),
                url: "https://example.com/open".to_string(),
                title: "Already Open".to_string(),
            },
            ClosedEntry {
                close_id: CloseId(2),
                url: "https://docs.rs/gpui".to_string(),
                title: "GPUI Docs".to_string(),
            },
        ];
        let archived = vec![
            (
                "https://docs.rs/gpui".to_string(),
                "Duplicate GPUI".to_string(),
            ),
            (
                "https://rust-lang.org/gpui-guide".to_string(),
                "Rust Guide".to_string(),
            ),
        ];
        let history = vec![
            (
                "https://github.com/zed-industries/zed".to_string(),
                "Zed Repo gpui".to_string(),
            ),
            (
                "https://news.ycombinator.com".to_string(),
                "Hacker News".to_string(),
            ),
        ];
        let mut open_tabs: HashSet<String> = ["https://example.com/open".to_string()].into();
        let cleared = BoundedUrlSet::default();

        let results = collect_recent_candidates_from_sources(
            false,
            &closed,
            archived,
            history,
            &mut open_tabs,
            &cleared,
            Some("gpui"),
            5,
        );
        assert_eq!(
            results,
            vec![
                ("https://docs.rs/gpui".to_string(), "GPUI Docs".to_string()),
                (
                    "https://rust-lang.org/gpui-guide".to_string(),
                    "Rust Guide".to_string()
                ),
                (
                    "https://github.com/zed-industries/zed".to_string(),
                    "Zed Repo gpui".to_string()
                ),
            ]
        );
    }

    #[test]
    fn recent_filter_private_space_excludes_archive_and_history() {
        let closed = vec![ClosedEntry {
            close_id: CloseId(3),
            url: "https://private.example/gpui".to_string(),
            title: "Private Closed".to_string(),
        }];
        let archived = vec![(
            "https://archive.example/gpui".to_string(),
            "Archived".to_string(),
        )];
        let history = vec![(
            "https://history.example/gpui".to_string(),
            "History".to_string(),
        )];
        let mut open_tabs = HashSet::new();
        let cleared = BoundedUrlSet::default();

        let results = collect_recent_candidates_from_sources(
            true,
            &closed,
            archived,
            history,
            &mut open_tabs,
            &cleared,
            Some("gpui"),
            5,
        );
        assert_eq!(
            results,
            vec![(
                "https://private.example/gpui".to_string(),
                "Private Closed".to_string()
            )]
        );
    }

    #[test]
    fn empty_filter_state_only_shows_when_filtering_and_all_sources_empty() {
        assert!(!should_show_empty_filter_state(false, false, false, false));
        assert!(!should_show_empty_filter_state(true, true, false, false));
        assert!(!should_show_empty_filter_state(true, false, true, false));
        assert!(!should_show_empty_filter_state(true, false, false, true));
        assert!(should_show_empty_filter_state(true, false, false, false));
    }

    #[test]
    fn space_switch_resets_sidebar_filter_state() {
        let mut input = Some("input-handle");
        let mut query = "rust".to_string();
        assert!(reset_sidebar_filter_state(&mut input, &mut query));
        assert!(input.is_none());
        assert!(query.is_empty());

        let mut no_input: Option<()> = None;
        let mut empty_query = String::new();
        assert!(!reset_sidebar_filter_state(&mut no_input, &mut empty_query));
    }

    #[test]
    fn sidebar_filter_clear_label_distinguishes_clear_and_close() {
        assert_eq!(
            sidebar_filter_clear_label(true),
            t("清空筛选条件", "Clear filter")
        );
        assert_eq!(
            sidebar_filter_clear_label(false),
            t("关闭筛选", "Close filter")
        );
    }

    fn filter_action(key: &str, query: Option<&str>) -> Option<FilterAction> {
        sidebar_filter_action(
            &gpui::Keystroke::parse(key).unwrap(),
            query,
            [
                (1, "Kyoto".into(), "https://example.test/trip".into()),
                (2, "Osaka".into(), "https://example.test/train".into()),
            ]
            .into_iter(),
        )
    }

    #[test]
    fn sidebar_filter_enter_requires_one_matching_open_tab() {
        assert_eq!(
            filter_action("enter", Some(" kyOTO ")),
            Some(FilterAction::Activate(1))
        );
        assert_eq!(
            filter_action("enter", Some("/train")),
            Some(FilterAction::Activate(2))
        );
        for query in ["", "  ", "example", "Tokyo"] {
            assert_eq!(
                filter_action("enter", Some(query)),
                Some(FilterAction::KeepOpen)
            );
        }
        assert_eq!(
            filter_action("cmd-enter", Some("Kyoto")),
            Some(FilterAction::KeepOpen)
        );
    }

    #[test]
    fn sidebar_filter_leaves_composition_to_the_input_method() {
        assert_eq!(filter_action("escape", None), None);
        assert_eq!(filter_action("enter", None), None);
        assert_eq!(filter_action("left", Some("Osaka")), None);
        assert_eq!(
            filter_action("escape", Some("Osaka")),
            Some(FilterAction::Close)
        );
    }
}
