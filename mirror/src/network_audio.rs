//! The separate, receive-only Opus session used by the phone's streamed displays.
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, ensure};
use gst::prelude::*;
use serde_json::{Value, json};

pub const SERVICE: i64 = 21;
pub const ENV_ENABLE: &str = "SMARTCONNECT_NETWORK_AUDIO";

fn message(cmd: i64, data: Value) -> Value {
    json!({"ver": "1", "cmd": cmd, "data": data})
}

fn start(request: u32, instance: u32) -> Value {
    message(
        1,
        json!({
            "requestId": request, "instanceId": instance, "protocol": 1, "freq": 48000,
            "channels": 2, "encoding": 16, "port": 0,
        }),
    )
}

fn read_offer(body: &Value, request: u32) -> Result<Option<(i64, String)>> {
    if body["requestId"].as_u64() != Some(u64::from(request)) {
        return Ok(None);
    }
    ensure!(
        body["error"].as_i64() == Some(0),
        "phone refused network audio (error {})",
        body["error"]
    );
    ensure!(
        body["protocol"].as_i64() == Some(1),
        "phone did not offer WebRTC audio"
    );
    let sid = body["sessionId"]
        .as_i64()
        .filter(|id| *id > 0)
        .context("missing audio session ID")?;
    let offer: Value = serde_json::from_str(
        body["protocolData"]
            .as_str()
            .context("missing audio offer")?,
    )?;
    ensure!(
        offer["type"] == "offer",
        "unexpected audio description type"
    );
    Ok(Some((
        sid,
        offer["sdp"]
            .as_str()
            .context("missing audio offer SDP")?
            .to_owned(),
    )))
}

/// Wait for one webrtcbin operation without letting bad negotiation hang the stream host.
fn request(
    webrtc: &gst::Element,
    name: &str,
    arg: &dyn gst::glib::value::ToValue,
) -> Result<Option<gst::Structure>> {
    let (tx, rx) = mpsc::channel();
    let promise = gst::Promise::with_change_func(move |reply| {
        let _ = tx.send(reply.map(|r| r.map(ToOwned::to_owned)));
    });
    webrtc.emit_by_name::<()>(name, &[arg, &promise]);
    let reply = rx
        .recv_timeout(Duration::from_secs(2))
        .with_context(|| format!("{name} timed out"))?
        .map_err(|error| anyhow!("{name}: {error:?}"))?;
    if let Some(error) = reply
        .as_ref()
        .and_then(|r| r.get::<gst::glib::Error>("error").ok())
    {
        return Err(error).with_context(|| name.to_owned());
    }
    Ok(reply)
}

struct Receiver {
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    mid: String,
    candidates: mpsc::Receiver<(u32, String)>,
    last_buffer: Arc<Mutex<Option<Instant>>>,
}

