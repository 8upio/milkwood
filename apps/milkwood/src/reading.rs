//! Texts to read aloud during the soundcheck.
//!
//! Left alone, people say "one, two, test" and the check hears none of the
//! sounds that cause trouble later. Each text is ordinary speech that brings
//! them all within the speaking time:
//!
//! - plosives (p, b, t, k), which pop on the microphone,
//! - sibilants (s, z, sh, ch), which the de-esser is set by,
//! - breathy fricatives (f, v, h and the German and Spanish ch/j),
//! - nasals and dark vowels (m, n, o, u), where boom and mud show up,
//! - and the sounds a language has of its own: German pf and z, French
//!   nasal vowels, the Spanish rolled r.
//!
//! They are plain sentences, not tongue twisters: someone who stumbles does
//! not speak in the voice they will use in the show.

/// A language the reading texts come in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    English,
    German,
    French,
    Spanish,
}

impl Language {
    pub const ALL: [Language; 4] = [
        Language::English,
        Language::German,
        Language::French,
        Language::Spanish,
    ];

    /// The language's own name, for the chooser.
    pub fn name(self) -> &'static str {
        match self {
            Language::English => "English",
            Language::German => "Deutsch",
            Language::French => "Français",
            Language::Spanish => "Español",
        }
    }

    /// The language of the system, as far as the environment tells
    /// (`LC_ALL`, `LC_MESSAGES`, `LANG`), otherwise English.
    pub fn of_system() -> Language {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|name| std::env::var(name).ok())
            .find_map(|value| Language::from_locale(&value))
            .unwrap_or(Language::English)
    }

    /// Reads a locale such as `de_DE.UTF-8`.
    fn from_locale(locale: &str) -> Option<Language> {
        let code = locale.get(..2)?.to_ascii_lowercase();
        match code.as_str() {
            "en" => Some(Language::English),
            "de" => Some(Language::German),
            "fr" => Some(Language::French),
            "es" => Some(Language::Spanish),
            _ => None,
        }
    }

    fn texts(self) -> &'static [&'static str] {
        match self {
            Language::English => &[
                "Before the show, Peter pours a big cup of black coffee, checks six \
                 switches on the desk and says something short, sharp and friendly.",
                "Good evening and welcome back. Tonight we bring fresh voices, strange \
                 stories and a patient, practical guide to keeping pops off the tape.",
                "Sixteen passengers sat in the station café, sipping hot chocolate, while \
                 thunder boomed above the mountains and the judge finished his paper.",
            ],
            Language::German => &[
                "Bevor die Sendung beginnt, packt Peter die Kopfhörer aus, prüft sechs \
                 Schalter am Pult und spricht ein paar kurze, freche Sätze.",
                "Guten Abend und herzlich willkommen. Heute Nacht bringen wir frische \
                 Stimmen, acht spannende Geschichten und zum Schluss etwas Musik.",
                "Zwischen Bremen und Passau pfeift der Wind durch die Tannen, während \
                 Tante Paula Pfannkuchen backt und der Bass im Radio brummt.",
            ],
            Language::French => &[
                "Avant l'émission, Pascal pose son café près du pupitre, vérifie six \
                 boutons, puis chuchote quelques jolies phrases pour chauffer sa voix.",
                "Bonsoir, mesdames et messieurs. Ce soir, nous partageons des histoires \
                 étranges, un long chant breton et les conseils d'un vieux technicien du \
                 son.",
                "Dans le train pour Toulouse, treize passagers buvaient un chocolat chaud \
                 pendant que l'orage grondait sur les montagnes et que le juge finissait \
                 son journal.",
            ],
            Language::Spanish => &[
                "Antes del programa, Pepe pone su taza de chocolate en la mesa, comprueba \
                 seis botones y repite unas frases cortas para calentar la voz.",
                "Buenas noches y bienvenidos. Esta noche traemos voces frescas, historias \
                 extrañas y los consejos pacientes de un técnico que recoge cada \
                 chasquido.",
                "En el tren a Zaragoza, trece pasajeros tomaban chocolate mientras la \
                 tormenta rugía sobre la sierra y el perro del jefe corría hacia el río.",
            ],
        }
    }

    /// The text for the `turn`-th soundcheck: they take turns, so a second
    /// check does not have the same lines again.
    pub fn text(self, turn: usize) -> &'static str {
        let texts = self.texts();
        texts[turn % texts.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_are_read() {
        assert_eq!(Language::from_locale("de_DE.UTF-8"), Some(Language::German));
        assert_eq!(Language::from_locale("fr"), Some(Language::French));
        assert_eq!(Language::from_locale("ES_mx"), Some(Language::Spanish));
        assert_eq!(Language::from_locale("C"), None);
        assert_eq!(Language::from_locale("ja_JP"), None);
    }

    /// At a reading pace of about 160 words a minute, more than this does
    /// not fit into the speaking time.
    #[test]
    fn every_text_fits_the_speaking_time() {
        for language in Language::ALL {
            for text in language.texts() {
                let words = text.split_whitespace().count();
                assert!(
                    (18..=25).contains(&words),
                    "{words} words in {language:?}: {text}"
                );
            }
        }
    }

    /// The sounds the check has to hear, by the letters that spell them.
    #[test]
    fn every_text_has_the_difficult_sounds() {
        let everywhere: &[&[&str]] = &[
            &["p"],
            &["b"],
            &["t"],
            &["k", "c", "qu"],
            &["s"],
            &["ch", "sh", "sch"],
            &["f", "v"],
            &["m"],
            &["n"],
            &["o", "u"],
        ];
        for language in Language::ALL {
            let own: &[&[&str]] = match language {
                Language::English => &[&["th"]],
                Language::German => &[&["pf", "z"], &["ch"]],
                Language::French => &[&["an", "en", "on", "in"], &["j", "g"]],
                Language::Spanish => &[&["rr", " r"], &["j", "g", "z"]],
            };
            for text in language.texts() {
                let lower = text.to_lowercase();
                for sound in everywhere.iter().chain(own) {
                    assert!(
                        sound.iter().any(|spelling| lower.contains(spelling)),
                        "none of {sound:?} in {language:?}: {text}"
                    );
                }
            }
        }
    }

    #[test]
    fn texts_take_turns() {
        let language = Language::English;
        assert_ne!(language.text(0), language.text(1));
        assert_eq!(language.text(0), language.text(3));
    }
}
