//! Tray icons drawn by the app, for tray hosts that don't recolour symbolic icons.
//!
//! A StatusNotifierItem normally sends an icon *name* and the panel tints the `-symbolic` icon to
//! match itself. Deepin's tray paints the theme's file as it is, and that file is dark, so the icon
//! disappears on a dark panel. There we send pixels instead, in the panel's foreground colour.

use adw::prelude::*;
use gtk::{gdk, graphene, gsk};

/// Pixel sizes sent to the host, which picks the nearest one for its scale.
const SIZES: [i32; 5] = [16, 24, 32, 48, 64];

/// Whether this desktop's tray paints icon names without recolouring them.
pub fn needed() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| is_deepin(&desktop))
}

/// `XDG_CURRENT_DESKTOP` is a colon-separated list; Deepin has used both names.
fn is_deepin(desktop: &str) -> bool {
    desktop.split(':').any(|d| d.eq_ignore_ascii_case("DDE") || d.eq_ignore_ascii_case("Deepin"))
}

/// The symbolic icon `name` in white (`dark` panel) or black, at every size in [`SIZES`]. Empty when
/// it can't be drawn; the caller then falls back to the name. GTK main thread only.
pub fn render(name: &str, dark: bool) -> Vec<ksni::Icon> {
    let Some(display) = gdk::Display::default() else { return Vec::new() };
    let renderer = gsk::CairoRenderer::new();
    if let Err(e) = renderer.realize_for_display(&display) {
        eprintln!("smartconnect-gui: can't draw the tray icon: {e}");
        return Vec::new();
    }
    let theme = gtk::IconTheme::for_display(&display);
    let color = if dark { gdk::RGBA::WHITE } else { gdk::RGBA::BLACK };
    let icons = SIZES.iter().filter_map(|&size| draw(&theme, &renderer, name, size, color)).collect();
    renderer.unrealize();
    icons
}

fn draw(theme: &gtk::IconTheme, renderer: &gsk::CairoRenderer, name: &str, size: i32, color: gdk::RGBA) -> Option<ksni::Icon> {
    let icon = theme.lookup_icon(name, &[], size, 1, gtk::TextDirection::None, gtk::IconLookupFlags::FORCE_SYMBOLIC);
    let snapshot = gtk::Snapshot::new();
    // Foreground, error, warning, success: one colour for all, as a panel would.
    icon.snapshot_symbolic(&snapshot, size.into(), size.into(), &[color; 4]);
    let area = graphene::Rect::new(0.0, 0.0, size as f32, size as f32);
    let texture = renderer.render_texture(snapshot.to_node()?, Some(&area));

    // StatusNotifierItem wants ARGB32 in network byte order, not premultiplied.
    let mut downloader = gdk::TextureDownloader::new(&texture);
    downloader.set_format(gdk::MemoryFormat::A8r8g8b8);
    let (bytes, stride) = downloader.download_bytes();
    let row = size as usize * 4;
    let data = bytes.chunks(stride).take(size as usize).flat_map(|line| &line[..row]).copied().collect();
    Some(ksni::Icon { width: size, height: size, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_deepin_gets_drawn_icons() {
        for desktop in ["DDE", "Deepin", "deepin", "Deepin:GNOME"] {
            assert!(is_deepin(desktop), "{desktop}");
        }
        for desktop in ["", "KDE", "GNOME", "niri", "Hyprland", "ubuntu:GNOME"] {
            assert!(!is_deepin(desktop), "{desktop}");
        }
    }

    /// Needs a display: `xvfb-run cargo test -p smartconnect-gui -- --ignored drawn_icon`.
    #[test]
    #[ignore = "needs a display"]
    fn drawn_icon_has_the_panel_foreground_colour() {
        gtk::init().unwrap();
        for name in ["phone-symbolic", "content-loading-symbolic", "network-offline-symbolic"] {
            for (dark, level) in [(true, 255), (false, 0)] {
                let icons = render(name, dark);
                assert_eq!(icons.iter().map(|i| i.width).collect::<Vec<_>>(), SIZES);
                for icon in icons {
                    assert_eq!(icon.data.len(), (icon.width * icon.height * 4) as usize);
                    let visible: Vec<_> = icon.data.chunks(4).filter(|argb| argb[0] > 128).collect();
                    assert!(!visible.is_empty(), "{name} {}: nothing drawn", icon.width);
                    assert!(
                        visible.iter().all(|argb| argb[1..].iter().all(|c| c.abs_diff(level) <= 2)),
                        "{name} {}: wrong colour, dark={dark}",
                        icon.width
                    );
                }
            }
        }
    }
}
