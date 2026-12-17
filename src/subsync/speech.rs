//! Tells, every [`FRAME`], whether someone is speaking. The mid signal (L+R), where films mix
//! dialogue, goes through the Earshot voice activity detector; short pauses between words are
//! then closed so a line of dialogue reads as one run, like a subtitle line.

use super::FRAME;
use crate::media::{MICROS_PER_SECOND, Micros};

pub const ANALYSIS_RATE: u32 = 16_000;
/// Earshot's frame: 256 samples, 16 ms.
const VAD_SAMPLES: usize = 256;
const VAD_FRAME: Micros = VAD_SAMPLES as Micros * MICROS_PER_SECOND / ANALYSIS_RATE as Micros;
const RESYNC_SAMPLES: i64 = ANALYSIS_RATE as i64 / 10;
const VOICE_PROBABILITY: f32 = 0.5;
const CLOSE_GAPS: usize = 30;
const MIN_BURST: usize = 10;

/// Accumulates decoded audio and classifies it once the whole track has been read.
pub struct SpeechDetector {
    vad: Box<earshot::Detector>,
    pending: Vec<f32>,
    cursor: i64,
    scores: Vec<f32>,
    /// The mid signal at [`ANALYSIS_RATE`] from time zero, when kept for speech recognition.
    recording: Option<Vec<i16>>,
}

impl Default for SpeechDetector {
    fn default() -> Self {
        Self::new(false)
    }
}

impl SpeechDetector {
    pub fn new(record: bool) -> Self {
        Self {
            vad: earshot::Detector::default_boxed(),
            pending: Vec::with_capacity(VAD_SAMPLES),
            cursor: 0,
            scores: Vec::new(),
            recording: record.then(Vec::new),
        }
    }

    /// Adds interleaved stereo samples at [`ANALYSIS_RATE`] that start at `pts`.
    pub fn push(&mut self, pts: Micros, samples: &[f32]) {
        let expected = pts * Micros::from(ANALYSIS_RATE) / MICROS_PER_SECOND;
        if (expected - self.cursor).abs() > RESYNC_SAMPLES {
            let frame = expected.max(0) as usize / VAD_SAMPLES;
            self.scores.resize(frame, 0.0);
            self.pending.clear();
            self.vad.reset();
            self.cursor = (frame * VAD_SAMPLES) as i64;
        }
        if let Some(recording) = &mut self.recording {
            recording.resize(self.cursor as usize, 0);
        }
        for pair in samples.as_chunks::<2>().0 {
            let mid = (pair[0] + pair[1]) / 2.0;
            if let Some(recording) = &mut self.recording {
                recording.push((mid.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16);
            }
            self.pending.push(mid);
            self.cursor += 1;
            if self.pending.len() == VAD_SAMPLES {
                let score = self.vad.predict(self.pending.as_slice());
                self.scores.push(score.as_f32());
                self.pending.clear();
            }
        }
    }

    /// One flag per [`FRAME`], true where someone speaks, and the recording if one was kept.
    pub fn finish(self) -> (Vec<bool>, Vec<i16>) {
        (classify(&self.scores), self.recording.unwrap_or_default())
    }
}

/// Resamples Earshot's probabilities to the analysis grid, then smooths them into speech runs.
pub fn classify(scores: &[f32]) -> Vec<bool> {
    let frames = (scores.len() as Micros * VAD_FRAME / FRAME) as usize;
    let mut speech: Vec<bool> = (0..frames)
        .map(|frame| {
            let index = (frame as Micros * FRAME / VAD_FRAME) as usize;
            scores
                .get(index)
                .is_some_and(|score| *score >= VOICE_PROBABILITY)
        })
        .collect();
    fill_runs(&mut speech, false, CLOSE_GAPS);
    fill_runs(&mut speech, true, MIN_BURST);
    speech
}

/// Flips runs of `value` no longer than `longest` that sit between opposite values.
fn fill_runs(flags: &mut [bool], value: bool, longest: usize) {
    let mut start = 0;
    while start < flags.len() {
        let end = flags[start..]
            .iter()
            .position(|flag| *flag != flags[start])
            .map_or(flags.len(), |run| start + run);
        let enclosed = start > 0 && end < flags.len();
        if flags[start] == value && enclosed && end - start <= longest {
            flags[start..end].fill(!value);
        }
        start = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probabilities_land_on_the_analysis_grid() {
        let mut scores = vec![0.0; 125];
        scores[25..75].fill(0.9);
        let speech = classify(&scores);
        assert_eq!(speech.len(), 200);
        assert!(speech[41..119].iter().all(|flag| *flag));
        assert!(!speech[38] && !speech[121]);
    }

    #[test]
    fn short_pauses_close_and_clicks_vanish() {
        let mut flags = vec![false; 150];
        flags[10..30].fill(true);
        flags[50..70].fill(true);
        flags[120..123].fill(true);
        fill_runs(&mut flags, false, 30);
        fill_runs(&mut flags, true, 10);
        assert!(flags[10..70].iter().all(|flag| *flag));
        assert!(!flags[71] && !flags[121]);
    }
}
