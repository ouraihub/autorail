//! Grid rendering through `lumakit_term_view`: theme palette, viewport size, scrollback, status.

use gpui_kit::{App, Bounds, Context, Pixels, Rgba, Window, point, px, size};
use lumakit_term::{Palette, SnapshotRgba};
use lumakit_term_view::{Metrics, Overlays, paint_frame};
use thinkrail_core::GridSize;
use thinkrail_ui::{TerminalFont, ThinkrailTheme};

use super::{Link, TerminalPanel, grid};
use crate::strings::terminal as s;

fn rgba(c: Rgba) -> SnapshotRgba {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    SnapshotRgba::new(byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

/// The theme's terminal colours: ANSI 0–15, default fg/bg, cursor and selection. Indices
/// 16–255 (xterm cube and gray ramp) are fixed and resolved by `lumakit_term`.
pub(super) fn palette(theme: &ThinkrailTheme, cursor: bool) -> Palette {
    let r = theme.roles;
    Palette {
        foreground: rgba(r.text_default),
        background: rgba(r.container_terminal_bg),
        cursor: if cursor {
            rgba(r.primary)
        } else {
            SnapshotRgba::new(0, 0, 0, 0)
        },
        selection: rgba(r.selection_bg),
        ansi: theme.ansi.colors().map(rgba),
    }
}

impl TerminalPanel {
    /// Takes this pass's font and cell; a changed cell (font or code size) recomputes the grid
    /// like a resize does, and the PTY follows.
    pub(super) fn layout(
        &mut self,
        bounds: Bounds<Pixels>,
        font: TerminalFont,
        cx: &mut Context<Self>,
    ) {
        self.bounds = Some(bounds);
        self.cell_width = f32::from(font.cell_width);
        self.line_height = f32::from(font.line_height);
        if self.font != font {
            self.font = font;
            cx.notify();
        }
        let cols = ((f32::from(bounds.size.width) / self.cell_width).floor() as u16).clamp(2, 500);
        let rows =
            ((f32::from(bounds.size.height) / self.line_height).floor() as u16).clamp(1, 300);
        if self.size.cols != cols || self.size.rows != rows {
            self.size = GridSize { cols, rows };
            self.term.resize(grid(self.size));
            if matches!(self.link, Link::Attached { .. }) {
                self.resize(cx);
            }
            cx.notify();
        }
    }

    /// Moves the viewport `delta` rows into history (positive = older); the alternate screen has
    /// none, so it stays put.
    pub(super) fn scroll(&mut self, delta: isize, cx: &mut Context<Self>) {
        let delta = i32::try_from(delta).unwrap_or(if delta > 0 { i32::MAX } else { i32::MIN });
        self.term.scroll(delta);
        cx.notify();
    }

    /// The live cursor cell, for IME candidate placement.
    pub(super) fn cursor_bounds(&self) -> Option<Bounds<Pixels>> {
        let bounds = self.bounds?;
        let (row, col) = self.term.cursor_position();
        let origin = bounds.origin
            + point(
                px(col as f32 * self.cell_width),
                px(row as f32 * self.line_height),
            );
        Some(Bounds::new(
            origin,
            size(px(self.cell_width), px(self.line_height)),
        ))
    }

    pub(super) fn paint_screen(&self, window: &mut Window, cx: &mut App) {
        let Some(bounds) = self.bounds else { return };
        let palette = palette(ThinkrailTheme::global(cx), self.runtime().is_some());
        let metrics = Metrics {
            cell_width: self.cell_width,
            line_height: self.line_height,
            font_size: self.font.size,
            font: self.font.font.clone(),
            symbols: None,
        };
        self.term.take_dirty();
        let frame = self.term.snapshot(&palette);
        paint_frame(
            &frame,
            bounds,
            &metrics,
            &palette,
            &self.composition,
            self.focus.is_focused(window),
            &Overlays::default(),
            window,
            cx,
        );
    }

    pub(super) fn status_line(&self) -> String {
        let state = match &self.link {
            Link::Detached if self.tabs.is_empty() => s::NO_TABS.to_owned(),
            Link::Detached => s::DETACHED.to_owned(),
            Link::Attaching => s::ATTACHING.to_owned(),
            Link::Attached { .. } => format!("{}×{}", self.size.cols, self.size.rows),
            Link::Exited(code) => {
                format!(
                    "{}（{} {}）",
                    s::EXITED,
                    s::EXIT_CODE,
                    code.map_or_else(|| "?".to_owned(), |c| c.to_string())
                )
            }
        };
        let truncated = if self.truncated {
            format!(" · {}", s::TRUNCATED)
        } else {
            String::new()
        };
        format!("{state}{truncated} · {}", s::COPY_HINT)
    }
}
