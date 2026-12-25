use std::{
    io,
    path::{Path, PathBuf},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use crossterm::event::{self, Event, KeyCode, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{Terminal, backend::CrosstermBackend, layout::Rect};
use ratatui_image::picker::{Capability, Picker, cap_parser::QueryStdioOptions};

use crate::{
    book::{self, Format, Position},
    config::{Config, ProgressStore, ViewMode, load_config, save_config},
    library::{
        self, Book, CoverLoader, Library, book_matches, load_metadata_async, make_search_key,
        roots::choose_library_roots, scan_library,
    },
    reader::{self, Mode as ReaderMode, Session, graphic},
    theme::{Palette, Theme},
};

const PROGRESS_FLUSH_DELAY: Duration = Duration::from_millis(400);
const HUD_DURATION: Duration = Duration::from_secs(3);

struct Hud {
    text: String,
    expires: Instant,
}

pub fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    first_arg: Option<String>,
) -> io::Result<()> {
    let picker = Picker::from_query_stdio_with_options(QueryStdioOptions {
        text_sizing_protocol: true,
    })
    .unwrap_or_else(|_| Picker::from_fontsize((8, 16)));
    let has_text_sizing = picker
        .capabilities()
        .contains(&Capability::TextSizingProtocol);

    let mut config = load_config();
    let mut direct_file: Option<PathBuf> = None;
    if let Some(arg) = first_arg {
        let p = PathBuf::from(arg);
        if p.is_file() && Format::from_path(&p).is_some() {
            direct_file = Some(p);
        } else {
            config.roots = vec![p];
        }
    } else if config.roots.is_empty() {
        let palette = Palette::for_theme(config.theme);
        config.roots = choose_library_roots(terminal, &palette)?;
        if config.roots.is_empty() {
            return Ok(());
        }
        let _ = save_config(&config);
    }

    let (scan_tx, scan_rx) = mpsc::channel();
    let roots = config.roots.clone();
    let initial_tx = scan_tx.clone();
    thread::spawn(move || {
        let _ = initial_tx.send(scan_library(&roots));
    });

    let (meta_tx, meta_rx) = mpsc::channel();
    let covers = CoverLoader::spawn(picker);
    let mut library = Library::empty();
    let mut scan_complete = false;
    let mut scan_error: Option<String> = None;

    let mut selected = 0usize;
    let mut grid_scroll = 0usize;
    let mut query = String::new();
    let mut searching = false;
    let mut show_dups = false;
    let mut show_info = false;
    let mut show_help = false;
    let mut last_click: Option<(Instant, usize)> = None;
    let mut last_metrics = library::ui::DrawMetrics {
        cols: 1,
        visible_rows: 1,
        hit_boxes: Vec::new(),
    };

    let mut progress = ProgressStore::load();
    let mut session: Option<Session> = None;
    let mut hud: Option<Hud> = None;
    let mut dirty = true;

    let set_hud = |slot: &mut Option<Hud>, msg: String| {
        *slot = Some(Hud {
            text: msg,
            expires: Instant::now() + HUD_DURATION,
        });
    };

    if let Some(path) = direct_file.take() {
        let format = Format::from_path(&path).unwrap_or(Format::Epub);
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Libro")
            .to_string();
        if open_book_default(
            terminal,
            &path,
            title,
            format,
            &mut config,
            &mut progress,
            &mut session,
            &mut hud,
        )? {
            progress.flush_now();
            return Ok(());
        }
        dirty = true;
    }

    loop {
        progress.flush_if_due(PROGRESS_FLUSH_DELAY);

        if let Some(toast) = &hud {
            if Instant::now() >= toast.expires {
                hud = None;
                dirty = true;
            }
        }

        if !scan_complete {
            if let Ok(result) = scan_rx.try_recv() {
                scan_complete = true;
                match result {
                    Ok(scanned) => {
                        library = scanned;
                        load_metadata_async(&library, meta_tx.clone());
                        for book in &library.books {
                            covers.enqueue_back(book.path.clone());
                        }
                    }
                    Err(err) => scan_error = Some(err.to_string()),
                }
                dirty = true;
            }
        }

        let mut meta_updated = false;
        while let Ok((path, metadata)) = meta_rx.try_recv() {
            if let Some(book) = library.books.iter_mut().find(|b| b.path == path) {
                if !metadata.title.is_empty() {
                    book.title = metadata.title;
                }
                book.author = metadata.author;
                book.search_key = make_search_key(&book.title, &book.author, &book.path);
                meta_updated = true;
            }
        }
        if meta_updated {
            dirty = true;
        }

        let mut cover_updated = false;
        while let Ok((path, proto)) = covers.rx.try_recv() {
            if let Some(book) = library.books.iter().find(|b| b.path == path) {
                book.cover_done.set(true);
                if let Some(p) = proto {
                    *book.cover.borrow_mut() = Some(p);
                }
                cover_updated = true;
            }
        }
        if cover_updated && session.is_none() {
            dirty = true;
        }

        if let Some(s) = session.as_mut() {
            if s.mode == ReaderMode::Zen && s.zen.tick(&mut s.position) {
                progress.set(&s.path, s.position, 0);
                dirty = true;
            }
        }

        let palette = Palette::for_theme(config.theme);

        if dirty {
            if let Some(s) = session.as_mut() {
                let scaled_active =
                    has_text_sizing && s.text.zoom > 0 && s.mode == ReaderMode::Text;
                if scaled_active != s.text.scaled_drawn {
                    terminal.clear()?;
                    s.text.scaled_drawn = scaled_active;
                }
                let hud_text = hud.as_ref().map(|h| h.text.as_str());
                terminal.draw(|frame| match s.mode {
                    ReaderMode::Text => {
                        reader::text::draw(
                            frame,
                            &s.title,
                            s.format,
                            &s.chapters,
                            &mut s.position,
                            &mut s.text,
                            has_text_sizing,
                            hud_text,
                            &palette,
                        );
                    }
                    ReaderMode::Zen => {
                        reader::zen::draw(
                            frame,
                            s.format,
                            s.chapters.len(),
                            s.position,
                            &s.zen,
                            &palette,
                        );
                    }
                })?;
                if s.mode == ReaderMode::Text {
                    progress.set(&s.path, s.position, s.text.scroll);
                }
            } else {
                let query_lower = query.to_lowercase();
                let filtered: Vec<&Book> = library
                    .books
                    .iter()
                    .filter(|b| book_matches(b, &query_lower))
                    .collect();
                if selected >= filtered.len() {
                    selected = filtered.len().saturating_sub(1);
                }
                let hud_text = hud.as_ref().map(|h| h.text.as_str());
                let mut metrics_out = None;
                terminal.draw(|frame| {
                    let mut state = library::ui::DrawState {
                        library: &library,
                        filtered: &filtered,
                        selected,
                        grid_scroll: &mut grid_scroll,
                        view: config.view,
                        query: &query,
                        searching,
                        show_dups,
                        show_info,
                        show_help,
                        scan_complete,
                        scan_error: scan_error.as_deref(),
                        hud: hud_text,
                        progress: &progress.map,
                        covers: &covers,
                        palette: &palette,
                    };
                    metrics_out = Some(library::ui::draw(frame, &mut state));
                })?;
                if let Some(m) = metrics_out {
                    last_metrics = m;
                }
            }
            dirty = false;
        }

        let poll_timeout = match session.as_ref() {
            Some(s) if s.mode == ReaderMode::Zen => s
                .zen
                .time_until_tick()
                .map(|d| d.min(Duration::from_millis(16)))
                .unwrap_or(Duration::from_millis(50)),
            _ if progress.is_dirty() => Duration::from_millis(50),
            _ => Duration::from_millis(50),
        };

        if !event::poll(poll_timeout)? {
            continue;
        }

        let ev = event::read()?;
        if matches!(ev, Event::Resize(_, _)) {
            if let Some(s) = session.as_mut() {
                s.text.invalidate_layout();
                s.text.restore_word = true;
            }
            dirty = true;
            continue;
        }

        if let Some(s) = session.as_mut() {
            let mut close_reader = false;
            let mut open_graphic = false;

            match ev {
                Event::Mouse(mouse) => {
                    if s.mode == ReaderMode::Text && !s.text.show_toc && !s.text.show_help {
                        match mouse.kind {
                            MouseEventKind::ScrollDown => {
                                if s.text
                                    .scroll_lines(s.chapters.len(), &mut s.position, 3, true)
                                {
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    progress.flush_now();
                                } else {
                                    progress.set(&s.path, s.position, s.text.scroll);
                                }
                                dirty = true;
                            }
                            MouseEventKind::ScrollUp => {
                                if s.text
                                    .scroll_lines(s.chapters.len(), &mut s.position, 3, false)
                                {
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    progress.flush_now();
                                } else {
                                    progress.set(&s.path, s.position, s.text.scroll);
                                }
                                dirty = true;
                            }
                            _ => {}
                        }
                    }
                }
                Event::Key(key) => match s.mode {
                    ReaderMode::Zen => match key.code {
                        KeyCode::Esc => {
                            s.exit_zen_to_text();
                            progress.set(&s.path, s.position, s.text.scroll);
                            progress.flush_now();
                            dirty = true;
                        }
                        KeyCode::Char('q') => {
                            progress.set(&s.path, s.position, 0);
                            progress.flush_now();
                            close_reader = true;
                        }
                        KeyCode::Char('v') => {
                            open_graphic = true;
                        }
                        KeyCode::Char(' ') => {
                            s.zen.toggle_pause();
                            dirty = true;
                        }
                        KeyCode::Char('c') => {
                            let c = s.zen.cycle_chunking();
                            config.zen_chunk = c;
                            let _ = save_config(&config);
                            dirty = true;
                        }
                        KeyCode::Char('+') | KeyCode::Char('=') => {
                            config.zen_wpm = s.zen.adjust_wpm(10);
                            let _ = save_config(&config);
                            dirty = true;
                        }
                        KeyCode::Char('-') => {
                            config.zen_wpm = s.zen.adjust_wpm(-10);
                            let _ = save_config(&config);
                            dirty = true;
                        }
                        KeyCode::Left | KeyCode::Char('h') => {
                            s.zen.scrub(-1, &mut s.position);
                            progress.set(&s.path, s.position, 0);
                            dirty = true;
                        }
                        KeyCode::Right | KeyCode::Char('l') => {
                            s.zen.scrub(1, &mut s.position);
                            progress.set(&s.path, s.position, 0);
                            dirty = true;
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            s.zen.scrub(-5, &mut s.position);
                            progress.set(&s.path, s.position, 0);
                            dirty = true;
                        }
                        KeyCode::Down | KeyCode::Char('j') => {
                            s.zen.scrub(5, &mut s.position);
                            progress.set(&s.path, s.position, 0);
                            dirty = true;
                        }
                        KeyCode::Char('t') => {
                            config.theme.toggle();
                            let _ = save_config(&config);
                            dirty = true;
                        }
                        _ => {}
                    },
                    ReaderMode::Text => {
                        if s.text.show_help {
                            if matches!(
                                key.code,
                                KeyCode::Esc
                                    | KeyCode::F(1)
                                    | KeyCode::Char('?')
                                    | KeyCode::Char('q')
                                    | KeyCode::Enter
                            ) {
                                s.text.show_help = false;
                                dirty = true;
                            }
                        } else if s.text.show_toc {
                            match key.code {
                                KeyCode::Esc | KeyCode::Tab => {
                                    s.text.show_toc = false;
                                    dirty = true;
                                }
                                KeyCode::Up => {
                                    s.text.toc_selected = s.text.toc_selected.saturating_sub(1);
                                    dirty = true;
                                }
                                KeyCode::Char('k') if s.text.toc_filter.is_empty() => {
                                    s.text.toc_selected = s.text.toc_selected.saturating_sub(1);
                                    dirty = true;
                                }
                                KeyCode::Down => {
                                    let len = s.text.filtered_toc(&s.chapters).len();
                                    if s.text.toc_selected + 1 < len {
                                        s.text.toc_selected += 1;
                                    }
                                    dirty = true;
                                }
                                KeyCode::Char('j') if s.text.toc_filter.is_empty() => {
                                    let len = s.text.filtered_toc(&s.chapters).len();
                                    if s.text.toc_selected + 1 < len {
                                        s.text.toc_selected += 1;
                                    }
                                    dirty = true;
                                }
                                KeyCode::Backspace => {
                                    s.text.toc_filter.pop();
                                    s.text.toc_selected = 0;
                                    dirty = true;
                                }
                                KeyCode::Enter => {
                                    let target = s
                                        .text
                                        .filtered_toc(&s.chapters)
                                        .get(s.text.toc_selected)
                                        .map(|(idx, _)| *idx);
                                    if let Some(ch_idx) = target {
                                        s.text.jump_chapter(
                                            ch_idx,
                                            s.chapters.len(),
                                            &mut s.position,
                                        );
                                        progress.set(&s.path, s.position, s.text.scroll);
                                        progress.flush_now();
                                    }
                                    s.text.show_toc = false;
                                    dirty = true;
                                }
                                KeyCode::Char(ch) => {
                                    s.text.toc_filter.push(ch);
                                    s.text.toc_selected = 0;
                                    dirty = true;
                                }
                                _ => {}
                            }
                        } else if s.text.searching {
                            match key.code {
                                KeyCode::Enter => {
                                    s.text.searching = false;
                                    s.text.run_search(&s.chapters, &mut s.position);
                                    if s.text.search_matches.is_empty()
                                        && !s.text.search_query.trim().is_empty()
                                    {
                                        set_hud(&mut hud, "Sin coincidencias".into());
                                    }
                                    dirty = true;
                                }
                                KeyCode::Esc => {
                                    s.text.clear_search();
                                    dirty = true;
                                }
                                KeyCode::Backspace => {
                                    s.text.search_query.pop();
                                    dirty = true;
                                }
                                KeyCode::Char(ch) => {
                                    s.text.search_query.push(ch);
                                    dirty = true;
                                }
                                _ => {}
                            }
                        } else if s.text.pending_g {
                            s.text.pending_g = false;
                            if key.code == KeyCode::Char('g') {
                                s.text.scroll = 0;
                                s.text.sync_word_from_scroll(&mut s.position);
                                progress.set(&s.path, s.position, s.text.scroll);
                                dirty = true;
                            }
                        } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                            let half = (s.text.page_size / 2).max(1);
                            match key.code {
                                KeyCode::Char('d') => {
                                    s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        half,
                                        true,
                                    );
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::Char('u') => {
                                    s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        half,
                                        false,
                                    );
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                _ => {}
                            }
                        } else {
                            match key.code {
                                KeyCode::Char('?') | KeyCode::F(1) => {
                                    s.text.show_help = true;
                                    dirty = true;
                                }
                                KeyCode::Tab => {
                                    s.text.open_toc();
                                    dirty = true;
                                }
                                KeyCode::Char('/') => {
                                    s.text.search_query.clear();
                                    s.text.search_matches.clear();
                                    s.text.search_index = 0;
                                    s.text.searching = true;
                                    dirty = true;
                                }
                                KeyCode::Char('n') | KeyCode::Enter
                                    if !s.text.search_matches.is_empty() =>
                                {
                                    s.text.step_match(true, &mut s.position);
                                    dirty = true;
                                }
                                KeyCode::Char('N') | KeyCode::BackTab
                                    if !s.text.search_matches.is_empty() =>
                                {
                                    s.text.step_match(false, &mut s.position);
                                    dirty = true;
                                }
                                KeyCode::Esc if !s.text.search_matches.is_empty() => {
                                    s.text.clear_search();
                                    dirty = true;
                                }
                                KeyCode::Esc | KeyCode::Char('q') => {
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    progress.flush_now();
                                    close_reader = true;
                                }
                                KeyCode::Char('v') => {
                                    open_graphic = true;
                                }
                                KeyCode::Char('z') => {
                                    s.enter_zen(config.zen_wpm, config.zen_chunk);
                                    dirty = true;
                                }
                                KeyCode::Char('t') => {
                                    config.theme.toggle();
                                    let _ = save_config(&config);
                                    s.text.invalidate_layout();
                                    dirty = true;
                                }
                                KeyCode::Char('+') | KeyCode::Char('=') if has_text_sizing => {
                                    let next = (s.text.zoom + 1).min(2);
                                    if next != s.text.zoom {
                                        if s.text.zoom == 0 {
                                            s.text.scroll = s.text.scroll.saturating_mul(2);
                                        }
                                        s.text.zoom = next;
                                        s.text.invalidate_layout();
                                        dirty = true;
                                    }
                                }
                                KeyCode::Char('-') if has_text_sizing => {
                                    let next = s.text.zoom.saturating_sub(1);
                                    if next != s.text.zoom {
                                        if next == 0 {
                                            s.text.scroll /= 2;
                                        }
                                        s.text.zoom = next;
                                        s.text.invalidate_layout();
                                        dirty = true;
                                    }
                                }
                                KeyCode::Down | KeyCode::Char('j') => {
                                    if s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        1,
                                        true,
                                    ) {
                                        progress.flush_now();
                                    }
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::Up | KeyCode::Char('k') => {
                                    if s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        1,
                                        false,
                                    ) {
                                        progress.flush_now();
                                    }
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::PageDown
                                | KeyCode::Char(' ')
                                | KeyCode::Right
                                | KeyCode::Char('l') => {
                                    let step = s.text.page_size;
                                    if s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        step,
                                        true,
                                    ) {
                                        progress.flush_now();
                                    }
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::PageUp
                                | KeyCode::Backspace
                                | KeyCode::Left
                                | KeyCode::Char('h') => {
                                    let step = s.text.page_size;
                                    if s.text.scroll_lines(
                                        s.chapters.len(),
                                        &mut s.position,
                                        step,
                                        false,
                                    ) {
                                        progress.flush_now();
                                    }
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::Char(']') => {
                                    if s.text.chapter + 1 < s.chapters.len() {
                                        s.text.jump_chapter(
                                            s.text.chapter + 1,
                                            s.chapters.len(),
                                            &mut s.position,
                                        );
                                        progress.set(&s.path, s.position, 0);
                                        progress.flush_now();
                                        dirty = true;
                                    }
                                }
                                KeyCode::Char('[') => {
                                    if s.text.chapter > 0 {
                                        s.text.jump_chapter(
                                            s.text.chapter - 1,
                                            s.chapters.len(),
                                            &mut s.position,
                                        );
                                        progress.set(&s.path, s.position, 0);
                                        progress.flush_now();
                                        dirty = true;
                                    }
                                }
                                KeyCode::Home => {
                                    s.text.scroll = 0;
                                    s.text.sync_word_from_scroll(&mut s.position);
                                    progress.set(&s.path, s.position, 0);
                                    dirty = true;
                                }
                                KeyCode::End | KeyCode::Char('G') => {
                                    s.text.scroll = s.text.max_scroll;
                                    s.text.sync_word_from_scroll(&mut s.position);
                                    progress.set(&s.path, s.position, s.text.scroll);
                                    dirty = true;
                                }
                                KeyCode::Char('g') => {
                                    s.text.pending_g = true;
                                }
                                _ => {}
                            }
                        }
                    }
                },
                _ => {}
            }

            if open_graphic {
                let path = s.path.clone();
                let initial = match s.format {
                    Format::Epub => graphic::InitialAnchor::GlobalWord(book::global_word(
                        &s.chapters,
                        s.position,
                    )),
                    Format::Pdf => graphic::InitialAnchor::Page {
                        page: s.position.chapter,
                        word: s.position.word,
                    },
                };
                let result = graphic::run(&path, config.theme.is_dark(), initial);
                terminal.clear()?;
                match result {
                    Ok(exit) => {
                        config.theme = Theme::from_dark(exit.dark_mode);
                        let _ = save_config(&config);
                        s.sync_from_graphic(exit.page, exit.word_in_page, exit.global_word);
                        progress.set(&s.path, s.position, 0);
                        progress.flush_now();
                        match exit.target {
                            graphic::ExitTarget::Library => close_reader = true,
                            graphic::ExitTarget::ZenReader => {
                                s.enter_zen(config.zen_wpm, config.zen_chunk);
                            }
                            graphic::ExitTarget::TextReader => {
                                s.mode = ReaderMode::Text;
                            }
                        }
                    }
                    Err(err) => {
                        set_hud(&mut hud, format!("Modo gráfico: {err}"));
                    }
                }
                dirty = true;
            }

            if close_reader {
                session = None;
                dirty = true;
            }
            continue;
        }

        // Library mode events
        let query_lower = query.to_lowercase();
        let filtered_paths: Vec<(PathBuf, String, Format)> = library
            .books
            .iter()
            .filter(|b| book_matches(b, &query_lower))
            .map(|b| (b.path.clone(), b.title.clone(), b.format))
            .collect();

        match ev {
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left)
                    if !searching && !show_dups && !show_info && !show_help =>
                {
                    if let Some((idx, _)) = last_metrics
                        .hit_boxes
                        .iter()
                        .find(|(_, r)| rect_contains(*r, mouse.column, mouse.row))
                    {
                        let idx = *idx;
                        let is_double = last_click.is_some_and(|(t, prev)| {
                            prev == idx && t.elapsed() < Duration::from_millis(450)
                        });
                        last_click = Some((Instant::now(), idx));
                        selected = idx;
                        if is_double {
                            if let Some((path, title, format)) = filtered_paths.get(idx).cloned() {
                                let _ = open_book_default(
                                    terminal,
                                    &path,
                                    title,
                                    format,
                                    &mut config,
                                    &mut progress,
                                    &mut session,
                                    &mut hud,
                                );
                            }
                        }
                        dirty = true;
                    }
                }
                MouseEventKind::ScrollUp => {
                    if config.view == ViewMode::List && !show_dups {
                        selected = selected.saturating_sub(1);
                    } else if config.view == ViewMode::Grid {
                        grid_scroll = grid_scroll.saturating_sub(1);
                    }
                    dirty = true;
                }
                MouseEventKind::ScrollDown => {
                    if config.view == ViewMode::List && !show_dups && !filtered_paths.is_empty() {
                        selected = (selected + 1).min(filtered_paths.len() - 1);
                    } else if config.view == ViewMode::Grid {
                        grid_scroll = grid_scroll.saturating_add(1);
                    }
                    dirty = true;
                }
                _ => {}
            },
            Event::Key(key) => {
                if show_help {
                    if matches!(
                        key.code,
                        KeyCode::Esc
                            | KeyCode::F(1)
                            | KeyCode::Char('?')
                            | KeyCode::Char('q')
                            | KeyCode::Enter
                    ) {
                        show_help = false;
                        dirty = true;
                    }
                    continue;
                }
                if show_info {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char('i') | KeyCode::Char('q') => {
                            show_info = false;
                            dirty = true;
                        }
                        KeyCode::Enter => {
                            show_info = false;
                            if let Some((path, title, format)) =
                                filtered_paths.get(selected).cloned()
                            {
                                let _ = open_book_default(
                                    terminal,
                                    &path,
                                    title,
                                    format,
                                    &mut config,
                                    &mut progress,
                                    &mut session,
                                    &mut hud,
                                );
                            }
                            dirty = true;
                        }
                        KeyCode::Char('v') => {
                            show_info = false;
                            if let Some((path, title, format)) =
                                filtered_paths.get(selected).cloned()
                            {
                                let _ = open_book_graphic(
                                    terminal,
                                    &path,
                                    title,
                                    format,
                                    &mut config,
                                    &mut progress,
                                    &mut session,
                                    &mut hud,
                                );
                            }
                            dirty = true;
                        }
                        KeyCode::Char('z') => {
                            show_info = false;
                            if let Some((path, title, format)) =
                                filtered_paths.get(selected).cloned()
                            {
                                open_book_zen(
                                    &path,
                                    title,
                                    format,
                                    &config,
                                    &progress,
                                    &mut session,
                                    &mut hud,
                                );
                            }
                            dirty = true;
                        }
                        _ => {}
                    }
                    continue;
                }
                if searching {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => {
                            searching = false;
                            dirty = true;
                        }
                        KeyCode::Backspace => {
                            query.pop();
                            selected = 0;
                            dirty = true;
                        }
                        KeyCode::Up => {
                            selected = selected.saturating_sub(if config.view == ViewMode::Grid {
                                last_metrics.cols
                            } else {
                                1
                            });
                            dirty = true;
                        }
                        KeyCode::Down if !filtered_paths.is_empty() => {
                            let step = if config.view == ViewMode::Grid {
                                last_metrics.cols
                            } else {
                                1
                            };
                            selected = (selected + step).min(filtered_paths.len() - 1);
                            dirty = true;
                        }
                        KeyCode::Left => {
                            selected = selected.saturating_sub(1);
                            dirty = true;
                        }
                        KeyCode::Right if selected + 1 < filtered_paths.len() => {
                            selected += 1;
                            dirty = true;
                        }
                        KeyCode::Char(ch) => {
                            query.push(ch);
                            selected = 0;
                            dirty = true;
                        }
                        _ => {}
                    }
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') => break,
                    KeyCode::Char('?') | KeyCode::F(1) => {
                        show_help = true;
                        dirty = true;
                    }
                    KeyCode::Char('i') if !filtered_paths.is_empty() && !show_dups => {
                        show_info = true;
                        dirty = true;
                    }
                    KeyCode::Enter if !filtered_paths.is_empty() && !show_dups => {
                        if let Some((path, title, format)) = filtered_paths.get(selected).cloned() {
                            let _ = open_book_default(
                                terminal,
                                &path,
                                title,
                                format,
                                &mut config,
                                &mut progress,
                                &mut session,
                                &mut hud,
                            );
                            dirty = true;
                        }
                    }
                    KeyCode::Char('v') if !filtered_paths.is_empty() && !show_dups => {
                        if let Some((path, title, format)) = filtered_paths.get(selected).cloned() {
                            let _ = open_book_graphic(
                                terminal,
                                &path,
                                title,
                                format,
                                &mut config,
                                &mut progress,
                                &mut session,
                                &mut hud,
                            );
                            dirty = true;
                        }
                    }
                    KeyCode::Char('z') if !filtered_paths.is_empty() && !show_dups => {
                        if let Some((path, title, format)) = filtered_paths.get(selected).cloned() {
                            open_book_zen(
                                &path,
                                title,
                                format,
                                &config,
                                &progress,
                                &mut session,
                                &mut hud,
                            );
                            dirty = true;
                        }
                    }
                    KeyCode::Char('/') => {
                        searching = true;
                        dirty = true;
                    }
                    KeyCode::Esc => {
                        query.clear();
                        show_dups = false;
                        dirty = true;
                    }
                    KeyCode::Char('d') => {
                        show_dups = !show_dups;
                        dirty = true;
                    }
                    KeyCode::Char('g') => {
                        config.view.toggle();
                        let _ = save_config(&config);
                        dirty = true;
                    }
                    KeyCode::Char('t') => {
                        config.theme.toggle();
                        let _ = save_config(&config);
                        dirty = true;
                    }
                    KeyCode::Char('c') => {
                        let roots = choose_library_roots(terminal, &palette)?;
                        if !roots.is_empty() {
                            config.roots = roots.clone();
                            let _ = save_config(&config);
                            library = Library::empty();
                            scan_complete = false;
                            scan_error = None;
                            selected = 0;
                            let tx = scan_tx.clone();
                            thread::spawn(move || {
                                let _ = tx.send(scan_library(&roots));
                            });
                        }
                        dirty = true;
                    }
                    KeyCode::Left | KeyCode::Char('h') => {
                        selected = selected.saturating_sub(1);
                        dirty = true;
                    }
                    KeyCode::Right | KeyCode::Char('l') if selected + 1 < filtered_paths.len() => {
                        selected += 1;
                        dirty = true;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        let step = if config.view == ViewMode::Grid {
                            last_metrics.cols
                        } else {
                            1
                        };
                        selected = selected.saturating_sub(step);
                        dirty = true;
                    }
                    KeyCode::Down | KeyCode::Char('j') if !filtered_paths.is_empty() => {
                        let step = if config.view == ViewMode::Grid {
                            last_metrics.cols
                        } else {
                            1
                        };
                        selected = (selected + step).min(filtered_paths.len() - 1);
                        dirty = true;
                    }
                    _ => {}
                }

                if config.view == ViewMode::Grid {
                    let cols = last_metrics.cols.max(1);
                    let vis = last_metrics.visible_rows.max(1);
                    let selected_row = selected / cols;
                    if selected_row < grid_scroll {
                        grid_scroll = selected_row;
                    } else if selected_row >= grid_scroll + vis {
                        grid_scroll = selected_row + 1 - vis;
                    }
                }
            }
            _ => {}
        }
    }

    progress.flush_now();
    Ok(())
}

