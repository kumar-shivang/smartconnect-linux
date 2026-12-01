//! The answering side of the phone's H.264 WebRTC video, shared by the stream viewer
//! (`smartconnect-mirror`) and the webcam helper (`smartconnect-webcam`).
//!
//! Both receive one H.264 track from the phone with GStreamer's `webrtcbin` as the answerer, and both
//! had to learn the same lesson: left alone, `webrtcbin` answers the phone's offer without the
//! transport-wide congestion-control header extension, without the RTX (retransmission) type and
//! without NACK, so the phone's encoder gets no bandwidth feedback and a lost packet is never resent.
//! That was found and fixed twice, once per program, which is why it now lives here:
//!
//! * [`sdp::h264_only`] trims the offer to H.264 and the RTX type that repairs it;
//! * [`answerer::add_video_receiver`] makes the receive-only video transceiver with the extension in
//!   its codec preferences and NACK on;
//! * [`answerer::H264_DEPAY`] is the depayloader, which asks the phone for a keyframe after loss it
//!   cannot repair;
//! * [`answerer::latency_from_env`] and [`answerer::request_counters`] read a program's jitterbuffer
//!   setting and the loss counters of the video track.

pub mod answerer;
pub mod sdp;

pub use answerer::{H264_DEPAY, RtpCounters, TWCC_URI, add_video_receiver, latency_from_env, request_counters, rtp_counters};
pub use sdp::{h264_only, has_h264};
