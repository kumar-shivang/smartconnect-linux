//! Icons and launchers for the stream windows (X11 / XWayland).
//!
//! The video sinks give their windows no icon, so a desktop shows its generic one (a gear, and the
//! class "GStreamer" as the name). An app stream shows the streamed app's own icon, which the phone
//! already sends (service 15 `cmd 2`/`cmd 13`, saved by [`crate::icons`]) or the icon download put in
//! the same cache. The phone's views (mirror, Mobile desktop, Virtual phone) and an app without an
//! icon get one of the four icons drawn for this program (`mirror/icons/make_icons.py`).
//!
//! Two things carry it to the desktop. `_NET_WM_ICON` (an [`Icon`]) is what KDE, XFCE and most
//! window managers show. GNOME Shell ignores it for windows that have no launcher, and matches a
//! window to a launcher whose file name is the window's lowercase class; so each stream also gets a
//! hidden launcher `smartconnect.stream.<key>.desktop` in the user's applications folder, with the
//! app's name and icon, and the window's class is set to that name (verified on GNOME Shell 50).

use std::io::Cursor;
use std::path::{Path, PathBuf};

use smartconnect_i18n::tr;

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

/// The window class of a stream, which is also its launcher's file name (without `.desktop`):
/// lowercase, because GNOME Shell lowercases a window's class before it looks for a launcher.
pub fn window_class(pkg: &str) -> String {
    let key: String = pkg.chars().map(|c| c.to_ascii_lowercase()).filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')).collect();
    format!("smartconnect.stream.{}", if key.is_empty() { "app" } else { &key })
}

/// `$XDG_DATA_HOME/applications` (default `~/.local/share/applications`).
pub fn launcher_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"))
        .join("applications")
}

/// Where the drawn icons are written so a launcher can point at a file: `<cache>/window-icons`.
pub fn drawn_icon_dir() -> PathBuf {
    crate::icons::icon_cache_dir().parent().map(|p| p.join("window-icons")).unwrap_or_else(|| PathBuf::from("window-icons"))
}

/// The file the launcher's `Icon=` names: the app's own PNG from the cache when it has one, else the
/// drawn icon for `pkg` written to `drawn_dir` (not rewritten when it is already there).
pub fn icon_file(pkg: &str, cache_dir: &Path, drawn_dir: &Path) -> Option<PathBuf> {
    if let Some(p) = app_icon_path(cache_dir, pkg).filter(|p| !p.to_string_lossy().chars().any(char::is_control) && std::fs::metadata(p).is_ok_and(|m| m.len() <= MAX_FILE_BYTES)) {
        return Some(p);
    }
    let (name, bytes) = match pkg {
        "mirror" => ("mirror", MIRROR),
        "desktop" => ("desktop", DESKTOP),
        "mobile" => ("phone", PHONE),
        _ => ("app", APP),
    };
    let path = drawn_dir.join(format!("{name}.png"));
    if std::fs::read(&path).ok().as_deref() != Some(bytes) {
        std::fs::create_dir_all(drawn_dir).ok()?;
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path)
}

/// A value for a desktop entry from text that came from the phone: no control characters (a line
/// break would start a new key), no backslashes, at most 80 characters.
fn clean(text: &str) -> String {
    let s: String = text.chars().map(|c| if c.is_control() || c == '\\' { ' ' } else { c }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s: String = s.chars().take(80).collect();
    if s.is_empty() { "Smart Connect".to_owned() } else { s }
}

/// Whether `p` can go into a launcher's `Exec=` as it is: an existing absolute file whose path needs no
/// quoting.
fn usable_program(p: &Path) -> bool {
    p.is_absolute() && p.is_file() && p.to_string_lossy().chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '+' | '-'))
}

/// The absolute path of this program for a launcher's `Exec=`. GNOME Shell drops a launcher whose
/// program it cannot find, and its `$PATH` has no `~/.local/bin`, so a bare program name never matches
/// (measured: the same launcher matched with the absolute path and showed a gear with the bare name). Linux
/// appends " (deleted)" to the running program's path once the file was replaced (an update while the host
/// runs), which is cleaned off; else the program is looked up on `$PATH`.
pub fn program_path(current: Option<PathBuf>, path_var: Option<std::ffi::OsString>) -> Option<PathBuf> {
    let cleaned = current.map(|p| {
        let s = p.to_string_lossy().into_owned();
        PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s))
    });
    cleaned.filter(|p| usable_program(p)).or_else(|| {
        std::env::split_paths(&path_var?).map(|d| d.join("smartconnect-mirror")).find(|p| usable_program(p))
    })
}

