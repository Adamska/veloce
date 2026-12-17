# Architecture

How Veloce turns a seek into a frame on screen. The [README](../README.md) has the overview; this page has the detail.

## Threads and data flow

```
                 +--------------------- decode thread ----------------------+
 file / URL ---> | Demuxer -> VideoDecoder (VideoToolbox, D3D11VA, NVDEC,   |
 or demo source  |            VAAPI, or threaded software) -> FrameConverter |
                 |         -> AudioDecoder -> resampler (stereo f32)        |
                 |         -> SubtitleDecoder                               |
                 +-------+----------------------+----------------+----------+
                         |                      |                |
                         v                      v                v
                   FrameCache             AudioTimeline     subtitle cues
              (frames around the       (PCM for the same    (to the player)
                   playhead)                window)
                         |                      |
     render thread       |                      |      DSP thread
  +----------------------+------+     +---------+----------------------+
  | PlaybackClock.tick()        |     | equalizer -> silence detector  |
  | FrameCache.frame_at(t)      |     | -> time stretcher -> SPSC ring |
  | wgpu: video quad + egui HUD |     +---------------+----------------+
  +-------------^---------------+                     |
                |                                     v
                |   clock anchor (seqlock)    audio callback (cpal)
                +-------------------------- gain, soft clip, timing
```

## Predictive ring buffer

`engine::FrameCache` holds a contiguous run of decoded frames in presentation order, targeting ten seconds behind and twenty-five seconds ahead of the playhead. Lookups take a read lock, binary search the run and clone an `Arc`. Audio for the same span lives in `engine::AudioTimeline`, indexed by sample, so an in-window seek repositions sound as cheaply as picture.

`engine::SessionShared` decides every seek atomically, in this order:

1. **The window covers the target**: the playhead moves, a new epoch is issued, nothing else happens.
2. **A speculative decoder holds the target**: its frames and audio are exchanged into the window in constant time and that decoder becomes the main one. It carries on decoding from where it is, so nothing is decoded twice.
3. **A speculative decoder is on its way to the target**: it is promoted as it is and finishes the job, instead of starting over.
4. **Otherwise**: the request goes to a single pending slot. A request still waiting when the next arrives is overwritten, and one already being decoded is abandoned as soon as a newer one is taken, so only the last target of a burst is decoded to completion.

On a cold seek the demuxer goes to the keyframe at or before the target, using the container index read at open (refreshed after the first seek for containers that load it lazily). Frames before the target are decoded but never downloaded from a hardware surface, and frames nothing else depends on are skipped inside the decoder. The frame shown is always the exact frame at the target.

## Speculative hops

Local files open four extra decoders (`engine::speculation`). They stay idle during ordinary playback and wake for five seconds after any seek, and while paused. Each one keeps a short pad of exact frames and audio at a predicted landing position:

- after a keyboard hop of stride `s`: `+s`, `+2s`, `+3s` and `-s` from the new position, which covers a held key and a change of mind;
- after any other seek: `+5s`, `-5s`, `+10s` and `+30s`.

Pads follow the playhead while playback continues. When a hop lands on one, step 2 above applies and the frame is on screen at the next refresh. The retired decoder is then pointed at the far end of the prediction, so a held key keeps finding prepared frames as long as the machine can decode one pad per key repeat.

Work is prioritized: the frame just requested comes first, the pad for the next hop second, the remaining pads third, and deep read-ahead last.

## Decoder selection

`VideoDecoder` chooses per file. On the test machine FFmpeg's frame-threaded software decoder measured about nine times faster than VideoToolbox for 1080p H.264 (1965 fps against 210 fps), so 8-bit H.264 up to 1440p uses software on machines with six or more cores. The same rule is applied, without having been measured, to MPEG-2, MPEG-4, VC-1, VP8 and VP9. Everything else (HEVC, 10-bit, 4K) uses VideoToolbox, D3D11VA, NVDEC or VAAPI, with software as the fallback.

## Memory

The window is bounded by a memory budget because uncompressed frames are large. Each speculative pad takes one sixteenth of the budget and the main window gets the rest (2304 MiB of the default 3 GiB for local files):

| Content | Frame size | Main window |
| --- | --- | --- |
| 1080p 24 fps, 8-bit | 3.0 MiB | about -9.2 s / +23.1 s |
| 1080p 60 fps, 8-bit | 3.0 MiB | about -6.0 s / +6.9 s |
| 2160p 30 fps, 10-bit | 23.7 MiB | about -1.6 s / +1.6 s |
| 2160p 60 fps, 8-bit | 11.9 MiB | about -1.6 s / +1.6 s |

The budget is shared evenly between history and lookahead until each side holds six seconds, so a `5s` hop in either direction stays inside the window whenever memory allows; the remainder goes to lookahead. At least 1.5 s of lookahead is always kept, and pads keep at least 0.25 s, even above the budget, so audio never starves. At 4K this can exceed the budget by a few hundred MiB while the speculative decoders are awake.

