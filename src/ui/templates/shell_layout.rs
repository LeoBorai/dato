//! The shell's screen: a header line, a footer line, and between them the
//! editor and the console side by side over the results. The panel with the
//! focus is the wide one.

use ratatui::layout::{Constraint, Layout, Rect};

use crate::ui::atoms::Panel;

/// Share of the body the top row takes, in percent, while the editor or the
/// console is focused.
const TOP_SHARE: u16 = 80;
/// And while the results are focused, which gives them 80%.
const TOP_SHARE_RESULTS: u16 = 20;
/// Width of the panel that has the focus, in percent of the top row; with the
/// results focused, the editor and the console split it evenly.
const ACTIVE_SHARE: u16 = 70;
const EVEN_SHARE: u16 = 50;

/// Where each part goes. `console` and `results` are `None` while the editor
/// has the whole body.
pub struct ShellAreas {
    pub header: Rect,
    pub editor: Rect,
    pub console: Option<Rect>,
    pub results: Option<Rect>,
    pub footer: Rect,
}

pub fn shell_layout(area: Rect, focus: Panel, fullscreen: bool) -> ShellAreas {
    let [header, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(area);
    if fullscreen {
        return ShellAreas {
            header,
            editor: body,
            console: None,
            results: None,
            footer,
        };
    }
    let percent = match focus {
        Panel::Results => TOP_SHARE_RESULTS,
        Panel::Editor | Panel::Console => TOP_SHARE,
    };
    let share = (body.height * percent / 100)
        .max(3)
        .min(body.height.saturating_sub(3));
    let [top, results] =
        Layout::vertical([Constraint::Length(share), Constraint::Min(1)]).areas(body);
    let editor_share = match focus {
        Panel::Editor => ACTIVE_SHARE,
        Panel::Console => 100 - ACTIVE_SHARE,
        Panel::Results => EVEN_SHARE,
    };
    let [editor, console] = Layout::horizontal([
        Constraint::Percentage(editor_share),
        Constraint::Percentage(100 - editor_share),
    ])
    .areas(top);
    ShellAreas {
        header,
        editor,
        console: Some(console),
        results: Some(results),
        footer,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_focused_panel_is_the_wide_one() {
        let screen = Rect::new(0, 0, 100, 40);
        let a = shell_layout(screen, Panel::Editor, false);
        assert!(a.editor.width > a.console.unwrap().width);
        let a = shell_layout(screen, Panel::Console, false);
        assert!(a.editor.width < a.console.unwrap().width);
        let a = shell_layout(screen, Panel::Results, false);
        assert_eq!(a.editor.width, a.console.unwrap().width);
        assert!(a.results.unwrap().height > a.editor.height);
    }

    #[test]
    fn the_focused_row_takes_most_of_the_body() {
        let screen = Rect::new(0, 0, 100, 40);
        for focus in [Panel::Editor, Panel::Console] {
            let a = shell_layout(screen, focus, false);
            assert!(a.editor.height > a.results.unwrap().height);
            assert_eq!(a.editor.height, 30);
        }
        let a = shell_layout(screen, Panel::Results, false);
        assert_eq!(a.results.unwrap().height, 31);
    }

    #[test]
    fn fullscreen_gives_the_editor_the_body() {
        let a = shell_layout(Rect::new(0, 0, 100, 40), Panel::Editor, true);
        assert!(a.console.is_none() && a.results.is_none());
        assert_eq!(a.editor.height, 38);
    }
}
