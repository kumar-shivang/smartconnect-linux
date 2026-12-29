//! Translations for the text people see: the GTK app, desktop notifications and window titles.
//!
//! The English text in the source is the key, so a missing translation shows English. Catalogues are
//! gettext `.po` files in `po/`, compiled into each binary: nothing to install, and they work from any
//! prefix, the AppImage and Nix alike.
//!
//! A program that calls [`init`] follows the user's locale; without it everything stays English (unit
//! tests and command-line tools rely on that). Logs, `--help` and the control socket are always
//! English, because other programs parse them. Text that arrives from there is translated where it is
//! shown, with [`tr_msg`].

use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;

mod messages;
pub mod po;

pub use messages::MESSAGES;

/// Index into a plural entry's forms for a count.
type PluralRule = fn(usize) -> usize;

/// Every catalogue: locale, `.po` text, plural rule (the one its `Plural-Forms` header states).
const CATALOGS: &[(&str, &str, PluralRule)] = &[("pt_BR", include_str!("../po/pt_BR.po"), |n| usize::from(n != 1))];

struct Catalog {
    entries: HashMap<String, Vec<String>>,
    plural: PluralRule,
}

static CATALOG: OnceLock<Option<Catalog>> = OnceLock::new();

/// Loads the catalogue for the user's locale. Call it once, first thing in `main`.
pub fn init() {
    let var = |k: &str| std::env::var(k).unwrap_or_default();
    let wanted = preferred(&var("LANGUAGE"), &var("LC_ALL"), &var("LC_MESSAGES"), &var("LANG"));
    CATALOG.get_or_init(|| pick(&wanted).map(|(_, text, plural)| Catalog { entries: po::parse(text), plural: *plural }));
}

/// The locales to try, best first, by gettext's rules: `LC_ALL`, `LC_MESSAGES` or `LANG` (first one
/// set) names the locale, and `LANGUAGE` overrides it with a list unless that locale is `C`.
fn preferred(language: &str, lc_all: &str, lc_messages: &str, lang: &str) -> Vec<String> {
    let base = |l: &str| l.split(['.', '@']).next().unwrap_or_default().replace('-', "_");
    let locale = base([lc_all, lc_messages, lang].into_iter().find(|v| !v.is_empty()).unwrap_or_default());
    if matches!(locale.as_str(), "" | "C" | "POSIX") {
        return Vec::new();
    }
    let mut list: Vec<String> = language.split(':').map(base).filter(|l| !l.is_empty()).collect();
    if list.is_empty() {
        list.push(locale);
    }
    list
}

/// The first catalogue that serves one of `wanted`: the exact locale, else the same language (a
/// `pt_PT` user gets `pt_BR` rather than English). English in the list ends the search.
fn pick(wanted: &[String]) -> Option<&'static (&'static str, &'static str, PluralRule)> {
    let language = |l: &str| l.split('_').next().unwrap_or_default().to_owned();
    for w in wanted {
        if matches!(language(w).as_str(), "en" | "C" | "POSIX") {
            return None;
        }
        let found = CATALOGS.iter().find(|c| c.0 == w).or_else(|| CATALOGS.iter().find(|c| language(c.0) == language(w)));
        if found.is_some() {
            return found;
        }
    }
    None
}

fn catalog() -> Option<&'static Catalog> {
    CATALOG.get()?.as_ref()
}

/// Translates a text marked elsewhere with [`mark!`]. For literals use [`tr!`].
pub fn gettext(msgid: &'static str) -> &'static str {
    catalog().and_then(|c| c.entries.get(msgid)).map_or(msgid, |forms| forms[0].as_str())
}

/// The form of a counted text for `n` (behind [`trn!`]).
pub fn ngettext(one: &'static str, many: &'static str, n: usize) -> &'static str {
    match catalog().and_then(|c| c.entries.get(one).map(|forms| (c, forms))) {
        Some((c, forms)) => forms[(c.plural)(n).min(forms.len() - 1)].as_str(),
        None if n == 1 => one,
        None => many,
    }
}

