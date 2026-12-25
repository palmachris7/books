// Adapted from Bookokrat (Copyright Rafael Bagmanov), licensed under AGPL-3.0-or-later.
// Source: https://github.com/bugzmanov/bookokrat
use super::ast::{
    Block, DefinitionListItem, Document, HeadingLevel, Inline, Node, Style, Text, TextNode,
    TextOrInline,
};
use super::math::{MathMLParser, mathml_to_ascii};
use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{NodeData, RcDom};
use regex::Regex;
use std::rc::Rc;
use std::sync::LazyLock;

static SELF_CLOSING_NON_VOID_RE: LazyLock<Regex> = LazyLock::new(|| {
    // In XHTML, tags like <title/> and <p/> are valid self-closing tags.
    // But html5ever parses as HTML5 where these are NOT void elements.
    // We must convert them to <title></title> and <p></p> before parsing.
    Regex::new(r"(?i)<(title|p|div|span|a|li|ul|ol|table|tr|td|th|tbody|thead|h1|h2|h3|h4|h5|h6|iframe|textarea|script|style|canvas|object|video|audio|noscript|template|slot|select|option|optgroup|button|datalist|output|progress|meter|details|summary|dialog|menu|menuitem)(\s[^>]*)?\s*/>").unwrap()
});

// html5ever treats `</\nfoo>` as a parse error (not a closing tag).
// Some EPUB sources line-wrap mid-tag, producing `</\nmrow>` etc.
static BROKEN_END_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"</\s+(\w)").unwrap());

