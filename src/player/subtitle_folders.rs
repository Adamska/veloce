//! Remembers which subtitle folder goes with which video folder, so the next episode of a
//! series picks its subtitles from the same place.

use std::path::{Path, PathBuf};

const MAX_ENTRIES: usize = 100;

/// Pairs of (video folder, subtitle folder), newest first. In memory unless given a store.
#[derive(Default)]
pub struct SubtitleFolders {
    entries: Vec<(PathBuf, PathBuf)>,
    store: Option<PathBuf>,
}

fn storable(path: &Path) -> bool {
    !path.to_string_lossy().contains(['\n', '\t'])
}

impl SubtitleFolders {
    pub fn persistent(store: PathBuf) -> Self {
        let entries = std::fs::read_to_string(&store)
            .map(|text| {
                text.lines()
                    .filter_map(|line| {
                        let (media, subtitles) = line.split_once('\t')?;
                        Some((PathBuf::from(media), PathBuf::from(subtitles)))
                    })
                    .take(MAX_ENTRIES)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            entries,
            store: Some(store),
        }
    }

    /// The subtitle folder chosen for videos in the folder of `media`.
    pub fn folder_for(&self, media: &Path) -> Option<&Path> {
        let directory = media.parent()?;
        self.entries
            .iter()
            .find(|(videos, _)| videos == directory)
            .map(|(_, subtitles)| subtitles.as_path())
    }

    pub fn remember(&mut self, media: &Path, subtitles: &Path) {
        let Some(directory) = media.parent().filter(|directory| storable(directory)) else {
            return;
        };
        if !storable(subtitles) {
            return;
        }
        self.entries.retain(|(videos, _)| videos != directory);
        self.entries
            .insert(0, (directory.to_path_buf(), subtitles.to_path_buf()));
        self.entries.truncate(MAX_ENTRIES);
        self.save();
    }

    fn save(&self) {
        let Some(store) = &self.store else {
            return;
        };
        let text: String = self
            .entries
            .iter()
            .map(|(videos, subtitles)| format!("{}\t{}\n", videos.display(), subtitles.display()))
            .collect();
        let written = store
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(store, text));
        if let Err(error) = written {
            log::warn!(
                "cannot save subtitle folders to {}: {error}",
                store.display()
            );
        }
    }
}
