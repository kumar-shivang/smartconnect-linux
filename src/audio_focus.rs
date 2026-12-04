//! Pause incoming phone media when a desktop playback stream starts.

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use tracing::{debug, info, warn};

use crate::server::Daemon;

#[derive(Default)]
struct DesktopPlayback(Option<HashSet<u64>>);

impl DesktopPlayback {
    fn update(&mut self, inputs: &[Value]) -> bool {
        let active = inputs
            .iter()
            .filter_map(desktop_input)
            .collect::<HashSet<_>>();
        let started = self
            .0
            .as_ref()
            .is_some_and(|previous| active.difference(previous).next().is_some());
        self.0 = Some(active);
        started
    }
}

fn desktop_input(input: &Value) -> Option<u64> {
    if !audible_input(input) {
        return None;
    }
    let props = &input["properties"];
    let binary = props["application.process.binary"]
        .as_str()
        .unwrap_or_default();
    // Incoming Bluetooth, system/loopback streams and Smart Connect's own audio are not PC apps.
    if props["device.api"] == "bluez5"
        || props["media.role"] == "event"
        || props["media.role"] == "notification"
        || binary.starts_with("smartconnect-")
        || binary == "smartconnectd"
        || (binary.is_empty() && props["application.name"].as_str().is_none())
    {
        return None;
    }
    input["index"].as_u64()
}

pub(crate) fn audible_input(input: &Value) -> bool {
    input["corked"] == false
        && input["mute"] == false
        && input["sink"]
            .as_u64()
            .is_some_and(|id| id < u64::from(u32::MAX))
        && input["volume"].as_object().is_none_or(|channels| {
            channels
                .values()
                .any(|channel| channel["value"].as_u64().is_some_and(|level| level > 0))
        })
}

fn network_media_playing(status: &Value) -> bool {
    status["ok"] == true
        && status["enabled"] == true
        && status["status"] == "playing"
        && status["callActive"] == false
        && status["microphoneActive"] != true
}

fn pause_keys() -> [Value; 2] {
    // Android KEYCODE_MEDIA_PAUSE, routed to the global media session by Smart Connect.
    [true, false].map(|down| {
        json!({
            "cmd":3, "messageId":0, "instanceId":0,
            "data":{"displayId":0,"key":127,"flags":0x10000,"down":down,"metaState":0}
        })
    })
}

async fn network_status() -> Result<Value> {
    let mut socket = BufReader::new(UnixStream::connect(crate::helpers::host_socket_path()).await?);
    socket
        .write_all(b"{\"cmd\":\"network_audio\",\"action\":\"status\"}\n")
        .await?;
    let mut reply = String::new();
    socket.read_line(&mut reply).await?;
    Ok(serde_json::from_str(&reply)?)
}

async fn pause_phone(daemon: &Daemon, inputs: &[Value]) -> Result<()> {
    if daemon.is_connected()
        && timeout(Duration::from_millis(500), network_status())
            .await
            .is_ok_and(|status| status.is_ok_and(|status| network_media_playing(&status)))
    {
        for key in pause_keys() {
            daemon
                .to_phone
                .send((16, key))
                .context("phone control session closed")?;
        }
        info!("audio focus: sent pause to phone over Smart Connect");
    } else if timeout(
        Duration::from_secs(2),
        crate::phone_audio::pause_bluetooth(daemon, inputs),
    )
    .await??
    {
        info!("audio focus: sent pause to phone over Bluetooth");
    }
    Ok(())
}

async fn playback_inputs() -> Result<Vec<Value>> {
    let output = timeout(
        Duration::from_secs(2),
        Command::new("pactl")
            .args(["--format=json", "list", "sink-inputs"])
            .kill_on_drop(true)
            .output(),
    )
    .await??;
    ensure!(
        output.status.success(),
        "pactl could not list playback streams"
    );
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn watch(daemon: &Daemon) -> Result<()> {
    let mut events = Command::new("pactl")
        .arg("subscribe")
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("starting pactl subscribe")?;
    let mut lines = BufReader::new(events.stdout.take().context("missing pactl output")?).lines();
    let mut playback = DesktopPlayback::default();
    playback.update(&playback_inputs().await?);
    while let Some(event) = lines.next_line().await? {
        if !event.contains(" on sink-input #") {
            continue;
        }
        let inputs = playback_inputs().await?;
        if playback.update(&inputs) {
            if let Err(error) = pause_phone(daemon, &inputs).await {
                debug!("audio focus: {error:#}");
            }
        }
    }
    Ok(())
}

/// Monitor desktop playback only while automatic pause is enabled.
pub async fn run(daemon: Arc<Daemon>) {
    if std::env::var("SMARTCONNECT_PAUSE_PHONE_ON_PC_AUDIO").as_deref() == Ok("0") {
        return;
    }
    let mut first_failure = true;
    loop {
        if let Err(error) = watch(&daemon).await {
            if first_failure {
                warn!("audio focus: playback monitor unavailable: {error:#}");
                first_failure = false;
            }
        }
        sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn stream(index: u32, binary: &str) -> Value {
        json!({"index":index,"sink":1,"corked":false,"mute":false,
            "properties":{"application.process.binary":binary}})
    }

    #[test]
    fn only_new_or_resumed_desktop_playback_triggers() {
        let mut playback = DesktopPlayback::default();
        let chrome = stream(1, "chrome");
        let mut player = stream(2, "mpv");
        player["corked"] = json!(true);
        assert!(!playback.update(&[chrome.clone(), player.clone()]));
        assert!(!playback.update(&[chrome.clone(), player.clone()]));
        player["corked"] = json!(false);
        assert!(playback.update(&[chrome.clone(), player.clone()]));
        assert!(!playback.update(&[chrome.clone(), player]));
        assert!(playback.update(&[chrome, stream(3, "paplay")]));
    }

    #[test]
    fn phone_streams_notifications_and_muted_playback_cannot_trigger() {
        let mut muted = stream(2, "mpv");
        muted["mute"] = json!(true);
        let event = json!({"index":3,"sink":1,"corked":false,"mute":false,
            "properties":{"application.process.binary":"canberra","media.role":"event"}});
        let bluetooth = json!({"index":4,"sink":1,"corked":false,"mute":false,
            "properties":{"application.process.binary":"pipewire","device.api":"bluez5",
                "api.bluez5.profile":"a2dp-source","api.bluez5.address":"AA:BB:CC:DD:EE:FF"}});
        let mut playback = DesktopPlayback::default();
        playback.update(&[]);
        assert!(!playback.update(&[stream(1, "smartconnect-mirror"), muted, event, bluetooth]));
    }

    #[test]
    fn network_pause_requires_media_playback_outside_a_call() {
        let playing = json!({"ok":true,"enabled":true,"status":"playing","callActive":false});
        assert!(network_media_playing(&playing));
        for (key, value) in [
            ("status", json!("waiting-for-audio")),
            ("enabled", json!(false)),
            ("callActive", json!(true)),
            ("microphoneActive", json!(true)),
        ] {
            let mut status = playing.clone();
            status[key] = value;
            assert!(!network_media_playing(&status));
        }
    }

    #[test]
    fn wifi_pause_is_a_press_and_release_of_the_dedicated_android_key() {
        assert_eq!(
            pause_keys(),
            [true, false].map(|down| json!({
                "cmd":3, "messageId":0, "instanceId":0,
                "data":{"displayId":0,"key":127,"flags":65536,"down":down,"metaState":0}
            }))
        );
    }
}
