pub mod roots;
pub mod ui;

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
};

use ratatui_image::{Resize, ResizeEncodeRender, picker::Picker, protocol::StatefulProtocol};

use crate::book::{self, Format, Metadata};

pub struct Book {
    pub title: String,
    pub author: String,
    pub search_key: String,
    pub path: PathBuf,
    pub format: Format,
    pub size: u64,
    pub cover: RefCell<Option<StatefulProtocol>>,
    pub cover_requested: Cell<bool>,
    pub cover_done: Cell<bool>,
}

pub struct Library {
    pub books: Vec<Book>,
    pub duplicates: Vec<Vec<PathBuf>>,
}

impl Library {
    pub fn empty() -> Self {
        Self {
            books: Vec::new(),
            duplicates: Vec::new(),
        }
    }
}

pub struct CoverQueue {
    queue: VecDeque<PathBuf>,
    queued: HashSet<PathBuf>,
    loaded: HashSet<PathBuf>,
}

impl CoverQueue {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            queued: HashSet::new(),
            loaded: HashSet::new(),
        }
    }
}

pub struct CoverLoader {
    shared: Arc<(Mutex<CoverQueue>, Condvar)>,
    pub rx: mpsc::Receiver<(PathBuf, Option<StatefulProtocol>)>,
}

impl CoverLoader {
    pub fn spawn(picker: Picker) -> Self {
        let shared = Arc::new((Mutex::new(CoverQueue::new()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        for _ in 0..4 {
            let q = Arc::clone(&shared);
            let tx = tx.clone();
            let worker_picker = picker.clone();
            thread::spawn(move || {
                loop {
                    let path = {
                        let (lock, cvar) = &*q;
                        let mut state = lock.lock().unwrap();
                        while state.queue.is_empty() {
                            state = cvar.wait(state).unwrap();
                        }
                        let Some(p) = state.queue.pop_front() else {
                            continue;
                        };
                        if !state.loaded.insert(p.clone()) {
                            continue;
                        }
                        p
                    };
                    let cover_bytes = match Format::from_path(&path) {
                        Some(Format::Pdf) => book::pdf::read_cover(&path).ok().flatten(),
                        Some(Format::Epub) => book::epub::read_cover(&path).ok().flatten(),
                        None => None,
                    };
                    let proto = cover_bytes
                        .and_then(|bytes| image::load_from_memory(&bytes).ok())
                        .map(|img| {
                            let thumb = img.thumbnail(360, 540);
                            let mut p = worker_picker.new_resize_protocol(thumb);
                            let area = ratatui::layout::Rect::new(0, 0, 18, 8);
                            let sz = p.size_for(Resize::Fit(None), area);
                            ResizeEncodeRender::resize_encode(&mut p, &Resize::Fit(None), sz);
                            p
                        });
                    if tx.send((path, proto)).is_err() {
                        break;
                    }
                }
            });
        }
        Self { shared, rx }
    }

    /// Prioritizes visible book covers without duplicating queue entries.
    pub fn enqueue_priority(&self, path: PathBuf) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if state.loaded.contains(&path) || !state.queued.insert(path.clone()) {
            return;
        }
        state.queue.push_front(path);
        cvar.notify_one();
    }

    /// Queues remaining covers lazily at the back of the queue.
    pub fn enqueue_back(&self, path: PathBuf) {
        let (lock, cvar) = &*self.shared;
        let mut state = lock.lock().unwrap();
        if state.loaded.contains(&path) || !state.queued.insert(path.clone()) {
            return;
        }
        state.queue.push_back(path);
        cvar.notify_one();
    }
}

pub fn make_search_key(title: &str, author: &str, path: &Path) -> String {
    format!("{}\n{}\n{}", title, author, path.to_string_lossy()).to_lowercase()
}

pub fn book_matches(book: &Book, query_lower: &str) -> bool {
    query_lower.is_empty() || book.search_key.contains(query_lower)
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        format!("{}…", taken.chars().take(max_chars - 1).collect::<String>())
    } else {
        taken
    }
}

pub fn wrap_title(title: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut lines = vec![String::new()];
    for word in title.split_whitespace() {
        let line = lines.last_mut().unwrap();
        let added = word.chars().count() + usize::from(!line.is_empty());
        if line.chars().count() + added <= width {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        } else if lines.len() < 2 {
            lines.push(truncate(word, width));
        } else {
            let last = lines.last_mut().unwrap();
            *last = truncate(&format!("{last}…"), width);
            break;
        }
    }
    lines.join("\n")
}

pub fn load_metadata_async(library: &Library, sender: mpsc::Sender<(PathBuf, Metadata)>) {
    let paths: Vec<(PathBuf, Format)> = library
        .books
        .iter()
        .map(|book| (book.path.clone(), book.format))
        .collect();
    thread::spawn(move || {
        for (path, format) in paths {
            let meta = match format {
                Format::Epub => book::epub::read_metadata(&path),
                Format::Pdf => book::pdf::read_metadata(&path),
            };
            if let Ok(metadata) = meta {
                if sender.send((path, metadata)).is_err() {
                    break;
                }
            }
        }
    });
}

/// Scans library roots and groups identical files using O(N) byte-size buckets
/// before comparing contents.
pub fn scan_library(roots: &[PathBuf]) -> io::Result<Library> {
    let mut files = Vec::new();
    for root in roots {
        collect_books(root, &mut files)?;
    }
    files.sort();
    files.dedup();

    let mut books: Vec<Book> = Vec::new();
    let mut duplicates: Vec<Vec<PathBuf>> = Vec::new();
    let mut by_size: HashMap<u64, Vec<usize>> = HashMap::new();

    for path in files {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        let size = meta.len();
        let mut duplicate_index = None;
        if let Some(candidates) = by_size.get(&size) {
            for &idx in candidates {
                if same_file(&path, &books[idx].path).unwrap_or(false) {
                    duplicate_index = Some(idx);
                    break;
                }
            }
        }

        if let Some(idx) = duplicate_index {
            if let Some(group) = duplicates
                .iter_mut()
                .find(|group| group.contains(&books[idx].path))
            {
                group.push(path);
            } else {
                duplicates.push(vec![books[idx].path.clone(), path]);
            }
        } else {
            let fallback = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Sin título")
                .to_string();
            let search_key = make_search_key(&fallback, "", &path);
            let format = Format::from_path(&path).unwrap_or(Format::Epub);
            let new_idx = books.len();
            books.push(Book {
                title: fallback,
                author: String::new(),
                search_key,
                path,
                format,
                size,
                cover: RefCell::new(None),
                cover_requested: Cell::new(false),
                cover_done: Cell::new(false),
            });
            by_size.entry(size).or_default().push(new_idx);
        }
    }

    books.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    Ok(Library { books, duplicates })
}

pub fn collect_books(path: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    if path.is_dir() {
        let Ok(entries) = fs::read_dir(path) else {
            return Ok(());
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with('.'))
            {
                continue;
            }
            collect_books(&p, files)?;
        }
    } else if Format::from_path(path).is_some() {
        files.push(path.to_path_buf());
    }
    Ok(())
}