pub(crate) fn fix_html_for_parser(html: &str) -> String {
    let fixed = SELF_CLOSING_NON_VOID_RE.replace_all(html, |caps: &regex::Captures| {
        let tag = &caps[1];
        let attrs = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        format!("<{tag}{attrs}></{tag}>")
    });
    BROKEN_END_TAG_RE.replace_all(&fixed, "</$1").into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HtmlTitlePreference {
    TitleThenH1,
    HeadingsThenTitle,
}

pub fn extract_html_title(html: &str, preference: HtmlTitlePreference) -> Option<String> {
    let preprocessed = fix_html_for_parser(html);
    let dom = parse_document(RcDom::default(), Default::default())
        .from_utf8()
        .read_from(&mut preprocessed.as_bytes())
        .ok()?;

    match preference {
        HtmlTitlePreference::TitleThenH1 => extract_document_title(&dom.document)
            .or_else(|| find_first_element_text(&dom.document, &["h1"])),
        HtmlTitlePreference::HeadingsThenTitle => {
            find_first_element_text(&dom.document, &["h1", "h2", "h3"])
                .or_else(|| extract_document_title(&dom.document))
        }
    }
}

pub fn extract_chapter_title(html: &str) -> Option<String> {
    let title = extract_html_title(html, HtmlTitlePreference::HeadingsThenTitle)?;
    if title.len() < 100 { Some(title) } else { None }
}

fn extract_document_title(node: &Rc<markup5ever_rcdom::Node>) -> Option<String> {
    let head = find_first_element(node, "head")?;
    find_first_element_text(&head, &["title"])
}

fn find_first_element_text(
    node: &Rc<markup5ever_rcdom::Node>,
    tag_names: &[&str],
) -> Option<String> {
    let element = find_first_element_matching(node, &|tag_name| {
        tag_names
            .iter()
            .any(|candidate| tag_name.eq_ignore_ascii_case(candidate))
    })?;

    let mut text = String::new();
    collect_title_text(&element, &mut text);

    let normalized = normalize_title_whitespace(&text);
    if normalized.is_empty() {
        None
    } else {
        Some(normalized)
    }
}

fn find_first_element(
    node: &Rc<markup5ever_rcdom::Node>,
    tag_name: &str,
) -> Option<Rc<markup5ever_rcdom::Node>> {
    find_first_element_matching(node, &|candidate| candidate.eq_ignore_ascii_case(tag_name))
}

fn find_first_element_matching(
    node: &Rc<markup5ever_rcdom::Node>,
    predicate: &impl Fn(&str) -> bool,
) -> Option<Rc<markup5ever_rcdom::Node>> {
    if let NodeData::Element { name, .. } = &node.data
        && predicate(name.local.as_ref())
    {
        return Some(node.clone());
    }

    for child in node.children.borrow().iter() {
        if let Some(found) = find_first_element_matching(child, predicate) {
            return Some(found);
        }
    }

    None
}

fn collect_title_text(node: &Rc<markup5ever_rcdom::Node>, output: &mut String) {
    match &node.data {
        NodeData::Text { contents } => {
            output.push_str(&contents.borrow());
        }
        NodeData::Element { name, .. } => {
            let tag_name = name.local.as_ref();
            if tag_name.eq_ignore_ascii_case("script")
                || tag_name.eq_ignore_ascii_case("style")
                || tag_name.eq_ignore_ascii_case("template")
            {
                return;
            }

            if tag_name.eq_ignore_ascii_case("br") {
                output.push(' ');
            }

            for child in node.children.borrow().iter() {
                collect_title_text(child, output);
            }
        }
        _ => {
            for child in node.children.borrow().iter() {
                collect_title_text(child, output);
            }
        }
    }
}

fn normalize_title_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strategy for content collection mode
#[derive(Debug, Clone)]
enum ContentCollectionMode {
    /// Collect as flat text (for headings, simple content)
    FlatText,
    /// Collect as structured blocks (for complex content with math)
    StructuredBlocks,
}

/// Result of content collection
enum ContentResult {
    Text(Text),
    Blocks(Vec<Node>),
}

impl ContentResult {
    fn into_text(self) -> Text {
        match self {
            ContentResult::Text(text) => text,
            ContentResult::Blocks(blocks) => {
                let mut text = Text::default();
                for block_node in blocks {
                    match block_node.block {
                        Block::Paragraph { content } => {
                            for item in content.into_iter() {
                                text.push(item);
                            }
                        }
                        Block::CodeBlock { content, .. } => {
                            text.push_text(TextNode::new(content, Some(Style::Code)));
                        }
                        _ => {} // Skip other block types for now
                    }
                }
                text
            }
        }
    }

    fn into_blocks(self) -> Vec<Node> {
        match self {
            ContentResult::Blocks(blocks) => blocks,
            ContentResult::Text(text) => {
                if text.is_empty() {
                    vec![Node::new(
                        Block::Paragraph {
                            content: Text::default(),
                        },
                        0..0,
                    )]
                } else {
                    vec![Node::new(Block::Paragraph { content: text }, 0..0)]
                }
            }
        }
    }
}

enum MathContent {
    Inline(String),
    Block(String),
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
enum TextTransform {
    Subscript,
    Superscript,
}

#[derive(Debug, Clone)]
struct ProcessingContext {
    in_table: bool,
    current_style: Option<Style>,
    text_transform: Option<TextTransform>,
}

/// Analysis result for detecting layout tables vs data tables
#[derive(Debug, Default)]
struct LayoutTableAnalysis {
    total_cells: usize,
    empty_cells: usize,
    content_cells: usize,
    spacer_images: usize,
    has_complex_spanning: bool,
    nested_table_count: usize,
    max_content_per_row: usize,
}

impl LayoutTableAnalysis {
    fn is_layout_table(&self) -> bool {
        // Heuristic 1: Single-cell tables are layout (used for alignment/styling)
        if self.total_cells == 1 {
            return true;
        }

        // Heuristic 2: Mostly empty cells (>50%)
        if self.total_cells > 0 && self.empty_cells as f32 / self.total_cells as f32 > 0.5 {
            return true;
        }

        // Heuristic 3: Contains spacer images
        if self.spacer_images > 0 {
            return true;
        }

        // Heuristic 4: Only 1-2 cells contain real content but many total cells
        if self.content_cells <= 2 && self.total_cells > 4 {
            return true;
        }

        // Heuristic 5: Each row has at most 1 content cell (vertical layout table)
        if self.max_content_per_row <= 1 && self.total_cells > 3 {
            return true;
        }

        false
    }
}

/// Converts HTML content to clean Markdown AST with text formatting and cleanup.
///
/// This converter is responsible for the first phase of the HTML→Markdown→Text pipeline.
/// It handles HTML parsing using html5ever, AST creation, and text cleanup during conversion.
///
/// # Responsibilities
///
/// ## HTML Parsing and DOM Traversal
/// - Parses HTML using html5ever with proper DOM handling
/// - Traverses DOM nodes and converts to Markdown AST structures
/// - Handles various HTML elements (headings, paragraphs, images, MathML, etc.)
///
/// # Usage
///
/// ```rust,no_run
/// use bookokrat::parsing::html_to_markdown::HtmlToMarkdownConverter;
/// # fn main() {
/// let mut converter = HtmlToMarkdownConverter::new();
/// # let html_content = "<p>Hello world</p>";
/// let markdown_doc = converter.convert(html_content);
/// # }
/// ```
pub struct HtmlToMarkdownConverter {}

impl HtmlToMarkdownConverter {
    pub fn new() -> Self {
        HtmlToMarkdownConverter {}
    }

    fn attach_container_id_or_insert_anchor(
        &self,
        id: String,
        start_len: usize,
        document: &mut Document,
    ) {
        if start_len < document.blocks.len() {
            if document.blocks[start_len].id.is_none() {
                document.blocks[start_len].id = Some(id);
            } else if document.blocks[start_len].id.as_deref() != Some(&id) {
                let mut text = Text::default();
                text.push_inline(Inline::Anchor { id });
                let anchor_node = Node::new(Block::Paragraph { content: text }, 0..0);
                document.blocks.insert(start_len, anchor_node);
            }
        } else {
            let mut text = Text::default();
            text.push_inline(Inline::Anchor { id });
            let anchor_node = Node::new(Block::Paragraph { content: text }, 0..0);
            document.blocks.push(anchor_node);
        }
    }

    fn collect_content(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        mode: ContentCollectionMode,
        context: ProcessingContext,
    ) -> ContentResult {
        match mode {
            ContentCollectionMode::FlatText => {
                let mut text = Text::default();
                self.collect_as_text(node, &mut text, context);
                ContentResult::Text(text)
            }
            ContentCollectionMode::StructuredBlocks => {
                let mut blocks = Vec::new();
                let mut current_text = Text::default();
                self.collect_as_blocks(node, &mut blocks, &mut current_text, context);

                // Flush any remaining text
                if !current_text.is_empty() {
                    blocks.push(Node::new(
                        Block::Paragraph {
                            content: current_text,
                        },
                        0..0,
                    ));
                }

                ContentResult::Blocks(blocks)
            }
        }
    }

    fn handle_math_element(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        mode: &ContentCollectionMode,
    ) -> MathContent {
        let math_html = self.serialize_node_to_html(node);
        match mathml_to_ascii(&math_html, true) {
            Ok(ascii_math) => match mode {
                ContentCollectionMode::StructuredBlocks if ascii_math.contains('\n') => {
                    MathContent::Block(ascii_math)
                }
                _ => MathContent::Inline(ascii_math),
            },
            Err(e) => MathContent::Error(format!("Failed to parse math: {e:?}")),
        }
    }

    fn handle_link_element(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        context: ProcessingContext,
    ) -> Option<Inline> {
        if let Some(href) = self.get_attr_value(attrs, "href") {
            let mut link_text = Text::default();
            for child in node.children.borrow().iter() {
                self.collect_as_text(child, &mut link_text, context.clone());
            }
            let title = self.get_attr_value(attrs, "title");

            let (link_type, target_chapter, target_anchor) = super::ast::classify_link_href(&href);

            Some(Inline::Link {
                text: link_text,
                url: href,
                title,
                link_type,
                target_chapter,
                target_anchor,
            })
        } else {
            None
        }
    }

    fn normalize_text_content(
        &self,
        content: &str,
        current_text: &Text,
        current_style: Option<Style>,
    ) -> Option<String> {
        // Special case: if content is only whitespace but we have existing text,
        // preserve a single space to maintain separation between elements
        if content.trim().is_empty() {
            if !current_text.is_empty() && content.contains(|c: char| c.is_whitespace()) {
                return Some(" ".to_string());
            }
            return None;
        }

        let mut normalized = content.split_whitespace().collect::<Vec<_>>().join(" ");

        // Preserve leading space if original had it and we already have content
        if !current_text.is_empty() && content.chars().next().is_some_and(|c| c.is_whitespace()) {
            normalized = format!(" {normalized}");
        }

        // Preserve trailing space if original had it
        if content.chars().last().is_some_and(|c| c.is_whitespace()) {
            normalized.push(' ');
        }

        if normalized.trim().is_empty() {
            return None;
        }

        // Add spacing around inline code elements
        let adjusted_content = if current_style == Some(Style::Code) {
            self.add_code_spacing(&normalized)
        } else {
            normalized
        };

        Some(adjusted_content)
    }

    pub fn convert(&mut self, html: &str) -> Document {
        let preprocessed = fix_html_for_parser(html);
        let dom = parse_document(RcDom::default(), Default::default())
            .from_utf8()
            .read_from(&mut preprocessed.as_bytes())
            .unwrap();

        let mut document = Document::new();
        self.visit_node(&dom.document, &mut document);
        document
    }

    fn visit_node(&mut self, node: &Rc<markup5ever_rcdom::Node>, document: &mut Document) {
        match node.data {
            NodeData::Document => {
                for child in node.children.borrow().iter() {
                    self.visit_node(child, document);
                }
            }
            NodeData::Element {
                ref name,
                ref attrs,
                ..
            } => {
                self.visit_element(name, attrs, node, document);
            }
            NodeData::Text { contents: _ } => {
                // For now, we'll handle text within element contexts
                // TODO: Implement text handling
            }
            _ => {
                // Handle comments, doctypes, etc. by visiting children
                for child in node.children.borrow().iter() {
                    self.visit_node(child, document);
                }
            }
        }
    }

    fn visit_element(
        &mut self,
        name: &html5ever::QualName,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let tag_name = name.local.as_ref();

        if let Some(epub_type) = self.get_epub_type_attr(attrs) {
            self.handle_epub_block(tag_name, epub_type, attrs, node, document);
            return;
        }

        match tag_name {
            "html" | "body" => {
                for child in node.children.borrow().iter() {
                    self.visit_node(child, document);
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.handle_heading(tag_name, attrs, node, document);
            }
            "div" | "section" | "article" | "main" => {
                let div_id = self.get_attr_value(attrs, "id");
                let start_len = document.blocks.len();

                let mut has_immediate_heading = false;
                for child in node.children.borrow().iter() {
                    if let NodeData::Element { ref name, .. } = child.data {
                        let child_tag = name.local.as_ref();
                        if matches!(child_tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                            has_immediate_heading = true;
                            break;
                        }
                        if child_tag != "style" && child_tag != "script" {
                            // If we hit a non-heading element, stop looking
                            break;
                        }
                    } else if let NodeData::Text { ref contents } = child.data {
                        // Skip whitespace-only text nodes
                        if !contents.borrow().trim().is_empty() {
                            break;
                        }
                    }
                }

                if has_immediate_heading && div_id.is_some() {
                    for child in node.children.borrow().iter() {
                        if let NodeData::Element {
                            ref name,
                            ref attrs,
                            ..
                        } = child.data
                        {
                            let child_tag = name.local.as_ref();
                            if matches!(child_tag, "h1" | "h2" | "h3" | "h4" | "h5" | "h6") {
                                let heading_id = self.get_attr_value(attrs, "id");
                                if heading_id.is_none() {
                                    self.handle_heading_with_id(
                                        child_tag,
                                        child,
                                        document,
                                        div_id.clone(),
                                    );
                                } else {
                                    self.handle_heading(child_tag, attrs, child, document);
                                }
                            } else {
                                self.visit_node(child, document);
                            }
                        } else {
                            self.visit_node(child, document);
                        }
                    }
                } else if self.has_only_inline_content(node) {
                    let blocks = self.extract_formatted_content_as_blocks(node, false);
                    for mut block_node in blocks {
                        let should_add = match &block_node.block {
                            Block::Paragraph { content } => !content.is_empty(),
                            Block::CodeBlock { content, .. } => !content.trim().is_empty(),
                            _ => true,
                        };
                        if should_add {
                            if matches!(block_node.block, Block::Paragraph { .. })
                                && block_node.id.is_none()
                            {
                                block_node.id = div_id.clone();
                            }
                            document.blocks.push(block_node);
                        }
                    }
                } else {
                    for child in node.children.borrow().iter() {
                        self.visit_node(child, document);
                    }
                }

                if let Some(div_id) = div_id {
                    self.attach_container_id_or_insert_anchor(div_id, start_len, document);
                }
            }
            "span" => {
                let span_id = self.get_attr_value(attrs, "id");
                let start_len = document.blocks.len();
                self.extract_inline_content_or_recurse(node, document);
                if let Some(span_id) = span_id {
                    self.attach_container_id_or_insert_anchor(span_id, start_len, document);
                }
            }
            "p" => {
                self.handle_paragraph(attrs, node, document);
            }
            "img" => {
                self.handle_image(attrs, document);
            }
            "svg" => {
                self.handle_inline_svg(node, attrs, document);
            }
            "pre" => {
                self.handle_pre(attrs, node, document);
            }
            "math" => {
                self.handle_mathml(attrs, node, document);
            }
            "ul" | "ol" => {
                self.handle_list(tag_name, attrs, node, document);
            }
            "style" | "script" | "head" => {
                // Do nothing
            }
            "strong" | "b" | "em" | "i" | "code" | "a" | "br" | "del" | "s" | "strike" | "sub"
            | "sup" => {
                self.extract_inline_content_or_recurse(node, document);
            }
            "table" => {
                self.handle_table(attrs, node, document);
            }
            "dl" => {
                self.handle_definition_list(attrs, node, document);
            }
            "blockquote" => {
                self.handle_blockquote(attrs, node, document);
            }
            "hr" => {
                document.blocks.push(Node::new(Block::ThematicBreak, 0..0));
            }
            // Skip li, dt, dd at this level - they're handled within their containers
            "li" | "dt" | "dd" => {}
            _ => {
                self.extract_inline_content_or_recurse(node, document);
            }
        }
    }

    fn handle_heading(
        &mut self,
        tag_name: &str,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let level = match tag_name {
            "h1" => HeadingLevel::H1,
            "h2" => HeadingLevel::H2,
            "h3" => HeadingLevel::H3,
            "h4" => HeadingLevel::H4,
            "h5" => HeadingLevel::H5,
            "h6" => HeadingLevel::H6,
            _ => HeadingLevel::H1,
        };

        let id = self.get_attr_value(attrs, "id");
        let heading_nodes = self.collect_heading_nodes(level, node, id);

        for heading_node in heading_nodes {
            document.blocks.push(heading_node);
        }
    }

    fn handle_heading_with_id(
        &mut self,
        tag_name: &str,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
        provided_id: Option<String>,
    ) {
        let level = match tag_name {
            "h1" => HeadingLevel::H1,
            "h2" => HeadingLevel::H2,
            "h3" => HeadingLevel::H3,
            "h4" => HeadingLevel::H4,
            "h5" => HeadingLevel::H5,
            "h6" => HeadingLevel::H6,
            _ => HeadingLevel::H1,
        };

        let heading_nodes = self.collect_heading_nodes(level, node, provided_id);
        for heading_node in heading_nodes {
            document.blocks.push(heading_node);
        }
    }

    fn handle_paragraph(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let blocks = self.extract_formatted_content_as_blocks(node, false);

        let paragraph_id = self.get_attr_value(attrs, "id");

        for mut block_node in blocks {
            let should_add = match &block_node.block {
                Block::Paragraph { content } => !content.is_empty(),
                Block::CodeBlock { content, .. } => !content.trim().is_empty(),
                _ => true,
            };

            if should_add {
                if matches!(block_node.block, Block::Paragraph { .. }) {
                    block_node.id = paragraph_id.clone();
                }
                document.blocks.push(block_node);
            }
        }
    }

    fn handle_image(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        document: &mut Document,
    ) {
        if let Some(src) = self.get_attr_value(attrs, "src") {
            let alt_text = self.get_attr_value(attrs, "alt").unwrap_or_default();
            let title = self.get_attr_value(attrs, "title");

            let id = self.get_attr_value(attrs, "id");

            let image_inline = Inline::Image {
                alt_text,
                url: src,
                title,
            };

            let mut content = Text::default();
            content.push_inline(image_inline);
            let paragraph_block = Block::Paragraph { content };
            let paragraph_node = Node::new_with_id(paragraph_block, 0..0, id);
            document.blocks.push(paragraph_node);
        }
    }

    fn build_code_block_node(
        &self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
    ) -> Option<Node> {
        let mut content = String::new();
        Self::collect_text_from_node(node, &mut content);
        if content.trim().is_empty() {
            return None;
        }

        let id = self.get_attr_value(attrs, "id");
        let language = self.get_attr_value(attrs, "data-type");

        Some(Node::new_with_id(
            Block::CodeBlock { language, content },
            0..0,
            id,
        ))
    }

    fn handle_pre(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        // TODO: In the future, we should handle inline formatting like <sub> within <pre>
        if let Some(code_node) = self.build_code_block_node(attrs, node) {
            document.blocks.push(code_node);
        }
    }

    fn collect_text_from_node(node: &Rc<markup5ever_rcdom::Node>, output: &mut String) {
        match &node.data {
            NodeData::Text { contents } => {
                output.push_str(&contents.borrow());
            }
            NodeData::Element { name, .. } => {
                if name.local.as_ref().eq_ignore_ascii_case("br") {
                    output.push('\n');
                } else {
                    for child in node.children.borrow().iter() {
                        Self::collect_text_from_node(child, output);
                    }
                }
            }
            _ => {
                for child in node.children.borrow().iter() {
                    Self::collect_text_from_node(child, output);
                }
            }
        }
    }

    fn handle_mathml(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let mathml_html = self.serialize_node_to_html(node);

        let id = self.get_attr_value(attrs, "id");

        let content = match mathml_to_ascii(&mathml_html, true) {
            Ok(ascii_math) => {
                if ascii_math.contains('\n') {
                    let code_block = Block::CodeBlock {
                        language: Some("math".to_string()),
                        content: ascii_math,
                    };
                    Node::new_with_id(code_block, 0..0, id)
                } else {
                    let content = Text::from(ascii_math);
                    let paragraph_block = Block::Paragraph { content };
                    Node::new_with_id(paragraph_block, 0..0, id)
                }
            }
            Err(e) => {
                let paragraph_block = Block::CodeBlock {
                    language: Some(format!("failed to extract mathml: {e:?}")),
                    content: mathml_html,
                };
                Node::new_with_id(paragraph_block, 0..0, id)
            }
        };

        document.blocks.push(content);
    }

    fn handle_table(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        // First, analyze the table to determine if it's a layout table
        let analysis = self.analyze_table_structure(node);

        if analysis.is_layout_table() {
            // Extract content from layout table as paragraphs
            self.extract_layout_table_content(node, document);
            return;
        }

        // Original data table handling
        let mut header: Option<super::ast::TableRow> = None;
        let mut rows: Vec<super::ast::TableRow> = Vec::new();
        let mut max_columns = 0;
        let mut rowspan_tracker: Vec<(u32, Option<super::ast::TableCell>)> = Vec::new();

        for child in node.children.borrow().iter() {
            if let NodeData::Element { name, .. } = &child.data {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "thead" => {
                        for thead_child in child.children.borrow().iter() {
                            if let NodeData::Element { name, .. } = &thead_child.data
                                && name.local.as_ref() == "tr"
                            {
                                let row = self.extract_table_row_with_rowspan(
                                    thead_child,
                                    &mut rowspan_tracker,
                                );
                                max_columns = max_columns.max(row.cells.len());
                                if header.is_none() {
                                    header = Some(row);
                                } else {
                                    // Additional thead rows go into rows
                                    rows.push(row);
                                }
                            }
                        }
                    }
                    "tbody" => {
                        for tbody_child in child.children.borrow().iter() {
                            if let NodeData::Element { name, .. } = &tbody_child.data
                                && name.local.as_ref() == "tr"
                            {
                                let row = self.extract_table_row_with_rowspan(
                                    tbody_child,
                                    &mut rowspan_tracker,
                                );
                                max_columns = max_columns.max(row.cells.len());

                                // If no header yet and this is the first row with header cells,
                                // treat it as the header (html5ever auto-generates tbody)
                                if header.is_none()
                                    && rows.is_empty()
                                    && row.cells.iter().any(|c| c.is_header)
                                {
                                    header = Some(row);
                                } else {
                                    rows.push(row);
                                }
                            }
                        }
                    }
                    "tr" => {
                        let row = self.extract_table_row_with_rowspan(child, &mut rowspan_tracker);
                        max_columns = max_columns.max(row.cells.len());

                        // First row becomes header if we don't have one yet
                        if header.is_none() && rows.is_empty() {
                            header = Some(row);
                        } else {
                            rows.push(row);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Calculate max grid columns (accounting for colspan)
        let calc_grid_cols = |row: &super::ast::TableRow| -> usize {
            row.cells.iter().map(|c| c.colspan.max(1) as usize).sum()
        };

        let mut max_grid_cols = 0;
        if let Some(ref h) = header {
            max_grid_cols = max_grid_cols.max(calc_grid_cols(h));
        }
        for row in &rows {
            max_grid_cols = max_grid_cols.max(calc_grid_cols(row));
        }

        let alignment = vec![super::ast::TableAlignment::None; max_grid_cols];

        // Pad rows to have matching grid columns (not cell count)
        let pad_to_grid_cols = |row: &mut super::ast::TableRow, target_grid_cols: usize| {
            let current_grid_cols: usize =
                row.cells.iter().map(|c| c.colspan.max(1) as usize).sum();
            if current_grid_cols < target_grid_cols {
                // Add empty cells for missing grid columns
                for _ in 0..(target_grid_cols - current_grid_cols) {
                    row.cells
                        .push(super::ast::TableCell::new(super::ast::Text::default()));
                }
            }
        };

        if let Some(ref mut header_row) = header {
            pad_to_grid_cols(header_row, max_grid_cols);
        }
        for row in &mut rows {
            pad_to_grid_cols(row, max_grid_cols);
        }

        if header.is_some() || !rows.is_empty() {
            let id = self.get_attr_value(attrs, "id");

            let table_block = Block::Table {
                header,
                rows,
                alignment,
            };
            let table_node = Node::new_with_id(table_block, 0..0, id);
            document.blocks.push(table_node);
        }
    }

    /// Analyze a table's structure to determine if it's a layout table
    fn analyze_table_structure(&self, node: &Rc<markup5ever_rcdom::Node>) -> LayoutTableAnalysis {
        let mut analysis = LayoutTableAnalysis::default();
        self.analyze_table_node(node, &mut analysis);
        analysis
    }

    fn analyze_table_node(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        analysis: &mut LayoutTableAnalysis,
    ) {
        for child in node.children.borrow().iter() {
            if let NodeData::Element { name, attrs, .. } = &child.data {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "tr" => {
                        let row_content_cells = self.analyze_table_row(child, analysis);
                        if row_content_cells > analysis.max_content_per_row {
                            analysis.max_content_per_row = row_content_cells;
                        }
                    }
                    "thead" | "tbody" | "tfoot" => {
                        self.analyze_table_node(child, analysis);
                    }
                    "td" | "th" => {
                        self.analyze_table_cell(child, attrs, analysis);
                    }
                    "table" => {
                        analysis.nested_table_count += 1;
                    }
                    _ => {
                        self.analyze_table_node(child, analysis);
                    }
                }
            }
        }
    }

    fn analyze_table_row(
        &self,
        row_node: &Rc<markup5ever_rcdom::Node>,
        analysis: &mut LayoutTableAnalysis,
    ) -> usize {
        let mut row_content_cells = 0;

        for child in row_node.children.borrow().iter() {
            if let NodeData::Element { name, attrs, .. } = &child.data {
                let tag_name = name.local.as_ref();
                if tag_name == "td" || tag_name == "th" {
                    let has_content = self.analyze_table_cell(child, attrs, analysis);
                    if has_content {
                        row_content_cells += 1;
                    }
                }
            }
        }

        row_content_cells
    }

    fn analyze_table_cell(
        &self,
        cell_node: &Rc<markup5ever_rcdom::Node>,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        analysis: &mut LayoutTableAnalysis,
    ) -> bool {
        analysis.total_cells += 1;

        // Check for rowspan/colspan indicating complex layout
        let rowspan = self
            .get_attr_value(attrs, "rowspan")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1);
        let colspan = self
            .get_attr_value(attrs, "colspan")
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(1);

        if rowspan > 2 || colspan > 2 {
            analysis.has_complex_spanning = true;
        }

        // Analyze cell content
        let (has_text, has_spacer) = self.analyze_cell_content(cell_node);

        if has_spacer {
            analysis.spacer_images += 1;
        }

        if has_text {
            analysis.content_cells += 1;
            true
        } else {
            analysis.empty_cells += 1;
            false
        }
    }

    fn analyze_cell_content(&self, node: &Rc<markup5ever_rcdom::Node>) -> (bool, bool) {
        let mut has_text = false;
        let mut has_spacer = false;

        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { contents } => {
                    if !contents.borrow().trim().is_empty() {
                        has_text = true;
                    }
                }
                NodeData::Element { name, attrs, .. } => {
                    let tag_name = name.local.as_ref();
                    if tag_name == "img" {
                        if self.is_spacer_image(attrs) {
                            has_spacer = true;
                        } else {
                            // Non-spacer images count as content
                            has_text = true;
                        }
                    } else if tag_name == "table" {
                        // Nested tables are neutral for layout detection
                        // They don't count as spacers OR as content
                        // The actual content will be analyzed when processing those tables
                    } else {
                        let (child_text, child_spacer) = self.analyze_cell_content(child);
                        has_text = has_text || child_text;
                        has_spacer = has_spacer || child_spacer;
                    }
                }
                _ => {}
            }
        }

        (has_text, has_spacer)
    }

    fn is_spacer_image(&self, attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>) -> bool {
        let width = self
            .get_attr_value(attrs, "width")
            .and_then(|s| s.parse::<u32>().ok());
        let height = self
            .get_attr_value(attrs, "height")
            .and_then(|s| s.parse::<u32>().ok());

        // Spacer images are typically 1x1, 1x24, 24x1 or similar small dimensions
        match (width, height) {
            (Some(w), Some(h)) if w <= 2 || h <= 2 => true,
            (Some(w), None) if w <= 2 => true,
            (None, Some(h)) if h <= 2 => true,
            _ => false,
        }
    }

    /// Extract content from a layout table as paragraphs
    fn extract_layout_table_content(
        &mut self,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        self.extract_layout_content_recursive(node, document);
    }

    fn extract_layout_content_recursive(
        &mut self,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        for child in node.children.borrow().iter() {
            if let NodeData::Element { name, attrs, .. } = &child.data {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "td" | "th" => {
                        // Extract content from this cell
                        self.extract_cell_content_as_blocks(child, document);
                    }
                    "img" => {
                        // Skip spacer images
                        if !self.is_spacer_image(attrs)
                            && let Some(src) = self.get_attr_value(attrs, "src")
                        {
                            let alt_text = self.get_attr_value(attrs, "alt").unwrap_or_default();
                            let title = self.get_attr_value(attrs, "title");

                            let mut text = Text::default();
                            text.push_inline(Inline::Image {
                                alt_text,
                                url: src,
                                title,
                            });

                            let para = Block::Paragraph { content: text };
                            document.blocks.push(Node::new(para, 0..0));
                        }
                    }
                    "table" => {
                        // Recursively handle nested tables
                        self.handle_table(attrs, child, document);
                    }
                    _ => {
                        self.extract_layout_content_recursive(child, document);
                    }
                }
            }
        }
    }

    fn extract_cell_content_as_blocks(
        &mut self,
        cell_node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let mut current_text = Text::default();

        for child in cell_node.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, attrs, .. } => {
                    let tag_name = name.local.as_ref();
                    match tag_name {
                        "p" => {
                            // Flush current text first
                            if !current_text.is_empty() {
                                let para = Block::Paragraph {
                                    content: current_text,
                                };
                                document.blocks.push(Node::new(para, 0..0));
                                current_text = Text::default();
                            }
                            // Extract paragraph content
                            let para_blocks =
                                self.extract_formatted_content_as_blocks(child, false);
                            for block in para_blocks {
                                document.blocks.push(block);
                            }
                        }
                        "br" => {
                            // Line break - flush current text as paragraph
                            if !current_text.is_empty() {
                                let para = Block::Paragraph {
                                    content: current_text,
                                };
                                document.blocks.push(Node::new(para, 0..0));
                                current_text = Text::default();
                            }
                        }
                        "img" => {
                            // Skip spacer images
                            if !self.is_spacer_image(attrs)
                                && let Some(src) = self.get_attr_value(attrs, "src")
                            {
                                let alt_text =
                                    self.get_attr_value(attrs, "alt").unwrap_or_default();
                                let title = self.get_attr_value(attrs, "title");
                                current_text.push_inline(Inline::Image {
                                    alt_text,
                                    url: src,
                                    title,
                                });
                            }
                        }
                        "table" => {
                            // Flush current text first
                            if !current_text.is_empty() {
                                let para = Block::Paragraph {
                                    content: current_text,
                                };
                                document.blocks.push(Node::new(para, 0..0));
                                current_text = Text::default();
                            }
                            // Handle nested table
                            self.handle_table(attrs, child, document);
                        }
                        "font" | "span" | "div" | "strong" | "b" | "em" | "i" | "u" | "sup"
                        | "sub" => {
                            // Collect inline content
                            let context = ProcessingContext {
                                in_table: false,
                                current_style: None,
                                text_transform: None,
                            };
                            self.collect_as_text(child, &mut current_text, context);
                        }
                        _ => {
                            // Recurse for other elements
                            self.extract_cell_content_as_blocks(child, document);
                        }
                    }
                }
                NodeData::Text { contents } => {
                    let text_content = contents.borrow();
                    let trimmed = text_content.trim();
                    if !trimmed.is_empty() {
                        // Normalize whitespace
                        let normalized = text_content
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ");
                        if !normalized.is_empty() {
                            current_text.push_text(TextNode::new(normalized, None));
                        }
                    }
                }
                _ => {}
            }
        }

        // Flush any remaining text
        if !current_text.is_empty() {
            let para = Block::Paragraph {
                content: current_text,
            };
            document.blocks.push(Node::new(para, 0..0));
        }
    }

    //todo: this is ugly copy-paste from handle_table
    fn extract_table_as_block(&mut self, node: &Rc<markup5ever_rcdom::Node>) -> Option<Block> {
        let mut header: Option<super::ast::TableRow> = None;
        let mut rows: Vec<super::ast::TableRow> = Vec::new();
        let mut max_columns = 0;
        let mut rowspan_tracker: Vec<(u32, Option<super::ast::TableCell>)> = Vec::new();

        for child in node.children.borrow().iter() {
            if let NodeData::Element { name, .. } = &child.data {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "thead" => {
                        for thead_child in child.children.borrow().iter() {
                            if let NodeData::Element { name, .. } = &thead_child.data
                                && name.local.as_ref() == "tr"
                            {
                                let row = self.extract_table_row_with_rowspan(
                                    thead_child,
                                    &mut rowspan_tracker,
                                );
                                max_columns = max_columns.max(row.cells.len());
                                if header.is_none() {
                                    header = Some(row);
                                } else {
                                    // Additional thead rows go into rows
                                    rows.push(row);
                                }
                            }
                        }
                    }
                    "tbody" => {
                        for tbody_child in child.children.borrow().iter() {
                            if let NodeData::Element { name, .. } = &tbody_child.data
                                && name.local.as_ref() == "tr"
                            {
                                let row = self.extract_table_row_with_rowspan(
                                    tbody_child,
                                    &mut rowspan_tracker,
                                );
                                max_columns = max_columns.max(row.cells.len());

                                // If no header yet and this is the first row with header cells,
                                // treat it as the header (html5ever auto-generates tbody)
                                if header.is_none()
                                    && rows.is_empty()
                                    && row.cells.iter().any(|c| c.is_header)
                                {
                                    header = Some(row);
                                } else {
                                    rows.push(row);
                                }
                            }
                        }
                    }
                    "tr" => {
                        let row = self.extract_table_row_with_rowspan(child, &mut rowspan_tracker);
                        max_columns = max_columns.max(row.cells.len());

                        if header.is_none() && rows.is_empty() {
                            header = Some(row);
                        } else {
                            rows.push(row);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Calculate max grid columns (accounting for colspan)
        let calc_grid_cols = |row: &super::ast::TableRow| -> usize {
            row.cells.iter().map(|c| c.colspan.max(1) as usize).sum()
        };

        let mut max_grid_cols = 0;
        if let Some(ref h) = header {
            max_grid_cols = max_grid_cols.max(calc_grid_cols(h));
        }
        for row in &rows {
            max_grid_cols = max_grid_cols.max(calc_grid_cols(row));
        }

        let alignment = vec![super::ast::TableAlignment::None; max_grid_cols];

        // Pad rows to have matching grid columns (not cell count)
        let pad_to_grid_cols = |row: &mut super::ast::TableRow, target_grid_cols: usize| {
            let current_grid_cols: usize =
                row.cells.iter().map(|c| c.colspan.max(1) as usize).sum();
            if current_grid_cols < target_grid_cols {
                // Add empty cells for missing grid columns
                for _ in 0..(target_grid_cols - current_grid_cols) {
                    row.cells
                        .push(super::ast::TableCell::new(super::ast::Text::default()));
                }
            }
        };

        if let Some(ref mut header_row) = header {
            pad_to_grid_cols(header_row, max_grid_cols);
        }
        for row in &mut rows {
            pad_to_grid_cols(row, max_grid_cols);
        }

        if header.is_some() || !rows.is_empty() {
            Some(Block::Table {
                header,
                rows,
                alignment,
            })
        } else {
            None
        }
    }

    /// Rowspan tracker entry: (remaining_rows, placeholder_cell)
    /// When remaining_rows > 0, we insert an empty placeholder cell
    fn extract_table_row_with_rowspan(
        &mut self,
        tr_node: &Rc<markup5ever_rcdom::Node>,
        rowspan_tracker: &mut Vec<(u32, Option<super::ast::TableCell>)>,
    ) -> super::ast::TableRow {
        let mut cells = Vec::new();
        let mut column_index = 0;

        // Extract cells with their rowspan and colspan info
        let mut actual_cells = Vec::new();
        for child in tr_node.children.borrow().iter() {
            if let NodeData::Element { name, attrs, .. } = &child.data {
                let tag_name = name.local.as_ref();
                if tag_name == "th" || tag_name == "td" {
                    let rowspan = self
                        .get_attr_value(attrs, "rowspan")
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(1);
                    let colspan = self
                        .get_attr_value(attrs, "colspan")
                        .and_then(|s| s.parse::<u32>().ok())
                        .unwrap_or(1);

                    // Check if cell has complex content (nested tables, images, etc.)
                    let cell = if self.cell_has_complex_content(child) {
                        // Extract as rich content (Vec<Node>)
                        let nodes = self.extract_cell_as_blocks(child);
                        let mut cell =
                            super::ast::TableCell::new_rich_with_spans(nodes, rowspan, colspan);
                        cell.is_header = tag_name == "th";
                        cell
                    } else {
                        // Extract as simple text
                        let content = self.extract_formatted_content_with_context(child, true);
                        if tag_name == "th" {
                            super::ast::TableCell::new_header_with_spans(content, rowspan, colspan)
                        } else {
                            super::ast::TableCell::new_with_spans(content, rowspan, colspan)
                        }
                    };
                    actual_cells.push((cell, rowspan, colspan));
                }
            }
        }

        let mut actual_cell_index = 0;
        while actual_cell_index < actual_cells.len() || column_index < rowspan_tracker.len() {
            while rowspan_tracker.len() <= column_index {
                rowspan_tracker.push((0, None));
            }

            if rowspan_tracker[column_index].0 > 0 {
                // This column is occupied by a rowspan from a previous row
                cells.push(super::ast::TableCell::new(super::ast::Text::default()));
                rowspan_tracker[column_index].0 -= 1;
            } else if actual_cell_index < actual_cells.len() {
                let (cell, rowspan, colspan) = actual_cells[actual_cell_index].clone();
                cells.push(cell.clone());

                // Set up rowspan tracking for this column
                if rowspan > 1 {
                    rowspan_tracker[column_index] = (rowspan - 1, None);
                } else {
                    rowspan_tracker[column_index] = (0, None);
                }

                // Handle colspan - advance column_index and rowspan_tracker for spanned columns
                // but don't insert empty cells (let the table widget handle the visual spanning)
                for col_offset in 1..colspan {
                    let spanned_col = column_index + col_offset as usize;
                    while rowspan_tracker.len() <= spanned_col {
                        rowspan_tracker.push((0, None));
                    }
                    // If the original cell has rowspan, the spanned columns also span down
                    // These spanned columns should show empty (part of colspan, not repeated content)
                    if rowspan > 1 {
                        rowspan_tracker[spanned_col] = (rowspan - 1, None);
                    }
                    column_index += 1;
                }

                actual_cell_index += 1;
            } else {
                // No more actual cells, but we still need to clear remaining rowspans
                rowspan_tracker[column_index] = (0, None);
            }

            column_index += 1;
        }

        super::ast::TableRow::new(cells)
    }

    /// Check if a table cell contains complex content that requires rich rendering
    fn cell_has_complex_content(&self, cell_node: &Rc<markup5ever_rcdom::Node>) -> bool {
        for child in cell_node.children.borrow().iter() {
            if self.node_has_complex_content(child) {
                return true;
            }
        }
        false
    }

    fn node_has_complex_content(&self, node: &Rc<markup5ever_rcdom::Node>) -> bool {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                let tag_name = name.local.as_ref();
                match tag_name {
                    // These elements indicate complex content
                    "table" => true,
                    "img" => {
                        // Non-spacer images are complex
                        !self.is_spacer_image(attrs)
                    }
                    "ul" | "ol" | "dl" => true,
                    "pre" => true, // code is inline formatting, not complex
                    "blockquote" => true,
                    // Check children for other elements
                    _ => {
                        for child in node.children.borrow().iter() {
                            if self.node_has_complex_content(child) {
                                return true;
                            }
                        }
                        false
                    }
                }
            }
            _ => false,
        }
    }

    /// Extract table cell content as blocks (for rich content)
    fn extract_cell_as_blocks(&mut self, cell_node: &Rc<markup5ever_rcdom::Node>) -> Vec<Node> {
        let mut document = Document::new();

        for child in cell_node.children.borrow().iter() {
            self.process_node_into_document(child, &mut document);
        }

        document.blocks
    }

    /// Process a node and add it to a document (helper for cell extraction)
    fn process_node_into_document(
        &mut self,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "table" => {
                        self.handle_table(attrs, node, document);
                    }
                    "p" => {
                        let blocks = self.extract_formatted_content_as_blocks(node, false);
                        for block in blocks {
                            document.blocks.push(block);
                        }
                    }
                    "img" => {
                        if !self.is_spacer_image(attrs)
                            && let Some(src) = self.get_attr_value(attrs, "src")
                        {
                            let alt_text = self.get_attr_value(attrs, "alt").unwrap_or_default();
                            let title = self.get_attr_value(attrs, "title");

                            let mut text = Text::default();
                            text.push_inline(Inline::Image {
                                alt_text,
                                url: src,
                                title,
                            });

                            let para = Block::Paragraph { content: text };
                            document.blocks.push(Node::new(para, 0..0));
                        }
                    }
                    "ul" | "ol" => {
                        self.handle_list(tag_name, attrs, node, document);
                    }
                    "blockquote" => {
                        self.handle_blockquote(attrs, node, document);
                    }
                    "pre" => {
                        self.handle_pre(attrs, node, document);
                    }
                    "br" => {
                        // Skip line breaks in cell context
                    }
                    _ => {
                        // For other elements like font, span, div - recurse into children
                        for child in node.children.borrow().iter() {
                            self.process_node_into_document(child, document);
                        }
                    }
                }
            }
            NodeData::Text { contents } => {
                let text_content = contents.borrow();
                let trimmed = text_content.trim();
                if !trimmed.is_empty() {
                    let normalized = text_content
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ");
                    if !normalized.is_empty() {
                        let mut text = Text::default();
                        text.push_text(TextNode::new(normalized, None));
                        let para = Block::Paragraph { content: text };
                        document.blocks.push(Node::new(para, 0..0));
                    }
                }
            }
            _ => {}
        }
    }

    fn handle_list(
        &mut self,
        tag_name: &str,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let kind = self.get_list_kind(tag_name, attrs);

        let items = self.extract_list_items(node);

        if !items.is_empty() {
            let id = self.get_attr_value(attrs, "id");

            let list_block = Block::List { kind, items };
            let list_node = Node::new_with_id(list_block, 0..0, id);
            document.blocks.push(list_node);
        }
    }

    fn extract_list_items(
        &mut self,
        list_node: &Rc<markup5ever_rcdom::Node>,
    ) -> Vec<super::ast::ListItem> {
        let mut items = Vec::new();

        for child in list_node.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, .. } => {
                    if name.local.as_ref() == "li" {
                        let item = self.extract_list_item(child);
                        items.push(item);
                    }
                }
                NodeData::Text { contents } => {
                    // Skip whitespace-only text nodes between list items
                    if !contents.borrow().trim().is_empty() {
                        // If there's actual text content between list items (which shouldn't happen in valid HTML),
                        // it is possible to handle it here, but for now we'll just skip it
                    }
                }
                _ => {}
            }
        }

        items
    }

    /// Extracts block content from a container element (li, dd, etc.)
    fn extract_container_blocks(
        &mut self,
        container_node: &Rc<markup5ever_rcdom::Node>,
    ) -> Vec<Node> {
        let mut content = Vec::new();
        let mut current_text = Text::default();

        for child in container_node.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, attrs, .. } => {
                    let tag_name = name.local.as_ref();

                    match tag_name {
                        "ul" | "ol" => {
                            self.flush_text_as_paragraph(&mut current_text, &mut content);

                            let kind = self.get_list_kind(tag_name, attrs);
                            let nested_items = self.extract_list_items(child);
                            if !nested_items.is_empty() {
                                let nested_list = Block::List {
                                    kind,
                                    items: nested_items,
                                };
                                content.push(Node::new(nested_list, 0..0));
                            }
                        }
                        "p" => {
                            self.flush_text_as_paragraph(&mut current_text, &mut content);

                            let para_blocks =
                                self.extract_formatted_content_as_blocks(child, false);
                            content.extend(para_blocks);
                        }
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                            self.flush_text_as_paragraph(&mut current_text, &mut content);

                            let level = match tag_name {
                                "h1" => HeadingLevel::H1,
                                "h2" => HeadingLevel::H2,
                                "h3" => HeadingLevel::H3,
                                "h4" => HeadingLevel::H4,
                                "h5" => HeadingLevel::H5,
                                "h6" => HeadingLevel::H6,
                                _ => HeadingLevel::H1,
                            };
                            let heading_id = self.get_attr_value(attrs, "id");
                            let heading_nodes =
                                self.collect_heading_nodes(level, child, heading_id);
                            content.extend(heading_nodes);
                        }
                        "img" => {
                            if let Some(src) = self.get_attr_value(attrs, "src") {
                                let alt_text =
                                    self.get_attr_value(attrs, "alt").unwrap_or_default();
                                let title = self.get_attr_value(attrs, "title");

                                let image_inline = Inline::Image {
                                    alt_text,
                                    url: src,
                                    title,
                                };
                                current_text.push_inline(image_inline);
                            }
                        }
                        "pre" => {
                            self.flush_text_as_paragraph(&mut current_text, &mut content);
                            if let Some(code_node) = self.build_code_block_node(attrs, child) {
                                content.push(code_node);
                            }
                        }
                        "table" => {
                            self.flush_text_as_paragraph(&mut current_text, &mut content);

                            let table_block = self.extract_table_as_block(child);
                            if let Some(table) = table_block {
                                content.push(Node::new(table, 0..0));
                            }
                        }
                        "math" => {
                            let mathml_html = self.serialize_node_to_html(child);
                            match mathml_to_ascii(&mathml_html, true) {
                                Ok(ascii_math) => {
                                    if ascii_math.contains('\n') {
                                        self.flush_text_as_paragraph(
                                            &mut current_text,
                                            &mut content,
                                        );

                                        let code_block = Block::CodeBlock {
                                            language: Some("math".to_string()),
                                            content: ascii_math,
                                        };
                                        content.push(Node::new(code_block, 0..0));
                                    } else {
                                        current_text.push_text(TextNode::new(ascii_math, None));
                                    }
                                }
                                Err(e) => {
                                    let error_text = format!("Failed to parse math: {e:?}");
                                    current_text.push_text(TextNode::new(error_text, None));
                                }
                            }
                        }
                        _ => {
                            let context = ProcessingContext {
                                in_table: false,
                                current_style: None,
                                text_transform: None,
                            };
                            self.collect_as_text(child, &mut current_text, context);
                        }
                    }
                }
                NodeData::Text { .. } => {
                    let context = ProcessingContext {
                        in_table: false,
                        current_style: None,
                        text_transform: None,
                    };
                    self.collect_as_text(child, &mut current_text, context);
                }
                _ => {
                    for grandchild in child.children.borrow().iter() {
                        let context = ProcessingContext {
                            in_table: false,
                            current_style: None,
                            text_transform: None,
                        };
                        self.collect_as_text(grandchild, &mut current_text, context);
                    }
                }
            }
        }

        self.flush_text_as_paragraph(&mut current_text, &mut content);
        self.merge_anchor_only_paragraphs(&mut content);

        content
    }

    /// Helper method to flush current text as a paragraph if it has content
    fn flush_text_as_paragraph(&mut self, current_text: &mut Text, content: &mut Vec<Node>) {
        if !current_text.is_empty() {
            self.trim_text_trailing_whitespace(current_text);

            let has_content = current_text.clone().into_iter().any(|item| match item {
                TextOrInline::Text(node) => !node.content.trim().is_empty(),
                TextOrInline::Inline(_) => true,
            });

            if has_content {
                let paragraph = Block::Paragraph {
                    content: current_text.clone(),
                };
                content.push(Node::new(paragraph, 0..0));
            }
            *current_text = Text::default();
        }
    }

    fn merge_anchor_only_paragraphs(&self, content: &mut Vec<Node>) {
        let mut index = 0;
        while index < content.len() {
            let anchors = {
                if let Block::Paragraph {
                    content: paragraph_text,
                } = &content[index].block
                {
                    Self::extract_anchor_inlines(paragraph_text)
                } else {
                    None
                }
            };

            if let Some(anchors) = anchors {
                if anchors.is_empty() {
                    content.remove(index);
                    continue;
                }

                let mut target_idx = None;
                if index + 1 < content.len()
                    && matches!(content[index + 1].block, Block::Paragraph { .. })
                {
                    target_idx = Some(index + 1);
                }

                if target_idx.is_none()
                    && index > 0
                    && matches!(content[index - 1].block, Block::Paragraph { .. })
                {
                    target_idx = Some(index - 1);
                }

                if let Some(target) = target_idx {
                    if target > index {
                        if let Block::Paragraph {
                            content: ref mut target_text,
                        } = content[target].block
                        {
                            for anchor in anchors.iter().rev() {
                                target_text.insert_front(TextOrInline::Inline(anchor.clone()));
                            }
                        }
                        content.remove(index);
                        continue;
                    } else if let Block::Paragraph {
                        content: ref mut target_text,
                    } = content[target].block
                    {
                        for anchor in anchors {
                            target_text.push_inline(anchor);
                        }
                        content.remove(index);
                        index = index.saturating_sub(1);
                        continue;
                    }
                }

                index += 1;
            } else {
                index += 1;
            }
        }
    }

    fn extract_anchor_inlines(text: &Text) -> Option<Vec<Inline>> {
        let mut anchors = Vec::new();
        let mut has_non_anchor = false;

        for item in text.iter() {
            match item {
                TextOrInline::Inline(Inline::Anchor { id }) => {
                    anchors.push(Inline::Anchor { id: id.clone() });
                }
                TextOrInline::Inline(_) => {
                    has_non_anchor = true;
                    break;
                }
                TextOrInline::Text(node) => {
                    if !node.content.trim().is_empty() {
                        has_non_anchor = true;
                        break;
                    }
                }
            }
        }

        if !has_non_anchor && !anchors.is_empty() {
            Some(anchors)
        } else {
            None
        }
    }

    fn get_list_kind(
        &self,
        tag_name: &str,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
    ) -> super::ast::ListKind {
        if tag_name == "ol" {
            let start = self
                .get_attr_value(attrs, "start")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(1);
            super::ast::ListKind::Ordered { start }
        } else {
            super::ast::ListKind::Unordered
        }
    }

    fn extract_list_item(&mut self, li_node: &Rc<markup5ever_rcdom::Node>) -> super::ast::ListItem {
        let content = self.extract_container_blocks(li_node);

        super::ast::ListItem::new(content)
    }

    fn extract_definition_content(&mut self, dd_node: &Rc<markup5ever_rcdom::Node>) -> Vec<Node> {
        self.extract_container_blocks(dd_node)
    }

    fn handle_definition_list(
        &mut self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let mut definition_items = Vec::new();
        let mut current_term: Option<Text> = None;
        let mut current_definitions: Vec<Vec<Node>> = Vec::new();

        for child in node.children.borrow().iter() {
            if let NodeData::Element { name, .. } = &child.data {
                let tag_name = name.local.as_ref();
                match tag_name {
                    "dt" => {
                        if let Some(term) = current_term.take()
                            && !current_definitions.is_empty()
                        {
                            definition_items
                                .push(DefinitionListItem::new(term, current_definitions));
                            current_definitions = Vec::new();
                        }

                        let term_content = self.extract_formatted_content(child);
                        if !term_content.is_empty() {
                            current_term = Some(term_content);
                        }
                    }
                    "dd" => {
                        let definition_blocks = self.extract_definition_content(child);
                        if !definition_blocks.is_empty() {
                            current_definitions.push(definition_blocks);
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(term) = current_term
            && !current_definitions.is_empty()
        {
            definition_items.push(DefinitionListItem::new(term, current_definitions));
        }

        if !definition_items.is_empty() {
            let id = self.get_attr_value(attrs, "id");

            let definition_list_block = Block::DefinitionList {
                items: definition_items,
            };
            let definition_list_node = Node::new_with_id(definition_list_block, 0..0, id);
            document.blocks.push(definition_list_node);
        }
    }

    fn handle_blockquote(
        &mut self,
        _attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let content = self.extract_container_blocks(node);

        if !content.is_empty() {
            let quote_block = Block::Quote { content };
            document.blocks.push(Node::new(quote_block, 0..0));
        }
    }

    fn handle_epub_block(
        &mut self,
        element_name: &str,
        epub_type: String,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        let mut content = Vec::new();

        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, attrs, .. } => {
                    let tag_name = name.local.as_ref();
                    match tag_name {
                        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                            let level = match tag_name {
                                "h1" => HeadingLevel::H1,
                                "h2" => HeadingLevel::H2,
                                "h3" => HeadingLevel::H3,
                                "h4" => HeadingLevel::H4,
                                "h5" => HeadingLevel::H5,
                                "h6" => HeadingLevel::H6,
                                _ => HeadingLevel::H1,
                            };

                            let heading_id = self.get_attr_value(attrs, "id");
                            let heading_nodes =
                                self.collect_heading_nodes(level, child, heading_id);
                            content.extend(heading_nodes);
                        }
                        "p" => {
                            let para_content = self.extract_formatted_content(child);
                            if !para_content.is_empty() {
                                let paragraph_block = Block::Paragraph {
                                    content: para_content,
                                };
                                content.push(Node::new(paragraph_block, 0..0));
                            }
                        }
                        "ul" | "ol" => {
                            let kind = self.get_list_kind(tag_name, attrs);

                            let items = self.extract_list_items(child);
                            if !items.is_empty() {
                                let list_block = Block::List { kind, items };
                                content.push(Node::new(list_block, 0..0));
                            }
                        }
                        "div" | "section" | "article" | "main" => {
                            // For wrapper elements like div, recursively process their children
                            let mut temp_doc = Document::new();
                            for grandchild in child.children.borrow().iter() {
                                let before_len = temp_doc.blocks.len();
                                self.visit_node(grandchild, &mut temp_doc);
                                if temp_doc.blocks.len() == before_len {
                                    self.ensure_inline_placeholder(grandchild, &mut temp_doc);
                                }
                            }
                            self.ensure_placeholder_block(child, &mut temp_doc);
                            for block in temp_doc.blocks.iter_mut() {
                                if let Block::Paragraph { content } = &mut block.block {
                                    Self::clear_code_style_if_uniform_code(content);
                                }
                            }
                            content.extend(temp_doc.blocks);
                        }
                        "pre" => {
                            if let Some(code_node) = self.build_code_block_node(attrs, child) {
                                content.push(code_node);
                            }
                        }
                        _ => {
                            let mut temp_doc = Document::new();
                            for grandchild in child.children.borrow().iter() {
                                let before_len = temp_doc.blocks.len();
                                self.visit_node(grandchild, &mut temp_doc);
                                if temp_doc.blocks.len() == before_len {
                                    self.ensure_inline_placeholder(grandchild, &mut temp_doc);
                                }
                            }
                            self.ensure_placeholder_block(child, &mut temp_doc);
                            for block in temp_doc.blocks.iter_mut() {
                                if let Block::Paragraph { content } = &mut block.block {
                                    Self::clear_code_style_if_uniform_code(content);
                                }
                            }
                            content.extend(temp_doc.blocks);
                        }
                    }
                }
                _ => {
                    let mut blocks = self.extract_formatted_content_as_blocks(child, false);
                    for block in blocks.iter_mut() {
                        if let Block::Paragraph { content } = &mut block.block {
                            Self::clear_code_style_if_uniform_code(content);
                        }
                    }
                    content.extend(blocks);
                }
            }
        }

        let id = self.get_attr_value(attrs, "id");

        let epub_block = Block::EpubBlock {
            epub_type,
            element_name: element_name.to_string(),
            content,
        };

        let epub_node = Node::new_with_id(epub_block, 0..0, id);
        document.blocks.push(epub_node);
    }

    fn extract_formatted_content(&self, node: &Rc<markup5ever_rcdom::Node>) -> Text {
        let mode = ContentCollectionMode::FlatText;
        let context = ProcessingContext {
            in_table: false,
            current_style: None,
            text_transform: None,
        };
        self.collect_content(node, mode, context).into_text()
    }

    fn extract_formatted_content_with_context(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        in_table: bool,
    ) -> Text {
        let mode = ContentCollectionMode::FlatText;
        let context = ProcessingContext {
            in_table,
            current_style: None,
            text_transform: None,
        };
        self.collect_content(node, mode, context).into_text()
    }

    fn extract_formatted_content_as_blocks(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        in_table: bool,
    ) -> Vec<Node> {
        let mode = ContentCollectionMode::StructuredBlocks;
        let context = ProcessingContext {
            in_table,
            current_style: None,
            text_transform: None,
        };
        self.collect_content(node, mode, context).into_blocks()
    }

    /// Collect content as text
    fn collect_as_text(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        text: &mut Text,
        context: ProcessingContext,
    ) {
        match &node.data {
            NodeData::Text { contents } => {
                let content = contents.borrow().to_string();
                if let Some(normalized) =
                    self.normalize_text_content(&content, text, context.current_style.clone())
                {
                    let transformed_text =
                        match context.text_transform {
                            Some(TextTransform::Subscript) => {
                                MathMLParser::try_unicode_subscript(&normalized, true)
                                    .unwrap_or_else(|| {
                                        if normalized.len() == 1 {
                                            format!("_{normalized}")
                                        } else {
                                            format!("_{{{normalized}}}")
                                        }
                                    })
                            }
                            Some(TextTransform::Superscript) => {
                                MathMLParser::try_unicode_superscript(&normalized, true)
                                    .unwrap_or_else(|| {
                                        if normalized.len() == 1 {
                                            format!("^{normalized}")
                                        } else {
                                            format!("^{{{normalized}}}")
                                        }
                                    })
                            }
                            None => normalized,
                        };
                    let text_node = TextNode::new(transformed_text, context.current_style.clone());
                    text.push_text(text_node);
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag_name = name.local.as_ref();
                self.handle_element_for_text(node, tag_name, attrs, text, context);
            }
            _ => {
                for child in node.children.borrow().iter() {
                    self.collect_as_text(child, text, context.clone());
                }
            }
        }
    }

    /// Collect content as blocks
    fn collect_as_blocks(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        blocks: &mut Vec<Node>,
        current_text: &mut Text,
        context: ProcessingContext,
    ) {
        match &node.data {
            NodeData::Text { contents } => {
                let content = contents.borrow().to_string();
                if let Some(normalized) = self.normalize_text_content(
                    &content,
                    current_text,
                    context.current_style.clone(),
                ) {
                    let transformed_text =
                        match context.text_transform {
                            Some(TextTransform::Subscript) => {
                                MathMLParser::try_unicode_subscript(&normalized, true)
                                    .unwrap_or_else(|| {
                                        if normalized.len() == 1 {
                                            format!("_{normalized}")
                                        } else {
                                            format!("_{{{normalized}}}")
                                        }
                                    })
                            }
                            Some(TextTransform::Superscript) => {
                                MathMLParser::try_unicode_superscript(&normalized, true)
                                    .unwrap_or_else(|| {
                                        if normalized.len() == 1 {
                                            format!("^{normalized}")
                                        } else {
                                            format!("^{{{normalized}}}")
                                        }
                                    })
                            }
                            None => normalized,
                        };
                    let text_node = TextNode::new(transformed_text, context.current_style.clone());
                    current_text.push_text(text_node);
                }
            }
            NodeData::Element { name, attrs, .. } => {
                let tag_name = name.local.as_ref();
                self.handle_element_for_blocks(
                    node,
                    tag_name,
                    attrs,
                    blocks,
                    current_text,
                    context,
                );
            }
            _ => {
                for child in node.children.borrow().iter() {
                    self.collect_as_blocks(child, blocks, current_text, context.clone());
                }
            }
        }
    }

    fn handle_element_for_text(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        tag_name: &str,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        text: &mut Text,
        context: ProcessingContext,
    ) {
        let new_context = self.get_element_context(tag_name, context.clone());

        match tag_name {
            "a" => {
                if let Some(id) = self.get_attr_value(attrs, "id") {
                    text.push_inline(Inline::Anchor { id });
                }

                if let Some(link) = self.handle_link_element(node, attrs, context) {
                    text.push_inline(link);
                } else {
                    for child in node.children.borrow().iter() {
                        self.collect_as_text(child, text, new_context.clone());
                    }
                }
            }
            "math" => {
                let mode = ContentCollectionMode::FlatText;
                match self.handle_math_element(node, &mode) {
                    MathContent::Inline(math_text) | MathContent::Block(math_text) => {
                        text.push_text(TextNode::new(math_text, None));
                    }
                    MathContent::Error(error_text) => {
                        text.push_text(TextNode::new(error_text, None));
                    }
                }
            }
            "br" => {
                if context.in_table {
                    text.push_text(TextNode::new("<br/>".to_string(), None));
                } else {
                    text.push_inline(Inline::LineBreak);
                }
            }
            "sub" => {
                let sub_context = ProcessingContext {
                    in_table: context.in_table,
                    current_style: context.current_style,
                    text_transform: Some(TextTransform::Subscript),
                };
                for child in node.children.borrow().iter() {
                    self.collect_as_text(child, text, sub_context.clone());
                }
            }
            "sup" => {
                let sup_context = ProcessingContext {
                    in_table: context.in_table,
                    current_style: context.current_style,
                    text_transform: Some(TextTransform::Superscript),
                };
                for child in node.children.borrow().iter() {
                    self.collect_as_text(child, text, sup_context.clone());
                }
            }
            "img" => {
                if let Some(src) = self.get_attr_value(attrs, "src") {
                    let alt_text = self.get_attr_value(attrs, "alt").unwrap_or_default();
                    let title = self.get_attr_value(attrs, "title");

                    let image_inline = Inline::Image {
                        alt_text,
                        url: src,
                        title,
                    };
                    text.push_inline(image_inline);
                }
            }
            "svg" => {
                if let Some(src) = self.inline_svg_data_uri(node) {
                    let alt_text = self
                        .get_attr_value(attrs, "aria-label")
                        .or_else(|| self.get_attr_value(attrs, "title"))
                        .unwrap_or_default();
                    let image_inline = Inline::Image {
                        alt_text,
                        url: src,
                        title: None,
                    };
                    text.push_inline(image_inline);
                }
            }
            _ => {
                if let Some(id) = self.get_attr_value(attrs, "id") {
                    text.push_inline(Inline::Anchor { id });
                }

                for child in node.children.borrow().iter() {
                    self.collect_as_text(child, text, new_context.clone());
                }
            }
        }
    }

    /// Handle element processing for block collection
    fn handle_element_for_blocks(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        tag_name: &str,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        blocks: &mut Vec<Node>,
        current_text: &mut Text,
        context: ProcessingContext,
    ) {
        let new_context = self.get_element_context(tag_name, context.clone());

        match tag_name {
            "a" => {
                if let Some(id) = self.get_attr_value(attrs, "id") {
                    current_text.push_inline(Inline::Anchor { id });
                }

                if let Some(link) = self.handle_link_element(node, attrs, context) {
                    current_text.push_inline(link);
                } else {
                    for child in node.children.borrow().iter() {
                        self.collect_as_blocks(child, blocks, current_text, new_context.clone());
                    }
                }
            }
            "math" => {
                let mode = ContentCollectionMode::StructuredBlocks;
                match self.handle_math_element(node, &mode) {
                    MathContent::Block(math_text) => {
                        if !current_text.is_empty() {
                            blocks.push(Node::new(
                                Block::Paragraph {
                                    content: current_text.clone(),
                                },
                                0..0,
                            ));
                            *current_text = Text::default();
                        }
                        blocks.push(Node::new(
                            Block::CodeBlock {
                                language: Some("math".to_string()),
                                content: math_text,
                            },
                            0..0,
                        ));
                    }
                    MathContent::Inline(math_text) => {
                        current_text.push_text(TextNode::new(math_text, None));
                    }
                    MathContent::Error(error_text) => {
                        current_text.push_text(TextNode::new(error_text, None));
                    }
                }
            }
            "br" => {
                if context.in_table {
                    current_text.push_text(TextNode::new("<br/>".to_string(), None));
                } else {
                    current_text.push_inline(Inline::LineBreak);
                }
            }
            "sub" => {
                let sub_context = ProcessingContext {
                    in_table: context.in_table,
                    current_style: context.current_style,
                    text_transform: Some(TextTransform::Subscript),
                };
                for child in node.children.borrow().iter() {
                    self.collect_as_blocks(child, blocks, current_text, sub_context.clone());
                }
            }
            "sup" => {
                let sup_context = ProcessingContext {
                    in_table: context.in_table,
                    current_style: context.current_style,
                    text_transform: Some(TextTransform::Superscript),
                };
                for child in node.children.borrow().iter() {
                    self.collect_as_blocks(child, blocks, current_text, sup_context.clone());
                }
            }
            "img" => {
                if let Some(src) = self.get_attr_value(attrs, "src") {
                    let alt_text = self.get_attr_value(attrs, "alt").unwrap_or_default();
                    let title = self.get_attr_value(attrs, "title");

                    let image_inline = Inline::Image {
                        alt_text,
                        url: src,
                        title,
                    };
                    current_text.push_inline(image_inline);
                }
            }
            "svg" => {
                if let Some(src) = self.inline_svg_data_uri(node) {
                    let alt_text = self
                        .get_attr_value(attrs, "aria-label")
                        .or_else(|| self.get_attr_value(attrs, "title"))
                        .unwrap_or_default();
                    let image_inline = Inline::Image {
                        alt_text,
                        url: src,
                        title: None,
                    };
                    current_text.push_inline(image_inline);
                }
            }
            "pre" => {
                if !current_text.is_empty() {
                    blocks.push(Node::new(
                        Block::Paragraph {
                            content: current_text.clone(),
                        },
                        0..0,
                    ));
                    *current_text = Text::default();
                }

                if let Some(code_node) = self.build_code_block_node(attrs, node) {
                    blocks.push(code_node);
                }
            }
            _ => {
                if let Some(id) = self.get_attr_value(attrs, "id") {
                    current_text.push_inline(Inline::Anchor { id });
                }

                for child in node.children.borrow().iter() {
                    self.collect_as_blocks(child, blocks, current_text, new_context.clone());
                }
            }
        }
    }

    fn collect_heading_nodes(
        &self,
        level: HeadingLevel,
        node: &Rc<markup5ever_rcdom::Node>,
        id: Option<String>,
    ) -> Vec<Node> {
        let mut heading_text = Text::default();
        let mut trailing_text = Text::default();
        let mut result = Vec::new();
        let mut heading_emitted = false;
        let mut encountered_block = false;

        let base_context = ProcessingContext {
            in_table: false,
            current_style: None,
            text_transform: None,
        };

        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Text { .. } => {
                    if encountered_block {
                        self.collect_as_text(child, &mut trailing_text, base_context.clone());
                    } else {
                        self.collect_as_text(child, &mut heading_text, base_context.clone());
                    }
                }
                NodeData::Element { name, attrs, .. } => {
                    let tag = name.local.as_ref();
                    if tag.eq_ignore_ascii_case("pre") {
                        if !heading_emitted && !heading_text.is_empty() {
                            result.push(Node::new_with_id(
                                Block::Heading {
                                    level,
                                    content: heading_text.clone(),
                                },
                                0..0,
                                id.clone(),
                            ));
                            heading_emitted = true;
                            heading_text = Text::default();
                        }

                        encountered_block = true;
                        if let Some(code_node) = self.build_code_block_node(attrs, child) {
                            result.push(code_node);
                        }
                    } else if Self::is_heading_block_element(tag) {
                        if !heading_emitted && !heading_text.is_empty() {
                            result.push(Node::new_with_id(
                                Block::Heading {
                                    level,
                                    content: heading_text.clone(),
                                },
                                0..0,
                                id.clone(),
                            ));
                            heading_emitted = true;
                            heading_text = Text::default();
                        }

                        encountered_block = true;
                        let mut sub_blocks = self.extract_formatted_content_as_blocks(child, false);
                        result.append(&mut sub_blocks);
                    } else if encountered_block {
                        self.collect_as_text(child, &mut trailing_text, base_context.clone());
                    } else {
                        self.collect_as_text(child, &mut heading_text, base_context.clone());
                    }
                }
                _ => {}
            }
        }

        if !heading_emitted && !heading_text.is_empty() {
            result.insert(
                0,
                Node::new_with_id(
                    Block::Heading {
                        level,
                        content: heading_text.clone(),
                    },
                    0..0,
                    id.clone(),
                ),
            );
            heading_emitted = true;
            heading_text = Text::default();
        }

        if encountered_block && !trailing_text.is_empty() {
            Self::clear_code_style(&mut trailing_text);
            result.push(Node::new(
                Block::Paragraph {
                    content: trailing_text,
                },
                0..0,
            ));
        } else if !heading_emitted && !heading_text.is_empty() {
            // No block elements encountered; treat entire content as heading.
            result.push(Node::new_with_id(
                Block::Heading {
                    level,
                    content: heading_text,
                },
                0..0,
                id.clone(),
            ));
            heading_emitted = true;
        }

        if !heading_emitted
            && let Some(id_value) = id
            && let Some(first) = result.first_mut()
            && first.id.is_none()
        {
            first.id = Some(id_value);
        }

        result
    }

    fn ensure_placeholder_block(&self, node: &Rc<markup5ever_rcdom::Node>, doc: &mut Document) {
        if !doc.blocks.is_empty() {
            return;
        }

        let mut inline_text = self.extract_formatted_content(node);
        if inline_text.is_empty() {
            return;
        }

        Self::clear_code_style(&mut inline_text);
        let paragraph_block = Block::Paragraph {
            content: inline_text,
        };
        doc.blocks.push(Node::new(paragraph_block, 0..0));
    }

    fn ensure_inline_placeholder(&self, node: &Rc<markup5ever_rcdom::Node>, doc: &mut Document) {
        let mut inline_text = self.extract_formatted_content(node);
        if inline_text.is_empty() {
            return;
        }
        Self::clear_code_style(&mut inline_text);
        doc.blocks.push(Node::new(
            Block::Paragraph {
                content: inline_text,
            },
            0..0,
        ));
    }

    fn has_only_inline_content(&self, node: &Rc<markup5ever_rcdom::Node>) -> bool {
        let mut has_content = false;
        for child in node.children.borrow().iter() {
            match &child.data {
                NodeData::Element { name, .. } => {
                    let tag = name.local.as_ref();
                    if matches!(
                        tag,
                        "div"
                            | "main"
                            | "section"
                            | "article"
                            | "p"
                            | "ul"
                            | "ol"
                            | "table"
                            | "blockquote"
                            | "dl"
                            | "hr"
                            | "aside"
                            | "figure"
                            | "pre"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                            | "header"
                            | "footer"
                            | "nav"
                    ) {
                        return false;
                    }
                    has_content = true;
                }
                NodeData::Text { contents } => {
                    if !contents.borrow().trim().is_empty() {
                        has_content = true;
                    }
                }
                _ => {}
            }
        }
        has_content
    }

    fn extract_inline_content_or_recurse(
        &mut self,
        node: &Rc<markup5ever_rcdom::Node>,
        document: &mut Document,
    ) {
        if self.has_only_inline_content(node) {
            let blocks = self.extract_formatted_content_as_blocks(node, false);
            for block_node in blocks {
                let should_add = match &block_node.block {
                    Block::Paragraph { content } => !content.is_empty(),
                    Block::CodeBlock { content, .. } => !content.trim().is_empty(),
                    _ => true,
                };
                if should_add {
                    document.blocks.push(block_node);
                }
            }
        } else {
            for child in node.children.borrow().iter() {
                self.visit_node(child, document);
            }
        }
    }

    fn is_heading_block_element(tag: &str) -> bool {
        matches!(
            tag,
            "div"
                | "main"
                | "section"
                | "article"
                | "p"
                | "ul"
                | "ol"
                | "table"
                | "blockquote"
                | "dl"
                | "hr"
                | "aside"
                | "figure"
                | "pre"
        )
    }

    fn clear_code_style(text: &mut Text) {
        for item in text.iter_mut() {
            if let TextOrInline::Text(node) = item
                && matches!(node.style, Some(Style::Code))
            {
                node.style = None;
            }
        }
    }

    fn clear_code_style_if_uniform_code(text: &mut Text) {
        let mut saw_non_whitespace = false;
        for item in text.iter() {
            match item {
                TextOrInline::Text(node) => {
                    if node.content.trim().is_empty() {
                        continue;
                    }
                    saw_non_whitespace = true;
                    if !matches!(node.style, Some(Style::Code)) {
                        return;
                    }
                }
                _ => return,
            }
        }

        if saw_non_whitespace {
            Self::clear_code_style(text);
        }
    }

    fn get_element_context(
        &self,
        tag_name: &str,
        mut context: ProcessingContext,
    ) -> ProcessingContext {
        context.current_style = match tag_name {
            "strong" | "b" => Some(Style::Strong),
            "em" | "i" => Some(Style::Emphasis),
            "code" => Some(Style::Code),
            "del" | "s" | "strike" => Some(Style::Strikethrough),
            _ => context.current_style,
        };
        context
    }

    fn get_epub_type_attr(
        &self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
    ) -> Option<String> {
        let epub_type = attrs
            .borrow()
            .iter()
            .find(|attr| attr.name.local.as_ref() == "epub:type")
            .map(|attr| attr.value.to_string())?;

        let has_rendered_type = epub_type.split_whitespace().any(|token| match token {
            "footnote" | "endnote" | "note" | "sidebar" | "pullquote" | "tip" | "warning"
            | "caution" | "important" | "example" | "definition" | "glossary" | "bibliography"
            | "appendix" | "preface" | "foreword" | "introduction" | "conclusion" | "epigraph"
            | "dedication" => true,

            "chapter" | "part" | "section" | "subsection" | "division" | "titlepage" | "toc"
            | "bodymatter" | "frontmatter" | "backmatter" | "cover" | "acknowledgments"
            | "copyright-page" => false,

            _ => true,
        });

        if has_rendered_type {
            Some(epub_type)
        } else {
            None
        }
    }

    fn get_attr_value(
        &self,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        name: &str,
    ) -> Option<String> {
        attrs
            .borrow()
            .iter()
            .find(|attr| attr.name.local.as_ref() == name)
            .map(|attr| attr.value.to_string())
    }

    fn handle_inline_svg(
        &self,
        node: &Rc<markup5ever_rcdom::Node>,
        attrs: &std::cell::RefCell<Vec<html5ever::Attribute>>,
        document: &mut Document,
    ) {
        if let Some(src) = self.inline_svg_data_uri(node) {
            let alt_text = self
                .get_attr_value(attrs, "aria-label")
                .or_else(|| self.get_attr_value(attrs, "title"))
                .unwrap_or_default();

            let image_inline = Inline::Image {
                alt_text,
                url: src,
                title: None,
            };

            let mut content = Text::default();
            content.push_inline(image_inline);
            let paragraph_block = Block::Paragraph { content };
            let paragraph_node = Node::new(paragraph_block, 0..0);
            document.blocks.push(paragraph_node);
        }
    }

    fn inline_svg_data_uri(&self, node: &Rc<markup5ever_rcdom::Node>) -> Option<String> {
        let mut svg_xml = self.serialize_node_to_html(node);
        if svg_xml.trim().is_empty() {
            return None;
        }

        if let Some(start_idx) = svg_xml.find("<svg")
            && let Some(tag_end) = svg_xml[start_idx..].find('>')
        {
            let tag_end_idx = start_idx + tag_end;
            let start_tag = &svg_xml[start_idx..tag_end_idx];
            let mut insert = String::new();
            if !start_tag.contains("xmlns=") {
                insert.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
            }
            if start_tag.contains("xlink:") && !start_tag.contains("xmlns:xlink=") {
                insert.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
            }
            if !insert.is_empty() {
                svg_xml.insert_str(tag_end_idx, &insert);
            }
        }

        let encoded = base64_simd::STANDARD.encode_to_string(svg_xml.as_bytes());
        Some(format!("data:image/svg+xml;base64,{encoded}"))
    }

    fn serialize_node_to_html(&self, node: &Rc<markup5ever_rcdom::Node>) -> String {
        fn serialize_node_recursive(node: &Rc<markup5ever_rcdom::Node>, html: &mut String) {
            match node.data {
                NodeData::Element {
                    ref name,
                    ref attrs,
                    ..
                } => {
                    html.push('<');
                    html.push_str(&name.local);

                    for attr in attrs.borrow().iter() {
                        html.push(' ');
                        html.push_str(&attr.name.local);
                        html.push_str("=\"");
                        html.push_str(&attr.value);
                        html.push('"');
                    }
                    html.push('>');

                    for child in node.children.borrow().iter() {
                        serialize_node_recursive(child, html);
                    }

                    html.push_str("</");
                    html.push_str(&name.local);
                    html.push('>');
                }
                NodeData::Text { ref contents } => {
                    html.push_str(&contents.borrow());
                }
                _ => {
                    for child in node.children.borrow().iter() {
                        serialize_node_recursive(child, html);
                    }
                }
            }
        }
        let mut html = String::new();
        serialize_node_recursive(node, &mut html);
        html
    }

    fn add_code_spacing(&self, content: &str) -> String {
        content.to_string()
    }

    fn trim_text_trailing_whitespace(&self, text: &mut Text) {
        let items: Vec<TextOrInline> = text.clone().into_iter().collect();
        if items.is_empty() {
            return;
        }

        let mut new_items = items.clone();
        if let Some(TextOrInline::Text(node)) = new_items.last_mut() {
            node.content = node.content.trim_end().to_string();
        }

        *text = Text::default();
        for item in new_items {
            text.push(item);
        }
    }
}

impl Default for HtmlToMarkdownConverter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    #[test]
    fn parses_heading_paragraph_and_unicode() {
        let doc = HtmlToMarkdownConverter::new().convert("<h1>Capítulo</h1><p>Olá mundo</p>");
        assert_eq!(doc.blocks.len(), 2);
        assert!(matches!(doc.blocks[0].block, Block::Heading { .. }));
        assert!(matches!(doc.blocks[1].block, Block::Paragraph { .. }));
    }

    #[test]
    fn empty_html_produces_empty_document() {
        assert!(
            HtmlToMarkdownConverter::new()
                .convert("<html><body></body></html>")
                .blocks
                .is_empty()
        );
    }
}
