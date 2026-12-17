//! Measures automatic subtitle synchronization on a real video and a subtitle file assumed to
//! be in sync: the subtitle is first distorted on purpose, then synchronized, and the result is
//! compared with the original timing.
//!
//! SUBTITLE is a file, or `@N` for the video's own text subtitle track N.
//!
//! `cargo run --release --example subsync -- VIDEO SUBTITLE [--shift S] [--ratio R]
//! [--cut-at S --cut-shift S] [--jitter S] [--speech-only] [--words MODEL] [--write OUT.srt]`
//!
//! `--jitter` moves every line by its own random amount up to S seconds either way; `--words`
//! places lines on a transcript made with a Whisper model file; `--write` saves the result.

use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

use anyhow::{Context as _, Result};
use veloce::{
    engine::ffmpeg_source,
    media::Micros,
    subsync::{Source, SyncOutcome, align, scan},
    subtitles::{Cue, SubtitleTrack, parser},
};

struct Distortion {
    shift: f64,
    ratio: f64,
    cut: Option<(f64, f64)>,
    jitter: f64,
    speech_only: bool,
    write: Option<String>,
    words: Option<String>,
}

fn seconds(value: Option<String>, name: &str) -> Result<f64> {
    value
        .with_context(|| format!("{name} needs a value"))?
        .parse()
        .with_context(|| format!("{name} needs a number"))
}

fn parse(arguments: &mut impl Iterator<Item = String>) -> Result<Distortion> {
    let mut distortion = Distortion {
        shift: 0.0,
        ratio: 1.0,
        cut: None,
        jitter: 0.0,
        speech_only: false,
        write: None,
        words: None,
    };
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--shift" => distortion.shift = seconds(arguments.next(), "--shift")?,
            "--ratio" => distortion.ratio = seconds(arguments.next(), "--ratio")?,
            "--cut-at" => {
                let at = seconds(arguments.next(), "--cut-at")?;
                distortion.cut = Some((at, distortion.cut.map_or(0.0, |(_, shift)| shift)));
            }
            "--cut-shift" => {
                let shift = seconds(arguments.next(), "--cut-shift")?;
                distortion.cut = Some((distortion.cut.map_or(0.0, |(at, _)| at), shift));
            }
            "--jitter" => distortion.jitter = seconds(arguments.next(), "--jitter")?,
            "--speech-only" => distortion.speech_only = true,
            "--words" => {
                distortion.words = Some(arguments.next().context("--words needs a model")?)
            }
            "--write" => distortion.write = Some(arguments.next().context("--write needs a path")?),
            other => anyhow::bail!("unknown option {other}"),
        }
    }
    Ok(distortion)
}

fn distort(cues: &[Cue], distortion: &Distortion) -> Vec<Cue> {
    let micros = |seconds: f64| (seconds * 1e6) as Micros;
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    cues.iter()
        .map(|cue| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let unit = (state >> 11) as f64 / (1u64 << 53) as f64;
            let extra = micros(distortion.jitter * (2.0 * unit - 1.0));
            let extra = extra
                + match distortion.cut {
                    Some((at, shift)) if cue.start >= micros(at) => micros(shift),
                    _ => 0,
                };
            let map = |time: Micros| {
                (time as f64 / distortion.ratio) as Micros + micros(distortion.shift) + extra
            };
            Cue {
                start: map(cue.start),
                end: map(cue.end),
                text: cue.text.clone(),
            }
        })
        .collect()
}

