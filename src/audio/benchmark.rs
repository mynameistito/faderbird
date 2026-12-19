use super::*;
use crate::signal::Analyzer;
use std::f32::consts::TAU;

const CASES: [(usize, usize); 3] = [(1, 1), (4, 2), (8, 4)];

// Loop a 250 ms syllable per voice, with distinct pitches and staggered envelopes.
// All frequencies complete an integer number of cycles in the loop.
fn source_block(tick: usize, input: usize, media: bool) -> Block {
    std::array::from_fn(|i| {
        let t = (tick * N + i) as f32 / 48_000.;
        if media {
            return [0.12 * (TAU * 440. * t).sin(), 0.1 * (TAU * 660. * t).sin()];
        }
        let phase = TAU * (132. + 16. * input as f32) * t;
        let voice = phase.sin() + 0.5 * (2. * phase).sin() + 0.25 * (3. * phase).sin();
        let envelope = 0.6 + 0.4 * (TAU * 4. * t + input as f32).sin();
        [0.12 * voice * envelope; 2]
    })
}

struct Pipeline {
    session: Session,
    sources: Vec<Vec<Block>>,
    blocks: Vec<Block>,
    chains: Vec<Chain>,
    outputs: Vec<(Ceiling, Analyzer)>,
    stats: Meters,
}

impl Pipeline {
    fn new(inputs: usize, outputs: usize) -> Result<Self> {
        let mut session = Session::default();
        for j in 0..outputs {
            session.outputs.push(Bus {
                device: Device {
                    id: format!("out-{j}"),
                    name: format!("Output {j}"),
                },
                duck_db: if inputs > 1 { 12. } else { 0. },
                ..Default::default()
            });
        }
        for i in 0..inputs {
            let device = if i > 0 && i == inputs - 1 {
                Device {
                    id: "loopback:player".into(),
                    name: "Player".into(),
                }
            } else {
                Device {
                    id: format!("mic-{i}"),
                    name: format!("Voice {i}"),
                }
            };
            let mut channel = Channel::new(device, outputs);
            channel.sends.fill(true);
            session.inputs.push(channel);
        }
        let sources = (0..25)
            .map(|tick| {
                session
                    .inputs
                    .iter()
                    .enumerate()
                    .map(|(i, ch)| source_block(tick, i, ch.source.media()))
                    .collect()
            })
            .collect();
        let chains = session
            .inputs
            .iter()
            .map(Chain::new)
            .collect::<Result<Vec<_>>>()?;
        let stats = Meters {
            controls: chains.iter().map(|fx| fx.controls().into()).collect(),
            ..Meters::for_session(&session)
        };
        Ok(Self {
            session,
            sources,
            blocks: vec![SILENCE; inputs],
            chains,
            outputs: (0..outputs)
                .map(|_| Ok((Ceiling::default(), Analyzer::new()?)))
                .collect::<Result<_>>()?,
            stats,
        })
    }

    // Restore the raw blocks outside the timed part of each tick.
    fn load_inputs(&mut self) {
        let tick = self.stats.frames as usize / N;
        self.blocks
            .copy_from_slice(&self.sources[tick % self.sources.len()]);
    }

    // Mirror the worker's primary capture paths and successful outputs without device I/O.
    fn tick(&mut self) -> Result<Option<Meters>> {
        let s = &self.session;
        let stats = &mut self.stats;
        let solo = s.inputs.iter().any(|ch| ch.solo);
        for (i, ch) in s.inputs.iter().enumerate() {
            let fx = &mut self.chains[i];
            let block = &mut self.blocks[i];
            let m = &mut stats.inputs[i];
            m.set_path(Path::Primary, &stats.capture_revisions[i]);
            let raw = capture_peak(block);
            let (processed, audible) = process_input(fx, ch, block, Some(&SILENCE), solo, false)?;
            let dry = fx.plugin_meter_dry();
            if m.plugin_meter_dry != dry {
                stats.reset_input_levels(i);
            }
            let m = &mut stats.inputs[i];
            m.plugin_meter_dry = dry;
            m.update_block(raw, processed, audible);
            m.gate_open = ch.active(Fx::Gate) && fx.open;
            for (window, block) in m.levels.iter_mut().zip(&fx.levels) {
                window.before = window.before.max(block.before);
                window.after = window.after.max(block.after);
                window.reduction_db = window.reduction_db.max(block.reduction_db);
            }
        }
        for (j, (ceiling, analyzer)) in self.outputs.iter_mut().enumerate() {
            let block = ceiling.mix_routed(
                s,
                j,
                self.blocks.iter().map(|block| (block, Path::Primary)),
                Some(stats),
            );
            let written = (block, WriteStatus::Continuous);
            stats.update_output(j, Some(&written), None, ceiling, analyzer, Analyzer::new)?;
        }
        // Match finish_block, returning the cloned report instead of sending it.
        stats.frames += N as u64;
        if stats.frames.is_multiple_of(4 * N as u64) {
            let report = stats.clone();
            stats.window_start = stats.frames;
            for input in &mut stats.inputs {
                input.window = WindowPeaks::default();
                input.levels = StageLevels::default();
            }
            return Ok(Some(report));
        }
        Ok(None)
    }
}

