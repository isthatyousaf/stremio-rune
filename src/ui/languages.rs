use super::Ui;
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Deserialize)]
pub(super) struct Locale {
    pub name: String,
    pub code: String,
    pub iso: String,
    labels: BTreeMap<String, String>,
}

pub(super) static LOCALES: LazyLock<Vec<Locale>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../assets/interface.json"))
        .expect("bundled interface translations")
});
pub(super) static LANGUAGES: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../assets/languages.json")).expect("bundled languages")
});

pub(super) fn language_name(normalized: &str) -> Option<&'static str> {
    static NAMES: LazyLock<BTreeMap<String, &'static str>> = LazyLock::new(|| {
        LANGUAGES
            .iter()
            .map(|(code, name)| (crate::playback::language_code(code), name.as_str()))
            .collect()
    });
    NAMES.get(normalized).copied()
}

pub(super) fn locale(code: &str) -> Option<&'static Locale> {
    LOCALES
        .iter()
        .find(|l| l.iso == code || l.code.eq_ignore_ascii_case(code))
}

impl Ui<'_> {
    pub(super) fn tr<'a>(&self, source: &'a str) -> &'a str {
        if self.m.ctx.profile.settings.interface_language == "eng" {
            return source;
        }
        locale(&self.m.ctx.profile.settings.interface_language)
            .and_then(|l| l.labels.get(source))
            .map_or(source, String::as_str)
    }
    pub(super) fn label(&self, source: &str, size: f32, weight: f32) -> rune::El {
        self.txt(self.tr(source), size, weight)
    }
}
