use std::fmt::Write as _;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Alignment, Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Widget},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    book::{
        Chapter, Format, Position,
        parse::layout::{self as doc_layout, LayoutKind, LayoutLine},
    },
    library::truncate,
    theme::{Palette, rgb},
};

use super::move_index;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchMatch {
    pub chapter: usize,
    pub word: usize,
}

#[derive(Clone, PartialEq, Eq)]
struct LayoutSignature {
    chapter: usize,
    width: usize,
    zoom: u8,
    scaled: bool,
    dark: bool,
    search_key: String,
}

struct CachedLayout {
    signature: LayoutSignature,
    lines: Vec<LayoutLine>,
    plain_lines: Vec<String>,
    rendered: Vec<Line<'static>>,
}

pub struct State {
    pub chapter: usize,
    pub scroll: usize,
    pub max_scroll: usize,
    pub page_size: usize,
    pub zoom: u8,
    pub restore_word: bool,
    pub scroll_to_bottom: bool,
    pub pending_g: bool,
    pub searching: bool,
    pub search_query: String,
    pub search_matches: Vec<SearchMatch>,
    pub search_index: usize,
    pub show_toc: bool,
    pub toc_filter: String,
    pub toc_selected: usize,
    pub show_help: bool,
    pub scaled_drawn: bool,
    cache: Option<CachedLayout>,
}

impl State {
    pub fn new(chapter: usize, scroll: usize) -> Self {
        Self {
            chapter,
            scroll,
            max_scroll: 0,
            page_size: 1,
            zoom: 0,
            restore_word: false,
            scroll_to_bottom: false,
            pending_g: false,
            searching: false,
            search_query: String::new(),
            search_matches: Vec::new(),
            search_index: 0,
            show_toc: false,
            toc_filter: String::new(),
            toc_selected: 0,
            show_help: false,
            scaled_drawn: false,
            cache: None,
        }
    }

    pub fn invalidate_layout(&mut self) {
        self.cache = None;
    }

    pub fn scroll_lines(
        &mut self,
        chapters_len: usize,
        position: &mut Position,
        step: usize,
        forward: bool,
    ) -> bool {
        if forward {
            if self.scroll < self.max_scroll {
                self.scroll = move_index(self.scroll, self.max_scroll, step, true);
                self.sync_word_from_scroll(position);
                return false;
            }
            if self.chapter + 1 < chapters_len {
                self.chapter += 1;
                self.scroll = 0;
                self.restore_word = false;
                self.scroll_to_bottom = false;
                *position = Position {
                    chapter: self.chapter,
                    word: 0,
                };
                self.invalidate_layout();
                return true;
            }
        } else {
            if self.scroll > 0 {
                self.scroll = move_index(self.scroll, self.max_scroll, step, false);
                self.sync_word_from_scroll(position);
                return false;
            }
            if self.chapter > 0 {
                self.chapter -= 1;
                self.scroll = 0;
                self.restore_word = false;
                self.scroll_to_bottom = true;
                *position = Position {
                    chapter: self.chapter,
                    word: 0,
                };
                self.invalidate_layout();
                return true;
            }
        }
        false
    }

    pub fn jump_chapter(&mut self, target: usize, chapters_len: usize, position: &mut Position) {
        if chapters_len == 0 {
            return;
        }
        let clamped = target.min(chapters_len - 1);
        self.chapter = clamped;
        self.scroll = 0;
        self.restore_word = false;
        self.scroll_to_bottom = false;
        *position = Position {
            chapter: clamped,
            word: 0,
        };
        self.invalidate_layout();
    }

    pub fn run_search(&mut self, chapters: &[Chapter], position: &mut Position) {
        let query = self.search_query.trim().to_string();
        self.search_matches.clear();
        self.search_index = 0;
        if query.is_empty() {
            self.invalidate_layout();
            return;
        }
        self.search_matches = find_book_matches(chapters, &query);
        if let Some(m) = self
            .search_matches
            .iter()
            .position(|m| {
                m.chapter > self.chapter || (m.chapter == self.chapter && m.word >= position.word)
            })
            .or_else(|| (!self.search_matches.is_empty()).then_some(0))
        {
            self.jump_to_match(m, position);
        }
        self.invalidate_layout();
    }

