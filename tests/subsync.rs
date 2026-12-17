use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

use veloce::{
    engine::{CacheLimits, ffmpeg_source},
    gpu::GpuCapabilities,
    media::{MICROS_PER_SECOND, Micros},
    player::{Command, Player, SubtitleState},
    subsync::{FRAME, Retiming, Segment, Source, activity, align, candidates, scan},
    subtitles::Cue,
};

const SECOND: Micros = MICROS_PER_SECOND;

/// A deterministic xorshift generator, so failures reproduce.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn between(&mut self, low: Micros, high: Micros) -> Micros {
        low + (self.next() % (high - low) as u64) as Micros
    }
}

/// Forty minutes of dialogue: the true speech, a noisy detector's view of it (missed words,
/// music taken for voices) and the subtitle lines, which skip a tenth of the speech.
fn dialogue(seed: u64) -> (Vec<bool>, Vec<(Micros, Micros)>) {
    let mut random = Random(seed);
    let (mut time, mut speech, mut lines) = (5 * SECOND, Vec::new(), Vec::new());
    while time < 40 * 60 * SECOND {
        let length = random.between(600_000, 4 * SECOND);
        speech.push((time, time + length));
        if !random.next().is_multiple_of(10) {
            let jitter = |random: &mut Random| random.between(-60_000, 60_000);
            lines.push((
                time + jitter(&mut random),
                time + length + jitter(&mut random),
            ));
        }
        time += length + random.between(300_000, 6 * SECOND);
    }
    let mut heard = activity(speech.iter().copied(), (41 * 60 * SECOND / FRAME) as usize);
    for _ in 0..120 {
        let start = random.between(0, heard.len() as Micros - 500) as usize;
        let length = random.between(20, 400) as usize;
        let voiced = random.next().is_multiple_of(2);
        heard[start..start + length].fill(voiced);
    }
    (heard, lines)
}

fn distort(
    lines: &[(Micros, Micros)],
    ratio: f64,
    shift: Micros,
    cut: Option<(Micros, Micros)>,
) -> Vec<(Micros, Micros)> {
    lines
        .iter()
        .map(|(start, end)| {
            let extra = cut
                .filter(|(at, _)| start >= at)
                .map_or(0, |(_, more)| more);
            let map = |time: Micros| (time as f64 / ratio) as Micros + shift + extra;
            (map(*start), map(*end))
        })
        .collect()
}

#[track_caller]
fn assert_repaired(
    truth: &[(Micros, Micros)],
    distorted: &[(Micros, Micros)],
    heard: &[bool],
) -> Retiming {
    let outcome = align::synchronize(heard, Source::Speech, distorted).expect("an alignment");
    assert!(outcome.is_reliable(), "confidence {}", outcome.confidence);
    assert!(
        outcome.retiming.nudges.is_empty(),
        "speech places parts, not lines"
    );
    let cues: Vec<Cue> = distorted
        .iter()
        .map(|(start, end)| Cue {
            start: *start,
            end: *end,
            text: "line".into(),
        })
        .collect();
    let repaired = outcome.retiming.apply(&cues);
    let mut errors: Vec<Micros> = repaired
        .iter()
        .zip(truth)
        .map(|(cue, (start, _))| (cue.start - start).abs())
        .collect();
    errors.sort_unstable();
    assert!(
        errors[errors.len() / 2] <= 40_000,
        "median error {} µs",
        errors[errors.len() / 2]
    );
    assert!(
        errors[errors.len() * 9 / 10] <= 120_000,
        "{:?}",
        outcome.retiming
    );
    outcome.retiming
}

#[test]
fn a_constant_offset_is_found() {
    let (heard, truth) = dialogue(7);
    let retiming = assert_repaired(&truth, &distort(&truth, 1.0, 3_700_000, None), &heard);
    assert_eq!(retiming.segments.len(), 1);
    assert_eq!(retiming.ratio, 1.0);
    assert_eq!(retiming.describe(), "-3.70 s");
}

#[test]
fn a_frame_rate_drift_is_undone() {
    let (heard, truth) = dialogue(11);
    let distorted = distort(&truth, 25.0 / 23.976, -42 * SECOND, None);
    let retiming = assert_repaired(&truth, &distorted, &heard);
    assert!((retiming.ratio - 25.0 / 23.976).abs() < 1e-9);
    assert!(retiming.describe().ends_with(", 25 to 23.976 fps"));
}

#[test]
fn a_cut_splits_the_offset_at_the_right_line() {
    let (heard, truth) = dialogue(23);
    let cut = Some((20 * 60 * SECOND, 25 * SECOND));
    let retiming = assert_repaired(&truth, &distort(&truth, 1.0, 2 * SECOND, cut), &heard);
    assert_eq!(retiming.segments.len(), 2);
    let first_after = truth
        .iter()
        .position(|(start, _)| *start >= 20 * 60 * SECOND);
    assert_eq!(Some(retiming.segments[1].first_cue), first_after);
}

