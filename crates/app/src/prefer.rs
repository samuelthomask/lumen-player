//! Jazyk zvuku a titulků, který se má u každého videa vybrat sám.

use std::rc::Rc;

use crate::browse::{choice, patch};
use crate::lumen::Lumen;

/// Titulky se samy nezapínají.
pub const OFF: &str = "off";
/// Nechá se to na videu.
const ANY: &str = "any";

/// Jazyk zapisují zdroje dvěma i třemi písmeny.
pub fn audio(id: &str) -> &'static str {
    match id {
        "cs" => "cs,cze,ces",
        "sk" => "sk,slo,slk",
        "en" => "en,eng",
        "ja" => "ja,jpn",
        _ => "",
    }
}

/// Českým titulkům jsou nejblíž slovenské.
pub fn subtitles(id: &str) -> &'static str {
    match id {
        "cs" => "cs,cze,ces,sk,slo,slk",
        other => audio(other),
    }
}

/// Je jazyk stopy, třeba `cs-CZ`, mezi `codes`?
pub fn matches(codes: &str, lang: &str) -> bool {
    let lang = lang.split('-').next().unwrap_or_default();
    !lang.is_empty() && codes.split(',').any(|code| code.eq_ignore_ascii_case(lang))
}

impl Lumen {
    /// Zvolený jazyk zvuku a titulků. Dokud si uživatel nevybere, řídí se jazykem aplikace.
    pub fn languages(self: &Rc<Self>) -> (String, String) {
        let usual = if self.czech.get() { "cs" } else { ANY };
        let get = |name| {
            let saved = self.store.borrow().setting(name);
            self.saved(saved).flatten().unwrap_or(usual.into())
        };
        (get("audio_language"), get("subtitle_language"))
    }

    pub fn set_language(self: &Rc<Self>, name: &str, id: &str) {
        let result = self.store.borrow().set_setting(name, id);
        self.saved(result);
        self.show_languages();
    }

    pub fn show_languages(self: &Rc<Self>) {
        let (audio, subtitles) = self.languages();
        let list = |chosen: &str| {
            [
                (ANY, self.t("Podle videa", "As in the video")),
                ("cs", self.t("Čeština", "Czech")),
                ("sk", self.t("Slovenština", "Slovak")),
                ("en", self.t("Angličtina", "English")),
                ("ja", self.t("Japonština", "Japanese")),
            ]
            .map(|(id, name)| choice(id, name, id == chosen))
            .to_vec()
        };
        let mut offered = list(&subtitles);
        offered.insert(0, choice(OFF, self.t("Vypnuto", "Off"), subtitles == OFF));
        self.app(|app| {
            app.set_audio_languages(patch(app.get_audio_languages(), list(&audio)));
            app.set_subtitle_languages(patch(app.get_subtitle_languages(), offered));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_languages_in_every_form() {
        assert!(matches(audio("cs"), "cze") && matches(audio("cs"), "CS-cz"));
        assert!(matches(subtitles("cs"), "slo") && !matches(audio("cs"), "slo"));
        assert!(!matches(audio("en"), "") && !matches(audio(ANY), "eng"));
        assert!(subtitles(OFF).is_empty());
    }
}
