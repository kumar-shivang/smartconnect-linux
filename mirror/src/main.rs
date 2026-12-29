//! smartconnect-mirror: shows the phone screen and phone apps in Linux windows.
//! Specs: evidence-2026-10-20/mirroring-spec.md and appstream-and-display-spec.md (section A).
//!
//! smartconnectd relays the signalling over its control socket (`watch` svc 1/15/16/17, `send`);
//! every stream (the whole-screen mirror, Ready For desktop, or one phone app) is its own WebRTC
//! session with its own GStreamer pipeline (`webrtcbin` answerer for the phone's H.264 track) and
//! window.
//!
//!   mirror:     PC svc1 cmd1 (view=1) → phone svc15 cmd2 {pkg:"mirror"} → PC svc15 cmd1
//!   view (phone tile): phone svc1 cmd0 {view} → PC svc1 cmd1 {view, reply:1} → phone svc15 cmd2 {pkg:"mirror"|"desktop"|…}
//!   app (PC):   PC svc15 cmd1 {pkg,cmp,userId,source:0}
//!   app (phone, e.g. notification "Open"): phone svc15 cmd2 {pkg,pkgName,icon,source:1} → PC cmd1 (echo, source:1)
//!   then per session: phone cmd3 (offer, sessionId) → PC cmd4 (answer); cmd20 ICE both ways;
//!   phone cmd8 state:1 {displayId} (svc 16 input target); PC cmd9 heartbeat /30 s; PC cmd7 close.
//!
//! Notification action buttons (daemon local event, see actions.rs) are answered without a window
//! and closed again once the phone has fired the intent.
//!
//! Modes:
//!   smartconnect-mirror                  whole-screen mirror (exits when it ends)
//!   smartconnect-mirror --desktop        Ready For desktop on a phone virtual display (exits when it ends)
//!   smartconnect-mirror --host           long-running stream host (phone-initiated streams + control socket)
//!   smartconnect-mirror --app PKG [CMP]  stream one app (via the host if one runs, else standalone)
//!   smartconnect-mirror --list-apps      print the phone's app list (svc 17)
//!   smartconnect-mirror --sessions       list the host's open sessions

mod actions;
mod dnd;
mod ice;
mod icons;
mod winicon;
mod keys;
mod network_audio;
mod resize;
mod rotation;
mod views;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use gst::glib;
use gst::prelude::*;
use serde_json::{Value, json};

use keys::*;

/// How often the host checks app windows for a new size (when resizing is enabled).
const RESIZE_POLL: Duration = Duration::from_millis(250);

fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir)
}
fn socket_path() -> PathBuf {
    runtime_dir().join("smartconnectd.sock")
}
fn host_socket_path() -> PathBuf {
    runtime_dir().join("smartconnect-mirror.sock")
}
fn apps_cache_path() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    base.join("smartconnect/apps.json")
}

/// The phone calls `releaseAllSessions()` whenever a cmd 1 carries a different `instanceId` than the
/// previous one, so every process (mirror, host, one-shot --app) shares one id per login session.
fn instance_id() -> i64 {
    let path = runtime_dir().join("smartconnect-mirror.instance");
    if let Some(id) = std::fs::read_to_string(&path).ok().and_then(|s| s.trim().parse().ok()) {
        return id;
    }
    let id = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(1);
    let _ = std::fs::write(&path, id.to_string());
    id
}

/// The daemon's `status` (plain-line command) on a fresh connection; `pcAddress` picks our ICE address.
fn daemon_status() -> Option<Value> {
    let mut s = UnixStream::connect(socket_path()).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(b"status\n").ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

/// The daemon's command connection (send-only; replies are drained by a thread).
struct Daemon {
    cmd: Mutex<UnixStream>,
}

impl Daemon {
    fn connect() -> Result<Arc<Self>> {
        let cmd = UnixStream::connect(socket_path()).context("is smartconnectd running?")?;
        let drain = cmd.try_clone()?;
        std::thread::spawn(move || {
            for line in BufReader::new(drain).lines().map_while(Result::ok) {
                if line.contains("\"ok\":false") {
                    eprintln!("daemon: {line}");
                }
            }
        });
        Ok(Arc::new(Daemon { cmd: Mutex::new(cmd) }))
    }

    fn send(&self, service: i64, data: Value) {
        let line = json!({ "cmd": "send", "service": service, "data": data }).to_string() + "\n";
        if let Err(e) = self.cmd.lock().unwrap().write_all(line.as_bytes()) {
            eprintln!("daemon write failed: {e}");
        }
    }

    fn send15(&self, cmd: i64, data: Option<Value>) {
        let mut msg = json!({ "ver": "1", "cmd": cmd });
        if let Some(d) = data {
            msg["data"] = d;
        }
        self.send(15, msg);
    }

    fn input(&self, cmd: i64, data: Value) {
        self.send(16, json!({ "cmd": cmd, "data": data, "messageId": 0, "instanceId": 0 }));
    }
}

/// Streams phone frames (and daemon-local events) for `services` into `tx` as `Ev::Phone`.
fn watch(services: &[i64], tx: mpsc::Sender<Ev>) -> Result<()> {
    let watch = UnixStream::connect(socket_path()).context("is smartconnectd running?")?;
    (&watch).write_all(format!("{}\n", json!({ "cmd": "watch", "services": services })).as_bytes())?;
    std::thread::spawn(move || {
        for line in BufReader::new(watch).lines().map_while(Result::ok) {
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if let Some(svc) = v.get("service").and_then(Value::as_i64) {
                    let _ = tx.send(Ev::Phone(svc, v["data"].clone()));
                }
            }
        }
        eprintln!("daemon closed the watch stream");
        let _ = tx.send(Ev::DaemonGone);
    });
    Ok(())
}

fn watch_phone_connection(tx: mpsc::Sender<Ev>) -> Result<()> {
    let mut socket = UnixStream::connect(socket_path())?;
    socket.write_all(b"subscribe\n")?;
    std::thread::spawn(move || {
        let mut last = None;
        for line in BufReader::new(socket).lines().map_while(Result::ok) {
            let Ok(status) = serde_json::from_str::<Value>(&line) else { continue };
            let Some(connected) = status["connected"].as_bool() else { continue };
            if last != Some(connected) {
                last = Some(connected);
                if tx.send(Ev::PhoneConnected(connected)).is_err() {
                    return;
                }
            }
        }
        let _ = tx.send(Ev::PhoneConnected(false));
    });
    Ok(())
}

enum Ev {
    Phone(i64, Value),
    DaemonGone,
    PhoneConnected(bool),
    /// A command on the host's control socket, with where to send the one-line reply.
    Ctl(Value, mpsc::Sender<String>),
}

// ---------------------------------------------------------------------------------------------
// One stream session = one webrtcbin pipeline = one window (or none, for a background action).

#[derive(Default)]
struct SessState {
    mid: String,
    playback_key: bool,
    answered: bool,
    pending_local: Vec<(u32, String)>,
    /// The phone's virtual display for this session (svc 16 input target).
    display_id: Option<i64>,
    cap_requested: HashSet<i64>,
    /// Modifier keys currently held on the phone, as (scancode, flags).
    held_mods: HashSet<(i64, i64)>,
    scroll_acc: f64,
    /// Since when ICE has been failed/disconnected/closed (set from webrtcbin's thread).
    ice_bad_since: Option<Instant>,
    closing: bool,
    /// Headless (background action) sessions: when to close.
    headless: Option<actions::HeadlessTimer>,
    resize: resize::ResizeDebouncer,
    /// The display rotation the phone reported (svc 15 cmd 16, 0-3; see rotation.rs).
    rotation: i64,
    /// Whether the window currently has the shape of a quarter-turned picture.
    window_turned: bool,
    /// Last time `log_stats` ran (MIRROR_STATS=1).
    last_stats: Option<Instant>,
}

/// Jitterbuffer latency in ms. Measured over Wi-Fi on a phone stream: 100 ms gave about 110 keyframe
/// requests a minute, 200-250 ms about 25-30, 500 ms about 1, and 1000 ms none. It is a ceiling on how
/// long a missing packet may hold the picture while its retransmission is awaited, not a delay added
/// to every frame: with 1000 ms the first new frame still arrived about 155 ms after a scroll input.
const DEFAULT_LATENCY_MS: u32 = 1000;

/// `MIRROR_FRAMELOG=1`: every frame time and RTP/ICE event of one session as CSV
/// (`<cache>/smartconnect-linux/frames/frames-<pkg>-lat<ms>-<sid>.csv`), to plot how stalls are
/// distributed. Columns: `t_ms,event,…` with t_ms since the session was created; events are
/// `a` (frame left h264parse), `s` (decoded picture reached the sink), `r,<received>,<lost>,<nack>,<pli>,<fir>,<jitter_s>`,
/// `q,<buffers>,<ms>` (decode queue) and `i,<ICE state>`.
struct FrameLog {
    t0: Instant,
    out: Mutex<std::io::BufWriter<std::fs::File>>,
}

impl FrameLog {
    fn open(sid: i64, pkg: &str, latency_ms: u32) -> Option<Arc<Self>> {
        std::env::var_os("MIRROR_FRAMELOG")?;
        let dir = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"))
            .join("smartconnect-linux")
            .join("frames");
        std::fs::create_dir_all(&dir).ok()?;
        let safe: String = pkg.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' }).collect();
        let file = std::fs::File::create(dir.join(format!("frames-{safe}-lat{latency_ms}-{sid}.csv"))).ok()?;
        let mut out = std::io::BufWriter::new(file);
        let unix = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let _ = writeln!(out, "# pkg={pkg} latency_ms={latency_ms} started_unix={} started_unix_ms={}", unix.as_secs(), unix.as_millis());
        let _ = writeln!(out, "t_ms,event,v1,v2,v3,v4,v5");
        Some(Arc::new(Self { t0: Instant::now(), out: Mutex::new(out) }))
    }

    fn line(&self, rest: &str) {
        let ms = self.t0.elapsed().as_secs_f64() * 1000.0;
        let _ = writeln!(self.out.lock().unwrap(), "{ms:.1},{rest}");
    }

    fn flush(&self) {
        let _ = self.out.lock().unwrap().flush();
    }
}

/// RTP header extension carrying the transport-wide sequence number (congestion feedback).
/// How long after a session starts the window lookup may fall back from `_NET_CLIENT_LIST` to searching
/// the window tree (which can return a window manager's frame instead of the window itself).
const TREE_SEARCH_AFTER: Duration = Duration::from_secs(8);

/// Frame timestamps for MIRROR_STATS: when each frame left `h264parse` (arrived) and when its
/// decoded picture left `videoflip` (about to be shown).
#[derive(Default)]
struct FrameTimes {
    arrived: Vec<Instant>,
    shown: Vec<Instant>,
}

/// "n=… fps=… gap p50/p95/max ms" for a list of timestamps.
fn gap_summary(t: &[Instant], secs: f64) -> String {
    let mut g: Vec<f64> = t.windows(2).map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0).collect();
    if g.is_empty() {
        return format!("n={} fps={:.1}", t.len(), t.len() as f64 / secs);
    }
    g.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| g[((g.len() - 1) as f64 * q) as usize];
    format!("n={} fps={:.1} gap_ms p50={:.0} p95={:.0} max={:.0}", t.len(), t.len() as f64 / secs, at(0.5), at(0.95), g[g.len() - 1])
}

struct Session {
    sid: i64,
    pkg: String,
    user_id: Value,
    cmp: Value,
    shortcut_id: Value,
    /// A notification action running without a window (video goes to a fakesink).
    headless: bool,
    d: Arc<Daemon>,
    st: Mutex<SessState>,
    pipeline: gst::Pipeline,
    webrtc: gst::Element,
    title: Mutex<String>,
    tag: Mutex<Option<gst::Element>>,
    sink: Mutex<Option<gst::Element>>,
    /// `videoflip` in the decode chain, turned by the phone's reported rotation.
    flip: Mutex<Option<gst::Element>>,
    /// The video window's X11 id once known, and the title last written to it.
    xwin: Mutex<Option<(u32, String)>>,
    /// When the session was created (see `TREE_SEARCH_AFTER`).
    started: Instant,
    /// The window that already has our icon and class.
    styled: Mutex<Option<u32>>,
    /// When this stream's launcher file was first written, and the name it carries (rewritten when the
    /// title learns the app's name).
    launcher: Mutex<Option<(Instant, String)>>,
    /// The video window found by its title (sinks that don't expose a handle), once known.
    found_win: Mutex<Option<u32>>,
    watched_win: Mutex<Option<u32>>,
    frames: Arc<Mutex<FrameTimes>>,
    framelog: Option<Arc<FrameLog>>,
    queue: Mutex<Option<gst::Element>>,
}

/// What a new session is: the phone's ids for it plus how we show it.
struct SessionInfo {
    sid: i64,
    pkg: String,
    user_id: Value,
    cmp: Value,
    shortcut_id: Value,
    title: String,
    headless: bool,
}

