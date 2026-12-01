//! Icons for the stream windows (X11 / XWayland): `_NET_WM_ICON` pixels.
//!
//! The video sinks give their windows no icon, so a desktop shows its generic one (a gear, and the
//! class "GStreamer" as the name). An app stream shows the streamed app's own icon, which the phone
//! already sends (service 15 `cmd 2`/`cmd 13`, saved by [`crate::icons`]) or the icon download put in
//! the same cache. The phone's views (mirror, Mobile desktop, Virtual phone) and an app without an
//! icon get one of the four icons drawn for this program (`mirror/icons/make_icons.py`).

use std::io::Cursor;
use std::path::{Path, PathBuf};

const MIRROR: &[u8] = include_bytes!("../icons/mirror.png");
const DESKTOP: &[u8] = include_bytes!("../icons/desktop.png");
const PHONE: &[u8] = include_bytes!("../icons/phone.png");
const APP: &[u8] = include_bytes!("../icons/app.png");

/// Largest side of an icon we hand to the window manager; bigger phone icons are averaged down.
const MAX_SIDE: u32 = 256;
/// Limits for a PNG from the phone's cache: file size and decoded side.
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_DECODED_SIDE: u32 = 2048;

/// A decoded icon: `argb` holds `width * height` packed non-premultiplied ARGB pixels.
#[derive(Debug, PartialEq, Eq)]
pub struct Icon {
    pub width: u32,
    pub height: u32,
    pub argb: Vec<u32>,
}

impl Icon {
    /// The `_NET_WM_ICON` value: width, height, then the pixels.
    pub fn property(&self) -> Vec<u32> {
        let mut v = Vec::with_capacity(self.argb.len() + 2);
        v.push(self.width);
        v.push(self.height);
        v.extend_from_slice(&self.argb);
        v
    }
}

/// The icon of the window for service-15 package `pkg`: the phone's views get their drawn icons, an
/// app gets its own from the cache in `cache_dir` (the app-icons folder), else the drawn app icon.
pub fn icon_for(pkg: &str, cache_dir: &Path) -> Icon {
    let drawn = |bytes: &[u8]| decode(bytes).unwrap_or(Icon { width: 1, height: 1, argb: vec![0] });
    match pkg {
        "mirror" => drawn(MIRROR),
        "desktop" => drawn(DESKTOP),
        "mobile" => drawn(PHONE),
        _ => app_icon_path(cache_dir, pkg)
            .and_then(|p| read_limited(&p))
            .and_then(|bytes| decode(&bytes))
            .unwrap_or_else(|| drawn(APP)),
    }
}

/// `<pkg>.png` (the icon the phone sent with the stream invite), else the first `<pkg>_….png` of the
/// icon download (`<pkg>_<activity>.png`, also `<userId>_<pkg>_….png` for other users).
pub fn app_icon_path(dir: &Path, pkg: &str) -> Option<PathBuf> {
    if !crate::icons::safe_pkg(pkg) {
        return None;
    }
    let exact = dir.join(format!("{pkg}.png"));
    if exact.is_file() {
        return Some(exact);
    }
    let (plain, with_user) = (format!("{pkg}_"), format!("_{pkg}_"));
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            n.ends_with(".png") && (n.starts_with(&plain) || (n.contains(&with_user) && n.split('_').next().is_some_and(|u| u.chars().all(|c| c.is_ascii_digit()))))
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found.into_iter().next()
}

fn read_limited(path: &Path) -> Option<Vec<u8>> {
    if std::fs::metadata(path).ok()?.len() > MAX_FILE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// Decodes a PNG of any colour type to ARGB, averaged down to at most [`MAX_SIDE`] a side.
pub fn decode(bytes: &[u8]) -> Option<Icon> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let (w, h) = (reader.info().width, reader.info().height);
    if w == 0 || h == 0 || w > MAX_DECODED_SIDE || h > MAX_DECODED_SIDE {
        return None;
    }
    let mut buf = vec![0u8; reader.output_buffer_size()?];
    let out = reader.next_frame(&mut buf).ok()?;
    let channels = match out.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        png::ColorType::Indexed => return None,
    };
    let mut rgba = Vec::with_capacity((out.width * out.height * 4) as usize);
    for row in 0..out.height as usize {
        let line = buf.get(row * out.line_size..row * out.line_size + out.width as usize * channels)?;
        for px in line.chunks_exact(channels) {
            rgba.extend_from_slice(&match channels {
                4 => [px[0], px[1], px[2], px[3]],
                3 => [px[0], px[1], px[2], 255],
                2 => [px[0], px[0], px[0], px[1]],
                _ => [px[0], px[0], px[0], 255],
            });
        }
    }
    let (w, h, rgba) = shrink(out.width, out.height, rgba);
    let argb = rgba.chunks_exact(4).map(|p| (u32::from(p[3]) << 24) | (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2])).collect();
    Some(Icon { width: w, height: h, argb })
}

