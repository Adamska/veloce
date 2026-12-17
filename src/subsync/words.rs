//! Lines placed by their words: the text of every line is found in a transcript of the
//! dialogue, and a line starts where its words were said. Lines whose words were not heard
//! (songs, mumbling, misrecognized names) keep the move of the lines around them.

use super::{FRAME, Method, Retiming, Segment, SyncOutcome, matching};
use crate::{media::Micros, subtitles::Cue};

/// A word of the transcript and when it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    pub text: String,
    pub start: Micros,
}

/// The words of a text, lowercase, without punctuation.
pub fn split(text: &str) -> impl Iterator<Item = (usize, String)> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(move |word| {
            (
                word.as_ptr() as usize - text.as_ptr() as usize,
                word.to_lowercase(),
            )
        })
}

/// Lines whose words give starts further apart than this are left alone (2 s).
const SPREAD: Micros = 2_000_000;
/// Whisper marks words about this late (measured against official subtitles, 0.2 s).
const LEAD: Micros = 200_000;
/// A word pair whose time difference strays this far (10 s) from that of the pairs around it
/// matched the same words said in another scene.
const STRAY: Micros = 10_000_000;
/// Pairs on each side that set the local time difference.
const NEIGHBOURS: usize = 100;

/// How far each line of `cues` (in file order) is from where `heard` has its words, for the
/// lines whose words were heard.
pub fn heard_offsets(cues: &[Cue], heard: &[Word]) -> Vec<Option<Micros>> {
    // Each written word: its line and how far into the line it comes, as a share of the text.
    let mut written: Vec<(String, usize, f64)> = Vec::new();
    for (line, cue) in cues.iter().enumerate() {
        let length = cue.text.len().max(1) as f64;
        written.extend(split(&cue.text).map(|(at, word)| (word, line, at as f64 / length)));
    }
    let a: Vec<&str> = written.iter().map(|(word, _, _)| word.as_str()).collect();
    let b: Vec<&str> = heard.iter().map(|word| word.text.as_str()).collect();
    // Each pair: the line, and how far the heard word is from where the line puts it.
    let pairs: Vec<(usize, Micros)> = matching::pairs(&a, &b)
        .into_iter()
        .map(|(i, j)| {
            let (_, line, share) = written[i];
            let cue = &cues[line];
            let into = (share * (cue.end - cue.start) as f64) as Micros;
            (line, heard[j].start - LEAD - into - cue.start)
        })
        .collect();
    // Each line's estimates, one per word heard, in the order of the line's words.
    let mut estimates: Vec<Vec<Micros>> = vec![Vec::new(); cues.len()];
    for (index, (line, offset)) in pairs.iter().enumerate() {
        let around =
            &pairs[index.saturating_sub(NEIGHBOURS)..(index + NEIGHBOURS + 1).min(pairs.len())];
        let mut offsets: Vec<Micros> = around.iter().map(|(_, offset)| *offset).collect();
        let middle = offsets.len() / 2;
        let typical = *offsets.select_nth_unstable(middle).1;
        if (offset - typical).abs() <= STRAY {
            estimates[*line].push(*offset);
        }
    }
    // The first word heard says best where the line starts; words heard far apart mean the
    // line was matched to the wrong place.
    estimates
        .iter()
        .map(|found| {
            let first = *found.first()?;
            let (low, high) = found.iter().fold((first, first), |(low, high), offset| {
                (low.min(*offset), high.max(*offset))
            });
            (high - low <= SPREAD).then_some(first)
        })
        .collect()
}

/// Every line of `cues` (in file order) moved to where `heard` has its words.
pub fn place(cues: &[Cue], heard: &[Word]) -> Option<SyncOutcome> {
    let offsets = heard_offsets(cues, heard);
    let placed = offsets.iter().flatten().count();
    if placed == 0 {
        return None;
    }
    let starts: Vec<Micros> = cues.iter().map(|cue| cue.start).collect();
    let nudges = fill(&offsets, &starts);
    let lines = cues.len();
    Some(SyncOutcome {
        retiming: Retiming {
            ratio: 1.0,
            segments: vec![Segment {
                first_cue: 0,
                offset: 0,
            }],
            nudges: nudges
                .into_iter()
                .map(|offset| offset / FRAME * FRAME)
                .collect(),
        },
        confidence: 20.0 * placed as f64 / lines as f64,
        method: Method::Words { placed, lines },
    })
}

/// Offsets for the lines without one, drawn between those of the nearest lines around them;
/// a line that would then leave its place between them goes halfway.
fn fill(offsets: &[Option<Micros>], starts: &[Micros]) -> Vec<Micros> {
    let known: Vec<(usize, Micros)> = offsets
        .iter()
        .enumerate()
        .filter_map(|(index, offset)| Some((index, (*offset)?)))
        .collect();
    (0..offsets.len())
        .map(|index| {
            let after = known.partition_point(|(at, _)| *at < index);
            match (
                after.checked_sub(1).map(|k| known[k]),
                known.get(after).copied(),
            ) {
                (_, Some((at, offset))) if at == index => offset,
                (Some((before, low)), Some((next, high))) => {
                    let share = (index - before) as f64 / (next - before) as f64;
                    let offset = low + ((high - low) as f64 * share) as Micros;
                    let (floor, ceiling) = (starts[before] + low, starts[next] + high);
                    let start = starts[index] + offset;
                    if floor < start && start < ceiling {
                        offset
                    } else {
                        floor / 2 + ceiling / 2 - starts[index]
                    }
                }
                (Some((_, offset)), None) | (None, Some((_, offset))) => offset,
                (None, None) => 0,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_land_on_their_words() {
        let text = [
            "Max. Max, can you hear me?",
            "Come on. Open your eyes.",
            "La la la.",
            "You're here. You're really here.",
            "Welcome home, kid.",
        ];
        let truth = [21_000_000, 23_500_000, 26_000_000, 30_000_000, 33_400_000];
        let cues: Vec<Cue> = text
            .iter()
            .zip(truth)
            .enumerate()
            .map(|(index, (text, start))| {
                let moved = start + [3, -4, 2, -1, 4][index] * 1_000_000;
                Cue {
                    start: moved,
                    end: moved + 1_500_000,
                    text: (*text).to_owned(),
                }
            })
            .collect();
        let mut heard = Vec::new();
        for (index, line) in text.iter().enumerate().filter(|(index, _)| *index != 2) {
            let words: Vec<String> = split(line).map(|(_, word)| word).collect();
            for (k, word) in words.iter().enumerate() {
                let start = truth[index] + LEAD + k as Micros * 1_500_000 / words.len() as Micros;
                heard.push(Word {
                    text: word.clone(),
                    start,
                });
            }
        }
        let outcome = place(&cues, &heard).expect("words in common");
        assert_eq!(
            outcome.method,
            Method::Words {
                placed: 4,
                lines: 5
            }
        );
        let placed = outcome.retiming.apply(&cues);
        for index in [0, 1, 3, 4] {
            assert!(
                (placed[index].start - truth[index]).abs() <= 150_000,
                "line {index}"
            );
        }
        let starts: Vec<Micros> = placed.iter().map(|cue| cue.start).collect();
        assert!(
            starts[1] < starts[2] && starts[2] < starts[3],
            "{starts:?} {:?}",
            outcome.retiming.nudges
        );
    }
}
