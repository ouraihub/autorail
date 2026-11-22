//! Bottom terminal panel (04 §5, §9.2): workspace-scoped tabs over real PTYs. The PTY lives in
//! `TerminalService`; this view keeps a `lumakit_term` grid, paints it with the theme's ANSI
//! palette through `lumakit_term_view` and sends keys / IME text. Replay and live output are
//! joined by byte offset, never duplicated.
//! Not supported: mouse reporting, drag selection, OSC clipboard, images.

mod input_handler;
mod screen;
mod session;
#[cfg(test)]
mod tests;

use std::{
    ops::Range,
    sync::{Arc, Mutex, PoisonError},
};

use gpui_kit::{
    App, Bounds, Context, ElementInputHandler, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Render,
    ScrollEvent, Styled as _, Subscription, Window,
    assets::IconName,
    base::{h_flex, v_flex},
    canvas, div,
    prelude::FluentBuilder as _,
    px,
};
use lumakit_term::TermHandle;
use thinkrail_core::{GridSize, Shell, TerminalRuntimeId, TerminalTab, WorkspaceId};
use thinkrail_ui::{
    TerminalFont, ThinkrailTheme,
    components::{IconButton, Tab, TabStrip, label},
    metrics::{space, text},
};

use crate::{
    state::{AppEvent, AppState},
    strings::terminal as s,
};

const HISTORY: usize = 10_000;
const DEFAULT_SIZE: GridSize = GridSize {
    cols: 120,
    rows: 30,
};

#[cfg(windows)]
const SHELL: Shell = Shell::PowerShell;
#[cfg(not(windows))]
const SHELL: Shell = Shell::Bash;

/// Replies the emulator owes the shell (DA, DSR cursor reports). The grid collects them while
/// it parses; the panel writes live-output replies to the PTY afterwards and drops replies to
/// replayed history, whose shell asked long ago.
#[derive(Debug, Default)]
struct Replies(Mutex<Vec<u8>>);

impl Replies {
    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl lumakit_term::PtyWriter for Replies {
    fn write(&self, bytes: &[u8]) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
    }
}

fn grid(size: GridSize) -> lumakit_term::GridSize {
    lumakit_term::GridSize {
        cols: size.cols.max(1),
        rows: size.rows.max(1),
    }
}

fn term(size: GridSize, replies: &Arc<Replies>) -> TermHandle {
    TermHandle::new(
        grid(size),
        HISTORY,
        replies.clone(),
        Arc::new(lumakit_term::NullSink),
    )
}

enum Link {
    Detached,
    Attaching,
    Attached {
        runtime: TerminalRuntimeId,
        offset: u64,
    },
    Exited(Option<u32>),
}

pub struct TerminalPanel {
    state: Entity<AppState>,
    focus: FocusHandle,
    workspace: Option<WorkspaceId>,
    tabs: Vec<TerminalTab>,
    selected: Option<String>,
    link: Link,
    /// Bumped on every attach/workspace change; late results for an older attempt are dropped.
    attempt: u64,
    term: TermHandle,
    replies: Arc<Replies>,
    size: GridSize,
    truncated: bool,
    composition: String,
    composition_selection: Range<usize>,
    bounds: Option<Bounds<Pixels>>,
    /// The code font and its measured cell, re-measured on every layout pass (A11).
    font: TerminalFont,
    cell_width: f32,
    line_height: f32,
    _subscriptions: Vec<Subscription>,
}

