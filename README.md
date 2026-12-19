# AudioPostFix

Cleans up recorded speech: rumble, hum, clicks, noise, reverb, tone and level. It can also mix in background music that ducks under the voice.

Each step can be heard before and after, and adjusted:

![Review page with the cleanup steps](docs/screenshots/review.png)

The result is then compared with the original:

![Compare page with two spectrograms](docs/screenshots/compare.png)

This is just a demo project, almost entirely written with Claude.

## Stages

| Stage | Default | Method |
|---|---|---|
| Input level | Always | Gain to -20 LUFS, so that every threshold fits any recording. Undone at the end by the loudness stage or by `--no-loudness` |
| Clipped peaks | When clipping is found | A-SPADE sparse reconstruction. Sources 1, 2 |
| Thumps | Off, `--dethump` | Hits on the desk or stand. A jump below 60 Hz without a voice, a sudden jump at 60 to 200 Hz in a pause, or one together with a click under speech. Cut up to 800 Hz |
| Plosives | Off, `--deplosive` | Other bursts below 60 Hz: puffs of air on a "p" or a hard "s". Cut up to 400 Hz |
| High-pass | On | Butterworth, 80 Hz, 24 dB per octave |
| Hum | When hum is found | Notches on steady 50 or 60 Hz harmonics |
| Clicks | Off, `--declick` | Glitches by prediction error, and hits above 3, 8 or 12 kHz that rise and fall within about 10 ms. Less is asked for in the middle of a vowel, where no consonant can be. Taps at 500 to 2500 Hz are found in pauses and under an "s", and turned down in that range only. Skipped when a voice starts or a hiss follows ("t", "k"). Rebuilt above 800 Hz by autoregressive interpolation. Source 3 |
| Mouth sounds, creaks | Off, `--demouth` | Three or more such ticks within 60 ms of each other, below the level of a mouse button. Same repair |
| Echo | When an echo is found | Delay from the averaged cepstrum, inverse filter by least squares |
| Reverb | When T60 exceeds 0.25 s | The decay is measured before thumps and clicks go. Weighted prediction error (WPE) over the whole file, then decay-model suppression, strength 0.7. Sources 4, 5, 6 |
| Noise | On. Brings the noise to 40 dB under the loud words, 3 to 24 dB. `--denoise` sets it | Profiles from pauses of 80 ms or more near the local floor in every band, blended over time. Without any, from the quietest moments per frequency. OMLSA gain, averaged over neighbouring frequencies where little passes, 40 ms attack in noise, none in speech, 50 ms release. Sources 7, 8, 9, 10 |
| De-esser | On | 4.5 to 10 kHz band with a threshold from the voice's own sibilance |
| Expander | On | 2:1 below a threshold, at most 8 dB (`--expand`). The threshold is set so that pauses get the full 8 dB and no higher, because soft syllables lie close above. It follows from the distance between voice and noise plus the noise reduction, usually 27 to 34 dB under the loud words (`--expand-threshold`). Opens 30 ms ahead of a word, waits 80 ms, closes over 250 ms |
| Compressor | On | 2:1 above 4 dB under the loud words, 10 ms attack, 100 ms release |
| Tone | On, gentle | Broad moves in 7 regions: boom, mud, box, nasal, presence, sharp, air. At most 3 dB down and 2 dB up. A fixed part corrects half of what exceeds 2 dB against an average voice, and lifts only presence, air and mud. A slow part compares 20 s of speech with the recording's own average, so it follows distance and angle to the microphone. `--eq full` is stronger and adds 4 bands that duck while unusually loud for this voice. Source 11 |
| Room | Off | Short reverb mixed in 20 dB under the voice (`--room-level`), without low end below 150 Hz. `--room` picks `studio` (0.2 s), `cozy` (0.3 s, dark), `booth` (0.14 s, recorded) or `off`. Mono files stay mono. Sources 12, 13 |
| Music track | With `--music-file` | Joins after the room, 9 dB under the voice |
| Autoduck | With music | Music 6 dB lower under speech (`--duck`). Multiband: up to 9 dB more per third octave where the voice needs room (`--carve`) |
| Loudness | On | As loud as the input, or `--loudness` in LUFS for stereo (mono gets 3 less). -1 dBTP limiter. Source 14 |

