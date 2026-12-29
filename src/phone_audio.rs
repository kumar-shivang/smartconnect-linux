//! The phone's media audio on this PC's speakers, over Bluetooth (A2DP).
//!
//! The PC is already a Bluetooth audio sink (BlueZ with PipeWire's Bluetooth plugin), and the phone is
//! already paired with it for the Bluetooth wake. What was missing is a way to switch it on without
//! going through the phone's media-output menu: this connects (and disconnects) the phone's
//! "Audio Source" profile, so PipeWire gets a sink for it and the phone's media plays on the PC.
//! One direction only: phone to PC.
//!
//! The phone is found among BlueZ's paired devices by name (the name or model the Smart Connect
//! session reported) and an A2DP source; once found, its address is remembered in
//! `phone-audio.json`, so it also works while Smart Connect is not connected. Control commands
//! (`control.rs`): `audio_status`, `audio_connect`, `audio_disconnect`, `audio_auto {on}`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bluer::Uuid;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{debug, info, warn};

use crate::server::Daemon;

/// "Audio Source" (0x110A): what a phone offers while it plays media. Connecting this profile makes
/// this PC the sink.
const A2DP_SOURCE: Uuid = Uuid::from_u128(0x0000110a_0000_1000_8000_00805f9b34fb);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// After connecting or disconnecting, how long to wait for BlueZ's audio transport to appear or go.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(4);
/// Services only a phone offers: Phonebook Access Server (0x112F), SIM Access (0x112D) and Message Access
/// Server (0x1132). Earbuds, speakers and laptops have none of them.
const PHONE_ONLY_SERVICES: [u16; 3] = [0x112f, 0x112d, 0x1132];

/// What is kept in `<state dir>/phone-audio.json`.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Connect the phone's audio whenever the phone connects to Smart Connect.
    pub auto: bool,
    /// The phone's Bluetooth address, remembered the first time it was found.
    pub address: Option<String>,
    /// Its name when it was found, to recognise it again after a rename of the address list.
    pub name: Option<String>,
}

fn settings_file() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("smartconnect-linux").join("phone-audio.json")
}

impl Settings {
    pub fn load_from(path: &std::path::Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }

    fn load() -> Self {
        Self::load_from(&settings_file())
    }

    fn save(&self) {
        if let Err(e) = self.save_to(&settings_file()) {
            warn!("phone audio: could not save {}: {e}", settings_file().display());
        }
    }
}

/// One BlueZ device, reduced to what picking the phone needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub address: String,
    pub name: String,
    pub alias: String,
    pub paired: bool,
    pub connected: bool,
    pub a2dp_source: bool,
    /// Offers a service only a phone has (see `PHONE_ONLY_SERVICES`).
    pub phone_like: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pick<'a> {
    Found(&'a Candidate),
    /// No paired device with an A2DP source matches.
    Missing,
    /// Several paired devices match the phone's name.
    Ambiguous(Vec<&'a Candidate>),
}

fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}

/// Picks the phone among BlueZ's devices: a paired device with an A2DP source whose name or alias is
/// one of `names` (what Smart Connect knows the phone as). Without a name match, the remembered
/// `address` is used; without that, the one paired device that looks like a phone (it offers a service
/// only phones have), so the first use works before Smart Connect has told us the phone's name.
pub fn pick_phone<'a>(candidates: &'a [Candidate], names: &[String], address: Option<&str>) -> Pick<'a> {
    let usable: Vec<&Candidate> = candidates.iter().filter(|c| c.paired && c.a2dp_source).collect();
    let wanted: Vec<String> = names.iter().map(|n| norm(n)).filter(|n| !n.is_empty()).collect();
    let by_name: Vec<&Candidate> = usable.iter().copied().filter(|c| wanted.contains(&norm(&c.name)) || wanted.contains(&norm(&c.alias))).collect();
    match by_name.as_slice() {
        [one] => return Pick::Found(one),
        [] => {}
        _ => {
            // Several devices with the phone's name: the remembered one decides, else the user must.
            if let Some(a) = address.and_then(|a| by_name.iter().copied().find(|c| c.address.eq_ignore_ascii_case(a))) {
                return Pick::Found(a);
            }
            return Pick::Ambiguous(by_name);
        }
    }
    if let Some(c) = address.and_then(|a| usable.iter().copied().find(|c| c.address.eq_ignore_ascii_case(a))) {
        return Pick::Found(c);
    }
    let phones: Vec<&Candidate> = usable.iter().copied().filter(|c| c.phone_like).collect();
    match phones.as_slice() {
        [one] => Pick::Found(one),
        [] => Pick::Missing,
        _ => Pick::Ambiguous(phones),
    }
}