impl Session {
    fn new(info: SessionInfo, filter: ice::CandidateFilter, d: Arc<Daemon>) -> Result<Arc<Self>> {
        let SessionInfo { sid, pkg, user_id, cmp, shortcut_id, title, headless } = info;
        let pipeline = gst::Pipeline::with_name(&format!("session-{sid}"));
        let webrtc = gst::ElementFactory::make("webrtcbin").property_from_str("bundle-policy", "max-bundle").build()?;
        pipeline.add(&webrtc)?;
        // How long the jitterbuffer waits for a missing or late packet (and its retransmission)
        // before giving up and asking for a keyframe. webrtcbin's own default (200 ms) gave up too
        // early over Wi-Fi; see DEFAULT_LATENCY_MS.
        // `MIRROR_LATENCY=<ms>` overrides it.
        webrtc.set_property("latency", smartconnect_rtc::latency_from_env("MIRROR_LATENCY").unwrap_or(DEFAULT_LATENCY_MS));
        // The receive-only video transceiver with the congestion extension and NACK (see the crate's docs).
        smartconnect_rtc::add_video_receiver(&webrtc);
        let framelog = FrameLog::open(sid, &pkg, webrtc.property::<u32>("latency"));
        let s = Arc::new(Session {
            sid,
            pkg,
            user_id,
            cmp,
            shortcut_id,
            headless,
            d,
            st: Mutex::default(),
            pipeline: pipeline.clone(),
            webrtc: webrtc.clone(),
            title: Mutex::new(title),
            tag: Mutex::new(None),
            sink: Mutex::new(None),
            flip: Mutex::new(None),
            xwin: Mutex::new(None),
            started: Instant::now(),
            styled: Mutex::new(None),
            launcher: Mutex::new(None),
            found_win: Mutex::new(None),
            watched_win: Mutex::new(None),
            frames: Arc::default(),
            framelog,
            queue: Mutex::new(None),
        });
        {
            let w = Arc::downgrade(&s);
            webrtc.connect("on-ice-candidate", false, move |args| {
                let (mline, cand) = (args[1].get::<u32>().ok()?, args[2].get::<String>().ok()?);
                if !filter.allows(&cand) {
                    return None; // docker/VPN/other networks: the phone would try them all
                }
                let s = w.upgrade()?;
                let answered = s.st.lock().unwrap().answered;
                if answered {
                    s.send_candidate(mline, &cand);
                } else {
                    s.st.lock().unwrap().pending_local.push((mline, cand));
                }
                None
            });
        }
        {
            let w = Arc::downgrade(&s);
            webrtc.connect_notify(Some("ice-connection-state"), move |wb, _| {
                use gst_webrtc::WebRTCICEConnectionState as S;
                let state: S = wb.property("ice-connection-state");
                if let Some(s) = w.upgrade() {
                    println!("[{}] ICE: {state:?}", s.sid);
                    if let Some(fl) = &s.framelog {
                        fl.line(&format!("i,{state:?}"));
                    }
                    let bad = matches!(state, S::Failed | S::Disconnected | S::Closed);
                    let mut st = s.st.lock().unwrap();
                    st.ice_bad_since = if bad { st.ice_bad_since.or_else(|| Some(Instant::now())) } else { None };
                }
            });
        }
        {
            let w = Arc::downgrade(&s);
            webrtc.connect_pad_added(move |_, pad| {
                if pad.direction() != gst::PadDirection::Src {
                    return;
                }
                let Some(s) = w.upgrade() else { return };
                // Never panic here: this runs on a GStreamer streaming thread (a panic aborts the process).
                if let Err(e) = s.attach_decoder(pad) {
                    eprintln!("[{}] could not attach the decoder: {e:#}", s.sid);
                }
            });
        }
        pipeline.set_state(gst::State::Playing)?;
        Ok(s)
    }

