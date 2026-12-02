// Home screen data: the background choice, the user's own photo, and the greeting name.
// The chrome draws the screen. Rust keeps the files and checks everything the chrome sends.
// The photo is private data: it sits in the data folder (0700 dir, 0600 file) and reaches the
// chrome as a data URL, never as a path.
use serde::Serialize;
use std::io::{Read, Write};
use std::path::Path;

/// Biggest photo we accept, in bytes.
pub const MAX_PHOTO: usize = 15 * 1024 * 1024;
const MODES: [&str; 4] = ["auto", "dark", "light", "photo"];
const MODE_FILE: &str = "home-background.txt";
const PHOTO_FILE: &str = "home-photo.bin";

/// Largest side and largest pixel count we accept. A small file can still decode to a huge
/// bitmap, so the size is read from the header and bounded too.
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 40_000_000;

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as u32)
}
fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn le(b: &[u8], at: usize, n: usize) -> Option<u32> {
    Some(b.get(at..at + n)?.iter().rev().fold(0, |v, &x| v << 8 | x as u32))
}

/// Width and height from the header, or None if it is missing or cut short.
fn dimensions(b: &[u8], mime: &str) -> Option<(u32, u32)> {
    match mime {
        "image/png" => (b.get(12..16)? == b"IHDR").then_some((be32(b, 16)?, be32(b, 20)?)),
        "image/jpeg" => {
            let mut p = 2;
            loop {
                if *b.get(p)? != 0xFF {
                    return None;
                }
                let m = *b.get(p + 1)?;
                match m {
                    0xFF => p += 1, // fill byte
                    0x01 | 0xD0..=0xD8 => p += 2,
                    0xD9 | 0xDA => return None, // end or scan data before any frame header
                    _ => {
                        let len = be16(b, p + 2)? as usize;
                        if len < 2 {
                            return None;
                        }
                        if matches!(m, 0xC0..=0xCF) && !matches!(m, 0xC4 | 0xC8 | 0xCC) {
                            return Some((be16(b, p + 7)?, be16(b, p + 5)?));
                        }
                        p += 2 + len;
                    }
                }
            }
        }
        _ => match b.get(12..16)? {
            b"VP8 " => (b.get(23..26)? == [0x9D, 0x01, 0x2A]).then_some((le(b, 26, 2)? & 0x3FFF, le(b, 28, 2)? & 0x3FFF)),
            b"VP8L" => {
                let v = (*b.get(20)? == 0x2F).then_some(le(b, 21, 4)?)?;
                Some(((v & 0x3FFF) + 1, (v >> 14 & 0x3FFF) + 1))
            }
            b"VP8X" => Some((le(b, 24, 3)? + 1, le(b, 27, 3)? + 1)),
            _ => None,
        },
    }
}

/// The image type from its first bytes (never from a file name), or an error.
/// Only PNG, JPEG and WebP. SVG and anything else is refused. The header must be whole and
/// the picture at most 8192 on a side and 40 million pixels.
pub fn image_type(bytes: &[u8]) -> Result<&'static str, String> {
    if bytes.is_empty() || bytes.len() > MAX_PHOTO {
        return Err("the photo must be under 15 MB".into());
    }
    let mime = if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        "image/png"
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        return Err("that file is not a PNG, JPEG or WebP image".into());
    };
    match dimensions(bytes, mime) {
        Some((w, h)) if w > 0 && h > 0 && w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_PIXELS => Ok(mime),
        Some(_) => Err("the photo is too big in pixels (at most 8192 on a side, 40 million in all)".into()),
        None => Err("that image file is damaged".into()),
    }
}

#[derive(Serialize)]
pub struct Background {
    pub mode: String,
    /// A photo is saved (so picking "Your photo" needs no new file).
    pub has_photo: bool,
    /// The photo as a data URL. Only filled while the mode is "photo".
    pub photo: Option<String>,
}

fn read_capped(path: &Path, max: usize) -> Option<Vec<u8>> {
    let mut bytes = vec![];
    std::fs::File::open(path).ok()?.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= max).then_some(bytes)
}

// Temp file then rename, so a crash never leaves half a file. Owner only.
fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let tmp = dir.join(format!("{name}.tmp"));
    // A leftover temp file (or a link planted in its place) is removed itself, never followed.
    // Then create_new (O_EXCL) refuses to open anything that appeared in between, links included.
    if let Err(e) = std::fs::remove_file(&tmp) {
        if e.kind() != std::io::ErrorKind::NotFound {
            eprintln!("home: {name}: {e}");
            return Err("could not save".into());
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let result = options.open(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all())).and_then(|()| std::fs::rename(&tmp, dir.join(name)));
    result.map_err(|e| {
        eprintln!("home: {name}: {e}");
        "could not save".to_string()
    })
}

