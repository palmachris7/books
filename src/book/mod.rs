pub mod epub;
pub mod parse;
pub mod pdf;

use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Epub,
    Pdf,
}

impl Format {
    pub fn from_path(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?;
        if ext.eq_ignore_ascii_case("epub") {
            Some(Self::Epub)
        } else if ext.eq_ignore_ascii_case("pdf") {
            Some(Self::Pdf)
        } else {
            None
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Epub => "EPUB",
            Self::Pdf => "PDF",
        }
    }

    pub const fn unit_label(self) -> &'static str {
        match self {
            Self::Epub => "Cap.",
            Self::Pdf => "Pág.",
        }
    }

    pub const fn short_unit(self) -> &'static str {
        match self {
            Self::Epub => "c.",
            Self::Pdf => "p.",
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub author: String,
}

/// Canonical reading anchor shared across Text, Zen, and Graphic modes.
///
/// `chapter` is the zero-based EPUB spine chapter (or PDF page).
/// `word` is the zero-based word offset within that unit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Position {
    pub chapter: usize,
    pub word: usize,
}

#[derive(Clone, Debug)]
pub struct Chapter {
    pub title: String,
    pub text: String,
    pub doc: Option<parse::ast::Document>,
}

pub fn clamp_position(chapters: &[Chapter], position: Position) -> Position {
    if chapters.is_empty() {
        return Position::default();
    }
    let chapter = position.chapter.min(chapters.len() - 1);
    let words = chapters[chapter].text.split_whitespace().count();
    let word = position.word.min(words.saturating_sub(1));
    Position { chapter, word }
}

pub fn chapter_word_counts(chapters: &[Chapter]) -> Vec<usize> {
    chapters
        .iter()
        .map(|chapter| {
            chapter
                .text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| line.split_whitespace().count())
                .sum()
        })
        .collect()
}

pub fn global_word(chapters: &[Chapter], position: Position) -> usize {
    chapter_word_counts(chapters)
        .into_iter()
        .take(position.chapter)
        .sum::<usize>()
        + position.word
}

pub fn position_from_global(chapters: &[Chapter], global: usize) -> Position {
    let counts = chapter_word_counts(chapters);
    let mut remaining = global;
    for (chapter, count) in counts.iter().copied().enumerate() {
        if remaining < count {
            return Position {
                chapter,
                word: remaining,
            };
        }
        remaining = remaining.saturating_sub(count);
    }
    let chapter = chapters.len().saturating_sub(1);
    Position {
        chapter,
        word: counts.get(chapter).copied().unwrap_or(0),
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chap(text: &str) -> Chapter {
        Chapter {
            title: String::new(),
            text: text.to_string(),
            doc: None,
        }
    }

    #[test]
    fn detects_epub_and_pdf_formats_case_insensitively() {
        assert_eq!(
            Format::from_path(Path::new("book.epub")),
            Some(Format::Epub)
        );
        assert_eq!(Format::from_path(Path::new("paper.PDF")), Some(Format::Pdf));
        assert_eq!(Format::from_path(Path::new("notes.txt")), None);
    }

    #[test]
    fn clamps_restored_positions() {
        let chapters = vec![chap("uno dos"), chap("tres cuatro cinco")];
        assert_eq!(
            clamp_position(
                &chapters,
                Position {
                    chapter: 99,
                    word: 99
                }
            ),
            Position {
                chapter: 1,
                word: 2
            }
        );
        assert_eq!(
            clamp_position(
                &[],
                Position {
                    chapter: 5,
                    word: 5
                }
            ),
            Position::default()
        );
    }

    #[test]
    fn global_word_round_trips_and_clamps() {
        let chapters = vec![chap("uno dos"), chap("tres cuatro cinco")];
        assert_eq!(chapter_word_counts(&chapters), [2, 3]);
        let pos = Position {
            chapter: 1,
            word: 1,
        };
        assert_eq!(global_word(&chapters, pos), 3);
        assert_eq!(position_from_global(&chapters, 3), pos);
        assert_eq!(
            position_from_global(&chapters, 99),
            Position {
                chapter: 1,
                word: 3
            }
        );
    }

    #[test]
    fn formats_human_readable_file_sizes() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2048), "2 KB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MB");
    }
}