/// What the status command answers.
pub fn status_json(settings: &Settings, found: Result<&Candidate, &str>) -> Value {
    match found {
        Ok(c) => json!({
            "ok": true, "available": true, "connected": c.connected, "auto": settings.auto,
            "phone": { "name": c.alias, "address": c.address },
            "message": if c.connected { "The phone's audio is connected to this PC" } else { "The phone's audio is not connected" },
        }),
        Err(reason) => json!({ "ok": true, "available": false, "connected": false, "auto": settings.auto, "message": reason }),
    }
}

/// The names Smart Connect knows the phone by (its device name and model), from the live status.
fn phone_names(daemon: &Daemon, settings: &Settings) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(&daemon.status.snapshot()) {
        for key in ["name", "model"] {
            if let Some(s) = v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                names.push(s.to_owned());
            }
        }
    }
    names.extend(settings.name.clone());
    names
}

/// BlueZ's object path for a device.
fn device_path(adapter: &str, address: &str) -> String {
    format!("/org/bluez/{adapter}/dev_{}", address.replace(':', "_"))
}

/// Whether one of `transports` (object paths of `org.bluez.MediaTransport1`) belongs to `device`.
fn has_transport(transports: &[String], device: &str) -> bool {
    transports.iter().any(|t| t.strip_prefix(device).is_some_and(|rest| rest.starts_with('/')))
}

/// Object paths of BlueZ's audio transports: one exists while a device's audio is connected, and it is
/// gone when the audio profile is disconnected, even if the Bluetooth link itself stays up (which the
/// device's `Connected` property does not tell apart). `None` when the system bus can't be asked.
async fn transport_paths() -> Option<Vec<String>> {
    let conn = zbus::Connection::system().await.ok()?;
    let proxy = zbus::fdo::ObjectManagerProxy::builder(&conn).destination("org.bluez").ok()?.path("/").ok()?.build().await.ok()?;
    let objects = proxy.get_managed_objects().await.ok()?;
    Some(
        objects
            .into_iter()
            .filter(|(_, interfaces)| interfaces.keys().any(|i| i.as_str() == "org.bluez.MediaTransport1"))
            .map(|(path, _)| path.to_string())
            .collect(),
    )
}

/// Whether the audio of the device at `address` is connected now.
async fn audio_up(adapter_name: &str, address: &str, link_up: bool) -> bool {
    match transport_paths().await {
        Some(t) => has_transport(&t, &device_path(adapter_name, address)),
        None => link_up,
    }
}

async fn adapter() -> Result<bluer::Adapter, String> {
    let session = bluer::Session::new().await.map_err(|e| format!("Bluetooth is not available ({e}); is bluetoothd running?"))?;
    let adapter = session.default_adapter().await.map_err(|_| "This PC has no Bluetooth adapter".to_owned())?;
    if !adapter.is_powered().await.unwrap_or(false) {
        return Err("Bluetooth is off on this PC".to_owned());
    }
    Ok(adapter)
}

async fn candidates(adapter: &bluer::Adapter) -> Vec<(Candidate, bluer::Device)> {
    let transports = transport_paths().await;
    let adapter_name = adapter.name().to_owned();
    let mut out = Vec::new();
    for address in adapter.device_addresses().await.unwrap_or_default() {
        let Ok(device) = adapter.device(address) else { continue };
        let uuids = device.uuids().await.ok().flatten().unwrap_or_default();
        out.push((
            Candidate {
                address: address.to_string(),
                name: device.name().await.ok().flatten().unwrap_or_default(),
                alias: device.alias().await.unwrap_or_default(),
                paired: device.is_paired().await.unwrap_or(false),
                // The audio connection, not the Bluetooth link: see `transport_paths`.
                connected: match &transports {
                    Some(t) => has_transport(t, &device_path(&adapter_name, &address.to_string())),
                    None => device.is_connected().await.unwrap_or(false),
                },
                a2dp_source: uuids.contains(&A2DP_SOURCE),
                phone_like: PHONE_ONLY_SERVICES.iter().any(|s| uuids.contains(&Uuid::from_u128((u128::from(*s) << 96) | 0x0000_1000_8000_00805f9b34fb))),
            },
            device,
        ));
    }
    out
}

