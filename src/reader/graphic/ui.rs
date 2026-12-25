//! Terminal text-layer UI drawn over Kitty graphics (`z = -2` / `z = -1`).
//! Uses explicit truecolor backgrounds so status bars, hint pills, and popups
//! remain completely opaque and crisp above rendered pages.

use std::io::{self, Write};

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::Palette;

use super::{
    lookup::DictionaryResult,
    nav::{ActiveHint, TocEntry},
    viewport::{FitMode, PageLayout, Rotation},
};

#[derive(Clone, Debug)]
pub enum PromptState<'a> {
    None,
    SearchForward(&'a str),
    SearchBackward(&'a str),
    Command(&'a str),
    HintMode(&'a str),
}

pub struct StatusBarInfo<'a> {
    pub format_label: &'static str,
    pub page: usize,
    pub page_count: usize,
    pub zoom_percent: u16,
    pub fit_mode: FitMode,
    pub layout: PageLayout,
    pub rotation: Rotation,
    pub invert_images: bool,
    pub dark_mode: bool,
    pub epub_font_size: Option<f32>,
    pub search_summary: Option<String>,
    pub hud_message: Option<&'a str>,
    pub count_prefix: &'a str,
    pub prompt: PromptState<'a>,
}

fn fg(out: &mut impl Write, rgb: (u8, u8, u8)) -> io::Result<()> {
    write!(out, "\x1b[38;2;{};{};{}m", rgb.0, rgb.1, rgb.2)
}

fn bg(out: &mut impl Write, rgb: (u8, u8, u8)) -> io::Result<()> {
    write!(out, "\x1b[48;2;{};{};{}m", rgb.0, rgb.1, rgb.2)
}

fn reset_sgr(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"\x1b[0m")
}

pub fn clear_content_cells(out: &mut impl Write, cols: u16, rows: u16) -> io::Result<()> {
    let content_rows = rows.saturating_sub(1);
    for r in 0..content_rows {
        write!(out, "\x1b[{};1H\x1b[{}X", r + 1, cols)?;
    }
    Ok(())
}

pub fn truncate_width(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if text.width() <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if used + w + 1 > max_width {
            out.push('…');
            break;
        }
        out.push(ch);
        used += w;
    }
    out
}

pub fn pad_right(text: &str, width: usize) -> String {
    let clipped = truncate_width(text, width);
    let pad = width.saturating_sub(clipped.width());
    format!("{clipped}{}", " ".repeat(pad))
}

pub fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for raw in text.split('\n') {
        let trimmed = raw.trim_end_matches('\r');
        if trimmed.is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut current = String::new();
        let mut cur_w = 0usize;
        for word in trimmed.split_whitespace() {
            let ww = word.width();
            let sep = usize::from(!current.is_empty());
            if cur_w + sep + ww > width && !current.is_empty() {
                lines.push(std::mem::take(&mut current));
                cur_w = 0;
            }
            if ww <= width {
                if !current.is_empty() {
                    current.push(' ');
                    cur_w += 1;
                }
                current.push_str(word);
                cur_w += ww;
            } else {
                for ch in word.chars() {
                    let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if cur_w + cw > width && !current.is_empty() {
                        lines.push(std::mem::take(&mut current));
                        cur_w = 0;
                    }
                    current.push(ch);
                    cur_w += cw;
                }
            }
        }
        lines.push(current);
    }
    lines
}

pub fn format_status_text(info: &StatusBarInfo<'_>) -> (String, String) {
    let total = info.page_count.max(1);
    let current = (info.page + 1).min(total);
    let pct = current.saturating_mul(100) / total;
    let zoom_label = if let Some(fs) = info.epub_font_size {
        format!("{:.0}pt", fs)
    } else {
        format!("{}% {}", info.zoom_percent, info.fit_mode.label())
    };
    let mut flags = Vec::new();
    match info.layout {
        PageLayout::Dual { cover_first: true } => flags.push("2P·C"),
        PageLayout::Dual { cover_first: false } => flags.push("2P"),
        PageLayout::Single => {}
    }
    if info.rotation != Rotation::Deg0 {
        flags.push(match info.rotation {
            Rotation::Deg90 => "90°",
            Rotation::Deg180 => "180°",
            Rotation::Deg270 => "270°",
            Rotation::Deg0 => "",
        });
    }
    if info.dark_mode && info.invert_images {
        flags.push("Inv");
    }
    let flags_str = if flags.is_empty() {
        String::new()
    } else {
        format!(" [{}]", flags.join(" "))
    };
    let left = format!(
        " {}  Pág {}/{} ({}%) · {}{}",
        info.format_label, current, total, pct, zoom_label, flags_str
    );

    let right = if let Some(msg) = info.hud_message {
        format!("{msg} ")
    } else if let Some(search) = &info.search_summary {
        format!("{search} ")
    } else if !info.count_prefix.is_empty() {
        format!("{} ", info.count_prefix)
    } else {
        "F1 ayuda · / buscar · Tab índice · f enlaces · Esc texto ".to_string()
    };
    (left, right)
}