    pub fn step_match(&mut self, forward: bool, position: &mut Position) {
        if self.search_matches.is_empty() {
            return;
        }
        let next = if forward {
            (self.search_index + 1) % self.search_matches.len()
        } else {
            self.search_index
                .checked_sub(1)
                .unwrap_or(self.search_matches.len() - 1)
        };
        self.jump_to_match(next, position);
    }

    fn jump_to_match(&mut self, idx: usize, position: &mut Position) {
        self.search_index = idx;
        let m = self.search_matches[idx];
        self.chapter = m.chapter;
        self.scroll = 0;
        self.scroll_to_bottom = false;
        self.restore_word = true;
        *position = Position {
            chapter: m.chapter,
            word: m.word,
        };
        self.invalidate_layout();
    }

    pub fn sync_word_from_scroll(&self, position: &mut Position) {
        if position.chapter != self.chapter {
            position.chapter = self.chapter;
        }
        if let Some(cache) = &self.cache {
            if let Some(line) = cache.lines.get(self.scroll) {
                position.word = line.word_index;
            }
        }
    }

    pub fn clear_search(&mut self) {
        self.search_matches.clear();
        self.search_query.clear();
        self.search_index = 0;
        self.searching = false;
        self.invalidate_layout();
    }

    pub fn open_toc(&mut self) {
        self.toc_filter.clear();
        self.toc_selected = self.chapter;
        self.show_toc = true;
    }

    pub fn filtered_toc<'a>(&self, chapters: &'a [Chapter]) -> Vec<(usize, &'a Chapter)> {
        let q = self.toc_filter.trim().to_lowercase();
        chapters
            .iter()
            .enumerate()
            .filter(|(_, ch)| q.is_empty() || ch.title.to_lowercase().contains(&q))
            .collect()
    }
}

pub fn find_book_matches(chapters: &[Chapter], query: &str) -> Vec<SearchMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for (chapter_idx, chapter) in chapters.iter().enumerate() {
        let mut word_idx = 0usize;
        for line in chapter.text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            for word in trimmed.split_whitespace() {
                if word.to_lowercase().contains(&q) {
                    matches.push(SearchMatch {
                        chapter: chapter_idx,
                        word: word_idx,
                    });
                }
                word_idx += 1;
            }
        }
    }
    matches
}

pub fn scroll_for_word(lines: &[LayoutLine], word: usize, max_scroll: usize) -> usize {
    lines
        .iter()
        .enumerate()
        .rev()
        .find(|(_, line)| line.word_index <= word)
        .map(|(line, _)| line)
        .unwrap_or(0)
        .min(max_scroll)
}

pub fn wrap_plain_layout(text: &str, width: usize) -> Vec<LayoutLine> {
    let width = width.max(1);
    let mut lines = Vec::new();
    let mut word_index = 0usize;
    for source_line in text.split('\n') {
        let source_line = source_line.strip_suffix('\r').unwrap_or(source_line);
        let mut line = String::new();
        let mut line_width = 0;
        let mut in_word = false;
        let mut line_word = word_index;
        for source_char in source_line.chars() {
            let ch = if source_char.is_control() {
                '\u{FFFD}'
            } else {
                source_char
            };
            let char_width = Span::raw(ch.to_string()).width();
            if !line.is_empty() && line_width + char_width > width {
                lines.push(LayoutLine {
                    text: std::mem::take(&mut line),
                    spans: Vec::new(),
                    node_index: 0,
                    word_index: line_word,
                    kind: LayoutKind::Text,
                });
                line_width = 0;
                line_word = word_index.saturating_sub(usize::from(in_word && !ch.is_whitespace()));
            }
            if ch.is_whitespace() {
                in_word = false;
            } else if !in_word {
                if line.is_empty() {
                    line_word = word_index;
                }
                word_index += 1;
                in_word = true;
            }
            line.push(ch);
            line_width += char_width;
        }
        lines.push(LayoutLine {
            text: line,
            spans: Vec::new(),
            node_index: 0,
            word_index: line_word,
            kind: LayoutKind::Text,
        });
    }
    lines
}

