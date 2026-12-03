# Phone audio over the network

The stream host can play the phone’s media through the PC’s default audio output. It opens one
service 21 connection while at least one visible phone stream is open. The CLI can enable it,
report its status, and stop it. The daemon relays the messages through its existing control socket.

`mirror/src/network_audio.rs` negotiates an independent receive-only Opus pipeline and retains the
phone’s BUNDLE group. The phone rejected the initial prototype’s answer when that group was omitted.
A separate pipeline keeps video running if audio negotiation, routing, or playback fails.

On a Motorola edge 70 max, the prototype decoded live audio over Wi-Fi with media playing inside
Virtual Phone and Bluetooth disconnected. Android’s choice of audio output controls whether the
phone sends packets. The receiver reports this through its waiting-for-audio state.

The automated tests cover protocol request matching, preservation of BUNDLE, receive-only
negotiation, starting and stopping one session across visible windows, and decoding a test tone
over a local WebRTC connection.
