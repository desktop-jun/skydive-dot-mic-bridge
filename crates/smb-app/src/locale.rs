//! Windows display language and offline translations for the presentation layer.
//! The control engine, stored configuration and IPC keys stay locale-independent.

use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Japanese,
    English,
}

impl Language {
    // LANGID: low 10 bits = primary language, high 6 bits = sublanguage.
    fn from_lang_id(id: u16) -> Self {
        if id & 0x03ff == 0x0011 {
            Self::Japanese
        } else {
            Self::English
        }
    }

    pub(crate) fn current() -> Self {
        static LANGUAGE: OnceLock<Language> = OnceLock::new();
        *LANGUAGE.get_or_init(|| {
            // SAFETY: read-only query, with no pointers. Use the user's Windows UI
            // language, independent of regional formats, keyboard and WebView settings.
            #[cfg(windows)]
            let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
            #[cfg(not(windows))]
            let id = 0;
            Self::from_lang_id(id)
        })
    }

    pub(crate) fn tag(self) -> &'static str {
        match self {
            Self::Japanese => "ja",
            Self::English => "en",
        }
    }

    pub(crate) fn label(self, text: &str) -> &str {
        if self == Self::Japanese {
            return text;
        }
        match catalog().exact.get(text) {
            Some(english) => english,
            None => text,
        }
    }

    /// Translate only messages produced by the bridge. Never apply this to user
    /// input, identifiers, paths, the full serialized model or incoming commands.
    pub(crate) fn message(self, text: &str) -> String {
        self.translate(text, 4)
    }

    fn translate(self, text: &str, depth: u8) -> String {
        if self == Self::Japanese || text.is_empty() {
            return text.to_owned();
        }
        let data = catalog();
        if let Some(english) = data.exact.get(text) {
            return english.clone();
        }
        if depth == 0 || text.is_ascii() {
            return text.to_owned();
        }
        for template in &data.templates {
            if let Some(args) = template.capture(text) {
                let mut parts = template.english.split("{}");
                let mut out = parts.next().unwrap_or_default().to_owned();
                for (arg, tail) in args.into_iter().zip(parts) {
                    out.push_str(&self.translate(arg, depth - 1));
                    out.push_str(tail);
                }
                return out;
            }
        }
        text.to_owned()
    }
}

// Japanese source text and its English translation.
type Row = [String; 2];

struct Template {
    english: String,
    literals: Vec<String>,
}

impl Template {
    // Match the entire message. Never perform a substring replacement in a
    // path or device name. Only a known message may contain another message.
    fn capture<'a>(&self, text: &'a str) -> Option<Vec<&'a str>> {
        let (first, rest) = self.literals.split_first()?;
        let (last, middle) = rest.split_last()?;
        let mut text = text.strip_prefix(first)?.strip_suffix(last)?;
        let mut args = Vec::with_capacity(rest.len());
        for separator in middle {
            let (value, end) = text.split_once(separator)?;
            args.push(value);
            text = end;
        }
        args.push(text);
        Some(args)
    }
}

#[derive(Default)]
struct Catalog {
    exact: HashMap<String, String>,
    templates: Vec<Template>,
}

const SOURCES: [&str; 3] = [
    include_str!("../assets/messages.json"),
    include_str!("../assets/status.json"),
    include_str!("../assets/logs.json"),
];

fn catalog() -> &'static Catalog {
    static DATA: OnceLock<Catalog> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut data = Catalog::default();
        for source in SOURCES {
            let rows: Vec<Row> = serde_json::from_str(source).expect("embedded translations");
            for [key, english] in rows {
                if key.contains("{}") {
                    let literals = key.split("{}").map(str::to_owned).collect();
                    data.templates.push(Template { english, literals });
                } else {
                    data.exact.insert(key, english);
                }
            }
        }
        // Prefer a specific phrase over a shorter pattern with the same prefix.
        data.templates.sort_by_key(|t| {
            let length: usize = t.literals.iter().map(String::len).sum();
            std::cmp::Reverse(length)
        });
        data
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_languages() {
        for (id, tag) in [
            (0x0411, "ja"),
            (0x0409, "en"),
            (0x0809, "en"),
            (0x0804, "en"),
            (0x0404, "en"),
            (0x040c, "en"),
            (0, "en"),
        ] {
            assert_eq!(Language::from_lang_id(id).tag(), tag);
        }
    }

    #[test]
    fn translations_are_complete_and_unique() {
        let mut seen = std::collections::HashSet::new();
        for source in SOURCES {
            for row in serde_json::from_str::<Vec<Row>>(source).unwrap() {
                let key = &row[0];
                assert!(seen.insert(key.clone()), "duplicate: {key}");
                assert!(!key.contains("{}{}") && key != "{}");
                for phrase in &row {
                    assert!(!phrase.trim().is_empty(), "missing translation: {key}");
                    assert_eq!(phrase.matches("{}").count(), key.matches("{}").count());
                }
            }
        }
    }
}