    fn attach_decoder(self: &Arc<Self>, pad: &gst::Pad) -> Result<()> {
        if self.headless {
            // No window: keep the stream flowing (an unlinked pad would error the pipeline).
            let bin = gst::parse::bin_from_description("queue ! fakesink sync=false async=false", true)?;
            self.pipeline.add(&bin)?;
            pad.link(&bin.static_pad("sink").context("fakesink bin has no sink pad")?)?;
            bin.sync_state_with_parent()?;
            return Ok(());
        }
        println!("[{}] video arriving: {:?}", self.sid, pad.current_caps().map(|c| c.to_string()));
        let desc = format!(
            "queue name=dq ! {} ! h264parse name=parse ! {} ! videoconvert name=conv ! videoflip name=flip ! taginject name=tag ! {} name=sink sync=false",
            smartconnect_rtc::H264_DEPAY,
            pick_decoder(),
            pick_sink()
        );
        let bin = gst::parse::bin_from_description(&desc, true)?;
        let tag = bin.by_name("tag").context("no taginject")?;
        tag.set_property("tags", title_tags(&self.title.lock().unwrap()));
        *self.tag.lock().unwrap() = Some(tag);
        *self.sink.lock().unwrap() = bin.by_name("sink");
        *self.flip.lock().unwrap() = bin.by_name("flip");
        *self.queue.lock().unwrap() = bin.by_name("dq");
        if std::env::var_os("MIRROR_STATS").is_some() || self.framelog.is_some() {
            let stamp = |el: &str, shown: bool| {
                let frames = self.frames.clone();
                let framelog = self.framelog.clone();
                if let Some(pad) = bin.by_name(el).and_then(|e| e.static_pad("src")) {
                    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                        let mut f = frames.lock().unwrap();
                        let v = if shown { &mut f.shown } else { &mut f.arrived };
                        v.push(Instant::now());
                        if let Some(fl) = &framelog {
                            fl.line(if shown { "s" } else { "a" });
                        }
                        gst::PadProbeReturn::Ok
                    });
                }
            };
            stamp("parse", false);
            stamp("flip", true);
        }
        {
            // A rotation reported before the video arrived applies from the first frame.
            let mut st = self.st.lock().unwrap();
            st.window_turned = rotation::is_turned(st.rotation, rotation::mode_from_env());
            self.apply_rotation(st.rotation);
        }
        self.pipeline.add(&bin)?;
        // Link before starting the bin, then bring it up to the pipeline's state.
        pad.link(&bin.static_pad("sink").context("decoder bin has no sink pad")?)?;
        bin.sync_state_with_parent()?;
        // The video sink sends pointer/keyboard navigation events upstream; turn them into input.
        // Tapped on videoflip's output side, before it maps them back into the sent (unturned)
        // frame: the phone wants positions in the upright picture it shows, not in that frame.
        let flip = bin.by_name("flip").context("no videoflip")?;
        let w = Arc::downgrade(self);
        flip.static_pad("src").context("no src pad")?.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
            if let (Some(s), Some(gst::PadProbeData::Event(ev))) = (w.upgrade(), &info.data) {
                if ev.type_() == gst::EventType::Navigation {
                    s.on_navigation(ev);
                }
            }
            gst::PadProbeReturn::Ok
        });
        Ok(())
    }

    /// The phone turned (or turned back) the display: turn the picture to match. The window changes
    /// shape on the next host tick (`sync_window_shape`).
    fn set_rotation(&self, rot: i64) {
        let changed = std::mem::replace(&mut self.st.lock().unwrap().rotation, rot) != rot;
        if changed {
            println!("[{}] display rotation {rot}: turning the picture {}", self.sid, rotation::direction(rot, rotation::mode_from_env()));
            self.apply_rotation(rot);
        }
    }

    fn apply_rotation(&self, rot: i64) {
        if let Some(flip) = self.flip.lock().unwrap().as_ref() {
            flip.set_property_from_str("video-direction", rotation::direction(rot, rotation::mode_from_env()));
        }
    }

    fn set_title(&self, title: &str) {
        let changed = {
            let mut t = self.title.lock().unwrap();
            std::mem::replace(&mut *t, title.to_owned()) != title
        };
        if changed {
            println!("[{}] title → {title}", self.sid);
            // taginject re-sends its tags downstream on the next buffer; glimagesink retitles the window.
            if let Some(tag) = self.tag.lock().unwrap().as_ref() {
                tag.set_property("tags", title_tags(title));
            }
        }
    }

    fn send_candidate(&self, mline: u32, candidate: &str) {
        let mid = self.st.lock().unwrap().mid.clone();
        let data = json!({ "type": "candidate", "label": mline, "id": mid, "candidate": candidate }).to_string();
        self.d.send15(
            20,
            Some(json!({
                "sessionId": self.sid, "type": "candidate", "userId": self.user_id, "pkg": self.pkg, "data": data,
            })),
        );
    }

    fn add_remote_candidate(&self, body: &Value) -> Result<()> {
        let c: Value = serde_json::from_str(body.get("data").and_then(Value::as_str).unwrap_or("{}"))?;
        if let Some(cand) = c.get("candidate").and_then(Value::as_str) {
            let label = c.get("label").and_then(Value::as_u64).unwrap_or(0) as u32;
            self.webrtc.emit_by_name::<()>("add-ice-candidate", &[&label, &cand]);
        }
        Ok(())
    }

    /// Answers the offer (cmd 4). On the phone, this answer is what creates the app's virtual
    /// display and launches the app on it.
    fn answer(&self, offer_sdp: &str) -> Result<()> {
        let offer_sdp = h264_only(offer_sdp);
        if let Some(mid) = offer_sdp.lines().find_map(|l| l.strip_prefix("a=mid:")) {
            self.st.lock().unwrap().mid = mid.trim().to_owned();
        }
        let sdp = gst_sdp::SDPMessage::parse_buffer(offer_sdp.as_bytes()).map_err(|_| anyhow!("bad offer SDP"))?;
        let offer = gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Offer, sdp);
        let p = gst::Promise::new();
        self.webrtc.emit_by_name::<()>("set-remote-description", &[&offer, &p]);
        p.wait();
        let p = gst::Promise::new();
        self.webrtc.emit_by_name::<()>("create-answer", &[&None::<gst::Structure>, &p]);
        p.wait();
        let reply = p.get_reply().context("no answer")?;
        let answer = reply.value("answer")?.get::<gst_webrtc::WebRTCSessionDescription>()?;
        let text = answer.sdp().as_text()?;
        self.webrtc.emit_by_name::<()>("set-local-description", &[&answer, &None::<gst::Promise>]);
        println!("[{}] answer: {} bytes, H.264={}", self.sid, text.len(), text.contains("H264"));
        self.d.send15(
            4,
            Some(json!({
                "sessionId": self.sid, "error": 0, "isWebRTC": 1, "resize": 0, "userId": self.user_id,
                "webRTCData": json!({ "type": "answer", "sdp": text }).to_string(),
            })),
        );
        let pending = {
            let mut st = self.st.lock().unwrap();
            st.answered = true;
            if self.headless {
                st.headless = Some(actions::HeadlessTimer::new(Instant::now()));
            }
            std::mem::take(&mut st.pending_local)
        };
        for (m, c) in pending {
            self.send_candidate(m, &c);
        }
        Ok(())
    }

    /// Records the session's display id and asks the phone, once per display, for a virtual
    /// keyboard + mouse on it (svc 16 REQUEST_CAP, caps bit0 keyboard | bit1 mouse).
    fn learn_display(&self, body: &Value) {
        let Some(d) = body.get("displayId").and_then(Value::as_i64).filter(|d| *d >= 0) else { return };
        let first = {
            let mut st = self.st.lock().unwrap();
            st.display_id = Some(d);
            st.cap_requested.insert(d)
        };
        if first && !self.headless {
            println!("[{}] input: requesting keyboard+mouse on display {d}", self.sid);
            self.d.input(1, json!({ "ver": 1, "displayId": d, "caps": 3 }));
        }
    }

    /// cmd 3 `width`/`height`: the size the phone currently streams (resize baseline).
    fn learn_stream_size(&self, body: &Value) {
        let dim = |k: &str| body.get(k).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok());
        if let (Some(w), Some(h)) = (dim("width"), dim("height")) {
            self.st.lock().unwrap().resize.set_stream_size(w, h);
        }
    }

    fn display_id(&self) -> Option<i64> {
        self.st.lock().unwrap().display_id
    }

    /// The phone reported the app focused/merged/raised on this session's display: for a background
    /// action that is when it fires the intent.
    fn mark_fired(&self) {
        if let Some(t) = self.st.lock().unwrap().headless.as_mut() {
            println!("[{}] the phone is running the action now", self.sid);
            t.fired(Instant::now());
        }
    }

    fn headless_due(&self, now: Instant) -> Option<&'static str> {
        self.st.lock().unwrap().headless.and_then(|t| t.due(now))
    }

    /// The window's size if it changed and settled (see resize.rs), as a cmd 17 payload.
    fn poll_resize(&self, x: &X11, instance_id: i64, now: Instant) -> Option<Value> {
        if self.headless || self.pkg == "mirror" {
            return None; // the phone never resizes the mirror display
        }
        let display_id = self.display_id()?;
        let (win, _) = self.xwin.lock().unwrap().clone()?;
        let size = x.window_size(win)?;
        let wanted = self.st.lock().unwrap().resize.observe(size, now)?;
        println!("[{}] window is {}x{}: asking the phone to resize display {display_id}", self.sid, wanted.0, wanted.1);
        let t = resize::ResizeTarget {
            display_id,
            pkg: &self.pkg,
            user_id: &self.user_id,
            cmp: &self.cmp,
            shortcut_id: &self.shortcut_id,
            instance_id,
        };
        Some(resize::payload(&t, wanted))
    }

    /// Window pointer/keyboard events (GstNavigation from the video sink) → phone input (svc 16).
    /// Coordinates are already in video-frame pixels, which is what the phone expects.
    fn on_navigation(&self, ev: &gst::EventRef) {
        use gst_video::NavigationEvent as N;
        let Some(d) = self.display_id() else { return };
        let Ok(nav) = N::parse(ev) else { return };
        let pressed = matches!(nav, N::MouseButtonPress { .. } | N::KeyPress { .. });
        let input = |cmd, data| self.d.input(cmd, data);
        match nav {
            N::MouseMove { x, y, .. } => input(4, json!({ "displayId": d, "x": x as i64, "y": y as i64 })),
            N::MouseButtonPress { button: b, x, y, .. } | N::MouseButtonRelease { button: b, x, y, .. } => {
                // X11/GTK number buttons 1..9; GL-on-Wayland passes evdev codes (BTN_LEFT = 272…).
                let b = match b {
                    272 => 1,
                    273 => 3,
                    274 => 2,
                    275 => 8,
                    276 => 9,
                    b => b,
                };
                match b {
                    1..=3 => {
                        input(5, json!({ "displayId": d, "key": b, "x": x as i64, "y": y as i64, "down": pressed }))
                    }
                    // Mouse "back" side button → Android BACK.
                    8 if pressed => self.android_key(d, KEYCODE_BACK),
                    // X11 delivers wheel clicks as buttons 4 (up) / 5 (down).
                    4 | 5 if pressed => {
                        input(5, json!({ "displayId": d, "key": 4, "x": x as i64, "y": y as i64, "down": b == 5 }))
                    }
                    _ => {}
                }
            }
            N::MouseScroll { x, y, delta_y, .. } if delta_y != 0.0 => {
                // X11 sends ±1 per wheel click; Wayland smooth scroll sends ~10 units per notch.
                let unit = if delta_y.abs() <= 1.5 { 1.0 } else { 10.0 };
                let notches = {
                    let mut st = self.st.lock().unwrap();
                    st.scroll_acc += delta_y / unit;
                    let n = st.scroll_acc.trunc();
                    st.scroll_acc -= n;
                    n as i64
                };
                // Phone: BTN_WHEEL `down:true` → content scrolls down. GstNavigation: delta_y > 0 = wheel up.
                for _ in 0..notches.abs() {
                    input(5, json!({ "displayId": d, "key": 4, "x": x as i64, "y": y as i64, "down": notches < 0 }));
                }
            }
            N::KeyPress { key, .. } | N::KeyRelease { key, .. } => self.on_key(d, &key, pressed),
            _ => {}
        }
    }

    fn on_key(&self, d: i64, key: &str, down: bool) {
        let sc = scancode(key);
        // The Super (Windows) key stays with the desktop: GNOME and others act on it even while this
        // window has focus, so forwarding it made both the desktop and the phone react. The phone's
        // Super is Ctrl+Alt+S instead (below).
        if sc.is_some_and(|c| matches!(c, (0x5B | 0x5C, E0))) {
            return;
        }
        let (ctrl, alt, shift, meta, repeat) = {
            let mut st = self.st.lock().unwrap();
            // Auto-repeat of a held modifier must not reach the phone as a fresh press each time.
            let repeat = sc.filter(|c| is_modifier(*c)).is_some_and(|code| !keys::track_modifier(&mut st.held_mods, code, down));
            let h = |c: (i64, i64)| st.held_mods.contains(&c);
            let meta = keys::meta_state(&st.held_mods);
            (h((0x1D, 0)) || h((0x1D, E0)), h((0x38, 0)) || h((0x38, E0)), h((0x2A, 0)) || h((0x36, 0)), meta, repeat)
        };
        if repeat {
            return;
        }
        if matches!(key, "a" | "A") {
            let mut state = self.st.lock().unwrap();
            if state.playback_key || (down && ctrl && alt) {
                let open = down && !state.playback_key;
                state.playback_key = down;
                drop(state);
                if open {
                    open_playback();
                }
                return;
            }
        }
        // Phone navigation bindings (the key itself is swallowed, press and release).
        let phone_key = match key {
            "Escape" if !shift => Some(KEYCODE_BACK),
            "h" | "H" if ctrl && alt => Some(KEYCODE_HOME),
            // Mobile desktop has no Android Recents; Ctrl+Alt+R is Alt+Tab there (below).
            "r" | "R" if ctrl && alt && self.pkg != "desktop" => Some(KEYCODE_APP_SWITCH),
            "b" | "B" if ctrl && alt => Some(KEYCODE_BACK),
            _ => None,
        };
        if let Some(k) = phone_key {
            if down {
                self.android_key(d, k);
            }
            return;
        }
        // Ctrl+Alt+R in mobile desktop: Alt+Tab (the desktop's app switcher; GNOME keeps the real
        // Alt+Tab). Ctrl is released on the phone and Alt stays down there, so each further R while
        // Ctrl+Alt are held moves on, and letting go of Alt picks the app.
        if matches!(key, "r" | "R") && ctrl && alt && self.pkg == "desktop" {
            if down {
                let held: Vec<(i64, i64)> = self.st.lock().unwrap().held_mods.iter().copied().filter(|c| c.0 == 0x1D).collect();
                for (code, flags) in held {
                    self.d.input(3, json!({ "displayId": d, "flags": flags, "key": code, "down": false, "metaState": keys::META_ALT }));
                }
                for down in [true, false] {
                    self.d.input(3, json!({ "displayId": d, "flags": 0, "key": 0x0F, "down": down, "metaState": keys::META_ALT }));
                }
            }
            return;
        }
        // Ctrl+Alt+S: the phone's Super key (opens the launcher in mobile desktop). Ctrl and Alt are
        // released on the phone first, so it sees Super alone, not Ctrl+Alt+Super.
        if matches!(key, "s" | "S") && ctrl && alt {
            if down {
                // Release them on the phone only: they stay in `held_mods`, so pressing S again while
                // still holding Ctrl+Alt is recognised again.
                let held: Vec<(i64, i64)> = self.st.lock().unwrap().held_mods.iter().copied().collect();
                for (code, flags) in held {
                    self.d.input(3, json!({ "displayId": d, "flags": flags, "key": code, "down": false, "metaState": 0 }));
                }
                for down in [true, false] {
                    let meta = if down { keys::META_SUPER } else { 0 };
                    self.d.input(3, json!({ "displayId": d, "flags": E0, "key": 0x5B, "down": down, "metaState": meta }));
                }
            }
            return;
        }
        if let Some((code, flags)) = sc {
            self.d.input(3, json!({ "displayId": d, "flags": flags, "key": code, "down": down, "metaState": meta }));
        } else if down {
            match key_text(key) {
                Some(text) => self.d.input(7, json!({ "displayId": d, "text": text })),
                None => println!("[{}] input: unmapped key {key}", self.sid),
            }
        }
    }

    /// An Android keycode (BACK/HOME/APP_SWITCH…) as a press + release on the virtual keyboard.
    fn android_key(&self, d: i64, keycode: i64) {
        for down in [true, false] {
            self.d.input(
                3,
                json!({ "displayId": d, "flags": FLAG_NATIVE, "key": keycode, "down": down, "metaState": 0 }),
            );
        }
    }

    /// Releases the modifier keys held on the phone: the window lost keyboard focus (Alt+Tab, the
    /// overview), so their key-ups will never arrive and the phone would see Alt or Ctrl held
    /// for every later key.
    fn release_held_keys(&self) {
        let (d, held) = {
            let mut st = self.st.lock().unwrap();
            st.playback_key = false;
            (st.display_id, std::mem::take(&mut st.held_mods))
        };
        let Some(d) = d.filter(|_| !held.is_empty()) else { return };
        println!("[{}] window lost focus: releasing {} held key(s)", self.sid, held.len());
        for (code, flags) in held {
            self.d.input(3, json!({ "displayId": d, "flags": flags, "key": code, "down": false, "metaState": 0 }));
        }
    }

    /// While a modifier is held, checks that the window still has keyboard focus.
    fn sync_key_focus(&self, x: &X11) {
        if self.st.lock().unwrap().held_mods.is_empty() {
            return;
        }
        let Some(win) = self.window_id(x) else { return };
        if x.has_focus(win) == Some(false) {
            self.release_held_keys();
        }
    }

    /// Tears the window down. `tell_phone`: we are the ones closing, so ask the phone to end the session.
    /// Returns false when the session was already closing.
    fn close(&self, why: &str, tell_phone: bool) -> bool {
        let (d, held) = {
            let mut st = self.st.lock().unwrap();
            if std::mem::replace(&mut st.closing, true) {
                return false;
            }
            (st.display_id, std::mem::take(&mut st.held_mods))
        };
        println!("[{}] closing {} ({why})", self.sid, self.pkg);
        if tell_phone {
            if let Some(d) = d {
                for (code, flags) in held {
                    self.d.input(
                        3,
                        json!({ "displayId": d, "flags": flags, "key": code, "down": false, "metaState": 0 }),
                    );
                }
            }
            self.d.send15(7, Some(json!({ "sessionId": self.sid, "error": 0 })));
        }
        let _ = self.pipeline.set_state(gst::State::Null);
        true
    }

    /// MIRROR_STATS=1: every 2 s print the receive-side numbers that tell loss, jitter and
    /// retransmission trouble apart (inbound RTP of the video track, and the ICE pair in use).
    fn log_stats(self: &Arc<Self>) {
        let print = std::env::var_os("MIRROR_STATS").is_some();
        if !print && self.framelog.is_none() {
            return;
        }
        {
            let mut st = self.st.lock().unwrap();
            if st.last_stats.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
                return;
            }
            st.last_stats = Some(Instant::now());
        }
        let sid = self.sid;
        {
            let f = std::mem::take(&mut *self.frames.lock().unwrap());
            if !f.arrived.is_empty() || !f.shown.is_empty() {
                let level = self
                    .queue
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|q| (q.property::<u32>("current-level-buffers"), q.property::<u64>("current-level-time") / 1_000_000));
                if let (Some(fl), Some((b, ms))) = (&self.framelog, level) {
                    fl.line(&format!("q,{b},{ms}"));
                }
                if print {
                    let q = level.map(|(b, ms)| format!(" queue={b}buf/{ms}ms"));
                    println!("[{sid}] frames arrived: {} | shown: {}{}", gap_summary(&f.arrived, 2.0), gap_summary(&f.shown, 2.0), q.unwrap_or_default());
                }
            }
        }
        if let Some(fl) = &self.framelog {
            fl.flush();
        }
        let framelog = self.framelog.clone();
        let p = gst::Promise::with_change_func(move |reply| {
            let Ok(Some(stats)) = reply else { return };
            for (_, v) in stats.iter() {
                let Ok(st) = v.get::<gst::Structure>() else { continue };
                let kind = st.value("type").ok().and_then(|t| t.serialize().ok()).map(|t| t.to_string()).unwrap_or_default();
                let fields: &[&str] = if kind.contains("inbound-rtp") {
                    &["packets-received", "packets-lost", "jitter", "bytes-received", "nack-count", "pli-count", "fir-count", "framerate"]
                } else if kind.contains("candidate-pair") {
                    &["current-round-trip-time", "available-incoming-bitrate"]
                } else {
                    continue;
                };
                let parts: Vec<String> = fields
                    .iter()
                    .filter_map(|f| st.value(*f).ok().and_then(|x| x.serialize().ok()).map(|x| format!("{f}={x}")))
                    .collect();
                if kind.contains("inbound-rtp") {
                    if let Some(fl) = &framelog {
                        let get = |f: &str| st.value(f).ok().and_then(|x| x.serialize().ok()).map(|x| x.to_string()).unwrap_or_default();
                        fl.line(&format!(
                            "r,{},{},{},{},{},{}",
                            get("packets-received"),
                            get("packets-lost"),
                            get("nack-count"),
                            get("pli-count"),
                            get("fir-count"),
                            get("jitter")
                        ));
                    }
                }
                if print && !parts.is_empty() {
                    println!("[{sid}] stats {}: {}", if kind.contains("inbound") { "inbound" } else { "ice-pair" }, parts.join(" "));
                }
            }
        });
        self.webrtc.emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &p]);
    }

    /// Window closed (the sink posts an error), stream ended, or ICE down for > 5 s.
    fn poll_dead(&self) -> Option<String> {
        if let Some(bus) = self.pipeline.bus() {
            while let Some(msg) = bus.pop() {
                match msg.view() {
                    gst::MessageView::Error(e) => return Some(format!("window closed or failed: {}", e.error())),
                    gst::MessageView::Eos(_) => return Some("end of stream".into()),
                    _ => {}
                }
            }
        }
        let ice_dead = self.st.lock().unwrap().ice_bad_since.is_some_and(|t| t.elapsed() > Duration::from_secs(5));
        ice_dead.then(|| "connection to the phone lost (ICE down > 5 s)".into())
    }
}

/// taginject's `tags` property is a GstTagList in structure-string form.
fn title_tags(title: &str) -> String {
    format!("title=\"{}\"", title.replace('\\', "").replace('"', "'"))
}

