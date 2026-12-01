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

## Not solved / open
- The stream still tops out near 30 fps although the phone's settings say 60 (see the phone's cmd 34
  display info). Looks like a phone-side limit.
- Receive-side only: nothing here changes what the phone encodes.
