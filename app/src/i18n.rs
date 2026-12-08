//! Interface localization helpers (`zh-CN` default, live-switchable to `en`).

use std::sync::atomic::{AtomicU8, Ordering};

use serde::Serialize;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum UiLanguage {
    #[default]
    #[serde(rename = "zh-CN")]
    ZhCn,
    #[serde(rename = "en")]
    En,
}

impl UiLanguage {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "zh-CN" | "zh-cn" | "zh" | "zh-Hans" | "zh-hans" => Some(Self::ZhCn),
            "en" | "en-US" | "en-us" | "en-GB" | "en-gb" => Some(Self::En),
            _ => None,
        }
    }

    pub const fn code(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en",
        }
    }

    pub const fn cef_locale(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::En => "en-US",
        }
    }

    pub fn default_accept_languages(self) -> Vec<String> {
        match self {
            Self::ZhCn => vec!["zh-CN".into(), "zh".into(), "en".into()],
            Self::En => Vec::new(),
        }
    }

    const fn to_u8(self) -> u8 {
        match self {
            Self::ZhCn => 0,
            Self::En => 1,
        }
    }

    const fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::En,
            _ => Self::ZhCn,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<UiLanguage>> = const { std::cell::Cell::new(None) };
}

pub fn current() -> UiLanguage {
    #[cfg(test)]
    if let Some(lang) = OVERRIDE.with(|cell| cell.get()) {
        return lang;
    }
    UiLanguage::from_u8(CURRENT.load(Ordering::Relaxed))
}

pub fn set(lang: UiLanguage) {
    CURRENT.store(lang.to_u8(), Ordering::Relaxed);
}

pub fn is_zh() -> bool {
    current() == UiLanguage::ZhCn
}

pub fn code() -> &'static str {
    current().code()
}

pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if is_zh() {
        zh
    } else {
        en
    }
}

pub fn tf(zh: impl FnOnce() -> String, en: impl FnOnce() -> String) -> String {
    if is_zh() {
        zh()
    } else {
        en()
    }
}

#[cfg(test)]
pub fn with_language<R>(lang: UiLanguage, f: impl FnOnce() -> R) -> R {
    struct Guard(Option<UiLanguage>);
    impl Drop for Guard {
        fn drop(&mut self) {
            OVERRIDE.with(|cell| cell.set(self.0));
        }
    }
    let previous = OVERRIDE.with(|cell| cell.replace(Some(lang)));
    let _guard = Guard(previous);
    f()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_zh_cn_and_parse_handles_variants() {
        assert_eq!(UiLanguage::default(), UiLanguage::ZhCn);
        assert_eq!(UiLanguage::parse("zh-CN"), Some(UiLanguage::ZhCn));
        assert_eq!(UiLanguage::parse("zh-Hans"), Some(UiLanguage::ZhCn));
        assert_eq!(UiLanguage::parse("en"), Some(UiLanguage::En));
        assert_eq!(UiLanguage::parse("en-US"), Some(UiLanguage::En));
        assert_eq!(UiLanguage::parse("fr"), None);
    }

    #[test]
    fn helpers_switch_with_thread_local_override() {
        with_language(UiLanguage::ZhCn, || {
            assert!(is_zh());
            assert_eq!(code(), "zh-CN");
            assert_eq!(t("设置", "Settings"), "设置");
            assert_eq!(
                tf(|| format!("{} 项", 3), || format!("{} items", 3)),
                "3 项"
            );
        });
        with_language(UiLanguage::En, || {
            assert!(!is_zh());
            assert_eq!(code(), "en");
            assert_eq!(t("设置", "Settings"), "Settings");
            assert_eq!(
                tf(|| format!("{} 项", 3), || format!("{} items", 3)),
                "3 items"
            );
        });
    }
}
