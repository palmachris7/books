use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use quick_xml::{Reader, events::Event};
use zip::ZipArchive;

#[derive(Debug, Default, Clone)]
pub struct Metadata {
    pub title: String,
    pub author: String,
}

pub fn read_cover(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    let opf_path = find_opf_path(&mut archive)?;
    let mut opf = String::new();
    archive.by_name(&opf_path)?.read_to_string(&mut opf)?;
    let Some(href) = extract_cover_href(&opf) else {
        for index in 0..archive.len() {
            if let Ok(mut entry) = archive.by_index(index) {
                let name = entry.name().to_lowercase();
                if name.contains("cover")
                    && (name.ends_with(".jpg")
                        || name.ends_with(".jpeg")
                        || name.ends_with(".png")
                        || name.ends_with(".webp"))
                {
                    let mut bytes = Vec::new();
                    entry.read_to_end(&mut bytes)?;
                    return Ok(Some(bytes));
                }
            }
        }
        return Ok(None);
    };
    let opf_dir = Path::new(&opf_path).parent().unwrap_or(Path::new(""));
    // Some EPUBs incorrectly repeat the OPF directory in an otherwise relative href.
    let direct_path = normalize_zip_path(PathBuf::from(&href));
    let relative_path = normalize_zip_path(opf_dir.join(&href));
    for candidate in [direct_path, relative_path] {
        for candidate in [candidate.clone(), candidate.replace("%20", " ")] {
            if let Ok(mut cover) = archive.by_name(&candidate) {
                let mut bytes = Vec::new();
                cover.read_to_end(&mut bytes)?;
                return Ok(Some(bytes));
            }
        }
    }
    Ok(None)
}

pub fn read_chapters(path: &Path) -> io::Result<Vec<String>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    let opf_path = find_opf_path(&mut archive)?;
    let mut opf = String::new();
    archive.by_name(&opf_path)?.read_to_string(&mut opf)?;
    let mut names = spine_chapters(&opf_path, &opf);

    if names.is_empty() {
        for index in 0..archive.len() {
            let entry = archive.by_index(index).map_err(io::Error::other)?;
            let name = entry.name().to_string();
            if is_html(&name) {
                names.push(name);
            }
        }
        names.sort();
    }

    let mut chapters = Vec::new();
    for name in names {
        let Ok(mut entry) = archive.by_name(&name) else {
            continue;
        };
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        let html = String::from_utf8_lossy(&bytes);
        let chapter = html_to_text(&html)?;
        if !chapter.is_empty() {
            chapters.push(chapter);
        }
    }
    if chapters.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "EPUB has no readable chapters",
        ));
    }
    Ok(chapters)
}

fn is_html(path: &str) -> bool {
    [".xhtml", ".html", ".htm"]
        .iter()
        .any(|ext| path.to_lowercase().ends_with(ext))
}

fn spine_chapters(opf_path: &str, opf: &str) -> Vec<String> {
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(true);
    let mut manifest = std::collections::HashMap::new();
    let mut spine = Vec::new();
    let mut in_spine = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) | Ok(Event::Empty(tag)) => {
                let name = local_name(tag.name().as_ref());
                if name == "item" {
                    let mut id = None;
                    let mut href = None;
                    let mut media = None;
                    for attr in tag.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"id" => id = Some(String::from_utf8_lossy(&attr.value).into_owned()),
                            b"href" => {
                                href = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            b"media-type" => {
                                media = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            _ => {}
                        }
                    }
                    if let (Some(id), Some(href)) = (id, href) {
                        if media.as_deref() == Some("application/xhtml+xml") || is_html(&href) {
                            manifest.insert(id, href);
                        }
                    }
                } else if name == "spine" {
                    in_spine = true;
                } else if name == "itemref" && in_spine {
                    for attr in tag.attributes().flatten() {
                        if attr.key.as_ref() == b"idref" {
                            if let Some(href) =
                                manifest.get(String::from_utf8_lossy(&attr.value).as_ref())
                            {
                                spine.push(resolve_zip_path(opf_path, href));
                            }
                        }
                    }
                }
            }
            Ok(Event::End(tag)) if local_name(tag.name().as_ref()) == "spine" => in_spine = false,
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    spine
}