/// Averages whole blocks of pixels (weighted by alpha) until the longer side is at most `MAX_SIDE`.
fn shrink(w: u32, h: u32, rgba: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let f = w.max(h).div_ceil(MAX_SIDE);
    if f <= 1 {
        return (w, h, rgba);
    }
    let (nw, nh) = ((w / f).max(1), (h / f).max(1));
    let mut out = Vec::with_capacity((nw * nh * 4) as usize);
    for y in 0..nh {
        for x in 0..nw {
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for dy in 0..f {
                for dx in 0..f {
                    let (sx, sy) = ((x * f + dx).min(w - 1), (y * f + dy).min(h - 1));
                    let p = &rgba[((sy * w + sx) * 4) as usize..][..4];
                    let al = u64::from(p[3]);
                    r += u64::from(p[0]) * al;
                    g += u64::from(p[1]) * al;
                    b += u64::from(p[2]) * al;
                    a += al;
                    n += 1;
                }
            }
            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                out.extend_from_slice(&[(r / a) as u8, (g / a) as u8, (b / a) as u8, (a / n) as u8]);
            }
        }
    }
    (nw, nh, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32, color: png::ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, w, h);
        enc.set_color(color);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().unwrap().write_image_data(data).unwrap();
        out
    }

    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sc-winicon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_drawn_icons_decode_and_keep_transparent_corners() {
        for bytes in [MIRROR, DESKTOP, PHONE, APP] {
            let i = decode(bytes).expect("embedded icon decodes");
            assert_eq!((i.width, i.height, i.argb.len()), (256, 256, 256 * 256));
            assert_eq!(i.argb[0] >> 24, 0, "the rounded corner is transparent");
            assert_eq!(i.argb[128 * 256 + 128] >> 24, 255, "the middle is opaque");
        }
    }

    #[test]
    fn the_property_is_width_height_then_pixels() {
        let i = Icon { width: 2, height: 1, argb: vec![0xff112233, 0x80445566] };
        assert_eq!(i.property(), vec![2, 1, 0xff112233, 0x80445566]);
    }

    #[test]
    fn every_png_colour_type_becomes_argb() {
        let rgba = decode(&png_bytes(1, 1, png::ColorType::Rgba, &[10, 20, 30, 128])).unwrap();
        assert_eq!(rgba.argb, vec![0x800a141e]);
        let rgb = decode(&png_bytes(1, 1, png::ColorType::Rgb, &[1, 2, 3])).unwrap();
        assert_eq!(rgb.argb, vec![0xff010203]);
        let ga = decode(&png_bytes(1, 1, png::ColorType::GrayscaleAlpha, &[50, 200])).unwrap();
        assert_eq!(ga.argb, vec![0xc8323232]);
        let g = decode(&png_bytes(1, 1, png::ColorType::Grayscale, &[9])).unwrap();
        assert_eq!(g.argb, vec![0xff090909]);
    }

    #[test]
    fn big_icons_are_averaged_down_and_junk_is_refused() {
        let big = png_bytes(512, 512, png::ColorType::Rgba, &vec![100u8; 512 * 512 * 4]);
        let i = decode(&big).unwrap();
        assert_eq!((i.width, i.height), (256, 256));
        assert_eq!(i.argb[0], 0x64646464, "a flat colour stays the same after averaging");
        assert!(decode(b"not a png").is_none());
        assert!(decode(&[]).is_none());
        let huge = png_bytes(2049, 1, png::ColorType::Grayscale, &vec![0u8; 2049]);
        assert!(decode(&huge).is_none(), "refuses sides above the limit");
    }

    #[test]
    fn an_app_gets_its_cached_icon_else_the_drawn_one() {
        let dir = temp_dir("lookup");
        // Nothing cached: the drawn app icon.
        assert_eq!(icon_for("com.example.app", &dir), decode(APP).unwrap());
        // The exact file wins over the download's `<pkg>_<activity>.png`.
        let red = png_bytes(1, 1, png::ColorType::Rgb, &[255, 0, 0]);
        let blue = png_bytes(1, 1, png::ColorType::Rgb, &[0, 0, 255]);
        std::fs::write(dir.join("com.example.app_com.example.app.Main.png"), &blue).unwrap();
        assert_eq!(icon_for("com.example.app", &dir).argb, vec![0xff0000ff], "the download's file is used");
        std::fs::write(dir.join("com.example.app.png"), &red).unwrap();
        assert_eq!(icon_for("com.example.app", &dir).argb, vec![0xffff0000], "the stream invite's icon wins");
        // A longer package name is not mistaken for a prefix match.
        assert!(app_icon_path(&dir, "com.example").is_none());
        // A broken file falls back instead of failing.
        std::fs::write(dir.join("com.example.bad.png"), b"junk").unwrap();
        assert_eq!(icon_for("com.example.bad", &dir), decode(APP).unwrap());
        // A package name from the phone that could leave the folder is never looked up.
        assert!(app_icon_path(&dir, "../etc/passwd").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_phones_views_have_their_own_icons() {
        let dir = temp_dir("views");
        let (m, d, p, a) = (icon_for("mirror", &dir), icon_for("desktop", &dir), icon_for("mobile", &dir), icon_for("any.app", &dir));
        assert_eq!(m, decode(MIRROR).unwrap());
        assert_eq!(d, decode(DESKTOP).unwrap());
        assert_eq!(p, decode(PHONE).unwrap());
        assert_ne!(m, d);
        assert_ne!(d, p);
        assert_ne!(p, a);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