pub fn draw_loading_indicator(
    out: &mut impl Write,
    cols: u16,
    rows: u16,
    palette: &Palette,
) -> io::Result<()> {
    let label = " Renderizando… ";
    let w = label.width() as u16;
    let col = cols.saturating_sub(w) / 2;
    let row = rows.saturating_sub(1) / 2;
    write!(out, "\x1b[{};{}H", row + 1, col + 1)?;
    bg(out, palette.surface)?;
    fg(out, palette.muted)?;
    out.write_all(label.as_bytes())?;
    reset_sgr(out)?;
    Ok(())
}

pub fn draw_status_bar(
    out: &mut impl Write,
    cols: u16,
    rows: u16,
    info: &StatusBarInfo<'_>,
    palette: &Palette,
) -> io::Result<()> {
    let cols_usize = cols as usize;
    write!(out, "\x1b[{};1H", rows)?;
    bg(out, palette.bar_bg)?;

    match info.prompt {
        PromptState::SearchForward(q) => {
            fg(out, palette.accent)?;
            let line = format!("/{q}_");
            write!(out, "\x1b[1m{}\x1b[22m", pad_right(&line, cols_usize))?;
        }
        PromptState::SearchBackward(q) => {
            fg(out, palette.accent)?;
            let line = format!("?{q}_");
            write!(out, "\x1b[1m{}\x1b[22m", pad_right(&line, cols_usize))?;
        }
        PromptState::Command(cmd) => {
            fg(out, palette.accent)?;
            let line = format!(":{cmd}_");
            write!(out, "\x1b[1m{}\x1b[22m", pad_right(&line, cols_usize))?;
        }
        PromptState::HintMode(typed) => {
            fg(out, palette.accent)?;
            let line = format!(" ENLACE: {typed}_   (escribe la etiqueta · Esc cancelar)");
            write!(out, "\x1b[1m{}\x1b[22m", pad_right(&line, cols_usize))?;
        }
        PromptState::None => {
            let (left, right) = format_status_text(info);
            let left_clipped = truncate_width(&left, cols_usize);
            let remaining = cols_usize.saturating_sub(left_clipped.width());
            let right_clipped = if remaining > 4 {
                truncate_width(&right, remaining.saturating_sub(1))
            } else {
                String::new()
            };
            let gap = cols_usize.saturating_sub(left_clipped.width() + right_clipped.width());
            fg(out, palette.bar_fg)?;
            out.write_all(left_clipped.as_bytes())?;
            out.write_all(" ".repeat(gap).as_bytes())?;
            if info.hud_message.is_some() || info.search_summary.is_some() {
                fg(out, palette.accent)?;
            } else {
                fg(out, palette.muted)?;
            }
            out.write_all(right_clipped.as_bytes())?;
        }
    }

    reset_sgr(out)?;
    Ok(())
}

pub fn draw_link_hints(
    out: &mut impl Write,
    hints: &[ActiveHint],
    typed: &str,
    palette: &Palette,
) -> io::Result<()> {
    bg(out, palette.hint_bg)?;
    fg(out, palette.hint_fg)?;
    out.write_all(b"\x1b[1m")?;
    for hint in hints {
        if !typed.is_empty() && !hint.label.starts_with(typed) {
            continue;
        }
        write!(
            out,
            "\x1b[{};{}H[{}]",
            hint.row.saturating_add(1),
            hint.col.saturating_add(1),
            hint.label
        )?;
    }
    out.write_all(b"\x1b[22m")?;
    reset_sgr(out)?;
    Ok(())
}