fn resolve_zip_path(base_file: &str, href: &str) -> String {
    use std::path::Component;
    let mut path = PathBuf::from(base_file)
        .parent()
        .unwrap_or(Path::new(""))
        .to_path_buf();
    for component in Path::new(href).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            Component::Normal(part) => path.push(part),
            Component::RootDir | Component::Prefix(_) => {}
        }
    }
    normalize_zip_path(path)
}

fn local_name(name: &[u8]) -> String {
    std::str::from_utf8(name)
        .unwrap_or("")
        .rsplit(':')
        .next()
        .unwrap_or("")
        .to_string()
}

fn html_to_text(html: &str) -> io::Result<String> {
    let html = decode_html_entities(html);
    let mut reader = Reader::from_str(&html);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;
    let mut output = String::new();
    let mut ignored = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) => {
                let name = local_name(tag.name().as_ref()).to_ascii_lowercase();
                if name == "script" || name == "style" {
                    ignored += 1;
                } else if ignored == 0 && is_block_tag(&name) {
                    paragraph_break(&mut output);
                }
            }
            Ok(Event::End(tag)) => {
                let name = local_name(tag.name().as_ref()).to_ascii_lowercase();
                if name == "script" || name == "style" {
                    ignored = ignored.saturating_sub(1);
                } else if ignored == 0 && is_block_tag(&name) {
                    paragraph_break(&mut output);
                }
            }
            Ok(Event::Empty(tag)) if ignored == 0 => {
                let name = local_name(tag.name().as_ref()).to_ascii_lowercase();
                if name == "br" || is_block_tag(&name) {
                    paragraph_break(&mut output);
                }
            }
            Ok(Event::Text(event)) if ignored == 0 => {
                let value = event
                    .unescape()
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                append_html_text(&mut output, &value);
            }
            Ok(Event::Eof) => break,
            Err(error) if output.is_empty() => {
                return Err(io::Error::new(io::ErrorKind::InvalidData, error));
            }
            Err(_) => break,
            _ => {}
        }
    }
    Ok(output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n"))
}

fn decode_html_entities(html: &str) -> String {
    let mut output = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(start) = rest.find('&') {
        output.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = rest.find(';').filter(|end| *end <= 16) else {
            output.push('&');
            rest = &rest[1..];
            continue;
        };
        let name = &rest[1..end];
        let decoded = match name {
            "nbsp" => Some('\u{00a0}'),
            "mdash" => Some('—'),
            "ndash" => Some('–'),
            "alpha" => Some('α'),
            "Alpha" => Some('Α'),
            "beta" => Some('β'),
            "gamma" => Some('γ'),
            "delta" => Some('δ'),
            "epsilon" => Some('ε'),
            "zeta" => Some('ζ'),
            "eta" => Some('η'),
            "theta" => Some('θ'),
            "iota" => Some('ι'),
            "kappa" => Some('κ'),
            "lambda" => Some('λ'),
            "mu" => Some('μ'),
            "Mu" => Some('Μ'),
            "nu" => Some('ν'),
            "omicron" => Some('ο'),
            "Omicron" => Some('Ο'),
            "pi" => Some('π'),
            "rho" => Some('ρ'),
            "sigma" => Some('σ'),
            "sigmaf" => Some('ς'),
            "tau" => Some('τ'),
            "upsilon" => Some('υ'),
            "phi" => Some('φ'),
            "chi" => Some('χ'),
            "psi" => Some('ψ'),
            "omega" => Some('ω'),
            "ensp" => Some('\u{2002}'),
            "shy" => Some('\u{00ad}'),
            "rdquo" => Some('”'),
            "ldquo" => Some('“'),
            "rsquo" => Some('’'),
            "lsquo" => Some('‘'),
            "bullet" => Some('•'),
            "copy" => Some('©'),
            "ouml" => Some('ö'),
            "prime" => Some('′'),
            "hellip" => Some('…'),
            _ => None,
        };
        if let Some(ch) = decoded {
            output.push(ch);
            rest = &rest[end + 1..];
        } else {
            output.push('&');
            rest = &rest[1..];
        }
    }
    output.push_str(rest);
    output
}

