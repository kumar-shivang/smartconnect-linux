//! Help & shortcuts: the keys of phone windows (mirror and app streaming) and short tips for
//! moving files between the PC and the phone.

use adw::prelude::*;

/// Keys in a phone window: `(keys pressed together, or a description when empty; what it does)`.
const PHONE_KEYS: [(&[&str], &str, &str); 9] = [
    (&["Esc"], "", "Back"),
    (&["Shift", "Esc"], "", "A real Escape key"),
    (&["Ctrl", "Alt", "B"], "", "Back"),
    (&["Ctrl", "Alt", "H"], "", "Home"),
    (&["Ctrl", "Alt", "R"], "", "Recents; in mobile desktop, switch apps (keep Ctrl+Alt held, press R again to move on)"),
    (&["Ctrl", "Alt", "S"], "", "Super: the app launcher in mobile desktop"),
    (&[], "Mouse back button", "Back"),
    (&[], "Mouse wheel", "Scroll"),
    (&[], "Other keys", "Typed on the phone (Ctrl+C, Ctrl+V, arrows, …)"),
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
    ("Send files to the phone", "Drop files on this window or on a phone window, use Files → Choose files…, or in GNOME Files right-click → Scripts → Send to phone."),
    ("Files from the phone", "Share them from the phone with Smart Connect's Send files. They are saved to Downloads/SmartConnect."),
    ("Share Hub", "The Share Hub tab mirrors the phone's Share hub: Save files from it, or drop files on that tab to put them in the hub."),
    ("Phone storage", "Files → Mount shows the phone's storage as a folder you can copy into, rename and delete in."),
    ("Continue a phone app here", "Apps → Recent on your phone opens an app you were using on the phone in its own window."),
    ("Images on the clipboard", "Copy an image on one side and paste it on the other. Other files don't go through the clipboard: use Send files."),
];

/// Opens the Help & shortcuts dialog over `parent`.
pub fn open(parent: &impl IsA<gtk::Widget>) {
    let key_group = adw::PreferencesGroup::builder()
        .title("In a phone window")
        .description("The mirror and app windows, while they have keyboard focus. The Super key stays with your desktop.")
        .build();
    for (keys, label, what) in PHONE_KEYS {
        let row = adw::ActionRow::builder().title(what).build();
        let suffix: gtk::Widget = if keys.is_empty() {
            gtk::Label::builder().label(label).css_classes(["dim-label"]).build().upcast()
        } else {
            keycaps(keys)
        };
        row.add_suffix(&suffix);
        key_group.add(&row);
    }
    let tips = adw::PreferencesGroup::builder().title("Tips").build();
    for (title, text) in TIPS {
        tips.add(&adw::ActionRow::builder().title(title).subtitle(text).subtitle_lines(0).build());
    }
    let page = adw::PreferencesPage::new();
    page.add(&key_group);
    page.add(&tips);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder().title("Help & shortcuts").content_width(560).content_height(640).child(&toolbar).build();
    dialog.present(Some(parent));
}