/// The phone's BlueZ device, or why it can't be used.
async fn find_phone(daemon: &Daemon, settings: &mut Settings) -> Result<(Candidate, bluer::Device), String> {
    let adapter = adapter().await?;
    let all = candidates(&adapter).await;
    let list: Vec<Candidate> = all.iter().map(|(c, _)| c.clone()).collect();
    let names = phone_names(daemon, settings);
    let chosen = match pick_phone(&list, &names, settings.address.as_deref()) {
        Pick::Found(c) => c.clone(),
        Pick::Missing => {
            return Err("No paired phone with Bluetooth audio found: pair the phone with this PC in the system's Bluetooth settings".to_owned());
        }
        Pick::Ambiguous(c) => {
            let names: Vec<String> = c.iter().map(|c| format!("{} ({})", c.alias, c.address)).collect();
            return Err(format!("Several paired devices could be the phone: {}", names.join(", ")));
        }
    };
    if settings.address.as_deref() != Some(&chosen.address) || settings.name.as_deref() != Some(&chosen.name) {
        settings.address = Some(chosen.address.clone());
        settings.name = Some(chosen.name.clone());
        settings.save();
    }
    let device = all.into_iter().find(|(c, _)| c.address == chosen.address).map(|(_, d)| d).ok_or("the phone's Bluetooth device disappeared")?;
    Ok((chosen, device))
}

fn active_bluetooth_input(input: &Value) -> Option<&str> {
    let props = &input["properties"];
    if props["device.api"] != "bluez5" || props["api.bluez5.profile"] != "a2dp-source"
        || !crate::audio_focus::audible_input(input)
    {
        return None;
    }
    props["api.bluez5.address"].as_str()
}

/// Pause media over AVRCP only when the paired phone is playing through A2DP.
pub(crate) async fn pause_bluetooth(daemon: &Daemon, inputs: &[Value]) -> anyhow::Result<bool> {
    let addresses: Vec<_> = inputs.iter().filter_map(active_bluetooth_input).collect();
    if addresses.is_empty() {
        return Ok(false);
    }
    let Ok((candidate, device)) = find_phone(daemon, &mut Settings::load()).await else {
        return Ok(false);
    };
    if !candidate.connected || !addresses.iter().any(|address| address.eq_ignore_ascii_case(&candidate.address)) {
        return Ok(false);
    }

    let bus = zbus::Connection::system().await?;
    let path = device_path(device.adapter_name(), &candidate.address);
    let control = zbus::Proxy::new(&bus, "org.bluez", path.as_str(), "org.bluez.MediaControl1").await?;
    if let Ok(path) = control.get_property::<zbus::zvariant::OwnedObjectPath>("Player").await {
        let player = zbus::Proxy::new(&bus, "org.bluez", path, "org.bluez.MediaPlayer1").await?;
        if player.get_property::<String>("Status").await.is_ok_and(|status| matches!(status.as_str(), "paused" | "stopped" | "error")) {
            return Ok(false);
        }
        player.call::<_, _, ()>("Pause", &()).await?;
    } else {
        // Some phones expose AVRCP passthrough without an addressed MediaPlayer1 object.
        control.call::<_, _, ()>("Pause", &()).await?;
    }
    Ok(true)
}

async fn report(daemon: &Daemon) -> Value {
    let mut settings = Settings::load();
    match find_phone(daemon, &mut settings).await {
        Ok((c, _)) => status_json(&settings, Ok(&c)),
        Err(reason) => status_json(&settings, Err(&reason)),
    }
}

#[derive(PartialEq, Eq)]
enum AudioRequest {
    Connect,
    Disconnect,
    AutoConnect,
    ReleaseOwned,
}

