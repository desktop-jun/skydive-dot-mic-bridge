//! Display language for user-facing text.
//!
//! Every user-facing string is written once per language at the place it is
//! produced, with [`tr!`](crate::tr) for fixed text and [`trf!`](crate::trf)
//! for formatted text:
//!
//! ```
//! use smb_core::{tr, trf};
//! let minutes = 5;
//! let label = tr!("準備 OK", "Ready");
//! let detail = trf!("{minutes} 分後", "in {minutes} min");
//! assert_eq!(label, "準備 OK");
//! assert_eq!(detail, "5 分後");
//! ```
//!
//! The language is process-wide ([`set_language`]) because text is produced
//! on several threads (worker, window, hooks). Japanese is the default, so
//! code that never chooses a language keeps its original wording.
//!
//! Tests must not call [`set_language`]: tests run in parallel and would see
//! each other's choice. Use [`with_language`], which only affects the calling
//! thread for the duration of the closure.

use std::cell::Cell;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// A language the application can display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Language {
    /// Japanese (the original wording).
    #[default]
    Ja,
    /// English.
    En,
}

impl Language {
    /// BCP 47 tag, used for `<html lang>`.
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Ja => "ja",
            Self::En => "en",
        }
    }

    /// The language for a Windows UI language identifier (`LANGID`): Japanese
    /// for a Japanese UI, English for everything else.
    pub const fn from_windows_langid(langid: u16) -> Self {
        // The primary language is the low 10 bits; 0x11 is LANG_JAPANESE.
        if langid & 0x03ff == 0x11 {
            Self::Ja
        } else {
            Self::En
        }
    }
}

/// The user's stored language preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageSetting {
    /// Follow the Windows display language.
    #[default]
    Auto,
    /// Always Japanese.
    Ja,
    /// Always English.
    En,
}

impl LanguageSetting {
    /// The language to display, given the language Windows is displayed in.
    pub const fn resolve(self, system: Language) -> Language {
        match self {
            Self::Auto => system,
            Self::Ja => Language::Ja,
            Self::En => Language::En,
        }
    }
}

static PROCESS_LANGUAGE: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static THREAD_LANGUAGE: Cell<Option<Language>> = const { Cell::new(None) };
}

/// Set the language for the whole process. Call from application start-up
/// and from the language setting only; never from a test.
pub fn set_language(language: Language) {
    PROCESS_LANGUAGE.store(language as u8, Ordering::Relaxed);
}

/// The language text is produced in right now on this thread.
pub fn language() -> Language {
    if let Some(language) = THREAD_LANGUAGE.with(Cell::get) {
        return language;
    }
    if PROCESS_LANGUAGE.load(Ordering::Relaxed) == Language::En as u8 {
        Language::En
    } else {
        Language::Ja
    }
}

/// Whether text is currently produced in English.
pub fn is_english() -> bool {
    language() == Language::En
}

/// Run `f` with `language` in effect on the calling thread only. Nested calls
/// restore the previous choice, also when `f` panics.
pub fn with_language<T>(language: Language, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Language>);
    impl Drop for Restore {
        fn drop(&mut self) {
            THREAD_LANGUAGE.with(|cell| cell.set(self.0));
        }
    }
    let _restore = Restore(THREAD_LANGUAGE.with(|cell| cell.replace(Some(language))));
    f()
}

/// Pick the Japanese or the English text for the current language.
///
/// Both arguments are evaluated lazily: only the chosen one runs.
#[macro_export]
macro_rules! tr {
    ($ja:expr, $en:expr $(,)?) => {
        if $crate::i18n::is_english() {
            $en
        } else {
            $ja
        }
    };
}

/// `format!` with one format string per language. Both strings take the same
/// arguments; use `{0}`, `{1}` when the order differs between languages.
#[macro_export]
macro_rules! trf {
    ($ja:literal, $en:literal $(, $($args:tt)*)?) => {
        if $crate::i18n::is_english() {
            format!($en $(, $($args)*)?)
        } else {
            format!($ja $(, $($args)*)?)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn japanese_is_the_default_and_the_override_is_scoped_to_the_thread() {
        assert_eq!(language(), Language::Ja);
        assert_eq!(tr!("はい", "Yes"), "はい");
        let inside = with_language(Language::En, || {
            let other_thread = std::thread::spawn(language).join().unwrap();
            assert_eq!(other_thread, Language::Ja);
            with_language(Language::Ja, || assert_eq!(tr!("はい", "Yes"), "はい"));
            tr!("はい", "Yes")
        });
        assert_eq!(inside, "Yes");
        assert_eq!(language(), Language::Ja);
    }

    #[test]
    fn formatted_text_takes_the_same_arguments_in_both_languages() {
        let count = 2;
        let name = "RX";
        assert_eq!(
            trf!("{name} が {count} 台", "{count} × {name}"),
            "RX が 2 台"
        );
        with_language(Language::En, || {
            assert_eq!(trf!("{name} が {count} 台", "{count} × {name}"), "2 × RX");
            assert_eq!(trf!("{} / {}", "{1} of {0}", 1, 3), "3 of 1");
        });
    }

    #[test]
    fn windows_language_ids_map_to_a_display_language() {
        assert_eq!(Language::from_windows_langid(0x0411), Language::Ja);
        assert_eq!(Language::from_windows_langid(0x0409), Language::En);
        assert_eq!(Language::from_windows_langid(0x0809), Language::En);
        assert_eq!(Language::from_windows_langid(0x0407), Language::En);
        assert_eq!(LanguageSetting::Auto.resolve(Language::En), Language::En);
        assert_eq!(LanguageSetting::Ja.resolve(Language::En), Language::Ja);
        assert_eq!(LanguageSetting::En.resolve(Language::Ja), Language::En);
    }

    #[test]
    fn the_setting_is_stored_in_snake_case_and_missing_means_auto() {
        assert_eq!(
            serde_json::to_string(&LanguageSetting::En).unwrap(),
            "\"en\""
        );
        assert_eq!(
            serde_json::from_str::<LanguageSetting>("\"auto\"").unwrap(),
            LanguageSetting::Auto
        );
        assert_eq!(LanguageSetting::default(), LanguageSetting::Auto);
    }
}