/// Fills `{name}` placeholders. Values are inserted as they are, braces included.
pub fn fill(template: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        rest = &rest[open..];
        let Some(close) = rest.find('}') else { break };
        match args.iter().find(|(name, _)| *name == &rest[1..close]) {
            Some((_, value)) => out.push_str(&value.to_string()),
            None => out.push_str(&rest[..=close]),
        }
        rest = &rest[close + 1..];
    }
    out + rest
}

/// Translates a text another program produced: a control-socket reply, a helper's log line. It is
/// matched against [`MESSAGES`]; what isn't listed comes back unchanged.
pub fn tr_msg(text: &str) -> String {
    catalog().and_then(|c| translate_message(&c.entries, text, 0)).unwrap_or_else(|| text.to_owned())
}

fn translate_message(entries: &HashMap<String, Vec<String>>, text: &str, depth: usize) -> Option<String> {
    if let Some(forms) = entries.get(text) {
        return Some(forms[0].clone());
    }
    if depth > 4 {
        return None;
    }
    let nested = |s: &str| translate_message(entries, s, depth + 1).unwrap_or_else(|| s.to_owned());
    for template in MESSAGES.iter().filter(|m| m.contains('{')) {
        let (Some(values), Some(forms)) = (match_template(template, text), entries.get(*template)) else { continue };
        let values: Vec<(&str, String)> = values.into_iter().map(|(k, v)| (k, nested(v))).collect();
        let args: Vec<(&str, &dyn Display)> = values.iter().map(|(k, v)| (*k, v as &dyn Display)).collect();
        return Some(fill(&forms[0], &args));
    }
    // An error chain, "context: cause": translate whichever parts are known.
    let (left, right) = text.split_once(": ")?;
    let (l, r) = (translate_message(entries, left, depth + 1), translate_message(entries, right, depth + 1));
    (l.is_some() || r.is_some()).then(|| format!("{}: {}", l.as_deref().unwrap_or(left), r.as_deref().unwrap_or(right)))
}

/// The placeholder values if `text` is `template` filled in; each value is non-empty.
fn match_template<'a>(template: &'static str, text: &'a str) -> Option<Vec<(&'static str, &'a str)>> {
    let (first, mut template) = template.split_once('{')?;
    let mut rest = text.strip_prefix(first)?;
    let mut values = Vec::new();
    loop {
        let (name, after) = template.split_once('}')?;
        let (literal, next) = after.split_once('{').map_or((after, None), |(l, n)| (l, Some(n)));
        let end = match next {
            // The last literal has to end the text.
            None => rest.strip_suffix(literal)?.len(),
            Some(_) => rest.find(literal)?,
        };
        if end == 0 {
            return None;
        }
        values.push((name, &rest[..end]));
        rest = &rest[end + literal.len()..];
        match next {
            Some(n) => template = n,
            None => return Some(values),
        }
    }
}

/// Translates a literal: `tr!("Connect")` is a `&'static str`; with values, as in
/// `tr!("Could not start {bin}: {e}", bin = bin.display(), e)`, it is a `String`.
#[macro_export]
macro_rules! tr {
    ($s:literal) => { $crate::gettext($s) };
    ($s:literal, $($k:ident $(= $v:expr)?),+ $(,)?) => {
        $crate::fill($crate::gettext($s), &[$((stringify!($k), $crate::__arg!($k $(= $v)?))),+])
    };
}

/// Translates a counted text; `{n}` is the count: `trn!("1 file", "{n} files", count)`.
#[macro_export]
macro_rules! trn {
    ($one:literal, $many:literal, $n:expr $(, $k:ident $(= $v:expr)?)* $(,)?) => {{
        let n: usize = $n;
        $crate::fill($crate::ngettext($one, $many, n), &[("n", &n as &dyn ::std::fmt::Display) $(, (stringify!($k), $crate::__arg!($k $(= $v)?)))*])
    }};
}