## Clock and A/V sync

The audio callback publishes an anchor (media time, monotonic timestamp, rate) through a seqlock after every buffer. `engine::PlaybackClock` extrapolates from the latest anchor and filters callback jitter with a small proportional correction, snapping only when the error exceeds 40 ms. Every block the DSP thread queues carries the media time it represents, corrected for the time stretcher's latency at the current speed, so the clock stays truthful through speed changes, silence skipping and audio delay adjustments.

After a seek the clock holds the target until audio belonging to the new epoch is actually playing, and audio does not start until the target frame has been selected for display. Without an output device the same renderer is driven by a timer, so video-only playback uses the identical path.

## Audio chain

`equalizer` (ten peaking biquads plus preamp) -> `silence` (RMS detector with hold, attack and release) -> `stretcher` (Signalsmith Stretch) -> lock-free ring -> callback (gain ramp, soft clipper above unity, channel mapping). Volume and mute are applied in the callback, so they respond within one buffer.

## Rendering

`gpu::VideoPipeline` uploads decoder planes at their native stride into `R8`/`RG8` or `R16`/`RG16` textures and draws one quad. `shaders/video.wgsl` performs the matrix conversion with bit-depth aware quantization, PQ or HLG linearization, BT.2020 to BT.709 gamut mapping, ACES filmic tone mapping, grading (brightness, contrast, saturation, hue, gamma), unsharp masking, linear-blend deinterlacing and optional blending with the previous frame. The interface is drawn by `egui` in the same render pass. Snapshots re-render the current frame at source resolution into an offscreen target and encode it as PNG on a worker thread.

## Source layout

| Path | Responsibility |
| --- | --- |
| `src/media` | Frame, audio chunk, stream metadata and the `MediaSource` trait |
| `src/demo` | Procedural 4K 60 fps video and multi-tone audio generator |
| `src/engine` | Demuxer, decoders, hardware acceleration, ring buffer, audio timeline, clock, decode lanes and speculation |
| `src/audio` | Device output, callback renderer, DSP thread, time stretcher, equalizer, silence detector |
| `src/gpu` | Device and surface, video pipeline, uniforms, geometry, snapshots, WGSL shader |
| `src/subtitles` | SRT, VTT and ASS parsing, time-indexed tracks, overlay renderer |
| `src/subsync` | Subtitle synchronization: speech detection, alignment, speech recognition, language bridging, folder matching |
| `src/player` | Sessions, commands, transport, playlist, subtitle state, frame selection |
| `src/ui` | Control capsule, scrubber, drawers, inspector, toasts, theme |
| `src/app` | Window, event loop, keyboard map, file handling, macOS document events |

## Recent files, settings, resume and logs

The welcome screen lists the files played recently, newest first, and hides any that no longer exist on disk. `player::RecentFiles` keeps the list in memory and, in the app only, in a plain text file: `~/Library/Application Support/Veloce/recent` on macOS, `%APPDATA%\Veloce\recent` on Windows and `~/.local/share/veloce/recent` on Linux. Whether each file still exists is checked on a background thread, so an unreachable network volume never blocks the interface; the screen repaints when the check finishes. Tests use the in-memory list and never touch the user's history.

Playback speed, volume and the subtitle choice are saved by `player::Settings` to a `settings` file next to `recent`, one `key value` pair per line. A change is written at once, and later changes at most every half second (dragging the volume slider changes it every frame); the last change is written when the app exits, including through the macOS application menu, which ends the process without dropping the player. Tests keep these settings in memory too.

`player::Resume` keeps where playback stopped, per file, in a `resume` file next to `settings`, along with the queue that was open and whether it was paused. A file closed within 5 s of its start or 10 s of its end is forgotten, so finished films start over. The player saves the open file's position when it closes or switches files, every 5 s while it runs (a crash loses at most that) and on exit. On a launch without files, `Player::restore_session` reopens that queue; whichever way a file is opened, `Session::open` gets its saved position as the start target, so the first frame shown is the exact one where playback stopped, never a nearby keyframe.

`app::logging` sends every record to stderr and to `veloce.log` (`~/Library/Logs/Veloce` on macOS, `$XDG_STATE_HOME/veloce` or `~/.local/state/veloce` on Linux, `%LOCALAPPDATA%\Veloce\Logs` on Windows), with UTC timestamps; a log over 4 MiB is moved to `veloce.old.log` at launch. A panic hook writes the panicking thread, location and backtrace. Each run also creates and locks a `running-<pid>` marker that it deletes on a clean exit: at launch, a marker that can be locked belonged to a run that crashed, was force quit or lost power, which is logged and shown as a warning. Markers of other instances still running stay locked and are left alone.