/// Connects or disconnects the phone’s A2DP profile and returns the new status.
async fn switch(daemon: &Daemon, request: AudioRequest) -> Value {
    let mut owned = daemon.owned_phone_audio.lock().await;
    let mut settings = Settings::load();
    let on = matches!(request, AudioRequest::Connect | AudioRequest::AutoConnect);
    if (request == AudioRequest::AutoConnect && (!settings.auto || !daemon.allows_auto_audio()))
        || (request == AudioRequest::ReleaseOwned && (owned.is_none() || daemon.allows_auto_audio()))
    {
        return json!({"ok": true, "message": "No automatic Bluetooth audio action needed"});
    }
    let (candidate, device) = match find_phone(daemon, &mut settings).await {
        Ok(found) => found,
        Err(reason) => return json!({ "ok": false, "message": reason, "available": false, "connected": false, "auto": settings.auto }),
    };
    if request == AudioRequest::ReleaseOwned && owned.as_deref() != Some(&candidate.address) {
        return json!({"ok": true, "message": "Bluetooth audio was connected separately"});
    }
    let result = if on {
        tokio::time::timeout(CONNECT_TIMEOUT, device.connect_profile(&A2DP_SOURCE)).await
    } else {
        tokio::time::timeout(CONNECT_TIMEOUT, device.disconnect_profile(&A2DP_SOURCE)).await
    };
    let outcome = match result {
        Ok(Ok(())) => {
            if on && !candidate.connected {
                *owned = Some(candidate.address.clone());
            } else if !on && owned.as_deref() == Some(&candidate.address) {
                *owned = None;
            }
            Ok(())
        }
        Ok(Err(e)) if on && e.kind == bluer::ErrorKind::AlreadyConnected => Ok(()),
        Ok(Err(e)) => Err(format!("{e}")),
        Err(_) => Err("the phone did not answer in time (is its Bluetooth on and in range?)".to_owned()),
    };
    // BlueZ answers before the audio transport appears or goes: wait for it, so the state we report is the
    // final one (an early answer would flip the switch back and forth).
    let mut now = candidate.connected;
    if outcome.is_ok() {
        let adapter_name = device.adapter_name().to_owned();
        let link = device.is_connected().await.unwrap_or(false);
        let deadline = tokio::time::Instant::now() + SETTLE_TIMEOUT;
        loop {
            now = audio_up(&adapter_name, &candidate.address, link).await;
            if now == on || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    let mut v = status_json(&settings, Ok(&Candidate { connected: now, ..candidate }));
    match outcome {
        Ok(()) => info!(on, "phone audio: {}", if on { "connected" } else { "disconnected" }),
        Err(e) => {
            warn!(on, "phone audio: {e}");
            v["ok"] = json!(false);
            v["message"] = json!(if on { format!("Could not connect the phone's audio: {e}") } else { format!("Could not disconnect the phone's audio: {e}") });
        }
    }
    v
}

/// Handles the `audio_*` control commands; `None` for any other command.
pub async fn command(daemon: &Daemon, v: &Value) -> Option<String> {
    let cmd = v.get("cmd").and_then(Value::as_str)?;
    let work = async {
        match cmd {
            "audio_status" => Some(report(daemon).await),
            "audio_connect" => Some(switch(daemon, AudioRequest::Connect).await),
            "audio_disconnect" => Some(switch(daemon, AudioRequest::Disconnect).await),
            "audio_auto" => {
                let mut settings = Settings::load();
                settings.auto = v.get("on").and_then(Value::as_bool).unwrap_or(!settings.auto);
                settings.save();
                Some(report(daemon).await)
            }
            _ => None,
        }
    };
    let reply = tokio::time::timeout(CONNECT_TIMEOUT + Duration::from_secs(10), work).await;
    match reply {
        Ok(Some(v)) => Some(v.to_string()),
        Ok(None) => None,
        Err(_) => Some(json!({ "ok": false, "message": "Bluetooth did not answer in time" }).to_string()),
    }
}

/// Close only an A2DP route that Smart Connect opened.
pub fn on_intentional_disconnect(daemon: Arc<Daemon>) {
    tokio::spawn(async move {
        let reply = switch(&daemon, AudioRequest::ReleaseOwned).await;
        debug!("phone audio (disconnect): {}", reply["message"]);
    });
}

/// Called when a phone session is up: connects the phone's audio when "auto" is on. Best effort.
pub fn on_phone_connected(daemon: Arc<Daemon>) {
    if !Settings::load().auto {
        return;
    }
    tokio::spawn(async move {
        // The session's name and model are known a moment later.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let v = switch(&daemon, AudioRequest::AutoConnect).await;
        debug!("phone audio (auto): {}", v["message"]);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(address: &str, name: &str, paired: bool, source: bool) -> Candidate {
        Candidate { address: address.into(), name: name.into(), alias: name.into(), paired, connected: false, a2dp_source: source, phone_like: false }
    }
    fn phone(address: &str, name: &str) -> Candidate {
        Candidate { phone_like: true, ..dev(address, name, true, true) }
    }
    fn names(n: &[&str]) -> Vec<String> {
        n.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_phone_is_found_by_its_name_among_paired_audio_sources() {
        let list = vec![dev("AA", "OnePlus Buds", true, false), dev("BB", "motorola edge 70 max", true, true), dev("CC", "Laptop", true, true)];
        assert_eq!(pick_phone(&list, &names(&["Motorola Edge 70 Max"]), None), Pick::Found(&list[1]), "case does not matter");
        assert_eq!(pick_phone(&list, &names(&["  motorola edge 70 max "]), None), Pick::Found(&list[1]), "nor spaces around it");
        assert_eq!(pick_phone(&list, &names(&["Pixel"]), None), Pick::Missing);
        assert_eq!(pick_phone(&list, &[], None), Pick::Missing, "no name and nothing remembered");
    }

    #[test]
    fn a_device_must_be_paired_and_offer_audio() {
        let list = vec![dev("AA", "phone", false, true), dev("BB", "phone", true, false)];
        assert_eq!(pick_phone(&list, &names(&["phone"]), None), Pick::Missing, "unpaired and non-source devices are never used");
    }

    #[test]
    fn the_alias_counts_as_a_name() {
        let mut c = dev("AA", "XT2611-2", true, true);
        c.alias = "My phone".into();
        let list = vec![c];
        assert_eq!(pick_phone(&list, &names(&["my phone"]), None), Pick::Found(&list[0]));
    }

    #[test]
    fn the_remembered_address_is_used_when_the_name_is_not_known() {
        let list = vec![dev("AA:BB", "phone", true, true), dev("CC:DD", "other", true, true)];
        assert_eq!(pick_phone(&list, &[], Some("aa:bb")), Pick::Found(&list[0]), "an address compares without case");
        assert_eq!(pick_phone(&list, &[], None), Pick::Missing, "two plain audio sources and nothing else to go on");
        assert_eq!(pick_phone(&list, &[], Some("EE:FF")), Pick::Missing);
        // A name match wins over the remembered address.
        assert_eq!(pick_phone(&list, &names(&["other"]), Some("AA:BB")), Pick::Found(&list[1]));
    }

    #[test]
    fn without_a_name_the_one_device_that_looks_like_a_phone_is_used() {
        let list = vec![dev("AA", "Earbuds", true, true), phone("BB", "Some phone"), dev("CC", "Laptop", true, true)];
        assert_eq!(pick_phone(&list, &[], None), Pick::Found(&list[1]), "earbuds and laptops have no phone-only service");
        let two = vec![phone("AA", "Phone one"), phone("BB", "Phone two")];
        assert!(matches!(pick_phone(&two, &[], None), Pick::Ambiguous(v) if v.len() == 2));
        assert_eq!(pick_phone(&two, &[], Some("bb")), Pick::Found(&two[1]), "the remembered one decides");
        assert_eq!(pick_phone(&two, &names(&["phone two"]), None), Pick::Found(&two[1]), "and so does the name");
        let unpaired = vec![Candidate { paired: false, ..phone("AA", "phone") }];
        assert_eq!(pick_phone(&unpaired, &[], None), Pick::Missing);
    }

    #[test]
    fn two_devices_with_the_phones_name_need_the_remembered_one() {
        let list = vec![dev("AA", "phone", true, true), dev("BB", "phone", true, true)];
        assert!(matches!(pick_phone(&list, &names(&["phone"]), None), Pick::Ambiguous(v) if v.len() == 2));
        assert_eq!(pick_phone(&list, &names(&["phone"]), Some("bb")), Pick::Found(&list[1]));
    }

    #[test]
    fn settings_round_trip_and_survive_a_bad_file() {
        let dir = std::env::temp_dir().join(format!("sc-paudio-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("phone-audio.json");
        assert_eq!(Settings::load_from(&file), Settings::default(), "no file: defaults");
        let s = Settings { auto: true, address: Some("AA:BB".into()), name: Some("phone".into()) };
        s.save_to(&file).unwrap();
        assert_eq!(Settings::load_from(&file), s);
        assert!(!dir.join("phone-audio.json.tmp").exists(), "no temporary file is left");
        std::fs::write(&file, b"not json").unwrap();
        assert_eq!(Settings::load_from(&file), Settings::default(), "a broken file means defaults");
        std::fs::write(&file, br#"{"auto": true}"#).unwrap();
        assert_eq!(Settings::load_from(&file), Settings { auto: true, ..Default::default() }, "missing fields default");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Reads this machine's real BlueZ devices (read-only; it connects nothing) and picks the phone:
    /// `SC_TEST_PHONE_NAME="your phone's name" cargo test --release -p smartconnect-linux live_bluez -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "needs a Bluetooth adapter and a paired phone"]
    async fn live_bluez_finds_the_paired_phone() {
        let name = std::env::var("SC_TEST_PHONE_NAME").expect("set SC_TEST_PHONE_NAME to the phone's name");
        let adapter = adapter().await.expect("a powered adapter");
        let all = candidates(&adapter).await;
        let list: Vec<Candidate> = all.iter().map(|(c, _)| c.clone()).collect();
        for c in &list {
            println!("device: {:<28} paired={} connected={} a2dp_source={} phone_like={}", c.alias, c.paired, c.connected, c.a2dp_source, c.phone_like);
        }
        match pick_phone(&list, &[name], None) {
            Pick::Found(c) => println!("picked by name: {} ({} chars of address)", c.alias, c.address.len()),
            other => panic!("the phone was not picked by name: {other:?}"),
        }
        // And with nothing to go on (a fresh start): the one device that looks like a phone.
        match pick_phone(&list, &[], None) {
            Pick::Found(c) => println!("picked with no name: {}", c.alias),
            other => panic!("the phone was not picked without a name: {other:?}"),
        }
    }

    #[test]
    fn an_audio_transport_belongs_to_its_device_only() {
        let dev = device_path("hci0", "AA:BB:CC:DD:EE:FF");
        assert_eq!(dev, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF");
        let transports = vec![format!("{dev}/sep16/fd0"), "/org/bluez/hci0/dev_11_22_33_44_55_66/sep1/fd0".to_owned()];
        assert!(has_transport(&transports, &dev));
        assert!(!has_transport(&transports, "/org/bluez/hci0/dev_AA_BB_CC_DD_EE_00"));
        // A device whose path is a prefix of another's is not mistaken for it.
        assert!(!has_transport(&["/org/bluez/hci0/dev_AA_BB_CC_DD_EE_FF1/sep1/fd0".to_owned()], &dev));
        assert!(!has_transport(&[], &dev), "no transport: the audio is not connected");
    }

    #[test]
    fn the_status_reply_says_what_is_wrong_in_words() {
        let s = Settings::default();
        let c = dev("AA", "phone", true, true);
        let up = status_json(&s, Ok(&Candidate { connected: true, ..c.clone() }));
        assert_eq!((up["available"].as_bool(), up["connected"].as_bool(), up["phone"]["name"].as_str()), (Some(true), Some(true), Some("phone")));
        let down = status_json(&s, Ok(&c));
        assert_eq!(down["connected"], false);
        let off = status_json(&Settings { auto: true, ..Default::default() }, Err("Bluetooth is off on this PC"));
        assert_eq!((off["available"].as_bool(), off["auto"].as_bool(), off["message"].as_str()), (Some(false), Some(true), Some("Bluetooth is off on this PC")));
        assert!(off.get("phone").is_none());
    }
}
