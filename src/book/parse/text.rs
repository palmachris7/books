use super::ast::{Block, Document, Inline, TableCellContent, TextOrInline};

/// Minimal structural text projection for Books modes; visual layout is separate.
pub fn render(document: &Document) -> String {
    document
        .blocks
        .iter()
        .map(|node| render_node(node))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

pub(crate) fn render_node(node: &super::ast::Node) -> String {
    let mut paragraphs = Vec::new();
    render_block(&node.block, &mut paragraphs);
    paragraphs
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn render_block(block: &Block, out: &mut Vec<String>) {
    match block {
        Block::Heading { content, .. } | Block::Paragraph { content } => out.push(text(content)),
        Block::CodeBlock { content, .. } => out.push(content.clone()),
        Block::Quote { content } | Block::EpubBlock { content, .. } => {
            for node in content {
                render_block(&node.block, out);
            }
        }
        Block::List { kind, items } => {
            for (index, item) in items.iter().enumerate() {
                let marker = match kind {
                    super::ast::ListKind::Unordered => "• ".to_string(),
                    super::ast::ListKind::Ordered { start } => {
                        format!("{}. ", start + index as u32)
                    }
                };
                let before = out.len();
                for node in &item.content {
                    render_block(&node.block, out);
                }
                if let Some(first) = out.get_mut(before) {
                    first.insert_str(0, &marker);
                }
            }
        }
        Block::DefinitionList { items } => {
            for item in items {
                out.push(text(&item.term));
                for definition in &item.definitions {
                    for node in definition {
                        render_block(&node.block, out);
                    }
                }
            }
        }
        Block::Table { header, rows, .. } => {
            if let Some(row) = header {
                render_row(row, out);
            }
            for row in rows {
                render_row(row, out);
            }
        }
        Block::ThematicBreak => out.push("────────".into()),
    }
}

fn render_row(row: &super::ast::TableRow, out: &mut Vec<String>) {
    out.push(
        row.cells
            .iter()
            .map(|cell| match &cell.content {
                TableCellContent::Simple(text_value) => text(text_value),
                TableCellContent::Rich(nodes) => {
                    let mut cells = Vec::new();
                    for node in nodes {
                        render_block(&node.block, &mut cells);
                    }
                    cells.join(" ")
                }
            })
            .collect::<Vec<_>>()
            .join(" | "),
    );
}

pub(crate) fn render_text(value: &super::ast::Text) -> String {
    text_to_string(value)
}

fn text(value: &super::ast::Text) -> String {
    text_to_string(value)
        .split('\n')
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n")
}

// Ported from Bookokrat's MarkdownTextReader::text_to_string (AGPL-3.0-or-later).
fn text_to_string(value: &super::ast::Text) -> String {
    let mut result = String::new();
    for item in value.iter() {
        match item {
            TextOrInline::Text(node) => result.push_str(&node.content),
            TextOrInline::Inline(Inline::Link { text: label, .. }) => {
                result.push_str(&text_to_string(label));
            }
            TextOrInline::Inline(Inline::Image { alt_text, .. }) => result.push_str(alt_text),
            TextOrInline::Inline(Inline::Anchor { .. }) => {}
            TextOrInline::Inline(Inline::LineBreak) => result.push('\n'),
            TextOrInline::Inline(Inline::SoftBreak) => result.push(' '),
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::convert::HtmlToMarkdownConverter;
    use super::*;

    #[test]
    fn renders_structured_epub_text_with_paragraph_breaks() {
        let document =
            HtmlToMarkdownConverter::new().convert("<h1>Title</h1><p>Hello <em>world</em>.</p>");
        assert_eq!(render(&document), "Title\n\nHello world.");
    }

    #[test]
    fn inline_conversion_preserves_bookokrat_breaks() {
        let mut content = super::super::ast::Text::from("before");
        content.push_inline(Inline::LineBreak);
        content.push_text("after".into());
        assert_eq!(text_to_string(&content), "before\nafter");
        assert_eq!(text(&content), "before\nafter");
    }

    #[test]
    fn renders_list_markers() {
        let document = HtmlToMarkdownConverter::new().convert("<ul><li>one</li><li>two</li></ul>");
        assert!(render(&document).contains("• one"));
        assert!(render(&document).contains("• two"));
    }
}