The subtitle choice carries over from one file to the next. `subtitles::TrackSignature` describes a track by language, title, flags (forced, SDH, signs, commentary) and position. ISO 639 codes and language names are normalized, so `fre`, `fr` and `French` match, and the language of a sidecar file is read from its name after the media stem (`Movie.fr.forced.srt`). When a file opens, the track with the best score is selected, across embedded tracks and sidecar files. Turning subtitles off is remembered too, and a choice the viewer makes while the file is loading is never overridden.

## Subtitle synchronization

`src/subsync` times a subtitle file against the video it plays with. A background thread reads the video once, audio and text subtitles only (`Demuxer::keep_only` makes the container skip the rest): the audio is decoded at 16 kHz, its mid signal goes through the Earshot voice activity detector, and pauses under 300 ms are closed so a line of dialogue reads as one run. The result is one flag per 10 ms frame. When the video carries a text subtitle track with enough lines, its timing is used as the reference instead, which is exact to the frame; among several, the one whose number of lines is closest to the file's, likely the same language cut the same way.

Alignment runs in three passes. The first is a cross-correlation by FFT of the reference against the subtitle signal (+1 inside lines, -1 between them), for the plain timing and for the six common frame-rate ratios (25, 24 and 23.976 fps against each other), then for speeds within 0.5 % of the best one in steps down to 0.01 %, for drifts that are no frame-rate change; the reference is centred on its share of speech, so a line dropped at random scores zero. The highest peak gives the ratio and a global lag, and its prominence over the other lags is the confidence: subtitles of another video measure 3 to 3.5, matching ones 8 and above, and nothing under 5 is applied. The second pass finds offsets that change along the file, as after a cut: dynamic programming gives every line a lag within five minutes of the global one, staying on the previous lag being free and switching costing as much as 25 lines agree on average. Runs that leave a lag and come back to it are noise and fold back; lags within half a second merge.

The third pass handles lines that were each moved by their own amount, which speech activity alone cannot undo: one stretch of speech holds several lines, so speech places parts of a file but not single lines. Every line is paired with a line of the reference track within 8 s, keeping the order of the file (SRT and VTT lines are kept in file order, which stays the spoken order even when their times are wrong), each reference line serving once and pairs scored by how close their starts and lengths are. A straight line through the first pairing shows what drift the correlation left, and a second pairing runs with it removed. The moves are kept only when half the lines move by half a second or more; lines already in sync stay where the earlier passes put them. Lines this scattered agree too little at any single lag for parts to be found, so this pass runs before the second when it applies.

The timing pass is applied as soon as it is known; speech recognition then checks it (`transcribe` feature, on by default). Whisper base, multilingual and quantized (57 MB, run by whisper.cpp with Metal on macOS), is downloaded once with `curl` or `wget` into the data folder and checked against its SHA-256. It names the language of the dialogue from the three 30 s windows with the most speech, in under a second, while `whatlang` names the language of each subtitle file from its text. What happens next depends on the two:

- A file whose language has a text track in the video keeps the timing pass, which used that track.
- A file in the spoken language is placed word by word on a transcript of the dialogue (about one minute per hour of video on an M1 Max, in 5-minute chunks cut at pauses). Words are paired by unique three-word anchors, the longest chain of anchors in order, then the longest common subsequence between them; pairs more than 10 s away from the median of their 200 neighbours are dropped. A line takes the offset of its first heard word, unheard lines are interpolated between their neighbours. When the timing pass was reliable and puts 80 % of the heard lines within half a second, it stays: on a file that was only shifted it is the more exact one.
- A file in another language goes through one in the spoken language, whose placed lines become a reference track for the line-by-line pairing: another file of the same request, the video's own track in that language, or a subtitle file for the same video in the folders searched. Without one the timing pass stays and a notice asks for subtitles in the spoken language. Nothing is translated: an offline translation model would weigh hundreds of megabytes, and Whisper only translates into English.

The transcript and the language are kept per video, so syncing another file costs no second listen. Builds without the feature, and x86-64 processors without AVX2, keep the timing pass only.

On a 110-minute film the read takes about 12 s and the alignment 2.5 s. Measured against the official subtitles of an episode, lines land within 30 ms using speech and within 3 ms using another embedded track; with every line moved at random by up to 4 s and a 0.2 % drift, all lines land within 100 ms of the official ones against the English track, and placed by words alone half of them within 130 ms and three quarters within half a second. `cargo run --release --example subsync -- VIDEO SUBTITLE --shift 3.7` reproduces such measurements, with `--ratio`, `--cut-at`/`--cut-shift` and `--jitter` for the other distortions, `--words MODEL` to place lines on a transcript and `--write` to save the result. The player keeps each file's lines as loaded and retimes from them, so syncing twice never compounds, and resets the manual subtitle delay when the file on screen is synced.

