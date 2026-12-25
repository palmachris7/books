use std::collections::HashMap;
use std::path::PathBuf;

use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
};
use ratatui_image::{Resize, StatefulImage};
use unicode_width::UnicodeWidthStr;

use crate::{
    book::{self, Format},
    config::{Progress, ViewMode},
    theme::{Palette, rgb},
};

use super::{Book, CoverLoader, Library, truncate, wrap_title};

pub struct DrawState<'a> {
    pub library: &'a Library,
    pub filtered: &'a [&'a Book],
    pub selected: usize,
    pub grid_scroll: &'a mut usize,
    pub view: ViewMode,
    pub query: &'a str,
    pub searching: bool,
    pub show_dups: bool,
    pub show_info: bool,
    pub show_help: bool,
    pub scan_complete: bool,
    pub scan_error: Option<&'a str>,
    pub hud: Option<&'a str>,
    pub progress: &'a HashMap<PathBuf, Progress>,
    pub covers: &'a CoverLoader,
    pub palette: &'a Palette,
}

pub struct DrawMetrics {
    pub cols: usize,
    pub visible_rows: usize,
    pub hit_boxes: Vec<(usize, Rect)>,
}

fn progress_badge(book: &Book, progress: &HashMap<PathBuf, Progress>) -> String {
    match progress.get(&book.path) {
        Some(p) => format!(
            "{} · {} {}",
            book.format.label(),
            book.format.short_unit(),
            p.position.chapter + 1
        ),
        None => book.format.label().to_string(),
    }
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(10);
    let h = height.min(area.height.saturating_sub(2)).max(5);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

pub fn draw(frame: &mut Frame<'_>, state: &mut DrawState<'_>) -> DrawMetrics {
    let area = frame.area();
    let palette = state.palette;
    let mut metrics = DrawMetrics {
        cols: 1,
        visible_rows: 1,
        hit_boxes: Vec::new(),
    };

    // Unified background canvas.
    frame.render_widget(
        Block::default().style(Style::default().bg(rgb(palette.bg)).fg(rgb(palette.fg))),
        area,
    );

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(1),
        ])
        .split(area);

    draw_top_bar(frame, chunks[0], state);

    let body = Rect::new(
        chunks[1].x + 1,
        chunks[1].y,
        chunks[1].width.saturating_sub(2),
        chunks[1].height,
    );

    if state.show_dups {
        draw_duplicates(frame, body, state.library, palette);
    } else if state.filtered.is_empty() {
        draw_empty_state(frame, body, state);
    } else if state.view == ViewMode::List {
        draw_list_view(frame, body, state, &mut metrics);
    } else {
        draw_grid_view(frame, body, state, &mut metrics);
    }

    draw_bottom_bar(frame, chunks[2], state);

    if state.show_info {
        if let Some(&book) = state.filtered.get(state.selected) {
            draw_inspector_modal(frame, area, book, state.progress, palette);
        }
    }
    if state.show_help {
        draw_help_modal(frame, area, palette);
    }

    metrics
}

fn draw_top_bar(frame: &mut Frame<'_>, area: Rect, state: &DrawState<'_>) {
    let palette = state.palette;
    let total = state.filtered.len();
    let mut left_spans = vec![
        Span::styled(
            " books ",
            Style::default()
                .fg(rgb(palette.bg))
                .bg(rgb(palette.accent))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  Biblioteca · {total} libro{}",
                if total == 1 { "" } else { "s" }
            ),
            Style::default().fg(rgb(palette.bar_fg)),
        ),
    ];
    let dup_count = state.library.duplicates.len();
    if dup_count > 0 {
        left_spans.push(Span::styled(
            format!(" · {dup_count} dup."),
            Style::default().fg(rgb(palette.muted)),
        ));
    }

    let (right_text, right_color) = if state.searching {
        (format!("/ {}_ ", state.query), rgb(palette.accent))
    } else if !state.query.is_empty() {
        (format!("filtro: {} ", state.query), rgb(palette.accent))
    } else if state.show_dups {
        ("duplicados · Esc volver ".to_string(), rgb(palette.accent))
    } else {
        ("/ buscar ".to_string(), rgb(palette.muted))
    };

    let left_line = Line::from(left_spans);
    let left_w = left_line.width();
    let right_w = right_text.width();
    let gap = (area.width as usize).saturating_sub(left_w + right_w);

    let mut spans = left_line.spans;
    spans.push(Span::raw(" ".repeat(gap)));
    spans.push(Span::styled(right_text, Style::default().fg(right_color)));
    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(rgb(palette.bar_bg))),
        area,
    );
}

