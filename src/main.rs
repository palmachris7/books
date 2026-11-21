use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet, VecDeque},
    fmt::Write as _,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, MouseButton, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
mod epub;

use ratatui_image::{Resize, StatefulImage, picker::Picker, protocol::StatefulProtocol};

use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout},
    style::{Color, Modifier, Style},
    widgets::{Block, BorderType, Borders, List, ListItem, Paragraph, Widget, Wrap},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Grid,
    List,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReaderMode {
    Scroll,
    Zen,
    Logographic,
}

impl ViewMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
        }
    }

    fn toggle(&mut self) {
        *self = match self {
            Self::Grid => Self::List,
            Self::List => Self::Grid,
        };
    }
}

struct Config {
    view: ViewMode,
    roots: Vec<PathBuf>,
}

struct CoverQueue {
    queue: VecDeque<PathBuf>,
    loaded: HashSet<PathBuf>,
}

struct Book {
    title: String,
    author: String,
    search_key: String,
    path: PathBuf,
    size: u64,
    cover: RefCell<Option<StatefulProtocol>>,
    cover_requested: Cell<bool>,
    cover_done: Cell<bool>,
}

struct Library {
    books: Vec<Book>,
    duplicates: Vec<Vec<PathBuf>>,
}

struct DiscoveredRoot {
    path: PathBuf,
    selected: bool,
}

fn main() -> io::Result<()> {
    let first_arg = std::env::args().nth(1);
    if first_arg.as_deref() == Some("--discover") {
        return discover_and_print();
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let mut terminal = Terminal::new(CrosstermBackend::new(stdout))?;

    let result = run_app(&mut terminal, first_arg);

    disable_raw_mode()?;
    execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen)?;
    result
}