impl Receiver {
    fn new(offer: &str, sink: &str) -> Result<(Self, String)> {
        let sdp = gst_sdp::SDPMessage::parse_buffer(offer.as_bytes())
            .map_err(|_| anyhow!("invalid audio SDP"))?;
        let mut media = sdp.medias();
        let audio = media
            .next()
            .filter(|m| m.media() == Some("audio"))
            .context("missing audio section")?;
        ensure!(
            media.next().is_none(),
            "expected exactly one audio media section"
        );
        let mid = audio
            .attribute_val("mid")
            .context("missing audio media ID")?
            .to_owned();
        let payload = audio
            .attributes()
            .filter(|a| a.key() == "rtpmap")
            .filter_map(|a| {
                let (pt, codec) = a.value()?.split_once(' ')?;
                let pt = pt.parse::<i32>().ok().filter(|p| (0..=127).contains(p))?;
                codec.eq_ignore_ascii_case("opus/48000/2").then_some(pt)
            })
            .next()
            .context("phone did not offer Opus stereo")?;

        let pipeline = gst::Pipeline::with_name("smartconnect-network-audio");
        let webrtc = gst::ElementFactory::make("webrtcbin")
            .property_from_str("bundle-policy", "max-bundle")
            .build()?;
        let output = gst::parse::bin_from_description(
            &format!(
                "queue ! rtpopusdepay ! opusdec ! audioconvert ! audioresample name=audio ! {sink} name={OUTPUT_SINK}"
            ),
            true,
        )
        .context("building network audio playback")?;
        pipeline.add_many([&webrtc, output.upcast_ref()])?;
        let caps = gst::Caps::builder("application/x-rtp")
            .field("media", "audio")
            .field("encoding-name", "OPUS")
            .field("clock-rate", 48000i32)
            .field("payload", payload)
            .build();
        webrtc.emit_by_name::<gst_webrtc::WebRTCRTPTransceiver>(
            "add-transceiver",
            &[&gst_webrtc::WebRTCRTPTransceiverDirection::Recvonly, &caps],
        );

        let (tx, candidates) = mpsc::channel();
        webrtc.connect("on-ice-candidate", false, move |args| {
            let _ = tx.send((args[1].get::<u32>().ok()?, args[2].get::<String>().ok()?));
            None
        });
        let input = output
            .static_pad("sink")
            .context("missing audio sink pad")?;
        webrtc.connect_pad_added(move |_, pad| {
            if pad.direction() == gst::PadDirection::Src
                && let Err(e) = pad.link(&input)
            {
                eprintln!("network audio: could not link the incoming Opus stream: {e}");
            }
        });
        let last_buffer = Arc::new(Mutex::new(None));
        let timestamp = last_buffer.clone();
        output
            .by_name("audio")
            .and_then(|e| e.static_pad("src"))
            .context("missing audio output pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                *timestamp.lock().unwrap() = Some(Instant::now());
                gst::PadProbeReturn::Ok
            });

