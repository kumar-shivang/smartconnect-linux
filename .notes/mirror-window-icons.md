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

## Two things that broke the first real streams
- **Mutter wraps a window in a frame with the same title.** The client window (what the sink draws in, and what the shell
  tracks) is the frame's child. A title search that takes the deepest match can still return the frame for a moment, while the
  client is not parented under it yet, and the answer was cached; the class then went to the frame and the shell never saw it.
  `X11::find_window` now reads `_NET_CLIENT_LIST` (client windows only, never frames) when the manager sets it, and falls back
  to the tree search only for managers without it. It also fixes resize and key-focus, which use the same lookup.
- **Every window of the host process needs its own class.** The shell puts a window that matches no launcher under the
  app of a sibling window of the same process that does match; so with WhatsApp matched, an unmatched YouTube window
  also showed WhatsApp's icon. `sync_x11_icon` therefore sets each window's class, and re-checks it on every tick: the
  sinks write their own class again when the title changes (the first string of their class is the title), which
  would silently undo it. It logs `window <id>: class set to …` when it sets it (and "the sink had changed it" when it re-sets).

## The launcher's `Exec=` must be an absolute path to a program that exists
GNOME Shell drops a launcher whose program it cannot find, and its `$PATH` has no `~/.local/bin`. With `Exec=smartconnect-mirror …`
(a bare name) the launcher never matched; the identical launcher with the absolute path did (measured with test windows, and
with the real launchers patched by hand). This hid in two ways: the first experiments used a bare name and looked like "launchers
do not match", and after an update replaced the binary while the host ran, `current_exe()` returned ".../smartconnect-mirror
(deleted)", which the viewer then replaced with a bare name and rewrote the working launchers, so icons that had worked turned
into gears. `winicon::program_path` cleans the " (deleted)" suffix, falls back to the program on `$PATH` (as an absolute path), and
never returns a bare name; when nothing is found no launcher is written (and the viewer logs it).

## Other desktops (KDE, and a window manager that does not list the window)
- Besides the class, `X11::set_app_id` writes `_KDE_NET_WM_DESKTOP_FILE` (Plasma's task manager matches a window to the launcher named
  there before it tries anything else) and `_GTK_APPLICATION_ID` (GNOME Shell's first strategy) with the launcher's name, and
  `_NET_WM_ICON` is still set. Written from how Plasma matches windows; not tried on KDE (there is none here). The launcher goes
  in `~/.local/share/applications` for both desktops.
- `find_window` reads `_NET_CLIENT_LIST` only for the first 8 s of a session (`TREE_SEARCH_AFTER`), then also falls back to the
  tree search: a manager that publishes the list but never lists this window would otherwise leave the window unfindable forever, which
  would also break resize and key focus (they use the same lookup). Within the first seconds the list alone decides, so a manager's
  frame can't be picked.

## Why
The sinks leave `_NET_WM_ICON` unset and `WM_CLASS` at GStreamer's default, which the shell shows as the icon and name
of a window it can't match to a launcher. The viewer's existing X11 code only ran for `glimagesink` (it needs the
GL handle), so with `MIRROR_SINK=xvimagesink` nothing was ever set; the title-search path used for resizing works for
every sink, so the icon hooks into that. The phone already sends each app's icon (svc 15 `cmd 2`/`13`), so nothing new is
asked of it. The class ends in "— Phone" or "— Smart Connect" so a desktop never matches it to an installed launcher of
the same name (a phone "Telegram" must not take the PC Telegram's icon).

## Verified / not verified
Unit tests for decoding, lookup, the launcher text (including text from the phone), writing and pruning, and a test that writes
the properties to a real X11 window and reads them back. Verified on screen on GNOME Shell 50 (Dash to Dock), first with test windows
(launcher by file name, class changed after opening, absolute PNG icon) and then with real WhatsApp and YouTube streams open at the
same time, each with its own icon and name. The Wayland-native sinks (no X11 class) are unsupported; KDE and others get
`_NET_WM_ICON` but have not been looked at.
