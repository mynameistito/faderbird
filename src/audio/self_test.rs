//! Deterministic in-memory audio pipeline self-test.
//!
//! Exercises Faderbird's real DSP chain, bus mixer, sends, gain, mute, solo,
//! loudness analyzer, and channel/bus limiters on synthetic 48 kHz stereo
//! signals without touching devices, drivers, VST3 plug-ins, or the network.

use super::{Ceiling, Path, process_input};
use crate::{
    dsp::{Block, Chain, N, SILENCE, amp, db, peak},
    model::{Channel, Device, Fx, OutputMode, Session},
    signal::Analyzer,
};
use anyhow::{Result, ensure};
use std::{
    f32::consts::TAU,
    fmt::Write as _,
    io::{self, Write},
};

pub const LIMITATION: &str = "In-memory synthetic signal only. Does not verify physical microphones, speakers, virtual mic drivers, VST3 plugins, network, or OS audio endpoints.";

const SILENCE_CEILING: f32 = 1e-6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckResult {
    pub id: &'static str,
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub checks: Vec<CheckResult>,
    pub limitation: &'static str,
}

impl Report {
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }

    pub fn passed_count(&self) -> usize {
        self.checks.iter().filter(|c| c.passed).count()
    }

    pub fn failed_count(&self) -> usize {
        self.checks.iter().filter(|c| !c.passed).count()
    }

    pub fn format_text(&self) -> String {
        let mut out = String::new();
        let verdict = if self.passed() { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "Faderbird native audio self-test: {verdict} ({}/{} checks passed)",
            self.passed_count(),
            self.checks.len()
        );
        let _ = writeln!(out, "Desktop version: {}", env!("CARGO_PKG_VERSION"));
        let _ = writeln!(
            out,
            "Mode: deterministic in-memory DSP & bus mixing (48 kHz stereo, 10 ms blocks)"
        );
        let _ = writeln!(out);
        for check in &self.checks {
            let tag = if check.passed { "PASS" } else { "FAIL" };
            let _ = writeln!(out, "  [{tag}] {} -- {}", check.name, check.detail);
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "Limitation: {}", self.limitation);
        out
    }
}

pub fn run() -> Report {
    run_with_tap(|_, _| {})
}

pub fn run_cli() -> i32 {
    let report = run();
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    write_cli(&report, &mut stdout, &mut stderr)
}

pub fn write_cli(report: &Report, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let text = report.format_text();
    if report.passed() {
        let _ = out.write_all(text.as_bytes());
        let _ = out.flush();
        0
    } else {
        let _ = err.write_all(text.as_bytes());
        let _ = err.flush();
        1
    }
}

