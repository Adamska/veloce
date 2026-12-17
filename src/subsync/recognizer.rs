//! Speech recognition with Whisper (whisper.cpp): which language the dialogue is spoken in and,
//! word by word, what is said and when. Audio comes from the scan, at 16 kHz.

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use anyhow::{Context as _, Result, bail};
use whisper_rs::{
    DtwMode, DtwModelPreset, FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters,
};

use super::{FRAME, language, speech::ANALYSIS_RATE, words::Word};
use crate::media::{MICROS_PER_SECOND, Micros};

/// Threads for the parts that run on the processor: playback keeps the rest.
const THREADS: usize = 4;
/// Audio transcribed in one call (5 min), cut in a pause so no word is split.
const CHUNK: usize = 5 * 60 * ANALYSIS_RATE as usize;
/// How far back from the end of a chunk a pause is looked for (30 s).
const PAUSE_SEARCH: usize = 30 * ANALYSIS_RATE as usize;
/// Windows of 30 s, Whisper's input, with the most speech that vote for the language.
const LANGUAGE_WINDOWS: usize = 3;
const WINDOW: usize = 30 * ANALYSIS_RATE as usize;
const SAMPLES_PER_FRAME: usize = (ANALYSIS_RATE as Micros * FRAME / MICROS_PER_SECOND) as usize;

/// Whether this processor runs the recognizer: portable x86-64 builds compile it for AVX2, FMA
/// and F16C, which older processors lack.
pub fn supported() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("avx2")
            && std::arch::is_x86_feature_detected!("fma")
            && std::arch::is_x86_feature_detected!("f16c")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        true
    }
}

pub struct Recognizer {
    context: WhisperContext,
}

fn samples(recording: &[i16]) -> Vec<f32> {
    recording
        .iter()
        .map(|sample| f32::from(*sample) / 32_768.0)
        .collect()
}

fn speaking(speech: &[bool], sample: usize) -> bool {
    speech.get(sample / SAMPLES_PER_FRAME) == Some(&true)
}

impl Recognizer {
    /// Loads a multilingual base model (word times come from its alignment heads).
    pub fn load(model: &Path) -> Result<Self> {
        whisper_rs::install_logging_hooks();
        let mut parameters = WhisperContextParameters::default();
        parameters.dtw_parameters.mode = DtwMode::ModelPreset {
            model_preset: DtwModelPreset::Base,
        };
        let path = model
            .to_str()
            .context("the model path is not valid UTF-8")?;
        let context = WhisperContext::new_with_params(path, parameters)
            .with_context(|| format!("cannot load the speech model {}", model.display()))?;
        Ok(Self { context })
    }

    /// The language spoken in the 30 s windows with the most speech, and how sure Whisper is.
    pub fn language(&self, recording: &[i16], speech: &[bool]) -> Result<(String, f32)> {
        let frames = WINDOW / SAMPLES_PER_FRAME;
        let mut windows: Vec<(usize, usize)> = speech
            .chunks(frames)
            .enumerate()
            .map(|(index, flags)| (flags.iter().filter(|flag| **flag).count(), index))
            .collect();
        windows.sort_unstable_by(|a, b| b.cmp(a));
        let mut state = self.context.create_state()?;
        let mut votes: Vec<f32> = Vec::new();
        for (_, index) in windows.into_iter().take(LANGUAGE_WINDOWS) {
            let start = index * WINDOW;
            let window =
                &recording[start.min(recording.len())..(start + WINDOW).min(recording.len())];
            if window.is_empty() {
                continue;
            }
            state.pcm_to_mel(&samples(window), THREADS)?;
            let (_, probabilities) = state.lang_detect(0, THREADS)?;
            votes.resize(probabilities.len(), 0.0);
            for (vote, probability) in votes.iter_mut().zip(probabilities) {
                *vote += probability;
            }
        }
        let (id, total) = votes
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
            .context("no speech to recognize a language in")?;
        let code = whisper_rs::get_lang_str(id as i32).context("unknown language")?;
        let windows = (votes.iter().sum::<f32>()).max(f32::EPSILON);
        Ok((language::canonical(code), total / windows))
    }

    /// Every word said in `language` (a Whisper code), with when it starts.
    pub fn transcribe(
        &self,
        recording: &[i16],
        speech: &[bool],
        language: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<Word>> {
        let mut state = self.context.create_state()?;
        let special = self.context.token_eot();
        let mut words = Vec::new();
        let mut start = 0;
        while start < recording.len() {
            if cancelled.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let mut end = (start + CHUNK).min(recording.len());
            if end < recording.len() {
                end = (end.saturating_sub(PAUSE_SEARCH)..end)
                    .rev()
                    .step_by(SAMPLES_PER_FRAME)
                    .find(|sample| !speaking(speech, *sample))
                    .unwrap_or(end);
            }
            let mut parameters = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
            parameters.set_n_threads(THREADS as i32);
            parameters.set_language(Some(language));
            parameters.set_token_timestamps(true);
            parameters.set_no_context(true);
            parameters.set_suppress_nst(true);
            parameters.set_print_progress(false);
            parameters.set_print_realtime(false);
            parameters.set_print_special(false);
            parameters.set_print_timestamps(false);
            state.full(parameters, &samples(&recording[start..end]))?;
            let offset = start as Micros * MICROS_PER_SECOND / ANALYSIS_RATE as Micros;
            for segment in state.as_iter() {
                let mut current: Option<(String, Micros)> = None;
                for index in 0..segment.n_tokens() {
                    let Some(token) = segment.get_token(index) else {
                        continue;
                    };
                    if token.token_id() >= special {
                        continue;
                    }
                    let Ok(text) = token.to_str_lossy() else {
                        continue;
                    };
                    let data = token.token_data();
                    let at = if data.t_dtw >= 0 { data.t_dtw } else { data.t0 };
                    let at = offset + at * 10_000;
                    match &mut current {
                        Some((word, _)) if !text.starts_with(' ') => word.push_str(&text),
                        _ => {
                            flush(&mut words, current.take());
                            current = Some((text.into_owned(), at));
                        }
                    }
                }
                flush(&mut words, current);
            }
            start = end.max(start + 1);
        }
        Ok(words)
    }
}

fn flush(words: &mut Vec<Word>, finished: Option<(String, Micros)>) {
    if let Some((text, start)) = finished {
        words.extend(super::words::split(&text).map(|(_, text)| Word { text, start }));
    }
}
