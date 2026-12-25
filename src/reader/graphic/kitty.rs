//! Kitty Graphics Protocol primitives with synchronized updates and
//! animation-frame overlay rendering.

use std::{
    fs::{self, OpenOptions},
    io::{self, Cursor, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};

static FILE_SEQ: AtomicU64 = AtomicU64::new(0);

pub const Z_PAGE: i32 = -2;
pub const Z_OVERLAY: i32 = -1;

pub fn base64_encode(bytes: &[u8]) -> String {
    base64_simd::STANDARD.encode_to_string(bytes)
}

pub fn begin_sync(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"\x1b[?2026h")
}

pub fn end_sync(out: &mut impl Write) -> io::Result<()> {
    out.write_all(b"\x1b[?2026l")?;
    out.flush()
}

fn temp_frame_dir() -> PathBuf {
    let shm = Path::new("/dev/shm");
    if shm.is_dir() {
        shm.to_path_buf()
    } else {
        std::env::temp_dir()
    }
}

fn unique_frame_path(prefix: &str, ext: &str) -> io::Result<PathBuf> {
    let seq = FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    Ok(temp_frame_dir().join(format!(
        "books-{prefix}-{}-{seq}-{nanos}.{ext}",
        std::process::id()
    )))
}

#[derive(Debug)]
pub struct UploadedImage {
    pub image_id: u32,
    #[allow(dead_code)]
    pub width: u32,
    #[allow(dead_code)]
    pub height: u32,
    temp_file: PathBuf,
}

impl Drop for UploadedImage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.temp_file);
    }
}

