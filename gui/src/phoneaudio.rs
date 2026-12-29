//! The Phone tab’s Bluetooth and network audio controls.

use smartconnect_i18n::tr_msg;
use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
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
        if message.is_empty() { tr!("Not available: pair the phone with this PC in the system's Bluetooth settings").to_owned() } else { tr_msg(message) }
    } else if connected {
        tr!("On: the phone's media plays through this PC").to_owned()
    } else {
        tr!("Off: the phone's media plays on the phone").to_owned()
    };
    AudioView { available, connected, auto, text }
}

pub struct AudioRows {
    pub group: adw::PreferencesGroup,
    pub auto_row: adw::SwitchRow,
    /// Set while the code (not the user) changes a switch, so the change isn't taken as a click.
    updating: Cell<bool>,
    /// A command is running: the switches wait.
    busy: Cell<bool>,
}

impl AudioRows {
    pub fn build() -> Self {
        let group = adw::PreferencesGroup::builder().title(tr!("Bluetooth audio")).visible(false).build();
        let auto_row = adw::SwitchRow::builder()
            .title(tr!("Turn on with the phone"))
            .subtitle(tr!("Plays the phone's audio on this PC whenever the phone connects to Smart Connect"))
            .sensitive(false)
            .build();
        group.add(&auto_row);
        Self { group, auto_row, updating: Cell::new(false), busy: Cell::new(false) }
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
        self.auto_row.set_sensitive(false);
        self.auto_row.set_subtitle(text);
    }

    /// Shows a daemon reply.
    pub fn apply(&self, reply: &Value) {
        let v = view(reply);
        self.busy.set(false);
        self.updating.set(true);
        self.auto_row.set_active(v.auto);
        self.updating.set(false);
        self.auto_row.set_subtitle(if v.available {
            tr!("Use Bluetooth playback whenever the phone connects")
        } else { &v.text });
        self.auto_row.set_sensitive(v.available);
    }

    /// The daemon couldn't be asked.
    pub fn apply_error(&self, why: &str) {
        self.apply(&serde_json::json!({ "available": false, "message": tr!("Can't reach the Smart Connect service: {why}", why) }));
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MediaRoute {
    Off,
    Network,
    Bluetooth,
}

impl MediaRoute {
    fn command(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Network => "network",
            Self::Bluetooth => "bluetooth",
        }
    }
}

#[derive(Default, Clone, Copy)]
struct NetworkAudioView {
    media: Option<MediaRoute>,
    calls: Option<bool>,
    mic_active: bool,
}

fn network_view(reply: &Value) -> NetworkAudioView {
    let calls = reply["microphoneEnabled"].as_bool();
    NetworkAudioView {
        media: if reply["bluetoothMedia"] == true {
            Some(MediaRoute::Bluetooth)
        } else {
            reply["enabled"].as_bool().map(|enabled| if enabled { MediaRoute::Network } else { MediaRoute::Off })
        },
        calls,
        mic_active: calls == Some(true) && reply["microphoneActive"] == true,
    }
}

pub struct NetworkAudioRows {
    pub group: adw::PreferencesGroup,
    pub playback: adw::ActionRow,
    media: adw::ComboRow,
    calls: adw::SwitchRow,
    view: Cell<NetworkAudioView>,
    updating: Cell<bool>,
    changing: Cell<bool>,
    polling: Cell<bool>,
    revision: Cell<u64>,
}

impl NetworkAudioRows {
    pub fn build() -> Rc<Self> {
        let group = adw::PreferencesGroup::builder().title(tr!("Phone audio")).visible(false).build();
        let media = adw::ComboRow::builder()
            .title(tr!("Phone media"))
            .subtitle(tr!("Choose how the phone sends media to this PC"))
            .model(&gtk::StringList::new(&[tr!("Off"), tr!("Wi-Fi or USB"), "Bluetooth"]))
            .sensitive(false)
            .build();
        media.add_prefix(&gtk::Image::from_icon_name("audio-speakers-symbolic"));
        let calls = adw::SwitchRow::builder()
            .title(tr!("Phone calls"))
            .subtitle(tr!("Use Wi-Fi or USB for call audio and the PC microphone"))
            .sensitive(false)
            .build();
        calls.add_prefix(&gtk::Image::from_icon_name("call-start-symbolic"));
        let playback = adw::ActionRow::builder().title(tr!("Playback settings")).activatable(true).build();
        playback.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        group.add(&media);
        group.add(&calls);
        group.add(&playback);

        let rows = Rc::new(Self {
            group, playback, media, calls, view: Cell::default(), updating: Cell::new(false),
            changing: Cell::new(false), polling: Cell::new(false), revision: Cell::new(0),
        });
        let weak = Rc::downgrade(&rows);
        rows.media.connect_selected_notify(move |row| {
            if let Some(rows) = weak.upgrade() {
                if !rows.updating.get() && !rows.changing.get() {
                    if let Some(route) = [MediaRoute::Off, MediaRoute::Network, MediaRoute::Bluetooth].get(row.selected() as usize) {
                        rows.request("media_connection", route.command());
                    }
                }
            }
        });
        let weak = Rc::downgrade(&rows);
        rows.calls.connect_active_notify(move |row| {
            if let Some(rows) = weak.upgrade() {
                if !rows.updating.get() && !rows.changing.get() {
                    rows.request("network_mic", if row.is_active() { "on" } else { "off" });
                }
            }
        });
        rows
    }

