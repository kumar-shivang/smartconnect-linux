# Icons and class for the stream windows

## What
Every stream window (app streams, the whole-screen mirror, Mobile desktop, Virtual phone) showed the shell's generic gear
icon in the dock, named "GStreamer". Now an app stream shows the streamed app's own icon, the three views have drawn
icons, and an app without an icon gets the Smart Connect icon. The window class is the window title.

## How
- `mirror/src/winicon.rs`: `icon_for(pkg, cache_dir)` returns the icon for a service-15 package: `mirror`, `desktop`,
  `mobile` get the drawn PNGs embedded from `mirror/icons/` (made by `make_icons.py`, same style as the project logo);
  an app gets `<pkg>.png` (saved from the stream invite by `icons::harvest`), else the first `<pkg>_….png` of the icon
  download (`<userId>_<pkg>_….png` for other users), else the drawn app icon. `decode` reads any PNG colour type with the
  `png` crate (already in the lock file via the GUI's dependencies), refuses files over 2 MiB or 2048 px a side (they
  come from the phone), and averages icons above 256 px down. `Icon::property` is the `_NET_WM_ICON` value.
- `mirror/src/main.rs`: `X11::set_icon` / `set_class`, and `Session::sync_x11_icon`, called from the tick loop next
  to the title sync. It finds the window through `window_id` (the GL handle, else a title search) and sets the icon once
  per window and the class again when the title changes.

## Why
The sinks leave `_NET_WM_ICON` unset and `WM_CLASS` at GStreamer's default, which the shell shows as the icon and name
of a window it can't match to a launcher. The viewer's existing X11 code only ran for `glimagesink` (it needs the
GL handle), so with `MIRROR_SINK=xvimagesink` nothing was ever set; the title-search path used for resizing works for
every sink, so the icon hooks into that. The phone already sends each app's icon (svc 15 `cmd 2`/`13`), so nothing new is
asked of it. The class ends in "— Phone" or "— Smart Connect" so a desktop never matches it to an installed launcher of
the same name (a phone "Telegram" must not take the PC Telegram's icon).

## Verified / not verified
Unit tests for decoding, lookup and the property format, and a test that writes both properties to a real X11 window and
reads them back. Not verified on screen: that the GNOME dock shows the icon and name for these windows, and the Wayland-native sinks
(no X11 properties; unsupported).
