//! A reader for the part of the gettext `.po` format the catalogues use: `msgid`, `msgid_plural`,
//! `msgstr`, `msgstr[n]`, comments and texts continued on more lines.

use std::collections::HashMap;

/// `msgid` → its translations (one, or one per plural form). Entries that are untranslated or marked
/// `fuzzy` are left out, so they show in English.
pub fn parse(text: &str) -> HashMap<String, Vec<String>> {
    entries(text)
        .into_iter()
        .filter(|e| !e.id.is_empty() && !e.fuzzy && !e.forms.is_empty() && e.forms.iter().all(|f| !f.is_empty()))
        .map(|e| (e.id, e.forms))
        .collect()
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub plural: Option<String>,
    pub forms: Vec<String>,
    pub fuzzy: bool,
}

/// Every entry in file order, the header (empty `id`) included.
pub fn entries(text: &str) -> Vec<Entry> {
    enum Field {
        Id,
        Plural,
        Form,
    }
    let mut out: Vec<Entry> = Vec::new();
    let mut fuzzy = false;
    let mut field = Field::Id;
    for line in text.lines().map(str::trim) {
        if let Some(flags) = line.strip_prefix("#,") {
            fuzzy = flags.contains("fuzzy");
        } else if line.starts_with('#') || line.is_empty() {
            continue;
        } else if line.starts_with('"') {
            // Continues the text of the line before.
            let Some(e) = out.last_mut() else { continue };
            let s = unquote(line);
            match field {
                Field::Id => e.id += &s,
                Field::Plural => *e.plural.get_or_insert_default() += &s,
                Field::Form => e.forms.last_mut().into_iter().for_each(|f| *f += &s),
            }
        } else if let Some(s) = line.strip_prefix("msgid_plural ") {
            field = Field::Plural;
            out.last_mut().into_iter().for_each(|e| e.plural = Some(unquote(s)));
        } else if let Some(s) = line.strip_prefix("msgid ") {
            field = Field::Id;
            out.push(Entry { id: unquote(s), fuzzy: std::mem::take(&mut fuzzy), ..Default::default() });
        } else if let Some(s) = line.strip_prefix("msgstr").and_then(|s| s.split_once(' ')) {
            field = Field::Form;
            out.last_mut().into_iter().for_each(|e| e.forms.push(unquote(s.1)));
        }
    }
    out
}

fn unquote(s: &str) -> String {
    let inner = s.trim().strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or_default();
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(c) => out.push(c),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entries() {
        let po = "msgid \"\"\nmsgstr \"\"\n\"Language: xx\\n\"\n\n# note\nmsgid \"a \\\"b\\\"\"\nmsgstr \"\"\n\"c\\n\"\n\"d\"\n\n\
                  msgid \"1 file\"\nmsgid_plural \"{n} files\"\nmsgstr[0] \"1 x\"\nmsgstr[1] \"{n} xs\"\n\n\
                  #, fuzzy\nmsgid \"unsure\"\nmsgstr \"?\"\n\nmsgid \"todo\"\nmsgstr \"\"\n";
        let m = parse(po);
        assert_eq!(m.len(), 2);
        assert_eq!(m["a \"b\""], ["c\nd"]);
        assert_eq!(m["1 file"], ["1 x", "{n} xs"]);
        assert_eq!(entries(po)[2].plural.as_deref(), Some("{n} files"));
    }
}