/// Window titles for glimagesink's X11 (XWayland) windows: the sink ignores title tags, so we
/// look up its GL window handle and set `_NET_WM_NAME`/`WM_NAME`/`WM_CLASS` ourselves.
struct X11 {
    conn: x11rb::rust_connection::RustConnection,
    net_wm_name: u32,
    net_wm_icon: u32,
    net_client_list: u32,
    /// `_KDE_NET_WM_DESKTOP_FILE`: the launcher a window belongs to, which KWin and Plasma's task manager read.
    kde_desktop_file: u32,
    /// `_GTK_APPLICATION_ID`: the same for GNOME Shell, which tries it before the window's class.
    gtk_app_id: u32,
    utf8: u32,
    /// The desktop theme's arrow, for the video windows.
    arrow: Option<u32>,
}

impl X11 {
    fn connect() -> Option<Self> {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let (conn, screen) = x11rb::connect(None).ok()?;
        let atom = |n: &str| conn.intern_atom(false, n.as_bytes()).ok()?.reply().ok().map(|r| r.atom);
        Some(X11 {
            net_wm_name: atom("_NET_WM_NAME")?,
            net_wm_icon: atom("_NET_WM_ICON")?,
            net_client_list: atom("_NET_CLIENT_LIST")?,
            kde_desktop_file: atom("_KDE_NET_WM_DESKTOP_FILE")?,
            gtk_app_id: atom("_GTK_APPLICATION_ID")?,
            utf8: atom("UTF8_STRING")?,
            arrow: Self::load_arrow(&conn, screen),
            conn,
        })
    }

    /// The arrow of the cursor theme and size the desktop publishes for X11 programs
    /// (`Xcursor.theme`, `Xcursor.size`), or the X server's own arrow without a theme.
    fn load_arrow(conn: &x11rb::rust_connection::RustConnection, screen: usize) -> Option<u32> {
        let db = x11rb::resource_manager::new_from_default(conn).ok()?;
        let theme = x11rb::cursor::Handle::new(conn, screen, &db).ok()?.reply().ok()?;
        theme.load_cursor(conn, "left_ptr").ok().filter(|cursor| *cursor != x11rb::NONE)
    }

    /// Gives the window the arrow cursor. The sinks set none, so the window shows the root window's,
    /// which is the X server's "X" on a desktop that doesn't replace it (Deepin's Treeland).
    fn set_arrow(&self, win: u32) -> bool {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _};
        self.arrow.is_some_and(|arrow| {
            self.conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(arrow))
                .is_ok_and(|request| request.check().is_ok())
        })
    }

    fn watch_window_close(&self, win: u32) -> bool {
        use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask};
        self.conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY))
            .is_ok_and(|request| request.check().is_ok())
    }

    fn closed_windows(&self) -> HashSet<u32> {
        use x11rb::connection::Connection as _;
        let mut windows = HashSet::new();
        while let Ok(Some(event)) = self.conn.poll_for_event() {
            if let x11rb::protocol::Event::DestroyNotify(event) = event {
                windows.insert(event.window);
            }
        }
        windows
    }

    /// Sets the window's icon (`_NET_WM_ICON`: width, height, ARGB pixels) so the dock shows it.
    fn set_icon(&self, win: u32, icon: &winicon::Icon) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, PropMode};
        use x11rb::wrapper::ConnectionExt as _;
        let _ = self.conn.change_property32(PropMode::REPLACE, win, self.net_wm_icon, AtomEnum::CARDINAL, &icon.property());
        let _ = self.conn.flush();
    }

    /// Names the launcher (`<id>.desktop`) the window belongs to, for the desktops that read it from the
    /// window: Plasma (`_KDE_NET_WM_DESKTOP_FILE`) and GNOME (`_GTK_APPLICATION_ID`) match the window to
    /// that launcher first, before they try its class.
    fn set_app_id(&self, win: u32, id: &str) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::PropMode;
        use x11rb::wrapper::ConnectionExt as _;
        for atom in [self.kde_desktop_file, self.gtk_app_id] {
            let _ = self.conn.change_property8(PropMode::REPLACE, win, atom, self.utf8, id.as_bytes());
        }
        let _ = self.conn.flush();
    }

    /// The window's current `WM_CLASS` bytes (instance, NUL, class, NUL), if it has one.
    fn class_of(&self, win: u32) -> Option<Vec<u8>> {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
        let r = self.conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64).ok()?.reply().ok()?;
        (!r.value.is_empty()).then_some(r.value)
    }

    /// Sets `WM_CLASS`. The sinks leave it at GStreamer's default, which desktops show as the
    /// window's name. `class` is the stream's launcher name (`winicon::window_class`): GNOME Shell
    /// matches the window to that launcher, and shows its name and icon.
    fn set_class(&self, win: u32, instance: &str, class: &str) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, PropMode};
        use x11rb::wrapper::ConnectionExt as _;
        let value = format!("{instance}\0{class}\0");
        let _ = self.conn.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, value.as_bytes());
        let _ = self.conn.flush();
    }

    fn set_title(&self, win: u32, title: &str, first: bool) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, PropMode};
        use x11rb::wrapper::ConnectionExt as _;
        let c = &self.conn;
        let _ = c.change_property8(PropMode::REPLACE, win, self.net_wm_name, self.utf8, title.as_bytes());
        let _ = c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes());
        if first {
            let class = b"smartconnect-mirror\0smartconnect-mirror\0";
            let _ = c.change_property8(PropMode::REPLACE, win, AtomEnum::WM_CLASS, AtomEnum::STRING, class);
        }
        let _ = c.flush();
    }

    /// Whether the window's name starts with `title`.
    fn has_title(&self, win: u32, title: &str) -> bool {
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
        [self.net_wm_name, AtomEnum::WM_NAME.into()].into_iter().any(|prop| {
            self.conn
                .get_property(false, win, prop, AtomEnum::ANY, 0, 64)
                .ok()
                .and_then(|c| c.reply().ok())
                .is_some_and(|r| r.value.starts_with(title.as_bytes()))
        })
    }

    /// The top-level window titled `title` (the video sink's own window, however it was made).
    fn find_window(&self, title: &str, allow_tree_search: bool) -> Option<u32> {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};
        let named = |win: u32| self.has_title(win, title);
        let root = self.conn.setup().roots.first()?.root;
        // A window manager that lists its client windows (`_NET_CLIENT_LIST`) lists only the windows
        // the sink drew in, never its own frames (mutter gives a frame the same title, and for a
        // moment it exists before the client is parented under it, so the tree search below can
        // return the frame). With such a manager the answer is only ever from that list.
        if let Some(list) = self.conn.get_property(false, root, self.net_client_list, AtomEnum::WINDOW, 0, 4096).ok().and_then(|c| c.reply().ok()) {
            if list.type_ == u32::from(AtomEnum::WINDOW) {
                let listed = list.value32().and_then(|mut ws| ws.find(|w| named(*w)));
                // A manager that lists its clients but never lists this window (an unmanaged or
                // unusual window) must not leave it unfindable for good: after a grace period, which
                // is far longer than a window needs to be listed, the tree search below decides.
                if listed.is_some() || !allow_tree_search {
                    return listed;
                }
            }
        }
        let mut todo = vec![(root, 0u8)];
        // The window manager may wrap the sink's window in a frame with the same title: take the
        // innermost match, which is the one the sink draws in.
        let mut found: Option<(u8, u32)> = None;
        while let Some((win, depth)) = todo.pop() {
            if win != root && named(win) && found.is_none_or(|(d, _)| depth > d) {
                found = Some((depth, win));
            }
            if depth < 3 {
                if let Some(tree) = self.conn.query_tree(win).ok().and_then(|c| c.reply().ok()) {
                    todo.extend(tree.children.into_iter().map(|c| (c, depth + 1)));
                }
            }
        }
        found.map(|(_, win)| win)
    }

    fn resize_window(&self, win: u32, (w, h): (u32, u32)) {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt as _};
        let _ = self.conn.configure_window(win, &ConfigureWindowAux::new().width(w).height(h));
        let _ = self.conn.flush();
    }

    /// Whether keyboard focus is on `win` (or a window inside or around it); None when unknown.
    fn has_focus(&self, win: u32) -> Option<bool> {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let focus = self.conn.get_input_focus().ok()?.reply().ok()?.focus;
        match focus {
            0 => Some(false), // None: nobody in XWayland has it (a Wayland window, the overview)
            1 => None,        // PointerRoot: follows the pointer, can't tell
            f => Some(self.within(win, f) || self.within(f, win)),
        }
    }

    /// Whether `win` is `outer` or sits inside it.
    fn within(&self, outer: u32, mut win: u32) -> bool {
        use x11rb::protocol::xproto::ConnectionExt as _;
        for _ in 0..8 {
            if win == outer {
                return true;
            }
            match self.conn.query_tree(win).ok().and_then(|c| c.reply().ok()) {
                Some(t) if t.parent != 0 => win = t.parent,
                _ => return false,
            }
        }
        false
    }

    /// The window's client-area size in pixels.
    fn window_size(&self, win: u32) -> Option<(u32, u32)> {
        use x11rb::protocol::xproto::ConnectionExt as _;
        let g = self.conn.get_geometry(win).ok()?.reply().ok()?;
        Some((u32::from(g.width), u32::from(g.height)))
    }
}

/// The X11 window id of a glimagesink's GL window (0 until it exists).
fn open_playback() {
    let gui = std::env::var_os("SMARTCONNECT_GUI_BIN").map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok()?.parent().map(|p| p.join("smartconnect-gui")).filter(|p| p.is_file()))
        .unwrap_or_else(|| PathBuf::from("smartconnect-gui"));
    std::thread::spawn(move || {
        if let Err(error) = std::process::Command::new(gui).arg("--playback").status() {
            eprintln!("could not open playback settings: {error}");
        }
    });
}

fn gl_window_handle(sink: &gst::Element) -> u32 {
    use gst_gl::prelude::*;
    if sink.find_property("context").is_none() {
        return 0;
    }
    let Some(ctx) = sink.property::<Option<gst_gl::GLContext>>("context") else { return 0 };
    let Some(win) = ctx.window() else { return 0 };
    use glib::translate::ToGlibPtr;
    // SAFETY: `win` is a valid GstGLWindow for the duration of the call.
    unsafe { gst_gl::ffi::gst_gl_window_get_window_handle(win.to_glib_none().0) as u32 }
}

impl Session {
    /// The video window's X11 id: the GL window's handle, else the window found by title (cached).
    fn window_id(&self, x: &X11) -> Option<u32> {
        if let Some((win, _)) = self.xwin.lock().unwrap().as_ref() {
            return Some(*win);
        }
        if let Some(win) = *self.found_win.lock().unwrap() {
            return Some(win);
        }
        self.sink.lock().unwrap().as_ref()?;
        let win = x.find_window(&self.title.lock().unwrap(), self.started.elapsed() > TREE_SEARCH_AFTER)?;
        *self.found_win.lock().unwrap() = Some(win);
        Some(win)
    }

    /// Once per window, as soon as it is known: gives it a cursor and asks to hear when it closes.
    fn adopt_window(&self, x: &X11) {
        let window = self.xwin.lock().unwrap().as_ref().map(|(id, _)| *id)
            .or_else(|| *self.found_win.lock().unwrap());
        if let Some(window) = window {
            let mut watched = self.watched_win.lock().unwrap();
            if *watched != Some(window) && x.watch_window_close(window) {
                *watched = Some(window);
                if !x.set_arrow(window) {
                    eprintln!("[{}] window {window:#x}: could not set the mouse cursor", self.sid);
                }
            }
        }
    }

    /// Gives the window the shape of the turned picture: a phone turned to landscape gets a
    /// landscape window, with the long and short sides swapped.
    fn sync_window_shape(&self, x: &X11) {
        let (rot, turned) = {
            let st = self.st.lock().unwrap();
            (st.rotation, st.window_turned)
        };
        let want = rotation::is_turned(rot, rotation::mode_from_env());
        if want == turned || self.sink.lock().unwrap().is_none() {
            return;
        }
        let win = self.window_id(x);
        let Some((win, (w, h))) = win.and_then(|win| Some((win, x.window_size(win)?))) else { return };
        // Some sinks (xvimagesink) reshape their own window when the picture's shape changes;
        // only a window still the wrong way round gets swapped. A stream is portrait unless turned.
        if (w > h) != want {
            println!("[{}] window {w}x{h} → {h}x{w} (display rotation {rot})", self.sid);
            x.resize_window(win, (h, w));
        }
        self.st.lock().unwrap().window_turned = want;
    }

