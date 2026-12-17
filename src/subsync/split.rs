//! Offsets that change along the file, as when a release drops or adds a scene. Every line
//! picks a lag inside a window around the global one; keeping the previous line's lag is
//! free, switching costs a penalty. Dynamic programming finds the best path exactly.

/// A switch costs what this many lines agree on average at the global lag, so a few lines
/// that happen to fit elsewhere never pay for the two switches needed to leave and come back.
const PENALTY_LINES: i64 = 25;
/// Lags closer than this (0.5 s) are one offset measured with noise.
const SAME_LAG: i64 = 50;
/// Silence after a line counts up to this many frames (3 s).
const MAX_GAP: i64 = 300;
const UNIT: f64 = 1_000.0;

/// Prefix sums of the reference centred on its mean: a frame scores `1 - p` with speech and
/// `-p` without, p being the share of speech, so a line dropped at random scores zero.
pub struct Agreement {
    prefix: Vec<i64>,
}

impl Agreement {
    pub fn new(reference: &[bool]) -> Self {
        let share =
            reference.iter().filter(|flag| **flag).count() as f64 / reference.len().max(1) as f64;
        let (speech, silence) = (((1.0 - share) * UNIT) as i64, (-share * UNIT) as i64);
        let mut prefix = Vec::with_capacity(reference.len() + 1);
        prefix.push(0);
        let mut total = 0;
        for flag in reference {
            total += if *flag { speech } else { silence };
            prefix.push(total);
        }
        Self { prefix }
    }

    fn at(&self, frame: i64) -> i64 {
        let last = self.prefix.len() as i64 - 1;
        self.prefix[frame.clamp(0, last) as usize]
    }

    fn span(&self, start: i64, end: i64) -> i64 {
        self.at(end) - self.at(start)
    }
}

/// A line's frames `start..end` and the silence expected after it, until `quiet_until`.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    start: i64,
    end: i64,
    quiet_until: i64,
}

impl Line {
    /// Lines from frame spans in file order; the gap to the next line counts as silence.
    pub fn from_frames(frames: &[(i64, i64)]) -> Vec<Self> {
        frames
            .iter()
            .enumerate()
            .map(|(index, (start, end))| {
                let next = frames.get(index + 1).map_or(*end, |(next, _)| *next);
                Self {
                    start: *start,
                    end: *end,
                    quiet_until: next.clamp(*end, end + MAX_GAP),
                }
            })
            .collect()
    }

    pub fn start(&self) -> i64 {
        self.start
    }

    pub fn length(&self) -> i64 {
        self.end - self.start
    }

    /// Speech under the line and silence after it, with the line moved by `lag` frames.
    pub fn score(&self, agreement: &Agreement, lag: i64) -> i64 {
        agreement.span(self.start + lag, self.end + lag)
            - agreement.span(self.end + lag, self.quiet_until + lag)
    }
}

fn best(values: &[i64]) -> (usize, i64) {
    values
        .iter()
        .enumerate()
        .max_by_key(|(_, value)| **value)
        .map_or((0, 0), |(state, value)| (state, *value))
}

/// The lag of each run of lines, as `(first line, lag)`; `global` is the single lag found by
/// correlation and sets the switching penalty.
pub fn segments(
    agreement: &Agreement,
    lines: &[Line],
    global: i64,
    window: i64,
) -> Vec<(usize, i64)> {
    let low = global - window;
    let states = (2 * window + 1) as usize;
    let Some(first) = lines.first() else {
        return Vec::new();
    };
    let at_global: i64 = lines.iter().map(|line| line.score(agreement, global)).sum();
    let penalty = (at_global / lines.len() as i64).max(1) * PENALTY_LINES;
    let mut values: Vec<i64> = (0..states)
        .map(|state| first.score(agreement, low + state as i64))
        .collect();
    let words = states.div_ceil(64);
    let mut switched = vec![0u64; words * lines.len()];
    let mut origins = vec![0usize; lines.len()];
    for (index, line) in lines.iter().enumerate().skip(1) {
        let (origin, top) = best(&values);
        origins[index] = origin;
        let jump = top - penalty;
        let row = &mut switched[index * words..(index + 1) * words];
        for (state, value) in values.iter_mut().enumerate() {
            if jump > *value {
                *value = jump;
                row[state / 64] |= 1 << (state % 64);
            }
            *value += line.score(agreement, low + state as i64);
        }
    }
    let mut state = best(&values).0;
    let mut path = vec![0usize; lines.len()];
    for index in (0..lines.len()).rev() {
        path[index] = state;
        if index > 0 && switched[index * words + state / 64] & (1 << (state % 64)) != 0 {
            state = origins[index];
        }
    }
    let lags: Vec<i64> = path.into_iter().map(|state| low + state as i64).collect();
    tidy(&lags)
}

/// Runs of `lags` with excursions removed: a run whose neighbours share one lag is noise
/// (a cut changes the offset for good), and neighbouring lags within [`SAME_LAG`] merge into
/// the lag of the longer run.
fn tidy(lags: &[i64]) -> Vec<(usize, i64)> {
    let mut runs: Vec<(usize, usize, i64)> = Vec::new();
    for (index, lag) in lags.iter().enumerate() {
        match runs.last_mut() {
            Some((_, length, last)) if *last == *lag => *length += 1,
            _ => runs.push((index, 1, *lag)),
        }
    }
    let mut index = 1;
    while index + 1 < runs.len() {
        if (runs[index - 1].2 - runs[index + 1].2).abs() <= SAME_LAG {
            let (_, length, _) = runs.remove(index);
            runs[index - 1].1 += length;
        } else {
            index += 1;
        }
    }
    let mut merged: Vec<(usize, usize, i64)> = Vec::new();
    for (first, length, lag) in runs {
        match merged.last_mut() {
            Some((_, total, kept)) if (*kept - lag).abs() <= SAME_LAG => {
                if length > *total {
                    *kept = lag;
                }
                *total += length;
            }
            _ => merged.push((first, length, lag)),
        }
    }
    merged
        .into_iter()
        .map(|(first, _, lag)| (first, lag))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_halfway_splits_the_lag() {
        let mut reference = vec![false; 20_000];
        let mut frames = Vec::new();
        for line in 0..80 {
            let start = 200 + line * 230;
            let end = start + 150;
            frames.push((start, end));
            let lag = if line < 40 { 120 } else { 520 };
            reference[(start + lag) as usize..(end + lag) as usize].fill(true);
        }
        let lines = Line::from_frames(&frames);
        let agreement = Agreement::new(&reference);
        assert_eq!(
            segments(&agreement, &lines, 120, 1_000),
            [(0, 120), (40, 520)]
        );
        reference[(frames[10].0 + 400) as usize..(frames[10].1 + 400) as usize].fill(true);
        let agreement = Agreement::new(&reference);
        assert_eq!(segments(&agreement, &lines, 120, 1_000).len(), 2);
    }

    #[test]
    fn excursions_and_jitter_collapse() {
        let mut lags = vec![-357; 30];
        lags.extend([17_886; 12]);
        lags.extend([-349; 40]);
        lags.extend([2_143; 50]);
        assert_eq!(tidy(&lags), [(0, -357), (82, 2_143)]);
    }
}
