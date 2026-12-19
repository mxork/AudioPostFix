# voiceclean

Cleans up recorded speech: rumble, thumps, hum, clicks, noise, reverb, echo, tone and level. Three front ends share one Rust core.

| Front end | Path | Use |
|---|---|---|
| CLI | `crates/cli` | `voiceclean in.opus out.opus` |
| Wizard | `crates/wizard` | Open, review, compare, export |
| Plugin | `crates/plugin` | VST3 and CLAP, live, 11 to 85 ms latency |

## Use

    voiceclean talk.m4a talk-clean.m4a            # defaults, same format as the input
    voiceclean talk.m4a talk-clean.wav            # another format
    voiceclean --analyze talk.m4a                 # measure only
    voiceclean talk.m4a out.wav --eq off --denoise 20
    voiceclean talk.m4a out.wav --music-file bed.mp3

Input: wav, flac, mp3, m4a, ogg, opus, aiff, caf, mkv, webm. Output: the same formats, at the input's sample rate. An output with the input's file ending keeps its codec, bit depth and average bit rate. `--bits` sets another depth. Every format but WAV is written by the `ffmpeg` program, which has to be installed.

## Stages, in order

| Stage | Method | Default |
|---|---|---|
| Input level | Gain to -20 LUFS, so that every threshold fits any recording. Undone at the end by the loudness stage or by `--no-loudness` | Always |
| Clipped peaks | A-SPADE sparse reconstruction | When clipping is found |
| Thumps | Hits on the desk or stand. A jump below 60 Hz without a voice, a sudden jump at 60 to 200 Hz in a pause, or one together with a click under speech. Cut up to 800 Hz | Off, `--dethump` |
| Plosives | Other bursts below 60 Hz: puffs of air on a "p" or a hard "s". Cut up to 400 Hz | Off, `--deplosive` |
| High-pass | Butterworth, 80 Hz, 24 dB per octave | On |
| Hum | Notches on steady 50 or 60 Hz harmonics | When hum is found |
| Clicks | Glitches by prediction error, and hits above 3, 8 or 12 kHz that rise and fall within about 10 ms. Less is asked for in the middle of a vowel, where no consonant can be. Taps at 500 to 2500 Hz are found in pauses and under an "s", and turned down in that range only. Skipped when a voice starts or a hiss follows ("t", "k"). Rebuilt above 800 Hz by autoregressive interpolation | Off, `--declick` |
| Mouth sounds, creaks | Three or more such ticks within 60 ms of each other, below the level of a mouse button. Same repair | Off, `--demouth` |
| Echo | Delay from the averaged cepstrum, inverse filter by least squares | When an echo is found |
| Reverb | The decay is measured before thumps and clicks go. Weighted prediction error (WPE) over the whole file, then decay-model suppression, strength 0.7 | When T60 exceeds 0.25 s |
| Noise | Profiles from pauses of 80 ms or more near the local floor in every band, blended over time. Without any, from the quietest moments per frequency. OMLSA gain, averaged over neighbouring frequencies where little passes, 40 ms attack in noise, none in speech, 50 ms release | On. Brings the noise to 40 dB under the loud words, 3 to 24 dB. `--denoise` sets it |
| De-esser | 4.5 to 10 kHz band with a threshold from the voice's own sibilance | On |
| Expander | 2:1 below a threshold, at most 8 dB (`--expand`). The threshold is set so that pauses get the full 8 dB and no higher, because soft syllables lie close above. It follows from the distance between voice and noise plus the noise reduction, usually 27 to 34 dB under the loud words (`--expand-threshold`). Opens 30 ms ahead of a word, waits 80 ms, closes over 250 ms | On |
| Compressor | 2:1 above 4 dB under the loud words, 10 ms attack, 100 ms release | On |
| Tone | Broad moves in 7 regions: boom, mud, box, nasal, presence, sharp, air. At most 3 dB down and 2 dB up. A fixed part corrects half of what exceeds 2 dB against an average voice, and lifts only presence, air and mud. A slow part compares 20 s of speech with the recording's own average, so it follows distance and angle to the microphone. `--eq full` is stronger and adds 4 bands that duck while unusually loud for this voice | On, gentle |
| Room | Short reverb mixed in 20 dB under the voice (`--room-level`), without low end below 150 Hz. `--room` picks `studio` (0.2 s), `cozy` (0.3 s, dark), `booth` (0.14 s, recorded) or `off`. Mono files stay mono | Off |
| Music track | Joins after the room, 9 dB under the voice | With `--music-file` |
| Autoduck | Music 6 dB lower under speech (`--duck`). Multiband: up to 9 dB more per third octave where the voice needs room (`--carve`) | With music |
| Loudness | As loud as the input, or `--loudness` in LUFS for stereo (mono gets 3 less). -1 dBTP limiter | On |