fn run_app(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    first_arg: Option<String>,
) -> io::Result<()> {
    let picker = Picker::from_query_stdio_with_options(
        ratatui_image::picker::cap_parser::QueryStdioOptions {
            text_sizing_protocol: true,
        },
    )
    .unwrap_or_else(|_| Picker::from_fontsize((8, 16)));
    let has_text_sizing = picker
        .capabilities()
        .contains(&ratatui_image::picker::Capability::TextSizingProtocol);

    let mut config = load_config();
    if let Some(arg) = first_arg {
        config.roots = vec![PathBuf::from(arg)];
    } else if config.roots.is_empty() {
        config.roots = choose_library_roots(terminal)?;
        if config.roots.is_empty() {
            return Ok(());
        }
        let _ = save_config(&config);
    }

    let (scan_tx, scan_rx) = mpsc::channel();
    let roots = config.roots.clone();
    let tx = scan_tx.clone();
    thread::spawn(move || {
        let _ = tx.send(scan_library(&roots));
    });
    let mut library = Library {
        books: Vec::new(),
        duplicates: Vec::new(),
    };
    let mut scan_complete = false;
    let mut scan_error = None;
    let (metadata_tx, metadata_rx) = mpsc::channel();
    let cover_queue = Arc::new((
        Mutex::new(CoverQueue {
            queue: VecDeque::new(),
            loaded: HashSet::new(),
        }),
        Condvar::new(),
    ));
    let (cover_res_tx, cover_res_rx) =
        mpsc::channel::<(PathBuf, Option<(StatefulProtocol, (u16, u16))>)>();
    for _ in 0..4 {
        let q = Arc::clone(&cover_queue);
        let tx = cover_res_tx.clone();
        let worker_picker = picker.clone();
        thread::spawn(move || {
            loop {
                let path = {
                    let (lock, cvar) = &*q;
                    let mut state = lock.lock().unwrap();
                    while state.queue.is_empty() {
                        state = cvar.wait(state).unwrap();
                    }
                    let p = state.queue.pop_front().unwrap();
                    if !state.loaded.insert(p.clone()) {
                        continue;
                    }
                    p
                };
                let proto = epub::read_cover(&path)
                    .ok()
                    .flatten()
                    .and_then(|bytes| image::load_from_memory(&bytes).ok())
                    .map(|img| {
                        let thumb = img.thumbnail(360, 540);
                        let mut p = worker_picker.new_resize_protocol(thumb);
                        let area = ratatui::layout::Rect::new(0, 0, 18, 8);
                        let sz = p.size_for(Resize::Fit(None), area);
                        ratatui_image::ResizeEncodeRender::resize_encode(
                            &mut p,
                            &Resize::Fit(None),
                            sz,
                        );
                        (p, (sz.width, sz.height))
                    });
                if tx.send((path, proto)).is_err() {
                    break;
                }
            }
        });
    }
    let mut selected = 0usize;
    let mut query = String::new();
    let mut searching = false;
    let mut grid_scroll = 0usize;
    let mut show_dups = false;
    let mut detail = false;
    let mut reader_chapters: Vec<String> = Vec::new();
    let mut reader_chapter = 0usize;
    let mut reader_scroll = 0usize;
    let mut reader_max_scroll = 0usize;
    let mut reader_page_size = 1usize;
    let mut reader_zoom = 0u8;
    let mut scaled_reader_drawn = false;
    let mut reader_mode = ReaderMode::Scroll;
    let mut reader_words = Vec::new();
    let mut reader_word_chapters = Vec::new();
    let mut reader_word_paragraph_ends = Vec::new();
    let mut reader_word_index = 0usize;
    let mut reader_finished = false;
    let mut reader_wpm = 300u16;
    let mut reader_paused = false;
    let mut reader_next_tick = Instant::now();
    let mut reader_error: Option<String> = None;
    let mut progress = load_progress();

    loop {
        if !scan_complete {
            if let Ok(result) = scan_rx.try_recv() {
                scan_complete = true;
                match result {
                    Ok(scanned) => {
                        library = scanned;
                        load_metadata_async(&library, metadata_tx.clone());
                        let (lock, cvar) = &*cover_queue;
                        let mut state = lock.lock().unwrap();
                        for book in &library.books {
                            state.queue.push_back(book.path.clone());
                        }
                        cvar.notify_all();
                    }
                    Err(error) => scan_error = Some(error.to_string()),
                }
            }
        }
        while let Ok((path, metadata)) = metadata_rx.try_recv() {
            if let Some(book) = library.books.iter_mut().find(|book| book.path == path) {
                if !metadata.title.is_empty() {
                    book.title = metadata.title;
                }
                book.author = metadata.author;
                book.search_key = make_search_key(&book.title, &book.author, &book.path);
            }
        }
        while let Ok((path, proto)) = cover_res_rx.try_recv() {
            if let Some(book) = library.books.iter().find(|book| book.path == path) {
                book.cover_done.set(true);
                if let Some((p, _)) = proto {
                    *book.cover.borrow_mut() = Some(p);
                }
            }
        }
        if reader_mode != ReaderMode::Scroll && !reader_paused && Instant::now() >= reader_next_tick
        {
            let frame_words = reader_frame_words(
                &reader_words,
                &reader_word_paragraph_ends,
                reader_word_index,
                reader_mode,
            );
            if reader_word_index + frame_words < reader_words.len() {
                reader_word_index += frame_words;
                if let Some(&chapter) = reader_word_chapters.get(reader_word_index) {
                    if chapter != reader_chapter {
                        reader_chapter = chapter;
                        reader_scroll = 0;
                    }
                }
                reader_next_tick = Instant::now()
                    + reader_interval(
                        &reader_words,
                        &reader_word_paragraph_ends,
                        reader_word_index,
                        reader_wpm,
                        reader_mode,
                    );
            } else {
                reader_finished = true;
                reader_paused = true;
            }
        }

        let query_lower = query.to_lowercase();
        let filtered: Vec<&Book> = library
            .books
            .iter()
            .filter(|book| book_matches(book, &query_lower))
            .collect();

        if selected >= filtered.len() {
            selected = filtered.len().saturating_sub(1);
        }

        let mut cols = 1usize;
        let mut visible_rows = 1usize;
        let mut hit_boxes: Vec<(usize, ratatui::layout::Rect)> = Vec::new();
        let scaled_reader_active = has_text_sizing
            && reader_zoom > 0
            && reader_mode == ReaderMode::Scroll
            && !reader_chapters.is_empty();
        if scaled_reader_active != scaled_reader_drawn {
            terminal.clear()?;
            scaled_reader_drawn = scaled_reader_active;
        }

        terminal.draw(|frame| {
            hit_boxes.clear();
            if reader_mode != ReaderMode::Scroll && !reader_chapters.is_empty() {
                let area = frame.area();
                let frame_words = reader_frame_words(
                    &reader_words,
                    &reader_word_paragraph_ends,
                    reader_word_index,
                    reader_mode,
                );
                let finished = reader_finished;
                let paused = if finished {
                    " · FIN"
                } else if reader_paused {
                    " · PAUSA"
                } else {
                    ""
                };
                let space_action = if finished {
                    "Esc volver"
                } else if !reader_paused {
                    "Space pausa"
                } else if reader_word_index == 0 {
                    "Space inicia"
                } else {
                    "Space reanuda"
                };
                match reader_mode {
                    ReaderMode::Zen => {
                        let word = reader_words.get(reader_word_index).map(String::as_str).unwrap_or("");
                        let word_area = ratatui::layout::Rect::new(0, area.height / 2, area.width, 1);
                        frame.render_widget(
                            Paragraph::new(word)
                                .alignment(ratatui::layout::Alignment::Center)
                                .style(Style::default().fg(Color::White).add_modifier(Modifier::BOLD)),
                            word_area,
                        );
                    }
                    ReaderMode::Logographic => {
                        let end = (reader_word_index + frame_words).min(reader_words.len());
                        let group = &reader_words[reader_word_index..end];
                        let text = group.join("\n");
                        let text_width = group.iter().map(|word| word.chars().count()).max().unwrap_or(1) as u16;
                        let box_width = (text_width + 4).min(area.width.saturating_sub(2)).max(1);
                        let box_height = (group.len() as u16 + 2).min(area.height.saturating_sub(2)).max(1);
                        let box_area = ratatui::layout::Rect::new(
                            area.x + area.width.saturating_sub(box_width) / 2,
                            area.y + area.height.saturating_sub(box_height) / 2,
                            box_width,
                            box_height,
                        );
                        frame.render_widget(
                            Paragraph::new(text)
                                .alignment(ratatui::layout::Alignment::Center)
                                .block(Block::default().borders(Borders::ALL).border_style(Style::default().fg(Color::White))),
                            box_area,
                        );
                    }
                    ReaderMode::Scroll => {}
                }
                let mode_label = match reader_mode {
                    ReaderMode::Zen => "ZEN",
                    ReaderMode::Logographic => "LOGOGRÁFICO",
                    ReaderMode::Scroll => "",
                };
                let footer = format!(" {mode_label} · {reader_wpm} palabras/min{paused} · {space_action} · +/- velocidad · Esc texto ");
                frame.render_widget(
                    Paragraph::new(footer).alignment(ratatui::layout::Alignment::Center)
                        .style(Style::default().fg(Color::DarkGray)),
                    ratatui::layout::Rect::new(0, area.height.saturating_sub(1), area.width, 1),
                );
                return;
            }
            if !reader_chapters.is_empty() {
                let chunks = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(3), Constraint::Length(1)])
                    .split(frame.area());
                let text = &reader_chapters[reader_chapter.min(reader_chapters.len() - 1)];
                let title = filtered
                    .get(selected)
                    .map(|book| book.title.as_str())
                    .unwrap_or("BOOK");
                if scaled_reader_active {
                    let block = Block::default()
                        .title(format!(" {title} · READER "))
                        .borders(Borders::ALL);
                    let inner = block.inner(chunks[0]);
                    frame.render_widget(block, chunks[0]);
                    let lines = wrap_reader_text(text, (inner.width / 2).max(1) as usize);
                    let visible = (inner.height / 2) as usize;
                    reader_page_size = visible.max(1);
                    reader_max_scroll = lines.len().saturating_sub(visible);
                    reader_scroll = reader_scroll.min(reader_max_scroll);
                    frame.render_widget(
                        Osc66Reader {
                            lines: &lines,
                            scroll: reader_scroll,
                            zoom: reader_zoom,
                        },
                        inner,
                    );
                } else {
                    let viewport = chunks[0].height.saturating_sub(2) as usize;
                    reader_page_size = viewport.max(1);
                    // Estimate wrapped rows per logical line; over-counting only allows blank overscroll.
                    let width = chunks[0].width.saturating_sub(2).max(1) as usize;
                    let rows: usize = text
                        .lines()
                        .map(|line| line.chars().count().max(1).div_ceil(width))
                        .sum();
                    reader_max_scroll = rows.saturating_sub(viewport);
                    reader_scroll = reader_scroll.min(reader_max_scroll);
                    frame.render_widget(
                        Paragraph::new(text.as_str())
                            .wrap(Wrap { trim: false })
                            .scroll((reader_scroll as u16, 0))
                            .block(Block::default().title(format!(" {title} · READER ")).borders(Borders::ALL)),
                        chunks[0],
                    );
                }
                let size_help = if has_text_sizing {
                    format!("+/- tamaño {}%", [100, 150, 200][reader_zoom.min(2) as usize])
                } else {
                    "tamaño no compatible".to_string()
                };
                frame.render_widget(
                    Paragraph::new(format!(" ↑/↓: línea · ←/→: pantalla · {size_help} · z: Zen · l: Logográfico · Esc: biblioteca "))
                        .style(Style::default().fg(Color::DarkGray)),
                    chunks[1],
                );
                return;
            }
            if detail && !filtered.is_empty() {
                let book = filtered[selected];
                let cover = if book.cover.borrow().is_some() {
                    "Portada cargada"
                } else {
                    "EPUB"
                };
                let error = reader_error
                    .as_deref()
                    .map(|message| format!("\n\n  Error de lectura: {message}"))
                    .unwrap_or_default();
                let body = format!(
                    "\n  {}\n\n  Autor: {}\n  Formato: EPUB\n  Progreso: 0%\n  {}{}\n\n  [Enter] Leer   [b/Esc] Biblioteca",
                    book.title,
                    if book.author.is_empty() { "Desconocido" } else { &book.author },
                    cover,
                    error
                );
                frame.render_widget(
                    Paragraph::new(body).block(
                        Block::default()
                            .title(" BOOK DETAILS ")
                            .borders(Borders::ALL),
                    ),
                    frame.area(),
                );
                return;
            }

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Min(5),
                    Constraint::Length(3),
                ])
                .split(frame.area());

            let search_label = if searching {
                format!(" Search: {query}_ ")
            } else if !query.is_empty() {
                format!(" Filter: {query} ")
            } else {
                " [/] Search ".to_string()
            };

            let header = Paragraph::new(format!(
                " Biblioteca · {} libros · {} duplicados    {}",
                filtered.len(),
                library.duplicates.len(),
                search_label
            ))
            .block(Block::default().title(" BOOKS ").borders(Borders::ALL));
            frame.render_widget(header, chunks[0]);

            if show_dups {
                let mut lines = Vec::new();
                if library.duplicates.is_empty() {
                    lines.push(ListItem::new("  No duplicates found."));
                } else {
                    for (i, group) in library.duplicates.iter().enumerate() {
                        lines.push(ListItem::new(format!("Group {}:", i + 1)));
                        for p in group {
                            lines.push(ListItem::new(format!("  • {}", p.display())));
                        }
                    }
                }
                let list = List::new(lines).block(
                    Block::default()
                        .title(" DUPLICATES ")
                        .borders(Borders::ALL),
                );
                frame.render_widget(list, chunks[1]);
            } else if filtered.is_empty() {
                let message = if let Some(error) = &scan_error {
                    format!("\n  Library scan failed: {error}")
                } else if !scan_complete {
                    "\n  Scanning library…".to_string()
                } else {
                    "\n  No matching EPUB books.".to_string()
                };
                frame.render_widget(
                    Paragraph::new(message).block(Block::default().borders(Borders::ALL)),
                    chunks[1],
                );
            } else if config.view == ViewMode::List {
                let height = chunks[1].height.saturating_sub(2) as usize;
                let offset = selected.saturating_sub(height.saturating_sub(1));
                let items: Vec<ListItem> = filtered
                    .iter()
                    .enumerate()
                    .skip(offset)
                    .take(height)
                    .map(|(i, b)| {
                        hit_boxes.push((
                            i,
                            ratatui::layout::Rect::new(
                                chunks[1].x + 1,
                                chunks[1].y + 1 + (i - offset) as u16,
                                chunks[1].width.saturating_sub(2),
                                1,
                            ),
                        ));
                        let style = if i == selected {
                            Style::default()
                                .fg(Color::Yellow)
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        };
                        let marker = if i == selected { ">" } else { " " };
                        ListItem::new(format!(
                            "{marker} {:<42} {:<24} 0%",
                            truncate(&b.title, 42),
                            truncate(&b.author, 24)
                        ))
                            .style(style)
                    })
                    .collect();
                frame.render_widget(
                    List::new(items).block(Block::default().borders(Borders::ALL)),
                    chunks[1],
                );
            } else {
                let inner = Block::default().borders(Borders::ALL).inner(chunks[1]);
                frame.render_widget(Block::default().borders(Borders::ALL), chunks[1]);

                let gap_x = 2u16;
                let gap_y = 1u16;
                let card_h = 15u16;
                cols = ((inner.width / 22).max(1) as usize).min(7);
                let card_w = inner
                    .width
                    .saturating_sub(gap_x * (cols as u16 - 1))
                    / cols as u16;
                let rows_vis = ((inner.height + gap_y) / (card_h + gap_y)).max(1) as usize;
                visible_rows = rows_vis;
                let max_row = filtered.len().div_ceil(cols).saturating_sub(rows_vis);
                grid_scroll = grid_scroll.min(max_row);
                let row_offset = grid_scroll;

                for idx in 0..filtered.len() {
                    let r = idx / cols;
                    let c = idx % cols;
                    if r < row_offset || r >= row_offset + rows_vis {
                        continue;
                    }
                    let vr = r - row_offset;
                    let rect = ratatui::layout::Rect {
                        x: inner.x + (c as u16) * (card_w + gap_x),
                        y: inner.y + (vr as u16) * (card_h + gap_y),
                        width: card_w,
                        height: card_h.min(
                            inner.height.saturating_sub((vr as u16) * (card_h + gap_y)),
                        ),
                    };
                    hit_boxes.push((idx, rect));
                    let selected_card = idx == selected;
                    let style = if selected_card {
                        Style::default()
                            .fg(Color::Rgb(235, 203, 139))
                            .bg(Color::Rgb(59, 66, 82))
                    } else {
                        Style::default()
                    };
                    let cover_width = rect.width.saturating_sub(2).min(18);
                    let cover_area = ratatui::layout::Rect {
                        x: rect.x + (rect.width.saturating_sub(cover_width)) / 2,
                        y: rect.y + 1,
                        width: cover_width,
                        height: rect.height.saturating_sub(7),
                    };
                    frame.render_widget(
                        Block::default()
                            .borders(Borders::ALL)
                            .border_type(if selected_card {
                                BorderType::Double
                            } else {
                                BorderType::Plain
                            })
                            .border_style(style)
                            .style(style),
                        rect,
                    );
                    let book = filtered[idx];
                    if !book.cover_done.get() && !book.cover_requested.get() {
                        book.cover_requested.set(true);
                        let (lock, cvar) = &*cover_queue;
                        let mut state = lock.lock().unwrap();
                        state.queue.push_front(book.path.clone());
                        cvar.notify_one();
                    }
                    if let Some(cover) = book.cover.borrow_mut().as_mut() {
                        let image_size = cover.size_for(Resize::Fit(None), cover_area);
                        let image_area = ratatui::layout::Rect {
                            x: (cover_area.x
                                + cover_area.width.saturating_sub(image_size.width) / 2
                                + 1)
                                .min(
                                    cover_area.x
                                        + cover_area.width.saturating_sub(image_size.width),
                                ),
                            y: cover_area.y
                                + cover_area.height.saturating_sub(image_size.height) / 2,
                            width: image_size.width,
                            height: image_size.height,
                        };
                        frame.render_stateful_widget(StatefulImage::default(), image_area, cover);
                    } else if book.cover_done.get() {
                        frame.render_widget(Paragraph::new("No cover"), cover_area);
                    } else {
                        frame.render_widget(Paragraph::new("…"), cover_area);
                    }
                    let labels = ratatui::layout::Rect {
                        x: rect.x + 1,
                        y: rect.y + rect.height.saturating_sub(5),
                        width: rect.width.saturating_sub(2),
                        height: 4,
                    };
                    let text_width = labels.width.saturating_sub(2) as usize;
                    let author = truncate(&book.author, text_width);
                    frame.render_widget(
                        Paragraph::new(format!(
                            "{}\n{}\n0%",
                            wrap_title(&book.title, text_width),
                            author
                        ))
                        .alignment(ratatui::layout::Alignment::Left)
                        .style(if selected_card {
                            Style::default()
                                .fg(Color::Rgb(236, 239, 244))
                                .bg(Color::Rgb(59, 66, 82))
                                .add_modifier(Modifier::BOLD)
                        } else {
                            Style::default()
                        }),
                        labels,
                    );
                }
            }

            let footer_text = if searching {
                " [Enter/Esc] Done   [Backspace] Delete "
            } else {
                " [hjkl/Arrows] Move  [g] Grid/List  [/] Search  [d] Dups  [c] Libraries  [q] Quit "
            };
            frame.render_widget(
                Paragraph::new(footer_text).block(Block::default().borders(Borders::ALL)),
                chunks[2],
            );
        })?;

        if event::poll(Duration::from_millis(50))? {
            let event = event::read()?;
            if let Event::Mouse(mouse) = event {
                let hit = hit_boxes.iter().find(|(_, area)| {
                    mouse.column >= area.x
                        && mouse.column < area.x.saturating_add(area.width)
                        && mouse.row >= area.y
                        && mouse.row < area.y.saturating_add(area.height)
                });
                match mouse.kind {
                    MouseEventKind::Moved => {
                        if let Some((index, _)) = hit {
                            selected = *index;
                        }
                    }
                    MouseEventKind::Down(MouseButton::Left) => {
                        if let Some((index, _)) = hit {
                            selected = *index;
                            if !searching && !show_dups {
                                detail = true;
                            }
                        }
                    }
                    MouseEventKind::ScrollUp if reader_mode != ReaderMode::Scroll => {}
                    MouseEventKind::ScrollDown if reader_mode != ReaderMode::Scroll => {}
                    MouseEventKind::ScrollUp => {
                        if reader_chapters.is_empty() {
                            grid_scroll = grid_scroll.saturating_sub(1);
                        } else if reader_scroll > 0 {
                            reader_scroll -= 1;
                        } else if reader_chapter > 0 {
                            reader_chapter -= 1;
                            reader_scroll = usize::MAX;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    MouseEventKind::ScrollDown => {
                        if reader_chapters.is_empty() {
                            grid_scroll = grid_scroll.saturating_add(1);
                        } else if reader_scroll < reader_max_scroll {
                            reader_scroll += 1;
                        } else if reader_chapter + 1 < reader_chapters.len() {
                            reader_chapter += 1;
                            reader_scroll = 0;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            if let Event::Key(key) = event {
                if searching {
                    match key.code {
                        KeyCode::Enter | KeyCode::Esc => searching = false,
                        KeyCode::Backspace => {
                            query.pop();
                        }
                        KeyCode::Up => {
                            selected = selected.saturating_sub(if config.view == ViewMode::Grid {
                                cols
                            } else {
                                1
                            });
                        }
                        KeyCode::Down if !filtered.is_empty() => {
                            let step = if config.view == ViewMode::Grid {
                                cols
                            } else {
                                1
                            };
                            selected = (selected + step).min(filtered.len() - 1);
                        }
                        KeyCode::Left => selected = selected.saturating_sub(1),
                        KeyCode::Right if selected + 1 < filtered.len() => selected += 1,
                        KeyCode::Char(ch) => query.push(ch),
                        _ => {}
                    }
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') => {
                        save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        break;
                    }
                    KeyCode::Esc if reader_mode != ReaderMode::Scroll => {
                        reader_mode = ReaderMode::Scroll;
                        reader_words.clear();
                        reader_word_chapters.clear();
                        reader_word_paragraph_ends.clear();
                        reader_word_index = 0;
                        reader_finished = false;
                        reader_paused = false;
                        save_chapter(&mut progress, &filtered, selected, reader_chapter);
                    }
                    KeyCode::Esc if !reader_chapters.is_empty() => {
                        save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        reader_chapters.clear();
                        reader_chapter = 0;
                        reader_scroll = 0;
                    }
                    KeyCode::Char('z')
                        if !reader_chapters.is_empty() && reader_mode == ReaderMode::Scroll =>
                    {
                        (
                            reader_words,
                            reader_word_chapters,
                            reader_word_paragraph_ends,
                        ) = tokenize_reader_chapters(&reader_chapters, reader_chapter);
                        reader_word_index = 0;
                        reader_finished = false;
                        reader_wpm = 300;
                        reader_mode = ReaderMode::Zen;
                        reader_paused = true;
                        reader_next_tick = Instant::now()
                            + reader_interval(
                                &reader_words,
                                &reader_word_paragraph_ends,
                                0,
                                reader_wpm,
                                reader_mode,
                            );
                    }
                    KeyCode::Char('l')
                        if !reader_chapters.is_empty() && reader_mode == ReaderMode::Scroll =>
                    {
                        (
                            reader_words,
                            reader_word_chapters,
                            reader_word_paragraph_ends,
                        ) = tokenize_reader_chapters(&reader_chapters, reader_chapter);
                        reader_word_index = 0;
                        reader_finished = false;
                        reader_wpm = 150;
                        reader_mode = ReaderMode::Logographic;
                        reader_paused = true;
                        reader_next_tick = Instant::now()
                            + reader_interval(
                                &reader_words,
                                &reader_word_paragraph_ends,
                                0,
                                reader_wpm,
                                reader_mode,
                            );
                    }
                    KeyCode::Char(' ') if reader_mode != ReaderMode::Scroll && !reader_paused => {
                        reader_paused = true;
                    }
                    KeyCode::Char(' ') if reader_mode != ReaderMode::Scroll && !reader_finished => {
                        reader_paused = false;
                        reader_next_tick = Instant::now()
                            + reader_interval(
                                &reader_words,
                                &reader_word_paragraph_ends,
                                reader_word_index,
                                reader_wpm,
                                reader_mode,
                            );
                    }
                    KeyCode::Char('+') | KeyCode::Char('=')
                        if reader_mode != ReaderMode::Scroll =>
                    {
                        let (min, max, step) = reader_speed_limits(reader_mode);
                        reader_wpm = reader_wpm.saturating_add(step).min(max).max(min);
                        if !reader_paused {
                            reader_next_tick = Instant::now()
                                + reader_interval(
                                    &reader_words,
                                    &reader_word_paragraph_ends,
                                    reader_word_index,
                                    reader_wpm,
                                    reader_mode,
                                );
                        }
                    }
                    KeyCode::Char('-') if reader_mode != ReaderMode::Scroll => {
                        let (min, _, step) = reader_speed_limits(reader_mode);
                        reader_wpm = reader_wpm.saturating_sub(step).max(min);
                        if !reader_paused {
                            reader_next_tick = Instant::now()
                                + reader_interval(
                                    &reader_words,
                                    &reader_word_paragraph_ends,
                                    reader_word_index,
                                    reader_wpm,
                                    reader_mode,
                                );
                        }
                    }
                    KeyCode::Char('+') | KeyCode::Char('=')
                        if reader_mode == ReaderMode::Scroll
                            && !reader_chapters.is_empty()
                            && has_text_sizing =>
                    {
                        let next_zoom = (reader_zoom + 1).min(2);
                        if next_zoom != reader_zoom {
                            if reader_zoom == 0 {
                                reader_scroll = reader_scroll.saturating_mul(2);
                            }
                            reader_zoom = next_zoom;
                        }
                    }
                    KeyCode::Char('-')
                        if reader_mode == ReaderMode::Scroll
                            && !reader_chapters.is_empty()
                            && has_text_sizing =>
                    {
                        let next_zoom = reader_zoom.saturating_sub(1);
                        if next_zoom == 0 && reader_zoom > 0 {
                            reader_scroll /= 2;
                        }
                        reader_zoom = next_zoom;
                    }
                    _ if reader_mode != ReaderMode::Scroll => {}
                    KeyCode::Enter
                        if reader_chapters.is_empty() && detail && !filtered.is_empty() =>
                    {
                        let path = filtered[selected].path.clone();
                        match epub::read_chapters(&path) {
                            Ok(chapters) => {
                                let saved = progress.get(&path).copied().unwrap_or(0);
                                reader_chapter = saved.min(chapters.len() - 1);
                                reader_chapters = chapters;
                                reader_scroll = 0;
                                reader_error = None;
                            }
                            Err(error) => reader_error = Some(error.to_string()),
                        }
                    }
                    KeyCode::Down if !reader_chapters.is_empty() => {
                        if reader_scroll < reader_max_scroll {
                            reader_scroll += 1;
                        } else if reader_chapter + 1 < reader_chapters.len() {
                            reader_chapter += 1;
                            reader_scroll = 0;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    KeyCode::Up if !reader_chapters.is_empty() => {
                        if reader_scroll > 0 {
                            reader_scroll -= 1;
                        } else if reader_chapter > 0 {
                            reader_chapter -= 1;
                            reader_scroll = usize::MAX;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    KeyCode::Right if !reader_chapters.is_empty() => {
                        if reader_scroll < reader_max_scroll {
                            reader_scroll =
                                (reader_scroll + reader_page_size).min(reader_max_scroll);
                        } else if reader_chapter + 1 < reader_chapters.len() {
                            reader_chapter += 1;
                            reader_scroll = 0;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    KeyCode::Left if !reader_chapters.is_empty() => {
                        if reader_scroll > 0 {
                            reader_scroll = reader_scroll.saturating_sub(reader_page_size);
                        } else if reader_chapter > 0 {
                            reader_chapter -= 1;
                            reader_scroll = usize::MAX;
                            save_chapter(&mut progress, &filtered, selected, reader_chapter);
                        }
                    }
                    _ if !reader_chapters.is_empty() => {}
                    KeyCode::Char('b') | KeyCode::Esc if reader_chapters.is_empty() && detail => {
                        detail = false
                    }
                    KeyCode::Enter if !filtered.is_empty() && !show_dups => detail = true,
                    KeyCode::Char('/') => searching = true,
                    KeyCode::Esc => {
                        query.clear();
                        show_dups = false;
                    }
                    KeyCode::Char('d') => show_dups = !show_dups,
                    KeyCode::Char('g') => {
                        config.view.toggle();
                        let _ = save_config(&config);
                    }
                    KeyCode::Char('c') => {
                        let roots = choose_library_roots(terminal)?;
                        if !roots.is_empty() {
                            config.roots = roots.clone();
                            let _ = save_config(&config);
                            library.books.clear();
                            library.duplicates.clear();
                            scan_complete = false;
                            scan_error = None;
                            selected = 0;
                            let tx = scan_tx.clone();
                            thread::spawn(move || {
                                let _ = tx.send(scan_library(&roots));
                            });
                        }
                    }
                    KeyCode::Left | KeyCode::Char('h') => selected = selected.saturating_sub(1),
                    KeyCode::Right | KeyCode::Char('l') if selected + 1 < filtered.len() => {
                        selected += 1;
                    }
                    KeyCode::Up | KeyCode::Char('k') => {
                        let step = if config.view == ViewMode::Grid {
                            cols
                        } else {
                            1
                        };
                        selected = selected.saturating_sub(step);
                    }
                    KeyCode::Down | KeyCode::Char('j') if !filtered.is_empty() => {
                        let step = if config.view == ViewMode::Grid {
                            cols
                        } else {
                            1
                        };
                        selected = (selected + step).min(filtered.len() - 1);
                    }
                    _ => {}
                }
                if config.view == ViewMode::Grid && !searching {
                    let selected_row = selected / cols;
                    if selected_row < grid_scroll {
                        grid_scroll = selected_row;
                    } else if selected_row >= grid_scroll + visible_rows {
                        grid_scroll = selected_row + 1 - visible_rows;
                    }
                }
            }
        }
    }

    Ok(())
}

fn tokenize_reader_chapters(
    chapters: &[String],
    start: usize,
) -> (Vec<String>, Vec<usize>, Vec<bool>) {
    let mut words = Vec::new();
    let mut word_chapters = Vec::new();
    let mut paragraph_ends = Vec::new();
    for (chapter, text) in chapters.iter().enumerate().skip(start) {
        for paragraph in text.split("\n\n").filter(|p| !p.trim().is_empty()) {
            let paragraph_words: Vec<_> = paragraph.split_whitespace().collect();
            for (index, word) in paragraph_words.iter().enumerate() {
                words.push((*word).to_string());
                word_chapters.push(chapter);
                paragraph_ends.push(index + 1 == paragraph_words.len());
            }
        }
    }
    (words, word_chapters, paragraph_ends)
}

fn reader_frame_words(
    words: &[String],
    paragraph_ends: &[bool],
    index: usize,
    mode: ReaderMode,
) -> usize {
    let limit = match mode {
        ReaderMode::Zen | ReaderMode::Scroll => 1,
        ReaderMode::Logographic => 3,
    }
    .min(words.len().saturating_sub(index))
    .max(1);
    if mode != ReaderMode::Logographic {
        return limit;
    }
    for offset in 0..limit {
        if reader_word_pause(words, paragraph_ends, index + offset).is_some() {
            return offset + 1;
        }
    }
    limit
}

fn reader_speed_limits(mode: ReaderMode) -> (u16, u16, u16) {
    match mode {
        ReaderMode::Zen => (90, 300, 10),
        ReaderMode::Logographic => (150, 900, 50),
        ReaderMode::Scroll => (1, 1, 1),
    }
}

fn reader_interval(
    words: &[String],
    paragraph_ends: &[bool],
    index: usize,
    wpm: u16,
    mode: ReaderMode,
) -> Duration {
    let count = reader_frame_words(words, paragraph_ends, index, mode);
    let mut seconds = 60.0 * count as f64 / wpm.max(1) as f64;
    if let Some(pause) = reader_word_pause(words, paragraph_ends, index + count - 1) {
        seconds += pause;
    }
    Duration::from_secs_f64(seconds)
}

fn reader_word_pause(words: &[String], paragraph_ends: &[bool], index: usize) -> Option<f64> {
    let word = words.get(index)?;
    let end = word.trim_end_matches(['"', '\'', ')', ']', '}', '”', '’', '»']);
    let paragraph_end = paragraph_ends.get(index).copied().unwrap_or(false);
    punctuation_pause(end, words.get(index + 1).map(String::as_str), paragraph_end)
}

fn punctuation_pause(word: &str, next_word: Option<&str>, paragraph_end: bool) -> Option<f64> {
    if paragraph_end {
        Some(2.0)
    } else if word.ends_with("...") || word.ends_with('…') {
        Some(1.0)
    } else if word.ends_with(',') {
        Some(1.0)
    } else if word.ends_with(';') || word.ends_with(':') || word.ends_with('—') {
        Some(1.5)
    } else if matches!(word.chars().last(), Some('?' | '!')) {
        Some(2.0)
    } else if word.ends_with('.')
        && !is_abbreviation(word)
        && next_word.is_some_and(starts_with_uppercase)
    {
        Some(2.0)
    } else {
        None
    }
}

fn starts_with_uppercase(word: &str) -> bool {
    word.chars()
        .find(|character| character.is_alphanumeric())
        .is_some_and(char::is_uppercase)
}

fn is_abbreviation(word: &str) -> bool {
    let abbreviation = word.trim_end_matches('.').to_lowercase();
    matches!(
        abbreviation.as_str(),
        "sr" | "sra"
            | "srta"
            | "dr"
            | "dra"
            | "d"
            | "dña"
            | "ud"
            | "uds"
            | "etc"
            | "ej"
            | "p.ej"
            | "núm"
            | "n.º"
            | "pág"
            | "págs"
            | "vol"
            | "cap"
            | "fig"
            | "mr"
            | "mrs"
            | "ms"
            | "prof"
            | "st"
            | "vs"
            | "e.g"
            | "i.e"
            | "a.m"
            | "p.m"
            | "a.c"
            | "d.c"
    )
}

fn truncate(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() && max_chars > 1 {
        format!("{}…", taken.chars().take(max_chars - 1).collect::<String>())
    } else {
        taken
    }
}

fn make_search_key(title: &str, author: &str, path: &Path) -> String {
    format!("{}\n{}\n{}", title, author, path.to_string_lossy()).to_lowercase()
}

fn book_matches(book: &Book, query_lower: &str) -> bool {
    query_lower.is_empty() || book.search_key.contains(query_lower)
}

fn wrap_title(title: &str, width: usize) -> String {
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

fn wrap_reader_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for source_line in text.split('\n') {
        let source_line = source_line.strip_suffix('\r').unwrap_or(source_line);
        let mut line = String::new();
        let mut line_width = 0;
        for source_char in source_line.chars() {
            let ch = if source_char.is_control() {
                '�'
            } else {
                source_char
            };
            let char_width = ratatui::text::Span::raw(ch.to_string()).width();
            if !line.is_empty() && line_width + char_width > width {
                lines.push(std::mem::take(&mut line));
                line_width = 0;
            }
            line.push(ch);
            line_width += char_width;
        }
        lines.push(line);
    }
    lines
}

fn osc66_output(area: ratatui::layout::Rect, lines: &[String], scroll: usize, zoom: u8) -> String {
    let mut output = String::new();
    for y in area.top()..area.bottom() {
        write!(output, "\x1b[{};{}H\x1b[{}X", y + 1, area.x + 1, area.width)
            .expect("write to string");
    }

    let metadata = if zoom == 1 { "s=2:n=3:d=4" } else { "s=2" };
    for (row, line) in lines
        .iter()
        .skip(scroll)
        .take((area.height / 2) as usize)
        .enumerate()
    {
        let y = area.y + row as u16 * 2;
        write!(output, "\x1b[{};{}H", y + 1, area.x + 1).expect("write to string");
        let safe_line: String = line
            .chars()
            .map(|ch| if ch.is_control() { '�' } else { ch })
            .collect();
        if !safe_line.is_empty() {
            write!(output, "\x1b]66;{metadata};{safe_line}\x1b\\").expect("write to string");
        }
    }
    output.push_str("\x1b[0m");
    output
}

struct Osc66Reader<'a> {
    lines: &'a [String],
    scroll: usize,
    zoom: u8,
}

impl Widget for Osc66Reader<'_> {
    fn render(self, area: ratatui::layout::Rect, buf: &mut ratatui::buffer::Buffer) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        for y in area.top()..area.bottom() {
            for x in area.left()..area.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.skip = true;
                }
            }
        }
        let output = osc66_output(area, self.lines, self.scroll, self.zoom);
        if let Some(cell) = buf.cell_mut((area.x, area.y)) {
            cell.skip = false;
            cell.set_symbol(&output);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Book, ReaderMode, book_matches, make_search_key, osc66_output, parse_progress,
        punctuation_pause, reader_interval, tokenize_reader_chapters, wrap_reader_text, wrap_title,
    };
    use std::{
        cell::{Cell, RefCell},
        path::PathBuf,
    };

    #[test]
    fn parses_progress_lines_with_tabs_and_ignores_junk() {
        let map = parse_progress("/books/a.epub\t3\n/bad line\n/books/b.epub\tx\n/c\t0\n");
        assert_eq!(map.len(), 2);
        assert_eq!(map[&PathBuf::from("/books/a.epub")], 3);
        assert_eq!(map[&PathBuf::from("/c")], 0);
    }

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
    fn rsvp_pauses_follow_sentence_and_paragraph_boundaries() {
        assert_eq!(punctuation_pause("hola,", None, false), Some(1.0));
        assert_eq!(punctuation_pause("hola;", None, false), Some(1.5));
        assert_eq!(punctuation_pause("hola:", None, false), Some(1.5));
        assert_eq!(punctuation_pause("hola…", None, false), Some(1.0));
        assert_eq!(punctuation_pause("hola...", None, false), Some(1.0));
        assert_eq!(punctuation_pause("hola.", Some("Mundo"), false), Some(2.0));
        assert_eq!(punctuation_pause("hola?", None, false), Some(2.0));
        assert_eq!(punctuation_pause("hola!", None, false), Some(2.0));
        assert_eq!(punctuation_pause("hola.", Some("mundo"), false), None);
        assert_eq!(punctuation_pause("Sr.", Some("García"), false), None);
        assert_eq!(punctuation_pause("hola", None, true), Some(2.0));

        let comma = vec!["hola,".to_string()];
        assert!(
            (reader_interval(&comma, &[false], 0, 300, ReaderMode::Zen).as_secs_f64() - 1.2).abs()
                < 0.001
        );
        let paragraph = vec!["hola".to_string()];
        assert!(
            (reader_interval(&paragraph, &[true], 0, 300, ReaderMode::Zen).as_secs_f64() - 2.2)
                .abs()
                < 0.001
        );
    }

    #[test]
    fn logographic_mode_groups_up_to_three_words_and_stops_at_punctuation() {
        let words = vec!["uno".to_string(), "dos".to_string(), "tres".to_string()];
        assert!(
            (reader_interval(&words, &[false; 3], 0, 150, ReaderMode::Logographic).as_secs_f64()
                - 1.2)
                .abs()
                < 0.001
        );
        let words = vec!["uno,".to_string(), "dos".to_string(), "tres".to_string()];
        assert!(
            (reader_interval(&words, &[false; 3], 0, 150, ReaderMode::Logographic).as_secs_f64()
                - 1.4)
                .abs()
                < 0.001
        );
    }

    #[test]
    fn speed_modes_tokenize_across_chapter_boundaries() {
        let chapters = vec![
            "uno dos\n\n tres cuatro".to_string(),
            "cinco seis".to_string(),
        ];
        let (words, locations, paragraph_ends) = tokenize_reader_chapters(&chapters, 0);
        assert_eq!(words, ["uno", "dos", "tres", "cuatro", "cinco", "seis"]);
        assert_eq!(locations, [0, 0, 0, 0, 1, 1]);
        assert_eq!(paragraph_ends, [false, true, false, true, false, true]);
    }

    #[test]
    fn reader_wrap_uses_display_width_and_keeps_paragraph_breaks() {
        assert_eq!(
            wrap_reader_text("ab界cd\n\nz", 3),
            ["ab", "界c", "d", "", "z"]
        );
    }

    #[test]
    fn reader_text_cannot_inject_terminal_escape_sequences() {
        assert_eq!(wrap_reader_text("a\x1b]0;owned\x07b", 80), ["a�]0;owned�b"]);
        let output = osc66_output(
            ratatui::layout::Rect::new(0, 0, 80, 4),
            &["a\x1b]66;malicious".to_string()],
            0,
            1,
        );
        assert!(!output.contains("\x1b]66;malicious"));
        assert!(output.contains("\x1b]66;s=2:n=3:d=4;a�]66;malicious\x1b\\"));
    }

    #[test]
    fn osc66_reader_clears_and_uses_requested_scale() {
        let output = osc66_output(
            ratatui::layout::Rect::new(2, 3, 10, 4),
            &["Hola".to_string()],
            0,
            2,
        );
        assert!(output.starts_with("\x1b[4;3H\x1b[10X"));
        assert!(output.contains("\x1b]66;s=2;Hola\x1b\\"));
    }

    #[test]
    fn wraps_long_titles_to_two_lines() {
        let title = wrap_title("A very long book title for the shelf", 12);
        assert_eq!(title.lines().count(), 2);
        assert!(title.ends_with('…'));
        assert!(title.lines().all(|line| line.chars().count() <= 12));
    }
}

fn config_path() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config/books/config.conf")
}

fn load_config() -> Config {
    let mut view = ViewMode::Grid;
    let mut roots = Vec::new();
    if let Ok(text) = fs::read_to_string(config_path()) {
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("view=") {
                view = if v == "list" {
                    ViewMode::List
                } else {
                    ViewMode::Grid
                };
            } else if let Some(r) = line.strip_prefix("root=") {
                let p = PathBuf::from(r);
                if p.exists() {
                    roots.push(p);
                }
            }
        }
    }
    Config { view, roots }
}

fn save_config(config: &Config) -> io::Result<()> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = format!("view={}\n", config.view.as_str());
    for root in &config.roots {
        out.push_str(&format!("root={}\n", root.display()));
    }
    fs::write(path, out)
}

fn progress_path() -> PathBuf {
    config_path().with_file_name("progress.conf")
}

fn parse_progress(text: &str) -> HashMap<PathBuf, usize> {
    let mut map = HashMap::new();
    for line in text.lines() {
        if let Some((path, chapter)) = line.rsplit_once('\t') {
            if let Ok(chapter) = chapter.parse() {
                map.insert(PathBuf::from(path), chapter);
            }
        }
    }
    map
}

fn load_progress() -> HashMap<PathBuf, usize> {
    fs::read_to_string(progress_path())
        .map(|text| parse_progress(&text))
        .unwrap_or_default()
}

fn save_progress(progress: &HashMap<PathBuf, usize>) -> io::Result<()> {
    let path = progress_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut out = String::new();
    for (book, chapter) in progress {
        out.push_str(&format!("{}\t{}\n", book.display(), chapter));
    }
    fs::write(path, out)
}

fn save_chapter(
    progress: &mut HashMap<PathBuf, usize>,
    books: &[&Book],
    selected: usize,
    chapter: usize,
) {
    if let Some(book) = books.get(selected) {
        progress.insert(book.path.clone(), chapter);
        let _ = save_progress(progress);
    }
}

fn choose_library_roots(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
) -> io::Result<Vec<PathBuf>> {
    let mut discovered = discover_roots();
    let mut selected = 0usize;

    loop {
        terminal.draw(|frame| {
            let area = frame.area();
            let items: Vec<ListItem> = discovered
                .iter()
                .enumerate()
                .map(|(index, root)| {
                    let cursor = if index == selected { ">" } else { " " };
                    let checked = if root.selected { "x" } else { " " };
                    ListItem::new(format!("{cursor} [{checked}] {}", root.path.display()))
                })
                .collect();
            let list = List::new(items).block(
                Block::default()
                    .title(
                        " BOOKS · CHOOSE LIBRARIES · [Space] Toggle [a] All [Enter] Save [q] Quit ",
                    )
                    .borders(Borders::ALL),
            );
            frame.render_widget(list, area);
        })?;

        if event::poll(Duration::from_millis(250))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Char('q') | KeyCode::Esc => return Ok(Vec::new()),
                    KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                    KeyCode::Down | KeyCode::Char('j') if selected + 1 < discovered.len() => {
                        selected += 1;
                    }
                    KeyCode::Char(' ') => {
                        if let Some(root) = discovered.get_mut(selected) {
                            root.selected = !root.selected;
                        }
                    }
                    KeyCode::Char('a') => {
                        let all_selected = discovered.iter().all(|root| root.selected);
                        for root in &mut discovered {
                            root.selected = !all_selected;
                        }
                    }
                    KeyCode::Enter => {
                        return Ok(discovered
                            .into_iter()
                            .filter(|root| root.selected)
                            .map(|root| root.path)
                            .collect());
                    }
                    _ => {}
                }
            }
        }
    }
}

