# Mirror smoothness over Wi-Fi (transport-wide CC, RTX/NACK, keyframe requests)

## What
Mirror and app windows were fine over USB but stuttered over Wi-Fi: after a healthy start the stream
fell to 2-3 fps with gaps of about 500 ms, worst when scrolling a chat app. Now the viewer's SDP answer
negotiates the transport-wide-cc header extension, keeps the phone's RTX type with NACK, and the
depayloader asks for a keyframe after unrecoverable loss. `MIRROR_STATS=1` adds a 2 s diagnostic log.

## How
- `mirror/src/main.rs`, `Session::new`: before the offer arrives, add a receive-only video transceiver
  (`add-transceiver`) whose codec-preferences caps carry `extmap-4 = TWCC_URI`, `rtcp-fb-transport-cc`
  and `rtcp-fb-nack-pli`; set `do-nack = true` on it.
- `h264_only`: also keeps RTX payload types whose `a=fmtp:<pt> apt=<h264 pt>` points at a kept H.264
  type (it used to drop every RTX type).
- Decode chain: `rtph264depay request-keyframe=true` (sends a force-key-unit request upstream, which
  webrtcbin turns into PLI/FIR).
- `Session::log_stats` (MIRROR_STATS=1): `get-stats` on webrtcbin for inbound RTP counters, plus buffer
  probes after `h264parse` (arrived) and `videoflip` (shown) for frame gaps, plus the decode queue depth.

## Why
Measured on a device over Wi-Fi: RTP jitter 1-4 ms, loss about 1%, frames shown = frames arrived, decode
queue 0, PC at about 0% CPU, so the PC and network were not the bottleneck. The phone itself throttled.
The answer listed `transport-cc` but no `a=extmap`, so the phone's sender had no bandwidth feedback.
Reproduced offline by feeding the phone's real offer to a bare `webrtcbin`: no `extmap` in the answer
until the transceiver is pre-created with the extension in its codec preferences.
After the change: no long collapses, bitrate rises to 3-4 Mbit/s when the screen is busy, retransmission
works (`nack-count` > 0), keyframe requests fire (`fir-count` > 0).

## Follow-up measurements (same device, Wi-Fi)
- Virtual phone (720x1584) streams at about 60 fps (median frame gap 16-17 ms); the 1080p mobile desktop
  never goes below about 32 ms, so the 30 fps cap is specific to that stream.
- Remaining stalls (400 ms to about 1.2 s) coincide with a few unrecovered packets and a FIR each; NACK repairs
  most loss silently. A ping to the phone during the same minute showed 0% loss, median 3 ms, max 65 ms, so
  the link itself is not stalling.
- `MIRROR_LATENCY=<ms>` (`latency_from_env`) sets webrtcbin's jitterbuffer latency. Frame logs on the
  virtual phone over Wi-Fi: 100 ms about 111 keyframe requests a minute, 250 ms about 29 (200 ms about 24
  from coarser stats), 500 ms about 1.2, 1000 ms 0 (a mix of scrolling and a 60 fps video). 200 and 250
  are within run-to-run noise. The gaps still left at 1000 ms happened with no loss, so they come from
  the phone. The default is now 1000 ms (`DEFAULT_LATENCY_MS`).
- The setting is a ceiling on how long a missing packet holds the picture, not a delay on every frame.
  Checked by sending bursts of mouse-wheel notches to the phone's virtual display (static Contacts list)
  and timing the first new frame in the frame log (`started_unix_ms` in its header gives the clock):
  at 1000 ms, median 155 ms (78-213 ms, 13 usable trials of 36) from input to first arrived frame, shown
  4-15 ms later. A failed repair can still freeze the picture for up to the ceiling, which at 1000 ms
  never showed in the runs (0 keyframe requests).

## Not solved / open
- The stream still tops out near 30 fps although the phone's settings say 60 (see the phone's cmd 34
  display info). Looks like a phone-side limit.
- Receive-side only: nothing here changes what the phone encodes.