#[test]
fn mixer_pipeline_fixture() -> Result<()> {
    // Construct the DSP chains with the same stack budget as the live mixer.
    thread::Builder::new()
        .stack_size(MIXER_STACK_BYTES)
        .spawn(check_mixer_pipeline)?
        .join()
        .unwrap()
}

fn check_mixer_pipeline() -> Result<()> {
    for (inputs, outputs) in CASES {
        let mut pipeline = Pipeline::new(inputs, outputs)?;
        for tick in 1..=8 {
            pipeline.load_inputs();
            let report = pipeline.tick()?;
            assert_eq!(report.is_some(), matches!(tick, 4 | 8));
            assert_eq!(pipeline.stats.window_start, tick / 4 * 4 * N as u64);
            for input in &pipeline.stats.inputs {
                assert_eq!(input.window == WindowPeaks::default(), report.is_some());
                assert_eq!(
                    input.levels[Fx::Limit as usize].after > 0.,
                    report.is_none()
                );
            }
            let Some(report) = report else { continue };
            assert_eq!(report.frames, tick * N as u64);
            assert_eq!(report.window_start, (tick - 4) * N as u64);
            for input in &report.inputs {
                assert!(input.audible && input.peak > 0.);
                assert!(input.window.raw > 0.);
                assert!(input.window.stereo > 0. && input.window.mono > 0.);
                assert!(input.levels[Fx::Limit as usize].after > 0.);
            }
            for j in 0..outputs {
                assert!(report.window_delivered(j));
                assert!(report.outputs[j] > 0.);
                assert!(report.loudness[j].true_peak_dbtp.is_some());
                assert!(report.media_peak(0, j).is_none());
                if inputs > 1 {
                    assert!(report.loudness[j].duck_reduction_db > 0.);
                    let player = &report.inputs[inputs - 1];
                    let media = report.media_peak(inputs - 1, j).unwrap();
                    assert!(media.stereo > 0. && media.stereo < player.peak);
                    assert!(media.mono > 0. && media.mono < player.mono_peak);
                }
            }
        }
    }
    Ok(())
}

fn print_times(inputs: usize, outputs: usize, kind: &str, ns: &mut [u128]) {
    ns.sort_unstable();
    let n = ns.len();
    let median = ns[(n - 1) / 2].midpoint(ns[n / 2]);
    let percentile = |p: usize| ns[(p * n).div_ceil(100) - 1];
    let over = ns.iter().filter(|&&time| time > 10_000_000).count();
    eprintln!(
        "{inputs}x{outputs} {kind} n={n} ns/block: median={median} p95={} p99={} max={} over_10ms={over}",
        percentile(95),
        percentile(99),
        ns[n - 1],
    );
}

#[test]
#[ignore = "timing only, run in release mode with --ignored --nocapture"]
fn benchmark_mixer_pipeline() -> Result<()> {
    use std::hint::black_box;

    for (inputs, outputs) in CASES {
        let mut pipeline = Pipeline::new(inputs, outputs)?;
        for _ in 0..320 {
            pipeline.load_inputs();
            black_box(pipeline.tick()?);
        }
        // Include the three-second loudness window from the first timed report.
        for meter in &pipeline.stats.loudness {
            assert!(meter.short_term_lufs.is_some());
        }

        let mut reporting = Vec::with_capacity(1_000);
        let mut ordinary = Vec::with_capacity(3_000);
        for _ in 0..4_000 {
            pipeline.load_inputs();
            let start = Instant::now();
            let report = black_box(&mut pipeline).tick()?;
            // Charge the clone to this tick, but drop the report after timing.
            black_box(&report);
            let elapsed = start.elapsed().as_nanos();
            if report.is_some() {
                reporting.push(elapsed);
            } else {
                ordinary.push(elapsed);
            }
        }
        assert_eq!(reporting.len(), 1_000);
        assert_eq!(ordinary.len(), 3_000);
        print_times(inputs, outputs, "reporting", &mut reporting);
        print_times(inputs, outputs, "ordinary", &mut ordinary);
    }
    Ok(())
}
