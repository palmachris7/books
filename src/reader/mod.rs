pub mod graphic;
pub mod text;
pub mod zen;

use std::path::PathBuf;

use crate::book::{self, Chapter, Format, Position};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Text,
    Zen,
}

pub struct Session {
    pub path: PathBuf,
    pub title: String,
    pub format: Format,
    pub chapters: Vec<Chapter>,
    pub position: Position,
    pub mode: Mode,
    pub text: text::State,
    pub zen: zen::State,
}

impl Session {
    pub fn new(
        path: PathBuf,
        title: String,
        format: Format,
        chapters: Vec<Chapter>,
        saved_pos: Position,
        saved_scroll: usize,
        zen_wpm: u16,
        zen_chunk: usize,
    ) -> Self {
        let pos = book::clamp_position(&chapters, saved_pos);
        let mut text_state = text::State::new(pos.chapter, saved_scroll);
        if saved_scroll == 0 && pos.word > 0 {
            text_state.restore_word = true;
        }
        Self {
            path,
            title,
            format,
            chapters,
            position: pos,
            mode: Mode::Text,
            text: text_state,
            zen: zen::State::new(zen_wpm, zen_chunk),
        }
    }

    pub fn enter_zen(&mut self, wpm: u16, chunk: usize) {
        self.zen
            .enter(&self.chapters, &mut self.position, wpm, chunk);
        self.text.chapter = self.position.chapter;
        self.mode = Mode::Zen;
    }

    pub fn exit_zen_to_text(&mut self) {
        self.zen.pause();
        self.text.chapter = self.position.chapter;
        self.text.restore_word = true;
        self.text.invalidate_layout();
        self.mode = Mode::Text;
    }

    pub fn sync_from_graphic(
        &mut self,
        page: usize,
        word_in_page: usize,
        global_word: Option<usize>,
    ) {
        let new_pos = match self.format {
            Format::Epub => {
                let pos = global_word
                    .map(|gw| book::position_from_global(&self.chapters, gw))
                    .unwrap_or(self.position);
                book::clamp_position(&self.chapters, pos)
            }
            Format::Pdf => book::clamp_position(
                &self.chapters,
                Position {
                    chapter: page,
                    word: word_in_page,
                },
            ),
        };
        self.position = new_pos;
        self.text.chapter = new_pos.chapter;
        self.text.scroll = 0;
        self.text.restore_word = true;
        self.text.invalidate_layout();
    }
}

pub fn move_index(current: usize, max: usize, step: usize, forward: bool) -> usize {
    if forward {
        current.saturating_add(step).min(max)
    } else {
        current.saturating_sub(step)
    }
}

#[cfg(test)]
mod tests {
    use super::move_index;

    #[test]
    fn moves_by_bounded_viewport_steps() {
        assert_eq!(move_index(2, 10, 4, true), 6);
        assert_eq!(move_index(8, 10, 4, true), 10);
        assert_eq!(move_index(2, 10, 4, false), 0);
        assert_eq!(move_index(2, 10, 1, false), 1);
    }
}
