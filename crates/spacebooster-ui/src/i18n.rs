//! One translation system for the whole app: the gettext catalogs that Slint bundles for the
//! markup's `@tr(…)`.
//!
//! - Strings built in Rust use [`tr!`], [`trn!`] (with a count) and [`trc!`] (with a context),
//!   looked up in the same `.po` catalogs, with Slint's placeholders (`{}`, `{0}`, `{n}`).
//! - The engine's messages ([`Msg`]: a Fluent-compatible id plus typed arguments) are entries
//!   of those catalogs too: `msgctxt` is the id, `msgid` the English text, and `{name}`
//!   placeholders are filled here with bytes, counts and dates formatted for the language.
//!
//! `tools/extract.py` writes all three kinds into the template; the completeness test below
//! fails if any language lacks one.

use std::{collections::HashMap, fmt::Display, sync::RwLock};

use spacebooster_core::find::msg::{self, Arg, Msg};

use crate::format;

/// Languages the app can show, in the order Settings lists them. English is the source.
pub const LANGUAGES: [(&str, &str); 5] =
    [("en", "English"), ("de", "Deutsch"), ("es", "Español"), ("fr", "Français"), ("nl", "Nederlands")];

/// Separates a context from its msgid in catalog keys, as gettext's compiled catalogs do.
const CONTEXT_SEPARATOR: char = '\u{4}';

#[derive(Debug)]
struct Catalog {
    code: &'static str,
    /// Key (msgid, or context + separator + msgid) → translated forms, singular first.
    entries: HashMap<String, Vec<String>>,
}

/// The language Rust strings are shown in; `None` is English.
static ACTIVE: RwLock<Option<Catalog>> = RwLock::new(None);

/// The language to use: `choice` if it's one of ours, else the system's, else English.
pub fn resolve(choice: Option<&str>) -> &'static str {
    let wanted = choice.filter(|c| !c.is_empty()).map(str::to_owned).or_else(sys_locale::get_locale);
    let wanted = wanted.unwrap_or_default();
    let base = wanted.split(['-', '_', '.', '@']).next().unwrap_or_default().to_ascii_lowercase();
    LANGUAGES.iter().find(|(code, _)| *code == base).map_or("en", |(code, _)| code)
}

/// Switch strings built in Rust (and engine messages) to `code`.
pub fn activate(code: &str) {
    let catalog = spacebooster_ui_markup::CATALOGS
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(c, po)| Catalog { code: c, entries: parse(po, false) });
    if let Ok(mut active) = ACTIVE.write() {
        *active = catalog;
    }
}

/// Switch the markup's `@tr` strings to `code`; needs a window to exist first.
pub fn activate_markup(code: &str) {
    // The source language is selected with the empty string.
    let wanted = if code == "en" { "" } else { code };
    if let Err(e) = slint::select_bundled_translation(wanted) {
        eprintln!("spacebooster: could not switch the window to {code}: {e}");
    }
}

/// The code of the language shown now.
pub fn current() -> &'static str {
    ACTIVE.read().ok().and_then(|a| a.as_ref().map(|c| c.code)).unwrap_or("en")
}

fn lookup(key: &str, form: usize) -> Option<String> {
    let active = ACTIVE.read().ok()?;
    let forms = active.as_ref()?.entries.get(key)?;
    forms.get(form).or_else(|| forms.first()).filter(|s| !s.is_empty()).cloned()
}

/// `msgid` in the shown language.
pub fn text(msgid: &str) -> String {
    lookup(msgid, 0).unwrap_or_else(|| msgid.to_owned())
}

/// `msgid` where English uses one word for things other languages tell apart.
pub fn text_in(context: &str, msgid: &str) -> String {
    lookup(&format!("{context}{CONTEXT_SEPARATOR}{msgid}"), 0).unwrap_or_else(|| msgid.to_owned())
}