`--denoise-style` picks a version of the noise gain for comparison: `handrolled` (default), `original`, `frequency`, `strict` (a frequency opens only for sounds that last) or `audacity` (a port of Audacity 3.7's noise reduction).

`--declick`, `--demouth` and `--dethump` take how easily a sound counts, from 0 to 1. Without a number they use 0.5, 0.3 and 0.35.

`--declick-strength`, `--demouth-strength`, `--dethump-strength` and `--deplosive-strength` go from 0 to 1, with 0.8 as default. At 0.5 a click or thump meets its surroundings. Above that, clicks in quiet places lose longer and lower sounds, and thumps are also cut under a voice that is not at its loudest.

`--compress-ratio`, `--compress-threshold`, `--compress-knee` and `--compress-times` shape the compressor. `--expand`, `--expand-ratio`, `--expand-threshold` and `--expand-times` shape the expander. Thresholds are in dB under the loud words.

`--deverb-time SECONDS` replaces the measured reverb time.

`--music-gain`, `--duck` and `--carve` set the music track in dB. The defaults are -9, 6 and 9. 0 turns `--duck` or `--carve` off. `--duck-times 250,800,900` sets in ms how early the music falls, the shortest pause that lets it rise, and how long it rises. `--duck-threshold` (28 dB under the loud words) sets what counts as speech. `--carve-clearance` (12 dB) is the distance to the voice at which a band is left alone.

The track is matched to the voice's loudness, then lowered by 9 dB (`--music-gain`). It loops with a 2 s crossfade or is cut to length, and fades out over the last 3 s. A stereo track makes a mono recording stereo.

WPE runs before noise reduction because it needs the linear relation between direct sound and reverb, which a noise gate breaks. The room stays fixed, so a whole file gives a better filter than a live stream. Files over 4.5 minutes are fitted in 3 minute blocks.

The plugin runs the high-pass, noise, decay-model reverb and de-esser stages. Switch Learn on during room noise, then off.

## Consider

- Reduce plosive breathiness: the puff of air above 400 Hz that follows a "p" or "b". The thump stage leaves it alone.

## Build

    scripts/build.sh [windows]          # CLI and wizard into dist/
    scripts/bundle-plugin.sh [windows]  # VST3 and CLAP into dist/

Windows builds cross-compile with mingw-w64.

## Check

    cargo test                          # add --features voiceclean-core/rooms for the recorded booth
    cargo run --release -p voiceclean-core --example bench -- dry-speech.wav
    scripts/reference.sh                # renders samples/dry again and compares with samples/wet
    scripts/preview.sh                  # 30 s before and after clips into preview/

`bench` damages a dry recording in known ways and prints SDR and log-spectral distance before and after each repair.

## License

GPL-3.0-or-later.

The booth comes from the [Aachen Impulse Response database](https://www.iks.rwth-aachen.de/en/research/tools-downloads/databases/aachen-impulse-response-database) v1.4, MIT, RWTH Aachen University. `scripts/rooms.py` cuts it from the archive. `scripts/build.sh` links it into the release (feature `rooms`) and puts its license next to the binaries.
