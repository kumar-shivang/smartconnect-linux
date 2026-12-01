//! The receive side of the phone's H.264 video on a `webrtcbin` answerer.

use std::sync::mpsc;
use std::time::Duration;

use gst::prelude::*;

/// RTP header extension carrying the transport-wide sequence number (congestion feedback).
pub const TWCC_URI: &str = "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01";

/// The depayloader of the receive chain. `request-keyframe` makes it ask the phone for a new keyframe
/// after packet loss that retransmission could not repair, instead of leaving the picture damaged until
/// the phone's next scheduled keyframe.
pub const H264_DEPAY: &str = "rtph264depay request-keyframe=true";

/// Makes the receive-only video transceiver that a `webrtcbin` answerer needs *before* the phone's offer
/// is applied. Without it the answer lists `transport-cc` feedback but no `a=extmap` for the transport-wide
/// sequence number, so the phone's encoder gets no bandwidth feedback and throttles itself, and without
/// `do-nack` and the RTX type a lost packet is never resent. The codec preferences carry the extension
/// and the feedback types; `do-nack` turns retransmission requests on.
pub fn add_video_receiver(webrtc: &gst::Element) -> gst_webrtc::WebRTCRTPTransceiver {
    let prefs = gst::Caps::builder("application/x-rtp")
        .field("media", "video")
        .field("encoding-name", "H264")
        .field("clock-rate", 90000i32)
        .field("rtcp-fb-nack-pli", true)
        .field("rtcp-fb-transport-cc", true)
        .field("extmap-4", TWCC_URI)
        .build();
    let transceiver: gst_webrtc::WebRTCRTPTransceiver =
        webrtc.emit_by_name("add-transceiver", &[&gst_webrtc::WebRTCRTPTransceiverDirection::Recvonly, &prefs]);
    transceiver.set_property("do-nack", true);
    transceiver
}

/// The jitterbuffer latency a program's environment variable `var` asks for, in milliseconds: the longest a
/// missing packet may hold the picture while its retransmission is awaited. `None` when unset or invalid
/// (a message says so), so the caller's default applies.
pub fn latency_from_env(var: &str) -> Option<u32> {
    let v = std::env::var(var).ok()?;
    match v.trim().parse::<u32>() {
        Ok(ms) if ms <= 10_000 => Some(ms),
        _ => {
            eprintln!("{var}={v:?} ignored (want milliseconds, 0-10000)");
            None
        }
    }
}

/// What the phone's video track has lost and asked for, from `webrtcbin`'s receive-side statistics.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RtpCounters {
    pub lost: i64,
    pub nack: u64,
    pub fir: u64,
}

/// Reads the inbound video RTP entry of a `webrtcbin` `get-stats` reply.
pub fn rtp_counters(stats: &gst::StructureRef) -> Option<RtpCounters> {
    for (_, v) in stats.iter() {
        let Ok(s) = v.get::<gst::Structure>() else { continue };
        let is_inbound = s.value("type").ok().and_then(|t| t.serialize().ok()).is_some_and(|t| t.contains("inbound-rtp"));
        if !is_inbound {
            continue;
        }
        let num = |k: &str| s.value(k).ok().and_then(|x| x.serialize().ok()).and_then(|x| x.parse::<i64>().ok());
        return Some(RtpCounters {
            lost: num("packets-lost").unwrap_or(0),
            nack: num("nack-count").unwrap_or(0).max(0) as u64,
            fir: num("fir-count").unwrap_or(0).max(0) as u64,
        });
    }
    None
}

