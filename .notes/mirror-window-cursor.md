# Mouse cursor of the stream windows

## What
On Deepin (DDE with the Treeland compositor) the mouse pointer over a mirror, app, Mobile desktop or Virtual phone
window was an "X". The viewer now gives each video window the arrow of the desktop's cursor theme.

## How
- `mirror/src/main.rs`: `X11::load_arrow` loads `left_ptr` once, when the viewer connects to the X server, with x11rb's
  `cursor` feature. It follows `Xcursor.theme` and `Xcursor.size` from the X resources, and falls back to the X server's
  own arrow when there is no theme.
- `X11::set_arrow` sets it on the window. `Session::adopt_window` (it also subscribes to the window's close event) calls it
  once per window, as soon as the window is known, for every sink that makes an X11 window.

## Why
The viewer prefers X11 (XWayland) windows, because GStreamer's Wayland window has no keyboard support. GStreamer's sinks set
no cursor on them, and an X11 window without one shows the root window's. Most desktops replace the root cursor with an
arrow; where nothing does, it is the X server's built-in "X". Treeland appears to be such a desktop (INFERRED from the
pointer seen there, not from its code).

- **Not the root window's cursor:** that belongs to the desktop, and changing it would affect other programs.
- **Not the native Wayland window:** it would lose the keyboard.

## Limits
The theme is read when the viewer starts: after changing the cursor theme or size, restart the stream host.

## Verified / not verified
Under Xvfb, reading the displayed cursor back with XFixes: the 16x16 "X" before, the 24x24 arrow after, with and without
`Xcursor.theme` set. A unit test sets it on a real X11 window. On Treeland with a phone stream the pointer is the arrow.
Not looked at on GNOME, KDE and the other desktops, which now also get the arrow set on the window.