fn rect_contains(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x
        && x < area.x.saturating_add(area.width)
        && y >= area.y
        && y < area.y.saturating_add(area.height)
}

#[allow(clippy::too_many_arguments)]
fn open_book_default(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    path: &Path,
    title: String,
    format: Format,
    config: &mut Config,
    progress: &mut ProgressStore,
    session: &mut Option<Session>,
    hud: &mut Option<Hud>,
) -> io::Result<bool> {
    match format {
        Format::Pdf => open_book_graphic(
            terminal, path, title, format, config, progress, session, hud,
        ),
        Format::Epub => {
            let saved = progress.get(path);
            match book::epub::read_book_chapters(path) {
                Ok(chapters) => {
                    *session = Some(Session::new(
                        path.to_path_buf(),
                        title,
                        Format::Epub,
                        chapters,
                        saved.position,
                        saved.scroll,
                        config.zen_wpm,
                        config.zen_chunk,
                    ));
                }
                Err(err) => {
                    *hud = Some(Hud {
                        text: format!("Error al abrir EPUB: {err}"),
                        expires: Instant::now() + HUD_DURATION,
                    });
                }
            }
            Ok(false)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn open_book_graphic(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    path: &Path,
    title: String,
    format: Format,
    config: &mut Config,
    progress: &mut ProgressStore,
    session: &mut Option<Session>,
    hud: &mut Option<Hud>,
) -> io::Result<bool> {
    let saved = progress.get(path);
    let initial = match format {
        Format::Pdf => graphic::InitialAnchor::Page {
            page: saved.position.chapter,
            word: saved.position.word,
        },
        Format::Epub => {
            let gw = book::epub::read_book_chapters(path)
                .ok()
                .map(|chs| book::global_word(&chs, book::clamp_position(&chs, saved.position)))
                .unwrap_or(0);
            graphic::InitialAnchor::GlobalWord(gw)
        }
    };

    let result = graphic::run(path, config.theme.is_dark(), initial);
    terminal.clear()?;
    match result {
        Ok(exit) => {
            config.theme = Theme::from_dark(exit.dark_mode);
            let _ = save_config(config);
            let pos = Position {
                chapter: exit.page,
                word: exit.word_in_page,
            };
            if format == Format::Pdf {
                progress.set(path, pos, 0);
                progress.flush_now();
            }
            match exit.target {
                graphic::ExitTarget::Library => {
                    if format == Format::Epub {
                        if let Ok(chs) = book::epub::read_book_chapters(path) {
                            let p = exit
                                .global_word
                                .map(|gw| book::position_from_global(&chs, gw))
                                .unwrap_or(saved.position);
                            progress.set(path, book::clamp_position(&chs, p), 0);
                            progress.flush_now();
                        }
                    }
                    Ok(true)
                }
                graphic::ExitTarget::TextReader | graphic::ExitTarget::ZenReader => {
                    let loaded = match format {
                        Format::Pdf => book::pdf::read_book_chapters(path),
                        Format::Epub => book::epub::read_book_chapters(path),
                    };
                    match loaded {
                        Ok(chapters) => {
                            let mut s = Session::new(
                                path.to_path_buf(),
                                title,
                                format,
                                chapters,
                                saved.position,
                                0,
                                config.zen_wpm,
                                config.zen_chunk,
                            );
                            s.sync_from_graphic(exit.page, exit.word_in_page, exit.global_word);
                            progress.set(path, s.position, 0);
                            progress.flush_now();
                            if exit.target == graphic::ExitTarget::ZenReader {
                                s.enter_zen(config.zen_wpm, config.zen_chunk);
                            }
                            *session = Some(s);
                        }
                        Err(_) => {
                            let msg = if format == Format::Pdf {
                                "PDF sin texto extraíble".to_string()
                            } else {
                                "No se pudo extraer texto del EPUB".to_string()
                            };
                            *hud = Some(Hud {
                                text: msg,
                                expires: Instant::now() + HUD_DURATION,
                            });
                        }
                    }
                    Ok(false)
                }
            }
        }
        Err(err) => {
            *hud = Some(Hud {
                text: format!("Modo gráfico: {err}"),
                expires: Instant::now() + HUD_DURATION,
            });
            Ok(false)
        }
    }
}

fn open_book_zen(
    path: &Path,
    title: String,
    format: Format,
    config: &Config,
    progress: &ProgressStore,
    session: &mut Option<Session>,
    hud: &mut Option<Hud>,
) {
    let saved = progress.get(path);
    let loaded = match format {
        Format::Pdf => book::pdf::read_book_chapters(path),
        Format::Epub => book::epub::read_book_chapters(path),
    };
    match loaded {
        Ok(chapters) => {
            let mut s = Session::new(
                path.to_path_buf(),
                title,
                format,
                chapters,
                saved.position,
                saved.scroll,
                config.zen_wpm,
                config.zen_chunk,
            );
            s.enter_zen(config.zen_wpm, config.zen_chunk);
            *session = Some(s);
        }
        Err(_) => {
            *hud = Some(Hud {
                text: if format == Format::Pdf {
                    "PDF sin texto extraíble".to_string()
                } else {
                    "No se pudo abrir el EPUB".to_string()
                },
                expires: Instant::now() + HUD_DURATION,
            });
        }
    }
}
