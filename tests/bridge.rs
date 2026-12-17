//! How each subtitle file is timed once the dialogue was heard: word by word when written in
//! the language spoken, through subtitles in that language otherwise.

use veloce::{
    media::{MICROS_PER_SECOND, Micros},
    subsync::{
        FRAME, Method, activity,
        bridge::{self, Kept, Subtitle},
        scan::Reference,
        words::{self, Word},
    },
    subtitles::Cue,
};

const SECOND: Micros = MICROS_PER_SECOND;

const ENGLISH: [&str; 12] = [
    "the old captain",
    "my little sister",
    "a tired doctor",
    "the angry neighbour",
    "your best friend",
    "the quiet teacher",
    "our new driver",
    "the young soldier",
    "a careful pilot",
    "the hungry farmer",
    "her brave cousin",
    "the lonely painter",
];
const VERBS: [&str; 10] = [
    "never found",
    "always wanted",
    "quickly opened",
    "finally painted",
    "slowly carried",
    "carefully cleaned",
    "suddenly dropped",
    "happily bought",
    "proudly showed",
    "nearly lost",
];
const FRENCH: [&str; 12] = [
    "le vieux capitaine",
    "ma petite soeur",
    "un médecin fatigué",
    "le voisin en colère",
    "ton meilleur ami",
    "le professeur calme",
    "notre nouveau chauffeur",
    "le jeune soldat",
    "un pilote prudent",
    "le fermier affamé",
    "son cousin courageux",
    "le peintre solitaire",
];
const FRENCH_VERBS: [&str; 10] = [
    "n'a jamais trouvé",
    "voulait toujours",
    "a vite ouvert",
    "a enfin peint",
    "portait lentement",
    "a nettoyé avec soin",
    "a soudain laissé tomber",
    "a acheté gaiement",
    "montrait fièrement",
    "a presque perdu",
];

/// A well spread number below `below` for `seed`, so line times show no pattern.
fn mixed(seed: u64, below: u64) -> u64 {
    let mut value = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    (value ^ (value >> 31)) % below
}

/// A made-up name for `line`, so lines differ as much as real dialogue does.
fn name(line: u64) -> String {
    const SYLLABLES: [&str; 20] = [
        "ta", "lo", "mi", "be", "ka", "ru", "so", "ne", "vi", "da", "po", "ze", "ga", "li", "mo",
        "re", "fu", "ki", "na", "jo",
    ];
    let mut name: String = (0..3)
        .map(|part| SYLLABLES[mixed(line * 3 + part + 6_000, 20) as usize])
        .collect();
    name[..1].make_ascii_uppercase();
    name
}

/// Lines of dialogue at irregular times, in English and in French, and the speech under them.
fn dialogue() -> (Vec<bool>, Vec<Cue>, Vec<Cue>) {
    let (mut english, mut french) = (Vec::new(), Vec::new());
    let mut start = 10 * SECOND;
    for line in 0..600u64 {
        let length = 1_000_000 + mixed(line, 2_500) as Micros * 1_000;
        let end = start + length;
        let (who, did, what) = (
            mixed(line + 1_000, 12) as usize,
            mixed(line + 2_000, 10) as usize,
            mixed(line + 3_000, 12) as usize,
        );
        english.push(Cue {
            start,
            end,
            text: format!(
                "{}, {} {} {} by the river.",
                name(line),
                ENGLISH[who],
                VERBS[did],
                ENGLISH[what]
            ),
        });
        french.push(Cue {
            start,
            end,
            text: format!(
                "{}, {} {} {} près de la rivière.",
                name(line),
                FRENCH[who],
                FRENCH_VERBS[did],
                FRENCH[what]
            ),
        });
        start = end + 400_000 + mixed(line + 4_000, 3_000) as Micros * 1_000;
    }
    let length = (45 * 60 * SECOND / FRAME) as usize;
    let speech = activity(english.iter().map(|cue| (cue.start, cue.end)), length);
    (speech, english, french)
}

/// The words of `cues` as Whisper hears them: spread over the line, about 0.2 s late.
fn heard(cues: &[Cue]) -> Vec<Word> {
    let mut heard = Vec::new();
    for cue in cues {
        let said: Vec<String> = words::split(&cue.text).map(|(_, word)| word).collect();
        for (index, text) in said.iter().enumerate() {
            let into = (cue.end - cue.start) * index as Micros / said.len() as Micros;
            heard.push(Word {
                text: text.clone(),
                start: cue.start + into + 200_000,
            });
        }
    }
    heard
}

/// Every line moved by its own amount, up to 3 s either way, and the whole file by `shift`.
fn scattered(cues: &[Cue], shift: Micros) -> Vec<Cue> {
    cues.iter()
        .enumerate()
        .map(|(index, cue)| {
            let moved = shift + (mixed(index as u64 + 5_000, 6_001) as Micros - 3_000) * 1_000;
            Cue {
                start: cue.start + moved,
                end: cue.end + moved,
                text: cue.text.clone(),
            }
        })
        .collect()
}

