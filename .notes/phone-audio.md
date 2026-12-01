# Phone audio on this PC (Bluetooth A2DP, phone to PC)

## What
The phone's media plays through the PC's speakers. A **Phone audio** group on the GTK app's Phone tab has a switch for it and
one that does it whenever the phone connects; `smartconnectd audio status|on|off|auto on|off` does the same, and the control
socket has `audio_status`, `audio_connect`, `audio_disconnect`, `audio_auto`.

## How
- `src/phone_audio.rs`: BlueZ through `bluer`. `candidates` reads the paired devices (name, alias, paired, connected, A2DP source
  UUID 0x110A); `pick_phone` (pure, tested) chooses the one whose name or alias is what Smart Connect knows the phone as
  (status `name`/`model`), else the address remembered in `<state dir>/phone-audio.json`, else the one paired audio source that
  also offers a phone-only service (Phonebook Access 0x112F, SIM Access 0x112D or Message Access 0x1132: earbuds and laptops have
  none), so the first use works before Smart Connect knows the phone's name; several matches are refused unless the remembered
  address or the name picks one. `switch` calls `Device::connect_profile` / `disconnect_profile` with the A2DP source UUID
  (a 20 s timeout; "already connected" counts as success), so only the audio profile changes, then waits (up to 4 s) for BlueZ's
  `org.bluez.MediaTransport1` object of the device to appear or go before it answers. "Connected" is that transport (read with
  zbus `GetManagedObjects`), not the device's `Connected` property, which stays true while the Bluetooth link lingers after the
  audio profile is dropped: reporting the link made the switch snap back to "on" after "off" (seen on the first try). `command` answers the four control
  commands asynchronously from `control.rs` before the synchronous JSON commands. `on_phone_connected` (called when a session is
  verified in `server.rs`) connects the audio 2 s later when "auto" is on.
- `gui/src/phoneaudio.rs`: the two switch rows and `view` (pure, tested: reply to subtitle and states); `gui/src/window.rs` shows
  the group while a phone is paired, polls `audio_status` every 5 s, and runs each command off the UI thread with the switches locked.

## Why
The PC already is an A2DP sink (BlueZ plus PipeWire's Bluetooth plugin register "Audio Sink"), the phone is already paired for the
Bluetooth wake, and the phone offers an A2DP source: the missing piece was only a one-click way to connect that profile, and the
PC can start it, so no message to the phone app is needed (and none is known: the Smart Connect route messages for the audio output
are still unreverse-engineered). Connecting just the audio profile leaves the phone's other Bluetooth use, and the BLE wake, alone.
The phone is matched by name and not remembered by address alone because the earbuds also paired with the PC advertise an audio source.
Not done: audio from the PC to the phone (the display session's own audio is separate), volume sync, a transport-level "playing"
"playing" state (the transport's `State` property says idle, pending or active; only its existence is used).

## Verified / not verified
Verified: the picking and settings logic (unit tests); a read-only test against the real adapter picks the paired phone by name
(`SC_TEST_PHONE_NAME=… cargo test -p smartconnect-linux live_bluez -- --ignored`); phone media on the PC through Bluetooth worked by
hand (connecting from the phone). Not yet verified: the switch and the commands on a device, the auto option.