fn append_html_text(output: &mut String, value: &str) {
    if value.chars().next().is_some_and(char::is_whitespace)
        && !output.is_empty()
        && !output.ends_with([' ', '\n'])
    {
        output.push(' ');
    }
    output.push_str(&value.split_whitespace().collect::<Vec<_>>().join(" "));
    if value.chars().last().is_some_and(char::is_whitespace) && !output.is_empty() {
        output.push(' ');
    }
}

fn is_block_tag(name: &str) -> bool {
    matches!(
        name,
        "p" | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "li"
            | "blockquote"
            | "section"
            | "article"
            | "tr"
    )
}

fn paragraph_break(output: &mut String) {
    while output.ends_with(' ') || output.ends_with('\n') {
        output.pop();
    }
    if !output.is_empty() {
        output.push_str("\n\n");
    }
}

pub fn read_metadata(path: &Path) -> io::Result<Metadata> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    let opf_path = find_opf_path(&mut archive)?;
    let mut opf = String::new();
    archive.by_name(&opf_path)?.read_to_string(&mut opf)?;

    let mut metadata = Metadata::default();
    let mut reader = Reader::from_str(&opf);
    reader.config_mut().trim_text(true);
    let mut current = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) => {
                current = String::from_utf8_lossy(tag.name().as_ref()).to_lowercase();
            }
            Ok(Event::Text(text)) => {
                let value = String::from_utf8_lossy(text.as_ref()).into_owned();
                match current.as_str() {
                    "dc:title" | "title" if metadata.title.is_empty() => metadata.title = value,
                    "dc:creator" | "creator" if metadata.author.is_empty() => {
                        metadata.author = value
                    }
                    _ => {}
                }
                if !metadata.title.is_empty() && !metadata.author.is_empty() {
                    break;
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            _ => {}
        }
    }

    Ok(metadata)
}

