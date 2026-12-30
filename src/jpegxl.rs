// SPDX-License-Identifier: GPL-3.0-only
//! What may go to the system's picture readers: the usual kinds of photos and pictures, never JPEG XL and never a drawing (SVG).
//! The same file in every Ctrl app that shows pictures and has no picsize.rs: ~/ctrl-tools/linux-shared/jpegxl.rs.
//!
//! The reader for JPEG XL never comes to an end with a damaged picture of that kind: it kept a processor core busy until the
//! app was closed, and a page that waited for it stood still. A drawing of a few kilobytes can be made to do the same. Told by
//! the first bytes: the name and the type can say anything.

use std::io::Read;

/// Whether these bytes are JPEG XL: the bare picture, or one in boxes.
#[allow(dead_code)]
pub fn jpeg_xl(b: &[u8]) -> bool {
    b.starts_with(&[0xFF, 0x0A]) || b.starts_with(b"\0\0\0\x0CJXL ")
}

/// [jpeg_xl] for a file. (False for one that can't be read.)
#[allow(dead_code)]
pub fn file_jpeg_xl(path: &std::path::Path) -> bool {
    start(path).is_some_and(|b| jpeg_xl(&b))
}

/// Whether these bytes may go to a reader: JPEG, PNG, GIF, WebP, TIFF, BMP, ICO, HEIF and AVIF. (Not for the app's own drawings.)
#[allow(dead_code)]
pub fn opens(b: &[u8]) -> bool {
    let starts: [&[u8]; 7] = [&[0xFF, 0xD8, 0xFF], b"\x89PNG\r\n\x1a\n", b"GIF8", b"II*\0", b"MM\0*", b"BM", &[0, 0, 1, 0]];
    starts.iter().any(|s| b.starts_with(s)) || (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP")) || b.get(4..8) == Some(b"ftyp")
}

/// [opens] for a file. One that can't be read may not.
#[allow(dead_code)]
pub fn file_opens(path: &std::path::Path) -> bool {
    start(path).is_some_and(|b| opens(&b))
}

fn start(path: &std::path::Path) -> Option<Vec<u8>> {
    // (Never a pipe or a device: reading one could wait for ever.)
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut b = vec![];
    std::fs::File::open(path).ok()?.take(12).read_to_end(&mut b).ok()?;
    Some(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BARE: &[u8] = b"\xFF\x0A:5\xC8\xA7\x05\xD2N)";
    const BOXED: &[u8] = b"\0\0\0\x0CJXL \r\n\x87\n\0\0\0\0jxlc\xFF\x0A";
    const OTHERS: [&[u8]; 6] = [b"\xFF\xD8\xFF\xE0\0\x10JFIF", b"\x89PNG\r\n\x1a\n\0\0", b"RIFF\0\0\0\0WEBP", b"GIF89a\x0A\0\x0A\0", b"\0\0\0\x18ftypavif", b"BM\0\0\0\0"];

    #[test]
    fn jpeg_xl_never_goes_to_a_reader() {
        for b in [BARE, BOXED] {
            assert!(jpeg_xl(b) && !opens(b));
        }
        for b in OTHERS {
            assert!(!jpeg_xl(b) && opens(b));
        }
        // A drawing, anything else, and what is too short to tell.
        for b in [&b"<svg width=\"9\">"[..], b"<?xml version=\"1.0\"?><svg>", b"\x1F\x8B\x08\0", b"hello", b"", b"\xFF", b"\xFF\x0A", b"\0\0\0\x0CJXL", b"\xFF\xD8", b"RIFF\0\0\0\0WEB"] {
            assert!(!opens(b));
        }
    }

    #[test]
    fn a_file_is_told_by_what_is_in_it() {
        let dir = std::env::temp_dir().join(format!("ctrl-jpegxl-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("photo.jpg");
        for b in [BARE, BOXED] {
            std::fs::write(&f, b).unwrap();
            assert!(file_jpeg_xl(&f) && !file_opens(&f));
        }
        for b in OTHERS {
            std::fs::write(&f, b).unwrap();
            assert!(!file_jpeg_xl(&f) && file_opens(&f));
        }
        for b in [&b""[..], b"\xFF", b"\xFF\x0A", b"<svg width=\"9\">"] {
            std::fs::write(&f, b).unwrap();
            assert!(!file_opens(&f));
        }
        // One that isn't there, a folder, a device.
        for p in [dir.join("none.jpg"), dir.clone(), "/dev/zero".into()] {
            assert!(!file_opens(&p) && !file_jpeg_xl(&p));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
