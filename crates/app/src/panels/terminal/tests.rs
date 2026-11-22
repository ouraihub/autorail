//! Theme palette mapping and the panel's tab lifecycle. Grid behaviour (wide cells, colours,
//! alternate screen, scrollback) is covered by `lumakit_term`.

use std::sync::Arc;

use gpui_kit::{AppContext as _, ElementId, TestAppContext, test::TestWindowExt as _};
use lumakit_term::SnapshotRgba;
use thinkrail_core::TerminalTab;
use thinkrail_ui::ThinkrailTheme;

use super::{Link, TerminalPanel, screen::palette};
use crate::testing;

#[gpui_kit::test]
fn palette_follows_the_theme_and_hides_the_cursor_without_a_shell(cx: &mut TestAppContext) {
    let (_fixture, _panel) = testing::open(cx, TerminalPanel::new);
    cx.update(|cx| {
        let theme = ThinkrailTheme::global(cx);
        let byte = |v: f32| (v * 255.).round() as u8;
        let red = theme.ansi.red;
        let live = palette(theme, true);
        assert_eq!(
            live.ansi[1],
            SnapshotRgba::new(byte(red.r), byte(red.g), byte(red.b), byte(red.a))
        );
        assert_eq!(live.cursor.a, byte(theme.roles.primary.a));
        assert_eq!(palette(theme, false).cursor.a, 0);
    });
}

#[gpui_kit::test]
fn closing_the_shown_tab_clears_its_screen(cx: &mut TestAppContext) {
    let (fixture, panel) = testing::open(cx, TerminalPanel::new);
    cx.update(|cx| {
        panel.update(cx, |panel, cx| {
            let workspace = thinkrail_core::WorkspaceId::from("ws");
            panel.workspace = Some(workspace.clone());
            panel.tabs = vec![TerminalTab {
                workspace,
                tab_key: "t1".into(),
                title: "终端 1".into(),
                runtime: None,
            }];
            panel.selected = Some("t1".into());
            panel.link = Link::Attached {
                runtime: "rt".into(),
                offset: 0,
            };
            panel
                .term
                .advance(b"PS C:\\> echo LEFTOVER\r\nLEFTOVER\r\n");
            panel.truncated = true;
            cx.notify();
        });
    });

    let close = ElementId::NamedChild(Arc::new("term-tab-t1".into()), "close".into());
    cx.update_window(fixture.window, |_, window, cx| {
        window.render_frame(cx);
        window.click(close, cx);
    })
    .unwrap();

    cx.update(|cx| {
        let panel = panel.read(cx);
        assert!(panel.tabs.is_empty());
        assert_eq!(panel.selected, None);
        assert!(matches!(panel.link, Link::Detached));
        assert_eq!(panel.term.screen_text().trim(), "");
        assert!(!panel.truncated);
    });
}