/// Marks a literal for translation where a function call isn't possible (a `const` table); show it
/// with [`gettext`].
#[macro_export]
macro_rules! mark {
    ($s:literal) => { $s };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __arg {
    ($k:ident) => { &$k as &dyn ::std::fmt::Display };
    ($k:ident = $v:expr) => { &$v as &dyn ::std::fmt::Display };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locales(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn locale_follows_gettext_rules() {
        assert_eq!(preferred("", "", "", "pt_BR.UTF-8"), ["pt_BR"]);
        assert_eq!(preferred("", "", "de_DE.UTF-8", "pt_BR.UTF-8"), ["de_DE"]);
        assert_eq!(preferred("", "en_US.UTF-8", "", "pt_BR.UTF-8"), ["en_US"]);
        assert_eq!(preferred("fr:pt-BR", "", "", "en_US.UTF-8"), ["fr", "pt_BR"]);
        assert!(preferred("pt_BR", "C.UTF-8", "", "pt_BR.UTF-8").is_empty());
        assert!(preferred("", "", "", "").is_empty());
    }

    #[test]
    fn catalogue_choice() {
        let name = |v: &[&str]| pick(&locales(v)).map(|c| c.0);
        assert_eq!(name(&["pt_BR"]), Some("pt_BR"));
        assert_eq!(name(&["pt_PT"]), Some("pt_BR"));
        assert_eq!(name(&["xx", "pt"]), Some("pt_BR"));
        assert_eq!(name(&["en_US", "pt_BR"]), None);
        assert_eq!(name(&["xx_YY"]), None);
    }

    #[test]
    fn without_init_text_stays_english() {
        let e = "boom";
        assert_eq!(tr!("Connect"), "Connect");
        assert_eq!(tr!("{a} and {e}", a = 1 + 1, e), "2 and boom");
        assert_eq!(trn!("1 file", "{n} files", 1), "1 file");
        assert_eq!(trn!("1 file in {d}", "{n} files in {d}", 3, d = "x"), "3 files in x");
        assert_eq!(tr_msg("phone not connected"), "phone not connected");
    }

    /// The singular forms say "1", so zero has to take the plural.
    #[test]
    fn plural_forms() {
        assert_eq!([0, 1, 2].map(CATALOGS[0].2), [1, 0, 1]);
    }

    #[test]
    fn values_are_not_expanded_again() {
        assert_eq!(fill("{a}{b} {c} {", &[("a", &"{b}"), ("b", &2)]), "{b}2 {c} {");
    }

    #[test]
    fn templates_match_whole_texts() {
        assert_eq!(match_template("saving to {path}", "saving to /tmp/x"), Some(vec![("path", "/tmp/x")]));
        assert_eq!(match_template("{a} saved to {b}", "a.txt saved to /d"), Some(vec![("a", "a.txt"), ("b", "/d")]));
        assert_eq!(match_template("added {n} file(s)", "added 3 file(s)"), Some(vec![("n", "3")]));
        assert_eq!(match_template("added {n} file(s)", "added 3 file(s) more"), None);
        assert_eq!(match_template("saving to {path}", "saving to "), None);
    }

    #[test]
    fn messages_translate_with_nested_causes() {
        let entries = po::parse(CATALOGS[0].1);
        let t = |s| translate_message(&entries, s, 0);
        assert_eq!(t("phone not connected").as_deref(), Some("celular não conectado"));
        assert_eq!(t("saving to /tmp/x").as_deref(), Some("salvando em /tmp/x"));
        assert_eq!(
            t("Could not connect the phone's audio: Bluetooth is off on this PC").as_deref(),
            Some("Não foi possível conectar o áudio do celular: O Bluetooth está desligado neste PC")
        );
        assert_eq!(t("LOOKUP: phone not connected").as_deref(), Some("LOOKUP: celular não conectado"));
        assert_eq!(t("something nobody listed"), None);
    }
}
