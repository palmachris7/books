// Rich inline-styled layout and Ratatui renderer over Bookokrat's AST.
use ratatui::{
    layout::Constraint,
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::theme::{Palette, rgb};

use super::{
    ast::{self, Block, Document, Inline, ListKind, Node, TableCellContent, TextOrInline},
    table::{CellData, InlineSpan as TableInlineSpan, Table},
    text as plain_text,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    Text,
    Heading(u8),
    Code,
    List,
    Quote,
    Table,
    ThematicBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineStyle {
    Plain,
    Bold,
    Italic,
    Code,
    Strike,
    Link,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledSpan {
    pub text: String,
    pub style: InlineStyle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutLine {
    pub text: String,
    pub spans: Vec<StyledSpan>,
    pub node_index: usize,
    pub word_index: usize,
    pub kind: LayoutKind,
}

impl LayoutLine {
    fn from_plain(text: String, node_index: usize, word_index: usize, kind: LayoutKind) -> Self {
        let spans = if text.is_empty() {
            Vec::new()
        } else {
            vec![StyledSpan {
                text: text.clone(),
                style: InlineStyle::Plain,
            }]
        };
        Self {
            text,
            spans,
            node_index,
            word_index,
            kind,
        }
    }

    fn from_spans(
        spans: Vec<StyledSpan>,
        node_index: usize,
        word_index: usize,
        kind: LayoutKind,
    ) -> Self {
        let text = spans.iter().map(|s| s.text.as_str()).collect::<String>();
        Self {
            text,
            spans,
            node_index,
            word_index,
            kind,
        }
    }
}

/// Flattens an AST `Text` into `(segment_text, InlineStyle)` pairs preserving inline styles.
fn flatten_text(value: &ast::Text, inherited: InlineStyle, out: &mut Vec<(String, InlineStyle)>) {
    for item in value.iter() {
        match item {
            TextOrInline::Text(node) => {
                let style = match node.style {
                    Some(ast::Style::Strong) => InlineStyle::Bold,
                    Some(ast::Style::Emphasis) => InlineStyle::Italic,
                    Some(ast::Style::Code) => InlineStyle::Code,
                    Some(ast::Style::Strikethrough) => InlineStyle::Strike,
                    None => inherited,
                };
                if !node.content.is_empty() {
                    out.push((node.content.clone(), style));
                }
            }
            TextOrInline::Inline(Inline::Link { text: label, .. }) => {
                flatten_text(label, InlineStyle::Link, out);
            }
            TextOrInline::Inline(Inline::Image { alt_text, .. }) => {
                if !alt_text.is_empty() {
                    out.push((alt_text.clone(), inherited));
                }
            }
            TextOrInline::Inline(Inline::Anchor { .. }) => {}
            TextOrInline::Inline(Inline::LineBreak) => {
                out.push(("\n".to_string(), InlineStyle::Plain));
            }
            TextOrInline::Inline(Inline::SoftBreak) => {
                out.push((" ".to_string(), InlineStyle::Plain));
            }
        }
    }
}

/// Splits styled segments into logical lines separated by `\n`, each containing
/// whitespace-delimited words composed of one or more styled pieces.
fn styled_lines(value: &ast::Text, prefix: Option<&str>) -> Vec<Vec<Vec<(String, InlineStyle)>>> {
    let mut raw = Vec::new();
    if let Some(p) = prefix {
        if !p.is_empty() {
            raw.push((p.to_string(), InlineStyle::Plain));
        }
    }
    flatten_text(value, InlineStyle::Plain, &mut raw);

    let mut lines: Vec<Vec<Vec<(String, InlineStyle)>>> = vec![Vec::new()];
    let mut cur_word: Vec<(String, InlineStyle)> = Vec::new();

    for (seg, style) in raw {
        let mut buf = String::new();
        for ch in seg.chars() {
            if ch == '\n' {
                if !buf.is_empty() {
                    cur_word.push((std::mem::take(&mut buf), style));
                }
                if !cur_word.is_empty() {
                    lines
                        .last_mut()
                        .unwrap()
                        .push(std::mem::take(&mut cur_word));
                }
                lines.push(Vec::new());
            } else if ch.is_whitespace() {
                if !buf.is_empty() {
                    cur_word.push((std::mem::take(&mut buf), style));
                }
                if !cur_word.is_empty() {
                    lines
                        .last_mut()
                        .unwrap()
                        .push(std::mem::take(&mut cur_word));
                }
            } else {
                buf.push(ch);
            }
        }
        if !buf.is_empty() {
            cur_word.push((buf, style));
        }
    }
    if !cur_word.is_empty() {
        lines.last_mut().unwrap().push(cur_word);
    }
    lines
}

fn push_span(spans: &mut Vec<StyledSpan>, text: &str, style: InlineStyle) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut() {
        if last.style == style {
            last.text.push_str(text);
            return;
        }
    }
    spans.push(StyledSpan {
        text: text.to_string(),
        style,
    });
}

fn wrap_styled_text(
    value: &ast::Text,
    prefix: Option<&str>,
    width: usize,
    node_index: usize,
    kind: LayoutKind,
    word_index: &mut usize,
    out: &mut Vec<LayoutLine>,
) {
    let lines = styled_lines(value, prefix);
    let mut emitted_any = false;
    for words in lines {
        if words.is_empty() {
            continue;
        }
        emitted_any = true;
        let mut line_spans: Vec<StyledSpan> = Vec::new();
        let mut columns = 0usize;
        let mut line_word = *word_index;

        for word_parts in words {
            let word_width: usize = word_parts.iter().map(|(part, _)| part.width()).sum();
            let separator = usize::from(!line_spans.is_empty());
            if columns + separator + word_width > width && !line_spans.is_empty() {
                out.push(LayoutLine::from_spans(
                    std::mem::take(&mut line_spans),
                    node_index,
                    line_word,
                    kind,
                ));
                columns = 0;
                line_word = *word_index;
            }
            if word_width <= width {
                if !line_spans.is_empty() {
                    push_span(&mut line_spans, " ", InlineStyle::Plain);
                    columns += 1;
                }
                for (part, style) in word_parts {
                    push_span(&mut line_spans, &part, style);
                }
                columns += word_width;
            } else {
                for (part, style) in word_parts {
                    for ch in part.chars() {
                        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                        if columns + cw > width && !line_spans.is_empty() {
                            out.push(LayoutLine::from_spans(
                                std::mem::take(&mut line_spans),
                                node_index,
                                line_word,
                                kind,
                            ));
                            columns = 0;
                            line_word = *word_index;
                        }
                        let mut buf = [0u8; 4];
                        push_span(&mut line_spans, ch.encode_utf8(&mut buf), style);
                        columns += cw;
                    }
                }
            }
            *word_index += 1;
        }
        out.push(LayoutLine::from_spans(
            line_spans, node_index, line_word, kind,
        ));
    }
    if !emitted_any {
        // Keep invariant consistent with plain_text::render skipping empty paragraphs.
    }
}

fn layout_block_content(
    block: &Block,
    pending_prefix: &mut Option<String>,
    width: usize,
    node_index: usize,
    kind: LayoutKind,
    word_index: &mut usize,
    out: &mut Vec<LayoutLine>,
) {
    match block {
        Block::Heading { content, .. } | Block::Paragraph { content } => {
            let prefix = pending_prefix.take();
            wrap_styled_text(
                content,
                prefix.as_deref(),
                width,
                node_index,
                kind,
                word_index,
                out,
            );
        }
        Block::CodeBlock { content, .. } => {
            let prefix = pending_prefix.take();
            for (idx, raw_line) in content.split('\n').enumerate() {
                let source_line = if idx == 0 {
                    if let Some(ref p) = prefix {
                        format!("{p}{raw_line}")
                    } else {
                        raw_line.to_string()
                    }
                } else {
                    raw_line.to_string()
                };
                let mut line = String::new();
                let mut columns = 0;
                let mut in_word = false;
                let mut line_word = *word_index;
                for ch in source_line.chars() {
                    let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);
                    if columns + ch_width > width && !line.is_empty() {
                        out.push(LayoutLine::from_plain(
                            std::mem::take(&mut line),
                            node_index,
                            line_word,
                            LayoutKind::Code,
                        ));
                        columns = 0;
                        line_word = *word_index - usize::from(in_word && !ch.is_whitespace());
                    }
                    if ch.is_whitespace() {
                        in_word = false;
                    } else if !in_word {
                        *word_index += 1;
                        in_word = true;
                    }
                    line.push(ch);
                    columns += ch_width;
                }
                out.push(LayoutLine::from_plain(
                    line,
                    node_index,
                    line_word,
                    LayoutKind::Code,
                ));
            }
        }
        Block::Quote { content } | Block::EpubBlock { content, .. } => {
            for child in content {
                layout_block_content(
                    &child.block,
                    pending_prefix,
                    width,
                    node_index,
                    kind,
                    word_index,
                    out,
                );
            }
        }
        Block::List {
            kind: list_kind,
            items,
        } => {
            for (index, item) in items.iter().enumerate() {
                let marker = match list_kind {
                    ListKind::Unordered => "• ".to_string(),
                    ListKind::Ordered { start } => format!("{}. ", start + index as u32),
                };
                *pending_prefix = Some(marker);
                for child in &item.content {
                    layout_block_content(
                        &child.block,
                        pending_prefix,
                        width,
                        node_index,
                        kind,
                        word_index,
                        out,
                    );
                }
                *pending_prefix = None;
            }
        }
        Block::DefinitionList { items } => {
            for item in items {
                let prefix = pending_prefix.take();
                wrap_styled_text(
                    &item.term,
                    prefix.as_deref(),
                    width,
                    node_index,
                    kind,
                    word_index,
                    out,
                );
                for def in &item.definitions {
                    for child in def {
                        layout_block_content(
                            &child.block,
                            pending_prefix,
                            width,
                            node_index,
                            kind,
                            word_index,
                            out,
                        );
                    }
                }
            }
        }
        Block::Table { header, rows, .. } => {
            let to_cells = |row: &ast::TableRow| {
                row.cells
                    .iter()
                    .map(|cell| {
                        let content = match &cell.content {
                            TableCellContent::Simple(text) => plain_text::render_text(text),
                            TableCellContent::Rich(nodes) => plain_text::render(&Document {
                                blocks: nodes.clone(),
                            }),
                        };
                        CellData::with_colspan(
                            vec![TableInlineSpan::plain(content)],
                            cell.colspan.max(1),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            let header = header.as_ref().map(to_cells);
            let rows = rows.iter().map(to_cells).collect();
            for rendered in render_table_rows(header, rows, width as u16) {
                let text = rendered
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>();
                out.push(LayoutLine::from_plain(
                    text.clone(),
                    node_index,
                    *word_index,
                    LayoutKind::Table,
                ));
                *word_index += text.split_whitespace().count();
            }
        }
        Block::ThematicBreak => {
            let text = "────────".to_string();
            *word_index += text.split_whitespace().count();
            out.push(LayoutLine::from_plain(
                text,
                node_index,
                word_index.saturating_sub(1),
                LayoutKind::ThematicBreak,
            ));
        }
    }
}

pub fn layout(document: &Document, width: usize) -> Vec<LayoutLine> {
    let width = width.max(1);
    let mut output = Vec::new();
    let mut word_index = 0;

    for (node_index, node) in document.blocks.iter().enumerate() {
        let kind = node_kind(node);
        let before = output.len();
        let mut pending_prefix = None;
        layout_block_content(
            &node.block,
            &mut pending_prefix,
            width,
            node_index,
            kind,
            &mut word_index,
            &mut output,
        );
        if output.len() > before && node_index + 1 < document.blocks.len() {
            output.push(LayoutLine::from_plain(
                String::new(),
                node_index,
                word_index,
                kind,
            ));
        }
    }
    output
}

fn node_kind(node: &Node) -> LayoutKind {
    match &node.block {
        Block::Heading { level, .. } => LayoutKind::Heading(level.as_u8()),
        Block::CodeBlock { .. } => LayoutKind::Code,
        Block::List { .. } => LayoutKind::List,
        Block::Quote { .. } => LayoutKind::Quote,
        Block::Table { .. } => LayoutKind::Table,
        Block::ThematicBreak => LayoutKind::ThematicBreak,
        _ => LayoutKind::Text,
    }
}

fn base_style_for(kind: LayoutKind, inline: InlineStyle, palette: &Palette) -> Style {
    let mut style = match kind {
        LayoutKind::Heading(1) => Style::default()
            .fg(rgb(palette.accent))
            .add_modifier(Modifier::BOLD),
        LayoutKind::Heading(2) => Style::default()
            .fg(rgb(palette.accent_alt))
            .add_modifier(Modifier::BOLD),
        LayoutKind::Heading(_) => Style::default()
            .fg(rgb(palette.fg))
            .add_modifier(Modifier::BOLD),
        LayoutKind::Code => Style::default()
            .fg(rgb(palette.code_fg))
            .bg(rgb(palette.surface)),
        LayoutKind::Quote => Style::default()
            .fg(rgb(palette.muted))
            .add_modifier(Modifier::ITALIC),
        LayoutKind::List => Style::default().fg(rgb(palette.fg)),
        LayoutKind::ThematicBreak => Style::default().fg(rgb(palette.muted)),
        LayoutKind::Text | LayoutKind::Table => Style::default().fg(rgb(palette.fg)),
    };

    match inline {
        InlineStyle::Plain => {}
        InlineStyle::Bold => style = style.add_modifier(Modifier::BOLD),
        InlineStyle::Italic => style = style.add_modifier(Modifier::ITALIC),
        InlineStyle::Code => {
            style = style.fg(rgb(palette.code_fg)).bg(rgb(palette.surface));
        }
        InlineStyle::Strike => style = style.add_modifier(Modifier::CROSSED_OUT),
        InlineStyle::Link => {
            style = style
                .fg(rgb(palette.accent))
                .add_modifier(Modifier::UNDERLINED);
        }
    }
    style
}

fn push_highlighted(
    out: &mut Vec<Span<'static>>,
    text: &str,
    base_style: Style,
    query_lower: Option<&str>,
    highlight_style: Style,
) {
    let Some(q) = query_lower.filter(|q| !q.is_empty()) else {
        out.push(Span::styled(text.to_owned(), base_style));
        return;
    };
    let lower = text.to_lowercase();
    let q_len = q.len();
    let mut cursor = 0usize;
    // Handle case-folding length differences safely by verifying slice bounds.
    if lower.len() != text.len() {
        out.push(Span::styled(text.to_owned(), base_style));
        return;
    }
    while let Some(rel) = lower[cursor..].find(q) {
        let start = cursor + rel;
        let end = start + q_len;
        if start > cursor {
            out.push(Span::styled(text[cursor..start].to_owned(), base_style));
        }
        out.push(Span::styled(text[start..end].to_owned(), highlight_style));
        cursor = end;
    }
    if cursor < text.len() {
        out.push(Span::styled(text[cursor..].to_owned(), base_style));
    }
}

pub fn render_lines(
    lines: &[LayoutLine],
    palette: &Palette,
    search_query: Option<&str>,
    active_line: Option<usize>,
) -> Vec<Line<'static>> {
    let q_lower = search_query
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .map(str::to_lowercase);
    lines
        .iter()
        .enumerate()
        .map(|(line_idx, line)| {
            if line.kind == LayoutKind::ThematicBreak {
                return Line::from(Span::styled(
                    "· · ·".to_string(),
                    Style::default().fg(rgb(palette.muted)),
                ));
            }
            let is_active = active_line == Some(line_idx);
            let hl_style = if is_active {
                Style::default()
                    .bg(rgb(palette.search_active_bg))
                    .fg(rgb(palette.search_active_fg))
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .bg(rgb(palette.search_bg))
                    .fg(rgb(palette.search_fg))
            };
            let mut spans = Vec::new();
            if line.kind == LayoutKind::Quote && !line.text.is_empty() {
                spans.push(Span::styled(
                    "│ ".to_string(),
                    Style::default().fg(rgb(palette.border)),
                ));
            }
            if line.spans.is_empty() {
                let s = base_style_for(line.kind, InlineStyle::Plain, palette);
                push_highlighted(&mut spans, &line.text, s, q_lower.as_deref(), hl_style);
            } else {
                for seg in &line.spans {
                    let s = base_style_for(line.kind, seg.style, palette);
                    push_highlighted(&mut spans, &seg.text, s, q_lower.as_deref(), hl_style);
                }
            }
            Line::from(spans)
        })
        .collect()
}

pub fn render_table_rows(
    header: Option<Vec<CellData>>,
    rows: Vec<Vec<CellData>>,
    width: u16,
) -> Vec<Line<'static>> {
    let span_width = |row: &Vec<CellData>| {
        row.iter()
            .map(|cell| cell.colspan.max(1) as usize)
            .sum::<usize>()
    };
    let columns = rows
        .iter()
        .map(span_width)
        .max()
        .unwrap_or(0)
        .max(header.as_ref().map(span_width).unwrap_or(0));
    let mut table = Table::new_with_colspans(rows).constraints(vec![Constraint::Min(1); columns]);
    if let Some(header) = header {
        table = table.header_with_colspans(header);
    }
    table
        .render_to_lines(width.max(1))
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .map(|span| Span::styled(span.content.into_owned(), span.style))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::parse::convert::HtmlToMarkdownConverter;

    #[test]
    fn table_document_renders_content_and_borders() {
        use super::super::ast::{
            Block, Document, Node, TableCell, TableCellContent, TableRow, Text,
        };
        let cell = |value: &str| TableCell {
            content: TableCellContent::Simple(Text::from(value)),
            is_header: false,
            rowspan: 1,
            colspan: 1,
        };
        let document = Document {
            blocks: vec![Node::new(
                Block::Table {
                    header: Some(TableRow {
                        cells: vec![cell("Title")],
                    }),
                    rows: vec![TableRow {
                        cells: vec![cell("Value")],
                    }],
                    alignment: vec![],
                },
                0..0,
            )],
        };
        let text = layout(&document, 30)
            .into_iter()
            .map(|line| line.text)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Title"), "{text:?}");
        assert!(text.contains("Value"), "{text:?}");
        assert!(text.contains('┌'), "{text:?}");
    }

    #[test]
    fn wraps_blocks_and_tracks_word_anchors() {
        let document = HtmlToMarkdownConverter::new().convert("<p>alpha beta</p><p>gamma</p>");
        let lines = layout(&document, 5);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["alpha", "beta", "", "gamma"]
        );
        assert_eq!(
            lines.iter().map(|line| line.word_index).collect::<Vec<_>>(),
            [0, 1, 2, 2]
        );
        assert!(
            lines
                .iter()
                .all(|line| line.node_index < document.blocks.len())
        );
    }

    #[test]
    fn anchors_match_zen_projection_across_nested_blocks() {
        let document = HtmlToMarkdownConverter::new()
            .convert("<h2>Title</h2><ul><li>alpha beta</li><li>gamma</li></ul><p>last word</p>");
        let zen_words: Vec<_> = plain_text::render(&document)
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        for width in [1, 5, 80] {
            let lines = layout(&document, width);
            let displayed = lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert_eq!(
                displayed
                    .chars()
                    .filter(|ch| !ch.is_whitespace())
                    .collect::<String>(),
                zen_words
                    .join("")
                    .chars()
                    .filter(|ch| !ch.is_whitespace())
                    .collect::<String>()
            );
            assert!(
                lines
                    .windows(2)
                    .all(|pair| pair[0].word_index <= pair[1].word_index)
            );
            assert!(lines.last().unwrap().word_index < zen_words.len());
            if width == 1 {
                assert_eq!(lines.last().unwrap().word_index, zen_words.len() - 1);
            }
        }
    }

    #[test]
    fn preserves_inline_styles_across_wrapping() {
        let document = HtmlToMarkdownConverter::new().convert(
            "<p>Normal <strong>negrita</strong> <em>cursiva</em> <code>code</code> <a href=\"https://example.com\">enlace</a></p>",
        );
        let lines = layout(&document, 18);
        let all_spans: Vec<&StyledSpan> = lines.iter().flat_map(|l| &l.spans).collect();
        assert!(
            all_spans
                .iter()
                .any(|s| s.style == InlineStyle::Bold && s.text.contains("negrita"))
        );
        assert!(
            all_spans
                .iter()
                .any(|s| s.style == InlineStyle::Italic && s.text.contains("cursiva"))
        );
        assert!(
            all_spans
                .iter()
                .any(|s| s.style == InlineStyle::Code && s.text.contains("code"))
        );
        assert!(
            all_spans
                .iter()
                .any(|s| s.style == InlineStyle::Link && s.text.contains("enlace"))
        );
    }

    #[test]
    fn highlights_search_matches_inside_rendered_lines() {
        let palette = Palette::dark();
        let line = LayoutLine::from_plain("Hola mundo hola".into(), 0, 0, LayoutKind::Text);
        let rendered = render_lines(&[line], &palette, Some("hola"), Some(0));
        assert_eq!(rendered[0].spans.len(), 3);
        assert_eq!(rendered[0].spans[0].content, "Hola");
        assert_eq!(
            rendered[0].spans[0].style.bg,
            Some(rgb(palette.search_active_bg))
        );
    }

    #[test]
    fn preserves_heading_and_code_line_kinds() {
        let document = HtmlToMarkdownConverter::new()
            .convert("<h2>Section</h2><pre><code>let x = 1;</code></pre>");
        let lines = layout(&document, 80);
        assert_eq!(lines[0].kind, LayoutKind::Heading(2));
        assert!(lines.iter().any(|line| line.kind == LayoutKind::Code));
    }

    #[test]
    fn code_keeps_indentation_and_word_anchors_when_wrapped() {
        let document = HtmlToMarkdownConverter::new().convert("<pre><code>  ab  cd</code></pre>");
        let lines = layout(&document, 5);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["  ab ", " cd"]
        );
        assert_eq!(
            lines.iter().map(|line| line.word_index).collect::<Vec<_>>(),
            [0, 1]
        );
    }

    #[test]
    fn code_continuation_keeps_the_same_word_anchor() {
        let document = HtmlToMarkdownConverter::new().convert("<pre><code>abcdef gh</code></pre>");
        let lines = layout(&document, 3);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["abc", "def", " gh"]
        );
        assert_eq!(
            lines.iter().map(|line| line.word_index).collect::<Vec<_>>(),
            [0, 0, 1]
        );
    }

    #[test]
    fn wraps_wide_characters_and_long_words_by_terminal_width() {
        let document = HtmlToMarkdownConverter::new().convert("<p>界界 abcdef</p>");
        let lines = layout(&document, 3);
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            ["界", "界", "abc", "def"]
        );
        assert_eq!(
            lines.iter().map(|line| line.word_index).collect::<Vec<_>>(),
            [0, 0, 1, 1]
        );
    }
}