fn same_file(left: &Path, right: &Path) -> io::Result<bool> {
    if left == right {
        return Ok(true);
    }
    let left_meta = fs::metadata(left)?;
    let right_meta = fs::metadata(right)?;
    if left_meta.len() != right_meta.len() {
        return Ok(false);
    }

    let mut left_file = File::open(left)?;
    let mut right_file = File::open(right)?;
    let mut left_buf = [0; 8192];
    let mut right_buf = [0; 8192];

    loop {
        let lr = left_file.read(&mut left_buf)?;
        let rr = right_file.read(&mut right_buf)?;
        if lr != rr {
            return Ok(false);
        }
        if lr == 0 {
            return Ok(true);
        }
        if left_buf[..lr] != right_buf[..rr] {
            return Ok(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_title_author_and_path_case_insensitively() {
        let title = "The Left Hand of Darkness".to_string();
        let author = "Ursula Le Guin".to_string();
        let path = PathBuf::from("/books/darkness.epub");
        let book = Book {
            search_key: make_search_key(&title, &author, &path),
            title,
            author,
            path,
            format: Format::Epub,
            size: 0,
            cover: RefCell::new(None),
            cover_requested: Cell::new(false),
            cover_done: Cell::new(false),
        };
        assert!(book_matches(&book, "ursula"));
        assert!(book_matches(&book, "darkness.epub"));
        assert!(book_matches(&book, "left hand"));
        assert!(!book_matches(&book, "tolkien"));
    }

    #[test]
    fn wraps_long_titles_to_two_lines() {
        let title = wrap_title("A very long book title for the shelf", 12);
        assert_eq!(title.lines().count(), 2);
        assert!(title.ends_with('…'));
        assert!(title.lines().all(|line| line.chars().count() <= 12));
    }

    #[test]
    fn size_bucketed_duplicate_scan_groups_identical_files() {
        let dir = std::env::temp_dir().join(format!("books-dup-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.epub"), b"same-content").unwrap();
        fs::write(dir.join("b.epub"), b"same-content").unwrap();
        fs::write(dir.join("c.epub"), b"diff-content").unwrap();
        let lib = scan_library(&[dir.clone()]).unwrap();
        assert_eq!(lib.books.len(), 2);
        assert_eq!(lib.duplicates.len(), 1);
        assert_eq!(lib.duplicates[0].len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
