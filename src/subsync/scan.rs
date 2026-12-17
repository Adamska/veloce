//! Reads a video once, audio and text subtitles only, to build the references subtitles are
//! synchronized against.

use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Context as _, Result, bail};
use ffmpeg_next as ffmpeg;

use super::{
    language,
    speech::{ANALYSIS_RATE, SpeechDetector},
};
use crate::{
    engine::{
        audio_decoder::AudioDecoder,
        demuxer::Demuxer,
        subtitle_decoder::{SubtitleDecoder, is_text_codec},
    },
    media::{Micros, SourceEvent},
};

/// What the video says about its own timing.
#[derive(Clone, Debug, Default)]
pub struct Reference {
    /// One flag per frame of analysis: true where someone speaks.
    pub speech: Vec<bool>,
    /// Line times of each text subtitle track muxed into the video, by track number.
    pub embedded: Vec<Vec<(Micros, Micros)>>,
    /// The language each subtitle track declares, by track number.
    pub languages: Vec<Option<String>>,
}

impl Reference {
    fn tracks(&self, language: Option<&str>) -> impl Iterator<Item = &Vec<(Micros, Micros)>> {
        self.embedded
            .iter()
            .enumerate()
            .filter(move |(index, _)| {
                language.is_none()
                    || self.languages.get(*index).and_then(Option::as_deref) == language
            })
            .map(|(_, track)| track)
            .filter(|track| track.len() >= 30)
    }

    /// The embedded track to time `lines` lines written in `language` against: among those
    /// with enough lines, one in that language if any, with the closest number of lines,
    /// likely cut the same way.
    pub fn embedded_for(
        &self,
        lines: usize,
        language: Option<&str>,
    ) -> Option<&[(Micros, Micros)]> {
        let closest = |language| {
            self.tracks(language)
                .filter(|track| track.len() * 2 >= lines)
                .min_by_key(|track| track.len().abs_diff(lines))
                .map(Vec::as_slice)
        };
        language
            .and_then(|language| closest(Some(language)))
            .or_else(|| closest(None))
    }

    /// The fullest embedded track in `language`.
    pub fn embedded_in(&self, language: &str) -> Option<&[(Micros, Micros)]> {
        self.tracks(Some(language))
            .max_by_key(|track| track.len())
            .map(Vec::as_slice)
    }
}

/// Decodes the audio of `audio_track` (or the default one) and every text subtitle track, and
/// keeps the audio at [`ANALYSIS_RATE`] if `record` is set. Returns early with an error once
/// `cancelled` is set.
pub fn scan(
    location: &str,
    audio_track: Option<usize>,
    record: bool,
    cancelled: Arc<AtomicBool>,
) -> Result<(Reference, Vec<i16>)> {
    let interrupt = cancelled.clone();
    let mut demuxer = Demuxer::open(location, move || interrupt.load(Ordering::Relaxed))?;
    let start_offset = demuxer.start_offset;
    let audio_index = audio_track
        .or(demuxer.default_audio)
        .and_then(|track| demuxer.audio_streams.get(track).copied());
    let mut audio = match audio_index.and_then(|index| demuxer.stream(index)) {
        Some(stream) => Some(AudioDecoder::open(&stream, start_offset, ANALYSIS_RATE)?),
        None => None,
    };
    let mut subtitles = Vec::new();
    let mut languages = Vec::new();
    for (track, index) in demuxer.subtitle_streams.clone().into_iter().enumerate() {
        let Some(stream) = demuxer.stream(index) else {
            languages.push(None);
            continue;
        };
        languages.push(stream.metadata().get("language").map(language::canonical));
        if is_text_codec(stream.parameters().id()) {
            match SubtitleDecoder::open(&stream, track, start_offset) {
                Ok(decoder) => subtitles.push(decoder),
                Err(error) => log::warn!("subtitle track {track} skipped by the sync: {error:#}"),
            }
        }
    }
    if audio.is_none() && subtitles.is_empty() {
        bail!("the video has neither audio nor text subtitles to synchronize against");
    }
    let mut keep: Vec<usize> = subtitles
        .iter()
        .map(|decoder| decoder.stream_index)
        .collect();
    keep.extend(audio_index);
    demuxer.keep_only(&keep);

    let mut detector = SpeechDetector::new(record);
    let mut embedded = vec![Vec::new(); demuxer.subtitle_streams.len()];
    let mut packet = ffmpeg::Packet::empty();
    let mut events = VecDeque::new();
    loop {
        if cancelled.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        if !demuxer.read(&mut packet).context("cannot read the video")? {
            break;
        }
        let stream = packet.stream();
        let decoded = if Some(stream) == audio_index {
            audio
                .as_mut()
                .map_or(Ok(()), |decoder| decoder.send(&packet, &mut events))
        } else {
            subtitles
                .iter_mut()
                .find(|decoder| decoder.stream_index == stream)
                .map_or(Ok(()), |decoder| decoder.decode(&packet, &mut events))
        };
        if let Err(error) = decoded {
            log::debug!("packet of stream {stream} skipped by the sync: {error:#}");
        }
        drain(&mut events, &mut detector, &mut embedded);
    }
    if let Some(decoder) = audio.as_mut() {
        decoder.drain(&mut events)?;
        drain(&mut events, &mut detector, &mut embedded);
    }
    for track in &mut embedded {
        track.sort_unstable();
        track.dedup();
    }
    let (speech, recording) = detector.finish();
    Ok((
        Reference {
            speech,
            embedded,
            languages,
        },
        recording,
    ))
}

fn drain(
    events: &mut VecDeque<SourceEvent>,
    detector: &mut SpeechDetector,
    embedded: &mut [Vec<(Micros, Micros)>],
) {
    for event in events.drain(..) {
        match event {
            SourceEvent::Audio(chunk) => detector.push(chunk.pts, &chunk.samples),
            SourceEvent::Subtitle(line) => {
                if let Some(track) = embedded.get_mut(line.track) {
                    track.push((line.start, line.end));
                }
            }
            _ => {}
        }
    }
}
