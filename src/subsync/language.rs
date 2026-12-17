//! Which language a subtitle file is written in and which one the dialogue is spoken in, as
//! codes that compare equal across sources (`en`, `fr`; ISO 639-3 when no shorter one is known).

use crate::subtitles::{Cue, preference};

/// Text read to recognize a language: plenty, and quick to classify.
const SAMPLE_CHARS: usize = 20_000;
/// Below this, the language of a text is a guess.
const CONFIDENCE: f64 = 0.5;

/// A language code in the form [`preference::normalize_language`] gives, or the code itself.
pub fn canonical(code: &str) -> String {
    let code = code.trim().to_lowercase();
    let known = match code.as_str() {
        "cmn" | "yue" => Some("zh"),
        "arb" => Some("ar"),
        "hi" => Some("hin"),
        _ => preference::normalize_language(&code),
    };
    known.map_or(code, str::to_owned)
}

/// The language's English name for messages, or its code.
pub fn name(code: &str) -> String {
    preference::language_name(code).unwrap_or_else(|| code.to_uppercase())
}

/// The language the lines are written in, when the text says so clearly.
pub fn of_text(cues: &[Cue]) -> Option<String> {
    let mut sample = String::new();
    for cue in cues {
        if sample.len() >= SAMPLE_CHARS {
            break;
        }
        sample.push_str(&cue.text);
        sample.push('\n');
    }
    let info = whatlang::detect(&sample)?;
    (info.is_reliable() || info.confidence() >= CONFIDENCE).then(|| canonical(info.lang().code()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cues(lines: &[&str]) -> Vec<Cue> {
        lines
            .iter()
            .map(|text| Cue {
                start: 0,
                end: 1,
                text: (*text).to_owned(),
            })
            .collect()
    }

    #[test]
    fn text_and_tags_agree_on_the_language() {
        let english = cues(&[
            "Where have you been all this time?",
            "I was looking for you everywhere, you know that.",
            "We need to leave before the storm gets here.",
        ]);
        let french = cues(&[
            "Où étais-tu pendant tout ce temps ?",
            "Je t'ai cherché partout, tu le sais bien.",
            "Il faut partir avant que la tempête arrive.",
        ]);
        assert_eq!(of_text(&english).as_deref(), Some("en"));
        assert_eq!(of_text(&french).as_deref(), Some("fr"));
        assert_eq!(canonical("eng"), canonical("en"));
        assert_eq!(canonical("fre"), "fr");
        assert_eq!(name("fra"), "French");
    }
}