fn draw_bottom_bar(frame: &mut Frame<'_>, area: Rect, state: &DrawState<'_>) {
    let palette = state.palette;
    let (left, left_color) = if let Some(msg) = state.hud {
        (format!(" {msg}"), rgb(palette.accent))
    } else if let Some(&book) = state.filtered.get(state.selected) {
        let info = if book.author.is_empty() {
            format!(" {}", book.title)
        } else {
            format!(" {} — {}", book.title, book.author)
        };
        (info, rgb(palette.bar_fg))
    } else {
        (" Sin selección".to_string(), rgb(palette.muted))
    };

    let right = if state.searching {
        " Enter confirmar · Esc cancelar "
    } else {
        " Enter leer · i info · g vista · v gráfico · z Zen · ? ayuda "
    };

    let max_left = (area.width as usize).saturating_sub(right.width() + 2);
    let left_clipped = truncate(&left, max_left);
    let gap = (area.width as usize).saturating_sub(left_clipped.width() + right.width());
    let line = Line::from(vec![
        Span::styled(left_clipped, Style::default().fg(left_color)),
        Span::raw(" ".repeat(gap)),
        Span::styled(right, Style::default().fg(rgb(palette.muted))),
    ]);
    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(rgb(palette.bar_bg))),
        area,
    );
}

fn draw_empty_state(frame: &mut Frame<'_>, area: Rect, state: &DrawState<'_>) {
    let palette = state.palette;
    let (msg, color) = if let Some(error) = state.scan_error {
        (
            format!("Error al escanear biblioteca: {error}"),
            rgb(palette.error),
        )
    } else if !state.scan_complete {
        ("Escaneando biblioteca…".to_string(), rgb(palette.muted))
    } else if !state.query.is_empty() {
        (
            format!("Sin libros que coincidan con «{}».", state.query),
            rgb(palette.muted),
        )
    } else {
        (
            "No se encontraron libros EPUB o PDF. Pulsa [c] para elegir carpetas.".to_string(),
            rgb(palette.muted),
        )
    };
    let y = area.y + area.height / 2;
    frame.render_widget(
        Paragraph::new(msg)
            .alignment(Alignment::Center)
            .style(Style::default().fg(color)),
        Rect::new(area.x, y, area.width, 1),
    );
}

fn draw_duplicates(frame: &mut Frame<'_>, area: Rect, library: &Library, palette: &Palette) {
    let mut lines = Vec::new();
    if library.duplicates.is_empty() {
        lines.push(ListItem::new(Span::styled(
            "  No se encontraron archivos duplicados.",
            Style::default().fg(rgb(palette.muted)),
        )));
    } else {
        for (i, group) in library.duplicates.iter().enumerate() {
            lines.push(ListItem::new(Span::styled(
                format!("Grupo {}", i + 1),
                Style::default()
                    .fg(rgb(palette.accent))
                    .add_modifier(Modifier::BOLD),
            )));
            for p in group {
                lines.push(ListItem::new(Span::styled(
                    format!("  • {}", p.display()),
                    Style::default().fg(rgb(palette.fg)),
                )));
            }
        }
    }
    let list_area = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(2),
    );
    frame.render_widget(
        List::new(lines).block(
            Block::default()
                .title(" Duplicados ")
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(rgb(palette.border)))
                .style(Style::default().bg(rgb(palette.surface))),
        ),
        list_area,
    );
}

fn draw_list_view(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &DrawState<'_>,
    metrics: &mut DrawMetrics,
) {
    let palette = state.palette;
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    let height = body.height as usize;
    let offset = state.selected.saturating_sub(height.saturating_sub(1));

    let badge_w = 13usize;
    let avail = body.width.saturating_sub(4 + badge_w as u16) as usize;
    let author_w = (avail / 3).min(24).max(10);
    let title_w = avail.saturating_sub(author_w + 2);

    let items: Vec<ListItem> = state
        .filtered
        .iter()
        .enumerate()
        .skip(offset)
        .take(height)
        .map(|(i, b)| {
            let row_rect = Rect::new(body.x, body.y + (i - offset) as u16, body.width, 1);
            metrics.hit_boxes.push((i, row_rect));

            let is_sel = i == state.selected;
            let row_bg = if is_sel {
                rgb(palette.sel_bg)
            } else {
                rgb(palette.bg)
            };
            let title_style = if is_sel {
                Style::default()
                    .bg(row_bg)
                    .fg(rgb(palette.sel_fg))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().bg(row_bg).fg(rgb(palette.fg))
            };
            let marker_style = Style::default()
                .bg(row_bg)
                .fg(if is_sel {
                    rgb(palette.sel_border)
                } else {
                    rgb(palette.bg)
                })
                .add_modifier(Modifier::BOLD);
            let muted_style = Style::default().bg(row_bg).fg(rgb(palette.muted));
            let badge_style = Style::default().bg(row_bg).fg(if b.format == Format::Pdf {
                rgb(palette.accent)
            } else {
                rgb(palette.accent_alt)
            });

            let marker = if is_sel { " ▸ " } else { "   " };
            let title_str = format!("{:<width$}", truncate(&b.title, title_w), width = title_w);
            let author_str = format!(
                "{:<width$}",
                truncate(&b.author, author_w),
                width = author_w
            );
            let badge_str = format!(
                "{:>width$} ",
                progress_badge(b, state.progress),
                width = badge_w
            );

            ListItem::new(Line::from(vec![
                Span::styled(marker, marker_style),
                Span::styled(title_str, title_style),
                Span::styled("  ", muted_style),
                Span::styled(author_str, muted_style),
                Span::styled(badge_str, badge_style),
            ]))
        })
        .collect();

    frame.render_widget(List::new(items), body);
}