pub fn draw(
    frame: &mut Frame<'_>,
    title: &str,
    format: Format,
    chapters: &[Chapter],
    position: &mut Position,
    state: &mut State,
    has_text_sizing: bool,
    hud: Option<&str>,
    palette: &Palette,
) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(rgb(palette.bg)).fg(rgb(palette.fg))),
        area,
    );

    if chapters.is_empty() {
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    let chapter_index = state.chapter.min(chapters.len() - 1);
    state.chapter = chapter_index;
    let chapter = &chapters[chapter_index];
    let scaled = has_text_sizing && state.zoom > 0;

    // 1-line quiet top bar
    let unit = format.unit_label();
    let right_top = format!(
        "{} · {unit} {}/{} ",
        truncate(&chapter.title, 34),
        chapter_index + 1,
        chapters.len()
    );
    let left_max = (chunks[0].width as usize).saturating_sub(right_top.width() + 3);
    let left_top = format!(" {}", truncate(title, left_max));
    let top_gap = (chunks[0].width as usize).saturating_sub(left_top.width() + right_top.width());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                left_top,
                Style::default()
                    .fg(rgb(palette.bar_fg))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" ".repeat(top_gap)),
            Span::styled(right_top, Style::default().fg(rgb(palette.muted))),
        ]))
        .style(Style::default().bg(rgb(palette.bar_bg))),
        chunks[0],
    );

    // Full-height borderless reading surface with generous breathing room.
    let body = chunks[1];
    let top_pad = u16::from(body.height >= 12);
    let content_outer = Rect::new(
        body.x,
        body.y + top_pad,
        body.width,
        body.height.saturating_sub(top_pad),
    );
    let col_width = content_outer.width.saturating_sub(4).clamp(16, 76);
    let content_area = Rect::new(
        content_outer.x + content_outer.width.saturating_sub(col_width) / 2,
        content_outer.y,
        col_width,
        content_outer.height,
    );

    let layout_width = if scaled {
        (content_area.width / 2).max(1) as usize
    } else {
        content_area.width.max(1) as usize
    };
    let viewport = if scaled {
        (content_area.height / 2) as usize
    } else {
        content_area.height as usize
    };
    state.page_size = viewport.max(1);

    let active_match_word = state
        .search_matches
        .get(state.search_index)
        .filter(|m| m.chapter == chapter_index)
        .map(|m| m.word);
    let search_key = if state.search_matches.is_empty() {
        String::new()
    } else {
        format!(
            "{}:{:?}",
            state.search_query.to_lowercase(),
            active_match_word
        )
    };
    let signature = LayoutSignature {
        chapter: chapter_index,
        width: layout_width,
        zoom: state.zoom,
        scaled,
        dark: palette.bg.0 < 128,
        search_key,
    };

    let needs_rebuild = state
        .cache
        .as_ref()
        .is_none_or(|c| c.signature != signature);

    if needs_rebuild {
        let lines: Vec<LayoutLine> = chapter
            .doc
            .as_ref()
            .map(|document| doc_layout::layout(document, layout_width))
            .unwrap_or_else(|| wrap_plain_layout(&chapter.text, layout_width));
        let plain_lines: Vec<String> = lines.iter().map(|l| l.text.clone()).collect();
        let active_line =
            active_match_word.map(|w| scroll_for_word(&lines, w, lines.len().saturating_sub(1)));
        let hl_query = (!state.search_matches.is_empty()).then_some(state.search_query.as_str());
        let rendered = doc_layout::render_lines(&lines, palette, hl_query, active_line);
        state.cache = Some(CachedLayout {
            signature,
            lines,
            plain_lines,
            rendered,
        });
    }

    let cache = state.cache.as_ref().unwrap();
    state.max_scroll = cache.lines.len().saturating_sub(viewport);

    if state.scroll_to_bottom {
        state.scroll = state.max_scroll;
        state.scroll_to_bottom = false;
        state.restore_word = false;
    } else if state.restore_word {
        let target = scroll_for_word(&cache.lines, position.word, state.max_scroll);
        // If jumping to a search match, position it ~1/3 down the viewport for context.
        state.scroll = if active_match_word.is_some() {
            target.saturating_sub(viewport / 3).min(state.max_scroll)
        } else {
            target
        };
        state.restore_word = false;
    }
    state.scroll = state.scroll.min(state.max_scroll);

    if position.chapter != chapter_index {
        position.chapter = chapter_index;
    }
    if let Some(line) = cache.lines.get(state.scroll) {
        position.word = line.word_index;
    }

    if scaled {
        frame.render_widget(
            Osc66Reader {
                lines: &cache.plain_lines,
                scroll: state.scroll,
                zoom: state.zoom,
            },
            content_area,
        );
    } else {
        let end = (state.scroll + viewport).min(cache.rendered.len());
        let slice = cache.rendered[state.scroll..end].to_vec();
        frame.render_widget(Paragraph::new(slice), content_area);
    }

    // 1-line calm bottom bar with subtle progress bar
    let pct = if state.max_scroll == 0 {
        100
    } else {
        state.scroll.saturating_mul(100) / state.max_scroll
    };
    let bar_w = 10usize;
    let filled = (pct * bar_w) / 100;
    let progress_bar = format!("{}{}", "━".repeat(filled), "─".repeat(bar_w - filled));

    let (left_bot, left_color) = if state.searching {
        (format!(" / {}_", state.search_query), rgb(palette.accent))
    } else if let Some(msg) = hud {
        (format!(" {msg}"), rgb(palette.accent))
    } else if !state.search_matches.is_empty() {
        (
            format!(
                " {} {}/{} · «{}»",
                progress_bar,
                state.search_index + 1,
                state.search_matches.len(),
                state.search_query
            ),
            rgb(palette.accent),
        )
    } else {
        let zoom_str = if has_text_sizing && state.zoom > 0 {
            format!(" · {}%", [100, 150, 200][state.zoom.min(2) as usize])
        } else {
            String::new()
        };
        (
            format!(" {progress_bar} {pct}%{zoom_str}"),
            rgb(palette.muted),
        )
    };

    let right_bot = if state.searching {
        " Enter buscar · Esc cancelar "
    } else if !state.search_matches.is_empty() {
        " n/N siguiente/anterior · Esc limpiar "
    } else {
        " Tab índice · / buscar · v gráfico · z Zen · ? ayuda "
    };

    let gap = (chunks[2].width as usize).saturating_sub(left_bot.width() + right_bot.width());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(left_bot, Style::default().fg(left_color)),
            Span::raw(" ".repeat(gap)),
            Span::styled(right_bot, Style::default().fg(rgb(palette.muted))),
        ]))
        .style(Style::default().bg(rgb(palette.bar_bg))),
        chunks[2],
    );

    if state.show_toc {
        draw_toc_modal(frame, area, chapters, state, palette);
    }
    if state.show_help {
        draw_help_modal(frame, area, palette);
    }
}

