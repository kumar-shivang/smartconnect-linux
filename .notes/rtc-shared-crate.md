# One crate for the answering side of the phone's H.264 video (`rtc/`)

## What
`smartconnect-mirror` (stream viewer) and `smartconnect-webcam` each had their own copy of the code that answers the phone's WebRTC
offer: the SDP filter, the receive transceiver with the congestion extension and NACK, the latency variable, the depayloader
options and the loss counters. The congestion-feedback defect was found and fixed in the mirror first and then, later, again in the
webcam helper. That code is now the library crate `rtc/` (`smartconnect-rtc`), used by both.

## How
- `rtc/src/sdp.rs`: `h264_only` (keeps H.264 and the RTX type that repairs it, drops the video-orientation extension, leaves other
  sections alone; this is the webcam's version, which only filters inside the video section, with the mirror's RTX handling) and `has_h264`.
- `rtc/src/answerer.rs`: `add_video_receiver` (a receive-only transceiver made before the offer, with `extmap-4` for transport-wide-cc,
  `rtcp-fb` for NACK/PLI/transport-cc and `do-nack`), `H264_DEPAY` (`rtph264depay request-keyframe=true`), `latency_from_env(var)`
  (each program passes its own variable: `MIRROR_LATENCY`, `SMARTCONNECT_WEBCAM_LATENCY`; the mirror keeps its 1000 ms default),
  and `RtpCounters` / `rtp_counters` / `request_counters` (webrtcbin `get-stats` reduced to lost, NACK and FIR).
- `mirror/src/main.rs` keeps a two-line wrapper `h264_only` that logs when the offer has no H.264; `webcam/src/proto.rs` re-exports
  `h264_only`. Everything else in both programs that was a copy is deleted (231 lines).
- A test in `rtc` runs a phone-like offer through a real `webrtcbin` that went through `add_video_receiver` and asserts the answer has the
  extension, NACK and RTX, and that a bare `webrtcbin` answers without them: the regression that hit both programs. It skips itself
  where GStreamer has no `webrtcbin`.

## Why
Two copies drift: the second fix came months of work after the first and only because a session log happened to be read. A shared crate
makes the next change one change, and the negotiation test guards both programs. A library crate (not a module copied by a path attribute)
keeps each program's own settings (variable names, defaults) at its call site. `display/` (the PC-to-phone direction) has a `webrtcbin`
too but as the sender, so it shares none of this.

## Verified / not verified
Unit tests in `rtc` (SDP filter, counters, variable, the negotiation), and both programs' own tests still pass. The mirror's stream and the
webcam session are tried on a phone after the change (see the commit).
