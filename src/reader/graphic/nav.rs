//! Zathura-style navigation helpers: TOC flattening, jump list, marks,
//! link hints, and command bar parsing.

use std::collections::HashMap;

use mupdf::Outline;

use super::worker::LinkTarget;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub level: usize,
    pub page: usize,
}

pub fn flatten_outlines(outlines: &[Outline], page_count: usize) -> Vec<TocEntry> {
    fn walk(items: &[Outline], level: usize, max_page: usize, out: &mut Vec<TocEntry>) {
        for item in items {
            let page = item
                .dest
                .map(|d| (d.loc.page_number as usize).min(max_page))
                .unwrap_or(0);
            let title = item.title.trim();
            if !title.is_empty() {
                out.push(TocEntry {
                    title: title.to_string(),
                    level,
                    page,
                });
            }
            if !item.down.is_empty() {
                walk(&item.down, level + 1, max_page, out);
            }
        }
    }
    let max_page = page_count.saturating_sub(1);
    let mut entries = Vec::new();
    walk(outlines, 0, max_page, &mut entries);
    entries
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JumpLocation {
    pub page: usize,
    pub scroll_fraction: f32,
}

const MAX_JUMP_HISTORY: usize = 100;

#[derive(Default)]
pub struct JumpList {
    history: Vec<JumpLocation>,
    cursor: usize,
}

impl JumpList {
    pub fn push(&mut self, loc: JumpLocation) {
        if self.history.get(self.cursor).copied() == Some(loc) {
            return;
        }
        if self.cursor + 1 < self.history.len() {
            self.history.truncate(self.cursor + 1);
        }
        self.history.push(loc);
        if self.history.len() > MAX_JUMP_HISTORY {
            let overflow = self.history.len() - MAX_JUMP_HISTORY;
            self.history.drain(0..overflow);
        }
        self.cursor = self.history.len().saturating_sub(1);
    }

    pub fn back(&mut self, current: JumpLocation) -> Option<JumpLocation> {
        if self.history.is_empty() {
            return None;
        }
        if self.cursor + 1 == self.history.len() && self.history[self.cursor] != current {
            self.history.push(current);
            if self.history.len() > MAX_JUMP_HISTORY {
                self.history.remove(0);
            } else {
                self.cursor += 1;
            }
        }
        if self.cursor == 0 {
            return None;
        }
        self.cursor -= 1;
        self.history.get(self.cursor).copied()
    }

    pub fn forward(&mut self) -> Option<JumpLocation> {
        if self.cursor + 1 >= self.history.len() {
            return None;
        }
        self.cursor += 1;
        self.history.get(self.cursor).copied()
    }
}

#[derive(Default)]
pub struct Marks(HashMap<char, JumpLocation>);

impl Marks {
    pub fn set(&mut self, ch: char, loc: JumpLocation) {
        self.0.insert(ch, loc);
    }

    pub fn get(&self, ch: char) -> Option<JumpLocation> {
        self.0.get(&ch).copied()
    }
}

#[derive(Clone, Debug)]
pub struct ActiveHint {
    pub label: String,
    #[allow(dead_code)]
    pub page: usize,
    pub col: u16,
    pub row: u16,
    pub target: LinkTarget,
}

pub enum HintMatch {
    Pending,
    Matched(LinkTarget),
    NoMatch,
}

pub fn generate_hint_labels(count: usize) -> Vec<String> {
    const ALPHABET: &[char] = &['a', 's', 'd', 'f', 'g', 'h', 'j', 'k', 'l'];
    if count == 0 {
        return Vec::new();
    }
    let len = if count <= ALPHABET.len() {
        1
    } else if count <= ALPHABET.len() * ALPHABET.len() {
        2
    } else {
        3
    };
    let mut labels = Vec::with_capacity(count);
    for i in 0..count {
        let mut n = i;
        let mut chars = Vec::with_capacity(len);
        for _ in 0..len {
            chars.push(ALPHABET[n % ALPHABET.len()]);
            n /= ALPHABET.len();
        }
        chars.reverse();
        labels.push(chars.into_iter().collect());
    }
    labels
}

pub struct HintSession {
    pub hints: Vec<ActiveHint>,
    pub typed: String,
}

impl HintSession {
    pub fn new(hints: Vec<ActiveHint>) -> Self {
        Self {
            hints,
            typed: String::new(),
        }
    }

    pub fn push_char(&mut self, ch: char) -> HintMatch {
        self.typed.push(ch.to_ascii_lowercase());
        if let Some(exact) = self.hints.iter().find(|h| h.label == self.typed) {
            return HintMatch::Matched(exact.target.clone());
        }
        if self.hints.iter().any(|h| h.label.starts_with(&self.typed)) {
            HintMatch::Pending
        } else {
            HintMatch::NoMatch
        }
    }

    pub fn pop_char(&mut self) {
        self.typed.pop();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReaderCommand {
    GoToPage(usize),
    ToggleDual,
    ToggleCoverFirst,
    FitWidth,
    FitPage,
    ZoomPercent(u16),
    Rotate(i16),
    ToggleToc,
    ToggleInvertImages,
    Help,
    Quit,
    Unknown(String),
}

pub fn parse_command(input: &str) -> ReaderCommand {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return ReaderCommand::Unknown(String::new());
    }
    if let Ok(page) = trimmed.parse::<usize>() {
        return ReaderCommand::GoToPage(page);
    }
    let mut parts = trimmed.split_whitespace();
    let cmd = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg = parts.next();
    match cmd.as_str() {
        "q" | "quit" => ReaderCommand::Quit,
        "toc" | "outline" => ReaderCommand::ToggleToc,
        "dual" | "spread" => ReaderCommand::ToggleDual,
        "cover" | "first" => ReaderCommand::ToggleCoverFirst,
        "width" | "w" => ReaderCommand::FitWidth,
        "fit" | "best" | "page" => ReaderCommand::FitPage,
        "invert" | "inv" => ReaderCommand::ToggleInvertImages,
        "help" | "h" => ReaderCommand::Help,
        "zoom" | "z" => {
            if let Some(val) = arg.and_then(|s| s.trim_end_matches('%').parse::<u16>().ok()) {
                ReaderCommand::ZoomPercent(val.clamp(25, 500))
            } else {
                ReaderCommand::Unknown(trimmed.to_string())
            }
        }
        "rotate" | "rot" => {
            let deg = arg.and_then(|s| s.parse::<i16>().ok()).unwrap_or(90);
            ReaderCommand::Rotate(deg)
        }
        _ => ReaderCommand::Unknown(trimmed.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn jump_list_navigates_back_and_forward() {
        let mut jl = JumpList::default();
        let l0 = JumpLocation {
            page: 0,
            scroll_fraction: 0.0,
        };
        let l1 = JumpLocation {
            page: 5,
            scroll_fraction: 0.25,
        };
        let l2 = JumpLocation {
            page: 9,
            scroll_fraction: 0.5,
        };
        jl.push(l0);
        jl.push(l1);
        assert_eq!(jl.back(l2), Some(l1));
        assert_eq!(jl.back(l1), Some(l0));
        assert_eq!(jl.back(l0), None);
        assert_eq!(jl.forward(), Some(l1));
        assert_eq!(jl.forward(), Some(l2));
        assert_eq!(jl.forward(), None);
    }

    #[test]
    fn marks_store_and_retrieve_locations() {
        let mut marks = Marks::default();
        let loc = JumpLocation {
            page: 4,
            scroll_fraction: 0.3,
        };
        marks.set('a', loc);
        assert_eq!(marks.get('a'), Some(loc));
        assert_eq!(marks.get('b'), None);
    }

    #[test]
    fn hint_labels_are_unique_and_prefix_free() {
        for count in [0, 5, 9, 10, 30] {
            let labels = generate_hint_labels(count);
            assert_eq!(labels.len(), count);
            let unique: HashSet<_> = labels.iter().collect();
            assert_eq!(unique.len(), count);
            for a in &labels {
                for b in &labels {
                    if a != b {
                        assert!(!b.starts_with(a.as_str()), "{a} prefixes {b}");
                    }
                }
            }
        }
    }

    #[test]
    fn hint_session_matches_prefix_and_reports_miss() {
        let mut session = HintSession::new(vec![
            ActiveHint {
                label: "aa".into(),
                page: 0,
                col: 1,
                row: 1,
                target: LinkTarget::Internal { page: 2 },
            },
            ActiveHint {
                label: "as".into(),
                page: 0,
                col: 5,
                row: 1,
                target: LinkTarget::External("https://example.com".into()),
            },
        ]);
        assert!(matches!(session.push_char('a'), HintMatch::Pending));
        assert!(matches!(
            session.push_char('s'),
            HintMatch::Matched(LinkTarget::External(_))
        ));
        session.pop_char();
        assert!(matches!(session.push_char('z'), HintMatch::NoMatch));
    }

    #[test]
    fn command_parser_handles_common_zathura_commands() {
        assert_eq!(parse_command("42"), ReaderCommand::GoToPage(42));
        assert_eq!(parse_command("toc"), ReaderCommand::ToggleToc);
        assert_eq!(parse_command("dual"), ReaderCommand::ToggleDual);
        assert_eq!(parse_command("cover"), ReaderCommand::ToggleCoverFirst);
        assert_eq!(parse_command("fit"), ReaderCommand::FitPage);
        assert_eq!(parse_command("width"), ReaderCommand::FitWidth);
        assert_eq!(parse_command("zoom 150%"), ReaderCommand::ZoomPercent(150));
        assert_eq!(parse_command("rotate 90"), ReaderCommand::Rotate(90));
        assert_eq!(parse_command("invert"), ReaderCommand::ToggleInvertImages);
        assert_eq!(parse_command("q"), ReaderCommand::Quit);
        assert_eq!(parse_command("help"), ReaderCommand::Help);
    }
}
