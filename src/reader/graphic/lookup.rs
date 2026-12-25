//! Clipboard copy (pbcopy + OSC 52), dictionary lookup (macOS Dictionary
//! Services with graceful fallback), and safe external URL opening.

use std::{
    io::{self, Write},
    process::{Command, Stdio},
};

use super::kitty::base64_encode;

#[derive(Clone, Debug)]
pub struct DictionaryResult {
    pub word: String,
    pub definition: String,
    pub source: &'static str,
}

pub fn normalize_lookup_term(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

/// Copies `text` using both system clipboard (`pbcopy` on macOS) and OSC 52
/// so copying works locally and over SSH inside Kitty.
pub fn copy_to_clipboard(out: &mut impl Write, text: &str) -> io::Result<bool> {
    if text.is_empty() {
        return Ok(false);
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(mut child) = Command::new("pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
        }
    }
    write_osc52(out, text)?;
    Ok(true)
}

pub fn write_osc52(out: &mut impl Write, text: &str) -> io::Result<()> {
    let encoded = base64_encode(text.as_bytes());
    write!(out, "\x1b]52;c;{encoded}\x07")?;
    out.flush()
}

pub fn is_allowed_external_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")
}

pub fn open_external_url(url: &str) -> io::Result<()> {
    let trimmed = url.trim();
    if !is_allowed_external_url(trimmed) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Esquema de enlace no permitido",
        ));
    }
    #[cfg(target_os = "macos")]
    let mut cmd = Command::new("open");
    #[cfg(not(target_os = "macos"))]
    let mut cmd = Command::new("xdg-open");
    cmd.arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(())
}

pub fn lookup_definition(raw_word: &str) -> DictionaryResult {
    let word = normalize_lookup_term(raw_word);
    if word.is_empty() {
        return DictionaryResult {
            word: String::new(),
            definition: "Selecciona una palabra primero.".to_string(),
            source: "Books",
        };
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(def) = macos_lookup(&word) {
            return DictionaryResult {
                word,
                definition: format_definition(&def),
                source: "macOS Dictionary",
            };
        }
    }

    if let Ok(output) = Command::new("dict").arg(&word).output() {
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !text.is_empty() {
                return DictionaryResult {
                    word,
                    definition: text,
                    source: "dict",
                };
            }
        }
    }

    DictionaryResult {
        definition: format!("Sin definición local para «{word}»."),
        word,
        source: "Local",
    }
}

#[cfg(target_os = "macos")]
fn format_definition(raw: &str) -> String {
    let mut out = String::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(trimmed);
    }
    if out.is_empty() {
        raw.trim().to_string()
    } else {
        out
    }
}

#[cfg(target_os = "macos")]
mod macos_ffi {
    use std::ffi::c_void;

    pub type CFTypeRef = *const c_void;
    pub type CFStringRef = *const c_void;
    pub type CFAllocatorRef = *const c_void;
    pub type CFIndex = isize;
    pub type CFStringEncoding = u32;

    pub const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct CFRange {
        pub location: CFIndex,
        pub length: CFIndex,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        pub fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        pub fn CFStringGetLength(the_string: CFStringRef) -> CFIndex;
        pub fn CFStringGetMaximumSizeForEncoding(
            length: CFIndex,
            encoding: CFStringEncoding,
        ) -> CFIndex;
        pub fn CFStringGetCString(
            the_string: CFStringRef,
            buffer: *mut u8,
            buffer_size: CFIndex,
            encoding: CFStringEncoding,
        ) -> u8;
        pub fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        pub fn DCSCopyTextDefinition(
            dictionary: CFTypeRef,
            text_string: CFStringRef,
            range: CFRange,
        ) -> CFStringRef;
    }
}

#[cfg(target_os = "macos")]
fn macos_lookup(word: &str) -> Option<String> {
    use macos_ffi::*;
    unsafe {
        let cf_word = CFStringCreateWithBytes(
            std::ptr::null(),
            word.as_ptr(),
            word.len() as CFIndex,
            K_CF_STRING_ENCODING_UTF8,
            0,
        );
        if cf_word.is_null() {
            return None;
        }
        let len = CFStringGetLength(cf_word);
        let cf_def = DCSCopyTextDefinition(
            std::ptr::null(),
            cf_word,
            CFRange {
                location: 0,
                length: len,
            },
        );
        CFRelease(cf_word);
        if cf_def.is_null() {
            return None;
        }
        let def_len = CFStringGetLength(cf_def);
        let max_size = CFStringGetMaximumSizeForEncoding(def_len, K_CF_STRING_ENCODING_UTF8) + 1;
        let mut buf = vec![0u8; max_size.max(1) as usize];
        let ok = CFStringGetCString(
            cf_def,
            buf.as_mut_ptr(),
            max_size,
            K_CF_STRING_ENCODING_UTF8,
        );
        CFRelease(cf_def);
        if ok == 0 {
            return None;
        }
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let text = String::from_utf8_lossy(&buf[..end]).trim().to_string();
        (!text.is_empty()).then_some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_lookup_terms_with_punctuation_and_accents() {
        assert_eq!(normalize_lookup_term("¿palabra?"), "palabra");
        assert_eq!(normalize_lookup_term("  “café”,  "), "café");
        assert_eq!(normalize_lookup_term("hello   world!"), "hello world");
    }

    #[test]
    fn formats_osc52_sequence() {
        let mut out = Vec::new();
        write_osc52(&mut out, "hola").unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "\x1b]52;c;aG9sYQ==\x07");
    }

    #[test]
    fn validates_external_url_schemes() {
        assert!(is_allowed_external_url("https://example.com"));
        assert!(is_allowed_external_url("http://example.com/a"));
        assert!(is_allowed_external_url("mailto:test@example.com"));
        assert!(!is_allowed_external_url("file:///etc/passwd"));
        assert!(!is_allowed_external_url("javascript:alert(1)"));
    }

    #[test]
    fn lookup_definition_does_not_panic() {
        let result = lookup_definition("book");
        assert_eq!(result.word, "book");
        assert!(!result.definition.is_empty());
    }
}
