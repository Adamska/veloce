//! Automatic subtitle synchronization. A subtitle file's lines are matched against a reference
//! made from the video itself: the speech in its audio track, or the timing of a text subtitle
//! track muxed into it. The match corrects a constant offset, a speed drift, offsets that
//! change after cuts and lines moved one by one.

pub mod align;
pub mod bridge;
pub mod candidates;
mod fft;
pub mod language;
mod matching;
#[cfg(feature = "transcribe")]
pub mod model;
#[cfg(feature = "transcribe")]
pub mod recognizer;
mod refine;
pub mod scan;
pub mod speech;
mod split;
pub mod words;

use crate::{media::Micros, subtitles::Cue};

/// The analysis grid.
pub const FRAME: Micros = 10_000;
/// Below this peak prominence (standard deviations above the mean agreement), the best
/// alignment is not trusted. Subtitles of another video measure 3 to 3.5, matching ones 8 and
/// above, and matching lines each moved by up to 4 s about 6.
pub const RELIABLE: f64 = 5.0;
/// Frame rates a subtitle may have been timed for (first) and the video plays at (second):
/// PAL speed-up and slow-down, and 24 against 23.976 fps. Times scale by `first / second`.
pub const FRAME_RATES: [(f64, f64); 6] = [
    (25.0, 23.976),
    (23.976, 25.0),
    (24.0, 23.976),
    (23.976, 24.0),
    (25.0, 24.0),
    (24.0, 25.0),
];

/// What a reference was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Speech detected in the audio: it places parts of a file, not single lines, since one
    /// stretch of speech holds several lines.
    Speech,
    /// Another subtitle track of the video, precise enough to place every line.
    Subtitles,
}

/// The lines from `first_cue` on move by `offset`, after scaling.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub first_cue: usize,
    pub offset: Micros,
}

/// New times for a subtitle: `time * ratio + offset + nudge`, the offset depending on the part
/// of the file and the nudge on the line.
#[derive(Clone, Debug, PartialEq)]
pub struct Retiming {
    pub ratio: f64,
    /// Sorted by `first_cue`, the first one starting at 0.
    pub segments: Vec<Segment>,
    /// The move of each line on its own, by index; empty when lines moved with their part.
    pub nudges: Vec<Micros>,
}

/// How a subtitle was timed.
#[derive(Clone, Debug, PartialEq)]
pub enum Method {
    /// Matched against the timing of speech or of another subtitle track.
    Timing,
    /// Every line found in a transcript of the dialogue: `placed` of `lines` by their own
    /// words, the others between them.
    Words { placed: usize, lines: usize },
    /// Matched against subtitles in the language of the dialogue, themselves placed by words.
    Bridge { language: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SyncOutcome {
    pub retiming: Retiming,
    /// For [`Method::Words`], twenty times the share of lines placed by their words.
    pub confidence: f64,
    pub method: Method,
}

impl SyncOutcome {
    pub fn is_reliable(&self) -> bool {
        self.confidence >= RELIABLE
    }

    /// For a toast: what moved and how it was found.
    pub fn describe(&self) -> String {
        match &self.method {
            Method::Timing => self.retiming.describe(),
            Method::Words { placed, lines } => {
                format!("{placed} of {lines} lines placed on the dialogue")
            }
            Method::Bridge { language } => format!(
                "placed by the {} subtitles, {}",
                language::name(language),
                self.retiming.describe()
            ),
        }
    }
}

fn signed_seconds(offset: Micros) -> String {
    format!("{:+.2} s", offset as f64 / 1e6)
}

impl Retiming {
    pub fn offset_of(&self, cue: usize) -> Micros {
        let segment = self.segments.partition_point(|s| s.first_cue <= cue);
        let offset = segment
            .checked_sub(1)
            .and_then(|index| self.segments.get(index))
            .map_or(0, |segment| segment.offset);
        offset + self.nudges.get(cue).copied().unwrap_or(0)
    }

    /// True when the subtitle was already in sync, within a frame of analysis.
    pub fn is_identity(&self) -> bool {
        self.ratio == 1.0
            && self
                .segments
                .iter()
                .all(|segment| segment.offset.abs() <= FRAME)
            && self.nudges.iter().all(|nudge| nudge.abs() <= FRAME)
    }

    /// `cues` must be in the order they were synchronized in, the file's own order.
    pub fn apply(&self, cues: &[Cue]) -> Vec<Cue> {
        cues.iter()
            .enumerate()
            .map(|(index, cue)| {
                let offset = self.offset_of(index);
                let scale = |time: Micros| (time as f64 * self.ratio).round() as Micros + offset;
                Cue {
                    start: scale(cue.start),
                    end: scale(cue.end),
                    text: cue.text.clone(),
                }
            })
            .collect()
    }

    /// For a toast: "+2.35 s", "+2.35 s, 25 to 23.976 fps" or "3 parts, +1.20 s to +31.70 s".
    pub fn describe(&self) -> String {
        let offsets: Vec<Micros> = self.segments.iter().map(|s| s.offset).collect();
        let low = offsets.iter().copied().min().unwrap_or(0);
        let high = offsets.iter().copied().max().unwrap_or(0);
        let mut text = if offsets.len() > 1 {
            let parts = offsets.len();
            format!(
                "{parts} parts, {} to {}",
                signed_seconds(low),
                signed_seconds(high)
            )
        } else {
            signed_seconds(low)
        };
        let rates = FRAME_RATES
            .iter()
            .find(|(from, to)| (from / to - self.ratio).abs() < 1e-9);
        match rates {
            Some((from, to)) => text.push_str(&format!(", {from} to {to} fps")),
            None if self.ratio != 1.0 => text.push_str(&format!(", speed x{:.4}", self.ratio)),
            None => {}
        }
        if !self.nudges.is_empty() {
            text.push_str(", lines retimed one by one");
        }
        text
    }
}

/// One flag per [`FRAME`], set inside any of `intervals`, `length` frames long at least.
pub fn activity(intervals: impl IntoIterator<Item = (Micros, Micros)>, length: usize) -> Vec<bool> {
    let mut flags = vec![false; length];
    for (start, end) in intervals {
        let (first, last) = (
            (start.max(0) / FRAME) as usize,
            (end.max(0) / FRAME) as usize,
        );
        if last > flags.len() {
            flags.resize(last, false);
        }
        flags[first.min(last)..last].fill(true);
    }
    flags
}
