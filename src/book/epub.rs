use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

use quick_xml::{Reader, events::Event};
use zip::ZipArchive;

use super::{
    Chapter, Metadata,
    parse::{convert, text as plain_text},
};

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

pub fn read_book_chapters(path: &Path) -> io::Result<Vec<Chapter>> {
    let mut chapters = Vec::new();
    for (idx, html) in read_chapter_html(path)?.into_iter().enumerate() {
        let doc = convert::HtmlToMarkdownConverter::new().convert(&html);
        if doc.blocks.is_empty() {
            continue;
        }
        let text = plain_text::render(&doc);
        if text.trim().is_empty() {
            continue;
        }
        let title = convert::extract_chapter_title(&html)
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| format!("Capítulo {}", idx + 1));
        chapters.push(Chapter {
            title,
            text,
            doc: Some(doc),
        });
    }
    if chapters.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "EPUB has no readable chapters",
        ));
    }
    Ok(chapters)
}

#[cfg(test)]
pub fn read_documents(path: &Path) -> io::Result<Vec<super::parse::ast::Document>> {
    let documents: Vec<_> = read_chapter_html(path)?
        .iter()
        .map(|html| convert::HtmlToMarkdownConverter::new().convert(html))
        .filter(|document| !document.blocks.is_empty())
        .collect();
    if documents.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "EPUB has no readable chapters",
        ));
    }
    Ok(documents)
}

fn read_chapter_html(path: &Path) -> io::Result<Vec<String>> {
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
        chapters.push(String::from_utf8_lossy(&bytes).into_owned());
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
    use std::{
        fs,
        io::{Cursor, Write},
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn fixture_epub() -> (PathBuf, Vec<u8>) {
        static NEXT_FIXTURE: AtomicU64 = AtomicU64::new(0);
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "books-epub-test-{}-{unique}-{}.epub",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        ));
        let file = File::create(&path).expect("fixture should be created");
        let mut zip = ZipWriter::new(file);
        let options = SimpleFileOptions::default();
        zip.start_file("META-INF/container.xml", options).unwrap();
        zip.write_all(br#"<?xml version="1.0"?><container><rootfiles><rootfile full-path="OPS/content.opf"/></rootfiles></container>"#).unwrap();
        zip.start_file("OPS/content.opf", options).unwrap();
        zip.write_all(br#"<package><metadata><dc:title xmlns:dc="http://purl.org/dc/elements/1.1/">Fixture</dc:title><dc:creator xmlns:dc="http://purl.org/dc/elements/1.1/">Author</dc:creator></metadata><manifest><item id="cover" href="images/cover.png" media-type="image/png" properties="cover-image"/><item id="chapter" href="text/chapter.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="chapter"/></spine></package>"#).unwrap();
        zip.start_file("OPS/text/chapter.xhtml", options).unwrap();
        zip.write_all(b"<html><body><p>Fixture text.</p></body></html>")
            .unwrap();
        let mut image = Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            1,
            1,
            image::Rgba([255, 0, 0, 255]),
        ))
        .write_to(&mut image, image::ImageFormat::Png)
        .unwrap();
        let image_bytes = image.into_inner();
        zip.start_file("OPS/images/cover.png", options).unwrap();
        zip.write_all(&image_bytes).unwrap();
        zip.finish().unwrap();
        (path, image_bytes)
    }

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
    fn recognizes_html_chapter_extensions_case_insensitively() {
        assert!(is_html("OPS/chapter.XHTML"));
        assert!(is_html("chapter.html"));
        assert!(is_html("chapter.htm"));
        assert!(!is_html("images/cover.png"));
    }

    #[test]
    fn resolves_relative_paths_without_leaving_epub_root() {
        assert_eq!(
            resolve_zip_path("OPS/content.opf", "../text/chapter.xhtml"),
            "text/chapter.xhtml"
        );
        assert_eq!(
            resolve_zip_path("OPS/content.opf", "./text/../text/chapter.xhtml"),
            "OPS/text/chapter.xhtml"
        );
    }

    #[test]
    fn empty_spine_is_detected_before_fallback() {
        assert!(
            spine_chapters("OPS/content.opf", "<package><manifest/><spine/></package>").is_empty()
        );
    }

    #[test]
    fn rejects_epub_with_no_renderable_chapters() {
        let (path, _) = fixture_epub();
        let mut zip = ZipWriter::new(File::create(&path).unwrap());
        let options = SimpleFileOptions::default();
        zip.start_file("META-INF/container.xml", options).unwrap();
        zip.write_all(br#"<container><rootfiles><rootfile full-path="OPS/content.opf"/></rootfiles></container>"#).unwrap();
        zip.start_file("OPS/content.opf", options).unwrap();
        zip.write_all(br#"<package><manifest><item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="chapter"/></spine></package>"#).unwrap();
        zip.start_file("OPS/chapter.xhtml", options).unwrap();
        zip.write_all(b"<html><body></body></html>").unwrap();
        zip.finish().unwrap();
        assert_eq!(
            read_documents(&path).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_structured_fixture_chapters() {
        let (path, _) = fixture_epub();
        let documents = read_documents(&path).expect("EPUB documents should parse");
        assert!(!documents.is_empty());
        assert!(!documents[0].blocks.is_empty());
        let chapters = read_book_chapters(&path).expect("EPUB chapters should parse");
        assert_eq!(chapters.len(), 1);
        assert!(chapters[0].text.contains("Fixture text."));
        assert_eq!(chapters[0].title, "Capítulo 1");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reads_fixture_metadata_and_cover() {
        let (path, expected_image) = fixture_epub();
        let metadata = read_metadata(&path).expect("metadata should parse");
        let cover = read_cover(&path).expect("cover should parse");
        assert_eq!(metadata.title, "Fixture");
        assert_eq!(metadata.author, "Author");
        assert_eq!(cover, Some(expected_image));
        fs::remove_file(path).unwrap();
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