fn discover_roots() -> Vec<DiscoveredRoot> {
    discover_library_roots()
        .into_iter()
        .map(|path| DiscoveredRoot {
            path,
            selected: true,
        })
        .collect()
}

fn discover_and_print() -> io::Result<()> {
    let roots = discover_library_roots();
    println!("BOOKS · LIBRARY DISCOVERY\n");
    let mut total = 0;
    for root in roots {
        let mut files = Vec::new();
        collect_epubs(&root, &mut files)?;
        println!("{:>4} EPUBs  {}", files.len(), root.display());
        total += files.len();
    }
    println!("\nTotal: {total} EPUBs");
    Ok(())
}

fn discover_library_roots() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![PathBuf::from(".")];
    };

    let candidates = [
        home.join("Documents/Books"),
        home.join("Documents"),
        home.join("Downloads"),
        home.join("Desktop"),
        home.join("Books"),
    ];
    let mut roots = Vec::new();
    for path in candidates {
        if path.is_dir()
            && !roots
                .iter()
                .any(|r: &PathBuf| path.starts_with(r) || r.starts_with(&path))
        {
            roots.push(path);
        }
    }
    if roots.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        roots
    }
}

fn scan_library(roots: &[PathBuf]) -> io::Result<Library> {
    let mut files = Vec::new();
    for root in roots {
        collect_epubs(root, &mut files)?;
    }
    files.sort();
    files.dedup();

    let mut books: Vec<Book> = Vec::new();
    let mut duplicates: Vec<Vec<PathBuf>> = Vec::new();

    for path in files {
        let size = fs::metadata(&path)?.len();
        let mut duplicate_group = None;
        for (index, existing) in books.iter().enumerate() {
            if size == existing.size && same_file(&path, &existing.path)? {
                duplicate_group = Some(index);
                break;
            }
        }

        if let Some(index) = duplicate_group {
            if let Some(group) = duplicates
                .iter_mut()
                .find(|group| group.contains(&books[index].path))
            {
                group.push(path);
            } else {
                duplicates.push(vec![books[index].path.clone(), path]);
            }
        } else {
            let fallback = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Untitled")
                .to_string();
            let search_key = make_search_key(&fallback, "", &path);
            books.push(Book {
                title: fallback,
                author: String::new(),
                search_key,
                path,
                size,
                cover: RefCell::new(None),
                cover_requested: Cell::new(false),
                cover_done: Cell::new(false),
            });
        }
    }

    books.sort_by(|a, b| a.title.to_lowercase().cmp(&b.title.to_lowercase()));
    Ok(Library { books, duplicates })
}

