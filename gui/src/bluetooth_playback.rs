//! Per-stream PulseAudio controls for a paired phone’s PipeWire Bluetooth playback.

use std::process::Command;

use serde_json::{json, Value};

fn pactl(args: &[&str]) -> Result<String, String> {
    let output = Command::new("pactl")
        .args(args)
        .output()
        .map_err(|e| format!("Could not open the Bluetooth audio mixer: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Could not change Bluetooth playback: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn list(kind: &str) -> Result<Value, String> {
    serde_json::from_str(&pactl(&["--format=json", "list", kind])?).map_err(|e| e.to_string())
}

fn paired_stream(input: &Value, address: &str) -> bool {
    let props = &input["properties"];
    props["device.api"] == "bluez5"
        && props["api.bluez5.profile"] == "a2dp-source"
        && props["api.bluez5.address"]
            .as_str()
            .is_some_and(|paired| paired.eq_ignore_ascii_case(address))
}

pub fn outputs() -> Result<Value, String> {
    let sinks = list("sinks")?;
    let outputs: Vec<_> = sinks
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|sink| {
            Some(json!({"id": sink["name"].as_str()?, "name": sink["description"].as_str()?}))
        })
        .collect();
    Ok(json!({"ok":true, "outputs":outputs}))
}

pub fn control(address: &str, request: &Value) -> Result<Value, String> {
    let streams = list("sink-inputs")?;
    let stream = streams
        .as_array()
        .into_iter()
        .flatten()
        .find(|stream| paired_stream(stream, address))
        .ok_or("Bluetooth is connected. Start playback on the phone to use the mixer.")?;
    let index = stream["index"]
        .as_u64()
        .ok_or("Bluetooth playback stream has no ID")?
        .to_string();
    if let Some(output) = request.get("output") {
        let target = match output {
            Value::Null => "@DEFAULT_SINK@",
            Value::String(id) if !id.is_empty() => id,
            _ => return Err("Invalid Bluetooth audio output".into()),
        };
        pactl(&["move-sink-input", &index, target])?;
    }
    if let Some(volume) = request.get("volume") {
        let volume = volume
            .as_u64()
            .filter(|v| *v <= 100)
            .ok_or("Volume must be between 0 and 100")?;
        pactl(&["set-sink-input-volume", &index, &format!("{volume}%")])?;
    }
    if let Some(muted) = request.get("muted") {
        let muted = muted.as_bool().ok_or("Mute must be on or off")?;
        pactl(&["set-sink-input-mute", &index, if muted { "1" } else { "0" }])?;
    }
    let updated;
    let stream = if ["output", "volume", "muted"]
        .iter()
        .any(|k| request.get(k).is_some())
    {
        updated = list("sink-inputs")?;
        updated
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["index"] == stream["index"] && paired_stream(s, address))
            .ok_or("Bluetooth playback ended")?
    } else {
        stream
    };
    let output = list("sinks")?
        .as_array()
        .into_iter()
        .flatten()
        .find(|sink| sink["index"] == stream["sink"])
        .map(|sink| sink["name"].clone());
    let volume = stream["volume"]
        .as_object()
        .into_iter()
        .flat_map(|channels| channels.values())
        .filter_map(|channel| channel["value"].as_u64())
        .max()
        .map_or(100, |v| (100 * v.min(65536) + 32768) / 65536);
    Ok(
        json!({"ok":true, "transport":"bluetooth", "volume":volume, "muted":stream["mute"],
        "output":output, "canSwitchOutput":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_paired_phones_a2dp_playback_stream_matches() {
        let stream = json!({"properties":{
            "device.api":"bluez5", "api.bluez5.profile":"a2dp-source",
            "api.bluez5.address":"AA:BB:CC:DD:EE:FF"
        }});
        assert!(paired_stream(&stream, "aa:bb:cc:dd:ee:ff"));
        assert!(!paired_stream(&stream, "00:11:22:33:44:55"));
        assert!(!paired_stream(
            &json!({"properties":{"api.bluez5.address":"AA:BB:CC:DD:EE:FF"}}),
            "aa:bb:cc:dd:ee:ff"
        ));
    }
}