    /// Gives the stream a launcher (name and icon) and its window the matching class, instead of the
    /// sink's generic gear and "GStreamer". The launcher file goes first and the class follows a moment
    /// later, because the shell looks the class up as a launcher name when it is set. The window is found
    /// the way resize finds it (GL handle, else a title search), so every sink works. `_NET_WM_ICON` is
    /// set as well, for the desktops that show it (KDE, XFCE, ...).
    fn sync_x11_icon(&self, x: &X11) {
        if self.sink.lock().unwrap().is_none() {
            return;
        }
        let class = winicon::window_class(&self.pkg);
        let title = self.title.lock().unwrap().clone();
        {
            let mut l = self.launcher.lock().unwrap();
            if l.as_ref().is_none_or(|(_, name)| *name != title) {
                let exe = winicon::program_path(std::env::current_exe().ok(), std::env::var_os("PATH"));
                match (winicon::icon_file(&self.pkg, &icons::icon_cache_dir(), &winicon::drawn_icon_dir()), exe) {
                    (Some(icon), Some(exe)) => {
                        let text = winicon::launcher_text(&title, &winicon::exec_line(&self.pkg, &exe), &icon);
                        if let Err(e) = winicon::write_launcher(&winicon::launcher_dir(), &class, &text) {
                            eprintln!("[{}] could not write the window launcher: {e}", self.sid);
                        }
                    }
                    _ => eprintln!("[{}] no window launcher: the icon or this program's absolute path is missing", self.sid),
                }
                let since = l.as_ref().map_or_else(Instant::now, |(t, _)| *t);
                *l = Some((since, title));
            }
        }
        let Some(win) = self.window_id(x) else { return };
        if self.launcher.lock().unwrap().as_ref().is_some_and(|(t, _)| t.elapsed() < Duration::from_millis(1500)) {
            return;
        }
        // The class is checked on every tick, not set once: a video sink writes its own class again
        // whenever the window's title changes (its first string is the title), which would undo ours.
        let wanted = format!("smartconnect-mirror\0{class}\0");
        if x.class_of(win).as_deref() == Some(wanted.as_bytes()) {
            return;
        }
        let mut styled = self.styled.lock().unwrap();
        if *styled != Some(win) {
            x.set_icon(win, &winicon::icon_for(&self.pkg, &icons::icon_cache_dir()));
        }
        x.set_class(win, "smartconnect-mirror", &class);
        x.set_app_id(win, &class);
        println!("[{}] window {win:#x}: class set to {class}{}", self.sid, if styled.is_some() { " (the sink had changed it)" } else { "" });
        *styled = Some(win);
    }

    /// Applies the current title to the X11 window (finds the window the first time).
    fn sync_x11_title(&self, x: &X11) {
        let title = self.title.lock().unwrap().clone();
        let mut xw = self.xwin.lock().unwrap();
        match &mut *xw {
            Some((win, last)) if *last != title => {
                x.set_title(*win, &title, false);
                *last = title;
            }
            Some(_) => {}
            None => {
                let Some(sink) = self.sink.lock().unwrap().clone() else { return };
                let win = gl_window_handle(&sink);
                if win != 0 {
                    x.set_title(win, &title, true);
                    // Files dropped on the window go to the phone.
                    dnd::start(win, self.sid, socket_path());
                    *xw = Some((win, title));
                }
            }
        }
    }
}

