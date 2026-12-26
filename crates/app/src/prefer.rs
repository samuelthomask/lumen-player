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

const COLORS: [(&str, [u8; 3]); 4] = [
    ("white", [255, 255, 255]),
    ("cream", [255, 236, 200]),
    ("yellow", [255, 224, 64]),
    ("green", [140, 230, 140]),
];
/// Jas titulků v procentech. V HDR svítí bílá moc.
const LIGHTS: [&str; 5] = ["100", "80", "65", "50", "35"];

/// Barva ztlumená na daný jas, zapsaná pro mpv.
fn dimmed(color: &str, light: &str) -> String {
    let rgb = COLORS.iter().find(|(id, _)| *id == color);
    let rgb = rgb.map_or(COLORS[0].1, |(_, rgb)| *rgb);
    let light = light.parse().unwrap_or(100).min(100);
    let [r, g, b] = rgb.map(|part| u32::from(part) * light / 100);
    format!("#{r:02X}{g:02X}{b:02X}")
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

    fn subtitle_look(self: &Rc<Self>) -> (String, String) {
        let get = |name, usual: &str| {
            let saved = self.store.borrow().setting(name);
            self.saved(saved).flatten().unwrap_or(usual.into())
        };
        (get("subtitle_color", "white"), get("subtitle_light", "100"))
    }

    pub fn subtitle_color(self: &Rc<Self>) -> String {
        let (color, light) = self.subtitle_look();
        dimmed(&color, &light)
    }

    /// Změna je vidět hned i v puštěném videu.
    pub fn set_subtitle_look(self: &Rc<Self>, name: &str, id: &str) {
        let result = self.store.borrow().set_setting(name, id);
        self.saved(result);
        self.show_subtitle_look();
        let color = self.subtitle_color();
        self.with_player(|player| drop(player.set_str("sub-color", &color)));
    }

    pub fn show_subtitle_look(self: &Rc<Self>) {
        let (color, light) = self.subtitle_look();
        let names = [
            self.t("Bílá", "White"),
            self.t("Krémová", "Cream"),
            self.t("Žlutá", "Yellow"),
            self.t("Zelená", "Green"),
        ];
        let colors = COLORS.iter().zip(names);
        let colors = colors.map(|((id, _), name)| choice(*id, name, *id == color));
        let lights = LIGHTS.map(|id| choice(id, format!("{id} %"), id == light));
        self.app(|app| {
            app.set_subtitle_colors(patch(app.get_subtitle_colors(), colors.collect()));
            app.set_subtitle_lights(patch(app.get_subtitle_lights(), lights.to_vec()));
        });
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
    fn dims_the_subtitle_color() {
        assert_eq!(dimmed("white", "100"), "#FFFFFF");
        assert_eq!(dimmed("white", "50"), "#7F7F7F");
        assert_eq!(dimmed("neznámá", "x"), "#FFFFFF");
    }

    #[test]
    fn knows_languages_in_every_form() {
        assert!(matches(audio("cs"), "cze") && matches(audio("cs"), "CS-cz"));
        assert!(matches(subtitles("cs"), "slo") && !matches(audio("cs"), "slo"));
        assert!(!matches(audio("en"), "") && !matches(audio(ANY), "eng"));
        assert!(subtitles(OFF).is_empty());
    }
}
