//! Finds, in a folder of subtitles, the files that belong to the video being played: the same
//! episode (`S01E02`, `1x02`) for a series, otherwise a name sharing most of its words.

use std::path::{Path, PathBuf};

use crate::subtitles::SubtitleFormat;

const MAX_FILES: usize = 2_000;
const MIN_SIMILARITY: f64 = 0.5;

fn digits(text: &[u8], from: usize, most: usize) -> Option<(u32, usize)> {
    let count = text[from..]
        .iter()
        .take(most + 1)
        .take_while(|c| c.is_ascii_digit())
        .count();
    if count == 0 || count > most {
        return None;
    }
    let value = std::str::from_utf8(&text[from..from + count])
        .ok()?
        .parse()
        .ok()?;
    Some((value, from + count))
}

/// Season and episode written as `S01E02` or `1x02` anywhere in `name`.
pub fn episode_tag(name: &str) -> Option<(u32, u32)> {
    let text = name.to_ascii_lowercase().into_bytes();
    let boundary = |index: usize| index == 0 || !text[index - 1].is_ascii_alphanumeric();
    let ends = |index: usize| text.get(index).is_none_or(|c| !c.is_ascii_digit());
    for start in 0..text.len() {
        if text[start] == b's'
            && boundary(start)
            && let Some((season, next)) = digits(&text, start + 1, 2)
            && text.get(next) == Some(&b'e')
            && let Some((episode, end)) = digits(&text, next + 1, 3)
            && ends(end)
        {
            return Some((season, episode));
        }
        if text[start].is_ascii_digit()
            && boundary(start)
            && let Some((season, next)) = digits(&text, start, 2)
            && text.get(next) == Some(&b'x')
            && let Some((episode, end)) = digits(&text, next + 1, 3)
            && end - next > 2
            && ends(end)
        {
            return Some((season, episode));
        }
    }
    None
}

/// Words of a title: letters only, three or more, plus four-digit years.
fn words(name: &str) -> Vec<String> {
    let mut words: Vec<String> = name
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| {
            let letters = word.chars().all(char::is_alphabetic) && word.chars().count() >= 3;
            letters || (word.len() == 4 && word.chars().all(|c| c.is_ascii_digit()))
        })
        .map(str::to_owned)
        .collect();
    words.sort();
    words.dedup();
    words
}

fn similarity(a: &[String], b: &[String]) -> f64 {
    let shared = a.iter().filter(|word| b.contains(word)).count();
    shared as f64 / a.len().min(b.len()).max(1) as f64
}

fn is_subtitle(path: &Path) -> bool {
    path.is_file() && SubtitleFormat::from_path(path).is_some()
}

/// Subtitle files in `folder` and its direct subfolders, sorted.
pub fn subtitle_files(folder: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![(folder.to_path_buf(), 0)];
    while let Some((directory, depth)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if path.is_dir() && depth < 2 {
                pending.push((path, depth + 1));
            } else if is_subtitle(&path) && files.len() < MAX_FILES {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn name_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The files of `folder` made for `media`. A lone subtitle in the folder is always kept.
pub fn matching(folder: &Path, media: &Path) -> Vec<PathBuf> {
    let files = subtitle_files(folder);
    let parent = |path: &Path| path.parent().map(name_of).unwrap_or_default();
    let media_name = name_of(media);
    let matches: Vec<PathBuf> = match episode_tag(&media_name) {
        Some(tag) => files
            .iter()
            .filter(|path| {
                let own = episode_tag(&name_of(path));
                own == Some(tag) || (own.is_none() && episode_tag(&parent(path)) == Some(tag))
            })
            .cloned()
            .collect(),
        None => {
            let wanted = words(&media_name);
            files
                .iter()
                .filter(|path| {
                    let own = words(&name_of(path));
                    let named = if own.is_empty() {
                        words(&parent(path))
                    } else {
                        own
                    };
                    similarity(&wanted, &named) >= MIN_SIMILARITY
                })
                .cloned()
                .collect()
        }
    };
    if matches.is_empty() && files.len() == 1 {
        return files;
    }
    matches
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_tags_are_read_in_common_spellings() {
        assert_eq!(episode_tag("Show - S05E06 - Chapter Six"), Some((5, 6)));
        assert_eq!(episode_tag("show.s1e12.1080p"), Some((1, 12)));
        assert_eq!(episode_tag("Show 2x05 Title"), Some((2, 5)));
        assert_eq!(episode_tag("Movie.1920x1080.x264"), None);
        assert_eq!(episode_tag("Movie 2019 BluRay"), None);
        assert_eq!(episode_tag("Classes S01E120"), Some((1, 120)));
    }

    #[test]
    fn titles_match_on_shared_words() {
        let media = words("It's.a.Wonderful.Life.1946.720p.BluRay.x264");
        let subtitle = words("Its A Wonderful Life (1946) French");
        let other = words("Night.of.the.Living.Dead.1968.WEB-DL.1080p");
        assert!(similarity(&media, &subtitle) >= MIN_SIMILARITY);
        assert!(similarity(&media, &other) < MIN_SIMILARITY);
    }
}