A subtitle folder is matched to the open video by episode (`S01E02`, `1x02`, in the file name or the name of its folder) or, for a film, by the words of its title. Every matching file is loaded, the one in the preferred language is shown, all of them are synced, and the best synced one replaces it when the preferred one fails. `player::SubtitleFolders` remembers the folder per video folder, so the next episode is matched and synced when it opens.

## macOS integration

```sh
scripts/macos/bundle.sh             # builds target/release/bundle/Veloce.app
scripts/macos/bundle.sh --install   # also installs to /Applications and registers it with Finder
```

The installed app appears in Launchpad and Spotlight, and in Finder's **Open With** menu for video and audio files, including MKV, WebM, AVI, FLV and FLAC. Files can be dropped on the Dock icon. Opening a file while Veloce is running plays it in the existing window.

To make Veloce the default player for a format, select a file of that type in Finder, choose **File > Get Info**, pick Veloce under **Open with** and click **Change All**.

The app icon and every logo size in `assets/logo` come from `assets/logo/veloce.png`. After replacing that image, run `scripts/render-logo.sh` to trim it and regenerate the sizes. The bundle script compiles `assets/macos/AppIcon.icon`, an Icon Composer document whose logo layer the render script refreshes, into `Assets.car` with Xcode's `actool`. That is the only format macOS 26 and later draw natively, including the tinted and clear appearances; a plain `.icns` is shown shrunk inside a grey tile. Without Xcode the bundle falls back to the legacy `assets/macos/AppIcon.icns`. The render script needs ImageMagick.

The bundle links the FFmpeg libraries installed by Homebrew and is signed ad hoc, so it is meant for the machine that built it. Running the script again replaces the installed copy; quit Veloce first. To uninstall, delete `/Applications/Veloce.app`.

## Testing

```sh
cargo test
```

The suite is headless. It covers the ring buffer, seek coalescing and prepared hops in both directions, the clock, the audio timeline, pitch preservation across the speed range, marker alignment between the DSP thread and the callback, subtitle parsing and the carried-over track choice, subtitle sync on synthetic dialogue (offset, frame-rate drift, a cut, unrelated subtitles, lines placed by their words or through another language) and folder matching, color matrices, offscreen GPU rendering including HDR10 tone mapping, an FFmpeg decode and seek round trip, the player end to end on the demo stream, and a layout pass over every interface surface. The player and interface tests open the audio device at zero volume; tests that need the `ffmpeg` binary or a GPU adapter skip themselves when it is missing.

Tests never download the speech model, so they leave speech recognition off. Setting `VELOCE_SYNC_MEDIA` to a local video that has text subtitles of its own runs the subtitle sync end to end in the player: a shifted copy of one of its tracks is loaded as a file, then from a folder, then found again when the video reopens.

Setting `VELOCE_UI_SNAPSHOT_DIR` while running `cargo test --test ui_smoke` writes a PNG of each interface surface to that directory.

The README media are produced the same way. `scripts/readme-media.sh` fetches three minutes of the open movie Sintel, and the ignored test `tests/readme_media.rs` drives the real player and interface offscreen: it takes the screenshots, then plays the clip and presses the hops on a schedule while streaming the rendered frames to FFmpeg in real time. The script captions the key presses and writes the recording to `target/readme-media/veloce-hops.mp4`, which is hosted as a GitHub attachment rather than committed. `scripts/readme-charts.py` draws the benchmark figure from the numbers in [performance.md](performance.md).

## Limitations

- Decoded frames are downloaded from the hardware decoder and uploaded to the GPU, one copy each way. Direct surface sharing (IOSurface, DMA-BUF, D3D11 textures) is not implemented.
- The first press of a new pattern can be a cold seek: speculative decoders are idle during ordinary playback, so at 4K, where the window holds under two seconds each way, the first `5s` hop after a while costs one decode. The presses that follow are prepared.
- Speculation opens four extra decoders per local file and is not used for network streams.
- Playback speed is limited by decode throughput. When the decoder cannot keep up, audio and video slow down together instead of dropping video.
- Bitmap subtitles (PGS, VobSub) are listed but not rendered, and ASS styling and positioning are reduced to plain text.
- Subtitle sync needs a local file: network streams are not read ahead. It relies on dialogue, so a film with very little speech may not reach the confidence threshold and keeps its timing.
- Subtitles in a language that is not spoken in the video are placed line by line only through subtitles in the spoken language; nothing is translated.
- The software-versus-hardware choice is a fixed rule tuned on one machine, not a measurement taken at run time.
- Development and all measurements were done on macOS with VideoToolbox. The D3D11VA, NVDEC and VAAPI paths are selected at compile time and have not been exercised.
- The audio output follows the default device chosen at launch.
- Streams without a duration can only seek inside the buffered window.
