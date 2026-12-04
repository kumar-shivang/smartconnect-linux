//! The phone-wide Opus session for streamed media and opt-in call audio.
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

pub const CALL_NOTIFICATIONS: i64 = 5;
pub const OTHER_NOTIFICATIONS: i64 = 37;

fn track_call(call: &mut Option<String>, notification: &Value) -> bool {
    let Some(key) = notification["key"].as_str().filter(|key| !key.is_empty()) else {
        return false;
    };
    let data = &notification["data"];
    if matches!(notification["event"].as_i64(), Some(0 | 1))
        && notification["type"] == 6
        && data["callType"] == 2
        && data["isVideo"] != true
        && matches!(
            data["package_name"].as_str(),
            Some("com.google.android.dialer" | "com.android.dialer")
        )
    {
        if call.as_deref() == Some(key) {
            return false;
        }
        *call = Some(key.to_owned());
        true
    } else if call.as_deref() == Some(key) {
        *call = None;
        true
    } else {
        false
    }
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

struct Microphone {
    source: gst::Bin,
    selector: gst::Element,
    silence_pad: gst::Pad,
    mic_pad: gst::Pad,
    active: bool,
}

impl Microphone {
    fn new(
        pipeline: &gst::Pipeline,
        webrtc: &gst::Element,
        source: &str,
        payload: i32,
    ) -> Result<Self> {
        const PCM: &str = "audio/x-raw,format=S16LE,rate=48000,channels=2,layout=interleaved";
        const QUEUE: &str =
            "queue leaky=downstream max-size-buffers=4 max-size-bytes=0 max-size-time=0";
        let source = gst::parse::bin_from_description(
            &format!("{source} ! audioconvert ! audioresample ! {PCM} ! {QUEUE}"),
            true,
        )
        .context("building PC microphone capture")?;
        // The parent can play and negotiate with silence while the microphone stays closed.
        source.set_locked_state(true);
        let transmit = gst::parse::bin_from_description(&format!(
            "audiotestsrc is-live=true wave=silence ! {PCM} ! {QUEUE} ! route.sink_0 \
             input-selector name=route sync-streams=false ! opusenc ! rtpopuspay pt={payload} ! \
             application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,encoding-params=(string)2,payload={payload} ! identity",
        ), true).context("building outgoing Opus stream")?;
        pipeline.add_many([source.upcast_ref::<gst::Element>(), transmit.upcast_ref()])?;
        let selector = transmit
            .by_name("route")
            .context("missing audio input selector")?;
        let silence_pad = selector
            .static_pad("sink_0")
            .context("missing silence input")?;
        let mic_pad = selector
            .request_pad_simple("sink_%u")
            .context("missing microphone input")?;
        // Link at the pipeline level through the transmitter bin's ghost pad.
        let mic_input = gst::GhostPad::with_target(&mic_pad)?;
        mic_input.set_active(true)?;
        transmit.add_pad(&mic_input)?;
        source
            .static_pad("src")
            .context("missing microphone output")?
            .link(&mic_input)?;
        let rtc_pad = webrtc
            .request_pad_simple("sink_0")
            .context("missing outgoing WebRTC audio pad")?;
        transmit
            .static_pad("src")
            .context("missing outgoing audio pad")?
            .link(&rtc_pad)?;
        rtc_pad
            .property::<gst_webrtc::WebRTCRTPTransceiver>("transceiver")
            .set_property(
                "direction",
                gst_webrtc::WebRTCRTPTransceiverDirection::Sendrecv,
            );
        selector.set_property("active-pad", &silence_pad);
        Ok(Self {
            source,
            selector,
            silence_pad,
            mic_pad,
            active: false,
        })
    }

    fn set_active(&mut self, active: bool) -> Result<()> {
        if self.active == active {
            return Ok(());
        }
        if active {
            if let Err(error) = self.source.set_state(gst::State::Playing) {
                let _ = self.source.set_state(gst::State::Null);
                return Err(error).context("opening the default PC microphone");
            }
            self.selector.set_property("active-pad", &self.mic_pad);
        } else {
            self.selector.set_property("active-pad", &self.silence_pad);
            self.source.set_state(gst::State::Null)?;
        }
        self.active = active;
        Ok(())
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.selector.set_property("active-pad", &self.silence_pad);
        let _ = self.source.set_state(gst::State::Null);
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Playback {
    volume: u8,
    muted: bool,
    output: Option<String>,
}

impl Default for Playback {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
            output: None,
        }
    }
}

impl Playback {
    fn updated(&self, req: &Value) -> Result<Self> {
        let mut next = self.clone();
        if let Some(volume) = req.get("volume") {
            next.volume = volume
                .as_u64()
                .filter(|v| *v <= 100)
                .context("Volume must be between 0 and 100")? as u8;
        }
        if let Some(muted) = req.get("muted") {
            next.muted = muted.as_bool().context("Mute must be on or off")?;
        }
        if let Some(output) = req.get("output") {
            next.output = match output {
                Value::Null => None,
                Value::String(id) if !id.is_empty() => Some(id.clone()),
                _ => anyhow::bail!("Invalid audio output"),
            };
        }
        Ok(next)
    }
}

pub fn playback_outputs() -> Vec<(String, String)> {
    let Some(provider) = gst::DeviceProviderFactory::by_name("pulsedeviceprovider") else {
        return Vec::new();
    };
    let mut outputs: Vec<_> = provider
        .devices()
        .into_iter()
        .filter(|d| d.has_classes("Audio/Sink"))
        .filter_map(|d| {
            let sink = d.create_element(None).ok()?;
            let id = sink.property::<Option<String>>("device")?;
            Some((id, d.display_name().to_string()))
        })
        .collect();
    outputs.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    outputs
}

struct Receiver {
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    mid: String,
    candidates: mpsc::Receiver<(u32, String)>,
    last_buffer: Arc<Mutex<Option<Instant>>>,
    microphone: Option<Microphone>,
    gain: gst::Element,
    output: gst::Element,
}

impl Receiver {
    fn new(offer: &str, sink: &str, mic_source: Option<&str>) -> Result<(Self, String)> {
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
                "queue ! rtpopusdepay ! opusdec ! audioconvert ! audioresample name=audio ! volume name=playback-gain ! {sink} name={OUTPUT_SINK}"
            ),
            true,
        )
        .context("building network audio playback")?;
        pipeline.add_many([&webrtc, output.upcast_ref()])?;
        let sendrecv = !audio
            .attributes()
            .chain(sdp.attributes())
            .any(|a| matches!(a.key(), "sendonly" | "recvonly" | "inactive"));
        let microphone = if let Some(source) = mic_source.filter(|_| sendrecv) {
            Some(Microphone::new(&pipeline, &webrtc, source, payload)?)
        } else {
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
            None
        };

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

        let gain = output
            .by_name("playback-gain")
            .context("missing audio volume control")?;
        let output = output
            .by_name(OUTPUT_SINK)
            .context("missing audio output")?;
        let receive = Self {
            pipeline,
            webrtc,
            mid,
            candidates,
            last_buffer,
            microphone,
            gain,
            output,
        };
        receive.pipeline.set_state(gst::State::Playing)?;
        let offer =
            gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
        request(&receive.webrtc, "set-remote-description", &offer)?;
        let reply = request(&receive.webrtc, "create-answer", &None::<gst::Structure>)?
            .context("missing audio answer")?;
        let answer = reply.get::<gst_webrtc::WebRTCSessionDescription>("answer")?;
        let text = answer.sdp().as_text()?;
        let direction = if receive.microphone.is_some() {
            "a=sendrecv"
        } else {
            "a=recvonly"
        };
        ensure!(
            text.lines().any(|line| line == direction),
            "network audio answer is missing {direction}"
        );
        request(&receive.webrtc, "set-local-description", &answer)?;
        Ok((receive, text.to_string()))
    }

    fn pulse_output(&self) -> Option<gst::Element> {
        let is_pulse = |el: &gst::Element| el.factory().is_some_and(|f| f.name() == "pulsesink");
        if is_pulse(&self.output) {
            return Some(self.output.clone());
        }
        self.output
            .downcast_ref::<gst::Bin>()?
            .iterate_recurse()
            .into_iter()
            .filter_map(Result::ok)
            .find(is_pulse)
    }

    fn apply_playback(&self, settings: &Playback, switch_output: bool) -> Result<()> {
        if switch_output {
            let sink = self
                .pulse_output()
                .context("This audio backend does not support switching outputs")?;
            sink.set_property(
                "device",
                settings.output.as_deref().unwrap_or("@DEFAULT_SINK@"),
            );
        }
        self.gain
            .set_property("volume", f64::from(settings.volume) / 100.0);
        self.gain.set_property("mute", settings.muted);
        Ok(())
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
        drop(self.microphone.take());
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

const OUTPUT_SINK: &str = "network-audio-sink";
const START_TIMEOUT: Duration = Duration::from_secs(12);

type AudioSetup = (
    Receiver,
    String,
    crate::ice::CandidateFilter,
    Option<String>,
);

struct Attempt {
    request: u32,
    sid: Option<i64>,
    deadline: Instant,
    preparing: Option<mpsc::Receiver<Result<AudioSetup>>>,
    receiver: Option<Receiver>,
    filter: Option<crate::ice::CandidateFilter>,
    reverse: Option<Reverse>,
}

struct Reverse {
    sid: i64,
    ready: bool,
    requested: bool,
}

fn mic_state(sid: i64, active: bool) -> Value {
    message(
        4,
        json!({"sessionId": sid, "state": if active { 1 } else { 2 }, "reason": 0, "msg": ""}),
    )
}

impl Attempt {
    fn sync_mic(&mut self, daemon: &crate::Daemon, call_active: bool) -> Result<()> {
        let (Some(reverse), Some(receiver)) = (&self.reverse, &mut self.receiver) else {
            return Ok(());
        };
        let connected = receiver
            .webrtc
            .property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state")
            == gst_webrtc::WebRTCPeerConnectionState::Connected;
        let Some(mic) = &mut receiver.microphone else {
            return Ok(());
        };
        let active = call_active && reverse.ready && reverse.requested && connected;
        if mic.active != active {
            mic.set_active(active)?;
            daemon.send(SERVICE, mic_state(reverse.sid, active));
        }
        Ok(())
    }
}

/// One phone-wide audio session shared by streamed media and cellular calls.
pub struct Controller {
    enabled: bool,
    connected: bool,
    mic_enabled: bool,
    call: Option<String>,
    restart_after: Option<Instant>,
    next_request: u32,
    attempt: Option<Attempt>,
    error: Option<String>,
    playback: Playback,
}

impl Controller {
    pub fn new(enabled: bool, connected: bool) -> Self {
        let next_request = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| (d.as_nanos() % i32::MAX as u128) as u32 + 1);
        Self {
            enabled,
            connected,
            mic_enabled: false,
            call: None,
            restart_after: None,
            next_request,
            attempt: None,
            error: None,
            playback: Playback::default(),
        }
    }

    pub fn playback(&mut self, req: &Value) -> Result<Value> {
        let next = self.playback.updated(req)?;
        let receiver = self.attempt.as_ref().and_then(|a| a.receiver.as_ref());
        if self.playback != next {
            if let Some(receiver) = receiver {
                receiver.apply_playback(&next, self.playback.output != next.output)?;
            }
            self.playback = next;
        }
        Ok(json!({
            "ok": true, "volume": self.playback.volume, "muted": self.playback.muted,
            "output": self.playback.output,
            "canSwitchOutput": receiver.is_none_or(|r| r.pulse_output().is_some()),
        }))
    }

    pub fn set_connected(&mut self, daemon: &crate::Daemon, connected: bool) {
        self.connected = connected;
        if !connected {
            self.shutdown(daemon, false);
        }
    }

    pub fn enable(&mut self, enabled: bool, daemon: &crate::Daemon) {
        self.enabled = enabled;
        self.error = None;
        if !enabled && !self.wants_call() {
            self.stop(daemon, true);
        }
    }

    pub fn enable_mic(&mut self, enabled: bool, daemon: &crate::Daemon) {
        if self.mic_enabled != enabled || self.error.is_some() {
            self.mic_enabled = enabled;
            if self.attempt.is_some() {
                // Give Android time to release the previous audio channel before the new offer.
                self.restart_after = Some(Instant::now() + Duration::from_secs(2));
            }
            self.stop(daemon, true);
        }
    }

    fn wants_call(&self) -> bool {
        self.mic_enabled && self.call.is_some()
    }

    pub fn on_notification(&mut self, daemon: &crate::Daemon, notification: &Value, visible: bool) {
        let had_call = self.call.is_some();
        if !self.connected || !track_call(&mut self.call, notification) || !self.mic_enabled {
            return;
        }
        if had_call {
            if let Some(attempt) = &mut self.attempt {
                if let Some(reverse) = &mut attempt.reverse {
                    reverse.requested = false;
                }
                if let Err(error) = attempt.sync_mic(daemon, false) {
                    self.fail(daemon, error.to_string(), true);
                    return;
                }
            }
            self.error = None;
        }
        self.update(daemon, visible);
    }

    pub fn shutdown(&mut self, daemon: &crate::Daemon, tell_phone: bool) {
        self.call = None;
        self.stop(daemon, tell_phone);
    }

    fn stop(&mut self, daemon: &crate::Daemon, tell_phone: bool) {
        if let Some(attempt) = self.attempt.take() {
            let stop = message(
                5,
                json!({"requestId": attempt.request, "sessionId": attempt.sid.unwrap_or(0)}),
            );
            drop(attempt);
            if tell_phone {
                daemon.send(SERVICE, stop);
            }
        }
        self.error = None;
    }

    fn fail(&mut self, daemon: &crate::Daemon, reason: String, tell_phone: bool) {
        eprintln!("network audio: {reason}");
        self.stop(daemon, tell_phone);
        self.error = Some(reason);
    }

    pub fn update(&mut self, daemon: &crate::Daemon, visible: bool) {
        let call_active = self.wants_call();
        if !self.connected || !(self.enabled && visible || call_active) {
            self.stop(daemon, true);
            return;
        }
        if self.error.is_some() || self.restart_after.is_some_and(|time| Instant::now() < time) {
            return;
        }
        self.restart_after = None;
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
                reverse: None,
            });
            return;
        };
        if let Some(preparing) = &attempt.preparing {
            match preparing.try_recv() {
                Ok(Ok((receiver, answer, filter, missing_output))) => {
                    if missing_output.is_some() && self.playback.output == missing_output {
                        self.playback.output = None;
                    }
                    if receiver
                        .apply_playback(&self.playback, self.playback.output.is_some())
                        .is_err()
                    {
                        self.playback.output = None;
                        let _ = receiver.apply_playback(&self.playback, false);
                    }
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
            self.fail(daemon, format!("network audio failed: {error}"), true);
        } else if self.mic_enabled && state == gst_webrtc::WebRTCPeerConnectionState::Disconnected {
            self.call = None;
            self.fail(daemon, "call audio disconnected".into(), true);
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
        } else if let Err(error) = attempt.sync_mic(daemon, call_active) {
            self.fail(daemon, error.to_string(), true);
        }
    }

    pub fn on_frame(&mut self, daemon: &crate::Daemon, msg: &Value) {
        if let Err(error) = self.handle_frame(daemon, msg) {
            self.fail(daemon, error.to_string(), true);
        }
    }

    fn handle_frame(&mut self, daemon: &crate::Daemon, msg: &Value) -> Result<()> {
        let call_active = self.wants_call();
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
                let mic_source = self.mic_enabled.then_some("pulsesrc");
                let output = self.playback.output.clone();
                std::thread::Builder::new()
                    .name("smartconnect-audio-setup".into())
                    .spawn(move || {
                        let address = crate::daemon_status()
                            .as_ref()
                            .and_then(crate::ice::pc_address_from_status);
                        let filter = crate::ice::CandidateFilter::current(address);
                        let missing_output = output
                            .filter(|id| !playback_outputs().iter().any(|(key, _)| key == id));
                        let _ =
                            tx.send(Receiver::new(&offer, "autoaudiosink", mic_source).map(
                                |(receiver, answer)| (receiver, answer, filter, missing_output),
                            ));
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
            Some(1)
                if body["protocol"] == 1
                    && attempt
                        .receiver
                        .as_ref()
                        .is_some_and(|r| r.microphone.is_some())
                    && attempt.reverse.is_none() =>
            {
                let Some(request) = body["requestId"]
                    .as_i64()
                    .filter(|id| (0..=i32::MAX.into()).contains(id))
                else {
                    return Ok(());
                };
                let mut sid = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_micros() as i64;
                if attempt.sid == Some(sid) {
                    sid += 1;
                }
                attempt.reverse = Some(Reverse {
                    sid,
                    ready: false,
                    requested: false,
                });
                daemon.send(
                    SERVICE,
                    message(
                        2,
                        json!({
                            "error": 0, "requestId": request, "sessionId": sid, "protocol": 1,
                            "freq": 48000, "format": 1, "channels": 2, "encoding": 16, "hb": 30,
                        }),
                    ),
                );
            }
            Some(cmd @ (3 | 5 | 6 | 7)) => {
                if let Some(reverse) = &mut attempt.reverse
                    && body["sessionId"].as_i64() == Some(reverse.sid)
                {
                    match cmd {
                        3 if !reverse.ready && body["error"] == 0 => {
                            reverse.ready = true;
                            daemon.send(SERVICE, mic_state(reverse.sid, false));
                        }
                        6 if reverse.ready => reverse.requested = call_active,
                        5 | 7 => reverse.requested = false,
                        _ => {}
                    }
                    attempt.sync_mic(daemon, call_active)?;
                    if cmd == 5 {
                        attempt.reverse = None;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn status(&self) -> Value {
        use gst_webrtc::WebRTCPeerConnectionState as State;
        let mic_active = self
            .attempt
            .as_ref()
            .and_then(|a| a.receiver.as_ref())
            .and_then(|r| r.microphone.as_ref())
            .is_some_and(|mic| mic.active);
        let (status, message) = match (self.enabled, &self.error, &self.attempt) {
            (false, _, _) if !self.mic_enabled => ("disabled", "Network audio is off"),
            _ if !self.connected => ("disconnected", "Connect your phone to use network audio"),
            (_, None, None) if self.mic_enabled && !self.enabled => {
                ("waiting-for-call", "Waiting for a phone call")
            }
            (_, Some(error), _) => ("error", error.as_str()),
            (_, None, None) => (
                "waiting-for-stream",
                "Open a streamed phone window to start network audio",
            ),
            (_, None, Some(attempt)) => match &attempt.receiver {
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
                        if self.wants_call() {
                            (
                                "waiting-for-audio",
                                "Check the call's audio output on the phone",
                            )
                        } else {
                            (
                                "waiting-for-audio",
                                "Play media in a streamed app and check the phone's audio output",
                            )
                        }
                    } else {
                        ("connecting", "Connecting to the phone's audio stream")
                    }
                }
            },
        };
        json!({
            "ok": true, "enabled": self.enabled, "status": status, "message": message,
            "microphoneEnabled": self.mic_enabled, "microphoneActive": mic_active,
            "callActive": self.call.is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_patch_keeps_volume_and_mute_independent() {
        let current = Playback::default();
        let quieter = current.updated(&json!({"volume": 35})).unwrap();
        let muted = quieter.updated(&json!({"muted": true})).unwrap();
        assert_eq!(muted.volume, 35);
        assert!(muted.muted);
        let unmuted = muted.updated(&json!({"muted": false})).unwrap();
        assert_eq!(unmuted.volume, 35);
        assert!(!unmuted.muted);
        assert!(muted.updated(&json!({"volume": 150})).is_err());
        assert!(muted.updated(&json!({"output": true})).is_err());
    }

    #[test]
    fn native_call_gate_tracks_the_call_and_ignores_unrelated_notifications() {
        let mut call = None;
        let event = |key, event, call_type, pkg| {
            json!({
                "key": key, "type": 6, "event": event,
                "data": {"callType": call_type, "package_name": pkg}
            })
        };
        let dialer = "com.google.android.dialer";
        track_call(&mut call, &event("call", 0, 1, dialer));
        assert_eq!(call, None);
        track_call(&mut call, &event("call", 1, 2, dialer));
        track_call(&mut call, &event("other", 0, 2, "org.example.recorder"));
        assert_eq!(call.as_deref(), Some("call"));
        track_call(&mut call, &event("other", 2, 0, dialer));
        assert_eq!(call.as_deref(), Some("call"));
        track_call(&mut call, &json!({"key":"call","event":2}));
        assert_eq!(call, None);
    }

    #[test]
    fn call_opt_in_starts_and_stops_audio_without_a_streaming_window() {
        use std::io::{BufRead, BufReader};
        use std::os::unix::net::UnixStream;
        let (cmd, peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let daemon = crate::Daemon {
            cmd: Mutex::new(cmd),
        };
        let mut audio = Controller::new(false, true);
        let call = json!({
            "key": "active-call", "type": 6, "event": 1,
            "data": {"callType": 2, "package_name": "com.google.android.dialer"}
        });
        audio.on_notification(&daemon, &call, false);
        assert!(audio.attempt.is_none());
        audio.enable_mic(true, &daemon);
        audio.update(&daemon, false);
        assert!(audio.attempt.is_some());
        assert_eq!(audio.status()["microphoneActive"], false);
        audio.on_notification(&daemon, &json!({"key":"active-call","event":2}), false);
        assert!(audio.attempt.is_none());
        let commands: Vec<Value> = BufReader::new(peer)
            .lines()
            .take(2)
            .map(|line| serde_json::from_str(&line.unwrap()).unwrap())
            .collect();
        assert_eq!(commands[0]["data"]["cmd"], 1);
        assert_eq!(commands[1]["data"]["cmd"], 5);
    }

    #[test]
    fn lost_phone_session_stops_audio_and_blocks_restart_until_reconnect() {
        let (cmd, _) = std::os::unix::net::UnixStream::pair().unwrap();
        let daemon = crate::Daemon {
            cmd: Mutex::new(cmd),
        };
        let mut audio = Controller::new(true, true);
        audio.update(&daemon, true);
        assert!(audio.attempt.is_some());
        audio.set_connected(&daemon, false);
        assert!(audio.attempt.is_none());
        audio.update(&daemon, true);
        assert!(audio.attempt.is_none());
        assert_eq!(audio.status()["status"], "disconnected");
        audio.set_connected(&daemon, true);
        audio.update(&daemon, true);
        assert!(audio.attempt.is_some());
    }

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
        let mut audio = Controller::new(false, true);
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
        run_webrtc_loopback(false);
    }

    #[test]
    #[ignore = "requires the GStreamer WebRTC and Opus plugins and local UDP sockets"]
    fn duplex_connection_sends_audio_and_closes_the_input_on_pause() {
        run_webrtc_loopback(true);
    }

    fn run_webrtc_loopback(duplex: bool) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        gst::init().unwrap();
        let sender = gst::parse::launch(concat!(
            "audiotestsrc is-live=true ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ",
            "! opusenc ! rtpopuspay pt=111 ! application/x-rtp,media=audio,encoding-name=OPUS,clock-rate=48000,encoding-params=(string)2,payload=111 ",
            "! webrtcbin name=phone bundle-policy=max-bundle ",
            "phone. ! queue ! rtpopusdepay ! opusdec ! audioconvert ! audio/x-raw,format=S16LE ! ",
            "fakesink name=phone_sink async=false sync=false signal-handoffs=true",
        )).unwrap().downcast::<gst::Pipeline>().unwrap();
        let peer = sender.by_name("phone").unwrap();
        let heard = Arc::new(AtomicUsize::new(0));
        let count = heard.clone();
        let tone = Arc::new(AtomicUsize::new(0));
        let tone_buffers = tone.clone();
        sender
            .by_name("phone_sink")
            .unwrap()
            .connect("handoff", false, move |args| {
                let buffer = args[1].get::<gst::Buffer>().ok()?;
                let map = buffer.map_readable().ok()?;
                if map
                    .as_slice()
                    .chunks_exact(2)
                    .any(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 1000)
                {
                    tone_buffers.fetch_add(1, Ordering::Relaxed);
                }
                count.fetch_add(1, Ordering::Relaxed);
                None
            });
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
            let (mut rx, answer) = {
                let offer_sdp = offer.sdp().as_text()?;
                let source = duplex.then_some("audiotestsrc is-live=true");
                Receiver::new(&offer_sdp, "fakesink sync=false async=false", source)
                    .with_context(|| format!("synthetic Opus offer:\n{offer_sdp}"))?
            };
            rx.apply_playback(
                &Playback {
                    volume: 35,
                    muted: true,
                    output: None,
                },
                false,
            )?;
            assert!((rx.gain.property::<f64>("volume") - 0.35).abs() < 1e-6);
            assert!(rx.gain.property::<bool>("mute"));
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
                    if !duplex {
                        return Ok(());
                    }
                    if heard.load(Ordering::Relaxed) > 0 {
                        let mic = rx.microphone.as_mut().unwrap();
                        assert_eq!(mic.source.current_state(), gst::State::Null);
                        mic.set_active(true)?;
                        assert_eq!(mic.source.current_state(), gst::State::Playing);
                        while tone.load(Ordering::Relaxed) == 0 && Instant::now() < deadline {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        ensure!(
                            tone.load(Ordering::Relaxed) > 0,
                            "peer did not receive the test microphone's tone"
                        );
                        mic.set_active(false)?;
                        assert_eq!(mic.source.current_state(), gst::State::Null);
                        return Ok(());
                    }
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
        let (_, answer) = Receiver::new(offer, "fakesink", None).unwrap();
        assert!(answer.lines().any(|line| line == "a=group:BUNDLE 0"));
        assert!(answer.lines().any(|line| line == "a=recvonly"));

        let (duplex, answer) =
            Receiver::new(offer, "fakesink", Some("audiotestsrc is-live=true")).unwrap();
        assert!(answer.lines().any(|line| line == "a=group:BUNDLE 0"));
        assert!(answer.lines().any(|line| line == "a=sendrecv"));
        let mic = duplex.microphone.as_ref().unwrap();
        assert_eq!(mic.source.current_state(), gst::State::Null);
    }
}
