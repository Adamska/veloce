//! Chooses how each subtitle file is timed. A track of the video in the file's language is
//! exact, so it wins. Otherwise a file written in the language spoken is placed word by word
//! on a transcript of the dialogue, and a file in another language is placed through subtitles
//! in the spoken language: a file placed by its words, a track of the video, or another file
//! of the folder placed by its words.

use super::{
    Method, Source, SyncOutcome, activity, align, language,
    scan::Reference,
    words::{self, Word},
};
use crate::{media::Micros, subtitles::Cue};

/// A subtitle file and the language its text is written in.
pub struct Subtitle {
    pub name: String,
    pub cues: Vec<Cue>,
    pub language: Option<String>,
}

impl Subtitle {
    pub fn new(name: String, cues: Vec<Cue>) -> Self {
        let language = language::of_text(&cues);
        Self {
            name,
            cues,
            language,
        }
    }

    fn lines(&self) -> Vec<(Micros, Micros)> {
        self.cues.iter().map(|cue| (cue.start, cue.end)).collect()
    }

    fn written_in(&self, spoken: &str) -> bool {
        self.language.as_deref() == Some(spoken)
    }

    fn has_own_track(&self, reference: &Reference) -> bool {
        self.language
            .as_deref()
            .is_some_and(|language| reference.embedded_in(language).is_some())
    }
}

/// Why the word-by-word pass left a file to the timing pass.
#[derive(Debug, PartialEq)]
pub enum Kept {
    /// A track of the video in the file's language timed it exactly.
    OwnTrack,
    /// The words heard agree with the timing pass, which is the more precise of the two.
    Confirmed,
    /// The words or the bridge did not match well enough.
    Unreliable,
    /// Written in another language (this one, if recognized), with no subtitles in the spoken
    /// language to go through.
    NoBridge(Option<String>),
}

/// The timing pass: against the speech, or the track of the video that suits the file best.
pub fn by_timing(reference: &Reference, subtitle: &Subtitle) -> Option<SyncOutcome> {
    let lines = subtitle.lines();
    match reference.embedded_for(lines.len(), subtitle.language.as_deref()) {
        Some(track) => {
            let timing = activity(track.iter().copied(), reference.speech.len());
            align::synchronize(&timing, Source::Subtitles, &lines)
        }
        None => align::synchronize(&reference.speech, Source::Speech, &lines),
    }
}

/// Whether the word-by-word pass needs a transcript for these files.
pub fn needs_words(
    reference: &Reference,
    spoken: &str,
    subtitles: &[Subtitle],
    siblings: &[Subtitle],
) -> bool {
    let pending: Vec<&Subtitle> = subtitles
        .iter()
        .filter(|subtitle| !subtitle.has_own_track(reference))
        .collect();
    pending.iter().any(|subtitle| subtitle.written_in(spoken))
        || (!pending.is_empty()
            && reference.embedded_in(spoken).is_none()
            && siblings.iter().any(|sibling| sibling.written_in(spoken)))
}

fn placed(subtitle: &Subtitle, heard: &[Word]) -> Option<SyncOutcome> {
    words::place(&subtitle.cues, heard).filter(SyncOutcome::is_reliable)
}

/// Lines placed by their words that land this close (0.5 s) to the timing pass agree with it.
const AGREE: Micros = 500_000;
/// The timing pass stands when this share of the lines heard agree with it.
const CONFIRMED: f64 = 0.8;

/// True when the lines of `subtitle` whose words were heard sit where `timed` put them: the
/// file was off as a whole, which the timing pass measures more precisely than single words.
fn confirms(subtitle: &Subtitle, heard: &[Word], timed: &SyncOutcome) -> bool {
    let moved = timed.retiming.apply(&subtitle.cues);
    let offsets = words::heard_offsets(&subtitle.cues, heard);
    let checked: Vec<bool> = offsets
        .iter()
        .zip(subtitle.cues.iter().zip(&moved))
        .filter_map(|(offset, (cue, timed))| {
            Some((cue.start + (*offset)? - timed.start).abs() <= AGREE)
        })
        .collect();
    let agreeing = checked.iter().filter(|agrees| **agrees).count();
    !checked.is_empty() && agreeing as f64 >= checked.len() as f64 * CONFIRMED
}

/// The word-by-word pass over `subtitles`, with `heard` the transcript of the dialogue spoken
/// in `spoken` (empty when not needed), `timed` the timing pass of each subtitle and
/// `siblings` other files that may serve as a bridge.
pub fn by_words(
    reference: &Reference,
    spoken: &str,
    heard: &[Word],
    subtitles: &[Subtitle],
    timed: &[Option<SyncOutcome>],
    siblings: &[Subtitle],
) -> Vec<(String, Result<SyncOutcome, Kept>)> {
    let mut results: Vec<(String, Result<SyncOutcome, Kept>)> = Vec::new();
    let mut bridge: Option<Vec<(Micros, Micros)>> = None;
    for (subtitle, timed) in subtitles.iter().zip(timed) {
        if !subtitle.written_in(spoken) {
            continue;
        }
        let timed = timed.as_ref().filter(|outcome| outcome.is_reliable());
        let result = if subtitle.has_own_track(reference) {
            Err(Kept::OwnTrack)
        } else if timed.is_some_and(|timed| confirms(subtitle, heard, timed)) {
            Err(Kept::Confirmed)
        } else {
            placed(subtitle, heard).ok_or(Kept::Unreliable)
        };
        let settled = match &result {
            Ok(outcome) => Some(outcome),
            Err(Kept::Confirmed) => timed,
            Err(_) => None,
        };
        if let Some(outcome) = settled
            && bridge.is_none()
        {
            let cues = outcome.retiming.apply(&subtitle.cues);
            bridge = Some(cues.iter().map(|cue| (cue.start, cue.end)).collect());
        }
        results.push((subtitle.name.clone(), result));
    }
    let foreign: Vec<&Subtitle> = subtitles
        .iter()
        .filter(|subtitle| !subtitle.written_in(spoken))
        .collect();
    if foreign
        .iter()
        .any(|subtitle| !subtitle.has_own_track(reference))
    {
        bridge = bridge
            .or_else(|| reference.embedded_in(spoken).map(<[_]>::to_vec))
            .or_else(|| {
                siblings
                    .iter()
                    .filter(|sibling| sibling.written_in(spoken))
                    .find_map(|sibling| {
                        let cues = placed(sibling, heard)?.retiming.apply(&sibling.cues);
                        Some(cues.iter().map(|cue| (cue.start, cue.end)).collect())
                    })
            });
    }
    for subtitle in foreign {
        let result = if subtitle.has_own_track(reference) {
            Err(Kept::OwnTrack)
        } else {
            match &bridge {
                None => Err(Kept::NoBridge(subtitle.language.clone())),
                Some(lines) => {
                    let timing = activity(lines.iter().copied(), reference.speech.len());
                    align::synchronize(&timing, Source::Subtitles, &subtitle.lines())
                        .filter(SyncOutcome::is_reliable)
                        .map(|outcome| SyncOutcome {
                            method: Method::Bridge {
                                language: spoken.to_owned(),
                            },
                            ..outcome
                        })
                        .ok_or(Kept::Unreliable)
                }
            }
        };
        results.push((subtitle.name.clone(), result));
    }
    results
}