/// Uploads an RGB24 frame into Kitty memory without placing it yet (`a=t`).
/// The backing temp file stays alive inside the returned [`UploadedImage`]
/// until dropped or explicitly evicted.
pub fn upload_rgb(
    out: &mut impl Write,
    image_id: u32,
    width: u32,
    height: u32,
    rgb: &[u8],
) -> io::Result<UploadedImage> {
    let file = unique_frame_path(&format!("page-{image_id}"), "raw")?;
    let mut handle = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)?;
    if let Err(err) = handle.write_all(rgb) {
        let _ = fs::remove_file(&file);
        return Err(err);
    }
    drop(handle);

    let encoded_path = base64_encode(file.as_os_str().as_encoded_bytes());
    let sent = write!(
        out,
        "\x1b_Ga=t,q=2,f=24,t=f,i={image_id},s={width},v={height};{encoded_path}\x1b\\"
    );
    if let Err(err) = sent {
        let _ = fs::remove_file(&file);
        return Err(err);
    }
    Ok(UploadedImage {
        image_id,
        width,
        height,
        temp_file: file,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacementSpec {
    pub image_id: u32,
    pub placement_id: u32,
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    pub z_index: i32,
}

pub fn place_image(out: &mut impl Write, spec: &PlacementSpec) -> io::Result<()> {
    write!(
        out,
        "\x1b[{};{}H\x1b_Ga=p,q=2,i={},p={},x={},y={},w={},h={},c={},r={},z={},C=1\x1b\\",
        spec.row.saturating_add(1),
        spec.col.saturating_add(1),
        spec.image_id,
        spec.placement_id,
        spec.src_x,
        spec.src_y,
        spec.src_w,
        spec.src_h,
        spec.cols,
        spec.rows,
        spec.z_index,
    )
}

/// Hides a single placement while keeping the image pixels cached in Kitty RAM.
pub fn hide_placement(out: &mut impl Write, image_id: u32, placement_id: u32) -> io::Result<()> {
    write!(
        out,
        "\x1b_Ga=d,d=i,q=2,i={image_id},p={placement_id};\x1b\\"
    )
}

/// Deletes an image and frees its memory in Kitty RAM.
pub fn delete_image(out: &mut impl Write, image_id: u32) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=I,q=2,i={image_id};\x1b\\")
}

/// Deletes all images and placements.
pub fn delete_all(out: &mut impl Write) -> io::Result<()> {
    write!(out, "\x1b_Ga=d,d=A,q=2;\x1b\\")
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightRect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    pub rgba: [u8; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct QuantizedHighlight {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
    rgba: [u8; 4],
}

/// Viewport-sized RGBA overlay that updates via Kitty animation frame replacement
/// (`a=f` + `a=a`) to eliminate placement churn during drags and search jumps.
pub struct OverlayCanvas {
    image_id: u32,
    state: u8,
    width: u32,
    height: u32,
    previous_file: Option<PathBuf>,
    last_signature: Vec<QuantizedHighlight>,
}

impl OverlayCanvas {
    pub fn new(image_id: u32) -> Self {
        Self {
            image_id,
            state: 0,
            width: 0,
            height: 0,
            previous_file: None,
            last_signature: Vec::new(),
        }
    }

    pub fn reset(&mut self, out: &mut impl Write) -> io::Result<()> {
        if self.state > 0 {
            delete_image(out, self.image_id)?;
        }
        self.state = 0;
        self.width = 0;
        self.height = 0;
        self.last_signature.clear();
        if let Some(old) = self.previous_file.take() {
            let _ = fs::remove_file(old);
        }
        Ok(())
    }

    pub fn update(
        &mut self,
        out: &mut impl Write,
        width: u32,
        height: u32,
        cols: u16,
        rows: u16,
        rects: &[HighlightRect],
    ) -> io::Result<()> {
        if width == 0 || height == 0 || cols == 0 || rows == 0 {
            return Ok(());
        }
        if self.state > 0 && (self.width != width || self.height != height) {
            self.reset(out)?;
        }
        if self.state == 0 && rects.is_empty() {
            return Ok(());
        }

        let signature: Vec<QuantizedHighlight> = rects
            .iter()
            .map(|r| QuantizedHighlight {
                x0: r.x0.floor().max(0.0).min(width as f32) as u32,
                y0: r.y0.floor().max(0.0).min(height as f32) as u32,
                x1: r.x1.ceil().max(0.0).min(width as f32) as u32,
                y1: r.y1.ceil().max(0.0).min(height as f32) as u32,
                rgba: r.rgba,
            })
            .filter(|q| q.x0 < q.x1 && q.y0 < q.y1)
            .collect();

        if self.state > 0 && signature == self.last_signature {
            return Ok(());
        }

        let w = width as usize;
        let h = height as usize;
        let mut rgba = vec![0u8; w * h * 4];
        for q in &signature {
            let x0 = q.x0 as usize;
            let x1 = q.x1 as usize;
            let y0 = q.y0 as usize;
            let y1 = q.y1 as usize;
            for y in y0..y1 {
                let row_start = (y * w + x0) * 4;
                for x in 0..(x1 - x0) {
                    let idx = row_start + x * 4;
                    alpha_composite(&mut rgba[idx..idx + 4], q.rgba);
                }
            }
        }

        let mut png = Cursor::new(Vec::new());
        PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter)
            .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
            .map_err(io::Error::other)?;

        let file = unique_frame_path(&format!("overlay-{}", self.image_id), "png")?;
        if let Err(err) = fs::write(&file, png.into_inner()) {
            let _ = fs::remove_file(&file);
            return Err(err);
        }
        let encoded_path = base64_encode(file.as_os_str().as_encoded_bytes());
        let id = self.image_id;
        let sent = match self.state {
            0 => write!(
                out,
                "\x1b[1;1H\x1b_Ga=T,q=2,f=100,t=f,i={id},p=1,c={cols},r={rows},z={Z_OVERLAY},C=1;{encoded_path}\x1b\\\x1b_Ga=a,q=2,i={id},s=1\x1b\\"
            ),
            1 => write!(
                out,
                "\x1b_Ga=f,q=2,f=100,t=f,i={id},c=1,X=1;{encoded_path}\x1b\\\x1b_Ga=a,q=2,i={id},s=1,c=2\x1b\\"
            ),
            _ => write!(
                out,
                "\x1b_Ga=f,q=2,f=100,t=f,i={id},r=2,X=1;{encoded_path}\x1b\\\x1b_Ga=a,q=2,i={id},s=1,c=2\x1b\\"
            ),
        };
        if sent.is_ok() {
            self.state = (self.state + 1).min(2);
            self.width = width;
            self.height = height;
            self.last_signature = signature;
            if let Some(old) = self.previous_file.replace(file) {
                let _ = fs::remove_file(old);
            }
        } else {
            let _ = fs::remove_file(&file);
        }
        sent
    }
}

impl Drop for OverlayCanvas {
    fn drop(&mut self) {
        if let Some(old) = self.previous_file.take() {
            let _ = fs::remove_file(old);
        }
    }
}

#[inline]
fn alpha_composite(dst: &mut [u8], src: [u8; 4]) {
    let sa = src[3] as u32;
    if sa == 0 {
        return;
    }
    let da = dst[3] as u32;
    if da == 0 || sa == 255 {
        dst.copy_from_slice(&src);
        return;
    }
    let out_a = sa + (da * (255 - sa)) / 255;
    if out_a == 0 {
        dst.copy_from_slice(&[0, 0, 0, 0]);
        return;
    }
    for i in 0..3 {
        let num = src[i] as u32 * sa + dst[i] as u32 * da * (255 - sa) / 255;
        dst[i] = (num / out_a).min(255) as u8;
    }
    dst[3] = out_a.min(255) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_upload_place_hide_and_delete_commands() {
        let mut out = Vec::new();
        let img = upload_rgb(&mut out, 7, 2, 1, &[255; 6]).expect("upload");
        let cmd = String::from_utf8(out).unwrap();
        assert!(cmd.contains("a=t,q=2,f=24,t=f,i=7,s=2,v=1;"), "{cmd}");
        drop(img);

        let mut out = Vec::new();
        place_image(
            &mut out,
            &PlacementSpec {
                image_id: 7,
                placement_id: 11,
                col: 3,
                row: 2,
                cols: 20,
                rows: 10,
                src_x: 1,
                src_y: 2,
                src_w: 100,
                src_h: 50,
                z_index: Z_PAGE,
            },
        )
        .unwrap();
        let cmd = String::from_utf8(out).unwrap();
        assert_eq!(
            cmd,
            "\x1b[3;4H\x1b_Ga=p,q=2,i=7,p=11,x=1,y=2,w=100,h=50,c=20,r=10,z=-2,C=1\x1b\\"
        );

        let mut out = Vec::new();
        hide_placement(&mut out, 7, 11).unwrap();
        delete_image(&mut out, 7).unwrap();
        delete_all(&mut out).unwrap();
        let cmd = String::from_utf8(out).unwrap();
        assert!(cmd.contains("a=d,d=i,q=2,i=7,p=11;"));
        assert!(cmd.contains("a=d,d=I,q=2,i=7;"));
        assert!(cmd.contains("a=d,d=A,q=2;"));
    }

    #[test]
    fn overlay_replaces_animation_frame_without_placement_churn() {
        let mut out = Vec::new();
        let mut overlay = OverlayCanvas::new(42);
        let rects = [HighlightRect {
            x0: 0.0,
            y0: 0.0,
            x1: 2.0,
            y1: 2.0,
            rgba: [94, 129, 172, 102],
        }];
        overlay.update(&mut out, 4, 4, 2, 2, &rects).unwrap();
        // Identical update is skipped cleanly.
        let len_after_first = out.len();
        overlay.update(&mut out, 4, 4, 2, 2, &rects).unwrap();
        assert_eq!(out.len(), len_after_first);

        let rects2 = [HighlightRect {
            x0: 1.0,
            y0: 0.0,
            x1: 3.0,
            y1: 2.0,
            rgba: [235, 203, 139, 90],
        }];
        overlay.update(&mut out, 4, 4, 2, 2, &rects2).unwrap();
        overlay.update(&mut out, 4, 4, 2, 2, &[]).unwrap();

        let cmds = String::from_utf8(out).unwrap();
        assert_eq!(cmds.matches("a=T,").count(), 1);
        assert_eq!(cmds.matches("a=f,").count(), 2);
        assert!(cmds.contains("i=42,r=2,X=1"));
        assert_eq!(cmds.matches("a=p,").count(), 0);
        assert_eq!(cmds.matches("a=d,").count(), 0);
    }

    #[test]
    fn base64_matches_known_value() {
        assert_eq!(base64_encode(b"/tmp/a"), "L3RtcC9h");
    }
}