#[test]
fn an_unusual_speed_is_found() {
    let (heard, truth) = dialogue(13);
    let retiming = assert_repaired(&truth, &distort(&truth, 1.0025, SECOND, None), &heard);
    assert!((retiming.ratio - 1.0025).abs() < 2e-4, "{}", retiming.ratio);
    assert!(retiming.describe().contains("speed x1.00"));
}

#[test]
fn lines_moved_one_by_one_return_to_an_embedded_track() {
    let (heard, truth) = dialogue(29);
    let track = activity(truth.iter().copied(), heard.len());
    let mut random = Random(41);
    let scattered: Vec<(Micros, Micros)> = distort(&truth, 1.002, 0, None)
        .into_iter()
        .map(|(start, end)| {
            let moved = random.between(-3 * SECOND, 3 * SECOND);
            (start + moved, end + moved)
        })
        .collect();
    let outcome = align::synchronize(&track, Source::Subtitles, &scattered).expect("an alignment");
    assert!(outcome.is_reliable(), "confidence {}", outcome.confidence);
    assert!(
        outcome
            .retiming
            .describe()
            .ends_with("lines retimed one by one")
    );
    let cues: Vec<Cue> = scattered
        .iter()
        .map(|(start, end)| Cue {
            start: *start,
            end: *end,
            text: "line".into(),
        })
        .collect();
    let repaired = outcome.retiming.apply(&cues);
    let exact = repaired
        .iter()
        .zip(&truth)
        .filter(|(cue, (start, _))| (cue.start - start).abs() <= 100_000)
        .count();
    assert!(
        exact * 10 >= truth.len() * 8,
        "{exact} of {} lines",
        truth.len()
    );
}

#[test]
fn subtitles_of_another_video_are_not_trusted() {
    let (heard, _) = dialogue(31);
    let (_, unrelated) = dialogue(97);
    let outcome = align::synchronize(&heard, Source::Speech, &unrelated).expect("an alignment");
    assert!(!outcome.is_reliable(), "confidence {}", outcome.confidence);
}

#[test]
fn a_retiming_maps_each_part_by_its_own_offset() {
    let retiming = Retiming {
        ratio: 1.0,
        segments: vec![
            Segment {
                first_cue: 0,
                offset: -SECOND,
            },
            Segment {
                first_cue: 2,
                offset: 4 * SECOND,
            },
        ],
        nudges: Vec::new(),
    };
    assert_eq!(retiming.offset_of(1), -SECOND);
    assert_eq!(retiming.offset_of(5), 4 * SECOND);
    assert_eq!(retiming.describe(), "2 parts, -1.00 s to +4.00 s");
    assert!(!retiming.is_identity());
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("veloce-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("temporary directory");
    directory
}

fn write_srt(path: &Path, lines: &[(Micros, Micros, &str)]) {
    let stamp = |time: Micros| {
        let millis = time / 1_000;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            millis / 3_600_000,
            millis / 60_000 % 60,
            millis / 1_000 % 60,
            millis % 1_000
        )
    };
    let text: String = lines
        .iter()
        .enumerate()
        .map(|(index, (start, end, text))| {
            format!(
                "{}\n{} --> {}\n{text}\n\n",
                index + 1,
                stamp(*start),
                stamp(*end)
            )
        })
        .collect();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("subtitle folder");
    }
    std::fs::write(path, text).expect("subtitle file");
}

#[test]
fn a_folder_offers_the_files_of_the_episode_or_film() {
    let folder = scratch("subsync-folder");
    let line = [(SECOND, 2 * SECOND, "hello")];
    for name in [
        "Show.S01E02.en.srt",
        "Show.S01E02.fr.srt",
        "Show.S01E12.en.srt",
        "Subs/Show.S01E03.WEB/2_English.srt",
        "Other Film (2019).srt",
    ] {
        write_srt(&folder.join(name), &line);
    }
    let names = |paths: Vec<PathBuf>| -> Vec<String> {
        paths
            .iter()
            .map(|path| {
                path.strip_prefix(&folder)
                    .unwrap_or(path)
                    .display()
                    .to_string()
            })
            .collect()
    };
    let episode = candidates::matching(&folder, Path::new("/tv/Show - S01E02 - Pilot.mkv"));
    assert_eq!(names(episode), ["Show.S01E02.en.srt", "Show.S01E02.fr.srt"]);
    let packed = candidates::matching(&folder, Path::new("/tv/Show.S01E03.1080p.mkv"));
    assert_eq!(names(packed), ["Subs/Show.S01E03.WEB/2_English.srt"]);
    let film = candidates::matching(&folder, Path::new("/films/Other.Film.2019.1080p.mkv"));
    assert_eq!(names(film), ["Other Film (2019).srt"]);
    assert!(candidates::matching(&folder, Path::new("/films/Unrelated.mkv")).is_empty());
    let _ = std::fs::remove_dir_all(folder);
}