/// Asks `webrtc` for its statistics and reduces them to [`RtpCounters`]; `None` while there is no inbound
/// track or when it does not answer within `timeout`.
pub fn request_counters(webrtc: &gst::Element, timeout: Duration) -> Option<RtpCounters> {
    let (tx, rx) = mpsc::channel();
    let p = gst::Promise::with_change_func(move |reply| {
        let _ = tx.send(reply.ok().flatten().and_then(rtp_counters));
    });
    webrtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &p]);
    rx.recv_timeout(timeout).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(kind: &str, fields: &[(&str, i64)]) -> gst::Structure {
        let mut b = gst::Structure::builder("application/x-webrtc-stats").field("type", kind);
        for (k, v) in fields {
            b = b.field(*k, *v as i32);
        }
        b.build()
    }

    #[test]
    fn the_counters_come_from_the_inbound_rtp_entry_only() {
        gst::init().unwrap();
        let stats = gst::Structure::builder("application/x-webrtc-stats")
            .field("pair", entry("candidate-pair", &[("packets-lost", 99)]))
            .field("video", entry("inbound-rtp", &[("packets-lost", 7), ("nack-count", 40), ("fir-count", 2)]))
            .build();
        assert_eq!(rtp_counters(&stats), Some(RtpCounters { lost: 7, nack: 40, fir: 2 }));
        let none = gst::Structure::builder("application/x-webrtc-stats").field("pair", entry("candidate-pair", &[])).build();
        assert_eq!(rtp_counters(&none), None, "no inbound track yet");
        // RTP allows duplicates to push the loss count below zero; request counters are never negative.
        let dup = gst::Structure::builder("application/x-webrtc-stats").field("v", entry("inbound-rtp", &[("packets-lost", -3), ("nack-count", -1)])).build();
        assert_eq!(rtp_counters(&dup), Some(RtpCounters { lost: -3, nack: 0, fir: 0 }));
    }

    #[test]
    fn the_latency_variable_is_validated() {
        let var = "SMARTCONNECT_RTC_TEST_LATENCY";
        // SAFETY: only this test touches this variable.
        unsafe {
            std::env::set_var(var, "500");
            assert_eq!(latency_from_env(var), Some(500));
            std::env::set_var(var, "soon");
            assert_eq!(latency_from_env(var), None);
            std::env::set_var(var, "99999");
            assert_eq!(latency_from_env(var), None);
            std::env::remove_var(var);
        }
        assert_eq!(latency_from_env(var), None);
    }

    /// The regression that hit the mirror and the webcam helper: a phone-like offer, answered by a
    /// `webrtcbin` that went through `add_video_receiver`, must come back with the congestion extension,
    /// NACK and the RTX type. Skipped where GStreamer has no webrtcbin.
    #[test]
    fn the_answer_has_the_extension_nack_and_rtx() {
        gst::init().unwrap();
        if gst::ElementFactory::find("webrtcbin").is_none() {
            eprintln!("skipped: no webrtcbin");
            return;
        }
        let offer = [
            "v=0",
            "o=- 4611731400430051336 2 IN IP4 127.0.0.1",
            "s=-",
            "t=0 0",
            "a=group:BUNDLE 0",
            "m=video 9 UDP/TLS/RTP/SAVPF 100 101",
            "c=IN IP4 0.0.0.0",
            "a=rtcp:9 IN IP4 0.0.0.0",
            "a=ice-ufrag:abcd",
            "a=ice-pwd:0123456789abcdef01234567",
            "a=fingerprint:sha-256 00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD:EE:FF",
            "a=setup:actpass",
            "a=mid:0",
            "a=extmap:4 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
            "a=sendonly",
            "a=rtcp-mux",
            "a=rtcp-rsize",
            "a=rtpmap:100 H264/90000",
            "a=rtcp-fb:100 transport-cc",
            "a=rtcp-fb:100 nack",
            "a=rtcp-fb:100 nack pli",
            "a=fmtp:100 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f",
            "a=rtpmap:101 rtx/90000",
            "a=fmtp:101 apt=100",
            "",
        ]
        .join("\r\n");
        let offer = crate::h264_only(&offer);
        let answer_of = |with_receiver: bool| -> String {
            let pipeline = gst::Pipeline::new();
            let webrtc = gst::ElementFactory::make("webrtcbin").property_from_str("bundle-policy", "max-bundle").build().unwrap();
            pipeline.add(&webrtc).unwrap();
            if with_receiver {
                add_video_receiver(&webrtc);
            }
            pipeline.set_state(gst::State::Playing).unwrap();
            let sdp = gst_sdp::SDPMessage::parse_buffer(offer.as_bytes()).expect("the offer parses");
            let remote = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
            let p = gst::Promise::new();
            webrtc.emit_by_name::<()>("set-remote-description", &[&remote, &p]);
            p.wait();
            let p = gst::Promise::new();
            webrtc.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &p]);
            p.wait();
            let reply = p.get_reply().expect("an answer");
            let answer = reply.value("answer").unwrap().get::<gst_webrtc::WebRTCSessionDescription>().unwrap();
            let text = answer.sdp().as_text().unwrap();
            let _ = pipeline.set_state(gst::State::Null);
            text
        };
        let with = answer_of(true);
        assert!(with.contains("a=extmap:4 http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01"), "the extension: {with}");
        assert!(with.contains("rtx/90000"), "the RTX type: {with}");
        assert!(with.contains("a=rtcp-fb:100 nack\r\n") || with.contains("a=rtcp-fb:100 nack\n"), "plain NACK: {with}");
        // And the defect this guards against is real: without the receiver the answer lacks them.
        let without = answer_of(false);
        assert!(!without.contains("transport-wide-cc") || !without.contains("rtx/90000"), "a bare webrtcbin answers without them: {without}");
    }
}
