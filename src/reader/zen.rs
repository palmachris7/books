use std::time::{Duration, Instant};

use ratatui::{
    Frame,
    layout::{Alignment, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    book::{Chapter, Format, Position},
    library::truncate,
    theme::{Palette, rgb},
};

pub struct State {
    pub words: Vec<String>,
    pub word_chapters: Vec<usize>,
    pub word_in_chapter: Vec<usize>,
    pub paragraph_ends: Vec<bool>,
    pub index: usize,
    pub chunking: usize,
    pub wpm: u16,
    pub paused: bool,
    pub finished: bool,
    pub next_tick: Instant,
}

impl State {
    pub fn new(wpm: u16, chunking: usize) -> Self {
        Self {
            words: Vec::new(),
            word_chapters: Vec::new(),
            word_in_chapter: Vec::new(),
            paragraph_ends: Vec::new(),
            index: 0,
            chunking: chunking.clamp(1, 3),
            wpm: wpm.clamp(90, 900),
            paused: true,
            finished: false,
            next_tick: Instant::now(),
        }
    }

    pub fn enter(&mut self, chapters: &[Chapter], position: &mut Position, wpm: u16, chunk: usize) {
        self.wpm = wpm.clamp(90, 900);
        self.chunking = chunk.clamp(1, 3);
        let mut start = position.chapter.min(chapters.len().saturating_sub(1));
        while start < chapters.len() {
            let (words, word_chapters, word_in_chapter, ends) = tokenize_chapters(chapters, start);
            self.words = words;
            self.word_chapters = word_chapters;
            self.word_in_chapter = word_in_chapter;
            self.paragraph_ends = ends;
            if !self.words.is_empty() || start + 1 >= chapters.len() {
                break;
            }
            start += 1;
            *position = Position {
                chapter: start,
                word: 0,
            };
        }
        self.index = position.word.min(self.words.len().saturating_sub(1));
        self.finished = self.words.is_empty();
        self.paused = true;
        self.next_tick = Instant::now() + self.current_interval();
    }

    pub fn pause(&mut self) {
        self.paused = true;
    }

    pub fn toggle_pause(&mut self) {
        if self.paused && !self.finished {
            self.paused = false;
            self.next_tick = Instant::now() + self.current_interval();
        } else {
            self.paused = true;
        }
    }

    pub fn cycle_chunking(&mut self) -> usize {
        self.chunking = self.chunking % 3 + 1;
        if !self.paused && !self.finished {
            self.next_tick = Instant::now() + self.current_interval();
        }
        self.chunking
    }

    pub fn adjust_wpm(&mut self, delta: i16) -> u16 {
        let next = (self.wpm as i16 + delta).clamp(90, 900) as u16;
        self.wpm = next;
        if !self.paused && !self.finished {
            self.next_tick = Instant::now() + self.current_interval();
        }
        next
    }

    pub fn scrub(&mut self, delta: isize, position: &mut Position) {
        if self.words.is_empty() {
            return;
        }
        let max_idx = self.words.len() - 1;
        self.index = (self.index as isize + delta).clamp(0, max_idx as isize) as usize;
        self.finished = false;
        self.sync_position(position);
        if !self.paused {
            self.next_tick = Instant::now() + self.current_interval();
        }
    }

    /// Advances RSVP playback if the scheduled tick has elapsed.
    /// Returns `true` when the displayed frame changed.
    pub fn tick(&mut self, position: &mut Position) -> bool {
        if self.paused || self.finished || Instant::now() < self.next_tick {
            return false;
        }
        let step = frame_words(&self.words, &self.paragraph_ends, self.index, self.chunking);
        if self.index + step < self.words.len() {
            self.index += step;
            self.sync_position(position);
            self.next_tick = Instant::now() + self.current_interval();
        } else {
            if let Some(last) = self.words.len().checked_sub(1) {
                self.index = last;
                self.sync_position(position);
            }
            self.finished = true;
            self.paused = true;
        }
        true
    }

    pub fn time_until_tick(&self) -> Option<Duration> {
        if self.paused || self.finished {
            None
        } else {
            Some(self.next_tick.saturating_duration_since(Instant::now()))
        }
    }

    fn current_interval(&self) -> Duration {
        interval(
            &self.words,
            &self.paragraph_ends,
            self.index,
            self.wpm,
            self.chunking,
        )
    }

    /// O(1) position sync using precomputed chapter-local word indices.
    fn sync_position(&self, position: &mut Position) {
        if let (Some(&chapter), Some(&word)) = (
            self.word_chapters.get(self.index),
            self.word_in_chapter.get(self.index),
        ) {
            *position = Position { chapter, word };
        }
    }

    fn eta_label(&self) -> String {
        let remaining = self.words.len().saturating_sub(self.index);
        if remaining == 0 {
            return "fin".to_string();
        }
        let secs = (remaining as f64 / self.wpm.max(1) as f64 * 60.0).ceil() as u64;
        if secs < 60 {
            format!("~{secs}s")
        } else {
            let mins = secs.div_ceil(60);
            format!("~{mins} min")
        }
    }
}

pub fn tokenize_chapters(
    chapters: &[Chapter],
    start: usize,
) -> (Vec<String>, Vec<usize>, Vec<usize>, Vec<bool>) {
    let mut words = Vec::new();
    let mut word_chapters = Vec::new();
    let mut word_in_chapter = Vec::new();
    let mut paragraph_ends = Vec::new();
    for (chapter, ch) in chapters.iter().enumerate().skip(start) {
        let mut local_idx = 0usize;
        for paragraph in ch.text.lines().filter(|p| !p.trim().is_empty()) {
            let paragraph_words: Vec<_> = paragraph.split_whitespace().collect();
            for (index, word) in paragraph_words.iter().enumerate() {
                words.push((*word).to_string());
                word_chapters.push(chapter);
                word_in_chapter.push(local_idx);
                paragraph_ends.push(index + 1 == paragraph_words.len());
                local_idx += 1;
            }
        }
    }
    (words, word_chapters, word_in_chapter, paragraph_ends)
}

pub fn frame_words(
    words: &[String],
    paragraph_ends: &[bool],
    index: usize,
    max_words: usize,
) -> usize {
    if words.get(index).is_none() {
        return 0;
    }
    let max_words = max_words.clamp(1, 3);
    let mut count = 0;
    let mut width = 0;
    for offset in 0..max_words {
        let current = index + offset;
        let Some(word) = words.get(current) else {
            break;
        };
        let word_width = Span::raw(word.as_str()).width();
        if count > 0 && (width + 1 + word_width > 16) {
            break;
        }
        count += 1;
        width += usize::from(count > 1) + word_width;
        if paragraph_ends.get(current).copied().unwrap_or(false) || word_ends_block(word) {
            break;
        }
    }
    count
}

pub fn left_suffix(text: &str, max_width: usize) -> &str {
    let mut start = text.len();
    for (index, _) in text.char_indices().rev() {
        if Span::raw(&text[index..]).width() > max_width {
            break;
        }
        start = index;
    }
    &text[start..]
}

pub fn orp_index(block: &str, chunking: bool) -> usize {
    let candidates: Vec<_> = block
        .char_indices()
        .filter(|(_, ch)| ch.is_alphanumeric() || (chunking && ch.is_whitespace()))
        .collect();
    if candidates.is_empty() {
        return 0;
    }
    let length = candidates.len();
    let percentage = if chunking { 38 } else { 35 };
    let target = (length * percentage / 100).min(length - 1);
    let (_, ch) = candidates[target];
    if ch.is_alphanumeric() {
        return candidates[target].0;
    }
    candidates
        .iter()
        .skip(target + 1)
        .find(|(_, c)| c.is_alphanumeric())
        .or_else(|| {
            candidates[..target]
                .iter()
                .rev()
                .find(|(_, c)| c.is_alphanumeric())
        })
        .map_or(candidates[target].0, |(byte, _)| *byte)
}

pub fn interval(
    words: &[String],
    paragraph_ends: &[bool],
    index: usize,
    wpm: u16,
    max_words: usize,
) -> Duration {
    let count = frame_words(words, paragraph_ends, index, max_words);
    if count == 0 {
        return Duration::ZERO;
    }
    let block = &words[index..index + count];
    let letters = block
        .iter()
        .flat_map(|w| w.chars())
        .filter(|c| c.is_alphabetic())
        .count();
    let base_ms = 60_000.0 / wpm.max(1) as f64 * count as f64;
    let length_extra_ms = letters.saturating_sub(12) as f64 * 10.0;
    let final_word = index + count - 1;
    let paragraph_end = paragraph_ends.get(final_word).copied().unwrap_or(false);
    let multiplier = punctuation_multiplier(&words[final_word], paragraph_end);
    Duration::from_secs_f64((base_ms + length_extra_ms) * multiplier / 1_000.0)
}

fn word_ends_block(word: &str) -> bool {
    let core = word.trim_end_matches(['"', '\'', ')', ']', '}', '”', '’', '»']);
    matches!(
        core.chars().last(),
        Some('.' | ',' | ';' | ':' | '?' | '!' | '…' | '-' | '–' | '—')
    ) || word
        .chars()
        .last()
        .is_some_and(|c| matches!(c, ')' | ']' | '}' | '”' | '’' | '»' | '"' | '\''))
}

fn punctuation_multiplier(word: &str, paragraph_end: bool) -> f64 {
    let mut punctuation: f64 = 1.0;
    for ch in word.chars().rev() {
        let multiplier = match ch {
            '"' | '\'' | ']' | '}' | '”' | '’' | '»' => continue,
            '?' | '!' | '.' | '…' => 2.2,
            ';' | ':' => 1.7,
            ')' | ',' | '-' | '–' | '—' => 1.4,
            _ => break,
        };
        punctuation = punctuation.max(multiplier);
    }
    if paragraph_end {
        punctuation.max(2.8)
    } else {
        punctuation
    }
}

pub fn draw(
    frame: &mut Frame<'_>,
    format: Format,
    chapters_len: usize,
    position: Position,
    state: &State,
    palette: &Palette,
) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(rgb(palette.bg)).fg(rgb(palette.fg))),
        area,
    );

    if !state.words.is_empty() {
        let count = frame_words(
            &state.words,
            &state.paragraph_ends,
            state.index,
            state.chunking,
        );
        let end = (state.index + count).min(state.words.len());
        let block = state.words[state.index..end].join(" ");
        let orp_byte = orp_index(&block, state.chunking > 1);
        let orp = block[orp_byte..].chars().next().unwrap_or(' ');
        let orp_end = orp_byte + orp.len_utf8();
        let left_before_orp = &block[..orp_byte];
        let right = &block[orp_end..];

        let container_w = area.width.min(40);
        let container = Rect::new(
            area.x + area.width.saturating_sub(container_w) / 2,
            area.y,
            container_w,
            area.height,
        );
        let word_y = container.y + container.height / 2;
        let anchor_x = container.x + container.width * 38 / 100;
        let left = left_suffix(
            left_before_orp,
            anchor_x.saturating_sub(container.x) as usize,
        );
        let left_w = Span::raw(left).width() as u16;
        let line_x = anchor_x.saturating_sub(left_w);

        // Minimal ORP focal rails
        let rail_style = Style::default().fg(rgb(palette.border));
        let guide_style = Style::default().fg(rgb(palette.guide));
        let left_rail = "─".repeat(anchor_x.saturating_sub(container.x) as usize);
        let right_rail = "─".repeat(container.right().saturating_sub(anchor_x + 1) as usize);
        for (gy, marker) in [(word_y.checked_sub(2), "┬"), (word_y.checked_add(2), "┴")] {
            if let Some(gy) = gy {
                if gy >= container.y && gy < container.bottom().saturating_sub(1) {
                    frame.render_widget(
                        Paragraph::new(Line::from(vec![
                            Span::styled(left_rail.clone(), rail_style),
                            Span::styled(marker, guide_style),
                            Span::styled(right_rail.clone(), rail_style),
                        ])),
                        Rect::new(container.x, gy, container.width, 1),
                    );
                }
            }
        }

        // Focused ORP word
        let line = Line::from(vec![
            Span::raw(left),
            Span::styled(
                orp.to_string(),
                Style::default()
                    .fg(rgb(palette.orp))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(right),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(
                Style::default()
                    .fg(rgb(palette.fg))
                    .add_modifier(Modifier::BOLD),
            ),
            Rect::new(line_x, word_y, container.right().saturating_sub(line_x), 1),
        );

        // Quiet context whisper when paused
        if state.paused && !state.finished {
            if let Some(ctx_y) = word_y.checked_add(4) {
                if ctx_y < area.height.saturating_sub(2) {
                    let ctx_start = state.index.saturating_sub(4);
                    let ctx_end = (end + 4).min(state.words.len());
                    let before = state.words[ctx_start..state.index].join(" ");
                    let focus = &block;
                    let after = state.words[end..ctx_end].join(" ");
                    let max_w = area.width.saturating_sub(8).min(68) as usize;
                    let full = format!("{before} [{focus}] {after}");
                    let clipped = truncate(full.trim(), max_w);
                    frame.render_widget(
                        Paragraph::new(clipped)
                            .alignment(Alignment::Center)
                            .style(Style::default().fg(rgb(palette.muted))),
                        Rect::new(area.x, ctx_y, area.width, 1),
                    );
                }
            }
        }
    }

    // Minimal 1-line bottom status bar
    let status = if state.finished {
        " · FIN"
    } else if state.paused {
        " · PAUSA"
    } else {
        ""
    };
    let pct = if state.words.is_empty() {
        100
    } else {
        (state.index + 1).saturating_mul(100) / state.words.len()
    };
    let left_bar = format!(
        " ZEN · {} {}/{} · {pct}% · {} ppm · {} pal · {}{status}",
        format.unit_label(),
        position.chapter + 1,
        chapters_len.max(1),
        state.wpm,
        state.chunking,
        state.eta_label()
    );
    let right_bar = " Space pausa · ←/→ mover · c bloques · +/- ppm · v gráfico · Esc texto ";
    let gap = (area.width as usize).saturating_sub(left_bar.width() + right_bar.width());
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(left_bar, Style::default().fg(rgb(palette.bar_fg))),
            Span::raw(" ".repeat(gap)),
            Span::styled(right_bar, Style::default().fg(rgb(palette.muted))),
        ]))
        .style(Style::default().bg(rgb(palette.bar_bg))),
        Rect::new(area.x, area.height.saturating_sub(1), area.width, 1),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chap(text: &str) -> Chapter {
        Chapter {
            title: String::new(),
            text: text.into(),
            doc: None,
        }
    }

    #[test]
    fn rsvp_chunks_follow_visual_word_punctuation_and_paragraph_limits() {
        let chapters = vec![chap(
            "\"¡¿En serio dijiste eso?!\" preguntó Ana (sin poder creerlo); luego añadió: «Bueno... supongo que sí».",
        )];
        let (words, _, _, paragraph_ends) = tokenize_chapters(&chapters, 0);
        let mut blocks = Vec::new();
        let mut index = 0;
        while index < words.len() {
            let count = frame_words(&words, &paragraph_ends, index, 2);
            blocks.push(words[index..index + count].join(" "));
            index += count;
        }
        assert_eq!(
            blocks,
            [
                "\"¡¿En serio",
                "dijiste eso?!\"",
                "preguntó Ana",
                "(sin poder",
                "creerlo);",
                "luego añadió:",
                "«Bueno...",
                "supongo que",
                "sí»."
            ]
        );
        assert_eq!(frame_words(&words, &paragraph_ends, 0, 1), 1);

        let paragraphs = vec![chap(
            "Primera línea corta.\n\nSegunda línea tras doble salto.",
        )];
        let (words, _, _, paragraph_ends) = tokenize_chapters(&paragraphs, 0);
        let mut blocks = Vec::new();
        let mut index = 0;
        while index < words.len() {
            let count = frame_words(&words, &paragraph_ends, index, 2);
            blocks.push(words[index..index + count].join(" "));
            index += count;
        }
        assert_eq!(
            blocks,
            [
                "Primera línea",
                "corta.",
                "Segunda línea",
                "tras doble",
                "salto."
            ]
        );

        let words = ["uno", "dos", "tres", "cuatro", "cinco."].map(str::to_string);
        let ends = [false, false, false, false, true];
        assert_eq!(frame_words(&words, &ends, 0, 3), 3);
        assert_eq!(frame_words(&words, &ends, 3, 3), 2);
    }

    #[test]
    fn orp_index_tracks_block_length_and_skips_spaces_and_edge_punctuation() {
        assert_eq!(orp_index("a", false), 0);
        assert_eq!(orp_index("gato", false), 1);
        assert_eq!(orp_index("¿gato?", false), 3);
        assert_eq!(orp_index("El sol", true), 3);
        assert_eq!(orp_index("¿En serio?", true), 5);
        assert_eq!(orp_index("diagnosticó", false), 3);
        assert_eq!(orp_index("abcdefghijklmn", false), 4);
        assert_eq!(orp_index("«gato,»", false), 3);
        assert_eq!(orp_index("2026", false), 1);
        assert_eq!(orp_index("$1,450.50", false), 4);
        assert_eq!(left_suffix("abcdef", 3), "def");
        assert_eq!(left_suffix("abcñ", 2), "cñ");
    }

    #[test]
    fn rsvp_timing_scales_for_word_count_length_and_punctuation() {
        let cases = [
            ("hola,", false, 0.280),
            ("hola;", false, 0.340),
            ("hola:", false, 0.340),
            ("hola…", false, 0.440),
            ("hola?!\"", false, 0.440),
            ("hola?»,", false, 0.440),
            ("hola", true, 0.560),
        ];
        for (word, paragraph_end, expected) in cases {
            assert!(
                (interval(&[word.into()], &[paragraph_end], 0, 300, 1).as_secs_f64() - expected)
                    .abs()
                    < 0.001,
                "unexpected timing for {word}"
            );
        }

        let words = ["dijiste".into(), "eso?!\"".into()];
        assert!((interval(&words, &[false, false], 0, 300, 2).as_secs_f64() - 0.880).abs() < 0.001);
        let long_word = "electroencefalografía.".to_string();
        let letters = long_word.chars().filter(|ch| ch.is_alphabetic()).count();
        let expected = (200.0 + letters.saturating_sub(12) as f64 * 10.0) * 2.8 / 1_000.0;
        assert!(
            (interval(&[long_word], &[true], 0, 300, 1).as_secs_f64() - expected).abs() < 0.001
        );
    }

    #[test]
    fn speed_modes_tokenize_across_chapter_boundaries_with_local_offsets() {
        let chapters = vec![chap("uno dos\n\n tres cuatro"), chap("cinco seis")];
        let (words, locations, locals, ends) = tokenize_chapters(&chapters, 0);
        assert_eq!(words, ["uno", "dos", "tres", "cuatro", "cinco", "seis"]);
        assert_eq!(locations, [0, 0, 0, 0, 1, 1]);
        assert_eq!(locals, [0, 1, 2, 3, 0, 1]);
        assert_eq!(ends, [false, true, false, true, false, true]);
    }
}
