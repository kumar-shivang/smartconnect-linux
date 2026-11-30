# Hand-off, window drops and clipboard files

## Recent on your phone (hand-off)

- The phone's Recents screen has no PC hand-off button (seen in a screenshot of its Recents menu:
  App info, Split screen, Freeform, Pause app). So hand-off is PC-driven: the phone sends its
  Recents as service 17 `cmd 10` on every connection; `src/app_icons.rs` saves them to
  `~/.cache/smartconnect/phone-recents.json`, and the GTK Apps page shows them (matched to the app
  list for icons and `cmp`) as chips that launch the app through the stream host.
- The row is rebuilt only when the list changes (checked on each sessions poll).

## Drops on mirror windows

- glimagesink owns the video window, and XDND client messages go to the window's creator, so
  `mirror/src/dnd.rs` creates an unmapped InputOnly window, sets `XdndProxy` on the video window to
  it, and speaks XDND 5 there: accepts `text/uri-list` with `XdndActionCopy`, converts
  `XdndSelection` on drop and calls the daemon's `send_files`.
- Text drops (service 24 `cmd 1`) are not done: they need the window→phone coordinate mapping.
- Unverified whether Mutter's Wayland→X DnD bridge honours `XdndProxy`.

## Clipboard files

- `src/clipboard.rs` reads `text/uri-list` (X11 TARGETS, or `wl-paste --list-types`) before text,
  and announces the files as a file list; a PULL is answered with a fex offer (`serviceId 9`).
- OBSERVED: the phone PULLs only image clips. A non-image file list was never pulled, so other files
  go through Send files / Share Hub instead.
