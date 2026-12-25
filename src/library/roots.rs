use std::{io, path::PathBuf, time::Duration};

use crossterm::event::{self, Event, KeyCode};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph},
};

use crate::theme::{Palette, rgb};

use super::collect_books;

pub struct DiscoveredRoot {
    pub path: PathBuf,
    pub selected: bool,
}

pub fn discover_roots() -> Vec<DiscoveredRoot> {
    discover_library_roots()
        .into_iter()
        .map(|path| DiscoveredRoot {
            path,
            selected: true,
        })
        .collect()
}

pub fn discover_and_print() -> io::Result<()> {
    let roots = discover_library_roots();
    println!("books · descubrimiento de bibliotecas\n");
    let mut total = 0;
    for root in roots {
        let mut files = Vec::new();
        collect_books(&root, &mut files)?;
        println!("{:>4} libros  {}", files.len(), root.display());
        total += files.len();
    }
    println!("\nTotal: {total} libros EPUB/PDF");
    Ok(())
}

pub fn discover_library_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![PathBuf::from(".")];
    };

    let candidates = [
        home.join("Documents/Books"),
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Desktop"),
        home.join("Books"),
    ];
    let mut roots = Vec::new();
    for path in candidates {
        if path.is_dir()
            && !roots
                .iter()
                .any(|r: &PathBuf| path.starts_with(r) || r.starts_with(&path))
        {
            roots.push(path);
        }
    }
    if roots.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        roots
    }
}

pub fn choose_library_roots(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    palette: &Palette,
) -> io::Result<Vec<PathBuf>> {
    let mut discovered = discover_roots();
    let mut selected = 0usize;

    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            frame.render_widget(
                Block::default().style(Style::default().bg(rgb(palette.bg)).fg(rgb(palette.fg))),
                area,
            );
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(1),
                    Constraint::Min(3),
                    Constraint::Length(1),
                ])
                .split(area);

            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(
                        " books ",
                        Style::default()
                            .fg(rgb(palette.bg))
                            .bg(rgb(palette.accent))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        "  Elige las carpetas de tu biblioteca",
                        Style::default().fg(rgb(palette.fg)),
                    ),
                ]))
                .style(Style::default().bg(rgb(palette.bar_bg))),
                chunks[0],
            );

            let items: Vec<ListItem> = discovered
                .iter()
                .enumerate()
                .map(|(index, root)| {
                    let is_sel = index == selected;
                    let marker = if is_sel { "▸ " } else { "  " };
                    let check = if root.selected { "● " } else { "○ " };
                    let style = if is_sel {
                        Style::default()
                            .bg(rgb(palette.sel_bg))
                            .fg(rgb(palette.sel_fg))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(rgb(palette.fg))
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(marker, style),
                        Span::styled(
                            check,
                            if root.selected {
                                style.fg(rgb(palette.accent))
                            } else {
                                style.fg(rgb(palette.muted))
                            },
                        ),
                        Span::styled(root.path.display().to_string(), style),
                    ]))
                })
                .collect();

            let pad = chunks[1].width.min(72);
            let list_area = ratatui::layout::Rect::new(
                chunks[1].x + chunks[1].width.saturating_sub(pad) / 2,
                chunks[1].y + 1,
                pad,
                chunks[1].height.saturating_sub(2),
            );
            frame.render_widget(
                List::new(items).block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_type(BorderType::Rounded)
                        .border_style(Style::default().fg(rgb(palette.border)))
                        .style(Style::default().bg(rgb(palette.surface))),
                ),
                list_area,
            );

            frame.render_widget(
                Paragraph::new(" Space marcar · a todas · Enter guardar · Esc cancelar ")
                    .alignment(ratatui::layout::Alignment::Center)
                    .style(
                        Style::default()
                            .bg(rgb(palette.bar_bg))
                            .fg(rgb(palette.muted)),
                    ),
                chunks[2],
            );
        })?;

        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(Vec::new()),
                    KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') if selected + 1 < discovered.len() => {
                        selected += 1;
                    }
                    KeyCode::Char(' ') => {
                        if let Some(root) = discovered.get_mut(selected) {
                            root.selected = !root.selected;
                        }
                    }
                    KeyCode::Char('a') => {
                        let all_selected = discovered.iter().all(|root| root.selected);
                        for root in &mut discovered {
                            root.selected = !all_selected;
                        }
                    }
                    KeyCode::Enter => {
                        return Ok(discovered
                            .into_iter()
                            .filter(|root| root.selected)
                            .map(|root| root.path)
                            .collect());
                    }
                    _ => {}
                }
            }
        }
    }
}
