//! Zathura-grade, Kitty-only graphical reader for EPUB and PDF documents.
//! MuPDF is AGPL-3.0 licensed.

pub mod kitty;
pub mod lookup;
pub mod nav;
pub mod recolor;
pub mod search;
pub mod ui;
pub mod viewport;
pub mod worker;

use std::{
    collections::{HashMap, HashSet},
    io::{self, Write},
    path::Path,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind},
    execute,
    terminal::{self, Clear, ClearType},
};
use mupdf::{Document, Point, Rect};

use crate::{
    reader::graphic::{
        kitty::{HighlightRect, OverlayCanvas, PlacementSpec, Z_PAGE},
        lookup::{DictionaryResult, copy_to_clipboard, lookup_definition, open_external_url},
        nav::{
            ActiveHint, HintMatch, HintSession, JumpList, JumpLocation, Marks, ReaderCommand,
            TocEntry, flatten_outlines, generate_hint_labels, parse_command,
        },
        recolor::RecolorOptions,
        search::{SearchResult, SearchState, spawn_search},
        ui::{
            PromptState, StatusBarInfo, clear_content_cells, draw_dict_popup, draw_help_popup,
            draw_link_hints, draw_loading_indicator, draw_status_bar, draw_toc_popup,
        },
        viewport::{
            FitMode, PageSize, Rotation, Viewport, VisibleSlice, page_pt_to_img_px,
            page_rect_to_viewport_rect, screen_cell_to_page_pt,
        },
        worker::{
            DEFAULT_CACHE_CAPACITY, LinkTarget, PageLruCache, RenderKey, RenderService,
            compute_page_word_counts, page_for_word, page_start_word,
        },
    },
    theme::Palette,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InitialAnchor {
    /// For EPUB: zero-based global word offset across spine chapters.
    GlobalWord(usize),
    /// For PDF: zero-based page index and zero-based word offset within that page.
    Page { page: usize, word: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitTarget {
    TextReader,
    ZenReader,
    Library,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphicExit {
    pub dark_mode: bool,
    pub target: ExitTarget,
    pub page: usize,
    pub word_in_page: usize,
    pub global_word: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputMode {
    Normal,
    SearchForward,
    SearchBackward,
    Command,
    HintMode,
    Toc,
    Dictionary,
    Help,
    PendingMarkSet,
    PendingMarkJump,
    PendingG,
}

struct SelectionState {
    page: usize,
    anchor_word: Option<usize>,
    word_range: Option<(usize, usize)>,
    points: Option<(Point, Point)>,
    dragging: bool,
    last_click: Option<(Instant, u16, u16)>,
}

impl Default for SelectionState {
    fn default() -> Self {
        Self {
            page: 0,
            anchor_word: None,
            word_range: None,
            points: None,
            dragging: false,
            last_click: None,
        }
    }
}

impl SelectionState {
    fn clear(&mut self) {
        self.anchor_word = None;
        self.word_range = None;
        self.points = None;
        self.dragging = false;
    }

    fn is_active(&self) -> bool {
        self.word_range.is_some() || self.points.is_some()
    }
}

fn terminal_metrics() -> io::Result<(u32, u32, u16, u16)> {
    let s = terminal::window_size()?;
    if s.columns == 0 || s.rows < 2 || s.width == 0 || s.height == 0 {
        return Err(io::Error::other("Kitty pixel metrics unavailable"));
    }
    Ok((s.width as u32, s.height as u32, s.columns, s.rows))
}

fn epub_page_layout_spec(
    window_w_px: u32,
    viewport_h_px: u32,
    cell_w: f32,
    font_size: f32,
) -> (f32, f32, f32) {
    let target = (font_size * 0.55 * 72.0).min(window_w_px as f32 * 0.86);
    let cols = (target / cell_w).floor().max(1.0);
    let width = (cols * cell_w).floor().max(100.0);
    (width, viewport_h_px.max(100) as f32, font_size)
}

fn read_doc_metadata_and_pages(
    path: &Path,
    epub_layout: Option<(f32, f32, f32)>,
) -> io::Result<(bool, Vec<PageSize>, Vec<TocEntry>)> {
    let mut doc = Document::open(path).map_err(io::Error::other)?;
    let is_reflowable = doc.is_reflowable().unwrap_or(false);
    if is_reflowable {
        if let Some((w, h, em)) = epub_layout {
            doc.layout(w, h, em).map_err(io::Error::other)?;
        }
    }
    let count = doc.page_count().map_err(io::Error::other)?.max(0) as usize;
    if count == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "El documento no tiene páginas",
        ));
    }
    let mut sizes = Vec::with_capacity(count);
    for idx in 0..count {
        let page = doc.load_page(idx as i32).map_err(io::Error::other)?;
        let bounds = page.bounds().map_err(io::Error::other)?;
        sizes.push(PageSize {
            width_pt: (bounds.x1 - bounds.x0).max(1.0),
            height_pt: (bounds.y1 - bounds.y0).max(1.0),
        });
    }
    let toc = doc
        .outlines()
        .map(|outlines| flatten_outlines(&outlines, count))
        .unwrap_or_default();
    Ok((is_reflowable, sizes, toc))
}

/// Fast, zero-disk-I/O selection rectangles from cached page word boxes.
fn selection_rects_for_page(
    page_idx: usize,
    words: &[worker::WordBox],
    selection: &SelectionState,
) -> Vec<Rect> {
    if selection.page != page_idx {
        return Vec::new();
    }
    let mut rects = Vec::new();
    if let Some((s, e)) = selection.word_range {
        if let Some(slice) = words.get(s..=e) {
            rects.extend(slice.iter().map(|w| w.rect()));
        }
    }
    add_line_gaps(&mut rects);
    rects
}

fn add_line_gaps(rects: &mut Vec<Rect>) {
    let gaps: Vec<_> = rects
        .windows(2)
        .filter_map(|pair| {
            let (left, right) = (pair[0], pair[1]);
            (left.y0.max(right.y0) < left.y1.min(right.y1)).then(|| {
                Rect::new(
                    left.x1.min(right.x0),
                    left.y0.min(right.y0),
                    left.x1.max(right.x0),
                    left.y1.max(right.y1),
                )
            })
        })
        .collect();
    rects.extend(gaps);
}

fn selected_text(words: &[worker::WordBox], selection: &SelectionState) -> String {
    let Some((start, end)) = selection.word_range else {
        return String::new();
    };
    words
        .get(start..=end)
        .unwrap_or_default()
        .iter()
        .map(|w| w.text.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn word_at(words: &[worker::WordBox], pt: Point) -> Option<usize> {
    words.iter().position(|w| w.contains(pt.x, pt.y))
}

fn filtered_toc<'a>(entries: &'a [TocEntry], filter: &str) -> Vec<&'a TocEntry> {
    let q = filter.trim().to_lowercase();
    if q.is_empty() {
        return entries.iter().collect();
    }
    entries
        .iter()
        .filter(|e| e.title.to_lowercase().contains(&q))
        .collect()
}

fn is_scroll_key(event: &Event) -> bool {
    matches!(
        event,
        Event::Key(k)
            if matches!(k.code, KeyCode::Down | KeyCode::Up | KeyCode::Char('j') | KeyCode::Char('k'))
    ) || matches!(
        event,
        Event::Mouse(m) if matches!(m.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp)
    )
}

fn build_active_hints(
    slices: &[VisibleSlice],
    cache: &PageLruCache,
    vp: &Viewport,
    build_key: &dyn Fn(usize) -> RenderKey,
) -> Vec<ActiveHint> {
    let mut raw: Vec<(u16, u16, usize, LinkTarget)> = Vec::new();
    let content_rows = vp.content_rows();
    for slice in slices {
        let key = build_key(slice.page);
        let Some(entry) = cache.get(&key) else {
            continue;
        };
        for link in &entry.page.links {
            if let Some(vrect) =
                page_rect_to_viewport_rect(slice, link.bounds, &entry.page.ctm, entry.page.origin)
            {
                let col = (vrect.x0 / vp.cell_w)
                    .floor()
                    .max(0.0)
                    .min(vp.cols.saturating_sub(4) as f32) as u16;
                let row = (vrect.y0 / vp.cell_h)
                    .floor()
                    .max(0.0)
                    .min(content_rows.saturating_sub(1) as f32) as u16;
                raw.push((col, row, slice.page, link.target.clone()));
            }
        }
    }
    let labels = generate_hint_labels(raw.len());
    raw.into_iter()
        .zip(labels)
        .map(|((col, row, page, target), label)| ActiveHint {
            label,
            page,
            col,
            row,
            target,
        })
        .collect()
}

fn center_scroll_on_rect(
    vp: &mut Viewport,
    page: usize,
    rect: Rect,
    scale: f32,
    rotation: Rotation,
) {
    let Some(geom) = vp.geoms.get(page) else {
        return;
    };
    let ctm = viewport::page_ctm(scale, rotation);
    let (_, py) = page_pt_to_img_px((rect.x0, rect.y0), &ctm, (0, 0));
    let target_y = geom.doc_y + py - (vp.viewport_h_px as f32 * 0.35);
    vp.scroll_y = target_y;
    vp.clamp_scroll();
}

pub fn run(path: &Path, mut dark_mode: bool, initial: InitialAnchor) -> io::Result<GraphicExit> {
    let mut out = io::stdout();
    execute!(out, Clear(ClearType::All))?;

    let result = run_inner(path, &mut out, &mut dark_mode, initial);

    let _ = kitty::delete_all(&mut out);
    let _ = out.write_all(b"\x1b[0m");
    let _ = out.flush();

    result
}

fn run_inner(
    path: &Path,
    out: &mut impl Write,
    dark_mode: &mut bool,
    initial: InitialAnchor,
) -> io::Result<GraphicExit> {
    let (win_w, win_h, cols, rows) = terminal_metrics()?;
    let cell_w = (win_w as f32 / cols as f32).max(1.0);
    let cell_h = (win_h as f32 / rows as f32).max(1.0);
    let viewport_h = ((rows.saturating_sub(1) as f32) * cell_h).floor().max(1.0) as u32;

    let mut epub_font_size = 36.0_f32;
    let probe_doc = Document::open(path).map_err(io::Error::other)?;
    let is_reflowable = probe_doc.is_reflowable().unwrap_or(false);
    drop(probe_doc);

    let format_label = if is_reflowable { "EPUB" } else { "PDF" };
    let mut epub_layout =
        is_reflowable.then(|| epub_page_layout_spec(win_w, viewport_h, cell_w, epub_font_size));
    let (_, page_sizes, toc_entries) = read_doc_metadata_and_pages(path, epub_layout)?;

    let mut vp = Viewport::new(page_sizes);
    vp.set_terminal_metrics(win_w, win_h, cols, rows);

    // Position at initial anchor: O(1) for PDF; word-count map only for EPUB GlobalWord.
    let mut epub_word_count_cache: HashMap<(u32, u32, u32), Vec<usize>> = HashMap::new();
    let mut anchor_word_in_page = 0usize;
    match initial {
        InitialAnchor::Page { page, word } => {
            vp.jump_to_page(page.min(vp.page_sizes.len().saturating_sub(1)));
            anchor_word_in_page = word;
        }
        InitialAnchor::GlobalWord(global_word) => {
            if let Some(layout) = epub_layout {
                if let Ok(counts) = compute_page_word_counts(path, Some(layout)) {
                    let key = (layout.0.to_bits(), layout.1.to_bits(), layout.2.to_bits());
                    let target_page = page_for_word(&counts, global_word);
                    let start = page_start_word(&counts, target_page);
                    anchor_word_in_page = global_word.saturating_sub(start);
                    epub_word_count_cache.insert(key, counts);
                    vp.jump_to_page(target_page);
                }
            } else {
                vp.jump_to_page(0);
            }
        }
    }

    let service = RenderService::new(path.to_path_buf());
    let mut render_gen = service.bump_generation();
    let mut cache = PageLruCache::new(DEFAULT_CACHE_CAPACITY);
    let mut next_image_id = 100u32;
    let overlay_id = std::process::id().max(1).saturating_add(500_000);
    let mut overlay = OverlayCanvas::new(overlay_id);
    let mut placed: HashMap<usize, (u32, u32)> = HashMap::new(); // page -> (image_id, placement_id)
    let mut cached_selection_rects: (usize, Vec<Rect>) = (usize::MAX, Vec::new());
    let mut selection_dirty = true;

    let mut invert_images = false;
    let mut mode = InputMode::Normal;
    let mut count_prefix = String::new();
    let mut prompt_buf = String::new();
    let mut toc_filter = String::new();
    let mut toc_selected = 0usize;
    let mut toc_scroll = 0usize;
    let mut hint_session: Option<HintSession> = None;
    let mut selection = SelectionState::default();
    let mut jump_list = JumpList::default();
    let mut marks = Marks::default();
    let mut search = SearchState::default();
    let (search_tx, search_rx) = mpsc::channel::<SearchResult>();
    let (dict_tx, dict_rx) = mpsc::channel::<DictionaryResult>();
    let mut dict_result: Option<DictionaryResult> = None;
    let mut dict_scroll = 0usize;

    let mut hud: Option<(String, Instant)> = None;
    let set_hud = |msg: String, hud_slot: &mut Option<(String, Instant)>| {
        *hud_slot = Some((msg, Instant::now() + Duration::from_secs(3)));
    };

    let mut needs_redraw = true;
    let mut needs_text_clear = false;
    let mut pending_event: Option<Event> = None;
    let mut last_metrics = (win_w, win_h, cols, rows);

    let recolor_for = |dark: bool, inv: bool| RecolorOptions::new(dark, inv);

    loop {
        // Expire transient HUD message.
        if let Some((_, expires)) = &hud {
            if Instant::now() >= *expires {
                hud = None;
                needs_redraw = true;
            }
        }

        // Check background search results.
        while let Ok(result) = search_rx.try_recv() {
            let cur_page = vp.current_page();
            let count = result.hits.len();
            if let Some(hit) = search.set_results(result, cur_page).cloned() {
                if let Some(scale) = vp.geoms.get(hit.page).map(|g| g.scale) {
                    let rot = vp.rotation;
                    center_scroll_on_rect(&mut vp, hit.page, hit.rect, scale, rot);
                }
                set_hud(format!("{count} coincidencias"), &mut hud);
            } else {
                set_hud("Sin coincidencias".to_string(), &mut hud);
            }
            needs_redraw = true;
        }

        // Check background dictionary results.
        while let Ok(result) = dict_rx.try_recv() {
            dict_result = Some(result);
            dict_scroll = 0;
            mode = InputMode::Dictionary;
            needs_redraw = true;
        }

        // Drain completed page renders from worker threads and upload to Kitty.
        let ready = service.drain_ready();
        if !ready.is_empty() {
            let slices_now = vp.visible_slices();
            let pinned: Vec<RenderKey> = slices_now
                .iter()
                .filter_map(|s| {
                    vp.geoms.get(s.page).map(|g| {
                        RenderKey::new(
                            s.page,
                            g.scale,
                            vp.rotation,
                            recolor_for(*dark_mode, invert_images),
                            epub_layout,
                        )
                    })
                })
                .collect();
            for page in ready {
                let recolor_now = recolor_for(*dark_mode, invert_images);
                if page.key.rotation != vp.rotation
                    || page.key.recolor != recolor_now
                    || page.key.epub_layout
                        != epub_layout.map(|(w, h, e)| (w.to_bits(), h.to_bits(), e.to_bits()))
                {
                    continue;
                }
                let img_id = next_image_id;
                next_image_id = next_image_id.wrapping_add(1).max(100);
                let uploaded =
                    kitty::upload_rgb(out, img_id, page.width, page.height, &page.rgb).ok();
                let evicted = cache.insert(page.key.clone(), page, uploaded, &pinned);
                for old in evicted {
                    let _ = kitty::delete_image(out, old.image_id);
                    placed.retain(|_, (id, _)| *id != old.image_id);
                }
                needs_redraw = true;
            }
        }

        if needs_redraw {
            let slices = vp.visible_slices();
            let recolor_now = recolor_for(*dark_mode, invert_images);

            // Request missing visible pages (high priority) and prefetch neighbors (low priority).
            let mut visible_pages = HashSet::new();
            for slice in &slices {
                visible_pages.insert(slice.page);
                let key = RenderKey::new(
                    slice.page,
                    slice.scale,
                    vp.rotation,
                    recolor_now,
                    epub_layout,
                );
                if !cache.contains(&key) {
                    service.request(key, render_gen, true);
                }
            }
            let cur = vp.current_page();
            let pf_start = cur.saturating_sub(2);
            let pf_end = (cur + 4).min(vp.page_sizes.len().saturating_sub(1));
            for p in pf_start..=pf_end {
                if visible_pages.contains(&p) {
                    continue;
                }
                if let Some(geom) = vp.geoms.get(p) {
                    let key = RenderKey::new(p, geom.scale, vp.rotation, recolor_now, epub_layout);
                    if !cache.contains(&key) {
                        service.request(key, render_gen, false);
                    }
                }
            }

            // Recompute selection rects when selection changed.
            if selection_dirty {
                if selection.is_active() {
                    let p = selection.page;
                    let words = vp
                        .geoms
                        .get(p)
                        .and_then(|g| {
                            let k =
                                RenderKey::new(p, g.scale, vp.rotation, recolor_now, epub_layout);
                            cache.get(&k).map(|e| e.page.words.clone())
                        })
                        .unwrap_or_default();
                    cached_selection_rects = (p, selection_rects_for_page(p, &words, &selection));
                } else {
                    cached_selection_rects = (usize::MAX, Vec::new());
                }
                selection_dirty = false;
            }

            // Build overlay highlight rectangles (search hits + active search + selection).
            let mut highlight_rects = Vec::new();
            for slice in &slices {
                let key = RenderKey::new(
                    slice.page,
                    slice.scale,
                    vp.rotation,
                    recolor_now,
                    epub_layout,
                );
                let Some(entry) = cache.get(&key) else {
                    continue;
                };
                for (hit_idx, hit) in search.hits_on_page(slice.page) {
                    if let Some(vr) = page_rect_to_viewport_rect(
                        slice,
                        hit.rect,
                        &entry.page.ctm,
                        entry.page.origin,
                    ) {
                        let rgba = if hit_idx == search.active_index {
                            [208, 135, 112, 150]
                        } else {
                            [235, 203, 139, 80]
                        };
                        highlight_rects.push(HighlightRect {
                            x0: vr.x0,
                            y0: vr.y0,
                            x1: vr.x1,
                            y1: vr.y1,
                            rgba,
                        });
                    }
                }
                if cached_selection_rects.0 == slice.page {
                    for &sr in &cached_selection_rects.1 {
                        if let Some(vr) = page_rect_to_viewport_rect(
                            slice,
                            sr,
                            &entry.page.ctm,
                            entry.page.origin,
                        ) {
                            highlight_rects.push(HighlightRect {
                                x0: vr.x0,
                                y0: vr.y0,
                                x1: vr.x1,
                                y1: vr.y1,
                                rgba: [94, 129, 172, 102],
                            });
                        }
                    }
                }
            }

            kitty::begin_sync(out)?;

            // Hide placements that scrolled off screen.
            let stale_pages: Vec<usize> = placed
                .keys()
                .copied()
                .filter(|p| !visible_pages.contains(p))
                .collect();
            for p in stale_pages {
                if let Some((img_id, pl_id)) = placed.remove(&p) {
                    kitty::hide_placement(out, img_id, pl_id)?;
                }
            }

            // Place every visible cached slice.
            let mut any_missing = false;
            for slice in &slices {
                let key = RenderKey::new(
                    slice.page,
                    slice.scale,
                    vp.rotation,
                    recolor_now,
                    epub_layout,
                );
                if let Some(entry) = cache.get_mut(&key) {
                    if let Some(uploaded) = &entry.uploaded {
                        let pl_id = (slice.page as u32).saturating_add(1);
                        if let Some((old_img, old_pl)) = placed.get(&slice.page).copied() {
                            if old_img != uploaded.image_id {
                                kitty::hide_placement(out, old_img, old_pl)?;
                            }
                        }
                        kitty::place_image(
                            out,
                            &PlacementSpec {
                                image_id: uploaded.image_id,
                                placement_id: pl_id,
                                col: slice.dest_col,
                                row: slice.dest_row,
                                cols: slice.dest_cols,
                                rows: slice.dest_rows,
                                src_x: slice.src_x,
                                src_y: slice.src_y,
                                src_w: slice.src_w,
                                src_h: slice.src_h,
                                z_index: Z_PAGE,
                            },
                        )?;
                        placed.insert(slice.page, (uploaded.image_id, pl_id));
                    }
                } else {
                    any_missing = true;
                }
            }

            // Composite search + selection highlight overlay.
            overlay.update(
                out,
                vp.viewport_w_px,
                vp.viewport_h_px,
                vp.cols,
                vp.content_rows(),
                &highlight_rects,
            )?;

            if needs_text_clear {
                clear_content_cells(out, vp.cols, vp.rows)?;
                needs_text_clear = false;
            }

            let palette = Palette::for_dark(*dark_mode);
            if any_missing && matches!(mode, InputMode::Normal) {
                draw_loading_indicator(out, vp.cols, vp.rows, &palette)?;
                needs_text_clear = true;
            }
            match mode {
                InputMode::HintMode => {
                    if let Some(session) = &hint_session {
                        draw_link_hints(out, &session.hints, &session.typed, &palette)?;
                    }
                }
                InputMode::Toc => {
                    let filtered = filtered_toc(&toc_entries, &toc_filter);
                    let owned: Vec<TocEntry> = filtered.into_iter().cloned().collect();
                    if toc_selected >= owned.len() {
                        toc_selected = owned.len().saturating_sub(1);
                    }
                    let vis_rows = ((vp.rows as usize * 75 / 100).max(10))
                        .min(vp.rows.saturating_sub(3) as usize)
                        .saturating_sub(2);
                    if toc_selected < toc_scroll {
                        toc_scroll = toc_selected;
                    } else if toc_selected >= toc_scroll + vis_rows && vis_rows > 0 {
                        toc_scroll = toc_selected + 1 - vis_rows;
                    }
                    draw_toc_popup(
                        out,
                        vp.cols,
                        vp.rows,
                        &owned,
                        toc_selected,
                        toc_scroll,
                        &toc_filter,
                        &palette,
                    )?;
                }
                InputMode::Dictionary => {
                    if let Some(res) = &dict_result {
                        draw_dict_popup(out, vp.cols, vp.rows, res, dict_scroll, &palette)?;
                    }
                }
                InputMode::Help => {
                    draw_help_popup(out, vp.cols, vp.rows, &palette)?;
                }
                _ => {}
            }

            let prompt = match mode {
                InputMode::SearchForward => PromptState::SearchForward(&prompt_buf),
                InputMode::SearchBackward => PromptState::SearchBackward(&prompt_buf),
                InputMode::Command => PromptState::Command(&prompt_buf),
                InputMode::HintMode => PromptState::HintMode(
                    hint_session
                        .as_ref()
                        .map(|s| s.typed.as_str())
                        .unwrap_or(""),
                ),
                _ => PromptState::None,
            };
            let search_summary = if search.searching {
                Some(format!("Buscando '{}'…", search.query))
            } else if !search.hits.is_empty() {
                Some(format!(
                    "{}/{} '{}'",
                    search.active_index + 1,
                    search.hits.len(),
                    search.query
                ))
            } else {
                None
            };
            draw_status_bar(
                out,
                vp.cols,
                vp.rows,
                &StatusBarInfo {
                    format_label,
                    page: vp.current_page(),
                    page_count: vp.page_sizes.len(),
                    zoom_percent: vp.display_zoom_percent(),
                    fit_mode: vp.fit_mode,
                    layout: vp.layout,
                    rotation: vp.rotation,
                    invert_images,
                    dark_mode: *dark_mode,
                    epub_font_size: is_reflowable.then_some(epub_font_size),
                    search_summary,
                    hud_message: hud.as_ref().map(|(m, _)| m.as_str()),
                    count_prefix: &count_prefix,
                    prompt,
                },
                &palette,
            )?;

            kitty::end_sync(out)?;
            needs_redraw = false;
        }

        // Wait briefly for input so background renders and HUD expiry stay responsive.
        let mut current_event = if let Some(ev) = pending_event.take() {
            ev
        } else if event::poll(Duration::from_millis(16))? {
            event::read()?
        } else {
            continue;
        };

        // Coalesce bursty drag / scroll events for silky 60fps interaction.
        if matches!(&current_event, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Drag(MouseButton::Left)))
        {
            while event::poll(Duration::ZERO)? {
                let next = event::read()?;
                if matches!(&next, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Drag(MouseButton::Left)))
                {
                    current_event = next;
                } else {
                    pending_event = Some(next);
                    break;
                }
            }
        } else if is_scroll_key(&current_event) {
            let mut extra = 0usize;
            while extra < 4 && event::poll(Duration::ZERO)? {
                let next = event::read()?;
                if next == current_event {
                    extra += 1;
                } else {
                    pending_event = Some(next);
                    break;
                }
            }
        }

        match current_event {
            Event::Resize(_, _) => {
                if let Ok((nw, nh, nc, nr)) = terminal_metrics() {
                    if (nw, nh, nc, nr) != last_metrics {
                        last_metrics = (nw, nh, nc, nr);
                        let (anchor_page, anchor_frac) = vp.capture_anchor();
                        let new_cell_w = (nw as f32 / nc as f32).max(1.0);
                        let new_vh = ((nr.saturating_sub(1) as f32) * (nh as f32 / nr as f32))
                            .floor()
                            .max(1.0) as u32;
                        if is_reflowable {
                            epub_layout = Some(epub_page_layout_spec(
                                nw,
                                new_vh,
                                new_cell_w,
                                epub_font_size,
                            ));
                            if let Ok((_, sizes, _)) =
                                read_doc_metadata_and_pages(path, epub_layout)
                            {
                                vp.set_page_sizes(sizes);
                            }
                            for old in cache.clear() {
                                let _ = kitty::delete_image(out, old.image_id);
                            }
                            placed.clear();
                            render_gen = service.bump_generation();
                        }
                        vp.set_terminal_metrics(nw, nh, nc, nr);
                        vp.restore_anchor(anchor_page, anchor_frac);
                        overlay.reset(out)?;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                }
            }
            Event::Mouse(mouse) => {
                if !matches!(mode, InputMode::Normal) {
                    continue;
                }
                let recolor_now = recolor_for(*dark_mode, invert_images);
                let slices = vp.visible_slices();
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        vp.scroll_by(vp.cell_h * 4.0);
                        needs_redraw = true;
                    }
                    MouseEventKind::ScrollUp => {
                        vp.scroll_by(-vp.cell_h * 4.0);
                        needs_redraw = true;
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        let mapped = screen_cell_to_page_pt(
                            &slices,
                            mouse.column,
                            mouse.row,
                            vp.cell_w,
                            vp.cell_h,
                            |page| {
                                let g = vp.geoms.get(page)?;
                                let k = RenderKey::new(
                                    page,
                                    g.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                let e = cache.get(&k)?;
                                Some((e.page.ctm.clone(), e.page.origin))
                            },
                        );
                        if let Some((page, pt)) = mapped {
                            let g = vp.geoms[page];
                            let k = RenderKey::new(
                                page,
                                g.scale,
                                vp.rotation,
                                recolor_now,
                                epub_layout,
                            );
                            if mouse.modifiers.contains(KeyModifiers::CONTROL) {
                                if let Some(entry) = cache.get(&k) {
                                    if let Some(link) = entry.page.links.iter().find(|l| {
                                        pt.x >= l.bounds.x0
                                            && pt.x <= l.bounds.x1
                                            && pt.y >= l.bounds.y0
                                            && pt.y <= l.bounds.y1
                                    }) {
                                        let target = link.target.clone();
                                        handle_link_target(
                                            target,
                                            &mut vp,
                                            &mut jump_list,
                                            &mut hud,
                                        );
                                        needs_redraw = true;
                                        continue;
                                    }
                                }
                            }
                            let is_double = selection.last_click.is_some_and(|(t, c, r)| {
                                t.elapsed() < Duration::from_millis(400)
                                    && c.abs_diff(mouse.column) <= 1
                                    && r.abs_diff(mouse.row) <= 1
                            });
                            selection.last_click = Some((Instant::now(), mouse.column, mouse.row));
                            selection.page = page;
                            if let Some(entry) = cache.get(&k) {
                                let w_idx = word_at(&entry.page.words, pt);
                                if is_double {
                                    if let Some(idx) = w_idx {
                                        selection.word_range = Some((idx, idx));
                                        selection.points = None;
                                        selection.dragging = false;
                                        anchor_word_in_page = idx;
                                        selection_dirty = true;
                                        needs_redraw = true;
                                        continue;
                                    }
                                }
                                selection.anchor_word = w_idx;
                                selection.word_range = w_idx.map(|i| (i, i));
                                if let Some(i) = w_idx {
                                    anchor_word_in_page = i;
                                }
                            }
                            selection.points = Some((pt, pt));
                            selection.dragging = true;
                            selection_dirty = true;
                            needs_redraw = true;
                        } else if selection.is_active() {
                            selection.clear();
                            selection_dirty = true;
                            needs_redraw = true;
                        }
                    }
                    MouseEventKind::Drag(MouseButton::Left) if selection.dragging => {
                        let mapped = screen_cell_to_page_pt(
                            &slices,
                            mouse.column,
                            mouse.row,
                            vp.cell_w,
                            vp.cell_h,
                            |page| {
                                let g = vp.geoms.get(page)?;
                                let k = RenderKey::new(
                                    page,
                                    g.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                let e = cache.get(&k)?;
                                Some((e.page.ctm.clone(), e.page.origin))
                            },
                        );
                        if let Some((page, pt)) = mapped {
                            if page == selection.page {
                                if let Some((start, _)) = selection.points {
                                    selection.points = Some((start, pt));
                                }
                                let g = vp.geoms[page];
                                let k = RenderKey::new(
                                    page,
                                    g.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                if let Some(entry) = cache.get(&k) {
                                    if let (Some(a), Some(b)) =
                                        (selection.anchor_word, word_at(&entry.page.words, pt))
                                    {
                                        selection.word_range = Some((a.min(b), a.max(b)));
                                        anchor_word_in_page = b;
                                    }
                                }
                                selection_dirty = true;
                                needs_redraw = true;
                            }
                        }
                    }
                    MouseEventKind::Up(MouseButton::Left) => {
                        selection.dragging = false;
                    }
                    _ => {}
                }
            }
            Event::Key(key) => match mode {
                InputMode::SearchForward | InputMode::SearchBackward => match key.code {
                    KeyCode::Esc => {
                        prompt_buf.clear();
                        mode = InputMode::Normal;
                        needs_redraw = true;
                    }
                    KeyCode::Backspace => {
                        prompt_buf.pop();
                        needs_redraw = true;
                    }
                    KeyCode::Enter => {
                        let backward = mode == InputMode::SearchBackward;
                        let query = prompt_buf.clone();
                        prompt_buf.clear();
                        mode = InputMode::Normal;
                        if query.trim().is_empty() {
                            search.clear();
                        } else {
                            let search_gen = search.start(query.clone(), backward);
                            spawn_search(
                                path.to_path_buf(),
                                query,
                                search_gen,
                                epub_layout,
                                search_tx.clone(),
                            );
                        }
                        needs_redraw = true;
                    }
                    KeyCode::Char(ch) => {
                        prompt_buf.push(ch);
                        needs_redraw = true;
                    }
                    _ => {}
                },
                InputMode::Command => match key.code {
                    KeyCode::Esc => {
                        prompt_buf.clear();
                        mode = InputMode::Normal;
                        needs_redraw = true;
                    }
                    KeyCode::Backspace => {
                        prompt_buf.pop();
                        needs_redraw = true;
                    }
                    KeyCode::Enter => {
                        let cmd = parse_command(&prompt_buf);
                        prompt_buf.clear();
                        mode = InputMode::Normal;
                        match cmd {
                            ReaderCommand::GoToPage(p) => {
                                let (ap, af) = vp.capture_anchor();
                                jump_list.push(JumpLocation {
                                    page: ap,
                                    scroll_fraction: af,
                                });
                                vp.jump_to_page(p.saturating_sub(1));
                            }
                            ReaderCommand::ToggleDual => vp.toggle_dual(),
                            ReaderCommand::ToggleCoverFirst => vp.toggle_cover_first(),
                            ReaderCommand::FitWidth => vp.set_fit_mode(FitMode::FitWidth),
                            ReaderCommand::FitPage => vp.set_fit_mode(FitMode::FitPage),
                            ReaderCommand::ZoomPercent(pct) => {
                                vp.set_zoom(pct as f32 / 100.0);
                            }
                            ReaderCommand::Rotate(deg) => {
                                vp.rotate_by(deg);
                                for old in cache.clear() {
                                    let _ = kitty::delete_image(out, old.image_id);
                                }
                                placed.clear();
                                render_gen = service.bump_generation();
                            }
                            ReaderCommand::ToggleToc => {
                                toc_filter.clear();
                                toc_selected = toc_entries
                                    .iter()
                                    .rposition(|e| e.page <= vp.current_page())
                                    .unwrap_or(0);
                                mode = InputMode::Toc;
                            }
                            ReaderCommand::ToggleInvertImages => {
                                invert_images = !invert_images;
                                for old in cache.clear() {
                                    let _ = kitty::delete_image(out, old.image_id);
                                }
                                placed.clear();
                                render_gen = service.bump_generation();
                                set_hud(
                                    if invert_images {
                                        "Inversión de imágenes activada".into()
                                    } else {
                                        "Inversión de imágenes desactivada".into()
                                    },
                                    &mut hud,
                                );
                            }
                            ReaderCommand::Help => {
                                mode = InputMode::Help;
                            }
                            ReaderCommand::Quit => {
                                return Ok(build_exit(
                                    path,
                                    is_reflowable,
                                    epub_layout,
                                    &mut epub_word_count_cache,
                                    *dark_mode,
                                    ExitTarget::Library,
                                    vp.current_page(),
                                    anchor_word_in_page,
                                ));
                            }
                            ReaderCommand::Unknown(s) if !s.is_empty() => {
                                set_hud(format!("Comando desconocido: :{s}"), &mut hud);
                            }
                            ReaderCommand::Unknown(_) => {}
                        }
                        needs_redraw = true;
                    }
                    KeyCode::Char(ch) => {
                        prompt_buf.push(ch);
                        needs_redraw = true;
                    }
                    _ => {}
                },
                InputMode::HintMode => match key.code {
                    KeyCode::Esc => {
                        hint_session = None;
                        mode = InputMode::Normal;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    KeyCode::Backspace => {
                        if let Some(session) = &mut hint_session {
                            session.pop_char();
                        }
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    KeyCode::Char(ch) => {
                        if let Some(session) = &mut hint_session {
                            match session.push_char(ch) {
                                HintMatch::Pending => {
                                    needs_text_clear = true;
                                    needs_redraw = true;
                                }
                                HintMatch::Matched(target) => {
                                    hint_session = None;
                                    mode = InputMode::Normal;
                                    needs_text_clear = true;
                                    handle_link_target(target, &mut vp, &mut jump_list, &mut hud);
                                    needs_redraw = true;
                                }
                                HintMatch::NoMatch => {
                                    hint_session = None;
                                    mode = InputMode::Normal;
                                    needs_text_clear = true;
                                    set_hud("Sin enlace coincidente".into(), &mut hud);
                                    needs_redraw = true;
                                }
                            }
                        }
                    }
                    _ => {}
                },
                InputMode::Toc => match key.code {
                    KeyCode::Esc | KeyCode::Tab => {
                        mode = InputMode::Normal;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    KeyCode::Char('k') if key.modifiers.is_empty() && toc_filter.is_empty() => {
                        toc_selected = toc_selected.saturating_sub(1);
                        needs_redraw = true;
                    }
                    KeyCode::Up => {
                        toc_selected = toc_selected.saturating_sub(1);
                        needs_redraw = true;
                    }
                    KeyCode::Char('j') if key.modifiers.is_empty() && toc_filter.is_empty() => {
                        let len = filtered_toc(&toc_entries, &toc_filter).len();
                        if toc_selected + 1 < len {
                            toc_selected += 1;
                        }
                        needs_redraw = true;
                    }
                    KeyCode::Down => {
                        let len = filtered_toc(&toc_entries, &toc_filter).len();
                        if toc_selected + 1 < len {
                            toc_selected += 1;
                        }
                        needs_redraw = true;
                    }
                    KeyCode::Backspace => {
                        toc_filter.pop();
                        toc_selected = 0;
                        toc_scroll = 0;
                        needs_redraw = true;
                    }
                    KeyCode::Enter => {
                        let filtered = filtered_toc(&toc_entries, &toc_filter);
                        if let Some(entry) = filtered.get(toc_selected) {
                            let (ap, af) = vp.capture_anchor();
                            jump_list.push(JumpLocation {
                                page: ap,
                                scroll_fraction: af,
                            });
                            vp.jump_to_page(entry.page);
                        }
                        mode = InputMode::Normal;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    KeyCode::Char(ch) => {
                        toc_filter.push(ch);
                        toc_selected = 0;
                        toc_scroll = 0;
                        needs_redraw = true;
                    }
                    _ => {}
                },
                InputMode::Dictionary => match key.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                        mode = InputMode::Normal;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        dict_scroll = dict_scroll.saturating_add(1);
                        needs_redraw = true;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        dict_scroll = dict_scroll.saturating_sub(1);
                        needs_redraw = true;
                    }
                    _ => {}
                },
                InputMode::Help => match key.code {
                    KeyCode::Esc | KeyCode::F(1) | KeyCode::Char('q') | KeyCode::Enter => {
                        mode = InputMode::Normal;
                        needs_text_clear = true;
                        needs_redraw = true;
                    }
                    _ => {}
                },
                InputMode::PendingMarkSet => {
                    if let KeyCode::Char(ch) = key.code {
                        let (p, f) = vp.capture_anchor();
                        marks.set(
                            ch,
                            JumpLocation {
                                page: p,
                                scroll_fraction: f,
                            },
                        );
                        set_hud(format!("Marca '{ch}' guardada"), &mut hud);
                    }
                    mode = InputMode::Normal;
                    needs_redraw = true;
                }
                InputMode::PendingMarkJump => {
                    if let KeyCode::Char(ch) = key.code {
                        if let Some(loc) = marks.get(ch) {
                            let (p, f) = vp.capture_anchor();
                            jump_list.push(JumpLocation {
                                page: p,
                                scroll_fraction: f,
                            });
                            vp.restore_anchor(loc.page, loc.scroll_fraction);
                        } else {
                            set_hud(format!("Marca '{ch}' no existe"), &mut hud);
                        }
                    }
                    mode = InputMode::Normal;
                    needs_redraw = true;
                }
                InputMode::PendingG => {
                    mode = InputMode::Normal;
                    match key.code {
                        KeyCode::Char('g') => {
                            let (p, f) = vp.capture_anchor();
                            jump_list.push(JumpLocation {
                                page: p,
                                scroll_fraction: f,
                            });
                            let target = count_prefix
                                .parse::<usize>()
                                .ok()
                                .map(|n| n.saturating_sub(1))
                                .unwrap_or(0);
                            count_prefix.clear();
                            vp.jump_to_page(target);
                        }
                        KeyCode::Char('?') => {
                            count_prefix.clear();
                            mode = InputMode::Help;
                        }
                        _ => count_prefix.clear(),
                    }
                    needs_redraw = true;
                }
                InputMode::Normal => {
                    if key.modifiers.contains(KeyModifiers::CONTROL) {
                        match key.code {
                            KeyCode::Char('d') => {
                                vp.scroll_by(vp.viewport_h_px as f32 * 0.5);
                                needs_redraw = true;
                            }
                            KeyCode::Char('u') => {
                                vp.scroll_by(-(vp.viewport_h_px as f32 * 0.5));
                                needs_redraw = true;
                            }
                            KeyCode::Char('f') => {
                                vp.scroll_by(vp.viewport_h_px as f32 * 0.92);
                                needs_redraw = true;
                            }
                            KeyCode::Char('b') => {
                                vp.scroll_by(-(vp.viewport_h_px as f32 * 0.92));
                                needs_redraw = true;
                            }
                            KeyCode::Char('o') => {
                                let (p, f) = vp.capture_anchor();
                                if let Some(loc) = jump_list.back(JumpLocation {
                                    page: p,
                                    scroll_fraction: f,
                                }) {
                                    vp.restore_anchor(loc.page, loc.scroll_fraction);
                                    needs_redraw = true;
                                }
                            }
                            KeyCode::Char('i') => {
                                if let Some(loc) = jump_list.forward() {
                                    vp.restore_anchor(loc.page, loc.scroll_fraction);
                                    needs_redraw = true;
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }

                    match key.code {
                        KeyCode::Esc => {
                            if !count_prefix.is_empty() {
                                count_prefix.clear();
                                needs_redraw = true;
                            } else if selection.is_active() {
                                selection.clear();
                                selection_dirty = true;
                                needs_redraw = true;
                            } else if !search.hits.is_empty() || search.searching {
                                search.clear();
                                needs_redraw = true;
                            } else {
                                return Ok(build_exit(
                                    path,
                                    is_reflowable,
                                    epub_layout,
                                    &mut epub_word_count_cache,
                                    *dark_mode,
                                    ExitTarget::TextReader,
                                    vp.current_page(),
                                    anchor_word_in_page,
                                ));
                            }
                        }
                        KeyCode::Char('q') => {
                            return Ok(build_exit(
                                path,
                                is_reflowable,
                                epub_layout,
                                &mut epub_word_count_cache,
                                *dark_mode,
                                ExitTarget::Library,
                                vp.current_page(),
                                anchor_word_in_page,
                            ));
                        }
                        KeyCode::Char('z') => {
                            return Ok(build_exit(
                                path,
                                is_reflowable,
                                epub_layout,
                                &mut epub_word_count_cache,
                                *dark_mode,
                                ExitTarget::ZenReader,
                                vp.current_page(),
                                anchor_word_in_page,
                            ));
                        }
                        KeyCode::F(1) => {
                            mode = InputMode::Help;
                            needs_redraw = true;
                        }
                        KeyCode::Char('t') => {
                            *dark_mode = !*dark_mode;
                            for old in cache.clear() {
                                let _ = kitty::delete_image(out, old.image_id);
                            }
                            placed.clear();
                            render_gen = service.bump_generation();
                            needs_redraw = true;
                        }
                        KeyCode::Char('I') => {
                            invert_images = !invert_images;
                            for old in cache.clear() {
                                let _ = kitty::delete_image(out, old.image_id);
                            }
                            placed.clear();
                            render_gen = service.bump_generation();
                            set_hud(
                                if invert_images {
                                    "Inversión de imágenes activada".into()
                                } else {
                                    "Inversión de imágenes desactivada".into()
                                },
                                &mut hud,
                            );
                            needs_redraw = true;
                        }
                        KeyCode::Char(d)
                            if d.is_ascii_digit() && !(d == '0' && count_prefix.is_empty()) =>
                        {
                            count_prefix.push(d);
                            needs_redraw = true;
                        }
                        KeyCode::Char('0') if count_prefix.is_empty() => {
                            vp.set_fit_mode(FitMode::FitWidth);
                            needs_redraw = true;
                        }
                        KeyCode::Char('g') => {
                            mode = InputMode::PendingG;
                        }
                        KeyCode::Char('G') => {
                            let (p, f) = vp.capture_anchor();
                            jump_list.push(JumpLocation {
                                page: p,
                                scroll_fraction: f,
                            });
                            let target = if count_prefix.is_empty() {
                                vp.page_sizes.len().saturating_sub(1)
                            } else {
                                count_prefix
                                    .parse::<usize>()
                                    .ok()
                                    .map(|n| n.saturating_sub(1))
                                    .unwrap_or(0)
                            };
                            count_prefix.clear();
                            vp.jump_to_page(target);
                            needs_redraw = true;
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            vp.scroll_by(vp.cell_h * 3.0);
                            needs_redraw = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            vp.scroll_by(-(vp.cell_h * 3.0));
                            needs_redraw = true;
                        }
                        KeyCode::Right | KeyCode::Char('l') => {
                            if !vp.pan_by(vp.cell_w * 6.0) {
                                vp.next_page();
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Left | KeyCode::Char('h') => {
                            if !vp.pan_by(-(vp.cell_w * 6.0)) {
                                vp.prev_page();
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Char('J') | KeyCode::PageDown => {
                            vp.next_page();
                            needs_redraw = true;
                        }
                        KeyCode::Char('K') | KeyCode::PageUp => {
                            vp.prev_page();
                            needs_redraw = true;
                        }
                        KeyCode::Char(' ') => {
                            let dir = if key.modifiers.contains(KeyModifiers::SHIFT) {
                                -1.0
                            } else {
                                1.0
                            };
                            vp.scroll_by(dir * vp.viewport_h_px as f32 * 0.92);
                            needs_redraw = true;
                        }
                        KeyCode::Backspace => {
                            vp.scroll_by(-(vp.viewport_h_px as f32 * 0.92));
                            needs_redraw = true;
                        }
                        KeyCode::Char('s') => {
                            vp.set_fit_mode(FitMode::FitWidth);
                            needs_redraw = true;
                        }
                        KeyCode::Char('a') => {
                            vp.set_fit_mode(FitMode::FitPage);
                            needs_redraw = true;
                        }
                        KeyCode::Char('=') => {
                            if is_reflowable {
                                epub_font_size = 36.0;
                                let (anchor_page, anchor_frac) = vp.capture_anchor();
                                let (nw, nh, nc, nr) = last_metrics;
                                let cw = (nw as f32 / nc as f32).max(1.0);
                                let vh = ((nr.saturating_sub(1) as f32) * (nh as f32 / nr as f32))
                                    .floor()
                                    .max(1.0) as u32;
                                epub_layout =
                                    Some(epub_page_layout_spec(nw, vh, cw, epub_font_size));
                                if let Ok((_, sizes, _)) =
                                    read_doc_metadata_and_pages(path, epub_layout)
                                {
                                    vp.set_page_sizes(sizes);
                                }
                                vp.restore_anchor(anchor_page, anchor_frac);
                                for old in cache.clear() {
                                    let _ = kitty::delete_image(out, old.image_id);
                                }
                                placed.clear();
                                render_gen = service.bump_generation();
                            } else {
                                vp.set_fit_mode(FitMode::FitWidth);
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Char('+') | KeyCode::Char('-') => {
                            let zoom_in = key.code == KeyCode::Char('+');
                            if is_reflowable {
                                let (anchor_page, anchor_frac) = vp.capture_anchor();
                                epub_font_size = if zoom_in {
                                    (epub_font_size + 2.0).min(64.0)
                                } else {
                                    (epub_font_size - 2.0).max(12.0)
                                };
                                let (nw, nh, nc, nr) = last_metrics;
                                let cw = (nw as f32 / nc as f32).max(1.0);
                                let vh = ((nr.saturating_sub(1) as f32) * (nh as f32 / nr as f32))
                                    .floor()
                                    .max(1.0) as u32;
                                epub_layout =
                                    Some(epub_page_layout_spec(nw, vh, cw, epub_font_size));
                                if let Ok((_, sizes, _)) =
                                    read_doc_metadata_and_pages(path, epub_layout)
                                {
                                    vp.set_page_sizes(sizes);
                                }
                                vp.restore_anchor(anchor_page, anchor_frac);
                                for old in cache.clear() {
                                    let _ = kitty::delete_image(out, old.image_id);
                                }
                                placed.clear();
                                render_gen = service.bump_generation();
                            } else {
                                vp.zoom_by(if zoom_in { 1.15 } else { 1.0 / 1.15 });
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Char('d') => {
                            vp.toggle_dual();
                            needs_redraw = true;
                        }
                        KeyCode::Char('D') => {
                            vp.toggle_cover_first();
                            needs_redraw = true;
                        }
                        KeyCode::Char('r') => {
                            vp.rotate_cw();
                            for old in cache.clear() {
                                let _ = kitty::delete_image(out, old.image_id);
                            }
                            placed.clear();
                            render_gen = service.bump_generation();
                            needs_redraw = true;
                        }
                        KeyCode::Char('R') => {
                            vp.rotate_ccw();
                            for old in cache.clear() {
                                let _ = kitty::delete_image(out, old.image_id);
                            }
                            placed.clear();
                            render_gen = service.bump_generation();
                            needs_redraw = true;
                        }
                        KeyCode::Tab => {
                            toc_filter.clear();
                            toc_selected = toc_entries
                                .iter()
                                .rposition(|e| e.page <= vp.current_page())
                                .unwrap_or(0);
                            mode = InputMode::Toc;
                            needs_redraw = true;
                        }
                        KeyCode::Char('f') => {
                            let slices = vp.visible_slices();
                            let recolor_now = recolor_for(*dark_mode, invert_images);
                            let hints = build_active_hints(&slices, &cache, &vp, &|p| {
                                let s = vp.geoms.get(p).map(|g| g.scale).unwrap_or(1.0);
                                RenderKey::new(p, s, vp.rotation, recolor_now, epub_layout)
                            });
                            if hints.is_empty() {
                                set_hud("No hay enlaces visibles".into(), &mut hud);
                            } else {
                                hint_session = Some(HintSession::new(hints));
                                mode = InputMode::HintMode;
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Char('/') => {
                            prompt_buf.clear();
                            mode = InputMode::SearchForward;
                            needs_redraw = true;
                        }
                        KeyCode::Char('?') => {
                            prompt_buf.clear();
                            mode = InputMode::SearchBackward;
                            needs_redraw = true;
                        }
                        KeyCode::Char('n') => {
                            if let Some(hit) = search.next().cloned() {
                                if let Some(scale) = vp.geoms.get(hit.page).map(|g| g.scale) {
                                    let rot = vp.rotation;
                                    center_scroll_on_rect(&mut vp, hit.page, hit.rect, scale, rot);
                                }
                                needs_redraw = true;
                            }
                        }
                        KeyCode::Char('N') => {
                            if let Some(hit) = search.prev().cloned() {
                                if let Some(scale) = vp.geoms.get(hit.page).map(|g| g.scale) {
                                    let rot = vp.rotation;
                                    center_scroll_on_rect(&mut vp, hit.page, hit.rect, scale, rot);
                                }
                                needs_redraw = true;
                            }
                        }
                        KeyCode::Char(':') => {
                            prompt_buf.clear();
                            mode = InputMode::Command;
                            needs_redraw = true;
                        }
                        KeyCode::Char('m') => {
                            mode = InputMode::PendingMarkSet;
                        }
                        KeyCode::Char('\'') => {
                            mode = InputMode::PendingMarkJump;
                        }
                        KeyCode::Char('w') | KeyCode::Char('b') => {
                            let cur_page = vp.current_page();
                            let recolor_now = recolor_for(*dark_mode, invert_images);
                            if let Some(geom) = vp.geoms.get(cur_page) {
                                let rkey = RenderKey::new(
                                    cur_page,
                                    geom.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                if let Some(entry) = cache.get(&rkey) {
                                    let words = &entry.page.words;
                                    if !words.is_empty() {
                                        let index = if selection.page == cur_page {
                                            if key.code == KeyCode::Char('b') {
                                                selection
                                                    .word_range
                                                    .map_or(0, |(s, _)| s.saturating_sub(1))
                                            } else {
                                                selection.word_range.map_or(0, |(_, e)| {
                                                    (e + 1).min(words.len() - 1)
                                                })
                                            }
                                        } else {
                                            0
                                        };
                                        selection.page = cur_page;
                                        selection.anchor_word = Some(index);
                                        selection.word_range = Some((index, index));
                                        selection.points = None;
                                        anchor_word_in_page = index;
                                        selection_dirty = true;
                                        needs_redraw = true;
                                    }
                                }
                            }
                        }
                        KeyCode::Char('y') => {
                            let recolor_now = recolor_for(*dark_mode, invert_images);
                            let text = if let Some(geom) = vp.geoms.get(selection.page) {
                                let key = RenderKey::new(
                                    selection.page,
                                    geom.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                cache
                                    .get(&key)
                                    .map(|e| selected_text(&e.page.words, &selection))
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            match copy_to_clipboard(out, &text) {
                                Ok(true) => set_hud(
                                    format!("Copiado ({} caracteres)", text.chars().count()),
                                    &mut hud,
                                ),
                                Ok(false) => set_hud("Nada seleccionado".into(), &mut hud),
                                Err(err) => set_hud(format!("Error al copiar: {err}"), &mut hud),
                            }
                            needs_redraw = true;
                        }
                        KeyCode::Enter => {
                            let recolor_now = recolor_for(*dark_mode, invert_images);
                            let text = if let Some(geom) = vp.geoms.get(selection.page) {
                                let key = RenderKey::new(
                                    selection.page,
                                    geom.scale,
                                    vp.rotation,
                                    recolor_now,
                                    epub_layout,
                                );
                                cache
                                    .get(&key)
                                    .map(|e| selected_text(&e.page.words, &selection))
                                    .unwrap_or_default()
                            } else {
                                String::new()
                            };
                            if text.trim().is_empty() {
                                set_hud("Selecciona una palabra (w/b o mouse)".into(), &mut hud);
                            } else {
                                set_hud(format!("Buscando «{text}»…"), &mut hud);
                                let tx = dict_tx.clone();
                                thread::spawn(move || {
                                    let _ = tx.send(lookup_definition(&text));
                                });
                            }
                            needs_redraw = true;
                        }
                        _ => {}
                    }
                }
            },
            _ => {}
        }
    }
}

fn handle_link_target(
    target: LinkTarget,
    vp: &mut Viewport,
    jump_list: &mut JumpList,
    hud: &mut Option<(String, Instant)>,
) {
    match target {
        LinkTarget::Internal { page } => {
            let (p, f) = vp.capture_anchor();
            jump_list.push(JumpLocation {
                page: p,
                scroll_fraction: f,
            });
            vp.jump_to_page(page);
            *hud = Some((
                format!("→ Pág {}", page + 1),
                Instant::now() + Duration::from_secs(2),
            ));
        }
        LinkTarget::External(url) => match open_external_url(&url) {
            Ok(()) => {
                *hud = Some((
                    format!("Enlace abierto: {url}"),
                    Instant::now() + Duration::from_secs(3),
                ));
            }
            Err(err) => {
                *hud = Some((
                    format!("Enlace bloqueado: {err}"),
                    Instant::now() + Duration::from_secs(3),
                ));
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn build_exit(
    path: &Path,
    is_reflowable: bool,
    epub_layout: Option<(f32, f32, f32)>,
    epub_word_count_cache: &mut HashMap<(u32, u32, u32), Vec<usize>>,
    dark_mode: bool,
    target: ExitTarget,
    page: usize,
    word_in_page: usize,
) -> GraphicExit {
    let global_word = if is_reflowable && target != ExitTarget::Library {
        epub_layout.and_then(|layout| {
            let key = (layout.0.to_bits(), layout.1.to_bits(), layout.2.to_bits());
            let counts = if let Some(cached) = epub_word_count_cache.get(&key) {
                cached
            } else {
                let computed = compute_page_word_counts(path, Some(layout)).ok()?;
                epub_word_count_cache.entry(key).or_insert(computed)
            };
            Some(page_start_word(counts, page).saturating_add(word_in_page))
        })
    } else {
        None
    };

    GraphicExit {
        dark_mode,
        target,
        page,
        word_in_page,
        global_word,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_overlay_includes_spaces_between_words() {
        let mut rects = vec![Rect::new(1.0, 1.0, 3.0, 3.0), Rect::new(6.0, 1.0, 8.0, 3.0)];
        add_line_gaps(&mut rects);
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[2], Rect::new(3.0, 1.0, 6.0, 3.0));
    }

    #[test]
    fn filtered_toc_matches_case_insensitively() {
        let entries = vec![
            TocEntry {
                title: "Introduction".into(),
                level: 0,
                page: 0,
            },
            TocEntry {
                title: "Chapter Two".into(),
                level: 1,
                page: 5,
            },
        ];
        let matched = filtered_toc(&entries, "two");
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].page, 5);
    }
}