fn main() -> Result<()> {
    let mut arguments = std::env::args().skip(1);
    let usage = "usage: subsync VIDEO SUBTITLE [options]";
    let (video, subtitle) = (arguments.next(), arguments.next());
    let (video, subtitle) = video.zip(subtitle).context(usage)?;
    let distortion = parse(&mut arguments)?;
    ffmpeg_source::initialize()?;

    let started = Instant::now();
    let record = distortion.words.is_some();
    let (reference, recording) =
        scan::scan(&video, None, record, Arc::new(AtomicBool::new(false)))?;
    let scanned = started.elapsed();
    let speaking = reference.speech.iter().filter(|flag| **flag).count();
    println!(
        "scan: {:.2} s, {} frames, {:.0} % speech, embedded tracks with {:?} lines",
        scanned.as_secs_f64(),
        reference.speech.len(),
        100.0 * speaking as f64 / reference.speech.len().max(1) as f64,
        reference.embedded.iter().map(Vec::len).collect::<Vec<_>>()
    );

    let original = match subtitle.strip_prefix('@') {
        Some(track) => {
            let lines = reference
                .embedded
                .get(track.parse::<usize>()?)
                .context("no such embedded track")?;
            let cues = lines.iter().map(|(start, end)| Cue {
                start: *start,
                end: *end,
                text: "line".to_owned(),
            });
            SubtitleTrack::from_cues(cues.collect()).cues().to_vec()
        }
        None => parser::parse_file(Path::new(&subtitle))?,
    };
    let distorted = distort(&original, &distortion);
    let lines: Vec<(Micros, Micros)> = distorted.iter().map(|cue| (cue.start, cue.end)).collect();
    if let Some(model) = &distortion.words {
        let outcome = listen(Path::new(model), &reference, &recording, &distorted)?;
        return report(&outcome, &distorted, &original, &distortion);
    }
    let started = Instant::now();
    let embedded = (!distortion.speech_only)
        .then(|| reference.embedded_for(lines.len(), None))
        .flatten();
    let target = embedded.map_or_else(
        || reference.speech.clone(),
        |track| veloce::subsync::activity(track.iter().copied(), reference.speech.len()),
    );
    let (source, against) = match embedded {
        Some(_) => (Source::Subtitles, "an embedded track"),
        None => (Source::Speech, "speech"),
    };
    let outcome = align::synchronize(&target, source, &lines).context("nothing to align")?;
    println!(
        "aligned against {against} in {:.0} ms: {}, confidence {:.1}",
        started.elapsed().as_secs_f64() * 1e3,
        outcome.retiming.describe(),
        outcome.confidence
    );
    report(&outcome, &distorted, &original, &distortion)
}

#[cfg(feature = "transcribe")]
fn listen(
    model: &Path,
    reference: &scan::Reference,
    recording: &[i16],
    cues: &[Cue],
) -> Result<SyncOutcome> {
    let recognizer = veloce::subsync::recognizer::Recognizer::load(model)?;
    let started = Instant::now();
    let (spoken, certainty) = recognizer.language(recording, &reference.speech)?;
    println!(
        "dialogue in {spoken} ({certainty:.2}), {:.1} s",
        started.elapsed().as_secs_f64()
    );
    let started = Instant::now();
    let stop = AtomicBool::new(false);
    let heard = recognizer.transcribe(recording, &reference.speech, &spoken, &stop)?;
    let elapsed = started.elapsed().as_secs_f64();
    println!("{} words in {elapsed:.1} s", heard.len());
    let outcome = veloce::subsync::words::place(cues, &heard).context("no words in common")?;
    println!(
        "{}, confidence {:.1}",
        outcome.describe(),
        outcome.confidence
    );
    Ok(outcome)
}

#[cfg(not(feature = "transcribe"))]
fn listen(_: &Path, _: &scan::Reference, _: &[i16], _: &[Cue]) -> Result<SyncOutcome> {
    anyhow::bail!("built without speech recognition")
}

fn report(
    outcome: &SyncOutcome,
    distorted: &[Cue],
    original: &[Cue],
    distortion: &Distortion,
) -> Result<()> {
    let repaired = outcome.retiming.apply(distorted);
    let mut errors: Vec<Micros> = repaired
        .iter()
        .zip(original)
        .map(|(fixed, truth)| (fixed.start - truth.start).abs())
        .collect();
    errors.sort_unstable();
    let percentile = |p: f64| errors[((errors.len() - 1) as f64 * p) as usize] as f64 / 1e3;
    let within = errors.iter().filter(|error| **error <= 100_000).count();
    println!(
        "error: median {:.0} ms, 90th percentile {:.0} ms, {:.1} % of lines within 100 ms",
        percentile(0.5),
        percentile(0.9),
        100.0 * within as f64 / errors.len().max(1) as f64
    );
    if let Some(path) = &distortion.write {
        std::fs::write(path, to_srt(&repaired)).with_context(|| format!("cannot write {path}"))?;
    }
    Ok(())
}

fn to_srt(cues: &[Cue]) -> String {
    let time = |micros: Micros| {
        let millis = micros.max(0) / 1_000;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            millis / 3_600_000,
            millis / 60_000 % 60,
            millis / 1_000 % 60,
            millis % 1_000
        )
    };
    cues.iter()
        .enumerate()
        .map(|(index, cue)| {
            let (start, end) = (time(cue.start), time(cue.end));
            format!("{}\n{start} --> {end}\n{}\n\n", index + 1, cue.text)
        })
        .collect()
}
