//! The language of the interface text. Every string the TUI writes itself — menus, pickers,
//! hints, notices, the few instructions it puts in front of a prompt — exists twice, at the
//! place it is used: `t("参数补全", "Argument completion")` picks one,
//! `tr!("推理力度：{}" | "Reasoning effort: {}", level)` does the same for a format string. The
//! Chinese text comes first: it is what tango was written in, and what the tests assert on.
//!
//! Which one is shown: `tango --language zh|en|auto` for this run, else the `language` setting
//! in config.json (`/language` writes it through serve, `hello` delivers it), else `auto`: the
//! first of `LC_ALL`, `LC_MESSAGES`, `LANG` that names a locale — `zh*` is Chinese, anything
//! else English. Not translated: what the model writes, tool output, the levels' and the
//! commands' names.
//!
//! The current language is per thread (tests run in parallel, each with its own) and lives as
//! long as the process: a thread that was never told picks it the way `auto` does.

use std::cell::Cell;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
}

/// What the flag and the setting say: one language, or `auto`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Language {
    Auto,
    Zh,
    En,
}

impl Language {
    pub fn name(self) -> &'static str {
        match self {
            Language::Auto => "auto",
            Language::Zh => "zh",
            Language::En => "en",
        }
    }

    /// the language it shows
    pub fn resolve(self) -> Lang {
        match self {
            Language::Auto => auto(),
            Language::Zh => Lang::Zh,
            Language::En => Lang::En,
        }
    }
}

thread_local! {
    // 0 = never told on this thread
    static CURRENT: Cell<u8> = const { Cell::new(0) };
}

/// Show `lang` from now on, on this thread.
pub fn set(lang: Lang) {
    CURRENT.with(|c| c.set(match lang {
        Lang::Zh => 1,
        Lang::En => 2,
    }))
}

/// The language in use: what was last set, else what `auto` picks.
pub fn get() -> Lang {
    match CURRENT.with(Cell::get) {
        1 => Lang::Zh,
        2 => Lang::En,
        _ => auto(),
    }
}

/// `zh` or `en`: the two languages an interface string exists in.
pub fn is_zh() -> bool {
    get() == Lang::Zh
}

/// What a thread that was never told shows. `auto` is the environment, else English — except
/// in the tests, where every thread starts out in Chinese, the language their assertions are
/// written in (`detect_in` is tested with the environment handed in).
fn auto() -> Lang {
    #[cfg(test)]
    {
        match CURRENT.with(Cell::get) {
            2 => Lang::En, // a test thread that chose English stays there
            _ => Lang::Zh,
        }
    }
    #[cfg(not(test))]
    {
        detect().unwrap_or(Lang::En)
    }
}

/// The environment's locale, through `LC_ALL`, `LC_MESSAGES`, `LANG`.
#[cfg_attr(test, allow(dead_code))] // the tests are Chinese before they are told (see `auto`)
pub fn detect() -> Option<Lang> {
    detect_in(|name| std::env::var(name).ok())
}

/// The first of `LC_ALL`, `LC_MESSAGES`, `LANG` that is set to something other than the bare
/// "C"/"POSIX" locale decides: a `zh*` locale is Chinese, any other named locale English.
/// Nothing set, or only "C": `None`, and `auto` falls back to English.
pub fn detect_in(get: impl Fn(&str) -> Option<String>) -> Option<Lang> {
    for name in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        let Some(value) = get(name) else { continue };
        let value = value.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("C") || value.eq_ignore_ascii_case("POSIX") {
            continue;
        }
        return Some(lang_of_locale(value).unwrap_or(Lang::En));
    }
    None
}

/// `zh_CN.UTF-8`, `zh-CN`, `zh-Hans-CN`, `ZH` → Chinese; `en_US`, `en` → English; a locale in
/// any other language → `None` (the interface has no text in it).
pub fn lang_of_locale(value: &str) -> Option<Lang> {
    // the codeset (".UTF-8") and the modifier ("@euro") say nothing about the language
    let base = value.split('.').next().unwrap_or("").split('@').next().unwrap_or("");
    let base = base.trim().to_ascii_lowercase().replace('_', "-");
    if base == "zh" || base.starts_with("zh-") {
        Some(Lang::Zh)
    } else if base == "en" || base.starts_with("en-") {
        Some(Lang::En)
    } else {
        None
    }
}

/// What the flag and the setting may say: `auto`, `zh`, `en` (also `zh-CN`, `en_US`, …).
pub fn parse_language(value: &str) -> Option<Language> {
    let v = value.trim();
    if v.eq_ignore_ascii_case("auto") {
        return Some(Language::Auto);
    }
    match lang_of_locale(v)? {
        Lang::Zh => Some(Language::Zh),
        Lang::En => Some(Language::En),
    }
}

