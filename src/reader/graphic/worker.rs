//! Asynchronous MuPDF render worker pool, priority queue, and bounded LRU cache.

use std::{
    collections::{HashMap, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread::{self, JoinHandle},
};

use mupdf::{Colorspace, Document, Matrix, Rect, TextPage, TextPageFlags};

use super::{
    kitty::UploadedImage,
    recolor::{RecolorOptions, apply_recolor},
    viewport::{Rotation, page_ctm},
};

pub const DEFAULT_CACHE_CAPACITY: usize = 20;
const WORKER_COUNT: usize = 2;

#[derive(Clone, Debug)]
pub struct WordBox {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub text: String,
}

impl WordBox {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x0 && x < self.x1 && y >= self.y0 && y < self.y1
    }

    pub fn rect(&self) -> Rect {
        Rect::new(self.x0, self.y0, self.x1, self.y1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Internal { page: usize },
    External(String),
}

#[derive(Clone, Debug)]
pub struct PageLink {
    pub bounds: Rect,
    pub target: LinkTarget,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RenderKey {
    pub page: usize,
    pub scale_bits: u32,
    pub rotation: Rotation,
    pub recolor: RecolorOptions,
    pub epub_layout: Option<(u32, u32, u32)>,
}

impl RenderKey {
    pub fn new(
        page: usize,
        scale: f32,
        rotation: Rotation,
        recolor: RecolorOptions,
        epub_layout: Option<(f32, f32, f32)>,
    ) -> Self {
        Self {
            page,
            scale_bits: scale.to_bits(),
            rotation,
            recolor,
            epub_layout: epub_layout.map(|(w, h, em)| (w.to_bits(), h.to_bits(), em.to_bits())),
        }
    }

    pub fn scale(&self) -> f32 {
        f32::from_bits(self.scale_bits)
    }

    pub fn epub_layout_f32(&self) -> Option<(f32, f32, f32)> {
        self.epub_layout
            .map(|(w, h, em)| (f32::from_bits(w), f32::from_bits(h), f32::from_bits(em)))
    }
}

pub struct RenderedPage {
    pub key: RenderKey,
    pub width: u32,
    pub height: u32,
    pub ctm: Matrix,
    pub origin: (i32, i32),
    pub rgb: Vec<u8>,
    pub words: Vec<WordBox>,
    pub links: Vec<PageLink>,
}

struct RenderJob {
    key: RenderKey,
    generation: u64,
}

#[derive(Default)]
struct WorkQueue {
    high: VecDeque<RenderJob>,
    low: VecDeque<RenderJob>,
    generation: u64,
    shutdown: bool,
}

pub struct RenderService {
    queue: Arc<(Mutex<WorkQueue>, Condvar)>,
    rx: mpsc::Receiver<RenderedPage>,
    workers: Vec<JoinHandle<()>>,
}

impl RenderService {
    pub fn new(path: PathBuf) -> Self {
        let queue = Arc::new((Mutex::new(WorkQueue::default()), Condvar::new()));
        let (tx, rx) = mpsc::channel();
        let mut workers = Vec::with_capacity(WORKER_COUNT);
        for _ in 0..WORKER_COUNT {
            let q = Arc::clone(&queue);
            let tx = tx.clone();
            let p = path.clone();
            workers.push(thread::spawn(move || worker_loop(p, q, tx)));
        }
        Self { queue, rx, workers }
    }

    pub fn bump_generation(&self) -> u64 {
        let (lock, _) = &*self.queue;
        let mut state = lock.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.high.clear();
        state.low.clear();
        state.generation
    }

    pub fn request(&self, key: RenderKey, generation: u64, high_priority: bool) {
        let (lock, cvar) = &*self.queue;
        let mut state = lock.lock().unwrap();
        if generation != state.generation || state.shutdown {
            return;
        }
        let target = if high_priority {
            &mut state.high
        } else {
            &mut state.low
        };
        if target.iter().any(|job| job.key == key) {
            return;
        }
        if high_priority {
            state.low.retain(|job| job.key != key);
            state.high.push_back(RenderJob { key, generation });
        } else if !state.high.iter().any(|job| job.key == key) {
            state.low.push_back(RenderJob { key, generation });
        }
        cvar.notify_one();
    }

    pub fn drain_ready(&self) -> Vec<RenderedPage> {
        let mut ready = Vec::new();
        while let Ok(page) = self.rx.try_recv() {
            ready.push(page);
        }
        ready
    }
}

impl Drop for RenderService {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.queue;
            let mut state = lock.lock().unwrap();
            state.shutdown = true;
            state.high.clear();
            state.low.clear();
            cvar.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

fn worker_loop(
    path: PathBuf,
    queue: Arc<(Mutex<WorkQueue>, Condvar)>,
    tx: mpsc::Sender<RenderedPage>,
) {
    let Ok(mut doc) = Document::open(path.as_path()) else {
        return;
    };
    let is_reflowable = doc.is_reflowable().unwrap_or(false);
    let mut current_layout: Option<(u32, u32, u32)> = None;

    loop {
        let job = {
            let (lock, cvar) = &*queue;
            let mut state = lock.lock().unwrap();
            loop {
                if state.shutdown {
                    return;
                }
                let next = state.high.pop_front().or_else(|| state.low.pop_front());
                if let Some(job) = next {
                    if job.generation == state.generation {
                        break job;
                    }
                    continue;
                }
                state = cvar.wait(state).unwrap();
            }
        };

        if is_reflowable {
            if let Some(layout_key) = job.key.epub_layout {
                if current_layout != Some(layout_key) {
                    if let Some((w, h, em)) = job.key.epub_layout_f32() {
                        if doc.layout(w, h, em).is_ok() {
                            current_layout = Some(layout_key);
                        }
                    }
                }
            }
        }

        if let Ok(rendered) = render_page(&doc, &job.key) {
            if tx.send(rendered).is_err() {
                return;
            }
        }
    }
}

pub fn render_page(doc: &Document, key: &RenderKey) -> io::Result<RenderedPage> {
    let page_count = doc.page_count().map_err(io::Error::other)?;
    if page_count <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "document has no pages",
        ));
    }
    let page_idx = (key.page as i32).clamp(0, page_count - 1);
    let page = doc.load_page(page_idx).map_err(io::Error::other)?;
    let ctm = page_ctm(key.scale(), key.rotation);
    let pixmap = page
        .to_pixmap(&ctm, &Colorspace::device_rgb(), false, true)
        .map_err(io::Error::other)?;
    let width = pixmap.width();
    let height = pixmap.height();
    let stride = pixmap.stride() as usize;
    let origin = pixmap.origin();
    let mut rgb = Vec::with_capacity((width * height * 3) as usize);
    for row in pixmap.samples().chunks(stride).take(height as usize) {
        rgb.extend_from_slice(&row[..(width as usize) * 3]);
    }
    apply_recolor(&mut rgb, key.recolor);

    let text_page = page
        .to_text_page(TextPageFlags::empty())
        .map_err(io::Error::other)?;
    let words = extract_words(&text_page);

    let links = page
        .links()
        .map(|iter| {
            iter.filter_map(|link| {
                let target = if let Some(dest) = link.dest {
                    LinkTarget::Internal {
                        page: (dest.loc.page_number as usize)
                            .min(page_count.saturating_sub(1) as usize),
                    }
                } else if !link.uri.is_empty() {
                    LinkTarget::External(link.uri)
                } else {
                    return None;
                };
                Some(PageLink {
                    bounds: link.bounds,
                    target,
                })
            })
            .collect()
        })
        .unwrap_or_default();

    Ok(RenderedPage {
        key: key.clone(),
        width,
        height,
        ctm,
        origin,
        rgb,
        words,
        links,
    })
}

pub fn extract_words(text: &TextPage) -> Vec<WordBox> {
    let mut result = Vec::new();
    for block in text.blocks() {
        for line in block.lines() {
            let mut word: Option<WordBox> = None;
            for ch in line.chars() {
                let Some(c) = ch.char() else { continue };
                if !c.is_alphanumeric() && c != '\'' && c != '’' && c != '-' {
                    if let Some(w) = word.take() {
                        result.push(w);
                    }
                    continue;
                }
                let q = ch.quad();
                let points = [q.ul, q.ur, q.ll, q.lr];
                let (x0, x1) = points
                    .iter()
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                        (lo.min(p.x), hi.max(p.x))
                    });
                let (y0, y1) = points
                    .iter()
                    .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), p| {
                        (lo.min(p.y), hi.max(p.y))
                    });
                if let Some(w) = &mut word {
                    w.text.push(c);
                    w.x0 = w.x0.min(x0);
                    w.y0 = w.y0.min(y0);
                    w.x1 = w.x1.max(x1);
                    w.y1 = w.y1.max(y1);
                } else {
                    word = Some(WordBox {
                        x0,
                        y0,
                        x1,
                        y1,
                        text: c.to_string(),
                    });
                }
            }
            if let Some(w) = word.take() {
                result.push(w);
            }
        }
    }
    result
}