fn draw_grid_view(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &mut DrawState<'_>,
    metrics: &mut DrawMetrics,
) {
    let palette = state.palette;
    let body = Rect::new(
        area.x,
        area.y + 1,
        area.width,
        area.height.saturating_sub(1),
    );
    if body.width < 18 || body.height < 12 {
        draw_list_view(frame, area, state, metrics);
        return;
    }

    let gap_x = 2u16;
    let gap_y = 1u16;
    let card_h = 15u16;
    let cols = ((body.width / 22).max(1) as usize).min(7);
    let card_w = body.width.saturating_sub(gap_x * (cols as u16 - 1)) / cols as u16;
    let rows_vis = ((body.height + gap_y) / (card_h + gap_y)).max(1) as usize;
    metrics.cols = cols;
    metrics.visible_rows = rows_vis;

    let max_row = state.filtered.len().div_ceil(cols).saturating_sub(rows_vis);
    *state.grid_scroll = (*state.grid_scroll).min(max_row);
    let row_offset = *state.grid_scroll;

    for (idx, book) in state.filtered.iter().enumerate() {
        let r = idx / cols;
        let c = idx % cols;
        if r < row_offset || r >= row_offset + rows_vis {
            continue;
        }
        let vr = r - row_offset;
        let rect = Rect {
            x: body.x + (c as u16) * (card_w + gap_x),
            y: body.y + (vr as u16) * (card_h + gap_y),
            width: card_w,
            height: card_h.min(body.height.saturating_sub((vr as u16) * (card_h + gap_y))),
        };
        metrics.hit_boxes.push((idx, rect));

        let is_sel = idx == state.selected;
        let card_bg = if is_sel {
            rgb(palette.sel_bg)
        } else {
            rgb(palette.surface)
        };
        let border_color = if is_sel {
            rgb(palette.sel_border)
        } else {
            rgb(palette.border)
        };

        frame.render_widget(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(border_color))
                .style(Style::default().bg(card_bg)),
            rect,
        );

        let cover_width = rect.width.saturating_sub(4).min(18);
        let cover_area = Rect {
            x: rect.x + rect.width.saturating_sub(cover_width) / 2,
            y: rect.y + 1,
            width: cover_width,
            height: rect.height.saturating_sub(7),
        };

        if !book.cover_done.get() && !book.cover_requested.get() {
            book.cover_requested.set(true);
            state.covers.enqueue_priority(book.path.clone());
        }

        if let Some(cover) = book.cover.borrow_mut().as_mut() {
            let image_size = cover.size_for(Resize::Fit(None), cover_area);
            let image_area = Rect {
                x: cover_area.x + cover_area.width.saturating_sub(image_size.width) / 2,
                y: cover_area.y + cover_area.height.saturating_sub(image_size.height) / 2,
                width: image_size.width,
                height: image_size.height,
            };
            frame.render_stateful_widget(StatefulImage::default(), image_area, cover);
        } else {
            let placeholder_y = cover_area.y + cover_area.height / 2;
            let text = if book.cover_done.get() {
                book.format.label()
            } else {
                "···"
            };
            frame.render_widget(
                Paragraph::new(text)
                    .alignment(Alignment::Center)
                    .style(Style::default().fg(rgb(palette.muted)).bg(card_bg)),
                Rect::new(cover_area.x, placeholder_y, cover_area.width, 1),
            );
        }

        let labels = Rect {
            x: rect.x + 2,
            y: rect.y + rect.height.saturating_sub(5),
            width: rect.width.saturating_sub(4),
            height: 4,
        };
        let text_w = labels.width as usize;
        let title_lines = wrap_title(&book.title, text_w);
        let mut lines: Vec<Line<'_>> = title_lines
            .lines()
            .map(|l| {
                Line::from(Span::styled(
                    l.to_string(),
                    Style::default()
                        .fg(if is_sel {
                            rgb(palette.sel_fg)
                        } else {
                            rgb(palette.fg)
                        })
                        .bg(card_bg)
                        .add_modifier(Modifier::BOLD),
                ))
            })
            .collect();
        if !book.author.is_empty() {
            lines.push(Line::from(Span::styled(
                truncate(&book.author, text_w),
                Style::default().fg(rgb(palette.muted)).bg(card_bg),
            )));
        }
        lines.push(Line::from(Span::styled(
            progress_badge(book, state.progress),
            Style::default()
                .fg(if book.format == Format::Pdf {
                    rgb(palette.accent)
                } else {
                    rgb(palette.accent_alt)
                })
                .bg(card_bg),
        )));
        frame.render_widget(
            Paragraph::new(lines).style(Style::default().bg(card_bg)),
            labels,
        );
    }
}