fn draw_box(
    out: &mut impl Write,
    col: u16,
    row: u16,
    width: u16,
    height: u16,
    title: &str,
    footer: &str,
    palette: &Palette,
) -> io::Result<()> {
    let inner_w = width.saturating_sub(2) as usize;
    bg(out, palette.popup_bg)?;
    fg(out, palette.popup_border)?;

    let title_str = if title.is_empty() {
        "─".repeat(inner_w)
    } else {
        let t = truncate_width(&format!(" {title} "), inner_w);
        let fill = inner_w.saturating_sub(t.width());
        format!("{t}{}", "─".repeat(fill))
    };
    write!(out, "\x1b[{};{}H╭{}╮", row + 1, col + 1, title_str)?;

    for dy in 1..height.saturating_sub(1) {
        write!(
            out,
            "\x1b[{};{}H│{}│",
            row + dy + 1,
            col + 1,
            " ".repeat(inner_w)
        )?;
    }

    let footer_str = if footer.is_empty() {
        "─".repeat(inner_w)
    } else {
        let f = truncate_width(&format!(" {footer} "), inner_w);
        let fill = inner_w.saturating_sub(f.width());
        format!("{f}{}", "─".repeat(fill))
    };
    write!(out, "\x1b[{};{}H╰{}╯", row + height, col + 1, footer_str)?;
    Ok(())
}

pub fn draw_toc_popup(
    out: &mut impl Write,
    cols: u16,
    rows: u16,
    entries: &[TocEntry],
    selected: usize,
    scroll: usize,
    filter: &str,
    palette: &Palette,
) -> io::Result<()> {
    let width = ((cols as usize * 70 / 100).max(36)).min(cols.saturating_sub(2) as usize) as u16;
    let height = ((rows as usize * 75 / 100).max(10)).min(rows.saturating_sub(3) as usize) as u16;
    let col = cols.saturating_sub(width) / 2;
    let row = rows.saturating_sub(height + 1) / 2;
    let title = if filter.is_empty() {
        "Índice / Tabla de contenidos".to_string()
    } else {
        format!("Índice · filtro: {filter}_")
    };
    draw_box(
        out,
        col,
        row,
        width,
        height,
        &title,
        "↑/↓ mover · Enter ir · escribe para filtrar · Esc/Tab cerrar",
        palette,
    )?;

    let inner_w = width.saturating_sub(4) as usize;
    let visible = height.saturating_sub(2) as usize;
    if entries.is_empty() {
        fg(out, palette.muted)?;
        bg(out, palette.popup_bg)?;
        write!(
            out,
            "\x1b[{};{}H{}",
            row + 2,
            col + 3,
            pad_right(
                "Este documento no tiene entradas de índice coincidentes.",
                inner_w
            )
        )?;
        reset_sgr(out)?;
        return Ok(());
    }

    for (i, entry) in entries.iter().enumerate().skip(scroll).take(visible) {
        let y = row + 1 + (i - scroll) as u16;
        let is_sel = i == selected;
        if is_sel {
            bg(out, palette.sel_bg)?;
            fg(out, palette.sel_fg)?;
        } else {
            bg(out, palette.popup_bg)?;
            fg(out, palette.popup_fg)?;
        }
        let indent = "  ".repeat(entry.level.min(5));
        let page_label = format!(" {}", entry.page + 1);
        let max_title = inner_w.saturating_sub(page_label.len());
        let label = format!("{indent}{}", entry.title);
        let clipped = truncate_width(&label, max_title);
        let gap = inner_w.saturating_sub(clipped.width() + page_label.len());
        write!(
            out,
            "\x1b[{};{}H {clipped}{}{page_label} ",
            y + 1,
            col + 2,
            " ".repeat(gap)
        )?;
    }
    reset_sgr(out)?;
    Ok(())
}

pub fn draw_dict_popup(
    out: &mut impl Write,
    cols: u16,
    rows: u16,
    result: &DictionaryResult,
    scroll: usize,
    palette: &Palette,
) -> io::Result<()> {
    let width = ((cols as usize * 72 / 100).max(38)).min(cols.saturating_sub(2) as usize) as u16;
    let height = ((rows as usize * 60 / 100).max(8)).min(rows.saturating_sub(3) as usize) as u16;
    let col = cols.saturating_sub(width) / 2;
    let row = rows.saturating_sub(height + 1) / 2;
    let title = format!("Diccionario ({}) · {}", result.source, result.word);
    draw_box(
        out,
        col,
        row,
        width,
        height,
        &title,
        "↑/↓ desplazar · Esc/Enter cerrar",
        palette,
    )?;

    let inner_w = width.saturating_sub(4) as usize;
    let visible = height.saturating_sub(2) as usize;
    let lines = wrap_lines(&result.definition, inner_w);
    bg(out, palette.popup_bg)?;
    fg(out, palette.popup_fg)?;
    for (i, line) in lines.iter().skip(scroll).take(visible).enumerate() {
        write!(
            out,
            "\x1b[{};{}H{}",
            row + 2 + i as u16,
            col + 3,
            pad_right(line, inner_w)
        )?;
    }
    reset_sgr(out)?;
    Ok(())
}