impl TerminalPanel {
    pub fn new(state: Entity<AppState>, _: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![cx.subscribe(&state, |this, state, event: &AppEvent, cx| {
            let workspace = state.read(cx).workspace.clone();
            if *event == AppEvent::Workspace || workspace != this.workspace {
                this.set_workspace(workspace, cx);
            }
        })];
        let workspace = state.read(cx).workspace.clone();
        let font = TerminalFont::measure(cx);
        let replies = Arc::new(Replies::default());
        let mut panel = Self {
            state,
            focus: cx.focus_handle(),
            workspace: None,
            tabs: Vec::new(),
            selected: None,
            link: Link::Detached,
            attempt: 0,
            term: term(DEFAULT_SIZE, &replies),
            replies,
            size: DEFAULT_SIZE,
            truncated: false,
            composition: String::new(),
            composition_selection: 0..0,
            bounds: None,
            cell_width: f32::from(font.cell_width),
            line_height: f32::from(font.line_height),
            font,
            _subscriptions: subscriptions,
        };
        panel.set_workspace(workspace, cx);
        panel
    }

    fn report(&self, error: &thinkrail_core::Error, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| state.report(error, cx));
    }
}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = ThinkrailTheme::global(cx);
        let r = theme.roles;
        let mut strip = TabStrip::new();
        for tab in &self.tabs {
            let (select, close) = (tab.tab_key.clone(), tab.tab_key.clone());
            strip = strip.tab(
                Tab::new(format!("term-tab-{}", tab.tab_key), tab.title.clone())
                    .icon(IconName::SquareTerminal)
                    .active(self.selected.as_ref() == Some(&tab.tab_key))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.attach(select.clone(), cx);
                        window.focus(&this.focus, cx);
                    }))
                    .on_close(cx.listener(move |this, _, _, cx| this.close(close.clone(), cx))),
            );
        }
        let can_reconnect =
            self.selected.is_some() && matches!(self.link, Link::Detached | Link::Exited(_));
        let strip = strip
            .action(
                IconButton::new("term-new", IconName::Plus)
                    .tooltip(s::NEW)
                    .disabled(self.workspace.is_none())
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.create(cx);
                        window.focus(&this.focus, cx);
                    })),
            )
            .action(
                IconButton::new("term-reconnect", IconName::RefreshCw)
                    .tooltip(s::RECONNECT)
                    .disabled(!can_reconnect)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(key) = this.selected.clone() {
                            this.attach(key, cx);
                            window.focus(&this.focus, cx);
                        }
                    })),
            );
        let layout_entity = cx.entity();
        let paint_entity = cx.entity();
        let screen = canvas(
            move |bounds, _, cx| {
                let font = TerminalFont::measure(cx);
                layout_entity.update(cx, |this, cx| this.layout(bounds, font, cx));
            },
            move |bounds, _, window, cx| {
                let focus = paint_entity.read(cx).focus.clone();
                window.handle_input(
                    &focus,
                    ElementInputHandler::new(bounds, paint_entity.clone()),
                    cx,
                );
                paint_entity.update(cx, |this, cx| this.paint_screen(window, cx));
            },
        )
        .size_full();
        let line_height = self.line_height;
        v_flex()
            .size_full()
            .bg(r.container_terminal_bg)
            .text_color(r.text_default)
            .border_t_1()
            .border_color(r.border_muted)
            .child(strip)
            .child(
                div()
                    .id("terminal-screen")
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .px(space::S8)
                    .py(space::S4)
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| window.focus(&this.focus, cx)),
                    )
                    .on_key_down(cx.listener(Self::key_down))
                    .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                        let delta =
                            f32::from(event.delta.pixel_delta(px(line_height)).y) / line_height;
                        if delta.abs() > 0.05 {
                            this.scroll(
                                if delta > 0. {
                                    delta.ceil() as isize
                                } else {
                                    delta.floor() as isize
                                },
                                cx,
                            );
                        }
                        cx.stop_propagation();
                    }))
                    .child(screen),
            )
            .child(
                h_flex().px(space::S8).py(space::S2).child(
                    label(text::METADATA, self.status_line())
                        .text_color(r.text_subtle)
                        .truncate(),
                ),
            )
            .when(self.workspace.is_none(), |d| {
                d.child(
                    label(text::METADATA, s::NO_WORKSPACE)
                        .p(space::S8)
                        .text_color(r.text_subtle),
                )
            })
    }
}
