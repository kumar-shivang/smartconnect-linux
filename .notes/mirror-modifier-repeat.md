# Held modifiers must not be re-sent as fresh presses

## What
Holding Ctrl or Alt in a mirror window made the phone's keyboard-shortcuts popup appear again and again.

## How
- `mirror/src/keys.rs`: `track_modifier` records a modifier event in the held set and returns whether it should be sent:
  a press for a modifier that is already down is dropped (auto-repeat), a release is always sent.
- `mirror/src/main.rs`, `Session::on_key`: calls it for modifier keys and returns early on a repeat; the meta state
  for other keys is computed as before.

## Why
The session log (svc 16 cmd 3 messages) showed sequences like Ctrl down, Alt down, Ctrl down, Alt down, Ctrl down, Alt down,
then one release of each: the window system re-delivers the press of a held modifier, and every one was forwarded. The phone
reads the repeats as a held key repeating. The phone takes modifiers from `metaState` on each key event, so dropping the
repeats loses nothing. Not done: holding back a bare modifier press until another key or a mouse event arrives, which
would also hide the single press; only the repeats are the confirmed cause.

## Verified / not verified
Unit test for `track_modifier`. Not verified on the phone after the change: whether the popup is gone, and whether a
single held Ctrl or Alt still shows it once.
