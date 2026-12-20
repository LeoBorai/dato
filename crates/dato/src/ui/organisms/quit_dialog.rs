//! The question after a first Ctrl-C.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

pub fn draw_quit_dialog(f: &mut Frame) {
    let screen = f.area();
    let width = 46.min(screen.width);
    let height = 7.min(screen.height);
    let rect = Rect::new(
        screen.x + (screen.width - width) / 2,
        screen.y + (screen.height - height) / 2,
        width,
        height,
    );
    let dim = Style::default().fg(Color::DarkGray);
    let lines = vec![
        Line::from("Close dato and disconnect?")
            .style(Style::default().add_modifier(Modifier::BOLD)),
        Line::default(),
        Line::from("Enter  close and disconnect"),
        Line::from("Esc    keep working"),
        Line::styled("Ctrl-C force quit, dropping the connection", dim),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow))
        .title(" Quit ");
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new(lines).block(block), rect);
}
