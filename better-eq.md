# Better auto EQ: multiband and dynamic

Use two layers: a slow tone curve fitted to the whole file, then a 5-band dynamic EQ that cuts only when a band is loud for this voice. Both can run as one smoothed STFT gain. A third layer, narrow resonance suppression, is optional.

Status: research and measurement, dated 2026-12-18. No code was changed.

## What the current stage does

`suggest_eq` in `crates/core/src/analysis.rs` averages all speech frames and compares them with the Byrne 1994 speech spectrum in third octaves. It removes level and tilt, then picks up to 3 cuts of at most 4 dB with Q 1.2. The filters stay fixed for the whole file. Three weaknesses follow:

- One average hides problems that come and go.
- The target is an average over talkers, so a normal trait of one voice looks like a fault.
- The search starts at 200 Hz, where the pitch harmonics of many voices sit.

## Measurements on the two examples

Deviation from the Byrne curve after removing level and tilt, in dB. The spread columns are standard deviations across windows.

| File | Band | Mean | Spread, 3 s windows | Spread, 0.4 s windows | 0.4 s windows over +6 dB |
|---|---|---|---|---|---|
| example.opus, 5:00 to 15:00 | 250 Hz | -0.6 | 2.2 | 4.9 | 8% |
| | 500 Hz | -1.0 | 3.8 | 5.3 | 14% |
| | 1250 Hz | 2.7 | 3.0 | 6.5 | 29% |
| | 6300 Hz | 7.6 | 2.3 | 5.4 | 50% |
| example-sw.wav | 160 Hz | 9.1 | 0.2 | 4.5 | 94% |
| | 250 Hz | -3.9 | 5.2 | 7.5 | 6% |

- The average at 500 Hz is -1.0 dB, yet 14% of short windows exceed +6 dB. A static EQ cannot see or treat those.
- The spread over 3 s windows is 2 to 4 dB in most bands of `example.opus`. That movement supports a dynamic stage. Its music contributes an unknown share.
- The spread over 0.4 s windows is 4 to 6.5 dB. Much of it is probably vowels and consonants changing, so a fast correction toward a fixed target would flatten speech.
- In `example-sw.wav` the 160 Hz excess is steady at 9.1 dB. It is probably the speaker's pitch. The analyzer's suggested cut at 200 Hz (-2.4 dB) is probably a reaction to it.

`example-sw.wav` has 6.3 s of speech, so its 3 s figures rest on 2 windows.

## Methods

| Method | Mechanism | Suits | Weakness |
|---|---|---|---|
| Static matching EQ | Average spectrum against a target, one fixed curve | Microphone and room tone | Blind to change over time |
| Slow adaptive EQ | Same, refitted over 3 to 10 s of speech | A talker who moves or turns | Can follow content if too fast |
| Multiband compressor | Crossovers split the signal, each band gets a compressor | General level control | Crossover phase shift, and it acts on level alone |
| Dynamic parametric EQ | Bell or shelf filters, gain driven by a band detector | Boxiness, harshness, proximity bass | 4 to 6 bands need placing |
| Spectral dynamic EQ | Per-bin STFT gain where a bin exceeds its smoothed neighbourhood | Ringing, whistles, narrow room modes | Mistakes voice harmonics for resonances |
| Neural EQ | Network predicts EQ settings or a filter | Unknown microphones | Needs training data, and the results found cover instruments, not speech cleanup |

### Evidence