/// Raises (focuses) a window by title on niri, Hyprland and sway; other desktops: no-op.
fn raise_window(title: String) {
    std::thread::spawn(move || {
        let has = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
        let run = |argv: &[&str]| {
            let _ = std::process::Command::new(argv[0]).args(&argv[1..]).stdout(std::process::Stdio::null()).status();
        };
        if has("HYPRLAND_INSTANCE_SIGNATURE") {
            let Ok(out) = std::process::Command::new("hyprctl").args(["-j", "clients"]).output() else { return };
            let Ok(list) = serde_json::from_slice::<Value>(&out.stdout) else { return };
            let addr = list.as_array().into_iter().flatten().find(|w| w["title"].as_str() == Some(&title)).and_then(|w| w["address"].as_str());
            if let Some(addr) = addr {
                run(&["hyprctl", "dispatch", "focuswindow", &format!("address:{addr}")]);
            }
        } else if has("SWAYSOCK") {
            // sway criteria take a regex: match the title literally.
            let quoted: String = title.chars().flat_map(|c| if "\\^$.|?*+()[]{}\"".contains(c) { vec!['\\', c] } else { vec![c] }).collect();
            run(&["swaymsg", &format!("[title=\"^{quoted}$\"] focus")]);
        } else {
            let Ok(out) = std::process::Command::new("niri").args(["msg", "--json", "windows"]).output() else { return };
            let Ok(list) = serde_json::from_slice::<Value>(&out.stdout) else { return };
            let id = list.as_array().into_iter().flatten().find(|w| w["title"].as_str() == Some(&title)).and_then(|w| w["id"].as_u64());
            if let Some(id) = id {
                run(&["niri", "msg", "action", "focus-window", "--id", &id.to_string()]);
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------
// The host: routes svc 15 frames to sessions, starts new ones one at a time.

#[derive(Clone, Debug)]
struct StartReq {
    pkg: String,
    cmp: Value,
    user_id: Value,
    shortcut_id: Value,
    source: i64,
    name: Option<String>,
    /// Answer without a window and close once the phone ran the notification action.
    headless: bool,
}

struct Host {
    d: Arc<Daemon>,
    instance_id: i64,
    /// View sessions (whole-screen mirror, Ready For desktop, virtual phone) belong to this process.
    own_mirror: bool,
    /// App sessions (any other pkg, incl. phone-initiated) belong to this process.
    own_apps: bool,
    /// Answer the phone's svc 1 cmd 0 (Screen share / Mobile desktop started on the phone).
    answer_views: bool,
    /// Run notification action buttons without a window (actions.rs).
    background: bool,
    network_audio: network_audio::Controller,
    actions: actions::PendingActions,
    /// Ask the phone to resize app displays to their window (resize.rs; opt-in).
    resize: bool,
    last_resize_poll: Instant,
    /// The desktop resolution from the phone's last view invite (used for the "desktop" stream).
    view_resolution: Option<(i64, i64)>,
    /// One-shot process: quit once its sessions are gone.
    exit_when_idle: bool,
    sessions: HashMap<i64, Arc<Session>>,
    queue: VecDeque<StartReq>,
    inflight: Option<(StartReq, Instant)>,
    had_session: bool,
    last_hb: Instant,
    /// pkg → app name (svc 17 list, cmd 2 pkgName, cmd 13 appName).
    names: HashMap<String, String>,
    apps: Value,
    x11: Option<X11>,
    main_loop: glib::MainLoop,
}

impl Host {
    fn title_for(&self, pkg: &str) -> String {
        if let Some(t) = views::title(pkg) {
            return t.into();
        }
        format!("{} — Phone", self.names.get(pkg).cloned().unwrap_or_else(|| pkg.to_owned()))
    }

    fn owns_pkg(&self, pkg: &str) -> bool {
        if views::is_view_pkg(pkg) { self.own_mirror } else { self.own_apps }
    }

    fn by_display(&self, d: i64) -> Option<Arc<Session>> {
        self.sessions.values().find(|s| s.display_id() == Some(d)).cloned()
    }

    fn request(&mut self, r: StartReq, front: bool) {
        if let Some(n) = &r.name {
            self.names.insert(r.pkg.clone(), n.clone());
        }
        // The phone re-sends unanswered invites; one cmd 1 per app is enough.
        let starting =
            self.inflight.as_ref().is_some_and(|(q, _)| q.pkg == r.pkg) || self.queue.iter().any(|q| q.pkg == r.pkg);
        if starting {
            println!("already starting {}; ignoring the repeated request", r.pkg);
            return;
        }
        if front {
            self.queue.push_front(r)
        } else {
            self.queue.push_back(r)
        }
        self.pump();
    }

    /// Sends the next queued cmd 1. The phone keeps a single pending start per PC, so wait for the
    /// cmd 3 offer (or a cmd 8 state 0 / cmd 12 merge, or 20 s) before the next one.
    fn pump(&mut self) {
        if self.inflight.as_ref().is_some_and(|(_, t)| t.elapsed() < Duration::from_secs(20)) {
            return;
        }
        if let Some((r, _)) = self.inflight.take() {
            eprintln!("start of {} timed out", r.pkg);
        }
        let Some(r) = self.queue.pop_front() else { return };
        println!("requesting stream: pkg {} cmp {} source {}", r.pkg, r.cmp, r.source);
        // The size is the bound the phone fits the stream into. For Ready For desktop it is the
        // desktop resolution, so use the one the user picked on the phone when we know it.
        let (w, h) = match (r.pkg.as_str(), self.view_resolution) {
            ("desktop", Some(res)) => res,
            _ => (1920, 1080),
        };
        let mm = |px: i64| (px as f64 * 344.0 / 1920.0).round() as i64;
        let mut data = json!({
            "pkg": r.pkg, "userId": r.user_id,
            "width": w, "height": h, "phyWidth": mm(w), "phyHeight": mm(h),
            "displayWidth": w, "displayHeight": h, "displayDensity": 160, "displayScale": 1.0,
            "align": 0, "instanceId": self.instance_id, "port": 0, "source": r.source,
            "supportedMediaFormat": 1, "supportWebRTC": 1,
            // Booleans in the phone's bean: sending 0 makes Gson throw and the start silently dies.
            "supportCustomDisplay": false, "vrSupportUnfolded": false,
        });
        if r.pkg != "mirror" {
            data["cmp"] = r.cmp.clone();
            data["shortcutId"] = r.shortcut_id.clone();
        }
        self.d.send15(1, Some(data));
        self.inflight = Some((r, Instant::now()));
    }

    fn finish_inflight(&mut self, pkg: &str, ok: bool, why: &str) {
        if self.inflight.as_ref().is_some_and(|(r, _)| r.pkg == pkg) {
            if !ok {
                eprintln!("could not start {pkg}: {why}");
            }
            self.inflight = None;
            self.pump();
        }
    }

    fn close_session(&mut self, sid: i64, why: &str, tell_phone: bool) {
        if let Some(s) = self.sessions.remove(&sid) {
            if !self.has_visible_stream() {
                self.network_audio.update(&self.d, false);
            }
            s.close(why, tell_phone);
        }
    }

    fn has_visible_stream(&self) -> bool {
        self.sessions.values().any(|s| !s.headless && s.display_id().is_some())
    }

    fn close_all(&mut self, why: &str, tell_phone: bool) {
        self.network_audio.shutdown(&self.d, tell_phone);
        for sid in self.sessions.keys().copied().collect::<Vec<_>>() {
            self.close_session(sid, why, tell_phone);
        }
    }

    fn on_frame(&mut self, svc: i64, msg: &Value) -> Result<()> {
        match svc {
            1 => return self.on_svc1(msg),
            17 => return self.on_svc17(msg),
            network_audio::SERVICE => {
                self.network_audio.on_frame(&self.d, msg);
                return Ok(());
            }
            network_audio::CALL_NOTIFICATIONS | network_audio::OTHER_NOTIFICATIONS => {
                let visible = self.has_visible_stream();
                self.network_audio.on_notification(&self.d, msg, visible);
                return Ok(());
            }
            actions::SERVICE_LOCAL_EVENTS => return self.on_local_event(msg),
            15 => {}
            _ => return Ok(()),
        }
        let cmd = msg.get("cmd").and_then(Value::as_i64).unwrap_or(-1);
        let body = msg.get("data").cloned().unwrap_or(Value::Null);
        let sid = body.get("sessionId").and_then(Value::as_i64);
        let pkg = body.get("pkg").and_then(Value::as_str).unwrap_or("").to_owned();
        let mine = sid.and_then(|s| self.sessions.get(&s).cloned());
        let shown = |d: Option<i64>, me: &Self| d.and_then(|d| me.by_display(d));
        // The stream invite (cmd 2) and focus changes (cmd 13) carry the app's icon as base64 PNG:
        // keep it for the GUI (`<icon cache>/<pkg>.png`, written once).
        if matches!(cmd, 2 | 13) {
            if let Some(icon) = body.get("icon").and_then(Value::as_str).filter(|i| !i.is_empty()) {
                if let Some(path) = icons::harvest(&pkg, icon) {
                    println!("saved the icon of {pkg} to {}", path.display());
                }
            }
        }
        match cmd {
            // Stream invite: the phone set up a view (after svc 1) or wants to show an app here
            // (notification "Open" or action button, hand-off, the phone's App streaming picker).
            // Answer cmd 1 with source 1 and the echoed fields.
            2 => {
                if !self.owns_pkg(&pkg) {
                    return Ok(());
                }
                if views::is_view_pkg(&pkg) && self.sessions.values().any(|s| s.pkg == pkg) {
                    println!("ignoring a new {pkg} setup: already open");
                    return Ok(());
                }
                let headless = !views::is_view_pkg(&pkg) && self.background && self.actions.take(&pkg, Instant::now());
                println!(
                    "phone invites stream: pkg {pkg} ({}) source {}{}",
                    body["pkgName"],
                    body["source"],
                    if headless { " — notification action, running it without a window" } else { "" }
                );
                self.request(
                    StartReq {
                        pkg: pkg.clone(),
                        cmp: body.get("cmp").cloned().unwrap_or(Value::Null),
                        user_id: body.get("userId").cloned().unwrap_or(json!(0)),
                        shortcut_id: body.get("shortcutId").cloned().unwrap_or(Value::Null),
                        source: body.get("source").and_then(Value::as_i64).unwrap_or(1),
                        name: body.get("pkgName").and_then(Value::as_str).map(str::to_owned),
                        headless,
                    },
                    true,
                );
            }
            3 => {
                let Some(sid) = sid else { return Ok(()) };
                let offer = body.get("webRTCData").and_then(Value::as_str);
                let s = match (mine, offer) {
                    (Some(s), _) => s,
                    (None, Some(_)) if self.owns_pkg(&pkg) => {
                        let req = self.inflight.as_ref().map(|(r, _)| r).filter(|r| r.pkg == pkg);
                        let headless = req.is_some_and(|r| r.headless);
                        let field = |k: &str, fallback: Option<&Value>| {
                            body.get(k).filter(|v| !v.is_null()).or(fallback).cloned().unwrap_or(Value::Null)
                        };
                        let info = SessionInfo {
                            sid,
                            pkg: pkg.clone(),
                            user_id: body.get("userId").cloned().unwrap_or(json!(0)),
                            cmp: field("cmp", req.map(|r| &r.cmp)),
                            shortcut_id: field("shortcutId", req.map(|r| &r.shortcut_id)),
                            title: self.title_for(&pkg),
                            headless,
                        };
                        let filter = ice::CandidateFilter::current(
                            daemon_status().as_ref().and_then(ice::pc_address_from_status),
                        );
                        println!(
                            "[{sid}] new session: pkg {pkg} {}x{}{}; ICE: offering {filter}",
                            body["width"],
                            body["height"],
                            if headless { " (headless)" } else { "" }
                        );
                        let s = Session::new(info, filter, self.d.clone())?;
                        self.sessions.insert(sid, s.clone());
                        self.had_session = true;
                        self.finish_inflight(&pkg, true, "");
                        s
                    }
                    _ => return Ok(()),
                };
                s.learn_display(&body);
                s.learn_stream_size(&body);
                if let Some(offer) = offer {
                    if !s.st.lock().unwrap().answered {
                        let offer: Value = serde_json::from_str(offer)?;
                        s.answer(offer["sdp"].as_str().context("offer without sdp")?)?;
                        self.d.send15(9, None);
                        self.last_hb = Instant::now();
                    }
                }
            }
            20 => {
                if let Some(s) = mine {
                    s.add_remote_candidate(&body)?;
                }
            }
            8 => {
                let state = body.get("state").and_then(Value::as_i64).unwrap_or(-1);
                let target = mine.or_else(|| {
                    if sid.is_some() {
                        return None;
                    }
                    body.get("displayId").and_then(Value::as_i64).and_then(|d| self.by_display(d))
                });
                match (state, target) {
                    (1, Some(s)) => {
                        println!(
                            "[{}] connected: display {} supportTouch {}",
                            s.sid, body["displayId"], body["supportTouch"]
                        );
                        s.learn_display(&body);
                    }
                    (0, Some(s)) => {
                        let why = format!("phone stopped it (reason {} {})", body["reason"], body["msg"]);
                        self.close_session(s.sid, &why, false);
                    }
                    (0, None) => {
                        let why = format!("reason {} {}", body["reason"], body["msg"]);
                        self.finish_inflight(&pkg, false, &why);
                    }
                    (st, Some(s)) => println!("[{}] state {st} reason {}", s.sid, body["reason"]),
                    _ => {}
                }
            }
            7 => {
                if let Some(s) = mine {
                    self.close_session(s.sid, "phone closed the session", false);
                }
            }
            // App merged into an existing display / move-to-top: raise that window. For a
            // background action this is the phone running the intent on that display.
            12 | 14 => {
                if cmd == 12 {
                    self.finish_inflight(&pkg, true, "");
                }
                if let Some(s) = shown(body.get("displayId").and_then(Value::as_i64), self) {
                    if s.headless {
                        s.mark_fired();
                    } else {
                        println!("[{}] raise (cmd {cmd})", s.sid);
                        raise_window(s.title.lock().unwrap().clone());
                    }
                }
            }
            // Focus changed inside a display: retitle that window. The phone fires a pending
            // notification intent at exactly this moment (background actions: close soon).
            13 => {
                let d = body.get("displayId").and_then(Value::as_i64);
                if let Some(s) = shown(d, self) {
                    if s.headless {
                        s.mark_fired();
                    } else if let Some(name) =
                        body.get("appName").and_then(Value::as_str).filter(|_| !views::is_view_pkg(&s.pkg))
                    {
                        if !pkg.is_empty() {
                            self.names.insert(pkg.clone(), name.to_owned());
                        }
                        s.set_title(&format!("{name} — Phone"));
                    }
                }
            }
            16 | 23 => {
                if let Some(s) = mine {
                    println!("[{}] cmd {cmd}: rotation {} display {}", s.sid, body["rotation"], body["displayId"]);
                    s.learn_display(&body);
                    if let Some(r) = body.get("rotation").and_then(Value::as_i64) {
                        s.set_rotation(r);
                    }
                }
            }
            26 => {
                let d = body.get("displayId").and_then(Value::as_i64);
                if let Some(s) = shown(d, self) {
                    println!("[{}] resize result: success {} error {}", s.sid, body["success"], body["error"]);
                }
            }
            10 | 21 => {} // heartbeat ack, audio app list
            _ => {
                if self.own_apps || mine.is_some() {
                    println!("svc15 cmd {cmd} {}", truncate(&body.to_string(), 300));
                }
            }
        }
        Ok(())
    }

    fn on_svc1(&mut self, msg: &Value) -> Result<()> {
        // cmd 0: the user started a view on the phone (Screen share / Mobile desktop tile, phone
        // cards). The phone waits 20 s for our cmd 1, then invites the stream on svc 15.
        if let Some(inv) = views::parse_invite(msg) {
            if self.answer_views {
                let pkg = views::view_pkg(inv.view).unwrap_or("?");
                println!("phone asks to start {pkg} (view {}, resolution {:?}): accepting", inv.view, inv.resolution);
                if inv.view == 2 {
                    self.view_resolution = inv.resolution;
                }
                self.d.send(1, views::accept(inv.view));
            }
            return Ok(());
        }
        let cmd = msg.get("cmd").and_then(Value::as_i64);
        // 5 = stop/cancel, 11 = error: the phone ended (or refused) the view.
        if self.own_mirror && matches!(cmd, Some(5 | 11)) {
            println!("svc1 cmd {} {}", cmd.unwrap_or(0), truncate(&msg.to_string(), 300));
            let ended: Vec<i64> =
                self.sessions.values().filter(|s| views::is_view_pkg(&s.pkg)).map(|s| s.sid).collect();
            for sid in ended {
                self.close_session(sid, "phone ended the view", false);
            }
            if self.exit_when_idle && self.sessions.is_empty() {
                self.main_loop.quit();
            }
        }
        Ok(())
    }

    fn on_svc17(&mut self, msg: &Value) -> Result<()> {
        if msg.get("cmd").and_then(Value::as_i64) != Some(1) {
            return Ok(());
        }
        let apps = app_list(msg);
        for a in apps.as_array().into_iter().flatten() {
            if let (Some(p), Some(n)) = (a["pkg"].as_str(), a["name"].as_str()) {
                self.names.insert(p.to_owned(), n.to_owned());
            }
        }
        println!("app list: {} apps", apps.as_array().map_or(0, Vec::len));
        save_apps(&apps);
        self.apps = apps;
        Ok(())
    }

    /// Daemon-local events (`watch` service -1): notification clicks the phone will carry out
    /// through app streaming.
    fn on_local_event(&mut self, ev: &Value) -> Result<()> {
        if !(self.background && self.own_apps) {
            return Ok(());
        }
        if let Some(click) = actions::parse_click(ev) {
            let what = match click.kind {
                actions::ClickKind::Action => "action button: the next invite runs without a window",
                actions::ClickKind::Open => "open: shown in a window",
            };
            println!("notification click for {}: {what}", click.pkg);
            self.actions.note(&click, Instant::now());
        }
        Ok(())
    }

    fn on_ctl(&mut self, v: &Value) -> Value {
        match v.get("cmd").and_then(Value::as_str).unwrap_or("") {
            "app" => {
                let Some(pkg) = v.get("pkg").and_then(Value::as_str) else {
                    return json!({ "ok": false, "message": "app needs pkg" });
                };
                if let Some(s) = self.sessions.values().find(|s| s.pkg == pkg && !s.headless) {
                    raise_window(s.title.lock().unwrap().clone());
                }
                self.request(start_req_for(pkg, v.get("cmp").and_then(Value::as_str), &self.apps), false);
                json!({ "ok": true, "message": "requested" })
            }
            "sessions" => json!({ "ok": true, "sessions": self.sessions.values().map(|s| json!({
                "sessionId": s.sid, "pkg": s.pkg, "displayId": s.display_id(), "title": *s.title.lock().unwrap(),
                "headless": s.headless,
            })).collect::<Vec<_>>() }),
            "close" => match v.get("sessionId").and_then(Value::as_i64) {
                Some(sid) if self.sessions.contains_key(&sid) => {
                    self.close_session(sid, "closed via control socket", true);
                    json!({ "ok": true })
                }
                _ => json!({ "ok": false, "message": "no such session" }),
            },
            "apps" => json!({ "ok": true, "apps": self.apps }),
            "network_playback" => self.network_audio.playback(v).unwrap_or_else(|error| {
                json!({ "ok": false, "message": error.to_string() })
            }),
            "network_audio" | "network_mic" => {
                let mic = v["cmd"] == "network_mic";
                match v["action"].as_str() {
                    Some(action @ ("on" | "off")) if mic => self.network_audio.enable_mic(action == "on", &self.d),
                    Some(action @ ("on" | "off")) => self.network_audio.enable(action == "on", &self.d),
                    Some("status") => {}
                    None if v["action"].is_null() => {}
                    _ => return json!({"ok": false, "message": "network audio and mic controls need on, off or status"}),
                }
                let visible = self.has_visible_stream();
                self.network_audio.update(&self.d, visible);
                self.network_audio.status()
            }
            "mirror" => {
                println!("asking the phone to start mirroring");
                self.d.send(1, views::start(1));
                json!({ "ok": true, "message": "requested" })
            }
            "desktop" => {
                println!("asking the phone to start Ready For desktop");
                self.d.send(1, views::start(2));
                json!({ "ok": true, "message": "requested" })
            }
            _ => {
                json!({ "ok": false, "message": "commands: app {pkg,cmp?}, sessions, close {sessionId}, apps, mirror, desktop, network_audio {action?}, network_mic {action?}" })
            }
        }
    }

    /// Periodic work on the main loop.
    fn tick(&mut self) {
        let now = Instant::now();
        let closed_windows = self.x11.as_ref().map(X11::closed_windows).unwrap_or_default();
        let dead: Vec<(i64, String)> = self.sessions.values().filter_map(|s| {
            if s.watched_win.lock().unwrap().is_some_and(|win| closed_windows.contains(&win)) {
                return Some((s.sid, "stream window closed".into()));
            }
            s.poll_dead().map(|why| (s.sid, why))
        }).collect();
        for (sid, why) in dead {
            self.close_session(sid, &why, true);
        }
        let visible = self.has_visible_stream();
        self.network_audio.update(&self.d, visible);
        let done: Vec<(i64, &str)> =
            self.sessions.values().filter_map(|s| s.headless_due(now).map(|w| (s.sid, w))).collect();
        for (sid, why) in done {
            self.close_session(sid, why, true);
        }
        for s in self.sessions.values() {
            s.log_stats();
        }
        if let Some(x) = &self.x11 {
            for s in self.sessions.values() {
                s.sync_x11_title(x);
                s.sync_x11_icon(x);
                s.adopt_window(x);
                s.sync_window_shape(x);
                s.sync_key_focus(x);
            }
            if self.resize && now.duration_since(self.last_resize_poll) >= RESIZE_POLL {
                self.last_resize_poll = now;
                for s in self.sessions.values() {
                    if let Some(req) = s.poll_resize(x, self.instance_id, now) {
                        self.d.send15(17, Some(req));
                    }
                }
            }
        }
        // One heartbeat covers every session of this PC.
        if !self.sessions.is_empty() && self.last_hb.elapsed() >= Duration::from_secs(30) {
            self.d.send15(9, None);
            self.last_hb = Instant::now();
        }
        self.pump();
        if self.exit_when_idle
            && self.had_session
            && self.sessions.is_empty()
            && self.inflight.is_none()
            && self.queue.is_empty()
        {
            println!("all windows closed");
            self.main_loop.quit();
        }
    }
}

fn truncate(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// svc 17 cmd 1 → `[{pkg,name,cmp,userId,iconName,work}]` (personal + work-profile apps; the
/// download token/port are dropped). `iconName` is the file name the GUI looks up in the icon cache.
fn app_list(msg: &Value) -> Value {
    let pick = |key: &str| -> Vec<Value> {
        msg.get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|a| {
                json!({
                    "pkg": a["pkg"], "name": a["name"], "cmp": a["cmp"], "userId": a["userId"],
                    "iconName": a["iconName"], "work": key == "wpApps",
                })
            })
            .collect()
    };
    let mut all = pick("apps");
    all.extend(pick("wpApps"));
    Value::Array(all)
}

fn save_apps(apps: &Value) {
    let path = apps_cache_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&path, apps.to_string());
}

fn load_apps() -> Value {
    std::fs::read_to_string(apps_cache_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!([]))
}

/// A PC-initiated start (source 0). `cmp`/`userId`/name come from the cached app list when known;
/// an empty `cmp` makes the phone resolve the package's launcher activity.
fn start_req_for(pkg: &str, cmp: Option<&str>, apps: &Value) -> StartReq {
    let mut list = apps.clone();
    if list.as_array().is_none_or(Vec::is_empty) {
        list = load_apps();
    }
    let known = list.as_array().into_iter().flatten().find(|a| a["pkg"].as_str() == Some(pkg)).cloned();
    let cmp = cmp.map(|c| json!(c)).or_else(|| known.as_ref().map(|a| a["cmp"].clone())).unwrap_or(json!(""));
    StartReq {
        pkg: pkg.to_owned(),
        cmp,
        user_id: known.as_ref().map(|a| a["userId"].clone()).filter(|u| !u.is_null()).unwrap_or(json!(0)),
        shortcut_id: Value::Null,
        source: 0,
        name: known.as_ref().and_then(|a| a["name"].as_str()).map(str::to_owned),
        headless: false,
    }
}

/// Keeps only H.264 and its RTX repair types (see `smartconnect_rtc::h264_only`); says so when the offer has no H.264.
fn h264_only(sdp: &str) -> String {
    if !smartconnect_rtc::has_h264(sdp) {
        eprintln!("offer has no H.264; leaving codecs as offered");
    }
    smartconnect_rtc::h264_only(sdp)
}

const BINDINGS: &str = "keys: everything is sent as real key presses (Ctrl+C/V/A, Alt+Tab, arrows, F-keys…)
  Esc            → Android BACK      (Shift+Esc sends a real Escape)
  Ctrl+Alt+A     → Smart Connect playback settings
  Ctrl+Alt+B     → BACK   (also mouse back button)
  Ctrl+Alt+H     → HOME
  Ctrl+Alt+R     → RECENTS (app switcher)
  Super combos are usually taken by the desktop compositor.";

const USAGE: &str = "usage: smartconnect-mirror [--host [--resize] | --desktop | --app PKG [CMP] | --list-apps | --sessions | --close SESSIONID | --network-audio [on|off|status] | --network-mic [on|off|status]]
  (no args)        mirror the whole phone screen
  --desktop        Ready For desktop on a phone virtual display (experimental)
  --host           stay up: open a window for every stream the phone starts here (notification
                   Open, App streaming / Screen share / Mobile desktop tiles, hand-off), run
                   notification action buttons without a window, and accept requests on
                   $XDG_RUNTIME_DIR/smartconnect-mirror.sock
  --resize         (with --host) ask the phone to resize app displays to their windows (experimental;
                   also SMARTCONNECT_MIRROR_RESIZE=1)
  --app PKG [CMP]  stream one phone app (through the host when one runs)
  --list-apps [--json]  print the phone's launchable apps (pkg, userId, name, cmp; --json: one JSON array)
  --sessions       print the host's open sessions (JSON)
  --close SID      close one host session
  --network-audio [on|off|status]  control phone-to-PC network audio on the stream host
  --network-mic [on|off|status]    opt in to the PC microphone for phone calls
environment:
  SMARTCONNECT_BACKGROUND_ACTIONS=0   notification action buttons open a window like Open does
  SMARTCONNECT_NETWORK_AUDIO=1        enable network audio for streamed windows
  SMARTCONNECT_ICE_ADDRESSES=IP,...   local ICE addresses to offer (IPs, IPv4 CIDRs, or all)";

/// Hardware H.264 decoding (VA-API) when available, else libav. Override: MIRROR_DECODER=…
fn pick_decoder() -> String {
    if let Ok(d) = std::env::var("MIRROR_DECODER") {
        return d;
    }
    let ok = |n: &str| gst::ElementFactory::find(n).is_some();
    if ok("vah264dec") { "vah264dec".into() } else { "avdec_h264".into() }
}

/// glimagesink forwards wheel events on Wayland (waylandsink has no scroll support). Override: MIRROR_SINK=…
fn pick_sink() -> String {
    if let Ok(s) = std::env::var("MIRROR_SINK") {
        return s;
    }
    if gst::ElementFactory::find("glimagesink").is_some() { "glimagesink".into() } else { "autovideosink".into() }
}

/// One request/reply on the host's control socket; None when no host is running.
fn host_call(req: &Value) -> Option<Value> {
    let mut s = UnixStream::connect(host_socket_path()).ok()?;
    s.write_all(format!("{req}\n").as_bytes()).ok()?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).ok()?;
    serde_json::from_str(&line).ok()
}

fn serve_control(tx: mpsc::Sender<Ev>) -> Result<()> {
    let path = host_socket_path();
    if UnixStream::connect(&path).is_ok() {
        bail!("a host is already running ({})", path.display());
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    std::thread::spawn(move || {
        for conn in listener.incoming().map_while(Result::ok) {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let Ok(mut w) = conn.try_clone() else { return };
                for line in BufReader::new(conn).lines().map_while(Result::ok) {
                    let reply = match serde_json::from_str::<Value>(&line) {
                        Ok(v) if v["cmd"] == "network_outputs" => {
                            let outputs: Vec<_> = network_audio::playback_outputs().into_iter()
                                .map(|(id, name)| json!({"id": id, "name": name})).collect();
                            json!({"ok": true, "outputs": outputs}).to_string()
                        }
                        Ok(v) if v["cmd"] == "network_playback" && v["output"].as_str().is_some_and(|id| {
                            !network_audio::playback_outputs().iter().any(|(key, _)| key == id)
                        }) => json!({"ok": false, "message": "That audio output is no longer available"}).to_string(),
                        Ok(v) => {
                            let (rtx, rrx) = mpsc::channel();
                            if tx.send(Ev::Ctl(v, rtx)).is_err() {
                                return;
                            }
                            rrx.recv_timeout(Duration::from_secs(5)).unwrap_or_else(|_| "{\"ok\":false}".into())
                        }
                        Err(e) => json!({ "ok": false, "message": e.to_string() }).to_string(),
                    };
                    if w.write_all(format!("{reply}\n").as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    Ok(())
}

/// `--list-apps`: asks the phone to re-send its app list (svc 17 cmd 2) and prints it.
/// With `json`, prints the list as one JSON array (`pkg`, `name`, `cmp`, `userId`, `work`) instead of TSV.
fn list_apps(json: bool) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    watch(&[17], tx)?;
    let d = Daemon::connect()?;
    std::thread::sleep(Duration::from_millis(200));
    d.send(17, json!({ "ver": "1", "cmd": 2 }));
    let deadline = Instant::now() + Duration::from_secs(15);
    let apps = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left) {
            Ok(Ev::Phone(17, msg)) if msg.get("cmd").and_then(Value::as_i64) == Some(1) => break app_list(&msg),
            Ok(Ev::Phone(..)) => continue,
            _ => {
                let cached = load_apps();
                if cached.as_array().is_some_and(|a| !a.is_empty()) {
                    eprintln!("the phone did not answer; showing the cached list ({})", apps_cache_path().display());
                    break cached;
                }
                bail!("the phone did not send its app list (svc 17) within 15 s");
            }
        }
    };
    save_apps(&apps);
    if json {
        println!("{apps}");
        return Ok(());
    }
    for a in apps.as_array().into_iter().flatten() {
        println!(
            "{}\t{}\t{}\t{}",
            a["pkg"].as_str().unwrap_or(""),
            a["userId"],
            a["name"].as_str().unwrap_or(""),
            a["cmp"].as_str().unwrap_or("")
        );
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).unwrap_or("");
    match mode {
        "-h" | "--help" => {
            println!("{USAGE}");
            return Ok(());
        }
        "--list-apps" => return list_apps(args.get(1).is_some_and(|a| a == "--json")),
        "--sessions" => {
            let r = host_call(&json!({ "cmd": "sessions" })).context("no host running")?;
            println!("{r}");
            return Ok(());
        }
        "--close" => {
            let sid: i64 = args.get(1).context("--close SESSIONID")?.parse()?;
            println!("{}", host_call(&json!({ "cmd": "close", "sessionId": sid })).context("no host running")?);
            return Ok(());
        }
        flag @ ("--network-audio" | "--network-mic") => {
            let command = if flag == "--network-mic" { "network_mic" } else { "network_audio" };
            let action = args.get(1).map(String::as_str).unwrap_or("status");
            if !matches!(action, "on" | "off" | "status") || args.len() > 2 {
                bail!("usage: smartconnect-mirror {flag} [on|off|status]");
            }
            let response = host_call(&json!({"cmd": command, "action": action})).context("no stream host running")?;
            println!("{response}");
            if response["ok"] != true {
                bail!("stream host rejected the network audio command");
            }
            return Ok(());
        }
        "--app" => {
            let pkg = args.get(1).context("--app needs a package name")?;
            let mut req = json!({ "cmd": "app", "pkg": pkg });
            if let Some(cmp) = args.get(2) {
                req["cmp"] = json!(cmp);
            }
            if let Some(r) = host_call(&req) {
                println!("host: {r}");
                return Ok(());
            }
            println!("no host running: streaming {pkg} from this process");
        }
        // A running host owns the views too (one process, one instanceId, no double answers).
        "" | "--desktop" => {
            let cmd = if mode.is_empty() { "mirror" } else { "desktop" };
            if let Some(r) = host_call(&json!({ "cmd": cmd })) {
                println!("host: {r}");
                return Ok(());
            }
        }
        "--host" => {}
        other => bail!("unknown argument {other}\n{USAGE}"),
    }
    for extra in args.iter().skip(1).filter(|a| a.starts_with("--") && mode != "--app") {
        if !(mode == "--host" && extra == "--resize") {
            eprintln!("ignoring unknown argument {extra} for {mode:?}");
        }
    }

    // GL's Wayland window has no keyboard support, its X11 window has keys + wheel + buttons:
    // prefer X11 (XWayland) when there is one. MIRROR_GL_WAYLAND=1 keeps native Wayland.
    if std::env::var_os("DISPLAY").is_some()
        && std::env::var_os("GST_GL_WINDOW").is_none()
        && std::env::var_os("MIRROR_GL_WAYLAND").is_none()
    {
        // SAFETY: single-threaded here, before GStreamer or any other thread starts.
        unsafe { std::env::set_var("GST_GL_WINDOW", "x11") };
    }
    gst::init()?;
    let main_loop = glib::MainLoop::new(None, false);

    let (tx, rx) = mpsc::channel::<Ev>();
    let is_host = mode == "--host";
    let mut services = vec![1, 15, 17, network_audio::SERVICE, actions::SERVICE_LOCAL_EVENTS];
    if is_host {
        services.extend([network_audio::CALL_NOTIFICATIONS, network_audio::OTHER_NOTIFICATIONS]);
    }
    watch(&services, tx.clone())?;
    watch_phone_connection(tx.clone())?;
    let d = Daemon::connect()?;
    if is_host {
        // Launchers of streams not opened for three months go; the ones in use are touched when written.
        winicon::prune_launchers(&winicon::launcher_dir(), Duration::from_secs(90 * 24 * 3600));
    }
    if is_host {
        serve_control(tx.clone())?;
    }
    let env = |k: &str| std::env::var(k).ok();
    let resize =
        is_host && (args.iter().any(|a| a == "--resize") || resize::enabled(env(resize::ENV_RESIZE).as_deref()));
    let background = is_host && actions::enabled(env(actions::ENV_BACKGROUND).as_deref());
    let host = Rc::new(RefCell::new(Host {
        d: d.clone(),
        instance_id: instance_id(),
        own_mirror: matches!(mode, "" | "--host" | "--desktop"),
        own_apps: matches!(mode, "--host" | "--app"),
        answer_views: is_host,
        background,
        network_audio: network_audio::Controller::new(is_host && env(network_audio::ENV_ENABLE).as_deref() == Some("1"), false),
        actions: actions::PendingActions::default(),
        resize,
        last_resize_poll: Instant::now(),
        view_resolution: None,
        exit_when_idle: !is_host,
        sessions: HashMap::new(),
        queue: VecDeque::new(),
        inflight: None,
        had_session: false,
        last_hb: Instant::now(),
        names: HashMap::new(),
        apps: load_apps(),
        x11: X11::connect(),
        main_loop: main_loop.clone(),
    }));
    {
        let mut h = host.borrow_mut();
        let apps = h.apps.clone();
        for a in apps.as_array().into_iter().flatten() {
            if let (Some(p), Some(n)) = (a["pkg"].as_str(), a["name"].as_str()) {
                h.names.insert(p.to_owned(), n.to_owned());
            }
        }
    }

    {
        let h = host.clone();
        glib::timeout_add_local(Duration::from_millis(15), move || {
            let mut h = h.borrow_mut();
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    Ev::DaemonGone => {
                        h.close_all("daemon went away", false);
                        h.main_loop.quit();
                        return glib::ControlFlow::Break;
                    }
                    Ev::PhoneConnected(connected) => {
                        let d = h.d.clone();
                        h.network_audio.set_connected(&d, connected);
                    }
                    Ev::Phone(svc, data) => {
                        if let Err(e) = h.on_frame(svc, &data) {
                            eprintln!("handling svc {svc}: {e:#}");
                        }
                    }
                    Ev::Ctl(v, reply) => {
                        let r = h.on_ctl(&v);
                        let _ = reply.send(r.to_string());
                    }
                }
            }
            h.tick();
            glib::ControlFlow::Continue
        });
    }
    for sig in [2, 15] {
        let h = host.clone();
        glib::unix_signal_add_local(sig, move || {
            let mut h = h.borrow_mut();
            h.close_all("signal", true);
            h.main_loop.quit();
            glib::ControlFlow::Break
        });
    }
    println!("{BINDINGS}");

    match mode {
        "" => {
            println!("asking the phone to start mirroring");
            d.send(1, views::start(1));
        }
        "--desktop" => {
            println!("asking the phone to start Ready For desktop");
            d.send(1, views::start(2));
        }
        "--app" => {
            let cmp = args.get(2).map(String::as_str);
            let mut h = host.borrow_mut();
            let r = start_req_for(&args[1], cmp, &h.apps);
            h.request(r, false);
        }
        _ => println!(
            "host: waiting for streams (control socket {}); background notification actions {}, window resize {}",
            host_socket_path().display(),
            if background { "on" } else { "off" },
            if resize { "on" } else { "off" }
        ),
    }
    main_loop.run();
    if is_host {
        let _ = std::fs::remove_file(host_socket_path());
    }
    // Let the stop messages reach the daemon before the socket closes.
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_and_class_are_written_to_a_real_x11_window() {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, WindowClass};
        let Some(x) = X11::connect() else { return }; // no X display here: nothing to check
        let root = x.conn.setup().roots[0].root;
        let win = x.conn.generate_id().unwrap();
        x.conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
        let icon = winicon::icon_for("mirror", std::path::Path::new("/nonexistent"));
        x.set_icon(win, &icon);
        x.set_class(win, "smartconnect-mirror", "Phone — Smart Connect");
        let prop = x.conn.get_property(false, win, x.net_wm_icon, AtomEnum::CARDINAL, 0, 1 << 20).unwrap().reply().unwrap();
        let values: Vec<u32> = prop.value32().unwrap().collect();
        assert_eq!(values[..2], [256, 256], "width and height come first");
        assert_eq!(values.len(), 2 + 256 * 256);
        assert_eq!(values[2..], icon.argb[..], "then the pixels, unchanged");
        let class = x.conn.get_property(false, win, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 64).unwrap().reply().unwrap();
        assert_eq!(class.value, "smartconnect-mirror\0Phone — Smart Connect\0".as_bytes());
        assert_eq!(x.class_of(win).as_deref(), Some("smartconnect-mirror\0Phone — Smart Connect\0".as_bytes()), "class_of reads back what set_class wrote");
        x.set_app_id(win, "smartconnect.stream.mirror");
        for (name, atom) in [("_KDE_NET_WM_DESKTOP_FILE", x.kde_desktop_file), ("_GTK_APPLICATION_ID", x.gtk_app_id)] {
            let r = x.conn.get_property(false, win, atom, x.utf8, 0, 64).unwrap().reply().unwrap();
            assert_eq!(r.value, b"smartconnect.stream.mirror", "{name} names the launcher");
        }
        x.conn.destroy_window(win).unwrap();
        x.conn.flush().unwrap();
    }

    #[test]
    fn a_window_gets_the_arrow_cursor() {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
        let Some(x) = X11::connect() else { return }; // no X display here
        let root = x.conn.setup().roots[0].root;
        let win = x.conn.generate_id().unwrap();
        x.conn.create_window(0, win, root, 0, 0, 1, 1, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
        assert!(x.set_arrow(win), "the theme's arrow, or the X server's own, always loads");
        x.conn.destroy_window(win).unwrap().check().unwrap();
        assert!(!x.set_arrow(win), "a window that is gone is reported");
    }

    #[test]
    fn a_window_is_found_by_its_title_as_the_client_not_the_managers_frame() {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, CreateWindowAux, PropMode, WindowClass};
        use x11rb::wrapper::ConnectionExt as _;
        let Some(x) = X11::connect() else { return }; // no X display here
        let root = x.conn.setup().roots[0].root;
        let has_list = x.conn.get_property(false, root, x.net_client_list, AtomEnum::WINDOW, 0, 1).unwrap().reply().unwrap().type_ == u32::from(AtomEnum::WINDOW);
        if !has_list {
            return; // a window manager without _NET_CLIENT_LIST: the tree search is used instead
        }
        let title = format!("sc-find-test-{}", std::process::id());
        let win = x.conn.generate_id().unwrap();
        x.conn.create_window(0, win, root, 0, 0, 80, 40, 0, WindowClass::INPUT_OUTPUT, 0, &CreateWindowAux::new()).unwrap();
        x.conn.change_property8(PropMode::REPLACE, win, x.net_wm_name, x.utf8, title.as_bytes()).unwrap();
        x.conn.map_window(win).unwrap();
        x.conn.flush().unwrap();
        // The manager lists the window a moment after it is mapped.
        let mut found = None;
        for _ in 0..40 {
            found = x.find_window(&title, true);
            if found.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = x.conn.destroy_window(win);
        let _ = x.conn.flush();
        if let Some(found) = found {
            assert_eq!(found, win, "the client window itself, never a frame the manager made around it");
        }
    }

    /// A host whose "daemon" is one end of a socket pair; the other end sees what it sends.
    fn test_host(answer_views: bool) -> (Host, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        theirs.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        let host = Host {
            d: Arc::new(Daemon { cmd: Mutex::new(ours) }),
            instance_id: 7,
            own_mirror: true,
            own_apps: true,
            answer_views,
            background: true,
            network_audio: network_audio::Controller::new(false, true),
            actions: actions::PendingActions::default(),
            resize: false,
            last_resize_poll: Instant::now(),
            view_resolution: None,
            exit_when_idle: false,
            sessions: HashMap::new(),
            queue: VecDeque::new(),
            inflight: None,
            had_session: false,
            last_hb: Instant::now(),
            names: HashMap::new(),
            apps: json!([]),
            x11: None,
            main_loop: glib::MainLoop::new(None, false),
        };
        (host, theirs)
    }

    /// The `send` requests written so far, as (service, data).
    fn sent(theirs: &UnixStream) -> Vec<(i64, Value)> {
        let mut out = Vec::new();
        let mut r = BufReader::new(theirs);
        let mut line = String::new();
        while r.read_line(&mut line).is_ok_and(|n| n > 0) {
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["cmd"], "send");
            out.push((v["service"].as_i64().unwrap(), v["data"].clone()));
            line.clear();
        }
        out
    }

    #[test]
    fn a_phone_closed_window_still_stops_network_audio() {
        gst::init().unwrap();
        let (mut host, daemon) = test_host(true);
        let session = Session::new(
            SessionInfo {
                sid: 42, pkg: "mobile".into(), user_id: json!(0), cmp: Value::Null,
                shortcut_id: Value::Null, title: "Virtual Phone".into(), headless: false,
            },
            ice::CandidateFilter::Any,
            host.d.clone(),
        ).unwrap();
        session.st.lock().unwrap().display_id = Some(5);
        host.sessions.insert(42, session);
        host.on_ctl(&json!({"cmd": "network_audio", "action": "on"}));
        host.on_frame(15, &json!({"cmd": 8, "data": {"sessionId": 42, "state": 0}})).unwrap();
        let commands = sent(&daemon);
        assert_eq!(
            commands.iter().map(|(svc, msg)| (*svc, msg["cmd"].as_i64().unwrap())).collect::<Vec<_>>(),
            [(21, 1), (21, 5)],
        );
    }

    #[test]
    fn destroying_the_last_x11_stream_window_stops_network_audio() {
        use x11rb::connection::Connection as _;
        use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, WindowClass};
        let Some(x) = X11::connect() else { return };
        gst::init().unwrap();
        let (mut host, daemon) = test_host(true);
        let root = x.conn.setup().roots[0].root;
        let window = x.conn.generate_id().unwrap();
        x.conn.create_window(0, window, root, 0, 0, 64, 64, 0, WindowClass::INPUT_OUTPUT,
            0, &CreateWindowAux::new()).unwrap().check().unwrap();
        let stream = Session::new(
            SessionInfo {
                sid: 42, pkg: "mobile".into(), user_id: json!(0), cmp: Value::Null,
                shortcut_id: Value::Null, title: "Virtual Phone".into(), headless: false,
            },
            ice::CandidateFilter::Any,
            host.d.clone(),
        ).unwrap();
        stream.st.lock().unwrap().display_id = Some(5);
        *stream.found_win.lock().unwrap() = Some(window);
        stream.adopt_window(&x);
        host.x11 = Some(x);
        host.sessions.insert(42, stream);
        host.on_ctl(&json!({"cmd": "network_audio", "action": "on"}));
        host.x11.as_ref().unwrap().conn.destroy_window(window).unwrap().check().unwrap();
        host.tick();
        assert!(host.sessions.is_empty());
        let commands = sent(&daemon);
        let audio: Vec<_> = commands.iter().filter(|(svc, _)| *svc == 21)
            .map(|(_, msg)| msg["cmd"].as_i64().unwrap()).collect();
        assert_eq!(audio, [1, 5]);
    }

    fn click(kind: &str, pkg: &str) -> Value {
        json!({ "event": "notification_action", "kind": kind, "pkg": pkg, "key": format!("0|{pkg}|1|null|10001"), "actionId": 1, "service": 5 })
    }

    fn invite(pkg: &str) -> Value {
        json!({ "ver": "1", "cmd": 2, "data": { "deviceId": "<phone-id>", "pkg": pkg, "pkgName": "Example", "source": 1, "userId": 0, "cmp": null } })
    }

    #[test]
    fn action_click_then_invite_runs_headless() {
        let (mut h, theirs) = test_host(true);
        h.on_frame(actions::SERVICE_LOCAL_EVENTS, &click("action", "com.example.clock")).unwrap();
        h.on_frame(15, &invite("com.example.clock")).unwrap();
        let (req, _) = h.inflight.as_ref().expect("cmd 1 in flight");
        assert!(req.headless);
        let out = sent(&theirs);
        assert_eq!(out.len(), 1);
        let (svc, data) = &out[0];
        assert_eq!((*svc, data["cmd"].as_i64()), (15, Some(1)));
        assert_eq!(data["data"]["pkg"], "com.example.clock");
        assert_eq!(data["data"]["source"], 1);
        assert_eq!(data["data"]["supportCustomDisplay"], false);
    }

    #[test]
    fn open_clicks_and_plain_invites_get_a_window() {
        let (mut h, _theirs) = test_host(true);
        h.on_frame(actions::SERVICE_LOCAL_EVENTS, &click("action", "com.a")).unwrap();
        h.on_frame(actions::SERVICE_LOCAL_EVENTS, &click("open", "com.a")).unwrap();
        h.on_frame(15, &invite("com.a")).unwrap();
        assert!(!h.inflight.as_ref().unwrap().0.headless, "Open wins over an earlier button click");
        let (mut h, _theirs) = test_host(true);
        h.on_frame(actions::SERVICE_LOCAL_EVENTS, &click("action", "com.other")).unwrap();
        h.on_frame(15, &invite("com.a")).unwrap();
        assert!(!h.inflight.as_ref().unwrap().0.headless, "a click for another app");
        let (mut h, _theirs) = test_host(true);
        h.background = false;
        h.on_frame(actions::SERVICE_LOCAL_EVENTS, &click("action", "com.a")).unwrap();
        h.on_frame(15, &invite("com.a")).unwrap();
        assert!(!h.inflight.as_ref().unwrap().0.headless, "SMARTCONNECT_BACKGROUND_ACTIONS=0");
    }

    #[test]
    fn repeated_invites_send_one_start() {
        let (mut h, theirs) = test_host(true);
        h.on_frame(15, &invite("com.a")).unwrap();
        h.on_frame(15, &invite("com.a")).unwrap();
        assert_eq!(sent(&theirs).len(), 1);
        assert!(h.queue.is_empty());
    }

    #[test]
    fn phone_view_invite_is_accepted_and_sized() {
        let (mut h, theirs) = test_host(true);
        let svc1 = json!({ "ver": "1.0.0", "cmd": 0, "view": 2, "resolution": { "width": 2560, "height": 1440 } });
        h.on_frame(1, &svc1).unwrap();
        h.on_frame(15, &invite("desktop")).unwrap();
        let out = sent(&theirs);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].0, 1);
        assert_eq!(
            (out[0].1["cmd"].as_i64(), out[0].1["view"].as_i64(), out[0].1["reply"].as_i64()),
            (Some(1), Some(2), Some(1))
        );
        let start = &out[1].1["data"];
        assert_eq!((out[1].0, start["pkg"].as_str()), (15, Some("desktop")));
        assert_eq!((start["width"].as_i64(), start["height"].as_i64()), (Some(2560), Some(1440)));
        assert_eq!(h.title_for("desktop"), "Mobile desktop — Smart Connect");
    }

    #[test]
    fn only_the_host_answers_view_invites() {
        let (mut h, theirs) = test_host(false);
        h.on_frame(1, &json!({ "ver": "1.0.0", "cmd": 0, "view": 1 })).unwrap();
        h.on_frame(1, &json!({ "ver": "1.0.0", "cmd": 31, "view": 7 })).unwrap();
        assert!(sent(&theirs).is_empty());
    }

    #[test]
    fn start_request_defaults() {
        let apps = json!([{ "pkg": "com.example", "name": "Example", "cmp": "com.example.Main", "userId": 10 }]);
        let r = start_req_for("com.example", None, &apps);
        assert_eq!((r.cmp.as_str(), r.user_id.as_i64(), r.source), (Some("com.example.Main"), Some(10), 0));
        assert_eq!(r.name.as_deref(), Some("Example"));
        assert!(!r.headless, "PC-initiated starts always get a window");
    }
}
