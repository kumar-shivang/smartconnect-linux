//! The Phone tab's "Phone audio" group: a switch that plays the phone's media on this PC (over
//! Bluetooth, through the daemon's `audio_*` commands) and one that does it whenever the phone connects.

use std::cell::Cell;

use adw::prelude::*;
use serde_json::Value;

/// What the daemon's `audio_status` / `audio_connect` / `audio_disconnect` reply means for the switches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioView {
    /// The phone's Bluetooth audio can be used (adapter on, phone paired with audio).
    pub available: bool,
    pub connected: bool,
    pub auto: bool,
    /// The line under the switch.
    pub text: String,
}

pub fn view(reply: &Value) -> AudioView {
    let available = reply.get("available").and_then(Value::as_bool).unwrap_or(false);
    let connected = available && reply.get("connected").and_then(Value::as_bool).unwrap_or(false);
    let auto = reply.get("auto").and_then(Value::as_bool).unwrap_or(false);
    let message = reply.get("message").and_then(Value::as_str).unwrap_or_default();
    let text = if !available {
        if message.is_empty() { "Not available: pair the phone with this PC in the system's Bluetooth settings".to_owned() } else { message.to_owned() }
    } else if connected {
        "On: the phone's media plays through this PC".to_owned()
    } else {
        "Off: the phone's media plays on the phone".to_owned()
    };
    AudioView { available, connected, auto, text }
}

pub struct AudioRows {
    pub group: adw::PreferencesGroup,
    pub row: adw::SwitchRow,
    pub auto_row: adw::SwitchRow,
    /// Set while the code (not the user) changes a switch, so the change isn't taken as a click.
    updating: Cell<bool>,
    /// A command is running: the switches wait.
    busy: Cell<bool>,
}

impl AudioRows {
    pub fn build() -> Self {
        let group = adw::PreferencesGroup::builder().title("Phone audio").visible(false).build();
        let row = adw::SwitchRow::builder().title("Play phone audio on this PC").subtitle("Checking…").sensitive(false).build();
        row.add_prefix(&gtk::Image::from_icon_name("audio-speakers-symbolic"));
        let auto_row = adw::SwitchRow::builder()
            .title("Turn on with the phone")
            .subtitle("Plays the phone's audio on this PC whenever the phone connects to Smart Connect")
            .sensitive(false)
            .build();
        group.add(&row);
        group.add(&auto_row);
        Self { group, row, auto_row, updating: Cell::new(false), busy: Cell::new(false) }
    }

    /// The user flipped a switch (and not the code): true.
    pub fn is_user_change(&self) -> bool {
        !self.updating.get()
    }

    pub fn is_busy(&self) -> bool {
        self.busy.get()
    }

    /// A command is running: say so and lock the switches.
    pub fn set_busy(&self, text: &str) {
        self.busy.set(true);
        self.row.set_sensitive(false);
        self.auto_row.set_sensitive(false);
        self.row.set_subtitle(text);
    }

    /// Shows a daemon reply.
    pub fn apply(&self, reply: &Value) {
        let v = view(reply);
        self.busy.set(false);
        self.updating.set(true);
        self.row.set_active(v.connected);
        self.auto_row.set_active(v.auto);
        self.updating.set(false);
        self.row.set_subtitle(&v.text);
        self.row.set_sensitive(v.available);
        self.auto_row.set_sensitive(v.available);
    }

    /// The daemon couldn't be asked.
    pub fn apply_error(&self, why: &str) {
        self.apply(&serde_json::json!({ "available": false, "message": format!("Can't reach the Smart Connect service: {why}") }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_connected_phone_reads_as_on() {
        let v = view(&json!({ "available": true, "connected": true, "auto": false, "message": "x" }));
        assert_eq!((v.available, v.connected, v.auto), (true, true, false));
        assert!(v.text.starts_with("On"));
    }

    #[test]
    fn an_available_but_unconnected_phone_reads_as_off() {
        let v = view(&json!({ "available": true, "connected": false, "auto": true }));
        assert_eq!((v.available, v.connected, v.auto), (true, false, true));
        assert!(v.text.starts_with("Off"));
    }

    #[test]
    fn an_unavailable_phone_shows_the_reason_and_is_never_on() {
        let v = view(&json!({ "available": false, "connected": true, "message": "Bluetooth is off on this PC" }));
        assert_eq!((v.available, v.connected), (false, false), "connected means nothing when it is not available");
        assert_eq!(v.text, "Bluetooth is off on this PC");
        assert!(view(&json!({})).text.contains("pair the phone"), "no reason given: the usual fix");
    }
}