fn reference(speech: Vec<bool>) -> Reference {
    Reference {
        speech,
        embedded: Vec::new(),
        languages: Vec::new(),
    }
}

#[track_caller]
fn assert_on(truth: &[Cue], cues: &[Cue], outcome: &veloce::subsync::SyncOutcome, within: Micros) {
    let placed = outcome.retiming.apply(cues);
    let close = placed
        .iter()
        .zip(truth)
        .filter(|(placed, truth)| (placed.start - truth.start).abs() <= within)
        .count();
    assert!(
        close * 10 >= truth.len() * 9,
        "{close} of {} lines, {}",
        truth.len(),
        outcome.describe()
    );
}

#[test]
fn languages_are_read_from_the_text() {
    let (_, english, french) = dialogue();
    let english = Subtitle::new("Film.srt".into(), english);
    let french = Subtitle::new("Film.fr.srt".into(), french);
    assert_eq!(english.language.as_deref(), Some("en"));
    assert_eq!(french.language.as_deref(), Some("fr"));
}

#[test]
fn a_file_in_the_spoken_language_is_placed_by_its_words() {
    let (speech, english, _) = dialogue();
    let words = heard(&english);
    let reference = reference(speech);
    let file = Subtitle::new("Film.srt".into(), scattered(&english, 2 * SECOND));
    let subtitles = [file];
    let timed = [bridge::by_timing(&reference, &subtitles[0])];
    assert!(bridge::needs_words(&reference, "en", &subtitles, &[]));
    let results = bridge::by_words(&reference, "en", &words, &subtitles, &timed, &[]);
    let Ok(outcome) = &results[0].1 else {
        panic!("{:?}", results[0].1);
    };
    assert!(matches!(outcome.method, Method::Words { .. }));
    assert_on(&english, &subtitles[0].cues, outcome, 150_000);
}

#[test]
fn words_that_agree_leave_the_timing_pass_in_place() {
    let (speech, english, _) = dialogue();
    let words = heard(&english);
    let reference = reference(speech);
    let shifted: Vec<Cue> = english
        .iter()
        .map(|cue| Cue {
            start: cue.start - 3 * SECOND,
            end: cue.end - 3 * SECOND,
            text: cue.text.clone(),
        })
        .collect();
    let subtitles = [Subtitle::new("Film.srt".into(), shifted)];
    let timed = [bridge::by_timing(&reference, &subtitles[0])];
    let results = bridge::by_words(&reference, "en", &words, &subtitles, &timed, &[]);
    assert_eq!(results[0].1, Err(Kept::Confirmed));
}

#[test]
fn a_file_in_another_language_goes_through_the_spoken_one() {
    let (speech, english, french) = dialogue();
    let words = heard(&english);
    let reference = reference(speech);
    let sibling = Subtitle::new("Film.en.srt".into(), scattered(&english, -SECOND));
    let foreign = [Subtitle::new(
        "Film.fr.srt".into(),
        scattered(&french, 4 * SECOND),
    )];
    let timed = [bridge::by_timing(&reference, &foreign[0])];
    let siblings = [sibling];
    assert!(bridge::needs_words(&reference, "en", &foreign, &siblings));
    let results = bridge::by_words(&reference, "en", &words, &foreign, &timed, &siblings);
    let Ok(outcome) = &results[0].1 else {
        panic!("{:?}", results[0].1);
    };
    assert_eq!(
        outcome.method,
        Method::Bridge {
            language: "en".into()
        }
    );
    assert_on(&french, &foreign[0].cues, outcome, 150_000);
}

#[test]
fn without_subtitles_in_the_spoken_language_the_timing_stays() {
    let (speech, english, french) = dialogue();
    let reference = reference(speech);
    let foreign = [Subtitle::new("Film.fr.srt".into(), french)];
    let timed = [bridge::by_timing(&reference, &foreign[0])];
    assert!(!bridge::needs_words(&reference, "en", &foreign, &[]));
    let results = bridge::by_words(&reference, "en", &heard(&english), &foreign, &timed, &[]);
    assert_eq!(results[0].1, Err(Kept::NoBridge(Some("fr".into()))));
}

#[test]
fn a_track_of_the_video_in_the_same_language_wins() {
    let (speech, english, french) = dialogue();
    let mut reference = reference(speech);
    reference.embedded = vec![french.iter().map(|cue| (cue.start, cue.end)).collect()];
    reference.languages = vec![Some("fr".into())];
    let foreign = [Subtitle::new(
        "Film.fr.srt".into(),
        scattered(&french, SECOND),
    )];
    let timed = [bridge::by_timing(&reference, &foreign[0])];
    let outcome = timed[0].as_ref().expect("timed against the French track");
    assert_on(&french, &foreign[0].cues, outcome, 100_000);
    assert!(!bridge::needs_words(&reference, "en", &foreign, &[]));
    let results = bridge::by_words(&reference, "en", &heard(&english), &foreign, &timed, &[]);
    assert_eq!(results[0].1, Err(Kept::OwnTrack));
}