/// The singular or plural form for `n`. Every shipped language uses the rule `n != 1`, except
/// French, where 0 and 1 are both singular.
pub fn plural(one: &str, many: &str, n: u64) -> String {
    let singular = if current() == "fr" { n <= 1 } else { n == 1 };
    let form = usize::from(!singular);
    lookup(one, form).unwrap_or_else(|| if singular { one } else { many }.to_owned())
}

/// Fill Slint-style placeholders: `{}` takes the next argument, `{0}`… a given one, `{n}` the
/// count; `{{` and `}}` are literal braces.
pub fn fill(template: &str, args: &[&dyn Display], n: Option<u64>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut next = 0usize;
    let mut chars = template.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' if chars.peek().is_some_and(|(_, d)| *d == '{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek().is_some_and(|(_, d)| *d == '}') => {
                chars.next();
                out.push('}');
            }
            '{' => {
                let Some(close) = template[i..].find('}') else {
                    out.push_str(&template[i..]);
                    return out;
                };
                let key = &template[i + 1..i + close];
                let value = match key {
                    "" => {
                        next += 1;
                        args.get(next - 1).map(ToString::to_string)
                    }
                    "n" => n.map(format::count),
                    k => k.parse::<usize>().ok().and_then(|k| args.get(k)).map(ToString::to_string),
                };
                out.push_str(&value.unwrap_or_default());
                while chars.peek().is_some_and(|(j, _)| *j <= i + close) {
                    chars.next();
                }
            }
            c => out.push(c),
        }
    }
    out
}

/// An engine message in the shown language, its arguments formatted for that language.
pub fn render(m: &Msg) -> String {
    let Some(english) = msg::english(&m.id) else {
        // Not in the engine's table (a newer engine): its id is the most honest thing to show.
        return m.id.clone();
    };
    let template = lookup(&format!("{}{CONTEXT_SEPARATOR}{english}", m.id), 0);
    let template = template.as_deref().unwrap_or(english);
    fill_named(template, |name| m.args.get(name).map(render_arg))
}