        let receive = Self {
            pipeline,
            webrtc,
            mid,
            candidates,
            last_buffer,
        };
        receive.pipeline.set_state(gst::State::Playing)?;
        let offer =
            gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
        request(&receive.webrtc, "set-remote-description", &offer)?;
        let reply = request(&receive.webrtc, "create-answer", &None::<gst::Structure>)?
            .context("missing audio answer")?;
        let answer = reply.get::<gst_webrtc::WebRTCSessionDescription>("answer")?;
        let text = answer.sdp().as_text()?;
        ensure!(
            text.lines().any(|line| line == "a=recvonly"),
            "network audio answer is not receive-only"
        );
        request(&receive.webrtc, "set-local-description", &answer)?;
        Ok((receive, text.to_string()))
    }

    fn playback_error(&self) -> Option<String> {
        let bus = self.pipeline.bus()?;
        while let Some(msg) =
            bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Warning])
        {
            match msg.view() {
                gst::MessageView::Error(error) => return Some(error.error().to_string()),
                // With no usable device, autoaudiosink warns and silently uses a fakesink.
                gst::MessageView::Warning(warning)
                    if msg.src().is_some_and(|src| src.name() == OUTPUT_SINK) =>
                {
                    return Some(format!("no usable audio output: {}", warning.error()));
                }
                _ => {}
            }
        }
        None
    }

    fn add_candidate(&self, body: &Value) -> Result<()> {
        let c: Value =
            serde_json::from_str(body["data"].as_str().context("missing audio candidate")?)?;
        if let Some(candidate) = c["candidate"].as_str() {
            self.webrtc
                .emit_by_name::<()>("add-ice-candidate", &[&0u32, &candidate]);
        }
        Ok(())
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

const OUTPUT_SINK: &str = "network-audio-sink";
const START_TIMEOUT: Duration = Duration::from_secs(12);

type AudioSetup = (Receiver, String, crate::ice::CandidateFilter);

struct Attempt {
    request: u32,
    sid: Option<i64>,
    deadline: Instant,
    preparing: Option<mpsc::Receiver<Result<AudioSetup>>>,
    receiver: Option<Receiver>,
    filter: Option<crate::ice::CandidateFilter>,
}

/// One phone-wide audio session shared by the host's visible stream windows.
pub struct Controller {
    enabled: bool,
    next_request: u32,
    attempt: Option<Attempt>,
    error: Option<String>,
}

impl Controller {
    pub fn new(enabled: bool) -> Self {
        let next_request = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| (d.as_nanos() % i32::MAX as u128) as u32 + 1);
        Self {
            enabled,
            next_request,
            attempt: None,
            error: None,
        }
    }

    pub fn enable(&mut self, enabled: bool, daemon: &crate::Daemon) {
        self.enabled = enabled;
        self.error = None;
        if !enabled {
            self.stop(daemon, true);
        }
    }

    pub fn stop(&mut self, daemon: &crate::Daemon, tell_phone: bool) {
        if let Some(attempt) = self.attempt.take() {
            if tell_phone {
                daemon.send(SERVICE, message(5, json!({"requestId": attempt.request, "sessionId": attempt.sid.unwrap_or(0)})));
            }
            drop(attempt);
        }
        self.error = None;
    }

    fn fail(&mut self, daemon: &crate::Daemon, reason: String, tell_phone: bool) {
        eprintln!("network audio: {reason}");
        self.stop(daemon, tell_phone);
        self.error = Some(reason);
    }

    pub fn update(&mut self, daemon: &crate::Daemon, visible: bool) {
        if !visible {
            self.stop(daemon, true);
            return;
        }
        if !self.enabled || self.error.is_some() {
            return;
        }
        let Some(attempt) = self.attempt.as_mut() else {
            // Both fields are signed 32-bit values on the phone.
            let request = self.next_request;
            self.next_request = request % i32::MAX as u32 + 1;
            daemon.send(SERVICE, start(request, std::process::id()));
            self.attempt = Some(Attempt {
                request,
                sid: None,
                deadline: Instant::now() + START_TIMEOUT,
                preparing: None,
                receiver: None,
                filter: None,
            });
            return;
        };
        if let Some(preparing) = &attempt.preparing {
            match preparing.try_recv() {
                Ok(Ok((receiver, answer, filter))) => {
                    let sid = attempt.sid.expect("audio setup requires a matched offer");
                    daemon.send(SERVICE, message(3, json!({
                        "error": 0, "sessionId": sid, "protocol": 1,
                        "protocolData": json!({"type": "answer", "sdp": answer}).to_string(),
                    })));
                    attempt.preparing = None;
                    attempt.receiver = Some(receiver);
                    attempt.filter = Some(filter);
                    attempt.deadline = Instant::now() + START_TIMEOUT;
                }
                Ok(Err(error)) => {
                    self.fail(daemon, format!("audio setup failed: {error:#}"), true);
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.fail(daemon, "audio setup stopped unexpectedly".into(), true);
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let Some(receiver) = &attempt.receiver else {
            if Instant::now() >= attempt.deadline {
                let reason = if attempt.preparing.is_some() {
                    "audio setup timed out"
                } else {
                    "the phone did not offer network audio"
                };
                self.fail(daemon, reason.into(), true);
            }
            return;
        };
        let sid = attempt
            .sid
            .expect("audio receiver requires a matched offer");
        for (index, candidate) in receiver.candidates.try_iter() {
            if attempt
                .filter
                .as_ref()
                .is_some_and(|filter| filter.allows(&candidate))
            {
                let inner = json!({"type": "candidate", "id": receiver.mid, "label": index, "candidate": candidate});
                daemon.send(
                    SERVICE,
                    message(
                        8,
                        json!({"sessionId": sid, "type": "candidate", "data": inner.to_string()}),
                    ),
                );
            }
        }
        let state = receiver
            .webrtc
            .property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state");
        if let Some(error) = receiver.playback_error() {
            self.fail(daemon, format!("audio playback failed: {error}"), true);
        } else if matches!(
            state,
            gst_webrtc::WebRTCPeerConnectionState::Failed
                | gst_webrtc::WebRTCPeerConnectionState::Closed
        ) || (matches!(
            state,
            gst_webrtc::WebRTCPeerConnectionState::New
                | gst_webrtc::WebRTCPeerConnectionState::Connecting
        ) && Instant::now() >= attempt.deadline)
        {
            self.fail(daemon, "network audio connection failed".into(), true);
        }
    }

    pub fn on_frame(&mut self, daemon: &crate::Daemon, msg: &Value) {
        if let Err(error) = self.handle_frame(daemon, msg) {
            self.fail(daemon, error.to_string(), true);
        }
    }

    fn handle_frame(&mut self, daemon: &crate::Daemon, msg: &Value) -> Result<()> {
        let Some(attempt) = self.attempt.as_mut() else {
            return Ok(());
        };
        let body = &msg["data"];
        match msg["cmd"].as_i64() {
            Some(2) if attempt.sid.is_none() => {
                let Some((sid, offer)) = read_offer(body, attempt.request)? else {
                    return Ok(());
                };
                let (tx, rx) = mpsc::channel();
                std::thread::Builder::new()
                    .name("smartconnect-audio-setup".into())
                    .spawn(move || {
                        let address = crate::daemon_status()
                            .as_ref()
                            .and_then(crate::ice::pc_address_from_status);
                        let filter = crate::ice::CandidateFilter::current(address);
                        let _ = tx.send(
                            Receiver::new(&offer, "autoaudiosink")
                                .map(|(receiver, answer)| (receiver, answer, filter)),
                        );
                    })
                    .context("starting audio setup thread")?;
                // Dropping the attempt on stop also discards any late result from this worker.
                attempt.sid = Some(sid);
                attempt.preparing = Some(rx);
                attempt.deadline = Instant::now() + START_TIMEOUT;
            }
            Some(8) if attempt.sid.is_some() && body["sessionId"].as_i64() == attempt.sid => {
                if let Some(receiver) = &attempt.receiver {
                    if let Err(error) = receiver.add_candidate(body) {
                        eprintln!("network audio: ignoring invalid ICE candidate: {error}");
                    }
                }
            }
            Some(4)
                if attempt.sid.is_some()
                    && body["sessionId"].as_i64() == attempt.sid
                    && body["state"] == 0 =>
            {
                self.fail(daemon, "the phone stopped network audio".into(), false);
            }
            // The phone can also ask for an independent PC-to-phone session (cmd 1).
            _ => {}
        }
        Ok(())
    }

    pub fn status(&self) -> Value {
        use gst_webrtc::WebRTCPeerConnectionState as State;
        let (status, message) = match (self.enabled, &self.error, &self.attempt) {
            (false, _, _) => ("disabled", "Network audio is off"),
            (true, Some(error), _) => ("error", error.as_str()),
            (true, None, None) => (
                "waiting-for-stream",
                "Open a streamed phone window to start network audio",
            ),
            (true, None, Some(attempt)) => match &attempt.receiver {
                None => ("connecting", "Waiting for the phone's audio offer"),
                Some(receiver) => {
                    if receiver
                        .last_buffer
                        .lock()
                        .unwrap()
                        .is_some_and(|last| last.elapsed() < Duration::from_secs(2))
                    {
                        ("playing", "Receiving phone audio")
                    } else if receiver.webrtc.property::<State>("connection-state")
                        == State::Connected
                    {
                        (
                            "waiting-for-audio",
                            "Play media in a streamed app and check the phone's audio output",
                        )
                    } else {
                        ("connecting", "Connecting to the phone's audio stream")
                    }
                }
            },
        };
        json!({"ok": true, "enabled": self.enabled, "status": status, "message": message})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_control_messages_match_the_phone_protocol() {
        assert_eq!(
            start(123, 45),
            json!({
                "ver": "1", "cmd": 1, "data": {
                    "requestId": 123, "instanceId": 45, "protocol": 1, "freq": 48000,
                    "channels": 2, "encoding": 16, "port": 0
                }
            })
        );
        let offer = json!({
            "requestId": 123, "sessionId": 72, "error": 0, "protocol": 1,
            "protocolData": json!({"type": "offer", "sdp": "sample offer"}).to_string()
        });
        assert!(read_offer(&offer, 124).unwrap().is_none());
        assert_eq!(
            read_offer(&offer, 123).unwrap(),
            Some((72, "sample offer".into()))
        );
    }

    #[test]
    fn audio_starts_once_for_a_visible_stream_and_cancels_on_close() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixStream;
        let (cmd, peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let daemon = crate::Daemon {
            cmd: Mutex::new(cmd),
        };
        let mut received = BufReader::new(peer);
        let mut audio = Controller::new(false);
        audio.update(&daemon, true);
        assert_eq!(audio.status()["status"], "disabled");
        audio.enable(true, &daemon);
        audio.update(&daemon, false);
        assert_eq!(audio.status()["status"], "waiting-for-stream");
        audio.update(&daemon, true);
        audio.update(&daemon, true);
        audio.update(&daemon, false);
        let mut line = String::new();
        received.read_line(&mut line).unwrap();
        let start: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(start["service"], SERVICE);
        assert_eq!(start["data"]["cmd"], 1);
        line.clear();
        received.read_line(&mut line).unwrap();
        let stop: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(stop["data"]["cmd"], 5);
        assert_eq!(
            stop["data"]["data"]["requestId"],
            start["data"]["data"]["requestId"]
        );
        assert!(received.read_line(&mut line).is_err());
    }

    #[test]
    #[ignore = "requires the GStreamer WebRTC and Opus plugins and local UDP sockets"]
    fn receiver_decodes_opus_over_a_real_webrtc_connection() {
        gst::init().unwrap();
        let sender = gst::parse::launch(concat!(
            "audiotestsrc is-live=true ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ",
            "! opusenc ! rtpopuspay pt=111 ! application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,encoding-params=(string)2,payload=111 ",
            "! webrtcbin name=phone bundle-policy=max-bundle",
        )).unwrap().downcast::<gst::Pipeline>().unwrap();
        let peer = sender.by_name("phone").unwrap();
        let (tx, candidates) = mpsc::channel();
        peer.connect("on-ice-candidate", false, move |args| {
            let _ = tx.send(args[2].get::<String>().ok()?);
            None
        });

        let run = || -> Result<()> {
            sender.set_state(gst::State::Playing)?;
            let reply = request(&peer, "create-offer", &None::<gst::Structure>)?
                .context("missing offer")?;
            let offer = reply.get::<gst_webrtc::WebRTCSessionDescription>("offer")?;
            request(&peer, "set-local-description", &offer)?;
            let (rx, answer) = {
                let offer_sdp = offer.sdp().as_text()?;
                Receiver::new(&offer_sdp, "fakesink sync=false async=false")
                    .with_context(|| format!("synthetic Opus offer:\n{offer_sdp}"))?
            };
            let answer = gst_sdp::SDPMessage::parse_buffer(answer.as_bytes())
                .map_err(|_| anyhow!("invalid answer"))?;
            let answer = gst_webrtc::WebRTCSessionDescription::new(
                gst_webrtc::WebRTCSDPType::Answer,
                answer,
            );
            request(&peer, "set-remote-description", &answer)?;

            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                for candidate in candidates.try_iter().filter(|c| !c.is_empty()) {
                    let nested = json!({"label": 0, "candidate": candidate}).to_string();
                    rx.add_candidate(&json!({"data": nested}))?;
                }
                for (index, candidate) in rx.candidates.try_iter().filter(|(_, c)| !c.is_empty()) {
                    peer.emit_by_name::<()>("add-ice-candidate", &[&index, &candidate]);
                }
                if rx.last_buffer.lock().unwrap().is_some() {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            anyhow::bail!("no decoded Opus buffer reached the playback branch");
        };
        let result = run();
        sender.set_state(gst::State::Null).unwrap();
        result.unwrap();
    }

    #[test]
    fn receiver_keeps_the_phones_bundle_and_answers_receive_only() {
        gst::init().unwrap();
        let offer = concat!(
            "v=0\r\n",
            "o=- 1 1 IN IP4 0.0.0.0\r\n",
            "s=-\r\n",
            "t=0 0\r\n",
            "a=group:BUNDLE 0\r\n",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n",
            "c=IN IP4 0.0.0.0\r\n",
            "a=mid:0\r\n",
            "a=sendrecv\r\n",
            "a=rtcp-mux\r\n",
            "a=ice-ufrag:demo\r\n",
            "a=ice-pwd:demopassworddemopassword\r\n",
            "a=setup:actpass\r\n",
            "a=fingerprint:sha-256 00:01:02:03:04:05:06:07:08:09:0A:0B:0C:0D:0E:0F:10:11:12:13:14:15:16:17:18:19:1A:1B:1C:1D:1E:1F\r\n",
            "a=rtpmap:111 opus/48000/2\r\n",
        );
        let (_, answer) = Receiver::new(offer, "fakesink").unwrap();
        assert!(answer.lines().any(|line| line == "a=group:BUNDLE 0"));
        assert!(answer.lines().any(|line| line == "a=recvonly"));
    }
}