pub fn get(dir: &Path) -> Background {
    let saved = read_capped(&dir.join(MODE_FILE), 16).and_then(|b| String::from_utf8(b).ok()).unwrap_or_default();
    let photo = read_capped(&dir.join(PHOTO_FILE), MAX_PHOTO).and_then(|b| image_type(&b).ok().map(|t| data_url(t, &b)));
    let mode = if MODES.contains(&saved.as_str()) && (saved != "photo" || photo.is_some()) { saved } else { "auto".into() };
    Background { has_photo: photo.is_some(), photo: photo.filter(|_| mode == "photo"), mode }
}

pub fn set_mode(dir: &Path, mode: &str) -> Result<(), String> {
    if !MODES.contains(&mode) {
        return Err("unknown background".into());
    }
    write_private(dir, MODE_FILE, mode.as_bytes())
}

const TILES_FILE: &str = "home-tiles.json";
const MAX_TILES: usize = 16;
const MAX_TILE_TITLE: usize = 40;
const MAX_TILES_FILE: usize = 64 * 1024;

#[derive(Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Tile {
    pub title: String,
    pub url: String,
}

/// The shortcuts a fresh Iron starts with, and what "Restore defaults" brings back.
pub fn default_tiles() -> Vec<Tile> {
    [("YouTube", "https://www.youtube.com/"), ("Gmail", "https://mail.google.com/")].map(|(t, u)| Tile { title: t.into(), url: u.into() }).into()
}

/// A tile from what was typed: the address must be http or https (a bare "example.com" gets
/// https://), the title loses control and bidi characters and is cut to 40 characters; an empty
/// title becomes the host.
pub fn make_tile(title: &str, address: &str) -> Result<Tile, String> {
    let raw = address.trim();
    if raw.len() > crate::nav::MAX_INPUT {
        return Err("address too long".into());
    }
    let full = if raw.contains("://") { raw.to_string() } else { format!("https://{raw}") };
    let url = tauri::Url::parse(&full).ok().filter(crate::nav::is_web_url).ok_or("only http and https web addresses")?;
    let host = url.host_str().unwrap_or_default().trim_start_matches("www.").to_string();
    let title: String = crate::bookmarks::clean_title(title.trim()).chars().take(MAX_TILE_TITLE).collect();
    Ok(Tile { title: if title.trim().is_empty() { host } else { title }, url: url.to_string() })
}

/// The saved tiles. No file, or a file that cannot be read or fails any check: the defaults. A
/// saved empty list stays empty (you removed them all).
pub fn tiles(dir: &Path) -> Vec<Tile> {
    let saved = read_capped(&dir.join(TILES_FILE), MAX_TILES_FILE).and_then(|b| serde_json::from_slice::<Vec<Tile>>(&b).ok());
    match saved {
        Some(list) if list.len() <= MAX_TILES => {
            let checked: Option<Vec<Tile>> = list.iter().map(|t| make_tile(&t.title, &t.url).ok().filter(|m| m.url == t.url)).collect();
            checked.unwrap_or_else(default_tiles)
        }
        _ => default_tiles(),
    }
}

fn save_tiles(dir: &Path, list: &[Tile]) -> Result<(), String> {
    write_private(dir, TILES_FILE, &serde_json::to_vec(list).map_err(|_| "could not save")?)
}

// Add, remove and restore read the list and write it back: one at a time.
static TILES_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn add_tile(dir: &Path, title: &str, address: &str) -> Result<(), String> {
    let _one = TILES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let tile = make_tile(title, address)?;
    let mut list = tiles(dir);
    if list.len() >= MAX_TILES {
        return Err("that is the most shortcuts".into());
    }
    if list.iter().any(|t| t.url == tile.url) {
        return Err("that shortcut is already there".into());
    }
    list.push(tile);
    save_tiles(dir, &list)
}

/// Remove the tile with this address (the one the list showed).
pub fn remove_tile(dir: &Path, url: &str) -> Result<(), String> {
    let _one = TILES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = tiles(dir);
    list.retain(|t| t.url != url);
    save_tiles(dir, &list)
}

pub fn restore_tiles(dir: &Path) -> Result<(), String> {
    let _one = TILES_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    save_tiles(dir, &default_tiles())
}

/// Check the bytes, save them as the photo and switch to it.
pub fn save_photo(dir: &Path, bytes: &[u8]) -> Result<(), String> {
    image_type(bytes)?;
    write_private(dir, PHOTO_FILE, bytes)?;
    set_mode(dir, "photo")
}