/// Fill the engine's `{name}` placeholders; unknown names stay as they are.
fn fill_named(template: &str, value: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        if let Some(v) = value(name) {
            out.push_str(&v);
        } else {
            out.push('{');
            out.push_str(name);
            out.push('}');
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// One engine argument, formatted for the shown language.
pub fn render_arg(arg: &Arg) -> String {
    match arg {
        Arg::Text(s) => s.clone(),
        Arg::Bytes(b) => format::bytes(*b),
        Arg::Count(n) | Arg::Days(n) => format::count(*n),
        Arg::Date(t) => format::date(*t),
        Arg::Path(p) => p.display().to_string(),
    }
}

/// A string from Rust in the shown language: `tr!("Open {}", name)`.
macro_rules! tr {
    ($s:literal) => {
        $crate::i18n::text($s)
    };
    ($s:literal, $($arg:expr),+ $(,)?) => {
        $crate::i18n::fill(&$crate::i18n::text($s), &[$(&$arg as &dyn std::fmt::Display),+], None)
    };
}

/// A string with a count: `trn!("{n} item", "{n} items", n)`, plus `{}` arguments if any.
macro_rules! trn {
    ($one:literal, $many:literal, $n:expr $(, $arg:expr)* $(,)?) => {{
        let n: u64 = $n;
        $crate::i18n::fill(&$crate::i18n::plural($one, $many, n), &[$(&$arg as &dyn std::fmt::Display),*], Some(n))
    }};
}

/// A word English uses for several things: `trc!("month", "May")`.
macro_rules! trc {
    ($ctx:literal, $s:literal) => {
        $crate::i18n::text_in($ctx, $s)
    };
}

pub(crate) use tr;
pub(crate) use trc;
pub(crate) use trn;

/// Parse the parts of the `.po` format the catalogs use: comments, `msgctxt`, `msgid`,
/// `msgid_plural`, `msgstr`, `msgstr[i]` and continued strings. The header (empty msgid) is
/// skipped; untranslated entries are dropped unless `keep_untranslated`.
pub(crate) fn parse(po: &str, keep_untranslated: bool) -> HashMap<String, Vec<String>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Target {
        None,
        Context,
        Id,
        Plural,
        Form(usize),
    }

    #[derive(Default)]
    struct Pending {
        context: Option<String>,
        id: String,
        has_id: bool,
        forms: Vec<String>,
    }

    let mut out = HashMap::new();
    let mut pending = Pending::default();
    let mut target = Target::None;

    let finish = |p: &mut Pending, out: &mut HashMap<String, Vec<String>>| {
        let done = std::mem::take(p);
        if !done.has_id || done.id.is_empty() {
            return;
        }
        if !keep_untranslated && done.forms.iter().all(String::is_empty) {
            return;
        }
        let key = match done.context {
            Some(c) => format!("{c}{CONTEXT_SEPARATOR}{}", done.id),
            None => done.id,
        };
        out.insert(key, done.forms);
    };

    for raw in po.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('"') {
            let s = unquote(line);
            match target {
                Target::Context => pending.context.get_or_insert_with(String::new).push_str(&s),
                Target::Id => pending.id.push_str(&s),
                Target::Form(i) => {
                    if let Some(f) = pending.forms.get_mut(i) {
                        f.push_str(&s);
                    }
                }
                Target::Plural | Target::None => {}
            }
            continue;
        }
        let (keyword, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let value = unquote(value.trim());
        match keyword {
            "msgctxt" => {
                finish(&mut pending, &mut out);
                pending.context = Some(value);
                target = Target::Context;
            }
            "msgid" => {
                // A context belongs to the msgid after it; anything else starts a new entry.
                if pending.has_id {
                    finish(&mut pending, &mut out);
                }
                pending.id = value;
                pending.has_id = true;
                target = Target::Id;
            }
            "msgid_plural" => target = Target::Plural,
            "msgstr" => {
                pending.forms = vec![value];
                target = Target::Form(0);
            }
            k => {
                if let Some(i) =
                    k.strip_prefix("msgstr[").and_then(|r| r.strip_suffix(']')).and_then(|i| i.parse().ok())
                {
                    if pending.forms.len() <= i {
                        pending.forms.resize(i + 1, String::new());
                    }
                    pending.forms[i] = value;
                    target = Target::Form(i);
                }
            }
        }
    }
    finish(&mut pending, &mut out);
    out
}

fn unquote(s: &str) -> String {
    let inner = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Runs `f` with `code` active for Rust strings, then goes back to English. Tests share the
/// process-wide language, so they take this lock.
#[cfg(test)]
pub(crate) fn with_language<T>(code: &str, f: impl FnOnce() -> T) -> T {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    activate(code);
    let out = f();
    activate("en");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PO: &str = r#"
msgid ""
msgstr ""
"Plural-Forms: nplurals=2; plural=(n != 1);\n"

#: a.slint:1
msgid "Open {}"
msgstr "{} öffnen"

msgid "{n} item"
msgid_plural "{n} items"
msgstr[0] "{n} Element"
msgstr[1] "{n} Elemente"

msgid "Untranslated"
msgstr ""

#. Engine message.
msgctxt "trash-bin-on-drive"
msgid "Trash on {drive}"
msgstr "Papierkorb auf {drive}"

msgid "Split "
"across lines"
msgstr "Über "
"Zeilen \"verteilt\""
"#;

    #[test]
    fn parses_contexts_plurals_and_continuations() {
        let m = parse(PO, false);
        assert_eq!(m["Open {}"], ["{} öffnen"]);
        assert_eq!(m["{n} item"], ["{n} Element", "{n} Elemente"]);
        assert_eq!(m["trash-bin-on-drive\u{4}Trash on {drive}"], ["Papierkorb auf {drive}"]);
        assert_eq!(m["Split across lines"], ["Über Zeilen \"verteilt\""]);
        assert!(!m.contains_key("Untranslated"));
        assert!(!m.contains_key(""));
        assert!(parse(PO, true).contains_key("Untranslated"));
    }

    #[test]
    fn fills_placeholders() {
        assert_eq!(fill("{} of {}", &[&1, &"b"], None), "1 of b");
        assert_eq!(fill("{1} {0}", &[&"a", &"b"], None), "b a");
        assert_eq!(fill("{n} items {{x}}", &[], Some(3)), "3 items {x}");
        assert_eq!(fill("unclosed { brace", &[], None), "unclosed { brace");
        assert_eq!(fill_named("{a} and {b}", |n| (n == "a").then(|| "A".into())), "A and {b}");
    }

    #[test]
    fn resolves_languages() {
        assert_eq!(resolve(Some("de_DE.UTF-8")), "de");
        assert_eq!(resolve(Some("fr-CA")), "fr");
        assert_eq!(resolve(Some("nl")), "nl");
        assert_eq!(resolve(Some("pt-BR")), "en");
    }

    #[test]
    fn engine_messages_render_in_each_language() {
        let m = Msg::new("summary-can-free").bytes("bytes", 23_400_000_000);
        assert_eq!(render(&m), "You can safely free 23.4 GB");
        let de = with_language("de", || render(&m));
        assert!(de.contains("23,4 GB"), "{de}");
        assert_ne!(de, "You can safely free 23,4 GB");
        let fr = with_language("fr", || render(&m));
        assert!(fr.contains("23,4 Go"), "{fr}");
        assert_eq!(render(&Msg::new("no-such-id")), "no-such-id");
    }

    #[test]
    fn plural_rules() {
        with_language("fr", || {
            assert_eq!(plural("{n} item", "{n} items", 0), plural("{n} item", "{n} items", 1));
        });
        assert_eq!(fill(&plural("{n} item", "{n} items", 2), &[], Some(2)), "2 items");
    }

    /// Every message of the template — the markup's, the Rust side's and the engine's — is
    /// translated in every language, with the same placeholders.
    #[test]
    fn catalogs_are_complete() {
        let template = parse(spacebooster_ui_markup::TEMPLATE, true);
        assert!(template.len() > 250, "template has only {} messages", template.len());
        let engine = msg::english_catalogue();
        for (id, english) in engine {
            assert!(
                template.contains_key(&format!("{id}{CONTEXT_SEPARATOR}{english}")),
                "the template lacks engine message {id}: run tools/extract.py"
            );
        }
        for (code, po) in spacebooster_ui_markup::CATALOGS {
            let m = parse(po, false);
            let mut missing: Vec<_> = template.keys().filter(|k| !m.contains_key(*k)).collect();
            missing.sort();
            assert!(missing.is_empty(), "{code} lacks {} messages: {missing:?}", missing.len());
            for (key, forms) in &m {
                let Some(wanted) = template.get(key) else { continue };
                assert_eq!(forms.len(), wanted.len(), "{code}: plural forms of {key:?}");
                let id = key.rsplit(CONTEXT_SEPARATOR).next().unwrap_or(key);
                // A plural's forms may each name the count or leave it out ("A PDF", "{n} PDFs").
                let counted = forms.len() > 1;
                let wanted = |s: &str| -> Vec<String> {
                    placeholders(s).into_iter().filter(|p| !(counted && p == "n")).collect()
                };
                for form in forms {
                    assert_eq!(wanted(form), wanted(id), "{code}: placeholders of {key:?} in {form:?}");
                }
            }
        }
    }

    fn placeholders(s: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            out.push(after[..close].to_string());
            rest = &after[close + 1..];
        }
        // Positional `{}` may move; named and numbered ones must all be there.
        out.sort();
        out
    }
}
