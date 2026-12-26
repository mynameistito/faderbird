# Speech DSP verification

The mixer processes 480 stereo frames per block at 48 kHz. The echo canceller searches up to 625 ms of render history, then uses a 60 ms adaptive filter after the selected alignment. It ignores ambiguous periodic matches and requires two consistent searches before moving the filter. Residual suppression uses frequency-bin coherence and limits adaptation where a quiet near-end voice dominates individual bins.

An impulse in the isolated tests peaked at frame 240 with suppression alone and frame 0 with echo cancellation alone. These are 5 ms and 0 ms of additional processing delay, respectively. The original Sonora 0.3.0 configuration peaked at 7.08 ms and 9.08 ms on the same impulse.

## Synthetic signal comparisons

The noise fixture uses stationary broadband noise followed by a foreground signal. The stereo echo fixture uses independent room reflections, followed by strong and weak near-end signals. Echo and noise values below are energy reductions during the steady-state measurement windows.

| Fixture | Previous Blood | Current Blood | Original Sonora |
| --- | ---: | ---: | ---: |
| Stationary broadband noise | 10.29 dB | 11.96 dB | 14.69 dB |
| Stereo multipath echo | 35.68 dB | 36.09 dB | 40.77 dB |
| Echo path at 125 ms, with a 25 ms hint | −0.44 dB | 32.59 dB | |
| Path moved to 537 ms | −0.37 dB | 31.64 dB | |
| Path moved back to 38 ms | 37.24 dB | 32.27 dB | |

Foreground projection was 99.99% in the noise fixture. Near-end projection during strong and weak double talk was 100.00% and 101.03%, respectively. These measurements cover deterministic signals and do not predict acoustic performance on a particular microphone or speaker.

## Native mixer timing

Run this PowerShell command from `packages/dsp` in a workspace that includes `mixmodel`. Set both variables only in the benchmarking shell.

```powershell
$env:FADERBIRD_DSP_BENCH = '1'
$env:BLOOD_NO_VERDICT_CACHE = '1'
blood test src --release --engine native -k 'real-time mixer budget' --show-output
```

The test warms up for 120 blocks and measures 800 non-silent blocks per configuration. Every stereo mic enables echo cancellation, noise suppression, de-essing, and the default voice effects, feeds two output buses, and sees a delay change during the run. Wall-clock measurement surrounds the mixer call and excludes fixture generation.

| Ryzen 7 7700, Windows 11, Blood 0.0.22 | p50 | p95 | p99 | Blocks at or above 10 ms |
| --- | ---: | ---: | ---: | ---: |
| Previous Blood, 2 channels | 0.47 ms | 0.51 ms | 0.61 ms | 0 / 800 |
| Previous Blood, 4 channels | 0.89 ms | 1.09 ms | 1.79 ms | 0 / 800 |
| Current Blood, 2 channels | 0.51 ms | 0.56 ms | 0.61 ms | 0 / 800 |
| Current Blood, 4 channels | 0.97 ms | 1.24 ms | 1.98 ms | 1 / 800 |

The current repeat logged a 0.71 ms maximum for two channels and 68.54 ms for four. An earlier current run recorded five late blocks with two channels and none with four, with p99 of 4.39 ms and 6.25 ms, respectively. The benchmark asserts a p99 below the 10 ms block budget. Worst-case scheduling and device I/O deadlines remain unverified.
