//! Keeps the catalogues in step with the sources: every `tr!`, `trn!` and `mark!` text, every
//! `SmartConnect.tr` text of the Noctalia plugin and every runtime message has a translation, nothing
//! is left over, placeholders match, and the plugin's JSON files are up to date.
//!
//! `UPDATE_I18N=1 cargo test -p smartconnect-i18n --test catalog` adds missing entries to the `.po`
//! files (untranslated), drops unused ones and writes the plugin's JSON files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use smartconnect_i18n::MESSAGES;
use smartconnect_i18n::po::{self, Entry};

/// Catalogue → Noctalia's code for that language.
const CATALOGS: [(&str, &str); 1] = [("pt_BR", "pt")];
const RUST_DIRS: [&str; 9] = ["src", "gui/src", "mirror/src", "display/src", "webcam/src", "files/src", "crosscontrol/src", "fex/src", "rtc/src"];
const PLUGIN: &str = "noctalia-plugin/smart-connect";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().to_owned()
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            files(&p, ext, out);
        } else if p.extension().is_some_and(|e| e == ext) {
            out.push(p);
        }
    }
}

fn sources(dirs: &[&str], ext: &str) -> Vec<(String, String)> {
    let mut list = Vec::new();
    dirs.iter().for_each(|d| files(&root().join(d), ext, &mut list));
    list.into_iter().map(|p| (p.strip_prefix(root()).unwrap().display().to_string(), fs::read_to_string(&p).unwrap())).collect()
}

/// The string literal `text` starts with (after whitespace), and what follows it.
fn literal(text: &str) -> Option<(String, &str)> {
    let body = text.trim_start().strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = body.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => return Some((out, &body[i + 1..])),
            '\\' => match chars.next()?.1 {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                '\n' => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                c => out.push(c),
            },
            c => out.push(c),
        }
    }
    None
}

/// The literals after each `call` (`tr!(`), `count` of them, with the file they are in.
fn calls(sources: &[(String, String)], call: &str, count: usize) -> Vec<(Vec<String>, String)> {
    let mut out = Vec::new();
    for (file, text) in sources {
        for (at, _) in text.match_indices(call) {
            if text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let mut rest = &text[at + call.len()..];
            let mut found = Vec::new();
            while found.len() < count {
                let Some((s, after)) = literal(rest) else { break };
                found.push(s);
                rest = after.trim_start().strip_prefix(',').unwrap_or("");
            }
            if found.len() == count {
                out.push((found, file.clone()));
            }
        }
    }
    out
}

struct Wanted {
    /// Text → its plural (for `trn!`) and the files that use it.
    texts: BTreeMap<String, (Option<String>, BTreeSet<String>)>,
    plugin: BTreeSet<String>,
}

fn wanted() -> Wanted {
    let rust = sources(&RUST_DIRS, "rs");
    let qml = sources(&[PLUGIN], "qml");
    let mut texts: BTreeMap<String, (Option<String>, BTreeSet<String>)> = BTreeMap::new();
    let mut plugin = BTreeSet::new();
    for call in ["tr!(", "mark!("] {
        for (mut s, file) in calls(&rust, call, 1) {
            texts.entry(s.remove(0)).or_default().1.insert(file);
        }
    }
    for (mut s, file) in calls(&rust, "trn!(", 2) {
        let e = texts.entry(s.remove(0)).or_default();
        e.0 = Some(s.remove(0));
        e.1.insert(file);
    }
    for (mut s, file) in calls(&qml, "tr(", 1) {
        plugin.insert(s[0].clone());
        texts.entry(s.remove(0)).or_default().1.insert(file);
    }
    for m in MESSAGES {
        texts.entry((*m).to_owned()).or_default().1.insert("i18n/src/messages.rs".to_owned());
    }
    Wanted { texts, plugin }
}

fn placeholders(s: &str) -> BTreeSet<&str> {
    s.split('{').skip(1).filter_map(|p| p.split_once('}').map(|(name, _)| name)).collect()
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).unwrap()
}

fn po_path(locale: &str) -> PathBuf {
    root().join(format!("i18n/po/{locale}.po"))
}

fn po_text(header: &str, wanted: &Wanted, have: &BTreeMap<String, Entry>) -> String {
    let mut out = header.trim_end().to_owned() + "\n";
    // In the order of the files that use them, so related texts sit together.
    let mut order: Vec<_> = wanted.texts.iter().collect();
    order.sort_by_key(|(id, (_, files))| (files.first().cloned(), (*id).clone()));
    for (id, (plural, files)) in order {
        let e = have.get(id);
        let form = |i: usize| quote(e.and_then(|e| e.forms.get(i)).map_or("", String::as_str));
        out += &format!("\n#: {}\n", files.iter().cloned().collect::<Vec<_>>().join(" "));
        if e.is_some_and(|e| e.fuzzy) {
            out += "#, fuzzy\n";
        }
        out += &format!("msgid {}\n", quote(id));
        match plural {
            Some(p) => out += &format!("msgid_plural {}\nmsgstr[0] {}\nmsgstr[1] {}\n", quote(p), form(0), form(1)),
            None => out += &format!("msgstr {}\n", form(0)),
        }
    }
    out
}

