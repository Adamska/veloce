//! The background work of a subtitle sync. The video is read once; the timing pass is
//! reported at once, then, with speech recognition, the language of the dialogue is checked
//! and lines are placed word by word or through subtitles in the spoken language.
#![cfg_attr(not(feature = "transcribe"), allow(dead_code))]

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use anyhow::Result;
use crossbeam_channel::Sender;

use crate::{
    subsync::{
        SyncOutcome,
        bridge::{self, Kept, Subtitle},
        candidates,
        scan::{self, Reference},
        words::Word,
    },
    subtitles::{Cue, parser},
};

/// What a video says about its timing and dialogue, kept for later requests.
#[derive(Clone, Default)]
pub(super) struct Heard {
    pub reference: Reference,
    /// The language of the dialogue, once recognized.
    pub spoken: Option<String>,
    /// The words of the dialogue, once transcribed.
    pub words: Option<Arc<Vec<Word>>>,
}

pub(super) enum Report {
    Learned(Arc<Heard>),
    /// The timing pass, one outcome per file.
    Timed(Vec<(String, Option<SyncOutcome>)>),
    /// The word-by-word pass, for the language spoken.
    Placed(String, Vec<(String, Result<SyncOutcome, Kept>)>),
    Notice(String),
    Failed(String),
}

pub(super) struct Job {
    pub location: String,
    pub audio: Option<usize>,
    pub cached: Option<Arc<Heard>>,
    /// Where the speech model lives; `None` turns speech recognition off.
    pub models: Option<PathBuf>,
    pub files: Vec<(String, Vec<Cue>)>,
    /// Folders whose subtitles for this video may bridge languages.
    pub folders: Vec<PathBuf>,
}

/// Subtitle files for `media` in `folders` that are not among `loaded`, by file name.
fn siblings(media: &Path, folders: &[PathBuf], loaded: &HashSet<String>) -> Vec<Subtitle> {
    let mut seen = HashSet::new();
    folders
        .iter()
        .flat_map(|folder| candidates::matching(folder, media))
        .filter(|path| seen.insert(path.clone()))
        .filter_map(|path| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            if loaded.contains(&name) {
                return None;
            }
            Some(Subtitle::new(name, parser::parse_file(&path).ok()?))
        })
        .collect()
}

impl Job {
    pub fn run(self, cancel: Arc<AtomicBool>, report: &Sender<Report>) {
        let send = |message| {
            let _ = report.send(message);
        };
        #[cfg(feature = "transcribe")]
        let recognizing = self.models.is_some() && crate::subsync::recognizer::supported();
        #[cfg(not(feature = "transcribe"))]
        let recognizing = false;
        let (mut heard, mut recording) = match self.cached.clone() {
            Some(heard) => ((*heard).clone(), Vec::new()),
            None => match scan::scan(&self.location, self.audio, recognizing, cancel.clone()) {
                Ok((reference, recording)) => (
                    Heard {
                        reference,
                        ..Heard::default()
                    },
                    recording,
                ),
                Err(error) => return send(Report::Failed(format!("{error:#}"))),
            },
        };
        send(Report::Learned(Arc::new(heard.clone())));
        let subtitles: Vec<Subtitle> = self
            .files
            .iter()
            .map(|(name, cues)| Subtitle::new(name.clone(), cues.clone()))
            .collect();
        let timed: Vec<Option<SyncOutcome>> = subtitles
            .iter()
            .map(|subtitle| bridge::by_timing(&heard.reference, subtitle))
            .collect();
        let names = subtitles.iter().map(|subtitle| subtitle.name.clone());
        send(Report::Timed(names.zip(timed.iter().cloned()).collect()));
        if !recognizing {
            return;
        }
        let result = self.listen(
            &mut heard,
            &mut recording,
            &subtitles,
            &timed,
            &cancel,
            &send,
        );
        if let Err(error) = result {
            log::warn!("word-by-word subtitle sync skipped: {error:#}");
        }
    }

    #[cfg(not(feature = "transcribe"))]
    fn listen(
        &self,
        _: &mut Heard,
        _: &mut Vec<i16>,
        _: &[Subtitle],
        _: &[Option<SyncOutcome>],
        _: &Arc<AtomicBool>,
        _: &dyn Fn(Report),
    ) -> Result<()> {
        Ok(())
    }

    /// The language check and the word-by-word pass.
    #[cfg(feature = "transcribe")]
    fn listen(
        &self,
        heard: &mut Heard,
        recording: &mut Vec<i16>,
        subtitles: &[Subtitle],
        timed: &[Option<SyncOutcome>],
        cancel: &Arc<AtomicBool>,
        send: &dyn Fn(Report),
    ) -> Result<()> {
        use crate::subsync::{model, recognizer::Recognizer};

        let Some(models) = &self.models else {
            return Ok(());
        };
        if !model::is_ready(models) {
            send(Report::Notice(format!(
                "Downloading the speech model ({})…",
                model::SIZE
            )));
        }
        let recognizer = Recognizer::load(&model::fetch(models, cancel)?)?;
        let record = |recording: &mut Vec<i16>| -> Result<()> {
            if recording.is_empty() {
                *recording = scan::scan(&self.location, self.audio, true, cancel.clone())?.1;
            }
            Ok(())
        };
        if heard.spoken.is_none() {
            record(recording)?;
            let (spoken, certainty) = recognizer.language(recording, &heard.reference.speech)?;
            log::info!("dialogue language: {spoken} ({certainty:.2})");
            heard.spoken = Some(spoken);
            send(Report::Learned(Arc::new(heard.clone())));
        }
        let Some(spoken) = heard.spoken.clone() else {
            return Ok(());
        };
        let loaded: HashSet<String> = subtitles.iter().map(|s| s.name.clone()).collect();
        let media = PathBuf::from(&self.location);
        let siblings: Vec<Subtitle> = siblings(&media, &self.folders, &loaded)
            .into_iter()
            .filter(|sibling| sibling.language.as_deref() == Some(spoken.as_str()))
            .collect();
        let needed = bridge::needs_words(&heard.reference, &spoken, subtitles, &siblings);
        if needed && heard.words.is_none() {
            record(recording)?;
            send(Report::Notice(
                "Listening to the dialogue to place every line…".into(),
            ));
            let words =
                recognizer.transcribe(recording, &heard.reference.speech, &spoken, cancel)?;
            log::info!("transcribed {} words", words.len());
            heard.words = Some(Arc::new(words));
            send(Report::Learned(Arc::new(heard.clone())));
        }
        let words = heard.words.as_deref().map_or(&[][..], Vec::as_slice);
        let placed = bridge::by_words(
            &heard.reference,
            &spoken,
            words,
            subtitles,
            timed,
            &siblings,
        );
        send(Report::Placed(spoken, placed));
        Ok(())
    }
}
