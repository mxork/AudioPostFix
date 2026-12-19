# Splitting speech from music

Bandit v2 is the best first candidate: it is trained to split dialogue, music and effects, and works at 48 kHz. Its training set, DnR v3, has speech in more than 30 languages.

Status: the splitter was removed from voiceclean on 2026-12-18, with the neural deverb. The next section describes it as it was, and the direction at that time. The sections after it are the earlier research, written before any model was run.

## State and direction

### What is built

- The music branch of Bandit v2 runs through ONNX Runtime. The voice is the recording minus the music it returns.
- `--music remove` drops the music. `--music under` ducks it and mixes it back before the loudness stage.
- It runs after the clipping repair and before every stage that measures pauses.
- Pauses for the noise profile are found before the split. After it, only 2 clean pauses were left in `short2.wav`, against 12 before.
- Cost: about 1.1 s per second of audio per channel, on 7 of 8 cores. Two runs at once each take more than twice as long.

### How it scores

| Known mix | Voice SDR before | After |
|---|---|---|
| Music 9 dB under the voice | 8.7 dB | 24.6 dB |
| Music as loud as the voice | -0.3 dB | 20.5 dB |
| Voice alone | | 67 dB |

### The problem

Artifacts of the split can be heard once the denoiser has lowered the noise that hid them. They sound like voices in the next room, for example after "app" in `short2.wav` (5:17.0 to 5:29.0 of `example.opus`).

That clip has next to no music. The splitter still takes something out, mostly room noise:

| Half second from | Recording | Taken out as music |
|---|---|---|
| 2.0 s, speech | -22 dBFS | -73 dBFS |
| 0.5 s, pause | -45 dBFS | -53 dBFS |
| 11.0 s, pause | -44 dBFS | -51 dBFS |

In the pauses it takes out noise unevenly, so the rest flutters. Not everything after "app" comes from the split: a tone near 750 Hz, 18 dB above the noise, is there without it too.

### Timescale

The network makes no yes or no decision about music. It returns a gain for each frequency in each frame.

| What | Length |
|---|---|
| Frame | 43 ms, a new one every 10.7 ms |
| Segment the network sees at once | 8 s |
| Step between segments | 6 s, with 0.8 s fades at the edges |

### Direction: blend the original back in

Add a music detector on top of the network's output, and use the split only where there is music. Not built.

    music taken out   ▁▁▁▁▁▁▁▁▁▁▁▁▂▄▆███████████▆▄▂▁▁▁▁▁▁▁▁▁▁▁▁
    threshold         - - - - - - - - - - - - - - - - - - - - -

    original          ███████████▇▅▃▁             ▁▃▅▇█████████
    split voice                  ▁▃▅▇█████████████▇▅▃▁
                      |  no music |fade|   music  |fade| no music |

The two always add up to 1. Both come from the same recording in step, so the voice keeps its level through a fade.

- Decide on a slow measure of the removed signal, about 1 to 2 s. Proposed, untested.
- Fade over 0.3 to 0.5 s. Start the fade before the music does, which a whole file allows.
- Compare the removed level with the room noise, because in pauses the splitter takes noise for music.
- Start with one decision for all frequencies. A decision per band could follow, for music that covers only part of the range.
- Where there is music, the artifacts stay. The blend helps only elsewhere.
- Quiet music under the threshold would stay in. The threshold sets that trade.

### To check when this is picked up again

1. `short2.wav` with the blend must equal the version without a split.
2. The known mixes above must keep their scores.
3. `example.opus` near 0:15 has the most music of 9 places sampled, so fades can be heard there.


| Model | Trained for | Reported score | License |
|---|---|---|---|
| [Bandit v2](https://huggingface.co/rostrumstudios/bandit-v2) | Dialogue, music, effects | None found | Code Apache-2.0, weights CC BY-SA 4.0 |
| [BandIt Plus](https://github.com/ZFTurbo/Music-Source-Separation-Training/blob/016f103397b8ca83fd718aba530ca306485d93dd/README.md?plain=1) | Dialogue, music, effects | Speech 15.64 dB SDR on DnR | Weights unconfirmed |
| [CDX23 Demucs4](https://github.com/zfturbo/mvsep-cdx23-cinematic-sound-demixing) | Dialogue, music, effects | Mean 9.62 dB SDR, ensemble 10.16 | Unconfirmed |
| [Mel-Band RoFormer, Kim](https://huggingface.co/audiojs/mel-roformer) | Singing vocals | 12.08 dB SDR, 50 MUSDB18 previews | MIT, but [another page](https://huggingface.co/Ryan5453/unblend) says CC-BY-NC-SA |
| [HTDemucs FT](https://github.com/facebookresearch/demucs) | Singing vocals | 9.20 dB SDR on MUSDB HQ | Unconfirmed |

- DnR and MUSDB scores use different test sets, so the rows do not rank against each other.
- Vocal models probably keep sung vocals in the speech output, because singing is their target.
- Classical methods such as harmonic/percussive splitting, NMF and REPET are weak here (opinion). Voiced speech and music overlap in pitch and harmonics.
- DeepFilterNet's paper evaluates speech against noise, so it has no published evidence for music removal.
- Low-latency splitting costs quality: [HS-TasNet](https://arxiv.org/abs/2402.17701v1) scores 4.65 dB SDR at 23 ms.

## Integration

Written before the build. A splitter would run before the high-pass, gap detection and WPE. Music fills the pauses that the noise profile needs.

A Mel-Band RoFormer ONNX export exists and shares its publisher with dereverb-room, so the `ort` code in `crates/core/src/neural.rs` would transfer most directly. For Bandit v2, a [music-stem ONNX export](https://huggingface.co/Deno2026/bandit-v2-music-onnx) exists. Subtracting that stem would leave speech plus effects.

## Unverified

License and score details come from search summaries and mirror pages. The Bandit v2 Zenodo record (12701995) was not opened.
