//! The window keeps its focused strip in Workspace::tabs so the toolbar and tab commands always act on it (issue 84).
use super::*;
use crate::settings::{SavedPaneTabs, SessionPane};

pub(super) struct OtherStrip {
    tabs: Vec<Tab>,
    active: usize,
    pub(super) right_focused: bool,
    pub(super) collapsed: bool,
}

impl Tab {
    fn single(view: Entity<FolderView>) -> Self {
        Self { left: view, right: None, right_active: false }
    }
}

impl Workspace {
    pub(super) fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.tabs.iter().chain(self.other_strip.iter().flat_map(|strip| strip.tabs.iter()))
    }

    pub(super) fn independent(&self) -> bool {
        self.other_strip.as_ref().is_some_and(|strip| !strip.collapsed)
    }

    pub(super) fn is_split(&self) -> bool {
        self.independent() || self.tabs[self.active].right.is_some()
    }

    pub(super) fn right_focused(&self) -> bool {
        self.other_strip.as_ref().map_or(self.tabs[self.active].right_active, |strip| strip.right_focused)
    }

    pub(super) fn strip(&self, right: bool) -> (&[Tab], usize) {
        if let Some(other) = &self.other_strip && other.right_focused != right {
            (&other.tabs, other.active)
        } else {
            (&self.tabs, self.active)
        }
    }

    pub(super) fn swap_strips(&mut self) {
        let other = self.other_strip.as_mut().unwrap();
        std::mem::swap(&mut self.tabs, &mut other.tabs);
        std::mem::swap(&mut self.active, &mut other.active);
        other.right_focused = !other.right_focused;
        self.tab_anim = None;
        self.drag_hover_tab = None;
        self.tab_scrolled_to = None;
    }

    pub(super) fn shown_tab(&self) -> Tab {
        if self.independent() {
            let (left, l) = self.strip(false);
            let (right, r) = self.strip(true);
            Tab { left: left[l].left.clone(), right: Some(right[r].left.clone()), right_active: self.right_focused() }
        } else {
            self.tabs[self.active].clone()
        }
    }

    fn group_split_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let right_focused = self.tabs[self.active].right_active;
        let mut tabs = Vec::new();
        let mut active = 0;
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            if let Some(view) = tab.right.take() {
                if index == self.active { active = tabs.len(); }
                tabs.push(Tab::single(view));
            }
            tab.right_active = false;
        }
        if tabs.is_empty() {
            let loc = self.active_tab().read(cx).location().clone();
            tabs.push(Tab::single(self.new_view(loc, window, cx)));
        }
        self.other_strip = Some(OtherStrip { tabs, active, right_focused: false, collapsed: false });
        if right_focused { self.swap_strips(); }
        self.update_visible_tabs(cx);
        self.focus_active(window, cx);
    }

    pub(super) fn update_visible_tabs(&self, cx: &mut Context<Self>) {
        let shown = self.shown_tab();
        let dual = shown.right.is_some();
        for view in std::iter::once(shown.left).chain(shown.right) {
            view.update(cx, |v, cx| {
                v.dual = dual;
                v.ensure_loaded(cx);
            });
        }
    }

    pub(super) fn collapse_strip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.right_focused() { self.swap_strips(); }
        self.other_strip.as_mut().unwrap().collapsed = true;
        self.activate(self.active, window, cx);
    }

    fn ungroup_tabs(&mut self, cx: &mut Context<Self>) {
        if self.right_focused() { self.swap_strips(); }
        let mut other = self.other_strip.take().unwrap();
        if !other.collapsed {
            let right = other.tabs.remove(other.active);
            self.tabs[self.active].right = Some(right.left);
        }
        self.tabs.append(&mut other.tabs);
        for tab in &self.tabs {
            tab.left.update(cx, |v, _| v.dual = tab.right.is_some());
        }
        self.tab_scrolled_to = None;
        self.update_visible_tabs(cx);
    }

    pub(super) fn sync_pane_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = self.picker.is_none() && cx.global::<crate::settings::Settings>().independent_pane_tabs;
        if !enabled && self.other_strip.is_some() {
            let right = self.right_focused();
            self.ungroup_tabs(cx);
            self.tabs[self.active].right_active = right;
            self.focus_active(window, cx);
        } else if enabled && self.other_strip.is_none() && self.tabs[self.active].right.is_some() {
            self.group_split_tabs(window, cx);
        }
    }

    pub(super) fn saved_other_strip(&self, cx: &App) -> Option<SavedPaneTabs> {
        let other = self.other_strip.as_ref()?;
        let (right, active) = self.strip(true);
        Some(SavedPaneTabs {
            tabs: right.iter().map(|t| session_text(t.left.read(cx).location())).collect(),
            active, right_focused: other.right_focused, collapsed: other.collapsed,
        })
    }

    pub(super) fn restore_strips(&mut self, left: &[String], active: usize, panes: &[SessionPane], right: Option<&SavedPaneTabs>,
        window: &mut Window, cx: &mut Context<Self>) {
        let defer = right.is_some() || cx.global::<crate::settings::Settings>().independent_pane_tabs;
        for text in left {
            let view = self.make_view(session_place(text), defer, window, cx);
            self.tabs.push(Tab::single(view));
        }
        if self.tabs.is_empty() {
            let view = self.new_view(Location::Home, window, cx);
            self.tabs.push(Tab::single(view));
        }
        self.active = active.min(self.tabs.len() - 1);
        if let Some(saved) = right.filter(|s| !s.tabs.is_empty()) {
            let tabs: Vec<_> = saved.tabs.iter().map(|text| Tab::single(self.make_view(session_place(text), true, window, cx))).collect();
            let active = saved.active.min(tabs.len() - 1);
            self.other_strip = Some(OtherStrip { tabs, active, right_focused: false, collapsed: saved.collapsed });
            if saved.right_focused && !saved.collapsed { self.swap_strips(); }
        } else {
            for (ix, loc, focused) in panes_to_restore(panes, self.tabs.len()) {
                let view = self.make_view(loc, defer, window, cx);
                self.tabs[ix].right = Some(view);
                self.tabs[ix].right_active = focused;
            }
        }
        self.sync_pane_mode(window, cx);
        self.activate(self.active, window, cx);
    }

    pub(super) fn restore_front(&mut self, view: &Entity<FolderView>, window: &mut Window, cx: &mut Context<Self>) {
        let index = self.all_tabs().position(|tab| tab.view() == view);
        if let Some(index) = index {
            self.activate_window_tab(index, window, cx);
        }
    }

    /// Resolves an index from a window-wide command such as Find tab.
    pub(super) fn activate_window_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.activate(index, window, cx);
        } else {
            let index = index - self.tabs.len();
            let Some(other) = self.other_strip.as_mut().filter(|group| index < group.tabs.len()) else { return };
            other.collapsed = false;
            self.swap_strips();
            self.activate(index, window, cx);
        }
    }

    pub(super) fn bottom_tabs(&self, right: bool, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (tabs, active) = self.strip(right);
        let mut strip = h_flex().id(("pane-tab-strip", right as usize)).flex_shrink(1.).min_w_0().overflow_x_scroll()
            .track_scroll(&self.pane_scroll[right as usize]).gap_1();
        for (ix, tab) in tabs.iter().enumerate() {
            let title = tab.left.read(cx).title(cx);
            let close = div().id(("pane-tab-close", ix)).flex_none().cursor_pointer().px_1()
                .child(Icon::new(L::X).size(px(12.)))
                .on_click(cx.listener(move |ws, _, w, cx| {
                    cx.stop_propagation();
                    ws.set_active_pane(right, w, cx);
                    ws.close_tab(ix, w, cx);
                }));
            strip = strip.child(h_flex().id(("pane-tab", ix)).flex_none().max_w(px(180.)).px_2().h(px(25.)).gap_1()
                .items_center().cursor_pointer().rounded(theme::RADIUS_SM)
                .when(ix == active, |d| d.bg(p.tab_active))
                .hover(|d| d.bg(p.hover)).text_xs().text_color(if ix == active { p.text } else { p.text_secondary })
                .child(div().min_w_0().truncate().child(title)).when(ix == active, |d| d.child(close))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |ws, _, w, cx| {
                    ws.set_active_pane(right, w, cx);
                    ws.close_tab(ix, w, cx);
                }))
                .on_click(cx.listener(move |ws, _, w, cx| {
                    ws.set_active_pane(right, w, cx);
                    ws.activate(ix, w, cx);
                })));
        }
        h_flex().id(("pane-tab-row", right as usize)).w_full().flex_none().h(px(29.)).items_center().gap_1().px_1()
            .border_t_1().border_color(p.divider).child(strip)
            .child(div().id("pane-new-tab").flex_none().cursor_pointer().px_2()
                .child(Icon::new(L::Plus).size(px(15.))).hover(|d| d.bg(p.hover))
                .on_click(cx.listener(move |ws, _, w, cx| {
                    ws.set_active_pane(right, w, cx);
                    ws.open_new_tab(w, cx);
                })))
    }
}
