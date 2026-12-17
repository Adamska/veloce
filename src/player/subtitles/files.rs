//! Subtitle files the viewer brings in, by file name: loading a folder's candidates and
//! retiming a file once it has been synchronized.

use std::path::PathBuf;

use super::{External, SubtitleSelection, SubtitleState};
use crate::{
    media::Micros,
    subsync::Retiming,
    subtitles::{Cue, SubtitlePreference as Preference, SubtitleTrack},
};

impl SubtitleState {
    fn external_index(&self, name: &str) -> Option<usize> {
        self.external.iter().position(|entry| entry.name == name)
    }

    fn external_named(&self, name: &str) -> Option<&External> {
        self.external.iter().find(|entry| entry.name == name)
    }

    /// The file name of the subtitle file on screen, if one is.
    pub fn selected_external(&self) -> Option<String> {
        match self.selection? {
            SubtitleSelection::External(index) => Some(self.external.get(index)?.name.clone()),
            SubtitleSelection::Embedded(_) => None,
        }
    }

    pub fn shows_embedded(&self) -> bool {
        matches!(self.selection, Some(SubtitleSelection::Embedded(_)))
    }

    /// The lines of the file `name` as loaded, before any synchronization, in file order.
    pub fn original_cues(&self, name: &str) -> Option<Vec<Cue>> {
        Some(self.external_named(name)?.original.clone())
    }

    /// Line times of the file `name` as loaded, before any synchronization.
    pub fn original_lines(&self, name: &str) -> Option<Vec<(Micros, Micros)>> {
        let entry = self.external_named(name)?;
        Some(
            entry
                .original
                .iter()
                .map(|cue| (cue.start, cue.end))
                .collect(),
        )
    }

    /// Moves the lines of the file `name` as `retiming` says. False when it is no longer loaded.
    pub fn retime(&mut self, name: &str, retiming: &Retiming) -> bool {
        let Some(index) = self.external_index(name) else {
            return false;
        };
        let entry = &mut self.external[index];
        entry.track = SubtitleTrack::from_cues(retiming.apply(&entry.original));
        true
    }

    pub fn select_external(&mut self, name: &str) {
        if let Some(index) = self.external_index(name) {
            self.select(Some(SubtitleSelection::External(index)));
        }
    }

    /// Among the files `names`, the one in the language chosen before, if any matches it.
    pub fn preferred(&self, names: &[String]) -> Option<String> {
        let Preference::Track(wanted) = &self.preference else {
            return None;
        };
        let candidates: Vec<_> = names
            .iter()
            .filter_map(|name| Some(self.external_named(name)?.signature.clone()))
            .collect();
        wanted
            .best_match(&candidates)
            .and_then(|index| names.get(index).cloned())
    }

    /// Loads every file of `paths` and shows the one in the preferred language, or the first.
    /// Returns the names of the files loaded.
    pub fn load_candidates(&mut self, paths: &[PathBuf]) -> Vec<String> {
        let names: Vec<String> = paths
            .iter()
            .filter_map(|path| {
                self.add_external(path)
                    .map_err(|error| log::warn!("ignoring {}: {error:#}", path.display()))
                    .ok()
            })
            .collect();
        if let Some(name) = self.preferred(&names).or_else(|| names.first().cloned()) {
            self.select_external(&name);
        }
        names
    }
}
