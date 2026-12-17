//! Pairs equal words of two long texts in order, as the words of subtitle lines and of a
//! transcript of the same dialogue. Runs of three words found once in each text anchor the
//! match (the longest chain of anchors in order on both sides is kept); the words between two
//! anchors are then matched by longest common subsequence.

use std::collections::HashMap;

/// Words matched before the first anchor and after the last one, at most, on each side.
const EDGE: usize = 400;
/// Larger gaps between anchors are left unmatched rather than compared word by word.
const MAX_CELLS: usize = 400_000;

type Gram<'a> = (&'a str, &'a str, &'a str);

/// Where each run of three words starts, for the runs found exactly once.
fn unique_grams<'a>(words: &[&'a str]) -> HashMap<Gram<'a>, usize> {
    let mut seen: HashMap<Gram<'a>, Option<usize>> = HashMap::new();
    for (index, window) in words.windows(3).enumerate() {
        seen.entry((window[0], window[1], window[2]))
            .and_modify(|first| *first = None)
            .or_insert(Some(index));
    }
    seen.into_iter()
        .filter_map(|(gram, index)| Some((gram, index?)))
        .collect()
}

/// The longest chain of `pairs` (sorted by first index) whose second index also increases.
fn longest_chain(pairs: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut tails: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = vec![None; pairs.len()];
    for (index, (_, second)) in pairs.iter().enumerate() {
        let slot = tails.partition_point(|tail| pairs[*tail].1 < *second);
        before[index] = slot.checked_sub(1).map(|previous| tails[previous]);
        if slot == tails.len() {
            tails.push(index);
        } else {
            tails[slot] = index;
        }
    }
    let mut chain = Vec::new();
    let mut cursor = tails.last().copied();
    while let Some(index) = cursor {
        chain.push(pairs[index]);
        cursor = before[index];
    }
    chain.reverse();
    chain
}

/// Equal words of `a` and `b`, which start at `a_from` and `b_from` in the whole texts, in
/// order, as indices in the whole texts.
fn common(a: &[&str], b: &[&str], a_from: usize, b_from: usize) -> Vec<(usize, usize)> {
    let (rows, columns) = (a.len() + 1, b.len() + 1);
    if a.is_empty() || b.is_empty() || rows * columns > MAX_CELLS {
        return Vec::new();
    }
    let mut lengths = vec![0u32; rows * columns];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lengths[i * columns + j] = if a[i] == b[j] {
                lengths[(i + 1) * columns + j + 1] + 1
            } else {
                lengths[(i + 1) * columns + j].max(lengths[i * columns + j + 1])
            };
        }
    }
    let (mut i, mut j, mut found) = (0, 0, Vec::new());
    while i < a.len() && j < b.len() {
        if a[i] == b[j] {
            found.push((a_from + i, b_from + j));
            (i, j) = (i + 1, j + 1);
        } else if lengths[(i + 1) * columns + j] >= lengths[i * columns + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    found
}

/// Index pairs of equal words of `a` and `b`, increasing in both.
pub fn pairs(a: &[&str], b: &[&str]) -> Vec<(usize, usize)> {
    let in_b = unique_grams(b);
    let mut anchors: Vec<(usize, usize)> = unique_grams(a)
        .into_iter()
        .filter_map(|(gram, i)| Some((i, *in_b.get(&gram)?)))
        .collect();
    anchors.sort_unstable();
    let mut skeleton: Vec<(usize, usize)> = Vec::new();
    for (i, j) in longest_chain(&anchors) {
        for step in 0..3 {
            let pair = (i + step, j + step);
            if skeleton
                .last()
                .is_none_or(|last| last.0 < pair.0 && last.1 < pair.1)
            {
                skeleton.push(pair);
            }
        }
    }
    let Some((&first, &last)) = skeleton.first().zip(skeleton.last()) else {
        return common(a, b, 0, 0);
    };
    let (a_head, b_head) = (first.0.saturating_sub(EDGE), first.1.saturating_sub(EDGE));
    let mut matched = common(&a[a_head..first.0], &b[b_head..first.1], a_head, b_head);
    for (index, pair) in skeleton.iter().enumerate() {
        matched.push(*pair);
        let next = skeleton.get(index + 1).copied().unwrap_or((
            (last.0 + 1 + EDGE).min(a.len()),
            (last.1 + 1 + EDGE).min(b.len()),
        ));
        let (a_gap, b_gap) = (&a[pair.0 + 1..next.0], &b[pair.1 + 1..next.1]);
        matched.extend(common(a_gap, b_gap, pair.0 + 1, pair.1 + 1));
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_words_pair_in_order() {
        let said = "yes max yes come on open your eyes can you hear me max you are here \
                    really here welcome home kid you took your sweet time";
        let written = "max can you hear me max come on open your eyes yes yes you are \
                       really here welcome home kid took your sweet time didn't you";
        let (a, b): (Vec<&str>, Vec<&str>) =
            (written.split(' ').collect(), said.split(' ').collect());
        let found = pairs(&a, &b);
        assert!(found.windows(2).all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
        assert!(found.iter().all(|(i, j)| a[*i] == b[*j]));
        assert_eq!(found.len(), 17, "the longest common subsequence");
        let welcome = a.iter().position(|word| *word == "welcome");
        let heard = b.iter().position(|word| *word == "welcome");
        assert!(found.contains(&(welcome.unwrap_or(0), heard.unwrap_or(0))));
    }
}