pub fn compute_page_word_counts(
    path: &Path,
    epub_layout: Option<(f32, f32, f32)>,
) -> io::Result<Vec<usize>> {
    let mut doc = Document::open(path).map_err(io::Error::other)?;
    if doc.is_reflowable().unwrap_or(false) {
        if let Some((w, h, em)) = epub_layout {
            doc.layout(w, h, em).map_err(io::Error::other)?;
        }
    }
    let count = doc.page_count().map_err(io::Error::other)?;
    let mut counts = Vec::with_capacity(count.max(0) as usize);
    for idx in 0..count {
        let page = doc.load_page(idx).map_err(io::Error::other)?;
        let text = page
            .to_text_page(TextPageFlags::empty())
            .map_err(io::Error::other)?;
        counts.push(extract_words(&text).len());
    }
    Ok(counts)
}

pub fn page_for_word(counts: &[usize], word: usize) -> usize {
    let mut start = 0;
    for (page, &count) in counts.iter().enumerate() {
        if count > 0 && word < start + count {
            return page;
        }
        start += count;
    }
    counts.len().saturating_sub(1)
}

pub fn page_start_word(counts: &[usize], page: usize) -> usize {
    counts.iter().take(page).sum()
}

pub struct CachedEntry {
    pub page: RenderedPage,
    pub uploaded: Option<UploadedImage>,
    last_used: u64,
}

