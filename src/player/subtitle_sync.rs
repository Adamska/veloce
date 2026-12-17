//! Synchronizes subtitle files in the background and applies the results as they come: the
//! timing pass first, then the word-by-word pass. The video is read once per file opened;
//! later requests reuse what that pass found and heard.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crossbeam_channel::{Receiver, TryRecvError};

use super::{
    DEMO_LOCATION, Player,
    sync_job::{Heard, Job, Report},
};
use crate::{engine::demuxer::is_network_location, subsync::candidates, subtitles::Cue};

struct Request {
    files: Vec<(String, Vec<Cue>)>,
    /// Pick the best of several files (a folder) rather than sync the one on screen.
    choose: bool,
    /// Where the files came from, searched for subtitles in other languages.
    folder: Option<PathBuf>,
}

struct Running {
    location: String,
    reports: Receiver<Report>,
    cancel: Arc<AtomicBool>,
    choose: bool,
}

#[derive(Default)]
pub struct SubtitleSync {
    heard: Option<(String, Arc<Heard>)>,
    running: Option<Running>,
    queued: Vec<Request>,
    /// Where the speech model is kept; without it, lines are timed but not heard.
    pub(super) models: Option<PathBuf>,
}

impl SubtitleSync {
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Stops the work for the previous file and forgets what it found.
    pub fn reset(&mut self) {
        if let Some(running) = self.running.take() {
            running.cancel.store(true, Ordering::Relaxed);
        }
        self.queued.clear();
        self.heard = None;
    }
}

impl Player {
    pub fn is_syncing_subtitles(&self) -> bool {
        self.subtitle_sync.is_running()
    }

    fn local_media(&self) -> Option<String> {
        let location = &self.session.as_ref()?.location;
        (location != DEMO_LOCATION && !is_network_location(location)).then(|| location.clone())
    }

    fn request_sync(&mut self, names: Vec<String>, choose: bool, folder: Option<PathBuf>) {
        if self.session.is_none() {
            return;
        }
        if self.local_media().is_none() {
            self.notify("Subtitle sync needs a video file on this computer");
            return;
        }
        let files: Vec<_> = names
            .into_iter()
            .filter_map(|name| Some((name.clone(), self.subtitles.original_cues(&name)?)))
            .filter(|(_, cues)| !cues.is_empty())
            .collect();
        if files.is_empty() {
            self.notify("These subtitles have no lines to sync");
            return;
        }
        self.subtitle_sync.queued.push(Request {
            files,
            choose,
            folder,
        });
        self.notify("Syncing subtitles…");
        self.start_sync();
    }

    fn start_sync(&mut self) {
        let Some(location) = self.local_media() else {
            return;
        };
        if self.subtitle_sync.running.is_some() || self.subtitle_sync.queued.is_empty() {
            return;
        }
        let request = self.subtitle_sync.queued.remove(0);
        let media = PathBuf::from(&location);
        let mut folders: Vec<PathBuf> = media.parent().map(Path::to_path_buf).into_iter().collect();
        folders.extend(request.folder);
        folders.extend(
            self.subtitle_folders
                .folder_for(&media)
                .map(Path::to_path_buf),
        );
        let cached = self.subtitle_sync.heard.as_ref();
        let job = Job {
            location: location.clone(),
            audio: self.audio_track(),
            cached: cached
                .filter(|(at, _)| *at == location)
                .map(|(_, h)| h.clone()),
            models: self.subtitle_sync.models.clone(),
            files: request.files,
            folders,
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let (sender, reports) = crossbeam_channel::unbounded();
        let flag = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("subtitle-sync".into())
            .spawn(move || job.run(flag, &sender));
        match spawned {
            Ok(_) => {
                self.subtitle_sync.running = Some(Running {
                    location,
                    reports,
                    cancel,
                    choose: request.choose,
                })
            }
            Err(error) => self.report_error(format!("Cannot sync subtitles: {error}")),
        }
    }

    /// Syncs the subtitle file on screen.
    pub(super) fn sync_selected_subtitles(&mut self) {
        match self.subtitles.selected_external() {
            Some(name) => self.request_sync(vec![name], false, None),
            None if self.subtitles.shows_embedded() => {
                self.notify("Subtitles inside the video are already timed to it")
            }
            None => self.notify("Load a subtitle file to sync"),
        }
    }

    pub(super) fn sync_subtitle_file(&mut self, name: String, folder: Option<PathBuf>) {
        self.request_sync(vec![name], false, folder);
    }

    /// Loads the subtitles of `folder` that belong to the open video, keeps the best synced
    /// one, and remembers the folder for the other videos next to this one.
    pub(super) fn load_subtitle_folder(&mut self, folder: PathBuf) {
        let Some(location) = self.local_media() else {
            self.notify("Open a video file first, then pick its subtitle folder");
            return;
        };
        let media = PathBuf::from(location);
        self.subtitle_folders.remember(&media, &folder);
        if !self.adopt_folder(&media, &folder) {
            self.notify(format!(
                "No subtitles for this video in {}",
                folder.display()
            ));
        }
    }

    /// Looks in the folder remembered for videos next to `media`.
    pub(super) fn adopt_remembered_folder(&mut self, media: &Path) {
        if let Some(folder) = self
            .subtitle_folders
            .folder_for(media)
            .map(Path::to_path_buf)
        {
            self.adopt_folder(media, &folder);
        }
    }

    fn adopt_folder(&mut self, media: &Path, folder: &Path) -> bool {
        let paths = candidates::matching(folder, media);
        log::info!(
            "{} subtitle files in {} match {}",
            paths.len(),
            folder.display(),
            media.display()
        );
        let names = self.subtitles.load_candidates(&paths);
        if names.is_empty() {
            return false;
        }
        self.request_sync(names, true, Some(folder.to_path_buf()));
        true
    }

    pub(super) fn poll_subtitle_sync(&mut self) {
        loop {
            let Some(running) = self.subtitle_sync.running.as_ref() else {
                return;
            };
            let current = self.local_media().as_deref() == Some(running.location.as_str());
            let (location, choose) = (running.location.clone(), running.choose);
            let report = match running.reports.try_recv() {
                Ok(report) => report,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {
                    self.subtitle_sync.running = None;
                    self.start_sync();
                    return;
                }
            };
            if !current {
                continue;
            }
            match report {
                Report::Learned(heard) => self.subtitle_sync.heard = Some((location, heard)),
                Report::Timed(outcomes) => self.apply_sync(outcomes, choose),
                Report::Placed(spoken, results) => self.apply_placed(&spoken, results, choose),
                Report::Notice(text) => self.notify(text),
                Report::Failed(error) => {
                    self.subtitle_sync.queued.clear();
                    self.report_error(format!("Cannot sync subtitles: {error}"));
                }
            }
        }
    }
}
