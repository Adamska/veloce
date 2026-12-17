//! Lines timed one by one, as when every line of a file was moved by its own amount. Against
//! another subtitle track of the video, every line is paired with a line of that track: pairs
//! keep the file's order, each reference line serves once, and pairs are scored by how close
//! their starts and lengths are. Dynamic programming finds the best pairing.

use super::split::Line;

/// How far a line may move (8 s), in frames.
const WINDOW: i64 = 800;
/// A pair is worth this much, less its distance in start and in length: any pair within the
/// window beats leaving a line alone.
const PAIR: i64 = 3 * WINDOW;
/// The moves are only kept when the lines are scattered: half of them move at least this much
/// (0.5 s). Lines in sync only move by the noise of the reference.
const SCATTERED: i64 = 50;
/// Paired lines the drift left by the fit is measured on.
const TREND_SAMPLE: usize = 300;

/// Spans of `reference` where it is set: the lines of the reference track.
fn runs(reference: &[bool]) -> Vec<(i64, i64)> {
    let mut runs = Vec::new();
    let mut open = None;
    for (frame, flag) in reference.iter().chain([&false]).enumerate() {
        match (open, flag) {
            (None, true) => open = Some(frame as i64),
            (Some(start), false) => {
                runs.push((start, frame as i64));
                open = None;
            }
            _ => {}
        }
    }
    runs
}

/// A reference line a line may pair with: its index, the pair's score, and the best total
/// reached with it.
struct Offer {
    target: usize,
    score: i64,
    total: i64,
}

/// The move of each line, in frames, from where `lags` put it, pairing lines with the lines of
/// `reference`; `None` when the lines already sit where they belong. A first pairing shows
/// what drift the fit left, the second pairs again with that drift removed.
pub fn nudges(reference: &[bool], lines: &[Line], lags: &[i64]) -> Option<Vec<i64>> {
    let targets = runs(reference);
    let places: Vec<i64> = lines
        .iter()
        .zip(lags)
        .map(|(line, lag)| line.start() + lag)
        .collect();
    let first = pair(&targets, lines, &places);
    let (slope, intercept) = trend(&places, &first)?;
    let corrected: Vec<i64> = places
        .iter()
        .map(|place| place + (intercept + slope * *place as f64).round() as i64)
        .collect();
    let moves: Vec<i64> = settle(&pair(&targets, lines, &corrected), &corrected)
        .into_iter()
        .zip(corrected.iter().zip(&places))
        .map(|(moved, (corrected, place))| moved + corrected - place)
        .collect();
    let mut sizes: Vec<i64> = moves.iter().map(|value| value.abs()).collect();
    let middle = sizes.len() / 2;
    let typical = *sizes.select_nth_unstable(middle).1;
    (typical >= SCATTERED).then_some(moves)
}

/// How far each line placed at `places` moves to the reference line it pairs with, if any.
fn pair(targets: &[(i64, i64)], lines: &[Line], places: &[i64]) -> Vec<Option<i64>> {
    // `best[j]`: the best total of the lines so far, paired with reference lines before `j`.
    let mut best = vec![0i64; targets.len() + 1];
    let mut offers: Vec<Vec<Offer>> = Vec::with_capacity(lines.len());
    for (line, place) in lines.iter().zip(places) {
        let first = targets.partition_point(|(start, _)| *start < place - WINDOW);
        let last = targets.partition_point(|(start, _)| *start <= place + WINDOW);
        let offered: Vec<Offer> = (first..last)
            .map(|target| {
                let (start, end) = targets[target];
                let distance = (start - place).abs() + ((end - start) - line.length()).abs();
                let score = PAIR - distance;
                Offer {
                    target,
                    score,
                    total: best[target] + score,
                }
            })
            .collect();
        for offer in &offered {
            for slot in &mut best[offer.target + 1..] {
                if *slot >= offer.total {
                    break;
                }
                *slot = offer.total;
            }
        }
        offers.push(offered);
    }
    let (mut total, mut limit) = (best[targets.len()], targets.len());
    let mut paired = vec![None; lines.len()];
    for (index, offered) in offers.iter().enumerate().rev() {
        let taken = offered
            .iter()
            .rev()
            .find(|offer| offer.target < limit && offer.total == total);
        if let Some(offer) = taken {
            paired[index] = Some(targets[offer.target].0 - places[index]);
            total -= offer.score;
            limit = offer.target;
        }
    }
    paired
}

