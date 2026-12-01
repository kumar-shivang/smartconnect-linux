# Icons and class for the stream windows

## What
Every stream window (app streams, the whole-screen mirror, Mobile desktop, Virtual phone) showed the shell's generic gear
icon in the dock, named "GStreamer". Now an app stream shows the streamed app's own icon, the three views have drawn
icons, and an app without an icon gets the Smart Connect icon. Their names come from the launcher the viewer writes (see How).

## How
- `mirror/src/winicon.rs`: `icon_for(pkg, cache_dir)` returns the icon for a service-15 package: `mirror`, `desktop`,
  `mobile` get the drawn PNGs embedded from `mirror/icons/` (made by `make_icons.py`, same style as the project logo);
  an app gets `<pkg>.png` (saved from the stream invite by `icons::harvest`), else the first `<pkg>_….png` of the icon
  download (`<userId>_<pkg>_….png` for other users), else the drawn app icon. `decode` reads any PNG colour type with the
  `png` crate (already in the lock file via the GUI's dependencies), refuses files over 2 MiB or 2048 px a side (they
  come from the phone), and averages icons above 256 px down. `Icon::property` is the `_NET_WM_ICON` value.
- `winicon::window_class` (`smartconnect.stream.<pkg lowercased>`), `launcher_text`, `write_launcher` (atomic, only when
  the content changed, mtime touched when it did not), `exec_line` (the command that starts the same stream; the Virtual
  phone opens the app), `icon_file` (the app's PNG, else the drawn icon written to `~/.cache/smartconnect-linux/window-icons`),
  `prune_launchers` (marked launchers unused for 90 days, at host start). Text from the phone (the app name) is flattened
  so it cannot add keys; an unsafe package name never reaches `Exec`.
- `mirror/src/main.rs`: `X11::set_icon` / `set_class`, and `Session::sync_x11_icon`, called from the tick loop. It
  writes the launcher first, and 1.5 s later (once the window is found through `window_id`) sets the icon and the class.

## What GNOME Shell 50 does (measured on a real session, with test windows)
- It ignores `_NET_WM_ICON`: a window with the property set and no launcher still shows the generic gear.
- It matches a window to a launcher by the lowercase class as the launcher's file name: a hidden `smartconnect.l1.desktop`
  matched class `smartconnect.l1`. `StartupWMClass=` in a freshly written launcher did not match, and a class with capitals
  (`dev.smartconnect.Linux`) did not match its launcher `dev.smartconnect.Linux.desktop`, which fits the shell lowercasing
  the class. A real launcher (`org.gnome.Nautilus`) matched as a control.
- Changing the class after the window is open works (no reopening), and an absolute path as `Icon=` works.
- Windows of one process that match nothing are grouped under one gear; once one matches, the rest join it. Test windows
  must therefore be separate processes.

## Why
The sinks leave `_NET_WM_ICON` unset and `WM_CLASS` at GStreamer's default, which the shell shows as the icon and name
of a window it can't match to a launcher. The viewer's existing X11 code only ran for `glimagesink` (it needs the
GL handle), so with `MIRROR_SINK=xvimagesink` nothing was ever set; the title-search path used for resizing works for
every sink, so the icon hooks into that. The phone already sends each app's icon (svc 15 `cmd 2`/`13`), so nothing new is
asked of it. The class ends in "— Phone" or "— Smart Connect" so a desktop never matches it to an installed launcher of
the same name (a phone "Telegram" must not take the PC Telegram's icon).

## Verified / not verified
Unit tests for decoding, lookup, the launcher text (including text from the phone), writing and pruning, and a test that writes
the properties to a real X11 window and reads them back. Verified on screen with test windows on GNOME Shell 50 (Dash to Dock):
launcher by file name, class changed after opening, absolute PNG icon. Not verified yet with a real stream; the Wayland-native sinks
(no X11 class) are unsupported.
