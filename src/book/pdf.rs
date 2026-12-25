//! MuPDF-backed PDF metadata, cover, and text extraction. MuPDF is AGPL-3.0 licensed.

use std::{
    io::{self, Cursor},
    path::Path,
};

use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use mupdf::{Colorspace, Document, Matrix, MetadataName, TextPageFlags};

use super::{Chapter, Metadata};

pub fn read_metadata(path: &Path) -> io::Result<Metadata> {
    let doc = Document::open(path).map_err(io::Error::other)?;
    let title = doc
        .metadata(MetadataName::Title)
        .unwrap_or_default()
        .trim()
        .to_string();
    let author = doc
        .metadata(MetadataName::Author)
        .unwrap_or_default()
        .trim()
        .to_string();
    Ok(Metadata { title, author })
}

#[cfg(test)]
pub fn page_count(path: &Path) -> io::Result<usize> {
    let doc = Document::open(path).map_err(io::Error::other)?;
    let count = doc.page_count().map_err(io::Error::other)?;
    Ok(count.max(0) as usize)
}

pub fn read_cover(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let doc = Document::open(path).map_err(io::Error::other)?;
    let count = doc.page_count().map_err(io::Error::other)?;
    if count <= 0 {
        return Ok(None);
    }
    let page = doc.load_page(0).map_err(io::Error::other)?;
    let bounds = page.bounds().map_err(io::Error::other)?;
    let page_width = (bounds.x1 - bounds.x0).max(1.0);
    let scale = (360.0 / page_width).clamp(0.1, 2.0);
    let pixmap = page
        .to_pixmap(
            &Matrix::new_scale(scale, scale),
            &Colorspace::device_rgb(),
            false,
            true,
        )
        .map_err(io::Error::other)?;
    let width = pixmap.width() as usize;
    let height = pixmap.height() as usize;
    let stride = pixmap.stride() as usize;
    if width == 0 || height == 0 {
        return Ok(None);
    }
    let mut rgb = Vec::with_capacity(width * height * 3);
    for row in pixmap.samples().chunks(stride).take(height) {
        rgb.extend_from_slice(&row[..width * 3]);
    }
    let mut png = Cursor::new(Vec::new());
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter)
        .write_image(&rgb, width as u32, height as u32, ExtendedColorType::Rgb8)
        .map_err(io::Error::other)?;
    Ok(Some(png.into_inner()))
}

/// Extracts text for every page preserving exact 1:1 page indices.
/// Returns `InvalidData` only when the PDF contains no pages or every page is blank.
pub fn read_pages_text(path: &Path) -> io::Result<Vec<String>> {
    let doc = Document::open(path).map_err(io::Error::other)?;
    let count = doc.page_count().map_err(io::Error::other)?;
    if count <= 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PDF has no readable pages",
        ));
    }
    let mut pages = Vec::with_capacity(count as usize);
    let mut any_text = false;
    for index in 0..count {
        let page = doc.load_page(index).map_err(io::Error::other)?;
        let text_page = page
            .to_text_page(TextPageFlags::empty())
            .map_err(io::Error::other)?;
        let text = text_page
            .to_text()
            .map_err(io::Error::other)?
            .trim()
            .to_string();
        if !text.is_empty() {
            any_text = true;
        }
        pages.push(text);
    }
    if !any_text {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "PDF has no extractable text",
        ));
    }
    Ok(pages)
}

pub fn read_book_chapters(path: &Path) -> io::Result<Vec<Chapter>> {
    Ok(read_pages_text(path)?
        .into_iter()
        .enumerate()
        .map(|(idx, text)| Chapter {
            title: format!("Página {}", idx + 1),
            text,
            doc: None,
        })
        .collect())
}

#[cfg(test)]
pub(crate) mod test_util {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    /// Builds a valid minimal 2-page PDF with Info metadata, outline bookmarks,
    /// and searchable text streams for unit tests.
    pub fn minimal_pdf_bytes() -> Vec<u8> {
        let objects: Vec<&str> = vec![
            // 1: Catalog
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R /Outlines 8 0 R >>\nendobj\n",
            // 2: Pages
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>\nendobj\n",
            // 3: Page 1 (with an internal link to page 2)
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R /Annots [11 0 R] >>\nendobj\n",
            // 4: Page 2
            "4 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Resources << /Font << /F1 5 0 R >> >> /Contents 7 0 R >>\nendobj\n",
            // 5: Font
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
            // 6: Page 1 content stream
            "6 0 obj\n<< /Length 69 >>\nstream\nBT /F1 18 Tf 40 520 Td (Hello PDF page one) Tj ET\nendstream\nendobj\n",
            // 7: Page 2 content stream
            "7 0 obj\n<< /Length 71 >>\nstream\nBT /F1 18 Tf 40 520 Td (Second PDF page text) Tj ET\nendstream\nendobj\n",
            // 8: Outlines root
            "8 0 obj\n<< /Type /Outlines /First 9 0 R /Last 10 0 R /Count 2 >>\nendobj\n",
            // 9: Outline 1 -> page 1
            "9 0 obj\n<< /Title (Chapter One) /Parent 8 0 R /Next 10 0 R /Dest [3 0 R /Fit] >>\nendobj\n",
            // 10: Outline 2 -> page 2
            "10 0 obj\n<< /Title (Chapter Two) /Parent 8 0 R /Prev 9 0 R /Dest [4 0 R /Fit] >>\nendobj\n",
            // 11: Link annotation on page 1 -> page 2
            "11 0 obj\n<< /Type /Annot /Subtype /Link /Rect [40 510 180 540] /Border [0 0 0] /Dest [4 0 R /Fit] >>\nendobj\n",
            // 12: Info dictionary
            "12 0 obj\n<< /Title (Test PDF Title) /Author (Test Author) >>\nendobj\n",
        ];

        let mut buf = Vec::new();
        buf.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = vec![0usize];
        for obj in &objects {
            offsets.push(buf.len());
            buf.extend_from_slice(obj.as_bytes());
        }
        let xref_pos = buf.len();
        buf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        buf.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets[1..] {
            buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        buf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R /Info 12 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
                objects.len() + 1
            )
            .as_bytes(),
        );
        buf
    }

    pub fn write_temp_pdf(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "books-pdf-{tag}-{}-{nanos}-{}.pdf",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, minimal_pdf_bytes()).expect("write temp pdf");
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_metadata_cover_and_pages_from_minimal_pdf() {
        let path = test_util::write_temp_pdf("basic");
        let meta = read_metadata(&path).expect("metadata");
        assert_eq!(meta.title, "Test PDF Title");
        assert_eq!(meta.author, "Test Author");
        assert_eq!(page_count(&path).expect("page count"), 2);

        let cover = read_cover(&path).expect("cover").expect("some cover");
        assert!(cover.starts_with(b"\x89PNG\r\n\x1a\n"));

        let pages = read_pages_text(&path).expect("pages text");
        assert_eq!(pages.len(), 2);
        assert!(pages[0].contains("Hello PDF page one"), "{:?}", pages[0]);
        assert!(pages[1].contains("Second PDF page text"), "{:?}", pages[1]);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn invalid_pdf_returns_error() {
        let path = std::env::temp_dir().join(format!("books-invalid-{}.pdf", std::process::id()));
        fs::write(&path, b"not a real pdf").unwrap();
        assert!(read_metadata(&path).is_err());
        assert!(read_pages_text(&path).is_err());
        assert!(read_cover(&path).is_err());
        let _ = fs::remove_file(&path);
    }
}
