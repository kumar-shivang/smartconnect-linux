//! Output and gain for the shared Smart Connect playback stream.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Map, Value};

use smartconnect_i18n::gettext;
use crate::daemon::{self, PhoneVolume};

const PHONE_VOLUME_HINT: &str = mark!("Adjusts the volume on your phone");

struct Panel {
    group: adw::PreferencesGroup,
    output: adw::ComboRow,
    volume: gtk::Scale,
    mute: adw::SwitchRow,
    phone_volume: adw::ActionRow,
    phone_connected: Cell<bool>,
    phone_busy: Cell<bool>,
    outputs: RefCell<Vec<String>>,
    pending: RefCell<Map<String, Value>>,
    busy: Cell<bool>,
    transport: Cell<Option<&'static str>>,
    updating: Cell<bool>,
}

pub fn show(app: &gtk::Application) {
    if let Some(window) = app
        .windows()
        .into_iter()
        .find(|w| w.widget_name() == "smartconnect-playback")
    {
        window.present();
        return;
    }
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title(tr!("Smart Connect Playback"))
        .default_width(440)
        .resizable(false)
        .build();
    window.set_widget_name("smartconnect-playback");
    let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
    layout.append(&adw::HeaderBar::new());
    let group = adw::PreferencesGroup::builder()
        .margin_start(18)
        .margin_end(18)
        .margin_top(12)
        .margin_bottom(18)
        .description(tr!("Playback for streamed apps and phone calls"))
        .build();

    let output = adw::ComboRow::builder().title(tr!("Output device")).build();
    output.add_prefix(&gtk::Image::from_icon_name("audio-speakers-symbolic"));
    let volume = gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 100.0, 1.0);
    volume.set_draw_value(true);
    volume.set_value_pos(gtk::PositionType::Right);
    volume.set_format_value_func(|_, value| format!("{value:.0}%"));
    volume.set_hexpand(true);
    volume.set_margin_start(12);
    volume.set_size_request(148, -1);
    volume.update_property(&[gtk::accessible::Property::Label(tr!("PC playback volume"))]);
    let level = adw::ActionRow::builder()
        .title(tr!("PC playback volume"))
        .build();
    level.add_suffix(&volume);
    let mute = adw::SwitchRow::builder().title(tr!("Mute playback")).build();
    group.add(&output);
    group.add(&level);
    group.add(&mute);
    group.set_sensitive(false);
    layout.append(&group);

    let phone = adw::PreferencesGroup::builder()
        .margin_start(18)
        .margin_end(18)
        .margin_bottom(18)
        .build();
    let phone_volume = adw::ActionRow::builder()
        .title(tr!("Phone volume"))
        .subtitle(tr!("Checking the phone connection…"))
        .sensitive(false)
        .build();
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    buttons.add_css_class("linked");
    buttons.set_valign(gtk::Align::Center);
    let quieter = gtk::Button::from_icon_name("list-remove-symbolic");
    let louder = gtk::Button::from_icon_name("list-add-symbolic");
    for (button, label) in [
        (&quieter, tr!("Lower phone volume")),
        (&louder, tr!("Raise phone volume")),
    ] {
        button.set_tooltip_text(Some(label));
        button.update_property(&[gtk::accessible::Property::Label(label)]);
        buttons.append(button);
    }
    phone_volume.add_suffix(&buttons);
    phone.add(&phone_volume);
    layout.append(&phone);
    window.set_content(Some(&layout));

    let panel = Rc::new(Panel {
        group,
        output,
        volume,
        mute,
        phone_volume,
        phone_connected: Cell::new(false),
        phone_busy: Cell::new(false),
        outputs: RefCell::default(),
        pending: RefCell::default(),
        busy: Cell::new(false),
        transport: Cell::new(None),
        updating: Cell::new(false),
    });
    let weak = Rc::downgrade(&panel);
    panel.output.connect_selected_notify(move |row| {
        if let Some(panel) = weak.upgrade() {
            let value = row
                .selected()
                .checked_sub(1)
                .and_then(|i| panel.outputs.borrow().get(i as usize).cloned());
            panel.change("output", Value::from(value));
        }
    });
    let weak = Rc::downgrade(&panel);
    panel.volume.connect_value_changed(move |scale| {
        if let Some(panel) = weak.upgrade() {
            panel.change("volume", Value::from(scale.value().round() as u8));
        }
    });
    let weak = Rc::downgrade(&panel);
    panel.mute.connect_active_notify(move |row| {
        if let Some(panel) = weak.upgrade() {
            panel.change("muted", Value::Bool(row.is_active()));
        }
    });
    for (button, direction) in [(quieter, PhoneVolume::Down), (louder, PhoneVolume::Up)] {
        let weak = Rc::downgrade(&panel);
        button.connect_clicked(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.step_phone_volume(direction);
            }
        });
    }
    panel.send(true);
    let weak = Rc::downgrade(&panel);
    glib::timeout_add_seconds_local(3, move || {
        let Some(panel) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        panel.send(false);
        glib::ControlFlow::Continue
    });
    window.connect_close_request(move |_| {
        let _ = &panel;
        glib::Propagation::Proceed
    });
    window.present();
}