fn extract_cover_href(opf: &str) -> Option<String> {
    let mut cover_id = None;
    let mut cover_href = None;
    let mut first_image_href = None;
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(true);

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) | Ok(Event::Empty(tag)) => {
                let raw_name = String::from_utf8_lossy(tag.name().as_ref()).to_lowercase();
                let tag_name = raw_name.rsplit(':').next().unwrap_or(&raw_name);
                if tag_name == "meta" || tag_name == "item" {
                    let mut name = None;
                    let mut content = None;
                    let mut id = None;
                    let mut href = None;
                    let mut media_type = None;
                    let mut properties = None;
                    for attr in tag.attributes().flatten() {
                        match attr.key.as_ref() {
                            b"name" => {
                                name = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            b"content" => {
                                content = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            b"id" => id = Some(String::from_utf8_lossy(&attr.value).into_owned()),
                            b"href" => {
                                href = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            b"media-type" => {
                                media_type = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            b"properties" => {
                                properties = Some(String::from_utf8_lossy(&attr.value).into_owned())
                            }
                            _ => {}
                        }
                    }
                    if tag_name == "meta" && name.as_deref() == Some("cover") {
                        cover_id = content;
                    } else if tag_name == "item"
                        && id
                            .as_deref()
                            .is_some_and(|id| Some(id) == cover_id.as_deref())
                    {
                        cover_href = href;
                    } else if properties
                        .as_deref()
                        .is_some_and(|p| p.split_whitespace().any(|w| w == "cover-image"))
                    {
                        return href;
                    } else if media_type
                        .as_deref()
                        .is_some_and(|v| v.starts_with("image/"))
                    {
                        if first_image_href.is_none() {
                            first_image_href = href.clone();
                        }
                        if cover_href.is_none()
                            && (id
                                .as_deref()
                                .is_some_and(|v| v.to_lowercase().contains("cover"))
                                || href
                                    .as_deref()
                                    .is_some_and(|v| v.to_lowercase().contains("cover")))
                        {
                            cover_href = href;
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    cover_href.or(first_image_href)
}

fn normalize_zip_path(path: PathBuf) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_opf_spine_order_and_resolves_relative_paths() {
        let opf = r#"<package><manifest>
            <item id="second" href="text/chapter-2.xhtml" media-type="application/xhtml+xml"/>
            <item id="first" href="text/chapter-1.xhtml" media-type="application/xhtml+xml"/>
        </manifest><spine><itemref idref="first"/><itemref idref="second"/></spine></package>"#;
        assert_eq!(
            spine_chapters("OPS/content.opf", opf),
            ["OPS/text/chapter-1.xhtml", "OPS/text/chapter-2.xhtml"]
        );
    }

    #[test]
    fn html_extraction_decodes_common_html_entities() {
        assert_eq!(
            html_to_text("<p>A&nbsp;&mdash; B &alpha; &ldquo;ok&rdquo;</p>").unwrap(),
            "A — B α “ok”"
        );
    }

    #[test]
    fn html_extraction_tolerates_mismatched_closing_tags() {
        assert_eq!(html_to_text("<p><b>Text</p>").unwrap(), "Text");
        assert_eq!(html_to_text("<p>Text</p></a>").unwrap(), "Text");
    }

    #[test]
    fn html_extraction_preserves_paragraphs_and_decodes_entities() {
        let text = html_to_text(
            "<html><body><h1>Title</h1><p>Hello &amp;\n world.</p><p>Next <em>paragraph</em>.</p><script>hidden</script></body></html>",
        )
        .unwrap();
        assert_eq!(text, "Title\n\nHello & world.\n\nNext paragraph.");
    }

    #[test]
    fn reads_real_epub_cover() {
        let path = Path::new("/Users/palmachris7/Documents/Books/Epicuro.epub");
        let metadata = read_metadata(path).expect("metadata should parse");
        let cover = read_cover(path).expect("cover should parse");
        assert!(!metadata.title.is_empty());
        assert!(cover.is_some(), "cover should be detected");
        assert!(!cover.unwrap().is_empty());
    }

    #[test]
    fn reads_kybalion_cover_with_repeated_package_directory() {
        let path = Path::new(
            "/Users/palmachris7/Documents/Books/The Kybalion - a Study of the Hermetic Philosophy of Ancient Egypt and Greece.epub",
        );
        let cover = read_cover(path).expect("cover should parse");
        assert!(cover.is_some(), "Kybalion cover should be detected");
        let bytes = cover.unwrap();
        assert!(!bytes.is_empty());
        let res = image::load_from_memory(&bytes);
        assert!(res.is_ok(), "Kybalion cover should decode: {:?}", res.err());
    }
}

fn find_opf_path(archive: &mut ZipArchive<File>) -> io::Result<String> {
    let mut container = String::new();
    archive
        .by_name("META-INF/container.xml")?
        .read_to_string(&mut container)?;
    let mut reader = Reader::from_str(&container);
    let mut path = None;

    loop {
        match reader.read_event() {
            Ok(Event::Start(tag)) | Ok(Event::Empty(tag)) if tag.name().as_ref() == b"rootfile" => {
                for attr in tag.attributes().flatten() {
                    if attr.key.as_ref() == b"full-path" {
                        path = Some(String::from_utf8_lossy(&attr.value).into_owned());
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            _ => {}
        }
    }

    path.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "EPUB package path missing"))
}