pub struct PageLruCache {
    capacity: usize,
    tick: u64,
    entries: HashMap<RenderKey, CachedEntry>,
}

impl PageLruCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            tick: 0,
            entries: HashMap::new(),
        }
    }

    pub fn contains(&self, key: &RenderKey) -> bool {
        self.entries.contains_key(key)
    }

    pub fn get_mut(&mut self, key: &RenderKey) -> Option<&mut CachedEntry> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let entry = self.entries.get_mut(key)?;
        entry.last_used = tick;
        Some(entry)
    }

    pub fn get(&self, key: &RenderKey) -> Option<&CachedEntry> {
        self.entries.get(key)
    }

    pub fn insert(
        &mut self,
        key: RenderKey,
        page: RenderedPage,
        uploaded: Option<UploadedImage>,
        pinned: &[RenderKey],
    ) -> Vec<UploadedImage> {
        self.tick = self.tick.wrapping_add(1);
        let tick = self.tick;
        let mut evicted = Vec::new();
        if let Some(old) = self.entries.insert(
            key,
            CachedEntry {
                page,
                uploaded,
                last_used: tick,
            },
        ) {
            if let Some(img) = old.uploaded {
                evicted.push(img);
            }
        }
        while self.entries.len() > self.capacity {
            let candidate = self
                .entries
                .iter()
                .filter(|(k, _)| !pinned.contains(k))
                .min_by_key(|(_, v)| v.last_used)
                .map(|(k, _)| k.clone());
            let Some(evict_key) = candidate else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict_key) {
                if let Some(img) = removed.uploaded {
                    evicted.push(img);
                }
            }
        }
        evicted
    }

    pub fn clear(&mut self) -> Vec<UploadedImage> {
        self.entries
            .drain()
            .filter_map(|(_, entry)| entry.uploaded)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn page_word_ranges_round_trip_and_clamp() {
        let counts = [3, 0, 4];
        assert_eq!(page_for_word(&counts, 0), 0);
        assert_eq!(page_for_word(&counts, 3), 2);
        assert_eq!(page_for_word(&counts, 99), 2);
        assert_eq!(page_start_word(&counts, 2), 3);
    }

    #[test]
    fn lru_cache_evicts_oldest_unpinned_entry() {
        let mut cache = PageLruCache::new(2);
        let dummy = |page: usize| {
            let key = RenderKey::new(
                page,
                1.0,
                Rotation::Deg0,
                RecolorOptions::new(false, false),
                None,
            );
            let rendered = RenderedPage {
                key: key.clone(),
                width: 1,
                height: 1,
                ctm: Matrix::IDENTITY,
                origin: (0, 0),
                rgb: vec![0, 0, 0],
                words: Vec::new(),
                links: Vec::new(),
            };
            (key, rendered)
        };
        let (k0, p0) = dummy(0);
        let (k1, p1) = dummy(1);
        let (k2, p2) = dummy(2);
        cache.insert(k0.clone(), p0, None, &[]);
        cache.insert(k1.clone(), p1, None, &[]);
        // Touch k0 so k1 becomes LRU, then pin k1 so k0 must be evicted.
        let _ = cache.get_mut(&k0);
        cache.insert(k2.clone(), p2, None, &[k1.clone()]);
        assert!(!cache.contains(&k0));
        assert!(cache.contains(&k1));
        assert!(cache.contains(&k2));
    }

    #[test]
    fn renders_minimal_pdf_with_words_and_internal_link() {
        let path = crate::book::pdf::test_util::write_temp_pdf("render");
        let doc = Document::open(path.as_path()).expect("open");
        let key = RenderKey::new(
            0,
            1.0,
            Rotation::Deg0,
            RecolorOptions::new(false, false),
            None,
        );
        let rendered = render_page(&doc, &key).expect("render page 0");
        assert!(rendered.width > 0 && rendered.height > 0);
        assert_eq!(
            rendered.rgb.len(),
            (rendered.width * rendered.height * 3) as usize
        );
        let joined: Vec<_> = rendered.words.iter().map(|w| w.text.as_str()).collect();
        assert!(joined.contains(&"Hello"), "{joined:?}");
        assert!(
            rendered
                .links
                .iter()
                .any(|l| l.target == LinkTarget::Internal { page: 1 }),
            "{:?}",
            rendered.links
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn work_queue_drops_stale_generation_jobs() {
        let mut queue = WorkQueue::default();
        let k0 = RenderKey::new(
            0,
            1.0,
            Rotation::Deg0,
            RecolorOptions::new(false, false),
            None,
        );
        let k1 = RenderKey::new(
            1,
            1.0,
            Rotation::Deg0,
            RecolorOptions::new(false, false),
            None,
        );
        queue.high.push_back(RenderJob {
            key: k0,
            generation: 1,
        });
        queue.generation = 2;
        queue.high.push_back(RenderJob {
            key: k1.clone(),
            generation: 2,
        });
        let kept: Vec<_> = queue
            .high
            .into_iter()
            .filter(|j| j.generation == queue.generation)
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].key, k1);
    }
}