fn centered_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width.saturating_sub(2)).max(12);
    let h = height.min(area.height.saturating_sub(2)).max(5);
    Rect::new(
        area.x + area.width.saturating_sub(w) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        w,
        h,
    )
}

fn draw_toc_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    chapters: &[Chapter],
    state: &mut State,
    palette: &Palette,
) {
    let filtered = state.filtered_toc(chapters);
    if state.toc_selected >= filtered.len() {
        state.toc_selected = filtered.len().saturating_sub(1);
    }
    let modal = centered_rect(area, 64, (area.height * 70 / 100).max(10));
    frame.render_widget(Clear, modal);
    let title = if state.toc_filter.is_empty() {
        " Índice ".to_string()
    } else {
        format!(" Índice · filtro: {}_ ", state.toc_filter)
    };
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(rgb(palette.popup_border)))
        .style(Style::default().bg(rgb(palette.popup_bg)));
    let inner = block.inner(modal);
    frame.render_widget(block, modal);

    let list_area = Rect::new(
        inner.x + 1,
        inner.y,
        inner.width.saturating_sub(2),
        inner.height.saturating_sub(1),
    );
    let hint_area = Rect::new(
        inner.x + 1,
        inner.bottom().saturating_sub(1),
        inner.width.saturating_sub(2),
        1,
    );

    if filtered.is_empty() {
        frame.render_widget(
            Paragraph::new("Sin capítulos coincidentes.")
                .alignment(Alignment::Center)
                .style(Style::default().fg(rgb(palette.muted))),
            Rect::new(
                list_area.x,
                list_area.y + list_area.height / 2,
                list_area.width,
                1,
            ),
        );
    } else {
        let vis = list_area.height as usize;
        let offset = state.toc_selected.saturating_sub(vis.saturating_sub(1));
        let num_w = 5usize;
        let max_t = (list_area.width as usize).saturating_sub(num_w + 3);
        let items: Vec<ListItem> = filtered
            .iter()
            .enumerate()
            .skip(offset)
            .take(vis)
            .map(|(i, (ch_idx, ch))| {
                let is_sel = i == state.toc_selected;
                let is_cur = *ch_idx == state.chapter;
                let row_bg = if is_sel {
                    rgb(palette.sel_bg)
                } else {
                    rgb(palette.popup_bg)
                };
                let fg_color = if is_sel {
                    rgb(palette.sel_fg)
                } else if is_cur {
                    rgb(palette.accent)
                } else {
                    rgb(palette.popup_fg)
                };
                let marker = if is_cur { "▸ " } else { "  " };
                let label = truncate(&ch.title, max_t);
                let pad = max_t.saturating_sub(label.width());
                ListItem::new(Line::from(vec![
                    Span::styled(marker, Style::default().bg(row_bg).fg(rgb(palette.accent))),
                    Span::styled(
                        format!("{label}{}", " ".repeat(pad)),
                        Style::default().bg(row_bg).fg(fg_color),
                    ),
                    Span::styled(
                        format!("{:>width$}", ch_idx + 1, width = num_w),
                        Style::default().bg(row_bg).fg(rgb(palette.muted)),
                    ),
                ]))
            })
            .collect();
        frame.render_widget(List::new(items), list_area);
    }

    frame.render_widget(
        Paragraph::new("↑/↓ mover · Enter ir · escribe para filtrar · Esc/Tab cerrar")
            .alignment(Alignment::Center)
            .style(Style::default().fg(rgb(palette.muted))),
        hint_area,
    );
}

