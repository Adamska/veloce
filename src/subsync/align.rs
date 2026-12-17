//! Finds the frame-rate ratio and offsets that lay a subtitle's lines over a reference activity
//! signal (speech, or another subtitle track of the same video).

use super::{
    FRAME, FRAME_RATES, Method, Retiming, Segment, Source, SyncOutcome, fft, refine,
    split::{self, Agreement, Line},
};
use crate::media::{MICROS_PER_SECOND, Micros};

/// A ratio other than 1 must agree this much better to be believed.
const RATIO_MARGIN: f64 = 1.03;
const MAX_SHIFT: i64 = 10 * 60 * MICROS_PER_SECOND / FRAME;
const SPLIT_WINDOW: i64 = 5 * 60 * MICROS_PER_SECOND / FRAME;
/// Speeds tried around the best one, for drifts that are no frame-rate change: ±0.5 % in steps
/// of 0.05 %, then ±0.05 % in steps of 0.01 % (0.36 s an hour).
const DRIFT_STEPS: [(f64, i32); 2] = [(0.0005, 10), (0.0001, 5)];
/// A drift found that way must agree this much better than a known frame-rate change.
const TUNING_MARGIN: f64 = 1.01;

#[derive(Clone, Copy)]
struct Candidate {
    ratio: f64,
    lag: i64,
    score: f64,
    prominence: f64,
}

fn to_frames(cues: &[(Micros, Micros)], ratio: f64) -> Vec<(i64, i64)> {
    cues.iter()
        .map(|(start, end)| {
            let frame = |time: Micros| (time as f64 * ratio / FRAME as f64).round() as i64;
            (
                frame(*start).max(0),
                frame(*end).max(frame(*start).max(0) + 1),
            )
        })
        .collect()
}

/// The subtitle as a signal: +1 inside lines, -1 in the gaps between them, 0 before the first.
fn subtitle_signal(frames: &[(i64, i64)]) -> Vec<f64> {
    let Some(last) = frames.iter().map(|(_, end)| *end).max() else {
        return Vec::new();
    };
    let first = frames.iter().map(|(start, _)| *start).min().unwrap_or(0);
    let mut signal = vec![0.0; last as usize];
    signal[first as usize..].fill(-1.0);
    for (start, end) in frames {
        signal[*start as usize..*end as usize].fill(1.0);
    }
    signal
}

fn best_lag(reference: &[fft::Complex], frames: &[(i64, i64)], ratio: f64) -> Option<Candidate> {
    let size = reference.len() as i64;
    let probe = subtitle_signal(frames);
    if probe.is_empty() || probe.len() as i64 >= size {
        return None;
    }
    let correlation = fft::cross_correlate(reference, &fft::spectrum(&probe, size as usize));
    let range = (-MAX_SHIFT.min(probe.len() as i64 - 1))..=MAX_SHIFT.min(size - probe.len() as i64);
    let value = |lag: i64| correlation[lag.rem_euclid(size) as usize];
    let count = range.clone().count() as f64;
    let mean = range.clone().map(value).sum::<f64>() / count;
    let variance = range
        .clone()
        .map(|lag| (value(lag) - mean).powi(2))
        .sum::<f64>()
        / count;
    let lag = range.max_by(|a, b| value(*a).total_cmp(&value(*b)))?;
    Some(Candidate {
        ratio,
        lag,
        score: value(lag),
        prominence: (value(lag) - mean) / variance.sqrt().max(1e-9),
    })
}

/// The speed near `best` that agrees best, when it is clearly better.
fn tune(spectrum: &[fft::Complex], cues: &[(Micros, Micros)], best: Candidate) -> Candidate {
    let mut tuned = best;
    for (step, count) in DRIFT_STEPS {
        let center = tuned.ratio;
        for ratio in (-count..=count).map(|k| center * (1.0 + step * f64::from(k))) {
            if let Some(candidate) = best_lag(spectrum, &to_frames(cues, ratio), ratio)
                && candidate.score > tuned.score
            {
                tuned = candidate;
            }
        }
    }
    let margin = if best.ratio == 1.0 {
        RATIO_MARGIN
    } else {
        TUNING_MARGIN
    };
    if tuned.score > best.score * margin {
        tuned
    } else {
        best
    }
}

/// Aligns `cues` (start and end times, in the file's order) to `reference`, one flag per
/// [`FRAME`] made from `source`.
pub fn synchronize(
    reference: &[bool],
    source: Source,
    cues: &[(Micros, Micros)],
) -> Option<SyncOutcome> {
    if cues.is_empty() || !reference.contains(&true) {
        return None;
    }
    let longest = cues.iter().map(|(_, end)| *end).max().unwrap_or(0);
    let ratios = std::iter::once(1.0).chain(FRAME_RATES.iter().map(|(from, to)| from / to));
    // Room for the fastest frame-rate change and a drift on top of it.
    let fastest = ratios.clone().fold(1.0, f64::max) * 1.02;
    let span = (longest as f64 * fastest) as i64 / FRAME;
    let size = (reference.len() + span as usize + 2).next_power_of_two();
    let share = reference.iter().filter(|flag| **flag).count() as f64 / reference.len() as f64;
    let signal: Vec<f64> = reference
        .iter()
        .map(|flag| if *flag { 1.0 - share } else { -share })
        .collect();
    let spectrum = fft::spectrum(&signal, size);
    let mut best: Option<Candidate> = None;
    for ratio in ratios {
        let Some(candidate) = best_lag(&spectrum, &to_frames(cues, ratio), ratio) else {
            continue;
        };
        let margin = if ratio == 1.0 { 1.0 } else { RATIO_MARGIN };
        if best
            .as_ref()
            .is_none_or(|b| candidate.score > b.score * margin)
        {
            best = Some(candidate);
        }
    }
    let best = tune(&spectrum, cues, best?);
    let agreement = Agreement::new(reference);
    let lines = Line::from_frames(&to_frames(cues, best.ratio));
    let outcome = |runs: Vec<(usize, i64)>, moves: Option<Vec<i64>>| SyncOutcome {
        retiming: Retiming {
            ratio: best.ratio,
            segments: runs
                .into_iter()
                .map(|(first_cue, lag)| Segment {
                    first_cue,
                    offset: lag * FRAME,
                })
                .collect(),
            nudges: moves
                .map(|moves| moves.into_iter().map(|frames| frames * FRAME).collect())
                .unwrap_or_default(),
        },
        confidence: best.prominence,
        method: Method::Timing,
    };
    // Lines moved one by one agree too little at any single lag for parts to be found; when
    // another track places every line, they are moved back first.
    let precise = source == Source::Subtitles;
    if precise && let Some(moves) = refine::nudges(reference, &lines, &vec![best.lag; lines.len()])
    {
        return Some(outcome(vec![(0, best.lag)], Some(moves)));
    }
    let runs = split::segments(&agreement, &lines, best.lag, SPLIT_WINDOW);
    let mut lags = Vec::with_capacity(lines.len());
    for (index, (first, lag)) in runs.iter().enumerate() {
        let next = runs.get(index + 1).map_or(lines.len(), |(next, _)| *next);
        lags.resize(next.max(*first), *lag);
    }
    let moves = precise
        .then(|| refine::nudges(reference, &lines, &lags))
        .flatten();
    Some(outcome(runs, moves))
}