fn load_metadata_async(library: &Library, sender: mpsc::Sender<(PathBuf, epub::Metadata)>) {
    let paths: Vec<PathBuf> = library.books.iter().map(|book| book.path.clone()).collect();
    thread::spawn(move || {
        for path in paths {
            if let Ok(metadata) = epub::read_metadata(&path) {
                if sender.send((path, metadata)).is_err() {
                    break;
                }
            }
        }
    });
}

fn collect_epubs(path: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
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
            collect_epubs(&p, files)?;
        }
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("epub"))
    {
        files.push(path.to_path_buf());
    }
    Ok(())
}

fn same_file(left: &Path, right: &Path) -> io::Result<bool> {
    if left == right {
        return Ok(true);
    }
    let left_metadata = fs::metadata(left)?;
    let right_metadata = fs::metadata(right)?;
    if left_metadata.len() != right_metadata.len() {
        return Ok(false);
    }

    let mut left_file = File::open(left)?;
    let mut right_file = File::open(right)?;
    let mut left_buffer = [0; 8192];
    let mut right_buffer = [0; 8192];

    loop {
        let left_read = left_file.read(&mut left_buffer)?;
        let right_read = right_file.read(&mut right_buffer)?;
        if left_read != right_read {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
        if left_buffer[..left_read] != right_buffer[..right_read] {
            return Ok(false);
        }
    }
}