fn draw_help_modal(frame: &mut Frame<'_>, area: Rect, palette: &Palette) {
    let entries = [
        ("j / k / ↑ / ↓ / rueda", "Desplazar línea"),
        ("h / l / ← / → / Space", "Avanzar / retroceder pantalla"),
        ("Ctrl-d / Ctrl-u", "Media pantalla"),
        ("] / [", "Siguiente / anterior capítulo"),
        ("gg / G / Home / End", "Inicio / final del capítulo"),
        ("Tab", "Índice de capítulos"),
        ("/ / n / N", "Buscar en todo el libro"),
        ("+ / -", "Tamaño de texto (OSC 66)"),
        ("t", "Tema oscuro / claro"),
        ("v / z", "Modo gráfico / modo Zen"),
        ("Esc / q", "Volver a la biblioteca"),
    ];
    let modal = centered_rect(area, 60, (entries.len() as u16) + 4);
    frame.render_widget(Clear, modal);
    let block = Block::default()
        .title(" Atajos · Modo texto ")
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
                    format!("{k:<24}"),
                    Style::default()
                        .fg(rgb(palette.accent))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(*d, Style::default().fg(rgb(palette.popup_fg))),
            ])
        })
        .collect();
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(
            inner.x + 2,
            inner.y + 1,
            inner.width.saturating_sub(4),
            inner.height.saturating_sub(2),
        ),
    );
}