pub fn draw_help_popup(
    out: &mut impl Write,
    cols: u16,
    rows: u16,
    palette: &Palette,
) -> io::Result<()> {
    let entries = [
        ("j / k / ↑ / ↓ / rueda", "Desplazamiento continuo"),
        ("h / l / ← / →", "Desplazar X (zoom) o cambiar página"),
        (
            "J / K / PgDn / PgUp",
            "Siguiente / anterior página o pliego",
        ),
        ("Space / Ctrl-d / Ctrl-u", "Avance / retroceso de pantalla"),
        ("gg / G / <N>G", "Inicio / final / ir a página N"),
        ("s / a / = / 0", "Ajustar ancho / página / restablecer"),
        ("+ / -", "Zoom (PDF) o tamaño de fuente (EPUB)"),
        ("d / D", "Alternar 1/2 páginas / portada sola"),
        ("r / R", "Rotar +90° / -90°"),
        ("t / I", "Tema oscuro/claro / invertir imágenes"),
        ("Tab", "Abrir índice (TOC)"),
        ("f / Ctrl+Click", "Seguir enlaces (hints)"),
        ("/ / ? / n / N", "Buscar adelante / atrás / sig / ant"),
        ("Ctrl-o / Ctrl-i", "Historial de saltos atrás / adelante"),
        ("m<x> / '<x>", "Guardar / ir a marca"),
        ("w / b / arrastre", "Seleccionar palabra o texto"),
        ("y / Enter", "Copiar selección / diccionario"),
        (":", "Comandos (:42, :dual, :fit, :invert, :q)"),
        ("z / Esc / q", "Zen / modo texto / biblioteca"),
    ];
    let width = 68.min(cols.saturating_sub(2));
    let height = ((entries.len() as u16) + 2).min(rows.saturating_sub(2));
    let col = cols.saturating_sub(width) / 2;
    let row = rows.saturating_sub(height + 1) / 2;
    draw_box(
        out,
        col,
        row,
        width,
        height,
        "Atajos · Modo gráfico",
        "Esc / F1 cerrar",
        palette,
    )?;

    let inner_w = width.saturating_sub(4) as usize;
    let visible = height.saturating_sub(2) as usize;
    bg(out, palette.popup_bg)?;
    for (i, (key, desc)) in entries.iter().take(visible).enumerate() {
        let y = row + 1 + i as u16;
        let key_col = pad_right(key, 24);
        let desc_col = pad_right(desc, inner_w.saturating_sub(25));
        write!(out, "\x1b[{};{}H", y + 1, col + 3)?;
        fg(out, palette.accent)?;
        out.write_all(key_col.as_bytes())?;
        out.write_all(b" ")?;
        fg(out, palette.popup_fg)?;
        out.write_all(desc_col.as_bytes())?;
    }
    reset_sgr(out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_and_wraps_unicode_text_cleanly() {
        assert_eq!(truncate_width("hola", 10), "hola");
        assert!(truncate_width("una cadena muy larga", 8).width() <= 8);
        let wrapped = wrap_lines("uno dos tres cuatro cinco", 9);
        assert_eq!(wrapped, vec!["uno dos", "tres", "cuatro", "cinco"]);
    }

    #[test]
    fn status_bar_formats_and_fits_narrow_terminal() {
        let info = StatusBarInfo {
            format_label: "PDF",
            page: 11,
            page_count: 240,
            zoom_percent: 125,
            fit_mode: FitMode::FitWidth,
            layout: PageLayout::Dual { cover_first: true },
            rotation: Rotation::Deg90,
            invert_images: true,
            dark_mode: true,
            epub_font_size: None,
            search_summary: Some("2/9 '/hola'".into()),
            hud_message: None,
            count_prefix: "",
            prompt: PromptState::None,
        };
        let (left, right) = format_status_text(&info);
        assert!(left.contains("PDF"));
        assert!(left.contains("12/240"));
        assert!(left.contains("2P·C"));
        assert!(left.contains("90°"));
        assert!(left.contains("Inv"));
        assert!(right.contains("2/9"));

        let mut out = Vec::new();
        draw_status_bar(&mut out, 40, 24, &info, &Palette::dark()).unwrap();
        let s = String::from_utf8(out).unwrap();
        assert!(s.contains("\x1b[24;1H"));
    }
}