#[test]
fn synced_lines_replace_the_loaded_timing() {
    let folder = scratch("subsync-retime");
    write_srt(
        &folder.join("Film.en.srt"),
        &[(10 * SECOND, 12 * SECOND, "english")],
    );
    write_srt(
        &folder.join("Film.fr.srt"),
        &[(10 * SECOND, 12 * SECOND, "french")],
    );
    let mut subtitles = SubtitleState::default();
    subtitles.reset();
    let names =
        subtitles.load_candidates(&[folder.join("Film.en.srt"), folder.join("Film.fr.srt")]);
    assert_eq!(names, ["Film.en.srt", "Film.fr.srt"]);
    assert_eq!(
        subtitles.selected_external().as_deref(),
        Some("Film.en.srt")
    );
    subtitles.select_external("Film.fr.srt");
    assert_eq!(subtitles.preferred(&names).as_deref(), Some("Film.fr.srt"));

    let later = Retiming {
        ratio: 1.0,
        segments: vec![Segment {
            first_cue: 0,
            offset: 3 * SECOND,
        }],
        nudges: Vec::new(),
    };
    assert!(subtitles.retime("Film.fr.srt", &later));
    assert!(subtitles.lines_at(11 * SECOND).is_empty());
    assert_eq!(subtitles.lines_at(14 * SECOND), ["french"]);
    assert!(subtitles.retime("Film.fr.srt", &later));
    assert_eq!(
        subtitles.lines_at(14 * SECOND),
        ["french"],
        "syncs start from the loaded timing"
    );
    assert_eq!(
        subtitles.original_lines("Film.fr.srt"),
        Some(vec![(10 * SECOND, 12 * SECOND)])
    );
    let _ = std::fs::remove_dir_all(folder);
}

/// Needs a local video with text subtitles of its own, named by `VELOCE_SYNC_MEDIA`: one of
/// them, shifted by 6.5 s, is loaded as a file and must come back to the right timing.
#[test]
fn the_player_syncs_a_loaded_subtitle_file() {
    let Some(media) = std::env::var_os("VELOCE_SYNC_MEDIA").map(PathBuf::from) else {
        eprintln!("VELOCE_SYNC_MEDIA is not set, skipping");
        return;
    };
    ffmpeg_source::initialize().expect("ffmpeg initializes");
    let (reference, _) = scan::scan(
        &media.to_string_lossy(),
        None,
        false,
        Arc::new(AtomicBool::new(false)),
    )
    .expect("the video is readable");
    let truth = reference
        .embedded
        .iter()
        .max_by_key(|track| track.len())
        .expect("a text track")
        .clone();
    let folder = scratch("subsync-player");
    let shifted: Vec<(Micros, Micros, &str)> = truth
        .iter()
        .map(|(start, end)| (start + 6_500_000, end + 6_500_000, "line"))
        .collect();
    let file = folder.join("Shifted.srt");
    write_srt(&file, &shifted);

    let capabilities = GpuCapabilities {
        norm16_textures: true,
        max_texture_side: 8192,
    };
    let mut player = Player::new(capabilities, CacheLimits::default());
    player.execute(Command::SetVolume(0.0));
    player.execute(Command::Open(vec![media.to_string_lossy().into_owned()]));
    player.execute(Command::LoadSubtitles(file));
    assert!(player.is_syncing_subtitles());
    let notices = wait_for_sync(&mut player);
    assert!(
        notices.contains(&"Subtitles synced: -6.50 s".to_owned()),
        "{notices:?}"
    );
    let (start, end) = truth[truth.len() / 2];
    assert!(!player.subtitles.lines_at((start + end) / 2).is_empty());

    let stem = media
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned());
    let name = format!("{}.en.srt", stem.unwrap_or_default());
    let early: Vec<(Micros, Micros, &str)> = truth
        .iter()
        .map(|(start, end)| (start - 3 * SECOND, end - 3 * SECOND, "early"))
        .collect();
    let pack = folder.join("pack");
    write_srt(&pack.join(&name), &early);
    write_srt(&pack.join("Unrelated Film 1999.srt"), &early);
    player.execute(Command::LoadSubtitleFolder(pack));
    let expected = format!("Subtitles {name} synced: +3.00 s");
    assert!(wait_for_sync(&mut player).contains(&expected));
    assert_eq!(player.subtitles.lines_at((start + end) / 2), ["early"]);

    player.execute(Command::Open(vec![media.to_string_lossy().into_owned()]));
    assert!(
        player.is_syncing_subtitles(),
        "the remembered folder is searched again"
    );
    assert!(wait_for_sync(&mut player).contains(&expected));
    let _ = std::fs::remove_dir_all(folder);
}

fn wait_for_sync(player: &mut Player) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    while player.is_syncing_subtitles() {
        assert!(Instant::now() < deadline, "the sync never finished");
        player.update(Duration::from_millis(8));
        thread::sleep(Duration::from_millis(20));
    }
    player
        .take_notices()
        .into_iter()
        .map(|notice| notice.text)
        .collect()
}