pub fn osc66_output(area: Rect, lines: &[String], scroll: usize, zoom: u8) -> String {
    let mut output = String::new();
    for y in area.top()..area.bottom() {
        write!(output, "\x1b[{};{}H\x1b[{}X", y + 1, area.x + 1, area.width)
            .expect("write to string");
    }

    let metadata = if zoom == 1 { "s=2:n=3:d=4" } else { "s=2" };
    for (row, line) in lines
        .iter()
        .skip(scroll)
        .take((area.height / 2) as usize)
        .enumerate()
    {
        let y = area.y + row as u16 * 2;
        write!(output, "\x1b[{};{}H", y + 1, area.x + 1).expect("write to string");
        let safe_line: String = line
            .chars()
            .map(|ch| if ch.is_control() { '\u{FFFD}' } else { ch })
            .collect();
        if !safe_line.is_empty() {
            write!(output, "\x1b]66;{metadata};{safe_line}\x1b\\").expect("write to string");
        }
    }
    output.push_str("\x1b[0m");
    output
}

struct Osc66Reader<'a> {
    lines: &'a [String],
    scroll: usize,
    zoom: u8,
}

impl Widget for Osc66Reader<'_> {
    fn render(self, area: Rect, buf: &mut Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.skip = true;
                }
            }
        }
        let output = osc66_output(area, self.lines, self.scroll, self.zoom);
        if let Some(cell) = buf.cell_mut((area.x, area.y)) {
            cell.skip = false;
            cell.set_symbol(&output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chap(title: &str, text: &str) -> Chapter {
        Chapter {
            title: title.into(),
            text: text.into(),
            doc: None,
        }
    }

    #[test]
    fn wrap_uses_display_width_and_keeps_paragraph_breaks() {
        assert_eq!(
            wrap_plain_layout("ab界cd\n\nz", 3)
                .into_iter()
                .map(|l| l.text)
                .collect::<Vec<_>>(),
            ["ab", "界c", "d", "", "z"]
        );
    }

    #[test]
    fn scroll_restores_nearest_word_anchor() {
        let lines = vec![
            LayoutLine {
                text: "one two".into(),
                spans: vec![],
                node_index: 0,
                word_index: 0,
                kind: LayoutKind::Text,
            },
            LayoutLine {
                text: "three four".into(),
                spans: vec![],
                node_index: 0,
                word_index: 2,
                kind: LayoutKind::Text,
            },
            LayoutLine {
                text: "five".into(),
                spans: vec![],
                node_index: 0,
                word_index: 4,
                kind: LayoutKind::Text,
            },
        ];
        assert_eq!(scroll_for_word(&lines, 3, 99), 1);
        assert_eq!(scroll_for_word(&lines, 99, 1), 1);
        assert_eq!(scroll_for_word(&lines, 0, 99), 0);
    }

    #[test]
    fn book_search_spans_all_chapters() {
        let chapters = vec![
            chap("One", "First chapter\nhello world"),
            chap("Two", "Second HELLO again"),
        ];
        let matches = find_book_matches(&chapters, "hello");
        assert_eq!(
            matches,
            vec![
                SearchMatch {
                    chapter: 0,
                    word: 2
                },
                SearchMatch {
                    chapter: 1,
                    word: 1
                },
            ]
        );
    }

    #[test]
    fn plain_layout_keeps_word_anchors_and_sanitizes_escapes() {
        let layout = wrap_plain_layout("uno dos tres cuatro", 7);
        assert_eq!(
            layout.iter().map(|l| l.word_index).collect::<Vec<_>>(),
            [0, 2, 3]
        );
        assert_eq!(
            wrap_plain_layout("a\x1b]0;owned\x07b", 80)[0].text,
            "a\u{FFFD}]0;owned\u{FFFD}b"
        );
        let output = osc66_output(
            Rect::new(0, 0, 80, 4),
            &["a\x1b]66;malicious".to_string()],
            0,
            1,
        );
        assert!(!output.contains("\x1b]66;malicious"));
        assert!(output.contains("\x1b]66;s=2:n=3:d=4;a\u{FFFD}]66;malicious\x1b\\"));
    }

    #[test]
    fn osc66_reader_clears_and_uses_requested_scale() {
        let output = osc66_output(Rect::new(2, 3, 10, 4), &["Hola".to_string()], 0, 2);
        assert!(output.starts_with("\x1b[4;3H\x1b[10X"));
        assert!(output.contains("\x1b]66;s=2;Hola\x1b\\"));
    }
}
