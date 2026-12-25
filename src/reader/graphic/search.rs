//! Asynchronous full-document visual search for the graphical reader.

use std::{path::PathBuf, sync::mpsc, thread};

use mupdf::{Document, Rect};

#[derive(Clone, Debug)]
pub struct SearchHit {
    pub page: usize,
    pub rect: Rect,
}

pub struct SearchResult {
    pub generation: u64,
    pub hits: Vec<SearchHit>,
}

#[derive(Default)]
pub struct SearchState {
    pub query: String,
    pub hits: Vec<SearchHit>,
    pub active_index: usize,
    pub searching: bool,
    pub generation: u64,
    pub backward: bool,
}

impl SearchState {
    pub fn start(&mut self, query: String, backward: bool) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.query = query;
        self.hits.clear();
        self.active_index = 0;
        self.searching = !self.query.trim().is_empty();
        self.backward = backward;
        self.generation
    }

    pub fn set_results(&mut self, result: SearchResult, current_page: usize) -> Option<&SearchHit> {
        if result.generation != self.generation {
            return None;
        }
        self.searching = false;
        self.hits = result.hits;
        if self.hits.is_empty() {
            self.active_index = 0;
            return None;
        }
        self.active_index = if self.backward {
            self.hits
                .iter()
                .rposition(|h| h.page <= current_page)
                .unwrap_or(self.hits.len() - 1)
        } else {
            self.hits
                .iter()
                .position(|h| h.page >= current_page)
                .unwrap_or(0)
        };
        self.hits.get(self.active_index)
    }

    pub fn next(&mut self) -> Option<&SearchHit> {
        if self.hits.is_empty() {
            return None;
        }
        self.active_index = (self.active_index + 1) % self.hits.len();
        self.hits.get(self.active_index)
    }

    pub fn prev(&mut self) -> Option<&SearchHit> {
        if self.hits.is_empty() {
            return None;
        }
        self.active_index = self
            .active_index
            .checked_sub(1)
            .unwrap_or(self.hits.len() - 1);
        self.hits.get(self.active_index)
    }

    pub fn hits_on_page(&self, page: usize) -> impl Iterator<Item = (usize, &SearchHit)> {
        self.hits
            .iter()
            .enumerate()
            .filter(move |(_, hit)| hit.page == page)
    }

    pub fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.query.clear();
        self.hits.clear();
        self.active_index = 0;
        self.searching = false;
        self.backward = false;
    }
}

pub fn spawn_search(
    path: PathBuf,
    query: String,
    generation: u64,
    epub_layout: Option<(f32, f32, f32)>,
    tx: mpsc::Sender<SearchResult>,
) {
    thread::spawn(move || {
        let hits = search_document(&path, &query, epub_layout);
        let _ = tx.send(SearchResult { generation, hits });
    });
}

pub fn search_document(
    path: &PathBuf,
    query: &str,
    epub_layout: Option<(f32, f32, f32)>,
) -> Vec<SearchHit> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let Ok(mut doc) = Document::open(path.as_path()) else {
        return Vec::new();
    };
    if doc.is_reflowable().unwrap_or(false) {
        if let Some((w, h, em)) = epub_layout {
            let _ = doc.layout(w, h, em);
        }
    }
    let Ok(count) = doc.page_count() else {
        return Vec::new();
    };
    let mut all_hits = Vec::new();
    for page_idx in 0..count {
        let Ok(page) = doc.load_page(page_idx) else {
            continue;
        };
        let Ok(quads) = page.search(query, 256) else {
            continue;
        };
        let mut page_hits: Vec<SearchHit> = quads
            .iter()
            .map(|q| SearchHit {
                page: page_idx as usize,
                rect: Rect::from(q.clone()),
            })
            .collect();
        page_hits.sort_by(|a, b| {
            a.rect
                .y0
                .total_cmp(&b.rect.y0)
                .then_with(|| a.rect.x0.total_cmp(&b.rect.x0))
        });
        all_hits.extend(page_hits);
    }
    all_hits
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn search_state_selects_starting_hit_and_wraps() {
        let mut state = SearchState::default();
        let search_gen = state.start("test".into(), false);
        let hits = vec![
            SearchHit {
                page: 0,
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            },
            SearchHit {
                page: 3,
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            },
            SearchHit {
                page: 7,
                rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            },
        ];
        assert_eq!(
            state
                .set_results(
                    SearchResult {
                        generation: search_gen,
                        hits: hits.clone()
                    },
                    2
                )
                .unwrap()
                .page,
            3
        );
        assert_eq!(state.next().unwrap().page, 7);
        assert_eq!(state.next().unwrap().page, 0);
        assert_eq!(state.prev().unwrap().page, 7);

        let gen2 = state.start("test".into(), true);
        assert_eq!(
            state
                .set_results(
                    SearchResult {
                        generation: gen2,
                        hits
                    },
                    5
                )
                .unwrap()
                .page,
            3
        );
    }

    #[test]
    fn searches_minimal_pdf_across_pages() {
        let path = crate::book::pdf::test_util::write_temp_pdf("search");
        let hits = search_document(&path, "PDF", None);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].page, 0);
        assert_eq!(hits[1].page, 1);
        let _ = fs::remove_file(&path);
    }
}