/// One of two texts: the Chinese one, or the English one.
pub fn t(zh: &'static str, en: &'static str) -> &'static str {
    if is_zh() {
        zh
    } else {
        en
    }
}

/// `format!` in both languages: the placeholders are the same in both strings.
///
///     tr!("已复制 {n} 个字符" | "Copied {n} characters", n = n)
#[macro_export]
macro_rules! tr {
    ($zh:literal | $en:literal $($rest:tt)*) => {
        if $crate::lang::is_zh() {
            format!($zh $($rest)*)
        } else {
            format!($en $($rest)*)
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with<R>(lang: Lang, f: impl FnOnce() -> R) -> R {
        let before = get();
        set(lang);
        let r = f();
        set(before);
        r
    }

    #[test]
    fn lang_the_two_texts_and_which_one_is_shown() {
        assert_eq!(with(Lang::Zh, || t("参数补全", "Argument completion")), "参数补全");
        assert_eq!(with(Lang::En, || t("参数补全", "Argument completion")), "Argument completion");
        let n = 12;
        assert_eq!(with(Lang::Zh, || tr!("已复制 {n} 个字符" | "Copied {n} characters")), "已复制 12 个字符");
        assert_eq!(with(Lang::En, || tr!("已复制 {n} 个字符" | "Copied {n} characters")), "Copied 12 characters");
        let (a, b) = (1, 2);
        assert_eq!(with(Lang::En, || tr!("{} 和 {}" | "{} and {}", a, b)), "1 and 2");
        assert_eq!(with(Lang::Zh, || tr!("{} 和 {}" | "{} and {}", a, b,)), "1 和 2", "a trailing comma");
    }

    #[test]
    fn lang_a_locale_names_a_language_or_none_the_interface_has() {
        for zh in ["zh_CN.UTF-8", "zh-CN", "zh_CN", "zh-Hans-CN", "zh", "ZH_cn.UTF-8", "zh_CN.UTF-8@euro"] {
            assert_eq!(lang_of_locale(zh), Some(Lang::Zh), "{zh}");
        }
        for en in ["en_US.UTF-8", "en-GB", "en"] {
            assert_eq!(lang_of_locale(en), Some(Lang::En), "{en}");
        }
        assert_eq!(lang_of_locale("C.UTF-8"), None, "the C locale with a codeset is not a language");
        assert_eq!(lang_of_locale("POSIX"), None);
        assert_eq!(lang_of_locale("fr_FR.UTF-8"), None);
        assert_eq!(lang_of_locale("ja_JP.UTF-8"), None);
    }

    #[test]
    fn lang_auto_reads_lc_all_then_lc_messages_then_lang_else_english() {
        let env = |vars: &[(&str, &str)]| detect_in(|name| vars.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()));
        assert_eq!(env(&[]), None, "nothing set");
        assert_eq!(env(&[("LANG", "C"), ("LC_ALL", "POSIX")]), None, "the C locale names no language");
        assert_eq!(env(&[("LANG", "zh_CN.UTF-8")]), Some(Lang::Zh));
        assert_eq!(env(&[("LANG", "en_US.UTF-8")]), Some(Lang::En));
        assert_eq!(env(&[("LANG", "fr_FR.UTF-8")]), Some(Lang::En), "a language the interface lacks: English");
        assert_eq!(env(&[("LC_ALL", "en_US.UTF-8"), ("LANG", "zh_CN.UTF-8")]), Some(Lang::En), "LC_ALL wins");
        assert_eq!(env(&[("LC_MESSAGES", "zh_CN.UTF-8"), ("LANG", "en_US.UTF-8")]), Some(Lang::Zh), "LC_MESSAGES beats LANG");
        assert_eq!(env(&[("LC_ALL", "C"), ("LANG", "zh_CN.UTF-8")]), Some(Lang::Zh), "a bare C is skipped, not obeyed");
        assert_eq!(env(&[("LANG", "")]), None, "empty is unset");
        assert_eq!(Language::Auto.resolve(), Lang::Zh, "in the tests a thread that was never told is Chinese");
    }

    #[test]
    fn lang_the_setting_and_the_flag_are_spelled_auto_zh_en() {
        assert_eq!(parse_language("auto"), Some(Language::Auto));
        assert_eq!(parse_language("zh"), Some(Language::Zh));
        assert_eq!(parse_language(" ZH_cn.UTF-8 "), Some(Language::Zh));
        assert_eq!(parse_language("en"), Some(Language::En));
        assert_eq!(parse_language("en-US"), Some(Language::En));
        assert_eq!(parse_language("fr"), None);
        assert_eq!(parse_language(""), None);
        assert_eq!(parse_language("chinese"), None);
        assert_eq!([Language::Auto, Language::Zh, Language::En].map(Language::name), ["auto", "zh", "en"]);
        assert_eq!(with(Lang::En, || Language::Auto.resolve()), Lang::En, "auto on a thread that was told English stays there");
    }
}
