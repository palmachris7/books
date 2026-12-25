use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Write as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::{book::Position, theme::Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewMode {
    Grid,
    List,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
        }
    }

    pub fn toggle(&mut self) {
        *self = match self {
            Self::Grid => Self::List,
            Self::List => Self::Grid,
        };
    }
}

pub struct Config {
    pub view: ViewMode,
    pub theme: Theme,
    pub roots: Vec<PathBuf>,
    pub zen_wpm: u16,
    pub zen_chunk: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            view: ViewMode::Grid,
            theme: Theme::Dark,
            roots: Vec::new(),
            zen_wpm: 300,
            zen_chunk: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub position: Position,
    pub scroll: usize,
}

pub struct ProgressStore {
    pub map: HashMap<PathBuf, Progress>,
    dirty_since: Option<Instant>,
}

impl ProgressStore {
    pub fn load() -> Self {
        Self {
            map: load_progress(),
            dirty_since: None,
        }
    }

    pub fn get(&self, path: &Path) -> Progress {
        self.map.get(path).copied().unwrap_or_default()
    }

    pub fn set(&mut self, path: &Path, position: Position, scroll: usize) {
        let next = Progress { position, scroll };
        if self.map.get(path) != Some(&next) {
            self.map.insert(path.to_path_buf(), next);
            if self.dirty_since.is_none() {
                self.dirty_since = Some(Instant::now());
            }
        }
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty_since.is_some()
    }

    pub fn flush_if_due(&mut self, delay: Duration) {
        if let Some(since) = self.dirty_since {
            if since.elapsed() >= delay {
                self.flush_now();
            }
        }
    }

    pub fn flush_now(&mut self) {
        if self.dirty_since.take().is_some() {
            let _ = save_progress(&self.map);
        }
    }
}

pub fn config_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config/books/config.conf")
}

pub fn progress_path() -> PathBuf {
    config_path().with_file_name("progress.conf")
}

pub fn write_atomic(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_file_name(format!(
        ".{}.tmp.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("books"),
        std::process::id()
    ));
    {
        let mut file = File::create(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)
}

pub fn load_config() -> Config {
    let mut cfg = Config::default();
    if let Ok(text) = fs::read_to_string(config_path()) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("view=") {
                cfg.view = if v == "list" {
                    ViewMode::List
                } else {
                    ViewMode::Grid
                };
            } else if let Some(value) = line.strip_prefix("theme=") {
                cfg.theme = if value == "light" {
                    Theme::Light
                } else {
                    Theme::Dark
                };
            } else if let Some(wpm) = line.strip_prefix("wpm=") {
                if let Ok(val) = wpm.parse::<u16>() {
                    cfg.zen_wpm = val.clamp(90, 900);
                }
            } else if let Some(chunk) = line.strip_prefix("chunk=") {
                if let Ok(val) = chunk.parse::<usize>() {
                    cfg.zen_chunk = val.clamp(1, 3);
                }
            } else if let Some(r) = line.strip_prefix("root=") {
                let p = PathBuf::from(r);
                if p.exists() {
                    cfg.roots.push(p);
                }
            }
        }
    }
    cfg
}

pub fn save_config(config: &Config) -> io::Result<()> {
    let theme = if config.theme == Theme::Light {
        "light"
    } else {
        "dark"
    };
    let mut out = format!(
        "view={}\ntheme={theme}\nwpm={}\nchunk={}\n",
        config.view.as_str(),
        config.zen_wpm.clamp(90, 900),
        config.zen_chunk.clamp(1, 3),
    );
    for root in &config.roots {
        out.push_str(&format!("root={}\n", root.display()));
    }
    write_atomic(&config_path(), &out)
}

pub fn parse_progress(text: &str) -> HashMap<PathBuf, Progress> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let fields: Vec<_> = line.split('\t').collect();
        let parsed = match fields.as_slice() {
            [path, chapter] => chapter.parse().ok().map(|chapter| (path, chapter, 0, 0)),
            [path, chapter, scroll] => chapter
                .parse()
                .ok()
                .map(|chapter| (path, chapter, scroll.parse().unwrap_or(0), 0)),
            [path, chapter, scroll, word] => chapter.parse().ok().map(|chapter| {
                (
                    path,
                    chapter,
                    scroll.parse().unwrap_or(0),
                    word.parse().unwrap_or(0),
                )
            }),
            _ => None,
        };
        if let Some((path, chapter, scroll, word)) = parsed {
            map.insert(
                path.into(),
                Progress {
                    position: Position { chapter, word },
                    scroll,
                },
            );
        }
    }
    map
}

pub fn load_progress() -> HashMap<PathBuf, Progress> {
    fs::read_to_string(progress_path())
        .map(|text| parse_progress(&text))
        .unwrap_or_default()
}

pub fn save_progress_to_path(path: &Path, progress: &HashMap<PathBuf, Progress>) -> io::Result<()> {
    let mut out = String::new();
    for (book, entry) in progress {
        out.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            book.display(),
            entry.position.chapter,
            entry.scroll,
            entry.position.word
        ));
    }
    write_atomic(path, &out)
}

pub fn save_progress(progress: &HashMap<PathBuf, Progress>) -> io::Result<()> {
    save_progress_to_path(&progress_path(), progress)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_progress_lines_with_tabs_and_ignores_junk() {
        let map = parse_progress("/books/a.epub\t3\n/bad line\n/books/b.epub\tx\n/c\t0\n");
        assert_eq!(map.len(), 2);
        assert_eq!(map[&PathBuf::from("/books/a.epub")].position.chapter, 3);
        assert_eq!(map[&PathBuf::from("/c")].position.chapter, 0);
        let saved = parse_progress("/books/new.epub\t4\t12\n");
        assert_eq!(saved[&PathBuf::from("/books/new.epub")].scroll, 12);
        assert_eq!(saved[&PathBuf::from("/books/new.epub")].position.word, 0);
        let with_word = parse_progress("/books/word.epub\t4\t12\t37\n");
        assert_eq!(
            with_word[&PathBuf::from("/books/word.epub")].position.word,
            37
        );
    }

    #[test]
    fn atomic_progress_write_round_trips() {
        let dir = std::env::temp_dir().join(format!("books-atomic-test-{}", std::process::id()));
        let path = dir.join("progress.conf");
        let mut map = HashMap::new();
        map.insert(
            PathBuf::from("/books/test.pdf"),
            Progress {
                position: Position {
                    chapter: 7,
                    word: 19,
                },
                scroll: 4,
            },
        );
        save_progress_to_path(&path, &map).expect("save atomic");
        let loaded = parse_progress(&fs::read_to_string(&path).expect("read back"));
        assert_eq!(
            loaded[&PathBuf::from("/books/test.pdf")].position,
            Position {
                chapter: 7,
                word: 19
            }
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