fn data_url(mime: &str, bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(bytes.len() / 3 * 4 + 32);
    s.push_str(&format!("data:{mime};base64,"));
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// The first word of the full name ("Ali Alsaffar" gives "Ali"), cut to 40 characters.
pub fn first_name(full: &str) -> Option<String> {
    full.split_whitespace().next().map(|w| w.chars().take(40).collect())
}

/// The macOS full name of the signed-in user, first word. None on other systems.
pub fn user_first_name() -> Option<String> {
    #[cfg(target_os = "macos")]
    return first_name(&objc2_foundation::NSFullUserName().to_string());
    #[cfg(not(target_os = "macos"))]
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        v.extend(b"IHDR");
        v.extend(w.to_be_bytes());
        v.extend(h.to_be_bytes());
        v
    }
    // SOI, an APP0 segment, a DHT (C4, must be skipped), then SOF0.
    fn jpeg(w: u16, h: u16) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0, 0xFF, 0xC4, 0, 3, 0, 0xFF, 0xC0, 0, 11, 8];
        v.extend(h.to_be_bytes());
        v.extend(w.to_be_bytes());
        v.extend([1, 1, 0x11, 0]);
        v
    }
    fn webp_lossy(w: u16, h: u16) -> Vec<u8> {
        let mut v = b"RIFF\x20\0\0\0WEBPVP8 \x14\0\0\0\0\0\0\x9D\x01\x2A".to_vec();
        v.extend(w.to_le_bytes());
        v.extend(h.to_le_bytes());
        v
    }
    fn webp_lossless(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x20\0\0\0WEBPVP8L\x10\0\0\0\x2F".to_vec();
        v.extend(((w - 1) | (h - 1) << 14).to_le_bytes());
        v
    }
    fn webp_ext(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"RIFF\x20\0\0\0WEBPVP8X\x0A\0\0\0\0\0\0\0".to_vec();
        v.extend(&(w - 1).to_le_bytes()[..3]);
        v.extend(&(h - 1).to_le_bytes()[..3]);
        v
    }

    #[test]
    fn good_images_are_recognised_by_their_bytes() {
        assert_eq!(image_type(&png(100, 50)), Ok("image/png"));
        assert_eq!(image_type(&jpeg(100, 50)), Ok("image/jpeg"));
        assert_eq!(image_type(&webp_lossy(100, 50)), Ok("image/webp"));
        assert_eq!(image_type(&webp_lossless(100, 50)), Ok("image/webp"));
        assert_eq!(image_type(&webp_ext(100, 50)), Ok("image/webp"));
        assert_eq!(dimensions(&jpeg(640, 480), "image/jpeg"), Some((640, 480)));
        assert_eq!(dimensions(&webp_lossless(321, 123), "image/webp"), Some((321, 123)));
        assert_eq!(dimensions(&webp_ext(321, 123), "image/webp"), Some((321, 123)));
    }

    #[test]
    fn missing_truncated_or_huge_headers_are_refused() {
        assert!(image_type(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).is_err(), "signature only");
        assert!(image_type(&png(100, 50)[..20]).is_err());
        assert!(image_type(&jpeg(100, 50)[..15]).is_err());
        assert!(image_type(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 4, 0, 0]).is_err(), "no frame header");
        assert!(image_type(&webp_lossy(100, 50)[..28]).is_err());
        assert!(image_type(&webp_lossless(100, 50)[..23]).is_err());
        assert!(image_type(&webp_ext(100, 50)[..28]).is_err());
        for bad in [png(0, 10), png(10, 0), png(9000, 10), png(10, 9000), png(8000, 8000)] {
            assert!(image_type(&bad).is_err());
        }
        assert!(image_type(&jpeg(9000, 10)).is_err());
        assert!(image_type(&jpeg(8000, 8000)).is_err());
        assert!(image_type(&webp_lossless(8000, 8000)).is_err());
        assert!(image_type(&png(8192, 4882)).is_ok(), "just under 40 MP");
    }

    #[test]
    fn bad_bytes_and_wrong_sizes_are_refused() {
        assert!(image_type(b"").is_err());
        assert!(image_type(b"<svg xmlns='http://www.w3.org/2000/svg'/>").is_err());
        assert!(image_type(b"GIF89a....").is_err());
        assert!(image_type(b"RIFF\x10\0\0\0WAVEfmt ").is_err());
        let mut big = png(10, 10);
        big.resize(MAX_PHOTO, 0);
        assert!(image_type(&big).is_ok(), "exactly 15 MB passes");
        big.push(0);
        assert!(image_type(&big).is_err(), "one byte over fails");
    }

    #[test]
    fn data_url_is_base64() {
        assert_eq!(data_url("image/png", b"Man"), "data:image/png;base64,TWFu");
        assert_eq!(data_url("image/png", b"Ma"), "data:image/png;base64,TWE=");
        assert_eq!(data_url("image/png", b"M"), "data:image/png;base64,TQ==");
    }

    #[test]
    fn photo_and_mode_round_trip() {
        let dir = std::env::temp_dir().join(format!("iron-home-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(get(&dir).mode, "auto");
        assert!(set_mode(&dir, "sepia").is_err());
        set_mode(&dir, "photo").unwrap();
        assert_eq!(get(&dir).mode, "auto", "photo without a saved photo falls back");
        assert!(save_photo(&dir, b"not an image").is_err());
        save_photo(&dir, &jpeg(10, 10)).unwrap();
        let b = get(&dir);
        assert!((b.mode.as_str(), b.has_photo, b.photo.is_some()) == ("photo", true, true));
        set_mode(&dir, "dark").unwrap();
        let b = get(&dir);
        assert!((b.mode.as_str(), b.has_photo, b.photo.is_none()) == ("dark", true, true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_link_at_the_temp_name_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("iron-home-link-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, b"keep").unwrap();
        std::os::unix::fs::symlink(&victim, dir.join(format!("{MODE_FILE}.tmp"))).unwrap();
        set_mode(&dir, "dark").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(get(&dir).mode, "dark");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn first_name_is_the_first_word() {
        assert_eq!(first_name("Ali Alsaffar").as_deref(), Some("Ali"));
        assert_eq!(first_name("  Ali  ").as_deref(), Some("Ali"));
        assert_eq!(first_name("   "), None);
        assert_eq!(first_name(&"x".repeat(100)).unwrap().len(), 40);
    }

    #[test]
    fn tile_addresses_are_web_only() {
        let ok = make_tile("  My site ", "example.com/a?b=1").unwrap();
        assert_eq!((ok.title.as_str(), ok.url.as_str()), ("My site", "https://example.com/a?b=1"));
        assert_eq!(make_tile("", "http://www.Example.com").unwrap().title, "example.com", "empty title is the host");
        assert_eq!(make_tile(&"x".repeat(100), "https://a.test/").unwrap().title.len(), 40);
        assert_eq!(make_tile("a\u{202e}b\u{7}c", "https://a.test/").unwrap().title, "abc", "bidi and control dropped");
        let long = format!("https://e.com/{}", "a".repeat(5000));
        for bad in ["", "   ", "javascript:alert(1)", "file:///etc/passwd", "data:text/html,hi", "ftp://a.test/", "about:blank", "tauri://localhost/", "http://tauri.localhost/", "https://", "not a url at all", long.as_str()] {
            assert!(make_tile("t", bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn tiles_add_remove_restore() {
        let dir = std::env::temp_dir().join(format!("iron-home-tiles-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(tiles(&dir), default_tiles(), "no file: defaults");
        add_tile(&dir, "Rust", "rust-lang.org").unwrap();
        assert_eq!(tiles(&dir).len(), 3);
        assert!(add_tile(&dir, "Again", "https://rust-lang.org/").is_err(), "same address twice");
        assert!(add_tile(&dir, "Bad", "javascript:alert(1)").is_err());
        remove_tile(&dir, "https://www.youtube.com/").unwrap();
        assert_eq!(tiles(&dir).iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["Gmail", "Rust"]);
        for t in tiles(&dir) {
            remove_tile(&dir, &t.url).unwrap();
        }
        assert!(tiles(&dir).is_empty(), "removing all stays empty");
        restore_tiles(&dir).unwrap();
        assert_eq!(tiles(&dir), default_tiles());
        for n in 0..MAX_TILES {
            let _ = add_tile(&dir, "", &format!("https://s{n}.test/"));
        }
        assert_eq!(tiles(&dir).len(), MAX_TILES);
        assert!(add_tile(&dir, "", "https://one-more.test/").is_err(), "at most 16");
        // A damaged or tampered file is not trusted: defaults come back.
        std::fs::write(dir.join(TILES_FILE), br#"[{"title":"x","url":"javascript:alert(1)"}]"#).unwrap();
        assert_eq!(tiles(&dir), default_tiles());
        std::fs::write(dir.join(TILES_FILE), b"not json").unwrap();
        assert_eq!(tiles(&dir), default_tiles());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