/// The straight line through the moves of paired lines against their places, as slope and
/// intercept: the median of the slopes between a sample of them (robust to wrong pairs).
fn trend(places: &[i64], paired: &[Option<i64>]) -> Option<(f64, f64)> {
    let points: Vec<(f64, f64)> = places
        .iter()
        .zip(paired)
        .filter_map(|(place, moved)| moved.map(|amount| (*place as f64, amount as f64)))
        .collect();
    let stride = points.len().div_ceil(TREND_SAMPLE).max(1);
    let sample: Vec<(f64, f64)> = points.iter().step_by(stride).copied().collect();
    let mut slopes: Vec<f64> = sample
        .iter()
        .enumerate()
        .flat_map(|(index, (x, y))| {
            sample[index + 1..]
                .iter()
                .filter(move |(later, _)| later > x)
                .map(move |(later, other)| (other - y) / (later - x))
        })
        .collect();
    let slope = median(&mut slopes)?;
    let mut intercepts: Vec<f64> = points.iter().map(|(x, y)| y - slope * x).collect();
    Some((slope, median(&mut intercepts)?))
}

fn median(values: &mut [f64]) -> Option<f64> {
    let middle = values.len() / 2;
    (!values.is_empty()).then(|| *values.select_nth_unstable_by(middle, f64::total_cmp).1)
}

/// Moves for the lines left unpaired: none, unless that leaves them out of order with the
/// lines around them.
fn settle(paired: &[Option<i64>], places: &[i64]) -> Vec<i64> {
    let mut moves = Vec::with_capacity(paired.len());
    let mut floor = i64::MIN;
    for (index, (moved, place)) in paired.iter().zip(places).enumerate() {
        let shift = moved.unwrap_or_else(|| {
            let ceiling = paired[index..]
                .iter()
                .zip(&places[index..])
                .find_map(|(moved, place)| moved.map(|amount| place + amount))
                .unwrap_or(i64::MAX);
            (*place).clamp(floor, ceiling.max(floor)) - place
        });
        floor = place + shift;
        moves.push(shift);
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialogue(jitter: impl Fn(i64) -> i64) -> (Vec<bool>, Vec<(i64, i64)>) {
        let mut reference = vec![false; 60_000];
        let mut frames = Vec::new();
        for line in 0..150 {
            let start = 1_000 + line * 350 + (line * line * 37) % 120;
            let length = 120 + (line * 53) % 150;
            reference[start as usize..(start + length) as usize].fill(true);
            let noise = (line * 31) % 61 - 30;
            frames.push((start + jitter(line), start + length + jitter(line) + noise));
        }
        (reference, frames)
    }

    #[test]
    fn scattered_lines_return_to_their_reference_lines() {
        let jitter = |line: i64| (line * 7_919 % 801) - 400;
        let (reference, frames) = dialogue(jitter);
        let lines = Line::from_frames(&frames);
        let moves = nudges(&reference, &lines, &vec![0; lines.len()]).expect("scattered");
        let exact = (0..lines.len())
            .filter(|line| moves[*line] + jitter(*line as i64) == 0)
            .count();
        assert!(exact * 20 >= lines.len() * 19, "{exact} of {}", lines.len());
    }

    #[test]
    fn lines_in_sync_stay_put() {
        let (reference, frames) = dialogue(|line| line % 3 - 1);
        let lines = Line::from_frames(&frames);
        assert_eq!(nudges(&reference, &lines, &vec![0; lines.len()]), None);
    }
}