## Sources

1. Kitić, Bertin, Gribonval. Sparsity and Cosparsity for Audio Declipping, 2015. [doi](https://doi.org/10.1007/978-3-319-22482-4_28)
2. Záviška, Rajmic, Mokrý, Průša. A Proper Version of Synthesis-based Sparse Audio Declipper, 2019. [doi](https://doi.org/10.1109/icassp.2019.8682348)
3. Janssen, Veldhuis, Vries. Adaptive Interpolation of Discrete-Time Signals That Can Be Modeled as Autoregressive Processes, 1986. [doi](https://doi.org/10.1109/tassp.1986.1164824)
4. Nakatani et al. Speech Dereverberation Based on Variance-Normalized Delayed Linear Prediction (WPE), 2010. [doi](https://doi.org/10.1109/tasl.2010.2052251)
5. Lebart, Boucher, Denbigh. A New Method Based on Spectral Subtraction for Speech Dereverberation, Acta Acustica 87, 2001.
6. Habets, Gannot, Cohen. Late Reverberant Spectral Variance Estimation Based on a Statistical Model, 2009. [doi](https://doi.org/10.1109/lsp.2009.2024791)
7. Cohen, Berdugo. Speech Enhancement for Non-stationary Noise Environments (OMLSA), 2001. [doi](https://doi.org/10.1016/s0165-1684(01)00128-1)
8. Ephraim, Malah. Speech Enhancement Using a Minimum Mean-Square Error Log-Spectral Amplitude Estimator, 1985. [doi](https://doi.org/10.1109/tassp.1985.1164550)
9. Gerkmann, Hendriks. Unbiased MMSE-Based Noise Power Estimation With Low Complexity and Low Tracking Delay, 2012. [doi](https://doi.org/10.1109/tasl.2011.2180896)
10. Esch, Vary. Efficient Musical Noise Suppression for Speech Enhancement Systems, 2009. [doi](https://doi.org/10.1109/icassp.2009.4960607)
11. Byrne et al. An International Comparison of Long-Term Average Speech Spectra, J. Acoust. Soc. Am. 96, 1994.
12. Allen, Berkley. Image Method for Efficiently Simulating Small-Room Acoustics, 1979. [doi](https://doi.org/10.1121/1.382599)
13. Jeub, Schäfer, Vary. A Binaural Room Impulse Response Database for the Evaluation of Dereverberation Algorithms, 2009. [doi](https://doi.org/10.1109/icdsp.2009.5201259)
14. ITU-R BS.1770 and EBU R 128, through the `ebur128` crate.

The filters follow Robert Bristow-Johnson's [Audio EQ Cookbook](https://www.w3.org/TR/audio-eq-cookbook/).

## Build

    scripts/build.sh [windows]          # wizard and CLI into dist/
    scripts/bundle-plugin.sh [windows]  # plugin into dist/
    scripts/package.sh                  # Linux and Windows release files into dist/, needs podman
    scripts/dev.sh test

Windows builds cross-compile with mingw-w64.

## License

GPL-3.0-or-later, see [LICENSE](LICENSE). Parts by others:

| Part | License |
|---|---|
| `--denoise-style audacity`, after the noise reduction of [Audacity](https://github.com/audacity/audacity) 3.7 | GPL-3.0 |
| `booth` room, from the [Aachen Impulse Response database](https://www.iks.rwth-aachen.de/en/research/tools-downloads/databases/aachen-impulse-response-database) v1.4 | MIT, [text](crates/core/assets/AIR-LICENSE.txt) |
| [Symphonia](https://github.com/pdeljanov/Symphonia), reads audio files | MPL-2.0 |
| [ffmpeg](https://ffmpeg.org), in the Windows zip only | GPL-3.0 |