fn run_with_tap(mut tap: impl FnMut(&'static str, &mut Block)) -> Report {
    Report {
        checks: vec![
            check_silence(&mut tap),
            check_dsp_chain(&mut tap),
            check_send_and_gain(&mut tap),
            check_mute(&mut tap),
            check_solo(&mut tap),
            check_bus_mixing(&mut tap),
            check_output_modes(&mut tap),
            check_ducking(&mut tap),
            check_limiters(&mut tap),
        ],
        limitation: LIMITATION,
    }
}

fn all_finite(block: &Block) -> bool {
    block.iter().flatten().all(|sample| sample.is_finite())
}

fn format_db(level: f32) -> String {
    if level < 1e-5 {
        "-inf dBFS".into()
    } else {
        format!("{:.1} dBFS", db(level))
    }
}

fn sine_block(hz: f32, level_db: f32, start_frame: usize) -> Block {
    let scale = amp(level_db);
    std::array::from_fn(|i| {
        let s = (TAU * hz * (start_frame + i) as f32 / 48_000.).sin() * scale;
        [s, s]
    })
}

fn test_device(id: &str, name: &str) -> Device {
    Device {
        id: id.into(),
        name: name.into(),
    }
}

fn bypassed_channel(id: &str, name: &str, outputs: usize) -> Channel {
    let mut ch = Channel::new(test_device(id, name), outputs);
    for stage in &mut ch.stages {
        stage.on = false;
    }
    ch
}

fn process_channel(
    chain: &mut Chain,
    ch: &Channel,
    solo: bool,
    mut block: Block,
) -> Result<(Block, f32, bool)> {
    let (peaks, audible) = process_input(chain, ch, &mut block, Some(&SILENCE), solo, false)?;
    let [left, right] = peaks.stereo;
    Ok((block, left.max(right), audible))
}

// One 10 ms block of delay puts the last blocked sample in the first
// reopened block. Use the live input path, including its pre-mute meters.
fn check_reopen(
    probe: &'static str,
    mut ch: Channel,
    solo: bool,
    pressed: bool,
    tap: &mut impl FnMut(&'static str, &mut Block),
) -> Result<()> {
    ch.delay = 10.;
    ch.mono = false;
    let mut chain = Chain::new(&ch)?;
    let mut impulse = SILENCE;
    impulse[N - 1] = [0.75, -0.25];
    let mut block = impulse;
    let (_, audible) = process_input(&mut chain, &ch, &mut block, Some(&SILENCE), solo, pressed)?;
    ensure!(
        !audible && block == SILENCE,
        "{probe} did not block the input"
    );
    ensure!(
        chain.levels[Fx::HighPass as usize].before == 0.75,
        "{probe} lost pre-mute levels"
    );

    ch.mute = false;
    let mut tick = |mut block| -> Result<Block> {
        let (_, audible) = process_input(
            &mut chain,
            &ch,
            &mut block,
            Some(&SILENCE),
            false,
            ch.key != 0 && !pressed,
        )?;
        ensure!(audible, "{probe} did not reopen");
        Ok(block)
    };
    for i in 0..3 {
        let mut block = tick(SILENCE)?;
        tap(probe, &mut block);
        ensure!(block == SILENCE, "{probe} replayed audio in block {i}");
    }
    ensure!(
        tick(impulse)? == SILENCE && tick(SILENCE)? == impulse,
        "{probe} lost or mistimed fresh audio"
    );
    Ok(())
}

fn mix_bus(ceiling: &mut Ceiling, session: &Session, bus_index: usize, blocks: &[Block]) -> Block {
    ceiling.mix_routed(
        session,
        bus_index,
        blocks.iter().map(|b| (b, Path::Primary)),
        None,
    )
}

fn failed(id: &'static str, name: &'static str, err: anyhow::Error) -> CheckResult {
    CheckResult {
        id,
        name,
        passed: false,
        detail: format!("error: {err:#}"),
    }
}

fn check_silence(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "silence";
    const NAME: &str = "Silence baseline";
    let mut run = || -> Result<CheckResult> {
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));
        session
            .inputs
            .push(Channel::new(test_device("self-test:voice", "Voice"), 1));
        let mut chain = Chain::new(&session.inputs[0])?;
        let mut ceiling = Ceiling::default();
        let mut max_peak = 0f32;
        let mut finite = true;
        for _ in 0..10 {
            let (block, _, _) = process_channel(&mut chain, &session.inputs[0], false, SILENCE)?;
            let mut out = mix_bus(&mut ceiling, &session, 0, &[block]);
            tap("silence", &mut out);
            finite &= all_finite(&out);
            max_peak = max_peak.max(peak(&out));
        }
        let passed = finite && max_peak < SILENCE_CEILING && !chain.open;
        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "peak {}, gate {}, finite {}",
                format_db(max_peak),
                if chain.open { "open" } else { "closed" },
                if finite { "ok" } else { "no" }
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_dsp_chain(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "dsp_chain";
    const NAME: &str = "Voice DSP chain & gate";
    let mut run = || -> Result<CheckResult> {
        let mut ch = Channel::new(test_device("self-test:dsp", "Voice"), 1);
        if let Some(eq) = ch.stages.iter_mut().find(|s| s.kind == Fx::Eq) {
            eq.on = true;
            eq.values[4] = 3.0;
        }
        let mut chain = Chain::new(&ch)?;

        let mut quiet_peak = 0f32;
        let mut quiet_finite = true;
        for i in 0..10 {
            let mut block = sine_block(1200., -60., i * N);
            chain.run(&ch, &mut block, &SILENCE)?;
            tap("dsp_quiet", &mut block);
            quiet_finite &= all_finite(&block);
            quiet_peak = quiet_peak.max(peak(&block));
        }
        let quiet_open = chain.open;

        let mut tone_block = SILENCE;
        let mut tone_finite = true;
        for i in 0..30 {
            let mut block = sine_block(1200., -10., (10 + i) * N);
            chain.run(&ch, &mut block, &SILENCE)?;
            if i == 29 {
                tap("dsp_tone", &mut block);
            }
            tone_finite &= all_finite(&block);
            tone_block = block;
        }

        let tone_peak = peak(&tone_block);
        let tone_db = db(tone_peak);
        let hp = chain.levels[Fx::HighPass as usize];
        let eq = chain.levels[Fx::Eq as usize];
        let comp = chain.levels[Fx::Compress as usize];
        let hpf_ok = hp.before > 0.1 && hp.after >= hp.before * 0.9;
        let eq_boost_ok = eq.before > 0.1 && eq.after > eq.before * 1.25;
        let comp_ok = comp.reduction_db > 1.5;
        let passed = quiet_finite
            && tone_finite
            && !quiet_open
            && quiet_peak < amp(-55.)
            && chain.open
            && hpf_ok
            && eq_boost_ok
            && comp_ok
            && (-18.0..=-1.0).contains(&tone_db);

        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "quiet {} ({}), tone {} ({}, comp -{:.1} dB)",
                format_db(quiet_peak),
                if quiet_open { "open" } else { "gated" },
                format_db(tone_peak),
                if chain.open { "open" } else { "closed" },
                comp.reduction_db
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_send_and_gain(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "send_and_gain";
    const NAME: &str = "Send routing & gain";
    let mut run = || -> Result<CheckResult> {
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));
        session.add_bus(test_device("self-test:monitor", "Monitor"));
        session.outputs[1].gain = -3.0;

        let mut ch0 = bypassed_channel("self-test:in0", "Voice", 2);
        ch0.sends = vec![true, false];
        ch0.send_gain = vec![0.0, 0.0];

        let mut ch1 = bypassed_channel("self-test:in1", "Music", 2);
        ch1.gain = -3.0;
        ch1.sends = vec![false, true];
        ch1.send_gain = vec![0.0, -6.0];

        session.inputs.push(ch0);
        session.inputs.push(ch1);

        let mut chains = [
            Chain::new(&session.inputs[0])?,
            Chain::new(&session.inputs[1])?,
        ];
        let mut ceilings = [Ceiling::default(), Ceiling::default()];

        let mut main_out = SILENCE;
        let mut monitor_out = SILENCE;
        for i in 0..4 {
            let (b0, _, _) = process_channel(
                &mut chains[0],
                &session.inputs[0],
                false,
                sine_block(1000., -18., i * N),
            )?;
            let (b1, _, _) = process_channel(
                &mut chains[1],
                &session.inputs[1],
                false,
                sine_block(600., -18., i * N),
            )?;
            let blocks = [b0, b1];
            main_out = mix_bus(&mut ceilings[0], &session, 0, &blocks);
            monitor_out = mix_bus(&mut ceilings[1], &session, 1, &blocks);
        }
        tap("send_main", &mut main_out);
        tap("send_monitor", &mut monitor_out);

        // Disable the send to bus 0 and confirm bus 0 drops to silence.
        session.inputs[0].sends[0] = false;
        let (b0, _, _) = process_channel(
            &mut chains[0],
            &session.inputs[0],
            false,
            sine_block(1000., -18., 4 * N),
        )?;
        let (b1, _, _) = process_channel(
            &mut chains[1],
            &session.inputs[1],
            false,
            sine_block(600., -18., 4 * N),
        )?;
        let mut off_out = mix_bus(&mut ceilings[0], &session, 0, &[b0, b1]);
        tap("send_off", &mut off_out);

        let main_peak = peak(&main_out);
        let monitor_peak = peak(&monitor_out);
        let off_peak = peak(&off_out);
        let finite = all_finite(&main_out) && all_finite(&monitor_out) && all_finite(&off_out);
        let main_ok = (db(main_peak) + 18.0).abs() < 0.3;
        let monitor_ok = (db(monitor_peak) + 30.0).abs() < 0.3;
        let off_ok = off_peak < SILENCE_CEILING;
        let passed = finite && main_ok && monitor_ok && off_ok;

        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "main {}, monitor {}, send-off {}",
                format_db(main_peak),
                format_db(monitor_peak),
                format_db(off_peak)
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_mute(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "mute_control";
    const NAME: &str = "Input & bus mute";
    let mut run = || -> Result<CheckResult> {
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));
        let mut ch = bypassed_channel("self-test:in", "Voice", 1);
        ch.sends[0] = true;
        session.inputs.push(ch);

        let mut chain = Chain::new(&session.inputs[0])?;
        let mut ceiling = Ceiling::default();

        // Active path.
        let (b_active, _, audible_active) = process_channel(
            &mut chain,
            &session.inputs[0],
            false,
            sine_block(1000., -12., 0),
        )?;
        let mut active_out = mix_bus(&mut ceiling, &session, 0, &[b_active]);
        tap("mute_active", &mut active_out);

        // Input mute: DSP still runs pre-mute, bus output must be silent.
        session.inputs[0].mute = true;
        let (b_muted, processed_muted, audible_muted) = process_channel(
            &mut chain,
            &session.inputs[0],
            false,
            sine_block(1000., -12., N),
        )?;
        let mut input_muted_out = mix_bus(&mut ceiling, &session, 0, &[b_muted]);
        tap("mute_input", &mut input_muted_out);
        check_reopen("unmute", session.inputs[0].clone(), false, false, tap)?;

        // Bus mute: input audible, Ceiling::mix must output silence and reset ceiling.
        session.inputs[0].mute = false;
        session.outputs[0].mute = true;
        let (b_bus_muted, _, audible_bus_muted) = process_channel(
            &mut chain,
            &session.inputs[0],
            false,
            sine_block(1000., -12., 2 * N),
        )?;
        let mut bus_muted_out = mix_bus(&mut ceiling, &session, 0, &[b_bus_muted]);
        tap("mute_bus", &mut bus_muted_out);

        let mut keyed = session.inputs[0].clone();
        keyed.key = 0x76; // F7, injected without querying the OS.
        keyed.talk = true;
        check_reopen("hold_to_talk", keyed.clone(), false, false, tap)?;
        keyed.talk = false;
        check_reopen("hold_to_mute", keyed, false, true, tap)?;

        let active_peak = peak(&active_out);
        let in_mute_peak = peak(&input_muted_out);
        let bus_mute_peak = peak(&bus_muted_out);
        let finite =
            all_finite(&active_out) && all_finite(&input_muted_out) && all_finite(&bus_muted_out);
        let passed = finite
            && audible_active
            && (db(active_peak) + 12.0).abs() < 0.3
            && !audible_muted
            && processed_muted > amp(-13.0)
            && in_mute_peak < SILENCE_CEILING
            && audible_bus_muted
            && bus_mute_peak < SILENCE_CEILING
            && (ceiling.gain - 1.0).abs() < 1e-6;

        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "active {}, input mute {}, bus mute {}",
                format_db(active_peak),
                format_db(in_mute_peak),
                format_db(bus_mute_peak)
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_solo(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "solo_control";
    const NAME: &str = "Solo isolation";
    let mut run = || -> Result<CheckResult> {
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));

        let mut ch0 = bypassed_channel("self-test:in0", "Mic A", 1);
        ch0.sends[0] = true;
        let mut ch1 = bypassed_channel("self-test:in1", "Mic B", 1);
        ch1.sends[0] = true;
        ch1.solo = true;

        session.inputs.push(ch0);
        session.inputs.push(ch1);

        let mut chains = [
            Chain::new(&session.inputs[0])?,
            Chain::new(&session.inputs[1])?,
        ];
        let mut ceiling = Ceiling::default();

        let solo = session.inputs.iter().any(|c| c.solo);
        let (b0, _, aud0) = process_channel(
            &mut chains[0],
            &session.inputs[0],
            solo,
            sine_block(1000., -12., 0),
        )?;
        let (b1, _, aud1) = process_channel(
            &mut chains[1],
            &session.inputs[1],
            solo,
            sine_block(440., -18., 0),
        )?;
        let mut solo_out = mix_bus(&mut ceiling, &session, 0, &[b0, b1]);
        tap("solo_active", &mut solo_out);

        // Muting the soloed channel must still keep the non-soloed channel blocked.
        session.inputs[1].mute = true;
        let solo = session.inputs.iter().any(|c| c.solo);
        let (b0_m, _, aud0_m) = process_channel(
            &mut chains[0],
            &session.inputs[0],
            solo,
            sine_block(1000., -12., N),
        )?;
        let (b1_m, _, aud1_m) = process_channel(
            &mut chains[1],
            &session.inputs[1],
            solo,
            sine_block(440., -18., N),
        )?;
        let mut solo_muted_out = mix_bus(&mut ceiling, &session, 0, &[b0_m, b1_m]);
        tap("solo_muted", &mut solo_muted_out);
        check_reopen("clear_solo", session.inputs[0].clone(), solo, false, tap)?;

        let solo_peak = peak(&solo_out);
        let muted_peak = peak(&solo_muted_out);
        let finite = all_finite(&solo_out) && all_finite(&solo_muted_out);
        let passed = finite
            && !aud0
            && aud1
            && (db(solo_peak) + 18.0).abs() < 0.3
            && !aud0_m
            && !aud1_m
            && muted_peak < SILENCE_CEILING;

        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "soloed ch2 {} (ch1 blocked), muted solo {}",
                format_db(solo_peak),
                format_db(muted_peak)
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_bus_mixing(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "bus_mixing";
    const NAME: &str = "Bus summing & loudness";
    let mut run = || -> Result<CheckResult> {
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));

        let mut ch0 = bypassed_channel("self-test:sum0", "Source A", 1);
        ch0.sends[0] = true;
        let mut ch1 = bypassed_channel("self-test:sum1", "Source B", 1);
        ch1.sends[0] = false;
        session.inputs.push(ch0);
        session.inputs.push(ch1);

        let mut chains = [
            Chain::new(&session.inputs[0])?,
            Chain::new(&session.inputs[1])?,
        ];
        let mut ceiling = Ceiling::default();

        // Reference level with one source active.
        let (single_a, _, _) = process_channel(
            &mut chains[0],
            &session.inputs[0],
            false,
            sine_block(1000., -18., 0),
        )?;
        let (single_b, _, _) = process_channel(
            &mut chains[1],
            &session.inputs[1],
            false,
            sine_block(1000., -18., 0),
        )?;
        let single_out = mix_bus(&mut ceiling, &session, 0, &[single_a, single_b]);
        let single_peak = peak(&single_out);

        // Sum two coherent in-phase sources and feed EBU R128 loudness analyzer (440 ms).
        session.inputs[1].sends[0] = true;
        let mut analyzer = Analyzer::new()?;
        let mut last_out = SILENCE;
        let mut loudness = Default::default();
        let mut finite = true;
        for i in 0..44 {
            let tone = sine_block(1000., -18., (i + 1) * N);
            let (b0, _, _) = process_channel(&mut chains[0], &session.inputs[0], false, tone)?;
            let (b1, _, _) = process_channel(&mut chains[1], &session.inputs[1], false, tone)?;
            let mut mixed = mix_bus(&mut ceiling, &session, 0, &[b0, b1]);
            if i == 43 {
                tap("bus_sum", &mut mixed);
            }
            finite &= all_finite(&mixed);
            loudness = analyzer.push(&mixed, ceiling.gain)?;
            last_out = mixed;
        }

        let summed_peak = peak(&last_out);
        let gain_delta = db(summed_peak) - db(single_peak);
        let momentary = loudness.momentary_lufs;
        let true_peak = loudness.true_peak_dbtp;
        let lufs_ok = momentary.is_some_and(|v| v.is_finite() && (v + 12.0).abs() < 0.6);
        let tp_ok = true_peak.is_some_and(|v| v.is_finite() && (v + 12.0).abs() < 0.6);
        let passed = finite && (gain_delta - 6.02).abs() < 0.3 && lufs_ok && tp_ok;

        let tp_str = true_peak.map_or_else(|| "n/a".into(), |v| format!("{v:.1} dBTP"));
        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "{} -> {} (+{:.1} dB), true peak {}",
                format_db(single_peak),
                format_db(summed_peak),
                gain_delta,
                tp_str
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

fn check_output_modes(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    let mut session = Session::default();
    session.add_bus(test_device("self-test:main", "Main"));
    session.add_bus(test_device("self-test:monitor", "Monitor"));
    let mut source = bypassed_channel("self-test:stereo", "Stereo", 2);
    source.sends.fill(true);
    session.inputs.push(source);

    let mut input = [[0.75, -0.25]; N];
    input[0] = [1.5, -1.5];
    input[1] = [1.5, 0.];
    let mut expected = [[0.25; 2]; N];
    expected[0] = [0.; 2];
    expected[1] = [0.75; 2];
    session.outputs[1].mode = OutputMode::Mono;
    let mut monitor = mix_bus(&mut Ceiling::default(), &session, 1, &[input]);
    tap("output_mono", &mut monitor);

    let asymmetric = [[0.75, -0.25]; N];
    session.outputs[1].mode = OutputMode::Swap;
    let mut swapped = mix_bus(&mut Ceiling::default(), &session, 1, &[asymmetric]);
    tap("output_swap", &mut swapped);
    let main = mix_bus(&mut Ceiling::default(), &session, 0, &[asymmetric]);
    CheckResult {
        id: "output_modes",
        name: "Output modes",
        passed: monitor == expected && swapped == [[-0.25, 0.75]; N] && main == asymmetric,
        detail: format!(
            "stereo {:?}, mono {:?}, swapped {:?}, opposite phase {}",
            main[2],
            monitor[2],
            swapped[2],
            format_db(monitor[0][0].abs())
        ),
    }
}

fn check_ducking(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    let mut session = Session::default();
    session.add_bus(test_device("self-test:main", "Main"));
    session.add_bus(test_device("self-test:monitor", "Monitor"));
    session.outputs[0].duck_db = 12.;
    session.outputs[1].duck_db = 24.;
    session
        .inputs
        .push(bypassed_channel("self-test:mic", "Voice", 2));
    let mut player = bypassed_channel("loopback:player", "Music", 2);
    player.sends.fill(true);
    session.inputs.push(player);

    // A voiced syllable on the left and a steady reference tone on the right
    // let us measure both signals independently after mixing.
    let mut speech = SILENCE;
    let music = sine_block(1000., -16., 0).map(|[s, _]| [0., s]);
    let mut main = Ceiling::default();
    let mut monitor = Ceiling::default();
    let mut talking = SILENCE;
    let mut independent = SILENCE;
    for block in 0..12 {
        speech = std::array::from_fn(|i| {
            let t = (block * N + i) as f32 / 48_000.;
            let phase = TAU * (160. * t + 90. * t * t);
            let voice = phase.sin() + 0.5 * (2. * phase).sin() + 0.25 * (3. * phase).sin();
            [0.1 * voice * (TAU * 4. * t).sin(), 0.]
        });
        talking = mix_bus(&mut main, &session, 0, &[speech, music]);
        independent = mix_bus(&mut monitor, &session, 1, &[speech, music]);
    }
    tap("duck_talking", &mut talking);
    tap("duck_monitor", &mut independent);
    let mut recovered = SILENCE;
    for _ in 0..110 {
        recovered = mix_bus(&mut main, &session, 0, &[SILENCE, music]);
    }
    tap("duck_release", &mut recovered);
    let reduction = db(peak(&music)) - db(super::BlockPeaks::measure(&talking).stereo[1]);
    let residual = db(peak(&music)) - db(peak(&recovered));
    let passed = all_finite(&talking)
        && all_finite(&recovered)
        && talking
            .iter()
            .zip(speech)
            .all(|(out, mic)| out[0] == mic[0])
        && independent == music
        && (reduction - 12.).abs() < 0.05
        && residual.abs() < 0.05;
    CheckResult {
        id: "ducking",
        name: "Media ducking",
        passed,
        detail: format!(
            "music reduced {reduction:.1} dB, after release {residual:.1} dB, monitor {}",
            if independent == music {
                "unchanged"
            } else {
                "changed"
            }
        ),
    }
}

fn check_limiters(tap: &mut impl FnMut(&'static str, &mut Block)) -> CheckResult {
    const ID: &str = "limiter_ceiling";
    const NAME: &str = "Channel & bus limiter";
    let mut run = || -> Result<CheckResult> {
        // Channel limiter stage at default -1.0 dBFS ceiling.
        let mut ch = bypassed_channel("self-test:hot", "Hot", 1);
        if let Some(limit) = ch.stages.iter_mut().find(|s| s.kind == Fx::Limit) {
            limit.on = true;
        }
        let mut chain = Chain::new(&ch)?;
        let mut ch_block = SILENCE;
        let mut ch_finite = true;
        for i in 0..6 {
            let mut block = sine_block(1000., 6.0, i * N);
            chain.run(&ch, &mut block, &SILENCE)?;
            if i == 5 {
                tap("limit_channel", &mut block);
            }
            ch_finite &= all_finite(&block);
            ch_block = block;
        }
        let ch_peak = peak(&ch_block);
        let ch_gr = chain.levels[Fx::Limit as usize].reduction_db;
        let ch_ok =
            ch_finite && ch_peak <= amp(-1.0) + 0.002 && ch_peak > amp(-2.0) && ch_gr >= 5.0;

        // Bus stereo-linked ceiling limiter at 0.988 (-0.1 dBFS).
        let mut session = Session::default();
        session.add_bus(test_device("self-test:main", "Main"));
        let mut raw = bypassed_channel("self-test:raw", "Raw", 1);
        raw.sends[0] = true;
        session.inputs.push(raw);

        let hot = [[1.6, 0.4]; N];
        let mut ceiling = Ceiling::default();
        let mut bus_block = mix_bus(&mut ceiling, &session, 0, &[hot]);
        tap("limit_bus", &mut bus_block);
        let bus_peak = peak(&bus_block);
        let bus_finite = all_finite(&bus_block);
        let ratio_ok =
            bus_block[0][0].abs() > 0.1 && (bus_block[0][1] / bus_block[0][0] - 0.25).abs() < 0.005;
        let bus_ok =
            bus_finite && (0.980..=0.9885).contains(&bus_peak) && ratio_ok && ceiling.gain < 0.7;

        let passed = ch_ok && bus_ok;
        Ok(CheckResult {
            id: ID,
            name: NAME,
            passed,
            detail: format!(
                "ch {} (-{:.1} dB GR), bus {}, stereo {}",
                format_db(ch_peak),
                ch_gr,
                format_db(bus_peak),
                if ratio_ok { "linked" } else { "unlinked" }
            ),
        })
    };
    run().unwrap_or_else(|e| failed(ID, NAME, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn duck_session() -> Session {
        let mut session = Session::default();
        session.add_bus(test_device("out", "Main"));
        session.outputs[0].duck_db = 12.;
        let mut app = bypassed_channel("pid:7:123", "Player", 1);
        app.sends[0] = true;
        session.inputs.push(app);
        session.inputs.push(bypassed_channel("mic", "Voice", 1));
        session
    }

    #[test]
    fn ducking_only_responds_to_audible_mics_in_the_output_mode() {
        let mut session = duck_session();
        let mut bus = Ceiling::default();
        let music = [[0.125; 2]; N];
        let opposite = [[0.25, -0.25]; N];
        session.outputs[0].mode = OutputMode::Mono;
        assert_eq!(mix_bus(&mut bus, &session, 0, &[music, opposite]), music);
        assert_eq!(bus.ducking.reduction_db(), 0.);
        session.outputs[0].mode = OutputMode::Swap;
        mix_bus(&mut bus, &session, 0, &[music, opposite]);
        assert!(bus.ducking.reduction_db() > 0.);
    }

    #[test]
    fn duck_meter_waits_for_a_newly_enabled_send() {
        let mut s = crate::State::test_state();
        s.session = duck_session();
        s.session.outputs[0].duck_db = 24.;
        s.session.inputs[0].sends[0] = false;
        s.engine = Some(crate::audio::test_engine());
        s.meters = crate::audio::Meters::for_session(&s.session);
        s.meters.frames = N as u64;
        s.meters.inputs[0].update_peaks(
            super::super::BlockPeaks::measure(&[[amp(-60.); 2]; N]),
            true,
        );
        s.meters.inputs[0].raw = amp(-60.);
        s.meters.loudness[0].duck_reduction_db = 24.;
        s.session.inputs[0].sends[0] = true;
        let report = crate::signal::report(&s, 0);
        let path = &report["routes"][0];
        assert_eq!(path["status"], "Updating meters");
        assert_eq!(path["why_silent"]["status"], "Updating meters");
        assert_eq!(path["passing"], false);
        assert_eq!(path["signal_present"], false);
        assert!(path["contribution_peak_db"].is_null());
        s.meters.media[0] = Some(crate::audio::MediaPeak {
            stereo: amp(-84.),
            mono: amp(-84.),
        });
        let route = crate::signal::route(&s, 0, 0);
        assert_eq!(route.label, "Media ducked");
        assert!(!route.signal_present);
    }

    #[test]
    fn duck_meter_discards_only_the_reset_inputs_history_on_every_output() {
        let mut session = duck_session();
        session.add_bus(test_device("phones", "Phones"));
        session.inputs[1].source = test_device("loopback:music", "Music");
        for bus in &mut session.outputs {
            bus.duck_db = 24.;
        }
        for ch in &mut session.inputs {
            ch.sends.fill(true);
        }
        let mut meters = crate::audio::Meters::for_session(&session);
        let before = [[amp(-36.); 2]; N];
        let after = [[amp(-60.); 2]; N];
        let gains = [amp(-24.); N];
        for m in &mut meters.inputs {
            m.update_peaks(super::super::BlockPeaks::measure(&before), true);
        }
        for j in 0..2 {
            meters.measure_media(
                &session,
                j,
                [(&before, Path::Primary); 2].into_iter(),
                &gains,
            );
        }
        meters.reset_input_levels(0);
        meters.inputs[0].update_peaks(super::super::BlockPeaks::measure(&after), true);
        for j in 0..2 {
            meters.measure_media(
                &session,
                j,
                [(&after, Path::Primary); 2].into_iter(),
                &gains,
            );
            let preview = meters.media_peak(0, j).unwrap();
            let other = meters.media_peak(1, j).unwrap();
            assert!((db(preview.stereo) + 84.).abs() < 0.01);
            assert!((db(preview.mono) + 84.).abs() < 0.01);
            assert!(other.stereo > crate::signal::FLOOR && other.mono > crate::signal::FLOOR);
        }
    }

    #[test]
    fn duck_release_cannot_lift_a_decaying_peak_above_the_actual_signal() {
        let mut s = crate::State::test_state();
        s.session = duck_session();
        s.session.outputs[0].duck_db = 24.;
        s.engine = Some(crate::audio::test_engine());
        s.meters = crate::audio::Meters::for_session(&s.session);
        let mut bus = Ceiling::default();
        let voice = [[0.2, 0.]; N];
        for _ in 0..12 {
            mix_bus(&mut bus, &s.session, 0, &[SILENCE, voice]);
        }
        s.meters.inputs[0].audible = true;
        for n in 0..60 {
            let media = if n == 0 {
                [[0., amp(-58.)]; N]
            } else {
                SILENCE
            };
            let speech = if n == 0 { voice } else { SILENCE };
            let mixed = bus.mix_routed(
                &s.session,
                0,
                [(&media, Path::Primary), (&speech, Path::Primary)].into_iter(),
                Some(&mut s.meters),
            );
            let peak = super::super::BlockPeaks::measure(&media);
            s.meters.inputs[0].raw = peak.stereo[1];
            s.meters.inputs[0].update_peaks(peak, true);
            s.meters.loudness[0].duck_reduction_db = bus.ducking.reduction_db();
            s.meters.frames += N as u64;
            assert!(mixed.iter().all(|x| x[1].abs() < crate::signal::FLOOR));
            let route = crate::signal::route(&s, 0, 0);
            assert!(
                !route.signal_present,
                "block {n} reported {}",
                db(route.contribution)
            );
        }
    }
    #[test]
    fn ducking_tracks_speech_sample_by_sample_and_releases_across_blocks() {
        let session = duck_session();
        let mut bus = Ceiling::default();
        let music = [[0.2, -0.1]; N];
        let mut voice = SILENCE;
        voice[N / 2][1] = -0.1;
        let first = mix_bus(&mut bus, &session, 0, &[music, voice]);
        assert_eq!(&first[..N / 2], &music[..N / 2]);
        assert!((0.199..0.2).contains(&first[N / 2][0]));
        assert!(first.windows(2).all(|w| w[0][0] >= w[1][0]));
        assert!(first[N - 1][0] > 0.2 * amp(-12.));

        // A single peak holds across a short pause, with linked stereo gain.
        let mut held = SILENCE;
        for _ in 0..16 {
            held = mix_bus(&mut bus, &session, 0, &[music, SILENCE]);
        }
        assert!((bus.ducking.reduction_db() - 12.).abs() < 0.01);
        assert!((held[0][0] - 0.2 * amp(-12.)).abs() < 1e-5);
        assert_eq!(held[0][1], -0.5 * held[0][0]);
        let mut previous = held[N - 1][0];
        for i in 0..190 {
            let out = mix_bus(&mut bus, &session, 0, &[music, SILENCE]);
            for [left, _] in out {
                assert!((0.0..0.0001).contains(&(left - previous)));
                previous = left;
            }
            if i == 12 {
                assert!((0.12..0.16).contains(&previous));
            }
        }
        assert_eq!(previous, 0.2);
        assert_eq!(bus.ducking.reduction_db(), 0.);
    }

    #[test]
    fn ducking_uses_each_mic_after_send_gain_and_only_at_its_destination() {
        let mut s = duck_session();
        s.inputs.push(bypassed_channel("other", "Other mic", 1));
        s.inputs
            .push(bypassed_channel("loopback:music", "Playback", 1));
        s.add_bus(test_device("monitor", "Monitor"));
        for ch in &mut s.inputs {
            ch.sends.fill(true);
        }
        s.outputs[1].duck_db = 24.;
        s.inputs[1].send_gain = vec![0., 6.];
        s.inputs[3].send_gain = vec![-6., -6.];
        let saved = s.clone();
        let mut buses = [Ceiling::default(), Ceiling::default()];
        let app = [[0., 0.1]; N];
        let mic = [[amp(-36.), 0.]; N];
        let other = [[0.01, 0.]; N];
        let playback = [[0., 0.2]; N];
        let blocks = [app, mic, other, playback];
        let music = 0.1 + 0.2 * amp(-6.);
        for _ in 0..12 {
            // Neither mic exceeds the threshold here, even though their sum does.
            let quiet = mix_bus(&mut buses[0], &s, 0, &blocks);
            assert_eq!(quiet, [[amp(-36.) + 0.01, music]; N]);
            let talk = mix_bus(&mut buses[1], &s, 1, &blocks);
            assert!(talk.iter().all(|f| f[0] == amp(-36.) * amp(6.) + 0.01));
        }
        let out = mix_bus(&mut buses[1], &s, 1, &blocks);
        assert!((out[0][1] - music * amp(-24.)).abs() < 1e-5);
        assert_eq!(buses[0].ducking.reduction_db(), 0.);
        assert!((buses[1].ducking.reduction_db() - 24.).abs() < 0.01);
        assert!(s == saved);
    }

    #[test]
    fn muted_gated_solo_blocked_unrouted_and_offline_mics_cannot_duck() -> Result<()> {
        let mut s = duck_session();
        let music = [[0.25; 2]; N];
        let voice = [[0.1; 2]; N];
        for mode in ["mute", "gate", "solo", "push", "unrouted", "quiet"] {
            let mut session = s.clone();
            match mode {
                "mute" => session.inputs[1].mute = true,
                "gate" => {
                    let gate = session.inputs[1]
                        .stages
                        .iter_mut()
                        .find(|st| st.kind == Fx::Gate)
                        .unwrap();
                    gate.on = true;
                    gate.values[0] = -10.;
                }
                "solo" => session.inputs[0].solo = true,
                "push" => session.inputs[1].key = 0x76,
                "unrouted" => session.inputs[1].sends[0] = false,
                _ => {}
            }
            let mic = &session.inputs[1];
            let mut chain = Chain::new(mic)?;
            let mut bus = Ceiling::default();
            let solo = session.inputs.iter().any(|ch| ch.solo);
            let raw = if mode == "quiet" { SILENCE } else { voice };
            let (block, _, _) = process_channel(&mut chain, mic, solo, raw)?;
            assert_eq!(
                mix_bus(&mut bus, &session, 0, &[music, block]),
                music,
                "{mode}"
            );
            assert_eq!(bus.ducking.reduction_db(), 0., "{mode}");
        }
        let mut bus = Ceiling::default();
        let offline = [(&music, Path::Primary), (&voice, Path::Offline)];
        assert_eq!(bus.mix_routed(&s, 0, offline.into_iter(), None), music);
        s.inputs[1].source = test_device("loopback:paused", "Playback");
        let backup = [(&music, Path::Primary), (&voice, Path::Backup)];
        for _ in 0..12 {
            bus.mix_routed(&s, 0, backup.into_iter(), None);
        }
        let out = bus.mix_routed(&s, 0, backup.into_iter(), None);
        assert!((out[0][0] - (0.1 + 0.25 * amp(-12.))).abs() < 1e-5);
        Ok(())
    }

    #[test]
    fn ducking_precedes_output_gain_and_the_stereo_limiter() {
        let mut session = duck_session();
        session.outputs[0].gain = 6.;
        let mut bus = Ceiling::default();
        for _ in 0..12 {
            mix_bus(&mut bus, &session, 0, &[SILENCE, [[0.05; 2]; N]]);
        }
        assert_eq!(bus.gain, 1.);
        let out = mix_bus(&mut bus, &session, 0, &[[[0.8, 0.4]; N], [[0.7, 0.]; N]]);
        let ratio = 0.4 * amp(-12.) / (0.7 + 0.8 * amp(-12.));
        assert!(bus.gain < 1.);
        assert!((peak(&out) - 0.988).abs() < 1e-5);
        assert!(out.iter().all(|[l, r]| (r / l - ratio).abs() < 1e-5));
    }

    #[test]
    fn ducking_resets_on_mute_or_disable_and_preserves_the_original_sum() {
        let mut s = duck_session();
        let mut bus = Ceiling::default();
        let voice = [[0.25, 0.]; N];
        let music = [[0., 0.5]; N];
        for mute in [true, false] {
            mix_bus(&mut bus, &s, 0, &[music, voice]);
            assert!(bus.ducking.reduction_db() > 0.);
            s.outputs[0].mute = mute;
            s.outputs[0].duck_db = if mute { 12. } else { 0. };
            let out = mix_bus(&mut bus, &s, 0, &[music, SILENCE]);
            assert_eq!(out, if mute { SILENCE } else { music });
            s.outputs[0].mute = false;
            s.outputs[0].duck_db = 12.;
            assert_eq!(mix_bus(&mut bus, &s, 0, &[music, SILENCE]), music);
        }
        s.outputs[0].duck_db = 0.;
        s.inputs
            .push(bypassed_channel("loopback:music", "Playback", 1));
        s.inputs[2].sends[0] = true;
        s.inputs[1].send_gain[0] = -1.5;
        // Grouping the two media sends would change the first left sample
        // from exactly zero to the very quiet microphone sample.
        let music = [[1., -0.3]; N];
        let voice = [[1e-8, 0.4]; N];
        let mut legacy = Ceiling::default();
        for level in [1., -0.8, 0.1, 0.01] {
            let playback = [[-level, level]; N];
            let blocks = [music, voice, playback];
            let expected = legacy.mix(
                &s.outputs[0],
                [(&music, 0.), (&voice, -1.5), (&playback, 0.)].into_iter(),
            );
            let actual = mix_bus(&mut bus, &s, 0, &blocks);
            assert!(
                actual
                    .as_flattened()
                    .iter()
                    .zip(expected.as_flattened())
                    .all(|(a, b)| a.to_bits() == b.to_bits())
            );
        }
    }

    #[test]
    fn muted_delay_is_visible_to_meters_and_compare_but_never_routed() -> Result<()> {
        let mut ch = bypassed_channel("mic", "Voice", 1);
        ch.mono = false;
        ch.pan = 0.5;
        ch.delay = 10.;
        ch.mute = true;
        let mut live = Chain::new(&ch)?;
        let mut compare = Chain::new(&ch)?;
        let mut impulse = SILENCE;
        impulse[N - 1] = [0.75, -0.25];
        for (mut block, expected) in [(impulse, [0.; 2]), (SILENCE, [0.375, 0.25])] {
            let mut rendered = block;
            compare.run(&ch, &mut rendered, &SILENCE)?;
            let (meter, audible) =
                process_input(&mut live, &ch, &mut block, Some(&SILENCE), false, false)?;
            assert!(!audible && block == SILENCE);
            assert_eq!(meter.stereo, expected);
            assert_eq!(rendered[N - 1], [expected[0], -expected[1]]);
        }
        // Increasing the delay must not recover old audio even after wraparound.
        ch.mute = false;
        ch.delay = 1000.;
        let mut fresh = SILENCE;
        fresh[0] = [0.5, 0.125];
        for i in 0..100 {
            let input = if i == 0 { fresh } else { SILENCE };
            let (block, _, audible) = process_channel(&mut live, &ch, false, input)?;
            assert!(audible && block == SILENCE, "replay at block {i}");
        }
        let (block, _, _) = process_channel(&mut live, &ch, false, SILENCE)?;
        fresh[0][0] *= 0.5;
        assert!(block == fresh);
        Ok(())
    }

    #[test]
    fn reopening_discards_queued_audio_and_effect_tails() -> Result<()> {
        for kind in [
            Fx::HighPass,
            Fx::LowPass,
            Fx::Eq,
            Fx::DeEss,
            Fx::Pitch,
            Fx::Reverb,
            Fx::Suppression,
            Fx::Echo,
        ] {
            let mut ch = bypassed_channel("mic", "Voice", 1);
            ch.delay = 25.;
            let effect = ch.stages.iter_mut().find(|s| s.kind == kind).unwrap();
            effect.on = true;
            if kind == Fx::Eq {
                effect.values[4] = 6.;
            }
            let mut chain = Chain::new(&ch)?;
            let mut impulse = SILENCE;
            impulse[N - 1] = [0.75; 2];
            for muted in [false, true] {
                ch.mute = muted;
                let mut block = impulse;
                let (processed, audible) =
                    process_input(&mut chain, &ch, &mut block, Some(&SILENCE), false, false)?;
                assert_eq!(audible, !muted);
                assert_eq!(processed.stereo, [0.; 2]);
                assert!(block == SILENCE);
            }
            ch.mute = false;
            for i in 0..16 {
                let mut block = SILENCE;
                let (_, audible) =
                    process_input(&mut chain, &ch, &mut block, Some(&SILENCE), false, false)?;
                assert!(audible);
                assert!(block == SILENCE, "{kind:?} block {i} peak {}", peak(&block));
            }
        }
        Ok(())
    }

    #[test]
    fn a_missing_echo_reference_blocks_the_mic_before_processing() -> Result<()> {
        let mut ch = bypassed_channel("mic", "Voice", 1);
        ch.stages
            .iter_mut()
            .find(|s| s.kind == Fx::Echo)
            .unwrap()
            .on = true;
        ch.delay = 10.;
        let mut chain = Chain::new(&ch)?;
        let mut block = [[0.5; 2]; N];
        let (_, audible) = process_input(&mut chain, &ch, &mut block, None, false, false)?;
        assert!(!audible && block == SILENCE);
        assert_eq!(chain.levels[Fx::Echo as usize].before, 0.);
        for _ in 0..3 {
            let (block, _, audible) = process_channel(&mut chain, &ch, false, SILENCE)?;
            assert!(audible && block == SILENCE);
        }
        Ok(())
    }

    #[test]
    fn blocked_speech_cannot_mix_with_the_first_fresh_audio() -> Result<()> {
        for kind in [Fx::Suppression, Fx::Echo] {
            let mut ch = bypassed_channel("mic", "Voice", 1);
            ch.stages.iter_mut().find(|s| s.kind == kind).unwrap().on = true;
            ch.delay = 10.;
            ch.mute = true;
            let mut live = Chain::new(&ch)?;
            let mut control = Chain::new(&ch)?;
            let mut impulse = SILENCE;
            impulse[N - 1] = [0.75; 2];
            process_channel(&mut live, &ch, false, impulse)?;
            process_channel(&mut control, &ch, false, SILENCE)?;
            ch.mute = false;
            let mut heard = false;
            for input in [sine_block(1000., -12., 0), SILENCE, SILENCE, SILENCE] {
                let (actual, _, _) = process_channel(&mut live, &ch, false, input)?;
                let (expected, _, _) = process_channel(&mut control, &ch, false, input)?;
                assert!(actual == expected, "{kind:?} replayed blocked input");
                heard |= peak(&actual) > 0.;
            }
            assert!(heard, "{kind:?} failed to pass fresh input");
        }
        Ok(())
    }

    #[test]
    fn self_test_passes_deterministically() {
        let first = run();
        let second = run();
        assert_eq!(first, second, "self-test output must be deterministic");
        assert!(
            first.passed(),
            "expected all checks to pass:\n{}",
            first.format_text()
        );
        assert_eq!(first.checks.len(), 9);
        assert_eq!(first.failed_count(), 0);
        assert!(first.limitation.contains("physical microphones"));
        let text = first.format_text();
        let mut lines = text.lines();
        assert_eq!(
            lines.next(),
            Some("Faderbird native audio self-test: PASS (9/9 checks passed)")
        );
        assert_eq!(
            lines.next(),
            Some(concat!("Desktop version: ", env!("CARGO_PKG_VERSION")))
        );
        assert!(text.contains("Limitation:"));
    }

    #[test]
    fn cli_exit_codes_and_streams_match_report_status() {
        let pass_report = run();
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(write_cli(&pass_report, &mut out, &mut err), 0);
        assert_eq!(out, pass_report.format_text().as_bytes());
        assert!(err.is_empty());

        let fail_report = run_with_tap(|probe, block| {
            if probe == "silence" {
                *block = [[0.05; 2]; N];
            }
        });
        assert!(!fail_report.passed());
        let mut out = Vec::new();
        let mut err = Vec::new();
        assert_eq!(write_cli(&fail_report, &mut out, &mut err), 1);
        assert!(out.is_empty());
        let stderr = String::from_utf8(err).unwrap();
        assert_eq!(stderr, fail_report.format_text());
        assert!(stderr.contains("FAIL"));
        assert!(stderr.contains("[FAIL] Silence baseline"));
    }

    #[test]
    fn detects_faults_in_every_check() {
        type FaultCase = (&'static str, &'static str, fn(&mut Block));
        let cases: &[FaultCase] = &[
            ("silence", "silence", |b| *b = [[0.01; 2]; N]),
            ("dsp_quiet", "dsp_chain", |b| *b = [[0.05; 2]; N]),
            ("dsp_tone", "dsp_chain", |b| *b = SILENCE),
            ("dsp_tone", "dsp_chain", |b| b[0][0] = f32::NAN),
            ("send_main", "send_and_gain", |b| *b = [[0.5; 2]; N]),
            ("send_monitor", "send_and_gain", |b| *b = SILENCE),
            ("send_off", "send_and_gain", |b| *b = [[0.02; 2]; N]),
            ("mute_active", "mute_control", |b| *b = SILENCE),
            ("mute_input", "mute_control", |b| *b = [[0.02; 2]; N]),
            ("mute_bus", "mute_control", |b| *b = [[0.02; 2]; N]),
            ("unmute", "mute_control", |b| b[0][0] = 0.5),
            ("hold_to_talk", "mute_control", |b| b[0][0] = 0.5),
            ("hold_to_mute", "mute_control", |b| b[0][0] = 0.5),
            ("solo_active", "solo_control", |b| *b = [[0.25; 2]; N]),
            ("solo_muted", "solo_control", |b| *b = [[0.02; 2]; N]),
            ("clear_solo", "solo_control", |b| b[0][0] = 0.5),
            ("bus_sum", "bus_mixing", |b| {
                for sample in b.iter_mut().flatten() {
                    *sample *= 0.5;
                }
            }),
            ("output_mono", "output_modes", |b| b[0] = [0.75; 2]),
            ("output_swap", "output_modes", |b| b[0].swap(0, 1)),
            ("duck_talking", "ducking", |b| *b = SILENCE),
            ("duck_monitor", "ducking", |b| *b = SILENCE),
            ("duck_release", "ducking", |b| *b = SILENCE),
            ("limit_channel", "limiter_ceiling", |b| *b = [[1.2; 2]; N]),
            ("limit_bus", "limiter_ceiling", |b| *b = [[1.2, 0.3]; N]),
            ("limit_bus", "limiter_ceiling", |b| *b = [[0.985, 0.985]; N]),
        ];

        for &(probe_name, expected_id, corrupt) in cases {
            let report = run_with_tap(|probe, block| {
                if probe == probe_name {
                    corrupt(block);
                }
            });
            assert!(
                !report.passed(),
                "fault on probe {probe_name} should fail report"
            );
            let target = report
                .checks
                .iter()
                .find(|c| c.id == expected_id)
                .expect("expected check present");
            assert!(
                !target.passed,
                "fault on probe {probe_name} should fail check {expected_id}, got: {}",
                target.detail
            );
        }
    }
}