/// The `Exec=` line for a stream's launcher: `exe` (an absolute program path, see [`program_path`]) with the
/// arguments that start the same stream, or the Smart Connect app next to it for the Virtual phone (which
/// has no command line of its own).
pub fn exec_line(pkg: &str, exe: &Path) -> String {
    let me = exe.to_string_lossy().into_owned();
    match pkg {
        "mirror" => me,
        "desktop" => format!("{me} --desktop"),
        "mobile" => {
            let gui = exe.with_file_name("smartconnect-gui");
            if usable_program(&gui) { gui.to_string_lossy().into_owned() } else { me }
        }
        p if crate::icons::safe_pkg(p) => format!("{me} --app {p}"),
        _ => me,
    }
}

/// The launcher file: hidden from menus, only there so the shell names and draws the window.
pub fn launcher_text(name: &str, exec: &str, icon: &Path) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={}\nComment={}\nExec={exec}\nIcon={}\nTerminal=false\nNoDisplay=true\nStartupNotify=false\nX-SmartConnect-Stream=true\n",
        clean(name),
        tr!("A phone app or screen shown by Smart Connect"),
        icon.display()
    )
}

/// Writes `<dir>/<class>.desktop` when its content differs (through a temporary file and a rename, so
/// the shell never reads half of it), and marks it as used now. Returns whether it was written.
pub fn write_launcher(dir: &Path, class: &str, text: &str) -> std::io::Result<bool> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{class}.desktop"));
    if std::fs::read_to_string(&path).ok().as_deref() == Some(text) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
        return Ok(false);
    }
    let tmp = dir.join(format!(".{class}.desktop.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    Ok(true)
}

/// Removes launchers of ours (`smartconnect.stream.*.desktop` that carry our marker) not used for `max_age`.
pub fn prune_launchers(dir: &Path, max_age: std::time::Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("smartconnect.stream.") && name.ends_with(".desktop")) {
            continue;
        }
        let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > max_age);
        let ours = std::fs::read_to_string(e.path()).is_ok_and(|t| t.contains("X-SmartConnect-Stream=true"));
        if old && ours && std::fs::remove_file(e.path()).is_ok() {
            removed += 1;
        }
    }
    removed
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
    fn the_class_is_a_lowercase_launcher_name() {
        assert_eq!(window_class("com.WhatsApp"), "smartconnect.stream.com.whatsapp");
        assert_eq!(window_class("mirror"), "smartconnect.stream.mirror");
        assert_eq!(window_class("../x y"), "smartconnect.stream...xy", "only [a-z0-9._-] stay");
        assert_eq!(window_class(""), "smartconnect.stream.app");
    }

    #[test]
    fn text_from_the_phone_cannot_add_keys_to_the_launcher() {
        let evil = "WhatsApp\nExec=/bin/evil\r\nIcon=x\\n";
        let t = launcher_text(evil, "smartconnect-mirror --app a.b", Path::new("/c/a.png"));
        assert_eq!(t.lines().filter(|l| l.starts_with("Exec=")).count(), 1, "one Exec line only: {t}");
        assert_eq!(t.lines().filter(|l| l.starts_with("Name=")).count(), 1);
        assert!(t.contains("Name=WhatsApp Exec=/bin/evil Icon=x n"), "the text is flattened: {t}");
        assert!(t.contains("NoDisplay=true") && t.contains("X-SmartConnect-Stream=true") && t.contains("Icon=/c/a.png"));
        assert!(launcher_text("   ", "x", Path::new("/i.png")).contains("Name=Smart Connect"));
        assert!(launcher_text(&"a".repeat(500), "x", Path::new("/i.png")).lines().find(|l| l.starts_with("Name=")).unwrap().len() <= 85);
    }

    #[test]
    fn launchers_start_the_same_stream_again() {
        let exe = Path::new("/home/u/.local/bin/smartconnect-mirror");
        assert_eq!(exec_line("mirror", exe), "/home/u/.local/bin/smartconnect-mirror");
        assert_eq!(exec_line("desktop", exe), "/home/u/.local/bin/smartconnect-mirror --desktop");
        assert_eq!(exec_line("com.whatsapp", exe), "/home/u/.local/bin/smartconnect-mirror --app com.whatsapp");
        assert_eq!(exec_line("bad pkg;rm", exe), "/home/u/.local/bin/smartconnect-mirror", "an unsafe package name is never put on the command line");
        // The Virtual phone opens the app next to the program when there is one, else the program itself.
        assert_eq!(exec_line("mobile", exe), "/home/u/.local/bin/smartconnect-mirror");
        let dir = temp_dir("execgui");
        std::fs::write(dir.join("smartconnect-mirror"), b"x").unwrap();
        std::fs::write(dir.join("smartconnect-gui"), b"x").unwrap();
        assert_eq!(exec_line("mobile", &dir.join("smartconnect-mirror")), dir.join("smartconnect-gui").to_string_lossy());
        let _ = std::fs::remove_dir_all(&dir);
        // Never a bare name: the shell cannot find it on its own $PATH and drops the launcher.
        for pkg in ["mirror", "desktop", "mobile", "com.example.app", "bad pkg"] {
            assert!(exec_line(pkg, exe).starts_with('/'), "{pkg}");
        }
    }

    #[test]
    fn the_program_path_is_absolute_even_after_the_file_was_replaced() {
        let dir = temp_dir("prog");
        let bin = dir.join("smartconnect-mirror");
        std::fs::write(&bin, b"x").unwrap();
        // The running path of a program whose file was replaced carries " (deleted)".
        let deleted = PathBuf::from(format!("{} (deleted)", bin.display()));
        assert_eq!(program_path(Some(deleted), None), Some(bin.clone()), "the suffix is cleaned off");
        assert_eq!(program_path(Some(bin.clone()), None), Some(bin.clone()));
        // A path that is gone falls back to $PATH.
        let gone = PathBuf::from("/nonexistent/dir/smartconnect-mirror (deleted)");
        let path_var = std::env::join_paths([Path::new("/also/not/here"), dir.as_path()]).unwrap();
        assert_eq!(program_path(Some(gone.clone()), Some(path_var)), Some(bin.clone()), "found on PATH");
        assert_eq!(program_path(Some(gone), Some("/nope".into())), None, "not found anywhere: no launcher");
        assert_eq!(program_path(None, None), None);
        // A path that would need quoting is not used.
        let spaced = temp_dir("with space");
        std::fs::write(spaced.join("smartconnect-mirror"), b"x").unwrap();
        assert_eq!(program_path(Some(spaced.join("smartconnect-mirror")), None), None);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&spaced);
    }

    #[test]
    fn the_icon_file_is_the_apps_own_or_a_drawn_one_on_disk() {
        let cache = temp_dir("icfc");
        let drawn = temp_dir("icfd");
        let png = png_bytes(1, 1, png::ColorType::Rgb, &[1, 2, 3]);
        std::fs::write(cache.join("com.example.app.png"), &png).unwrap();
        assert_eq!(icon_file("com.example.app", &cache, &drawn), Some(cache.join("com.example.app.png")));
        let none = icon_file("other.app", &cache, &drawn).unwrap();
        assert_eq!(none, drawn.join("app.png"));
        assert_eq!(std::fs::read(&none).unwrap(), APP, "the drawn icon is written out for the launcher");
        assert_eq!(icon_file("mobile", &cache, &drawn), Some(drawn.join("phone.png")));
        assert_eq!(icon_file("mirror", &cache, &drawn), Some(drawn.join("mirror.png")));
        let _ = std::fs::remove_dir_all(&cache);
        let _ = std::fs::remove_dir_all(&drawn);
    }

    #[test]
    fn a_launcher_is_written_once_updated_on_change_and_pruned_when_old() {
        let dir = temp_dir("launch");
        let class = window_class("com.example.app");
        assert!(write_launcher(&dir, &class, "A\nX-SmartConnect-Stream=true\n").unwrap(), "first write");
        assert!(!write_launcher(&dir, &class, "A\nX-SmartConnect-Stream=true\n").unwrap(), "same content: nothing written");
        assert!(write_launcher(&dir, &class, "B\nX-SmartConnect-Stream=true\n").unwrap(), "changed content is rewritten");
        assert_eq!(std::fs::read_to_string(dir.join(format!("{class}.desktop"))).unwrap(), "B\nX-SmartConnect-Stream=true\n");
        assert!(std::fs::read_dir(&dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp")), "no temporary file is left");
        // Pruning: only our marked, old launchers go.
        std::fs::write(dir.join("smartconnect.stream.other.desktop"), "no marker here\n").unwrap();
        std::fs::write(dir.join("dev.smartconnect.Linux.desktop"), "X-SmartConnect-Stream=true\n").unwrap();
        assert_eq!(prune_launchers(&dir, std::time::Duration::from_secs(3600)), 0, "nothing is old yet");
        std::thread::sleep(std::time::Duration::from_millis(30));
        assert_eq!(prune_launchers(&dir, std::time::Duration::from_millis(5)), 1, "only the marked stream launcher");
        assert!(dir.join("smartconnect.stream.other.desktop").exists() && dir.join("dev.smartconnect.Linux.desktop").exists());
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