    pub fn set_visible(self: &Rc<Self>, visible: bool) {
        if self.group.is_visible() != visible {
            self.group.set_visible(visible);
            if visible {
                self.refresh();
            }
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.group.is_visible() && !self.changing.get() && !self.polling.get() {
            self.request("media_connection", "status");
        }
    }

    fn request(self: &Rc<Self>, command: &'static str, action: &'static str) {
        let change = action != "status";
        if change {
            self.changing.set(true);
            self.revision.set(self.revision.get().wrapping_add(1));
            self.media.set_sensitive(false);
            self.calls.set_sensitive(false);
        } else {
            self.polling.set(true);
        }
        let revision = self.revision.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let reply = gio::spawn_blocking(move || {
                if command == "media_connection" {
                    crate::apps::media_connection(action)
                } else {
                    crate::apps::network_audio(command, action)?;
                    crate::apps::media_connection("status")
                }
            })
                .await
                .unwrap_or_else(|_| Err(tr!("The audio request failed").into()));
            let Some(rows) = weak.upgrade() else { return };
            if change {
                rows.changing.set(false);
            } else {
                rows.polling.set(false);
                if rows.revision.get() != revision {
                    return;
                }
            }
            match reply {
                Ok(reply) => {
                    rows.view.set(network_view(&reply));
                    let error = if reply["status"] == "error" { reply["message"].as_str() } else { None };
                    rows.apply(&tr_msg(error.unwrap_or_default()));
                }
                Err(error) => {
                    if !change {
                        rows.view.set(NetworkAudioView::default());
                    }
                    rows.apply(&error);
                }
            }
        });
    }

    fn apply(&self, message: &str) {
        let view = self.view.get();
        self.updating.set(true);
        self.media.set_selected(match view.media {
            Some(MediaRoute::Network) => 1, Some(MediaRoute::Bluetooth) => 2, _ => 0,
        });
        self.calls.set_active(view.calls == Some(true));
        self.updating.set(false);
        let call_status = if view.mic_active {
            tr!("PC microphone in use")
        } else if view.calls == Some(true) {
            tr!("Ready when you switch call audio to this PC")
        } else if view.media.is_some() && view.calls.is_none() {
            tr!("Update the Smart Connect stream host to use PC call audio")
        } else {
            tr!("Use Wi-Fi or USB for call audio and the PC microphone")
        };
        self.calls.set_subtitle(call_status);
        self.media.set_sensitive(view.media.is_some());
        self.calls.set_sensitive(view.calls.is_some());
        self.group.set_description(Some(message).filter(|message| !message.is_empty()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn network_audio_switches_follow_separate_host_flags() {
        let calls = network_view(&json!({"ok":true, "enabled":false, "microphoneEnabled":true, "microphoneActive":true}));
        assert_eq!(calls.media, Some(MediaRoute::Off));
        assert_eq!(calls.calls, Some(true));
        assert!(calls.mic_active);

        let media = network_view(&json!({"ok":true, "enabled":true, "microphoneEnabled":false, "microphoneActive":false}));
        assert_eq!(media.media, Some(MediaRoute::Network));
        assert_eq!(media.calls, Some(false));
        assert!(!media.mic_active);

        let old_host = network_view(&json!({"ok":true, "enabled":true}));
        assert_eq!(old_host.media, Some(MediaRoute::Network));
        assert_eq!(old_host.calls, None);
        assert!(!old_host.mic_active);
    }

    #[test]
    fn bluetooth_playback_keeps_the_media_switch_on_without_enabling_calls() {
        let reply = json!({
            "ok": true, "enabled": false, "bluetoothMedia": true,
            "microphoneEnabled": false
        });
        let view = network_view(&reply);
        assert_eq!(view.media, Some(MediaRoute::Bluetooth));
        assert_eq!(view.calls, Some(false));
    }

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