- [Ma, Reiss and Black (AES 134, 2013)](https://secure.aes.org/forum/pubs/conventions/?elib=16792) match audio to a target spectrum in real time. Their target comes from commercial music recordings.
- [US8965756](https://patents.google.com/patent/US8965756) covers automatic equalization of coloration in speech recordings. [US9536536](https://patents.google.com/patent/US9536536) weights several predetermined speech curves by signal conditions. Legal status was not checked.
- [Giannoulis, Massberg and Reiss (2012)](https://www.academia.edu/31481096/Digital_Dynamic_Range_Compressor_Design_A_Tutorial_and_Analysis) is the standard tutorial for threshold, ratio, knee and detector design. The same gain computer drives each dynamic EQ band.
- [soothe2](https://oeksound.com/manuals/soothe2/) is the commercial reference for resonance suppression. Its manual describes the behaviour. The algorithm is not published in the sources found.
- [ZL Equalizer 2](https://github.com/ZL-Audio/ZLEqualizer) is an open dynamic EQ with up to 24 bands, AGPLv3. Its sibling [ZL Spectrum Equalizer](https://bedroomproducersblog.com/2026/08/02/zl-spectrum-equalizer/) works on FFT bins, AGPLv3, version 0.0.1.
- [Automatic EQ with convolutional networks](https://arxiv.org/html/2407.16691v1) predicts parametric settings for instrument tracks.
- [Byrne et al. (1994)](https://researchers.mq.edu.au/en/publications/an-international-comparison-of-long-term-average-speech-spectra/) measured 12 languages. A [2026 Acta Acustica paper](https://acta-acustica.edpsciences.org/articles/aacus/pdf/2026/01/aacus260033.pdf) reports higher male than female levels at 100 and 125 Hz, so one target below 160 Hz does not fit all voices.

## Recommended design

### Layer 1, slow tone curve

1. Keep the Byrne comparison, and fit tilt and level as now.
2. Estimate the median pitch. Ignore deviations below about 1.5 times that pitch, so pitch harmonics are never called boxiness.
3. Smooth the deviation over one octave, halve it, and cap it at -4 and +2 dB.
4. Refit over 10 s speech windows only when the tone drifts. The measured 3 s spread gives the drift test.

### Layer 2, dynamic bands

| Band | Range | Fault | Max cut |
|---|---|---|---|
| Proximity | 100 to 200 Hz | Boom when close to the microphone | 5 dB |
| Box | 200 to 500 Hz | Boxy, muddy | 5 dB |
| Nasal | 700 to 1500 Hz | Honk | 4 dB |
| Harsh | 2 to 4.5 kHz | Shout, edge | 5 dB |
| Sibilance | 4.5 to 10 kHz | Replaces the current de-esser | 8 dB |

- The detector is band level minus full voice level, so quiet and loud passages are treated alike.
- The threshold is the 85th to 90th percentile of that band's own values over the file. The stage then cuts unusual moments for this speaker and leaves normal vowels alone.
- The whole file supplies the percentiles. A live version needs a running estimate over about 30 s.
- Start values (opinion): ratio 2:1, soft knee 6 dB, attack 20 ms, release 150 ms. Sibilance needs 1 ms and 40 ms, as the de-esser uses now.
- Detection pauses in gaps, using the existing speech threshold, so noise never drives the EQ.

### Layer 3, resonance suppression, optional

1. Compute a spectral envelope that skips pitch harmonics, by cepstral smoothing below the pitch period.
2. Compare it with a version smoothed over about one octave.
3. Cut bins that stand more than 6 dB above it and persist longer than about 100 ms.
4. Smooth gains over a third of an octave and cap them at 6 dB.

The 43 ms frame used at 48 kHz resolves individual pitch harmonics. Skipping step 1 would make the stage cut the voice's own harmonics.

## Implementation

The offline path should use one STFT gain for all layers. `Stft` exists, gains add in dB, and the result has no crossover phase shift. The gain curve must be smooth in frequency, because sharp curves cause time aliasing inside a frame.

At 48 kHz the hop is 10.7 ms, too coarse for a 1 ms sibilance attack. The sibilance band therefore stays in the time domain, as `DeEsser` does now.

The plugin should use time-domain bells. [Forum evidence](https://www.kvraudio.com/forum/viewtopic.php?p=7382640) favours the TPT state variable filter for moving gains, because direct-form biquads store state tied to their coefficients. The current `Biquad` is direct form II transposed. A cheaper option is `y = x + (g - 1) * band(x)` with a fixed bandpass, where only `g` moves. The de-esser already works that way.

Order: after noise and reverb removal, before the compressor. The EQ must see the cleaned voice, and the compressor should react to the corrected tone.

## Tests to write first

- A dry voice passes with under 1 dB of average change per band.
- A fixed +6 dB bell at 300 Hz on dry speech is cut by at least 3 dB.
- The same bell switched on for 5 s of every 15 s is cut only while it is on.
- A +10 dB resonance with Q 8 is reduced, and neighbouring thirds change by under 1 dB.
- Voices pitched at 90, 160 and 250 Hz trigger no cut at their pitch.

Build order: layer 2 with the pitch guard, then layer 1 changes, then layer 3 if listening tests still show ringing.

## Not verified

The search summaries supplied the paper, patent and soothe2 details. Only the ZL Equalizer 2 README was read directly. The band limits, thresholds and time constants are starting points without listening tests.