impl Panel {
    fn change(self: &Rc<Self>, key: &str, value: Value) {
        if !self.updating.get() {
            self.pending.borrow_mut().insert(key.into(), value);
            self.send(false);
        }
    }

    fn apply_phone_connection(&self, connected: bool) {
        self.phone_connected.set(connected);
        self.phone_volume
            .set_sensitive(connected && !self.phone_busy.get());
        if !connected {
            self.phone_volume
                .set_subtitle(tr!("Connect your phone to adjust its volume"));
        } else if !self.phone_busy.get() {
            self.phone_volume.set_subtitle(gettext(PHONE_VOLUME_HINT));
        }
    }

    fn step_phone_volume(self: &Rc<Self>, direction: PhoneVolume) {
        if !self.phone_connected.get() || self.phone_busy.replace(true) {
            return;
        }
        self.phone_volume.set_sensitive(false);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let reply = gio::spawn_blocking(move || daemon::step_phone_volume(direction))
                .await
                .unwrap_or_else(|_| Err(tr!("Could not adjust the phone volume").into()));
            let Some(panel) = weak.upgrade() else { return };
            panel.phone_busy.set(false);
            panel.apply_phone_connection(panel.phone_connected.get());
            if let Err(error) = reply {
                panel.phone_volume.set_subtitle(&error);
            }
        });
    }

    fn send(self: &Rc<Self>, load_outputs: bool) {
        if self.busy.replace(true) {
            return;
        }
        let mut request = self.pending.take();
        let change = !request.is_empty();
        if change {
            if let Some(transport) = self.transport.get() {
                request.insert("transport".into(), Value::from(transport));
            }
        }
        request.insert("cmd".into(), Value::from("network_playback"));
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::spawn_blocking(move || {
                let reply = crate::apps::playback_request(&Value::Object(request));
                let outputs = load_outputs
                    .then(|| {
                        crate::apps::playback_request(&serde_json::json!({"cmd":"network_outputs"}))
                            .ok()
                    })
                    .flatten();
                let fallback = if change && reply.is_err() {
                    crate::apps::playback_request(&serde_json::json!({"cmd":"network_playback"}))
                        .ok()
                } else {
                    None
                };
                let connected =
                    daemon::command("status").is_ok_and(|reply| reply.raw["connected"] == true);
                (reply, outputs, fallback, connected)
            })
            .await;
            let Some(panel) = weak.upgrade() else { return };
            panel.busy.set(false);
            match result {
                Ok((Ok(reply), outputs, _, connected)) => {
                    panel.apply_phone_connection(connected);
                    panel.apply(&reply, outputs.as_ref(), None);
                }
                Ok((Err(error), _, Some(reply), connected)) => {
                    panel.apply_phone_connection(connected);
                    panel.apply(&reply, None, Some(&error));
                }
                Ok((Err(error), outputs, None, connected)) => {
                    panel.apply_phone_connection(connected);
                    panel.group.set_sensitive(false);
                    panel.group.set_description(Some(&error));
                    if let Some(outputs) = outputs {
                        panel.set_outputs(&outputs);
                    }
                }
                Err(_) => panel
                    .group
                    .set_description(Some(tr!("Could not read the playback settings"))),
            }
            if !panel.pending.borrow().is_empty() {
                panel.send(false);
            }
        });
    }

    fn set_outputs(&self, outputs: &Value) {
        let model = gtk::StringList::new(&[tr!("System default")]);
        let mut ids = self.outputs.borrow_mut();
        ids.clear();
        for entry in outputs["outputs"].as_array().into_iter().flatten() {
            if let (Some(id), Some(name)) = (entry["id"].as_str(), entry["name"].as_str()) {
                ids.push(id.to_owned());
                model.append(name);
            }
        }
        let updating = self.updating.replace(true);
        self.output.set_model(Some(&model));
        self.updating.set(updating);
    }

    fn apply(&self, reply: &Value, outputs: Option<&Value>, error: Option<&str>) {
        self.updating.set(true);
        if let Some(outputs) = outputs {
            self.set_outputs(outputs);
        }
        let (transport, description) = if reply["transport"] == "bluetooth" {
            ("bluetooth", tr!("Bluetooth media playback"))
        } else {
            ("network", tr!("Wi-Fi or USB playback"))
        };
        self.transport.set(Some(transport));
        let pending = self.pending.borrow();
        if !pending.contains_key("output") {
            let selected = reply["output"]
                .as_str()
                .and_then(|id| self.outputs.borrow().iter().position(|output| output == id));
            self.output
                .set_selected(selected.map_or(0, |i| i as u32 + 1));
        }
        if !pending.contains_key("volume") {
            self.volume
                .set_value(reply["volume"].as_f64().unwrap_or(100.0));
        }
        if !pending.contains_key("muted") {
            self.mute.set_active(reply["muted"] == true);
        }
        self.group.set_sensitive(true);
        self.output
            .set_sensitive(reply["canSwitchOutput"] == true && !self.outputs.borrow().is_empty());
        self.group
            .set_description(Some(error.unwrap_or(description)));
        self.updating.set(false);
    }
}