/// The plugin's file: its own texts, then the runtime messages in [`MESSAGES`] order (it matters).
fn plugin_json(wanted: &Wanted, have: &BTreeMap<String, Entry>) -> String {
    let group = |ids: Vec<&str>| {
        let lines: Vec<String> =
            ids.into_iter().filter_map(|id| Some(format!("    {}: {}", quote(id), quote(have.get(id)?.forms.first()?)))).collect();
        lines.join(",\n")
    };
    let ui = group(wanted.plugin.iter().map(String::as_str).collect());
    format!("{{\n  \"ui\": {{\n{ui}\n  }},\n  \"messages\": {{\n{}\n  }}\n}}\n", group(MESSAGES.to_vec()))
}

#[test]
fn catalogues_match_the_sources() {
    let wanted = wanted();
    let mut problems = Vec::new();
    for (locale, noctalia) in CATALOGS {
        let path = po_path(locale);
        let mut text = fs::read_to_string(&path).unwrap();
        let json_path = root().join(format!("{PLUGIN}/i18n/{noctalia}.json"));
        let read = |text: &str| -> BTreeMap<String, Entry> { po::entries(text).into_iter().map(|e| (e.id.clone(), e)).collect() };
        if std::env::var_os("UPDATE_I18N").is_some() {
            let header = text.split("\n\n").next().unwrap().to_owned();
            text = po_text(&header, &wanted, &read(&text));
            fs::write(&path, &text).unwrap();
            fs::write(&json_path, plugin_json(&wanted, &read(&text))).unwrap();
        }
        let have = read(&text);
        for (id, (plural, files)) in &wanted.texts {
            let Some(e) = have.get(id) else {
                problems.push(format!("{locale}: missing {id:?} ({files:?})"));
                continue;
            };
            let forms = if plural.is_some() { 2 } else { 1 };
            if e.fuzzy || e.forms.len() != forms || e.forms.iter().any(String::is_empty) {
                problems.push(format!("{locale}: untranslated {id:?} ({files:?})"));
                continue;
            }
            if e.plural != *plural {
                problems.push(format!("{locale}: plural of {id:?} differs from the source"));
            }
            for (i, f) in e.forms.iter().enumerate() {
                let source = plural.as_deref().filter(|_| i > 0).unwrap_or(id);
                if placeholders(f) != placeholders(source) {
                    problems.push(format!("{locale}: placeholders differ in {f:?}"));
                }
            }
        }
        let unused = have.keys().filter(|id| !id.is_empty() && !wanted.texts.contains_key(*id));
        problems.extend(unused.map(|id| format!("{locale}: unused {id:?}")));
        if fs::read_to_string(&json_path).unwrap_or_default() != plugin_json(&wanted, &have) {
            problems.push(format!("{} is out of date", json_path.display()));
        }
    }
    assert!(problems.is_empty(), "{}\n(UPDATE_I18N=1 updates the files; then translate the empty entries)", problems.join("\n"));
}

/// Desktop entries carry their own translations: every text a menu, file manager or settings page
/// shows needs a line per catalogue. The app's name stays as it is.
#[test]
fn desktop_entries_are_translated() {
    let mut entries = sources(&["packaging"], "desktop");
    assert!(entries.len() >= 4, "no desktop entries found");
    // The ones programs write: the GTK app's autostart entry and the AppImage's.
    entries.extend(sources(&["gui/src"], "rs"));
    entries.extend(sources(&["packaging"], "sh"));
    let mut problems = Vec::new();
    for (file, text) in &entries {
        let text: String = text.lines().map(|l| format!("\n{}", l.trim_start())).collect();
        // Each group (the entry, an action) has its own keys.
        for group in text.split("\n[Desktop ").skip(1) {
            for line in group.lines() {
                let Some((key, value)) = line.split_once('=') else { continue };
                if !["Name", "GenericName", "Comment", "Keywords"].contains(&key) || value == "Smart Connect" {
                    continue;
                }
                for (locale, _) in CATALOGS {
                    let translated = format!("{key}[{locale}]=");
                    if !group.lines().any(|l| l.strip_prefix(&translated).is_some_and(|v| !v.is_empty())) {
                        problems.push(format!("{file}: no {translated} for {value:?}"));
                    }
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// A reworded message would silently stop being translated: each fixed part has to be in a literal.
#[test]
fn runtime_messages_still_exist() {
    let mut all = sources(&RUST_DIRS, "rs");
    all.extend(sources(&[PLUGIN], "qml"));
    let mut text = String::new();
    for (_, source) in &all {
        for (at, _) in source.match_indices('"') {
            if let Some((s, _)) = literal(&source[at..]) {
                text += &s;
                text.push('\n');
            }
        }
    }
    let gone: Vec<_> = MESSAGES
        .iter()
        .filter(|m| m.split('{').flat_map(|p| p.split_once('}').map_or(p, |(_, l)| l).split(": ")).any(|part| part.trim().len() > 3 && !text.contains(part.trim())))
        .collect();
    assert!(gone.is_empty(), "no longer in the sources: {gone:#?}");
}
