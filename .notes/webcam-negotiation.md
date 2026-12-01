# Webcam helper: congestion feedback, retransmission and keyframe requests

## What
The helper's first WebRTC answer lacked the transport-wide-cc header extension and the RTX type, so the phone's encoder got no
bandwidth feedback and a lost packet was never resent; nothing asked for a keyframe after loss. Now the answer has the extension,
keeps RTX with NACK, and the depayloader requests keyframes. The 5 s stats line shows lost / NACK / keyframe-request counters.

## How
- `webcam/src/proto.rs` `h264_only`: also keeps the RTX payload type whose `a=fmtp:<pt> apt=<h264 pt>` points at a kept H.264 type.
- `webcam/src/main.rs` `Rtc::new`: a receive-only video transceiver (`add-transceiver`) with codec preferences carrying `extmap-4`
  (`TWCC_URI`), `rtcp-fb-transport-cc` and `rtcp-fb-nack-pli`, with `do-nack` on; created once, so the answers to the phone's re-offers
  (camera switch) inherit it. `rtph264depay request-keyframe=true`. `SMARTCONNECT_WEBCAM_LATENCY` sets webrtcbin's `latency`.
- `Rtc::rtp_counters` / `rtp_counters`: webrtcbin `get-stats` (answered through a channel with a 300 ms limit) reduced to
  `RtpCounters`, printed with the existing frame line.

## Why
The same defect was measured on the mirror stream (see `mirror-wifi-smoothness.md`): an answer with `transport-cc` feedback but no
`a=extmap` leaves the phone's sender without feedback, and the fix is the pre-made transceiver. A session log of a webcam session
showed the first answer without the extension and RTX, and the later answers (after re-offers) with them, so the helper started
every session without feedback. The latency default is left at webrtcbin's 200 ms until it is measured on this stream; for the mirror
a larger value removed most keyframe requests over Wi-Fi.

## Verified / not verified
Unit tests: the SDP filter keeps the right RTX type, the counters parser, the latency variable. Not yet measured on a phone: the answer
as sent, and the effect on loss and bitrate.
