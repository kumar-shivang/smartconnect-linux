//! Help & shortcuts: the keys of phone windows (mirror and app streaming) and short tips for
//! moving files between the PC and the phone.

use smartconnect_i18n::gettext;
use adw::prelude::*;

/// Keys in a phone window: `(keys pressed together, or a description when empty; what it does)`.
const PHONE_KEYS: [(&[&str], &str, &str); 9] = [
    (&["Esc"], "", mark!("Back")),
    (&["Shift", "Esc"], "", mark!("A real Escape key")),
    (&["Ctrl", "Alt", "B"], "", mark!("Back")),
    (&["Ctrl", "Alt", "H"], "", mark!("Home")),
    (&["Ctrl", "Alt", "R"], "", mark!("Recents; in mobile desktop, switch apps (keep Ctrl+Alt held, press R again to move on)")),
    (&["Ctrl", "Alt", "S"], "", mark!("Super: the app launcher in mobile desktop")),
    (&[], mark!("Mouse back button"), mark!("Back")),
    (&[], mark!("Mouse wheel"), mark!("Scroll")),
    (&[], mark!("Other keys"), mark!("Typed on the phone (Ctrl+C, Ctrl+V, arrows, …)")),
];

/// Key caps for `keys`, joined with "+".
fn keycaps(keys: &[&str]) -> gtk::Widget {
    let row = gtk::Box::builder().spacing(4).valign(gtk::Align::Center).build();
    for (i, key) in keys.iter().enumerate() {
        if i > 0 {
            row.append(&gtk::Label::builder().label("+").css_classes(["dim-label"]).build());
        }
        row.append(&gtk::Label::builder().label(*key).css_classes(["keycap"]).build());
    }
    row.upcast()
}

/// Tips: `(title, text)`.
const TIPS: [(&str, &str); 6] = [
    (mark!("Send files to the phone"), mark!("Drop files on this window or on a phone window, use Files → Choose files…, or in GNOME Files right-click → Scripts → Send to phone.")),
    (mark!("Files from the phone"), mark!("Share them from the phone with Smart Connect's Send files. They are saved to Downloads/SmartConnect.")),
    (mark!("Share Hub"), mark!("The Share Hub tab mirrors the phone's Share hub: Save files from it, or drop files on that tab to put them in the hub.")),
    (mark!("Phone storage"), mark!("Files → Mount shows the phone's storage as a folder you can copy into, rename and delete in.")),
    (mark!("Continue a phone app here"), mark!("Apps → Recent on your phone opens an app you were using on the phone in its own window.")),
    (mark!("Images on the clipboard"), mark!("Copy an image on one side and paste it on the other. Other files don't go through the clipboard: use Send files.")),
];

/// Opens the Help & shortcuts dialog over `parent`.
pub fn open(parent: &impl IsA<gtk::Widget>) {
    let key_group = adw::PreferencesGroup::builder()
        .title(tr!("In a phone window"))
        .description(tr!("The mirror and app windows, while they have keyboard focus. The Super key stays with your desktop."))
        .build();
    for (keys, label, what) in PHONE_KEYS {
        let row = adw::ActionRow::builder().title(gettext(what)).build();
        let suffix: gtk::Widget = if keys.is_empty() {
            gtk::Label::builder().label(gettext(label)).css_classes(["dim-label"]).build().upcast()
        } else {
            keycaps(keys)
        };
        row.add_suffix(&suffix);
        key_group.add(&row);
    }
    let tips = adw::PreferencesGroup::builder().title(tr!("Tips")).build();
    for (title, text) in TIPS {
        tips.add(&adw::ActionRow::builder().title(gettext(title)).subtitle(gettext(text)).subtitle_lines(0).build());
    }
    let page = adw::PreferencesPage::new();
    page.add(&key_group);
    page.add(&tips);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder().title(tr!("Help & shortcuts")).content_width(560).content_height(640).child(&toolbar).build();
    dialog.present(Some(parent));
}
