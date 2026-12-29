//! Windows display language and offline translations for the presentation layer.
//! The control engine, stored configuration and IPC keys stay locale-independent.

use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Language {
    Japanese,
    English,
    Simplified,
    Traditional,
}

impl Language {
    // LANGID: low 10 bits = primary language, high 6 bits = sublanguage.
    fn from_lang_id(id: u16) -> Self {
        match id {
            // Taiwanese, Hong Kong, Macao and neutral Hant use traditional characters.
            0x0404 | 0x0c04 | 0x1404 | 0x7c04 => Self::Traditional,
            _ if id & 0x03ff == 0x0004 => Self::Simplified,
            _ if id & 0x03ff == 0x0011 => Self::Japanese,
            _ => Self::English,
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
            Self::Simplified => "zh-Hans",
            Self::Traditional => "zh-Hant",
        }
    }

    // Each row contains the Japanese source followed by English, zh-Hans and zh-Hant.
    fn column(self) -> usize {
        match self {
            Self::Japanese => 0,
            Self::English => 1,
            Self::Simplified => 2,
            Self::Traditional => 3,
        }
    }

    pub(crate) fn label(self, text: &str) -> &str {
        if self == Self::Japanese {
            return text;
        }
        match catalog().exact.get(text) {
            Some(row) => &row[self.column()],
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
        if let Some(row) = data.exact.get(text) {
            return row[self.column()].clone();
        }
        if depth == 0 || text.is_ascii() {
            return text.to_owned();
        }
        for template in &data.templates {
            if let Some(args) = template.capture(text) {
                let mut parts = template.row[self.column()].split("{}");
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

type Row = [String; 4];

struct Template {
    row: Row,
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
    exact: HashMap<String, Row>,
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
            for row in rows {
                if row[0].contains("{}") {
                    let literals = row[0].split("{}").map(str::to_owned).collect();
                    data.templates.push(Template { row, literals });
                } else {
                    data.exact.insert(row[0].clone(), row);
                }
            }
        }
        // Prefer a specific phrase over a shorter pattern with the same prefix.
        data.templates
            .sort_by_key(|t| std::cmp::Reverse(t.row[0].len()));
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
            (0x0804, "zh-Hans"),
            (0x1004, "zh-Hans"),
            (0x0004, "zh-Hans"),
            (0x0404, "zh-Hant"),
            (0x0c04, "zh-Hant"),
            (0x1404, "zh-Hant"),
            (0x7c04, "zh-Hant"),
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