fn draw_inspector_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    book: &Book,
    progress: &HashMap<PathBuf, Progress>,
    palette: &Palette,
) {
    let modal = centered_rect(area, 64, 13);
    frame.render_widget(Clear, modal);
    let block = Block::default()
        .title(" Ficha del libro ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(rgb(palette.popup_border)))
        .style(Style::default().bg(rgb(palette.popup_bg)));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let saved = progress
        .get(&book.path)
        .map(|p| format!("{} {}", book.format.unit_label(), p.position.chapter + 1))
        .unwrap_or_else(|| "Inicio".to_string());
    let author = if book.author.is_empty() {
        "Desconocido"
    } else {
        book.author.as_str()
    };

    let text = vec![
        Line::from(Span::styled(
            book.title.clone(),
            Style::default()
                .fg(rgb(palette.accent))
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("Autor:    ", Style::default().fg(rgb(palette.muted))),
            Span::styled(author, Style::default().fg(rgb(palette.popup_fg))),
        ]),
        Line::from(vec![
            Span::styled("Formato:  ", Style::default().fg(rgb(palette.muted))),
            Span::styled(
                book.format.label(),
                Style::default().fg(rgb(palette.popup_fg)),
            ),
        ]),
        Line::from(vec![
            Span::styled("Tamaño:   ", Style::default().fg(rgb(palette.muted))),
            Span::styled(
                book::format_bytes(book.size),
                Style::default().fg(rgb(palette.popup_fg)),
            ),
        ]),
        Line::from(vec![
            Span::styled("Progreso: ", Style::default().fg(rgb(palette.muted))),
            Span::styled(saved, Style::default().fg(rgb(palette.popup_fg))),
        ]),
        Line::from(vec![
            Span::styled("Ruta:     ", Style::default().fg(rgb(palette.muted))),
            Span::styled(
                truncate(
                    &book.path.display().to_string(),
                    inner.width.saturating_sub(12) as usize,
                ),
                Style::default().fg(rgb(palette.muted)),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Enter leer  ·  v gráfico  ·  z Zen  ·  Esc cerrar",
            Style::default().fg(rgb(palette.accent)),
        )),
    ];

    let padded = Rect::new(
        inner.x + 2,
        inner.y + 1,
        inner.width.saturating_sub(4),
        inner.height.saturating_sub(2),
    );
    frame.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }), padded);
}

fn draw_help_modal(frame: &mut Frame<'_>, area: Rect, palette: &Palette) {
    let entries = [
        ("hjkl / flechas", "Mover selección"),
        ("Enter", "Abrir libro (EPUB texto, PDF gráfico)"),
        ("i", "Ficha del libro"),
        ("v / z", "Abrir directo en modo gráfico / Zen"),
        ("/", "Buscar por título, autor o ruta"),
        ("g", "Alternar vista cuadrícula / lista"),
        ("d", "Mostrar / ocultar duplicados"),
        ("c", "Elegir carpetas de biblioteca"),
        ("t", "Cambiar tema oscuro / claro"),
        ("? / F1", "Mostrar / cerrar esta ayuda"),
        ("q", "Salir"),
    ];
    let modal = centered_rect(area, 58, (entries.len() as u16) + 4);
    frame.render_widget(Clear, modal);
    let block = Block::default()
        .title(" Atajos · Biblioteca ")
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(rgb(palette.popup_border)))
        .style(Style::default().bg(rgb(palette.popup_bg)));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let lines: Vec<Line<'_>> = entries
        .iter()
        .map(|(k, d)| {
            Line::from(vec![
                Span::styled(
                    format!("{k:<18}"),
                    Style::default()
                        .fg(rgb(palette.accent))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(*d, Style::default().fg(rgb(palette.popup_fg))),
            ])
        })
        .collect();
    let padded = Rect::new(
        inner.x + 2,
        inner.y + 1,
        inner.width.saturating_sub(4),
        inner.height.saturating_sub(2),
    );
    frame.render_widget(Paragraph::new(lines), padded);
}
