use super::{Action, Inspector, State};
mod compare;
pub(super) use compare::{Comparison, TAB as COMPARE, poll as poll_comparison};
mod credits;
mod desk;
mod matrix;
mod meters;
pub(super) use desk::Desk;
pub(super) const TUNE: usize = 6;
pub(super) const PROFILES: usize = 7;
mod equalizer;
#[cfg(windows)]
mod general;
mod guide;
pub(super) use credits::Credits;
pub(crate) use guide::why_silent_summary;
pub(super) use guide::{Guide, observe as observe_guide};
mod preset_view;
mod profiles;
mod route_status;
pub(crate) use route_status::MicrophoneStatus;
use route_status::{HeaderAction, ViewStatus};
mod self_test;
mod source_edit;
use crate::{
    dsp::{LEVEL_READOUT_MIN, StageLevel, db},
    launch::{Startup, StartupFailure},
    model::{Channel, Device, Fx, OutputMode, Param, Stage},
};
pub(super) use profiles::Profiles;
use rune::{
    Color, Cx, Drag, El, LineCap, Phase, ScrollSpec, Shape, canvas, col, el, row, text,
    tok::TextStyle,
};
pub(super) use self_test::SelfTest;
use serde_json::{Value, json};
pub(super) use source_edit::SourceEdit;
pub(crate) use source_edit::{active_send_ids, replace_input};

const BG: u32 = 0x101115;
const PANEL: u32 = 0x191a20;
const RAISED: u32 = 0x22242c;
const LINE: u32 = 0x30313a;
const WHITE: u32 = 0xf4f3f6;
const MUTED: u32 = 0xa2a5b3;
const DIM: u32 = 0x828697;
const RED: u32 = 0xff5369;
const WINE: u32 = 0x39222c;
const BEFORE: u32 = 0x95afff;
const GREEN: u32 = 0x70f5c0;
fn c(hex: u32) -> Color {
    Color::srgb(hex)
}
fn label(s: impl Into<String>, size: f32, weight: f32, color: u32) -> El {
    text(s.into())
        .font(TextStyle::new(size, weight))
        .color(c(color))
}
fn single_line_input(edit: &rune::TextEdit, style: TextStyle, inset: f32) -> El {
    let input = rune::text_input(edit, style).single_line().padding(inset);
    // Rune otherwise omits the last text run when the field is cleared.
    // AT-SPI needs a caret to keep EditableText available even at length zero.
    if edit.text.is_empty() && edit.preedit().is_none() && !edit.is_secure() {
        input.text_geometry([rune::TextGeometryLine {
            range: 0..0,
            rect: [inset, inset, 0., style.line_px()],
            carets: vec![inset],
        }])
    } else {
        input
    }
}
fn body(s: impl Into<String>) -> El {
    label(s, 14., 500., WHITE)
}
fn fine(s: impl Into<String>) -> El {
    label(s, 12., 450., MUTED)
}
fn mono(s: impl Into<String>, color: u32) -> El {
    text(s.into())
        .font(TextStyle::new(12., 550.).mono())
        .color(c(color))
}
fn title(s: impl Into<String>) -> El {
    label(s, 19., 650., WHITE)
}
fn cap(s: &str) -> El {
    text(s)
        .font(TextStyle::new(11., 700.).tracking(1.35))
        .color(c(MUTED))
}
fn line() -> El {
    el().h(1.).w_full().fill(c(LINE))
}
fn space() -> El {
    el().grow(1.)
}
fn bar() -> El {
    row().center_y().gap(10.)
}
fn panel() -> El {
    col()
        .padding(18.)
        .gap(14.)
        .radius(14.)
        .fill(c(PANEL))
        .border(1., c(LINE))
}
fn scroll(id: &str) -> El {
    col()
        .key(id)
        .grow(1.)
        .gap(10.)
        .scroll(ScrollSpec::default())
}
fn button(s: impl Into<String>, active: bool, f: impl Fn(&mut State) + 'static) -> El {
    button_base(s, active).on_press(f)
}
fn button_base(s: impl Into<String>, active: bool) -> El {
    let (button, text) = button_parts(s, active);
    button.h(32.).child(text)
}
fn button_parts(s: impl Into<String>, active: bool) -> (El, El) {
    let name = s.into();
    let button = bar()
        .px(12.)
        .center()
        .radius(7.)
        .fill(c(if active { WINE } else { RAISED }))
        .border(1., c(if active { 0x75404b } else { LINE }))
        .hover(c(0x353641))
        .role("button")
        .label(&name)
        .focusable(true);
    let text = label(name, 13., 600., if active { RED } else { WHITE });
    (button, text)
}
fn toggle(name: &str, on: bool, f: impl Fn(&mut State) + 'static) -> El {
    el().role("switch")
        .label(name)
        .checked(on)
        .focusable(true)
        .on_press(f)
        .size(34., 20.)
        .radius(10.)
        .fill(c(if on { RED } else { 0x40424e }))
        .hover(c(if on { 0xff798b } else { 0x585b68 }))
        .child(
            el().size(14., 14.)
                .radius(7.)
                .fill(c(if on { WHITE } else { 0xb8bac4 }))
                .absolute(if on { 17. } else { 3. }, 3.),
        )
}
pub struct NumberEdit {
    key: String,
    field: rune::TextEdit,
    invalid: bool,
}
#[derive(Clone, PartialEq, Eq)]
pub struct StageDrag {
    source: String,
    kind: Fx,
    from: usize,
    target: usize,
    order: Vec<Fx>,
}

// A live drag can survive a frame that removes a device over MCP, reorders
// stages, or refreshes endpoints. Resolve the original target before writing.
fn input_index(s: &State, id: &str) -> Option<usize> {
    s.session.inputs.iter().position(|ch| ch.source.id == id)
}
fn output_index(s: &State, id: &str) -> Option<usize> {
    s.session.outputs.iter().position(|b| b.device.id == id)
}
fn selected_input<'a>(s: &'a mut State, id: &str) -> Option<&'a mut Channel> {
    s.session
        .inputs
        .get_mut(s.selected)
        .filter(|ch| ch.source.id == id)
}
fn selected_stage<'a>(s: &'a mut State, id: &str, kind: Fx) -> Option<&'a mut Stage> {
    if s.inspector != Inspector::Effect || s.fx != kind {
        return None;
    }
    selected_input(s, id)?
        .stages
        .iter_mut()
        .find(|stage| stage.kind == kind)
}

#[derive(Debug, PartialEq, Eq)]
enum FaderEdit {
    Rejected,
    // System volume commands and unchanged mixer values both keep a drag active.
    Accepted,
    MixerChanged,
}

impl FaderEdit {
    fn finish(self, s: &mut State, key: &str) -> bool {
        if self == Self::MixerChanged {
            s.changed();
        } else if s.number.as_ref().is_some_and(|draft| draft.key == key) {
            s.number = None;
        }
        self != Self::Rejected
    }
}

fn set_mixer_value(slot: &mut f32, value: f32) -> FaderEdit {
    // The session can change between ticks of the same drag.
    if *slot == value {
        return FaderEdit::Accepted;
    }
    *slot = value;
    FaderEdit::MixerChanged
}

fn input_gain(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if let Some(ch) = s.session.inputs.iter_mut().find(|ch| ch.source.id == id) {
            set_mixer_value(&mut ch.gain, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn output_gain(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if let Some(bus) = s.session.outputs.iter_mut().find(|b| b.device.id == id) {
            set_mixer_value(&mut bus.gain, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn output_ducking(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if let Some(j) = s.desk.selected(&s.session)
            && s.session.outputs[j].device.id == id
        {
            set_mixer_value(&mut s.session.outputs[j].duck_db, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn send_gain(id: String, output: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if let Some(j) = output_index(s, &output)
            && let Some(ch) = s.session.inputs.iter_mut().find(|ch| ch.source.id == id)
            && let Some(slot) = ch.send_gain.get_mut(j)
        {
            set_mixer_value(slot, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn stage_param(
    id: String,
    kind: Fx,
    param: usize,
) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if let Some(stage) = selected_stage(s, &id, kind)
            && let Some(slot) = stage.values.get_mut(param)
        {
            set_mixer_value(slot, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn plugin_control(
    id: String,
    plugin: Option<std::path::PathBuf>,
    control: u32,
) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if s.inspector != Inspector::Effect || s.fx != Fx::Plugin {
            return FaderEdit::Rejected;
        }
        let known = s
            .meters
            .controls
            .get(s.selected)
            .is_some_and(|controls| controls.iter().any(|(cid, _, _)| *cid == control));
        if !known {
            return FaderEdit::Rejected;
        }
        if let Some(ch) = selected_input(s, &id)
            && ch.plugin == plugin
        {
            let value = value / 100.;
            if let Some(slot) = ch.controls.get_mut(&control) {
                return set_mixer_value(slot, value);
            }
            // The first explicit setting persists an override even at the plugin default.
            ch.controls.insert(control, value);
            FaderEdit::MixerChanged
        } else {
            FaderEdit::Rejected
        }
    }
}
fn input_pan(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if s.inspector == Inspector::Input
            && let Some(ch) = selected_input(s, &id)
        {
            set_mixer_value(&mut ch.pan, value / 100.)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn input_delay(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if s.inspector == Inspector::Input
            && let Some(ch) = selected_input(s, &id)
        {
            set_mixer_value(&mut ch.delay, value)
        } else {
            FaderEdit::Rejected
        }
    }
}
fn playback_volume(id: String) -> impl Fn(&mut State, f32) -> FaderEdit + Clone {
    move |s, value| {
        if !s.devices.volumes.contains_key(&id) || !s.devices.outputs.iter().any(|dev| dev.id == id)
        {
            return FaderEdit::Rejected;
        }
        if let Err(e) = s.set_volume(id.clone(), Some(value), None) {
            s.error = e.to_string();
            FaderEdit::Rejected
        } else {
            FaderEdit::Accepted
        }
    }
}

fn slider(
    s: &State,
    key: String,
    p: Param,
    v: f32,
    width: f32,
    apply: impl Fn(&mut State, f32) -> FaderEdit + Clone + 'static,
) -> El {
    fader(s, key, p, v, width, None, apply)
}
fn fader(
    s: &State,
    key: String,
    p: Param,
    v: f32,
    width: f32,
    caption: Option<(El, bool)>,
    apply: impl Fn(&mut State, f32) -> FaderEdit + Clone + 'static,
) -> El {
    let (name, lo, hi, _, unit) = p;
    let ticks_per_unit = if hi - lo >= 30. || unit == "st" {
        1.
    } else {
        10.
    };
    let step = 1. / ticks_per_unit;
    let x = ((v - lo) / (hi - lo)).clamp(0., 1.) * (width - 12.);
    let formatted = if unit == "%" {
        format!("{}", (v * 10000.).round() / 10000.)
    } else {
        v.to_string()
    };
    let editing = s.number.as_ref().filter(|draft| draft.key == key);
    let dimmed = caption.as_ref().is_some_and(|(_, active)| !active);
    let track_key = format!("{key}Track");
    // Keep the value and suffix in the same column while the editor is open.
    let field_width = if width < 250. { 82. } else { 96. };
    let digits = field_width - 14. - if unit.is_empty() { 0. } else { 23. };
    let number_style = TextStyle::new(13., 550.).mono().lh(18.);
    let field_shell = |content: El| {
        let mut field = bar()
            .key(format!("{key}Value"))
            .size(field_width, 28.)
            .px(7.)
            .gap(4.)
            .radius(6.)
            .child(content);
        if !unit.is_empty() {
            field = field.child(mono(unit, MUTED));
        }
        field
    };
    let set_key = key.clone();
    let value = if let Some(draft) = editing {
        let apply = apply.clone();
        let draft_key = key.clone();
        let submit = move |s: &mut State| {
            let Some(draft) = s.number.as_mut() else {
                return;
            };
            if draft.key != draft_key {
                return;
            }
            if let Ok(n) = draft.field.text.trim().replace('−', "-").parse::<f32>()
                && (lo..=hi).contains(&n)
            {
                apply(s, if n == 0. { 0. } else { n }).finish(s, &draft_key);
            } else {
                draft.invalid = true;
            }
        };
        let enter = submit.clone();
        let input = single_line_input(&draft.field, number_style, 0.)
            .key("numberField")
            .label(name)
            .size(digits, 18.)
            .color(c(WHITE))
            .on_edit_opt(|s: &mut State| s.number.as_mut().map(|d| &mut d.field))
            .on_submit(move |s: &mut State, _| enter(s))
            .on_escape(|s: &mut State, _| s.number = None);
        let action = |key: &str, name: &str, glyph: &str, color: u32| {
            el().key(key)
                .size(24., 26.)
                .center()
                .radius(5.)
                .fill(c(0x303139))
                .hover(c(0x42434d))
                .role("button")
                .label(name)
                .focusable(true)
                .child(label(glyph, 15., 600., color))
        };
        bar()
            .gap(4.)
            .child(
                action("cancelNumber", "Cancel edit", "×", MUTED)
                    .on_press(|s: &mut State| s.number = None),
            )
            .child(action("applyNumber", "Apply value", "✓", GREEN).on_press(submit))
            .child(
                field_shell(input)
                    .fill(c(BG))
                    .border(1., c(if draft.invalid { RED } else { GREEN })),
            )
    } else {
        bar()
            .key(&key)
            .radius(6.)
            .fill(c(if dimmed { 0x262830 } else { 0x303139 }))
            .hover(c(0x42434d))
            .role("button")
            .focusable(true)
            .label(format!("Edit {name}"))
            .child(field_shell(
                text(&formatted)
                    .font(number_style)
                    .color(c(if dimmed { MUTED } else { WHITE }))
                    .w(digits),
            ))
            .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                let mut field = rune::TextEdit::new(formatted.clone());
                field.set_selection(0, field.text.len());
                s.number = Some(NumberEdit {
                    key: key.clone(),
                    field,
                    invalid: false,
                });
                tx.focus("numberField", true);
            })
    };
    let set = move |s: &mut State, u: f32| {
        // Dividing by 10 rounds tenths like typed decimals, unlike multiplying by 0.1.
        let value = (u * ticks_per_unit).round() / ticks_per_unit;
        apply(s, value.clamp(lo, hi)).finish(s, &set_key)
    };
    let step_value = set.clone();
    let set_value = set.clone();
    let unity = if caption.is_some() && lo < 0. && hi > 0. {
        // 0 dB is the same reference level on every channel in this column.
        el().size(2., 10.)
            .radius(1.)
            .fill(c(MUTED))
            .absolute(5. + (-lo / (hi - lo)) * (width - 12.), 5.)
    } else {
        el()
    };
    let caption = match caption {
        Some(_) if editing.is_some() => space(),
        Some((caption, _)) => caption.grow(1.),
        None => body(name).grow(1.).wrap(),
    };
    let mut field = col()
        .gap(4.)
        .w(width)
        .child(bar().gap(4.).child(caption).child(value))
        .child(
            el().size(width, 20.)
                .key(track_key)
                .role("slider")
                .label(name)
                .focusable(true)
                .range_value(v as f64, lo as f64, hi as f64)
                .range_step(step as f64)
                .on_step(move |s: &mut State, n, _| {
                    let _ = step_value(s, v + n as f32 * step);
                })
                .on_set_value(move |s: &mut State, u, _| {
                    let _ = set_value(s, u as f32);
                })
                .on_drag(move |s: &mut State, d: &mut Drag, tx| {
                    if !d.cancelled() {
                        if set(
                            s,
                            lo + ((d.x - 6.) / (width - 12.)).clamp(0., 1.) * (hi - lo),
                        ) {
                            tx.instant()
                        } else {
                            tx.cancel_pointer()
                        }
                    }
                })
                .child(
                    el().size(width, 4.)
                        .radius(2.)
                        .fill(c(0x393b46))
                        .absolute(0., 8.),
                )
                .child(
                    el().size(x + 6., 4.)
                        .radius(2.)
                        .fill(c(if dimmed { 0x646876 } else { RED }))
                        .absolute(0., 8.),
                )
                .child(unity)
                .child(
                    el().size(12., 12.)
                        .radius(6.)
                        .fill(c(if dimmed { MUTED } else { WHITE }))
                        .absolute(x, 4.),
                ),
        );
    if editing.is_some_and(|draft| draft.invalid) {
        field = field.child(label(format!("Enter {lo} to {hi} {unit}"), 12., 500., RED))
    }
    field
}
fn meter(p: f32, w: f32) -> El {
    meter_range(p, w, 60.)
}
fn meter_range(p: f32, w: f32, range: f32) -> El {
    let f = ((db(p) + range) / range).clamp(0., 1.);
    el().size(w, 7.).fill(c(0x353641)).radius(3.5).child(
        el().size(f * w, 7.)
            .radius(3.5)
            .fill(c(if p > 0.93 { RED } else { GREEN })),
    )
}

fn readout(p: f32) -> String {
    if p < LEVEL_READOUT_MIN {
        "−∞ dB".into()
    } else {
        format!("{:.1} dB", db(p))
    }
}
fn logo() -> El {
    thread_local! {
        static MARK: rune::Pixels = {
            let rgba = include_bytes!(concat!(env!("OUT_DIR"), "/faderbird-mark.rgba"));
            rune::Pixels::from_rgba(160, 160, rgba.to_vec())
        };
    }
    let mark = MARK.with(|p| el().size(40., 40.).pixels(p));
    bar().gap(12.).child(mark).child(
        text("Faderbird")
            .font(TextStyle::new(21., 800.).tracking(0.3))
            .color(c(WHITE)),
    )
}
fn navigate(s: &mut State, tab: usize) {
    s.number = None;
    s.source_edit.clear();
    if tab != 4 {
        s.self_test.close();
    }
    s.profiles_ui.clear_confirmations();
    if tab == 4
        && s.tab != 4
        && let Some(j) = s.desk.selected(&s.session)
    {
        s.guide
            .set_signal_output(s.session.outputs[j].device.id.clone());
    }
    s.set_tab(tab);
    match tab {
        1 => s.refresh_devices(),
        2 => s.nvidia(Action::Refresh),
        _ => {}
    }
}

fn navigation_button(tab: usize, name: &str, active: bool) -> El {
    bar()
        .key(format!("nav{tab}"))
        .h(36.)
        .px(12.)
        .radius(8.)
        .fill(c(if active { 0x2b2c35 } else { BG }))
        .hover(c(RAISED))
        .role("button")
        .label(name)
        .focusable(true)
        .on_press(move |s: &mut State| navigate(s, tab))
        .child(label(name, 14., 600., if active { WHITE } else { MUTED }))
}

fn settings_open(s: &State) -> bool {
    #[cfg(windows)]
    if s.tab == general::TAB {
        return true;
    }
    matches!(s.tab, 1 | 2 | 3 | 5)
}

fn top(s: &State, status: &ViewStatus<'_>) -> El {
    let tabs = bar()
        .gap(4.)
        .child(navigation_button(
            0,
            "Mixer",
            matches!(s.tab, 0 | PROFILES | guide::TAB),
        ))
        .child(navigation_button(
            TUNE,
            "Tune",
            matches!(s.tab, TUNE | COMPARE),
        ))
        .child(navigation_button(4, "Signal check", s.tab == 4))
        .child(navigation_button(1, "Settings", settings_open(s)));
    let head = status.header();
    // A redraw while the pointer is down must not transfer the press to a new action.
    let (key, background, foreground) = match head.action {
        HeaderAction::Start => ("headerStart", GREEN, 0x101c19),
        HeaderAction::Stop => ("headerStop", WINE, RED),
        HeaderAction::OpenRouting => ("headerRouting", GREEN, 0x101c19),
        HeaderAction::Disabled => ("headerStopping", RAISED, MUTED),
    };
    let mut button = bar()
        .key(key)
        .px(16.)
        .h(38.)
        .radius(9.)
        .fill(c(background))
        .label(head.cta_label)
        .child(label(head.cta, 14., 700., foreground).max_lines(1));
    if head.action != HeaderAction::Disabled {
        let hover = if head.action == HeaderAction::Stop {
            0x562c39
        } else {
            0x9afad3
        };
        button = button
            .hover(c(hover))
            .role("button")
            .focusable(true)
            .on_press(move |s: &mut State| {
                // The mix can also change before the next redraw.
                if ViewStatus::new(s).header().action != head.action {
                    return;
                }
                match head.action {
                    HeaderAction::Start | HeaderAction::Stop => s.toggle(),
                    HeaderAction::OpenRouting => {
                        s.number = None;
                        s.set_tab(1);
                    }
                    HeaderAction::Disabled => {}
                }
            });
    }
    let header = bar()
        .h(if settings_open(s) { 58. } else { 74. })
        .px(20.)
        .gap(12.)
        .child(logo())
        .child(tabs)
        .child(space())
        // The status must move with the button when its width changes.
        .child(
            bar()
                .instant_changes()
                .gap(7.)
                .child(el().size(7., 7.).radius(4.).fill(c(head.dot)))
                .child(
                    label(head.status, 12., 500., head.status_color)
                        .max_lines(1)
                        .key("headerStatus"),
                ),
        )
        // Unmount the old label and focus target in the same frame as the new one.
        .child(bar().key("headerAction").instant_changes().child(button));
    let root = col().key("navigation").child(header.key("primaryNav"));
    if !settings_open(s) {
        return root;
    }
    let mut sections = bar()
        .px(20.)
        .gap(4.)
        .child(navigation_button(1, "Routing", s.tab == 1).key("settingsRouting"));
    #[cfg(windows)]
    {
        sections = sections.child(navigation_button(
            general::TAB,
            "General",
            s.tab == general::TAB,
        ));
    }
    for (tab, name) in [(2, "NVIDIA Broadcast"), (3, "MCP"), (5, "About")] {
        if tab != 2 || s.nv_detected {
            sections = sections.child(navigation_button(tab, name, s.tab == tab));
        }
    }
    root.gap(2.)
        .child(sections.key("settingsNav"))
        .child(el().h(8.))
}
fn missing_mic(s: &State, ch: &Channel) -> bool {
    s.engine.is_none()
        && !ch.source.media()
        && !s.devices.inputs.iter().any(|mic| mic.id == ch.source.id)
}
fn input_list(s: &State) -> El {
    let mut list = scroll("inputs");
    let mixer = s.session.outputs.iter().position(|b| b.device.is_mixer());
    for (i, ch) in s.session.inputs.iter().enumerate() {
        let selected = i == s.selected;
        let id = ch.source.id.clone();
        let m = s.meters.inputs.get(i).cloned().unwrap_or_default();
        let name = ch
            .source
            .name
            .trim_start_matches("Microphone (")
            .trim_end_matches(')');
        let select_id = id.clone();
        let select = move |s: &mut State| {
            if let Some(index) = input_index(s, &select_id) {
                s.select(index);
                s.set_inspector(Inspector::Effect)
            }
        };
        let mut heading = col()
            .grow(1.)
            .gap(3.)
            .child(label(name, 15., 650., WHITE).wrap());
        if m.backup {
            heading = heading.child(mono("BACKUP", RED))
        } else if m.offline || missing_mic(s, ch) {
            heading = heading.child(mono("OFFLINE", 0xf0c574))
        }
        let mute_id = id.clone();
        let solo_id = id.clone();
        let edit_id = id.clone();
        let mut card = col()
            .key(format!("channel{id}"))
            .gap(12.)
            .padding(14.)
            .radius(10.)
            .fill(c(if selected { 0x272027 } else { RAISED }))
            .border(1., c(if selected { 0x994353 } else { LINE }))
            .child(
                bar()
                    .gap(8.)
                    .child(
                        bar()
                            .grow(1.)
                            .child(mono(
                                format!("{:02}", i + 1),
                                if selected { RED } else { DIM },
                            ))
                            .child(heading)
                            .role("button")
                            .label(name)
                            .focusable(true)
                            .on_press(select.clone()),
                    )
                    .child(source_edit::input_remove_button(
                        ch,
                        "Remove",
                        format!("inputRemove{id}"),
                    )),
            )
            .child(
                bar()
                    .on_press(select.clone())
                    .child(meter(m.peak, 160.))
                    .child(space())
                    .child(mono(readout(m.peak), MUTED)),
            )
            .child(slider(
                s,
                format!("inputGain{id}"),
                ("Gain", -36., 24., 0., "dB"),
                ch.gain,
                232.,
                input_gain(id.clone()),
            ))
            .child(
                bar()
                    .gap(6.)
                    .child(
                        button("Mute", ch.mute, move |s| {
                            if let Some(ch) =
                                s.session.inputs.iter_mut().find(|c| c.source.id == mute_id)
                            {
                                ch.mute ^= true;
                                s.changed()
                            }
                        })
                        .key(format!("inputMute{id}")),
                    )
                    .child(
                        button("Solo", ch.solo, move |s| {
                            if let Some(ch) =
                                s.session.inputs.iter_mut().find(|c| c.source.id == solo_id)
                            {
                                ch.solo ^= true;
                                s.changed()
                            }
                        })
                        .key(format!("inputSolo{id}")),
                    )
                    .child(space())
                    .child(
                        button("Tune", selected && s.inspector == Inspector::Effect, select)
                            .key(format!("inputTune{id}")),
                    )
                    .child(
                        button(
                            "Edit",
                            selected && s.inspector == Inspector::Input,
                            move |s| {
                                if let Some(index) = input_index(s, &edit_id) {
                                    s.select(index);
                                    s.set_inspector(Inspector::Input)
                                }
                            },
                        )
                        .key(format!("inputEdit{id}")),
                    ),
            );
        if let Some(bus) = mixer {
            let enabled = ch.sends[bus];
            card = card.child(
                bar()
                    .child(label(
                        "Send to Faderbird Mic",
                        13.,
                        500.,
                        if enabled { WHITE } else { MUTED },
                    ))
                    .child(space())
                    .child(mono(
                        if enabled { "ON" } else { "OFF" },
                        if enabled { GREEN } else { MUTED },
                    ))
                    .child(send_switch(s, i, bus).key(format!("micSend{id}"))),
            );
        }
        list = list.child(card);
    }
    if let Some(picker) = desk::tune_mic_picker(s) {
        return picker;
    }
    panel()
        .w(304.)
        .child(
            bar()
                .child(title("Inputs"))
                .child(space())
                .child(desk::tune_add_mic()),
        )
        .child(list)
}
fn toggle_input_mute(id: String) -> impl Fn(&mut State) {
    move |s| {
        if let Some(i) = input_index(s, &id) {
            s.session.inputs[i].mute ^= true;
            s.changed();
        }
    }
}

fn toggle_output_mute(id: String) -> impl Fn(&mut State) {
    move |s| {
        if let Some(j) = output_index(s, &id) {
            s.session.outputs[j].mute ^= true;
            s.changed();
        }
    }
}

fn send_switch(s: &State, input: usize, bus: usize) -> El {
    let ch = &s.session.inputs[input];
    let source_id = ch.source.id.clone();
    let bus_id = s.session.outputs[bus].device.id.clone();
    let name = format!(
        "Send {} to {}",
        ch.source.name, s.session.outputs[bus].device.name
    );
    toggle(&name, ch.sends[bus], move |s| {
        let (Some(input), Some(bus)) = (input_index(s, &source_id), output_index(s, &bus_id))
        else {
            return;
        };
        let channel = &mut s.session.inputs[input];
        let Some(&on) = channel.sends.get(bus) else {
            return;
        };
        if let Err(error) = channel.set_send(bus, !on) {
            s.error = error.to_string();
            return;
        }
        if s.session.inputs[input].sends[bus]
            && (s.session.playback_cycle() || s.feedback(&s.session))
        {
            s.session.inputs[input].sends[bus] = false;
            s.error =
                "That send would create a feedback loop. Remove the return route first.".into();
            return;
        }
        s.error.clear();
        s.changed()
    })
}
fn add_input(s: &mut State, d: &Device) {
    if s.session.inputs.iter().any(|ch| ch.source.id == d.id) {
        return;
    }
    let ch = match s.devices.new_channel(d.clone(), s.session.outputs.len()) {
        Ok(ch) => ch,
        Err(error) => {
            s.error = error.to_string();
            return;
        }
    };
    s.set_inspector(Inspector::Effect);
    s.select(s.session.inputs.len());
    s.session.inputs.push(ch);
    s.changed()
}
fn add_playback_output(s: &mut State, id: &str) -> bool {
    if output_index(s, id).is_some() {
        return false;
    }
    let Some(device) = s.devices.playback_outputs().find(|d| d.id == id).cloned() else {
        s.error = "That output is no longer available. Refresh devices and try again.".into();
        return false;
    };
    s.error.clear();
    s.session.add_bus(device);
    s.changed();
    true
}
fn chain(s: &State, ch: &Channel) -> El {
    let source_id = ch.source.id.clone();
    let mut list = scroll(&format!("effects{source_id}")).gap(5.);
    for (i, fx) in ch.stages.iter().enumerate() {
        let kind = fx.kind;
        let selected = s.inspector == Inspector::Effect && s.fx == kind;
        let focus_id = source_id.clone();
        let focus = move |s: &mut State| {
            if selected_input(s, &focus_id).is_some() {
                if s.fx != kind {
                    s.history.fill(Default::default());
                    s.number = None;
                }
                s.fx = kind;
                s.set_inspector(Inspector::Effect)
            }
        };
        let drag_id = source_id.clone();
        let drag_focus = focus.clone();
        let grip = el()
            .key(format!("grip{source_id}|{kind:?}"))
            .size(26., 32.)
            .center()
            .radius(5.)
            .hover(c(LINE))
            .label("Drag to reorder")
            .on_drag(move |s: &mut State, d: &mut Drag, tx| {
                if d.cancelled() {
                    if s.drag
                        .as_ref()
                        .is_some_and(|drag| drag.source == drag_id && drag.kind == kind)
                    {
                        s.drag = None;
                    }
                    return;
                }
                if d.phase == Phase::Down {
                    let Some(ch) = selected_input(s, &drag_id) else {
                        s.drag = None;
                        tx.cancel_pointer();
                        return;
                    };
                    if ch.stages.get(i).is_none_or(|stage| stage.kind != kind) {
                        s.drag = None;
                        tx.cancel_pointer();
                        return;
                    }
                    let order = ch.stages.iter().map(|stage| stage.kind).collect();
                    s.drag = Some(StageDrag {
                        source: drag_id.clone(),
                        kind,
                        from: i,
                        target: i,
                        order,
                    });
                    drag_focus(s);
                    return;
                }
                let Some(mut drag) = s.drag.take() else {
                    tx.cancel_pointer();
                    return;
                };
                if drag.source != drag_id || drag.kind != kind {
                    s.drag = Some(drag);
                    tx.cancel_pointer();
                    return;
                }
                let Some(ch) = selected_input(s, &drag_id) else {
                    tx.cancel_pointer();
                    return;
                };
                let unchanged = ch.stages.len() == drag.order.len()
                    && ch
                        .stages
                        .iter()
                        .map(|stage| stage.kind)
                        .eq(drag.order.iter().copied())
                    && ch
                        .stages
                        .get(drag.from)
                        .is_some_and(|stage| stage.kind == kind);
                if !unchanged {
                    tx.cancel_pointer();
                    return;
                }
                let target = (drag.from as isize + (d.dy / 49.).round() as isize)
                    .clamp(0, ch.stages.len() as isize - 1) as usize;
                if d.phase == Phase::Up {
                    if target != drag.from {
                        let stage = ch.stages.remove(drag.from);
                        ch.stages.insert(target, stage);
                        s.changed();
                    }
                } else {
                    drag.target = target;
                    s.drag = Some(drag);
                    drag_focus(s);
                }
            })
            .child(label("⠿", 16., 500., DIM));
        let dragging_here = s.drag.as_ref().is_some_and(|drag| {
            drag.source == source_id
                && drag.target == i
                && ch.stages.len() == drag.order.len()
                && ch
                    .stages
                    .iter()
                    .map(|stage| stage.kind)
                    .eq(drag.order.iter().copied())
        });
        let color = if dragging_here {
            0x583543
        } else if selected {
            WINE
        } else {
            RAISED
        };
        let toggle_id = source_id.clone();
        let toggle_focus = focus.clone();
        list = list.child(
            bar()
                .key(format!("stage{source_id}|{kind:?}"))
                .h(44.)
                .gap(6.)
                .px(10.)
                .radius(8.)
                .fill(c(color))
                .border(1., c(if selected { 0x854152 } else { color }))
                .child(grip)
                .child(
                    bar()
                        .h(42.)
                        .grow(1.)
                        .on_press(focus)
                        .focusable(true)
                        .role("button")
                        .label(kind.name())
                        .child(mono(
                            format!("{:02}", i + 1),
                            if selected { RED } else { DIM },
                        ))
                        .child(label(
                            kind.name(),
                            14.,
                            550.,
                            if fx.on || selected { WHITE } else { MUTED },
                        )),
                )
                .child(
                    toggle(kind.name(), fx.on, move |s| {
                        s.toggle_stage(&toggle_id, kind);
                        // A successful edit ends the preview. Don't cancel it by
                        // moving focus when the toggle was rejected.
                        if s.active_preset_preview().is_none() {
                            toggle_focus(s);
                        }
                    })
                    .key(format!("stageToggle{source_id}|{kind:?}")),
                ),
        );
    }
    panel()
        .grow(1.)
        .child(
            bar()
                .child(title("Signal chain"))
                .child(space())
                .gap(6.)
                .child(compare::open_button(ch))
                .child(
                    button("Presets", s.inspector == Inspector::Presets, |s| {
                        s.number = None;
                        s.remove_preset = None;
                        let next = if s.inspector == Inspector::Presets {
                            Inspector::Effect
                        } else {
                            Inspector::Presets
                        };
                        s.set_inspector(next);
                    })
                    .key("openPresets"),
                ),
        )
        .child(list)
        .child(fine(format!("Tuning {} · Drag to reorder", ch.source.name)).wrap())
}
const SCOPE_WIDTH: f32 = 320.;
const SCOPE_AXIS_WIDTH: f32 = 36.;
const SCOPE_GAP: f32 = 12.;
const SCOPE_PLOT_WIDTH: f32 = (SCOPE_WIDTH - SCOPE_AXIS_WIDTH - SCOPE_GAP) / 2.;
const SCOPE_TOP: f32 = 1.;
const SCOPE_FLOOR: f32 = -80.;
const SCOPE_BOTTOM: f32 = SCOPE_TOP - SCOPE_FLOOR;
const SCOPE_HEIGHT: f32 = SCOPE_BOTTOM + 1.;
const SCOPE_TICKS: [(&str, f32); 5] = [
    ("0", 0.),
    ("−20", -20.),
    ("−40", -40.),
    ("−60", -60.),
    ("−80", SCOPE_FLOOR),
];

fn scope_y(level_db: f32) -> f32 {
    SCOPE_TOP - level_db.clamp(SCOPE_FLOOR, 0.)
}

fn level_change(level: StageLevel) -> String {
    if level.before < LEVEL_READOUT_MIN || level.after < LEVEL_READOUT_MIN {
        return "—".into();
    }
    let change = ((db(level.after) - db(level.before)) * 10.).round() / 10.;
    if change == 0. {
        "0.0 dB".into()
    } else {
        format!("{change:+.1} dB")
    }
}

fn scope_plot(history: &[StageLevel], before: bool, threshold: Option<f32>) -> El {
    let mut shape = Shape::new();
    for i in 1..4 {
        let x = SCOPE_PLOT_WIDTH * i as f32 / 4.;
        shape = shape.segment(
            [x, SCOPE_TOP],
            [x, SCOPE_BOTTOM],
            1.,
            LineCap::Butt,
            c(LINE),
        );
    }
    for (_, level_db) in SCOPE_TICKS {
        let y = scope_y(level_db);
        shape = shape.segment([0., y], [SCOPE_PLOT_WIDTH, y], 1., LineCap::Butt, c(LINE));
    }

    let step = SCOPE_PLOT_WIDTH / history.len() as f32;
    if before {
        let samples = history
            .iter()
            .enumerate()
            .map(|(i, p)| [(i as f32 + 0.5) * step, scope_y(db(p.before))]);
        let area: Vec<_> = std::iter::once([0., SCOPE_BOTTOM])
            .chain(samples)
            .chain(std::iter::once([SCOPE_PLOT_WIDTH, SCOPE_BOTTOM]))
            .collect();
        shape = shape.fill(area, c(BEFORE).alpha(0.72));
    } else {
        for (i, p) in history.iter().enumerate() {
            let y = scope_y(db(p.after));
            if y < SCOPE_BOTTOM {
                let x = (i as f32 + 0.5) * step;
                shape = shape.segment([x, y], [x, SCOPE_BOTTOM], 1., LineCap::Butt, c(GREEN));
            }
        }
    }
    if let Some(threshold) = threshold {
        let y = scope_y(threshold);
        shape = shape.segment(
            [0., y],
            [SCOPE_PLOT_WIDTH, y],
            1.,
            LineCap::Butt,
            c(0xf0c574),
        );
    }

    canvas(shape)
        .size(SCOPE_PLOT_WIDTH, SCOPE_HEIGHT)
        .radius(5.)
        .fill(c(0x111217))
        .label(if before {
            "Before level history"
        } else {
            "After level history"
        })
}

fn scope(s: &State, ch: &Channel, fx: &Stage, level: StageLevel) -> El {
    let adjustment = matches!(fx.kind, Fx::Gate | Fx::Expand | Fx::Compress | Fx::Limit)
        .then(|| fx.kind.params()[0]);
    let threshold = adjustment.map(|_| fx.values[0]);
    let mut axis = el().size(SCOPE_AXIS_WIDTH, SCOPE_HEIGHT);
    for (tick, level_db) in SCOPE_TICKS {
        axis = axis.child(mono(tick, MUTED).absolute(0., scope_y(level_db) - 7.));
    }
    let mut chart = row()
        .size(SCOPE_WIDTH, SCOPE_HEIGHT)
        .child(axis)
        .child(scope_plot(&s.history, true, threshold))
        .child(el().w(SCOPE_GAP))
        .child(scope_plot(&s.history, false, threshold));
    if let Some((name, lo, hi, _, _)) = adjustment {
        let source_id = ch.source.id.clone();
        let kind = fx.kind;
        chart = chart
            .key(format!("dynamicsGraph{source_id}|{kind:?}"))
            .label(format!("Drag to adjust {name}"))
            .on_drag(move |s: &mut State, d: &mut Drag, tx| {
                if !d.cancelled() {
                    if let Some(stage) = selected_stage(s, &source_id, kind) {
                        let level_db = SCOPE_TOP - d.y;
                        stage.values[0] = ((level_db * 10.).round() / 10.).clamp(lo, hi);
                        s.changed();
                        tx.instant();
                    } else {
                        tx.cancel_pointer();
                    }
                }
            });
    }

    let legend = |name, peak, color| {
        bar()
            .w(SCOPE_PLOT_WIDTH)
            .gap(4.)
            .child(label(name, 13., 650., color))
            .child(space())
            .child(mono(readout(peak), WHITE))
    };
    let time_axis = || {
        bar()
            .w(SCOPE_PLOT_WIDTH)
            .child(fine("−3.2 s"))
            .child(space())
            .child(fine("Now"))
    };
    col()
        .gap(7.)
        .child(
            bar()
                .gap(0.)
                .child(fine("dBFS").w(SCOPE_AXIS_WIDTH))
                .child(legend("Before", level.before, BEFORE))
                .child(el().w(SCOPE_GAP))
                .child(legend("After", level.after, GREEN)),
        )
        .child(chart)
        .child(
            bar()
                .gap(0.)
                .child(el().w(SCOPE_AXIS_WIDTH))
                .child(time_axis())
                .child(el().w(SCOPE_GAP))
                .child(time_axis()),
        )
}
fn inspector(s: &State, ch: &Channel, compact: bool) -> El {
    match s.inspector {
        Inspector::Input => return input_editor(s, ch),
        Inspector::Presets => return preset_view::view(s, ch),
        Inspector::Effect => {}
    }
    let (i, fx) = ch
        .stages
        .iter()
        .enumerate()
        .find(|(_, f)| f.kind == s.fx)
        .unwrap();
    let kind = fx.kind;
    let source_id = ch.source.id.clone();
    let mut form = scroll(&format!("params{source_id}|{kind:?}")).gap(16.);
    let m = s.meters.inputs.get(s.selected).cloned().unwrap_or_default();
    let level = m.levels[kind as usize];
    let mixer = s
        .session
        .outputs
        .iter()
        .position(|bus| bus.device.is_mixer());
    let warning = if m.offline && ch.source.app().is_some() {
        Some("App stopped. Re-add it in Mixer.")
    } else if m.offline && ch.source.playback_id().is_some() {
        Some("Playback offline. Retrying automatically.")
    } else if (m.offline || missing_mic(s, ch)) && s.mic_replacement(ch).is_some() {
        Some("Same mic name, different ID. In Standby, open + Mic to review.")
    } else if m.offline {
        Some("Mic unavailable. Retrying the saved device ID.")
    } else if missing_mic(s, ch) && ch.fallback.is_none() {
        Some("Mic offline. Faderbird will retry while the mix is live.")
    } else if s.engine.is_none() {
        Some("Standby. Start the mix to measure levels.")
    } else if s.meters.frames == 0 {
        Some("Waiting for the first audio readings.")
    } else if ch.mute && mixer.is_some_and(|j| !ch.sends[j]) {
        Some("Muted · Faderbird Mic send off")
    } else if ch.mute {
        Some("Input muted")
    } else if !ch.solo && s.session.inputs.iter().any(|c| c.solo) {
        Some("Another input is soloed")
    } else if ch.active(Fx::Echo) && s.meters.reference_error.is_some() {
        Some("Echo reference offline. Check Routing.")
    } else if ch.key != 0 && !m.audible {
        Some("Push key is blocking audio")
    } else if mixer.is_some_and(|j| !ch.sends[j]) {
        Some("Faderbird Mic send off")
    } else if mixer.is_some_and(|j| s.session.outputs[j].mute) {
        Some("Faderbird Mic muted")
    } else if !ch.sends.contains(&true) {
        Some("No output selected")
    } else if !m.gate_open && ch.stages[..i].iter().any(|f| f.kind == Fx::Gate && f.on) {
        Some("Noise gate closed before this effect")
    } else {
        None
    };
    let state = if !fx.on {
        "Bypassed"
    } else if s.engine.is_none() {
        "Standby"
    } else if kind == Fx::Gate {
        if m.gate_open { "Open" } else { "Closed" }
    } else if level.before < LEVEL_READOUT_MIN {
        "No signal"
    } else {
        "Enabled"
    };
    let hint = if matches!(kind, Fx::Gate | Fx::Expand | Fx::Compress | Fx::Limit) {
        "Drag the gold line or click a value to type."
    } else {
        "Click a value to type. Enter saves it."
    };
    form = form.child(
        label(
            warning.unwrap_or(hint),
            13.,
            500.,
            if warning.is_some() { 0xf0c574 } else { MUTED },
        )
        .h(18.),
    );
    if m.plugin_meter_dry {
        form = form.child(fine(crate::signal::DRY_PLUGIN_NOTE).wrap());
    }
    let show_curve = kind == Fx::Eq && !s.eq_levels;
    let mut levels = if show_curve {
        bar()
            .child(mono(format!("IN  {}", readout(level.before)), RED))
            .child(space())
            .child(mono(format!("OUT  {}", readout(level.after)), GREEN))
    } else {
        bar()
            .gap(8.)
            .child(fine("Change (After − Before)"))
            .child(mono(level_change(level), WHITE))
            .child(space())
    };
    if kind == Fx::Eq {
        let eq_view_id = source_id.clone();
        levels = levels.child(
            button(
                if s.eq_levels { "Curve" } else { "Levels" },
                false,
                move |s| {
                    if s.inspector == Inspector::Effect
                        && s.fx == Fx::Eq
                        && selected_input(s, &eq_view_id).is_some()
                    {
                        s.eq_levels = !s.eq_levels
                    }
                },
            )
            .key(format!("eqView{source_id}")),
        );
        form = form.gap(if compact { 6. } else { 10. });
    }
    form = if show_curve {
        form.child(levels)
            .child(equalizer::curve(fx, s.eq_band, compact))
    } else {
        form.child(col().gap(6.).child(levels).child(scope(s, ch, fx, level)))
    };
    if kind == Fx::Eq {
        form = form.child(equalizer::bands(&source_id, fx, s.eq_band));
    }
    if fx.on && matches!(kind, Fx::Expand | Fx::Compress | Fx::Limit) {
        form = form.child(
            bar()
                .child(fine("Gain reduction"))
                .child(space())
                .child(mono(format!("{:.1} dB", level.reduction_db), WHITE)),
        );
    }
    for (j, p) in kind.params().iter().enumerate() {
        if kind == Fx::Eq && j / 3 != s.eq_band {
            continue;
        }
        form = form.child(slider(
            s,
            format!("param{source_id}|{kind:?}|{j}"),
            *p,
            fx.values[j],
            320.,
            stage_param(source_id.clone(), kind, j),
        ))
    }
    let note = match kind {
        Fx::Eq => {
            "The curve previews all three bands together. Click a band to edit its frequency, gain and Q."
        }
        Fx::Expand => {
            "The gold line marks the threshold. Quieter sounds are reduced by the ratio. Release controls how quickly the reduction takes effect."
        }
        Fx::Echo => "Select the speaker or headphone playing the far end in Routing.",
        Fx::Suppression => {
            "WebRTC noise suppression works on this input only. Avoid stacking it with NVIDIA noise removal."
        }
        Fx::Dereverb => {
            "Attenuates decaying room tails. For NVIDIA Room Echo Removal, open Broadcast."
        }
        Fx::Plugin => {
            "Choose a trusted stereo effect, then enable the insert. VST3 code runs inside Faderbird."
        }
        Fx::Gate => {
            "Below threshold, hold keeps the gate open through short pauses. Hysteresis prevents rapid switching."
        }
        Fx::Normalize => {
            "Tracks recent peaks. Use auto gain instead for a consistent speech level."
        }
        _ => "",
    };
    if !note.is_empty() {
        form = form.child(fine(note).w(316.).wrap())
    }
    if kind == Fx::Plugin {
        let plugin_tag = ch
            .plugin
            .as_deref()
            .map(|p| p.to_string_lossy().replace('/', "_"))
            .unwrap_or_default();
        if let Some(controls) = s.meters.controls.get(s.selected) {
            for (id, name, default) in controls.iter() {
                let id = *id;
                let value = ch.controls.get(&id).unwrap_or(default);
                form = form.child(body(name).wrap()).child(slider(
                    s,
                    format!("vst{source_id}|{plugin_tag}|{id}"),
                    ("Value", 0., 100., 0., "%"),
                    value * 100.,
                    320.,
                    plugin_control(source_id.clone(), ch.plugin.clone(), id),
                ));
            }
        }
        form = form.child(
            button("Rescan VST3 folders", false, State::refresh_plugins).key("rescanPlugins"),
        );
        if s.discovery.plugins_scanning() {
            form = form.child(
                fine("Scanning VST3 folders…")
                    .key("pluginScanStatus")
                    .wrap(),
            );
        } else if let Some(error) = s.discovery.plugins_error() {
            form = form.child(
                label(format!("VST3 scan failed. {error}"), 12., 500., RED)
                    .key("pluginScanError")
                    .wrap(),
            );
        }
        if s.plugins.is_empty() && !s.discovery.plugins_scanning() {
            form = form.child(fine("No VST3 effects found in the standard folders."))
        }
        for path in &s.plugins {
            let p = path.clone();
            let plugin_source_id = source_id.clone();
            form = form.child(button(
                path.file_stem().unwrap_or_default().to_string_lossy(),
                ch.plugin.as_ref() == Some(path),
                move |s| {
                    if s.inspector == Inspector::Effect
                        && s.fx == Fx::Plugin
                        && s.plugins.contains(&p)
                        && let Some(ch) = selected_input(s, &plugin_source_id)
                    {
                        match ch.select_plugin(Some(p.clone())) {
                            Ok(()) => s.changed(),
                            Err(error) => s.error = error.to_string(),
                        }
                    }
                },
            ))
        }
    }
    let enable_id = source_id.clone();
    let reset_id = source_id.clone();
    panel()
        .w(362.)
        .child(
            bar().child(title(kind.name())).child(space()).child(
                toggle("Enable", fx.on, move |s| {
                    if s.inspector == Inspector::Effect && s.fx == kind {
                        s.toggle_stage(&enable_id, kind)
                    }
                })
                .key(format!("effectEnable{source_id}|{kind:?}")),
            ),
        )
        .child(
            bar()
                .child(mono(format!("CH {:02}", s.selected + 1), RED))
                .child(
                    body(
                        ch.source
                            .name
                            .strip_prefix("Microphone (")
                            .and_then(|v| v.strip_suffix(')'))
                            .unwrap_or(&ch.source.name),
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(fine(state))
                .child(
                    button("Reset", false, move |s| {
                        if let Some(stage) = selected_stage(s, &reset_id, kind) {
                            stage.values = Stage::new(kind).values;
                            s.changed()
                        }
                    })
                    .key(format!("effectReset{source_id}|{kind:?}")),
                ),
        )
        .child(line())
        .child(form)
}
fn fallback_devices<'a>(s: &'a State, source_id: &'a str) -> impl Iterator<Item = &'a Device> {
    s.devices
        .inputs
        .iter()
        .filter(move |d| d.id != source_id && !d.cable())
}
fn pick_fallback(source_id: String, fallback: Option<Device>) -> impl Fn(&mut State) {
    move |s| {
        if s.inspector == Inspector::Input
            && fallback
                .as_ref()
                .is_none_or(|dev| fallback_devices(s, &source_id).any(|d| d == dev))
        {
            s.set_fallback(&source_id, fallback.as_ref());
        }
    }
}
fn input_editor(s: &State, ch: &Channel) -> El {
    let source_id = ch.source.id.clone();
    let mono_id = source_id.clone();
    let mut form = scroll(&format!("input-editor{source_id}"))
        .gap(15.)
        .child(body(&ch.source.name).wrap());
    if let Some(replace) = source_edit::replace_section(s, ch) {
        form = form.child(replace).child(line());
    }
    form = form
        .child(slider(
            s,
            format!("pan{source_id}"),
            ("Balance", -100., 100., 0., "%"),
            ch.pan * 100.,
            320.,
            input_pan(source_id.clone()),
        ))
        .child(slider(
            s,
            format!("delay{source_id}"),
            ("Sync delay", 0., 1000., 0., "ms"),
            ch.delay,
            320.,
            input_delay(source_id.clone()),
        ))
        .child(
            bar().child(body("Convert to mono")).child(space()).child(
                toggle("Mono", ch.mono, move |s| {
                    if s.inspector == Inspector::Input
                        && let Some(ch) = selected_input(s, &mono_id)
                    {
                        ch.mono ^= true;
                        s.changed()
                    }
                })
                .key(format!("inputMono{source_id}")),
            ),
        )
        .child(line());
    if cfg!(all(windows, not(feature = "portable"))) {
        let talk_id = source_id.clone();
        let mute_id = source_id.clone();
        form = form.child(cap("PUSH KEY")).child(
            bar()
                .child(button("Hold to talk", ch.talk, move |s| {
                    if s.inspector == Inspector::Input
                        && let Some(ch) = selected_input(s, &talk_id)
                    {
                        ch.talk = true;
                        s.changed()
                    }
                }))
                .child(button("Hold to mute", !ch.talk, move |s| {
                    if s.inspector == Inspector::Input
                        && let Some(ch) = selected_input(s, &mute_id)
                    {
                        ch.talk = false;
                        s.changed()
                    }
                })),
        );
        let mut keys = bar().gap(5.);
        for (key, name) in Channel::PUSH_KEYS {
            let key_id = source_id.clone();
            keys = keys.child(button(name, ch.key == key, move |s| {
                if s.inspector == Inspector::Input
                    && let Some(ch) = selected_input(s, &key_id)
                {
                    ch.key = key;
                    s.changed()
                }
            }))
        }
        form = form.child(keys).child(line());
    }
    form = form.child(cap("FALLBACK MIC")).child(button(
        "None",
        ch.fallback.is_none(),
        pick_fallback(source_id.clone(), None),
    ));
    for d in fallback_devices(s, &source_id) {
        form = form.child(button(
            &d.name,
            ch.fallback.as_ref() == Some(d),
            pick_fallback(source_id.clone(), Some(d.clone())),
        ))
    }
    form = form.child(line()).child(source_edit::input_removal(s, ch));
    panel()
        .w(362.)
        .child(
            bar()
                .child(title("Input settings"))
                .child(space())
                .child(button("Done", false, |s| {
                    s.source_edit.clear_input();
                    s.set_inspector(Inspector::Effect)
                })),
        )
        .child(form)
}
fn signal_view(s: &State, status: &ViewStatus<'_>) -> El {
    let Some(ch) = s.session.inputs.get(s.selected) else {
        return row()
            .grow(1.)
            .gap(14.)
            .child(
                panel()
                    .key("emptySignalCheck")
                    .w(320.)
                    .center()
                    .child(title("Add an input to check its signal").wrap()).child(button("First call", false, guide::open).key("signalFirstCall"))
                    .child(
                        fine("Add a microphone or app in Mixer, or run the self-test without audio hardware.")
                            .wrap(),
                    )
                    .child(
                        button("Open Mixer", true, |s| navigate(s,0)).key("emptyOpenMixer"),
                    ),
            )
            .child(self_test::panel(s, false).key("emptySelfTest"));
    };
    if s.self_test.open() {
        return col()
            .grow(1.)
            .child(self_test::panel(s, true).key("selfTestReport"));
    }
    let mut sources = scroll("check-inputs");
    for (i, input) in s.session.inputs.iter().enumerate() {
        let current = status.routes.live_input(i);
        let raw = current.map_or(0., |m| m.raw);
        let active = i == s.selected;
        let id = input.source.id.clone();
        let name = input
            .source
            .name
            .trim_start_matches("Microphone (")
            .trim_end_matches(')');
        let name = match crate::signal::active_source(input, current.filter(|m| m.backup)) {
            Some(backup) => format!("{name} · Backup mic · {}", backup.name),
            None => name.to_owned(),
        };
        sources = sources.child(
            col()
                .key(format!("signalInput{}", input.source.id))
                .padding(12.)
                .gap(10.)
                .radius(9.)
                .fill(c(if active { WINE } else { RAISED }))
                .role("button")
                .focusable(true)
                .label(name.clone())
                .on_press(move |s: &mut State| {
                    if let Some(index) = input_index(s, &id) {
                        s.select(index);
                    }
                })
                .child(body(name).wrap())
                .child(bar().child(meter(raw, 112.)).child(space()).child(mono(
                    if input.mute {
                        "Muted".into()
                    } else if s.engine.is_some() && current.is_none() {
                        "Updating".into()
                    } else {
                        readout(raw)
                    },
                    if input.mute { RED } else { MUTED },
                ))),
        );
    }
    let m = status
        .routes
        .live_input(s.selected)
        .cloned()
        .unwrap_or_default();
    let left = panel()
        .w(270.)
        .child(title("Choose input"))
        .child(fine("Check the raw signal, even while muted.").wrap())
        .child(sources)
        .child(button("Tune selected input", false, |s| {
            s.tab = TUNE;
            s.inspector = Inspector::Effect;
        }));
    let mut path = scroll("check-path");
    for (label, peak) in [
        ("Raw capture", m.raw),
        ("After effects & delay", m.processed),
        ("After mute & solo", m.peak),
    ] {
        path = path
            .child(
                bar()
                    .child(body(label))
                    .child(space())
                    .child(mono(readout(peak), WHITE)),
            )
            .child(meter(peak, 268.));
    }
    path = path.child(line()).child(cap("ACTIVE EFFECTS")).child(
        bar()
            .child(fine("Select an effect to tune"))
            .child(space())
            .child(mono("IN   /   OUT", MUTED)),
    );
    if !ch.stages.iter().any(|f| f.on) {
        path = path.child(fine("All effects bypassed."));
    }
    for stage in ch.stages.iter().filter(|f| f.on) {
        let kind = stage.kind;
        let level = m.levels[kind as usize];
        let compact = |p: f32| {
            if p < LEVEL_READOUT_MIN {
                "−∞".to_owned()
            } else {
                format!("{:.1}", db(p))
            }
        };
        path = path.child(
            bar()
                .h(36.)
                .px(9.)
                .radius(7.)
                .fill(c(RAISED))
                .hover(c(LINE))
                .role("button")
                .focusable(true)
                .label(kind.name())
                .on_press(move |s: &mut State| {
                    s.tab = TUNE;
                    s.fx = kind;
                    s.inspector = Inspector::Effect;
                    s.history.fill(Default::default());
                })
                .child(body(kind.name()))
                .child(space())
                .child(mono(compact(level.before), RED))
                .child(mono("→", MUTED))
                .child(mono(compact(level.after), GREEN)),
        );
    }
    path = path.child(line()).child(cap("GAIN REDUCTION"));
    for kind in [Fx::Compress, Fx::Limit] {
        if ch.active(kind) {
            path = path.child(bar().child(fine(kind.name())).child(space()).child(mono(
                format!("{:.1} dB", crate::signal::reduction(&m, kind)),
                WHITE,
            )));
        }
    }
    let center = panel()
        .grow(1.)
        .child(
            bar()
                .child(title("Signal path"))
                .child(space())
                .child(mono("dBFS", MUTED)),
        )
        .child(path);
    let mut out = scroll("signal-buses").child(guide::why_silent(s, status));
    let selected_bus = s.guide.selected_signal_output(&s.session);
    for note in crate::signal::route_notes(&status.routes, s.selected) {
        out = out.child(label(note, 13., 500., 0xf0c574).wrap());
    }
    if s.session.outputs.is_empty() {
        out = out.child(fine("No outputs configured."));
    }
    for (i, bus) in s.session.outputs.iter().enumerate() {
        let l = s.meters.loudness.get(i).copied().unwrap_or_default();
        let path = status.routes.route(s.selected, i);
        let selected = selected_bus == Some(i);
        let bus_id = bus.device.id.clone();
        let tint = if path.signal_present {
            GREEN
        } else if path.passing {
            0xf0c574
        } else {
            MUTED
        };
        let mut card = col()
            .key(format!("signalBus{bus_id}"))
            .padding(14.)
            .gap(12.)
            .radius(9.)
            .fill(c(if selected { 0x2b2129 } else { RAISED }))
            .border(1., c(if selected { 0x994353 } else { LINE }))
            .hover(c(0x353641))
            .role("button")
            .focusable(true)
            .label(&bus.device.name)
            .on_press(move |s: &mut State| {
                s.desk.select_destination(bus_id.clone());
                s.guide.set_signal_output(bus_id.clone());
            })
            .child(
                bar()
                    .child(body(&bus.device.name).grow(1.).wrap())
                    .child(mono(path.label, tint)),
            )
            .child(
                bar()
                    .child(fine(format!("Send level · {}", bus.mode.name())))
                    .child(space())
                    .child(mono(format!("{} dB", ch.send_gain[i]), WHITE)),
            )
            .child(
                bar()
                    .child(fine("This input · estimated"))
                    .child(space())
                    .child(mono(readout(path.contribution), tint)),
            )
            .child(meter_range(path.contribution, 278., 80.));
        if ch.source.media() && !m.backup && bus.duck_db > 0. {
            card = card.child(
                bar()
                    .child(fine("Media reduction"))
                    .child(space())
                    .child(mono(format!("{:.1} dB", path.duck_reduction_db), WHITE)),
            );
        }
        card = card.child(line()).child(cap("FULL MIX"));
        if let Some(error) = s.meters.output_error(i) {
            card = card
                .child(label(format!("Reconnecting output. {error}"), 12., 550., 0xf0c574).wrap());
        }
        for (name, value, unit) in [
            ("Momentary · 400 ms", l.momentary_lufs, "LUFS"),
            ("Short term · 3 s", l.short_term_lufs, "LUFS"),
            ("True peak · 3 s", l.true_peak_dbtp, "dBTP"),
            ("Limiter reduction", Some(l.protection_db), "dB"),
        ] {
            let color = if unit == "dBTP" && value.is_some_and(|p| p >= 0.) {
                RED
            } else {
                WHITE
            };
            let reading = value.map_or_else(|| "—".to_owned(), |x| format!("{x:.1} {unit}"));
            card = card.child(
                bar()
                    .child(fine(name))
                    .child(space())
                    .child(mono(reading, color)),
            );
        }
        if l.true_peak_dbtp.is_some_and(|p| p >= 0.) || l.protection_db > 1. {
            card = card.child(
                label(
                    "Lower the output gain to leave more headroom.",
                    12.,
                    500.,
                    0xf0c574,
                )
                .wrap(),
            );
        }
        if bus.device.is_mixer() && s.nv.through_mix() {
            card = card
                .child(line())
                .child(mono("→  NVIDIA Broadcast", GREEN))
                .child(fine("Readings are before NVIDIA effects.").wrap());
        }
        out = out.child(card);
    }
    let right = panel()
        .w(344.)
        .child(title("Output checks"))
        .child(
            fine("Estimates include send gain, media ducking, channel mode and output gain before summing and limiting.").wrap(),
        )
        .child(out)
        .child(button("Edit routing", false, |s| {
            s.refresh_devices();
            s.tab = 1;
        }));
    col().grow(1.).gap(10.).child(self_test::strip(s)).child(
        row()
            .key("signalTrace")
            .grow(1.)
            .gap(14.)
            .child(left)
            .child(center)
            .child(right),
    )
}
fn routing_button(marker: &str, name: &str, active: bool, f: impl Fn(&mut State) + 'static) -> El {
    let label = format!("{marker}{name}");
    // Keep the marker with the first character, even before a long unbroken name.
    let leading = 0..label.ceil_char_boundary(marker.len() + 1);
    let (button, text) = button_parts(label, active);
    let text = if marker.is_empty() {
        text
    } else {
        text.no_wrap_range(leading)
    };
    // If three lines aren't enough, keep both the marker and the paused status.
    button
        .min_h(32.)
        .py(6.)
        .child(text.shrink().wrap_anywhere().max_lines(3).elide_middle())
        .on_press(f)
}
fn routing(s: &State, view_status: &ViewStatus<'_>) -> El {
    let mut sources = scroll("source-picker");
    let loopbacks = s.devices.loopbacks();
    let show_paused = s.desk.routing_paused;
    let paused_apps = if show_paused {
        s.devices.paused_apps.as_slice()
    } else {
        &[]
    };
    let show_apps = cfg!(all(windows, not(feature = "portable")))
        || !s.devices.apps.is_empty()
        || !s.devices.paused_apps.is_empty();
    for (group, items, paused) in [
        ("MICROPHONES", s.devices.inputs.as_slice(), &[][..]),
        ("APP AUDIO", s.devices.apps.as_slice(), paused_apps),
        ("SPEAKER AUDIO", loopbacks.as_slice(), &[][..]),
    ] {
        let is_playback = group == "SPEAKER AUDIO";
        if group == "APP AUDIO" {
            if !show_apps {
                continue;
            }
            let mut header = bar().child(cap(group)).child(space());
            if !s.devices.paused_apps.is_empty() {
                header = header.child(
                    button(
                        if show_paused {
                            "Hide paused"
                        } else {
                            "Show paused"
                        },
                        show_paused,
                        |s| s.desk.routing_paused = !s.desk.routing_paused,
                    )
                    .key("routingPaused"),
                );
            }
            sources = sources.child(line()).child(header).child(
                fine(
                    "Start playback or show paused apps. App sources last until you close Faderbird.",
                )
                .wrap(),
            );
        } else if is_playback {
            if items.is_empty() {
                continue;
            }
            sources = sources.child(line()).child(cap(group)).child(
                fine("Capture everything playing on one device. Keep calls off their own return.")
                    .wrap(),
            );
        } else {
            sources = sources.child(cap(group));
        }
        for d in items.iter().chain(paused) {
            if d.cable() {
                continue;
            }
            let dev = d.clone();
            let added = s
                .session
                .inputs
                .iter()
                .position(|ch| ch.source.id == dev.id);
            let marker = if added.is_some() { "✓  " } else { "+  " };
            let name = d.name.trim_start_matches("Playback · ");
            let paused_name = paused.contains(d).then(|| format!("{name} · Paused"));
            let name = paused_name.as_deref().unwrap_or(name);
            sources = sources.child(
                routing_button(marker, name, added.is_some(), move |s| {
                    if let Some(i) = input_index(s, &dev.id) {
                        s.select(i);
                        s.inspector = Inspector::Effect;
                        s.tab = TUNE
                    } else if is_playback {
                        let current = s.devices.loopbacks().into_iter().find(|d| d.id == dev.id);
                        let Some(device) = current else {
                            s.error = "That source is no longer available. Refresh devices and try again.".into();
                            return;
                        };
                        s.error.clear();
                        add_input(s, &device)
                    } else {
                        add_input(s, &dev)
                    }
                })
                .key(format!("routingSource-{}", d.id)),
            )
        }
    }
    let mut left = panel().w(316.).child(
        bar()
            .child(title("Sources"))
            .child(space())
            .child(button("Refresh", false, State::refresh_devices).key("routingRescan")),
    );
    if s.discovery.devices_scanning() {
        left = left.child(fine("Scanning devices…").key("routingScanStatus").wrap());
    } else if let Some(error) = s.discovery.devices_error() {
        left = left.child(
            label(format!("Device refresh failed. {error}"), 12., 500., RED)
                .key("routingScanError")
                .wrap(),
        );
    }
    let left = left.child(sources);
    let mut buses = scroll("buses");
    for (i, bus) in s.session.outputs.iter().enumerate() {
        let bus_id = bus.device.id.clone();
        let mute_id = bus_id.clone();
        let status = view_status.output(i);
        // Wrap long names within the mix column so the Devices picker stays in view.
        let mix_name = |name: &str, color| {
            label(name, 14., 500., color)
                .grow(1.)
                .shrink()
                .wrap_anywhere()
                .max_lines(3)
                .elide_middle()
        };
        let mut card = col()
            .key(format!("busCard{}", bus.device.id))
            .gap(12.)
            .padding(14.)
            .fill(c(0x1e2027))
            .radius(10.)
            .child(
                bar()
                    .child(mono(format!("{:02}", i + 1), RED))
                    .child(mix_name(&bus.device.name, WHITE))
                    .child(source_edit::output_remove_button(s, bus)),
            );
        if let Some(confirm) = source_edit::output_removal_confirm(s, i, bus) {
            card = card.child(confirm);
        }
        card = card
            .child(
                bar()
                    .child(meters::output(s, i, status, 176.))
                    .child(space())
                    .child(
                        status
                            .badge()
                            .key(format!("routingOutputStatus{}", bus.device.id)),
                    ),
            )
            .child(
                bar()
                    .child(slider(
                        s,
                        format!("busGain{bus_id}"),
                        ("Output gain", -48., 12., 0., "dB"),
                        bus.gain,
                        225.,
                        output_gain(bus_id.clone()),
                    ))
                    .child(space())
                    .child(button("Mute", bus.mute, move |s| {
                        if let Some(bus) = s
                            .session
                            .outputs
                            .iter_mut()
                            .find(|b| b.device.id == mute_id)
                        {
                            bus.mute ^= true;
                            s.changed()
                        }
                    })),
            );
        if let Some(error) = s.meters.output_error(i) {
            card = card
                .child(label(format!("Reconnecting output. {error}"), 12., 550., 0xf0c574).wrap());
        }
        card = card.child(line()).child(cap("SEND TO THIS OUTPUT"));
        for (j, ch) in s.session.inputs.iter().enumerate() {
            let send = route_status::SendStatus::for_route(&view_status.routes, j, i);
            let src = &ch.source.id;
            let dst = &bus.device.id;
            card = card
                .child(
                    bar()
                        .child(mix_name(
                            &ch.source.name,
                            if send.enabled { WHITE } else { MUTED },
                        ))
                        .child(send_switch(s, j, i).key(format!("routingSend{src}|{dst}"))),
                )
                .child(fader(
                    s,
                    format!("sendGain{src}|{dst}"),
                    ("Send level", -60., 12., 0., "dB"),
                    ch.send_gain[i],
                    248.,
                    Some((
                        send.caption(false, Some(format!("routingRoute{src}|{dst}"))),
                        send.enabled,
                    )),
                    send_gain(src.clone(), dst.clone()),
                ));
        }
        buses = buses.child(card)
    }
    if s.session.outputs.is_empty() {
        buses = buses.child(fine("Add an output, then turn on the input sends.").wrap())
    }
    let center = panel()
        .grow(1.)
        .child(title("Output mixes"))
        .child(fine("For mix-minus, leave the return app off its own mix.").wrap())
        .child(buses);
    let mut choices = scroll("bus-picker");
    if cfg!(windows) {
        choices = choices.child(cap("VIRTUAL MICROPHONE"));
        if let Some(mic) = &s.mic {
            choices=choices.child(mono("CONNECTED",GREEN)).child(body(&mic.endpoint).wrap())
            .child(fine("Choose this mic in your call or recording app. Keep Faderbird open to stay connected.").wrap());
        } else if s.attaching.is_some() {
            choices = choices.child(fine(s.mic_progress()).wrap());
        } else if !view_status.driver_installed() {
            choices=choices.child(title("Faderbird Mic"))
            .child(fine("Install the signed USBip driver once to use Faderbird Mic as a Windows microphone. Windows will ask for administrator approval.").wrap())
            .child(fine("USB devices reconnect briefly. Finish calls and file transfers before setup.").wrap())
            .child(button("Install driver and connect",true,State::install_driver));
            if !s.mic_error.is_empty() && !s.mic_error.contains("Install the Faderbird Mic driver")
            {
                choices = choices.child(label(&s.mic_error, 12., 500., RED).wrap());
            }
        } else {
            choices = choices.child(fine(&s.mic_error).wrap()).child(button(
                "Connect Faderbird Mic",
                false,
                State::attach,
            ));
            if s.mic_error == crate::STALE_MIC && s.engine.is_none() && s.retiring.is_none() {
                choices = choices.child(
                    button("Restart USBip and connect", true, State::repair_mic).key("repairMic"),
                );
            }
        }
        if !s.session.outputs.iter().any(|b| b.device.is_mixer()) {
            choices = choices.child(button("+   Faderbird Mic", false, |s| {
                if let Err(e) = s.check_mic_output() {
                    s.error = e.to_string();
                    return;
                }
                s.error.clear();
                s.session.add_bus(Device::virtual_mic());
                s.changed()
            }));
        }
        choices = choices.child(line());
    }
    choices = choices.child(cap("ADD DESTINATION"));
    for d in s.devices.playback_outputs() {
        if output_index(s, &d.id).is_some() {
            continue;
        }
        let id = d.id.clone();
        choices = choices.child(
            routing_button("+   ", &d.name, false, move |s| {
                add_playback_output(s, &id);
            })
            .key(format!("routingAddOutput{}", d.id)),
        )
    }
    choices = choices.child(fine("New sources and outputs start with sends off.").wrap());
    if !s.devices.volumes.is_empty() {
        choices = choices.child(line()).child(cap("WINDOWS VOLUME")).child(
            fine("Changes playback for all apps. Refresh to read changes made outside Faderbird.")
                .wrap(),
        );
        for dev in &s.devices.outputs {
            if let Some(level) = s.devices.volumes.get(&dev.id).copied() {
                let id = dev.id.clone();
                let mute_id = id.clone();
                choices = choices
                    .child(
                        bar().child(body(dev.name.clone()).grow(1.).wrap()).child(
                            button("Mute", level.mute, move |s| {
                                if let Some(current) = s.devices.volumes.get(&mute_id).copied()
                                    && s.devices.outputs.iter().any(|d| d.id == mute_id)
                                    && let Err(e) =
                                        s.set_volume(mute_id.clone(), None, Some(!current.mute))
                                {
                                    s.error = e.to_string();
                                }
                            })
                            .key(format!("volumeMute{id}")),
                        ),
                    )
                    .child(slider(
                        s,
                        format!("volume{id}"),
                        ("Volume", 0., 100., 0., "%"),
                        level.percent,
                        244.,
                        playback_volume(id),
                    ));
            }
        }
    }
    if cfg!(windows) {
        choices = choices
            .child(line())
            .child(cap("ECHO REFERENCE"))
            .child(fine("Choose the device playing remote voices.").wrap())
            .child(button("None", s.session.reference.is_none(), |s| {
                if s.session.inputs.iter().any(|ch| ch.active(Fx::Echo)) {
                    s.error =
                        "Disable echo cancellation before removing the speaker reference.".into();
                    return;
                }
                s.session.reference = None;
                s.changed()
            }));
        for d in s.devices.physical_playback() {
            let id = d.id.clone();
            choices = choices.child(
                routing_button("", &d.name, s.session.reference.as_ref() == Some(d), move |s| {
                    let current = s.devices.physical_playback().find(|d| d.id == id).cloned();
                    let Some(device) = current else {
                        s.error = "That echo reference is no longer available. Refresh devices and try again.".into();
                        return;
                    };
                    s.error.clear();
                    s.session.reference = Some(device);
                    s.changed()
                })
                .key(format!("routingEcho{}", d.id)),
            )
        }
    }
    row()
        .grow(1.)
        .gap(14.)
        .child(left)
        .child(center)
        .child(panel().w(308.).child(title("Devices")).child(choices))
}
fn pretty(id: &str) -> String {
    let mut name = id.replace('_', " ");
    name[0..1].make_ascii_uppercase();
    name
}
fn nv_card(id: &str, state: &Value, all: &Value) -> El {
    let on = state["enabled"] == true;
    let mut params = state.clone();
    params.as_object_mut().unwrap().remove("enabled");
    let id = id.to_string();
    let effect = id.clone();
    let mut card =
        col()
            .gap(10.)
            .padding(14.)
            .fill(c(RAISED))
            .radius(10.)
            .child(bar().child(body(pretty(&id))).child(space()).child(toggle(
                &id,
                on,
                move |s| s.nvidia(Action::Effect(effect.clone(), !on, Value::Null)),
            )));
    if !on {
        let conflicts = crate::broadcast::conflicts(&id)
            .iter()
            .filter(|k| all[**k]["enabled"] == true)
            .map(|k| pretty(k))
            .collect::<Vec<_>>();
        if !conflicts.is_empty() {
            card = card.child(fine(format!("Enabling replaces {}", conflicts.join(" and "))).wrap())
        }
        return card;
    }
    for (key, v) in params.as_object().unwrap() {
        let id = id.clone();
        let field = key.clone();
        let change = move |s: &mut State, value: Value| {
            s.nvidia(Action::Effect(
                id.clone(),
                true,
                json!({field.clone():value}),
            ))
        };
        let row = match key.as_str() {
            "strength" | "zoom" | "warmth" => {
                let n = (v.as_f64().unwrap_or(0.5) * 100.).round() as i32;
                let minus = change.clone();
                bar()
                    .child(fine(pretty(key)))
                    .child(space())
                    .child(button("−", false, move |s| {
                        minus(s, json!(((n - 5).max(0) as f64) / 100.))
                    }))
                    .child(mono(format!("{n}%"), WHITE))
                    .child(button("+", false, move |s| {
                        change(s, json!(((n + 5).min(100) as f64) / 100.))
                    }))
            }
            "mode" | "micProfile" | "model" => {
                let values: &[&str] = match key.as_str() {
                    "micProfile" => &["default", "bright", "full", "warm"],
                    "model" => &["performance", "balanced", "quality"],
                    _ => &["performance", "quality"],
                };
                let mut opts = bar().gap(4.);
                for &name in values {
                    let set = change.clone();
                    opts = opts.child(button(pretty(name), v == name, move |s| {
                        set(s, json!(name))
                    }))
                }
                opts
            }
            "multiplier" => {
                let set = change.clone();
                bar()
                    .child(button("2×", v == 2, move |s| set(s, json!(2))))
                    .child(button("4×", v == 4, move |s| change(s, json!(4))))
            }
            "faceTracking" => {
                let on = v == true;
                bar()
                    .child(fine("Face tracking"))
                    .child(space())
                    .child(toggle("Face tracking", on, move |s| change(s, json!(!on))))
            }
            "outputHeight" => {
                let mut opts = bar();
                for h in [720, 1080, 1440, 2160] {
                    let set = change.clone();
                    opts = opts.child(button(format!("{h}p"), v == h, move |s| set(s, json!(h))))
                }
                opts
            }
            "imagePath" => fine(v.as_str().unwrap_or_default()).wrap(),
            _ => continue,
        };
        card = card.child(row)
    }
    card
}
fn broadcast(s: &State) -> El {
    let mut menu = panel()
        .w(254.)
        .child(title("NVIDIA Broadcast"))
        .child(line());
    for (i, label) in ["Microphone", "Speakers", "Camera"].iter().enumerate() {
        menu = menu.child(button(*label, s.section == i, move |s| s.section = i))
    }
    let transport = if s.waiting.is_some() {
        "Connecting…"
    } else if s.nv.transport.is_empty() {
        "Disconnected"
    } else {
        "Connected"
    };
    menu = menu
        .child(space())
        .child(cap("LOCAL HTTP"))
        .child(body(transport))
        .child(fine("127.0.0.1:18100/gateway"))
        .child(button("Refresh", false, |s| s.nvidia(Action::Refresh)));
    if !s.nv_error.is_empty() {
        menu = menu.child(label(&s.nv_error, 12., 500., RED).wrap());
    }
    if s.nv.transport.is_empty() {
        return row().grow(1.).gap(14.).child(menu).child(
            panel()
                .grow(1.)
                .center()
                .child(title("Waiting for NVIDIA Broadcast"))
                .child(fine(
                    "Open Broadcast, enable the local HTTP gateway and refresh.",
                )),
        );
    }
    let kind = ["microphone", "speaker", "camera"][s.section];
    let mut devices = scroll("nv-devices");
    if kind == "microphone" {
        let active = s.nv.through_mix();
        devices=devices.child(cap("MIX THROUGH BROADCAST"))
            .child(body("Faderbird Mic  →  NVIDIA Broadcast"))
            .child(fine("Choose Microphone (NVIDIA Broadcast) in Discord for the processed mix. Faderbird restores this path on launch.").wrap())
            .child(button(if active {"✓  Using Faderbird Mic"}else{"Use Faderbird Mic"},active,|s|{
                match s.broadcast_mix(){Ok(action)=>s.nvidia(action),Err(e)=>s.error=e.to_string()}
            })).child(line()).child(cap("DIRECT INPUT"));
    }
    if let Some(list) = s.nv.devices[format!("{kind}s")].as_array() {
        for device in list {
            let id = device["id"].as_str().unwrap_or("").to_owned();
            let dev = id.clone();
            let name = device["name"]
                .as_str()
                .unwrap_or("Device")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace(" )", ")");
            if kind == "microphone"
                && name.contains(crate::microphone::NAME)
                && !name.contains("System Default")
            {
                continue;
            }
            let active = device["active"] == true;
            devices = devices.child(button(name, active, move |s| {
                if !active || (kind == "microphone" && s.session.broadcast_mix) {
                    s.nvidia(Action::Device(kind.to_string(), dev.clone()))
                }
            }));
            if active && let Some(sizes) = device["availableResolutions"].as_array() {
                for size in sizes {
                    let id = id.clone();
                    let size = size.clone();
                    devices = devices.child(button(
                        format!(
                            "{} × {}   {} fps",
                            size["width"], size["height"], size["frameRate"]
                        ),
                        device["currentResolution"] == size,
                        move |s| s.nvidia(Action::Resolution(id.clone(), size.clone())),
                    ))
                }
            }
        }
    }
    devices = devices
        .child(line())
        .child(fine("Device and effect changes here apply directly to NVIDIA Broadcast.").wrap());
    let mut effects = scroll(&format!("nv-{kind}"));
    if let Some(values) = s.nv.state[kind].as_object() {
        for (id, value) in values {
            if value["enabled"].is_boolean() {
                effects = effects.child(nv_card(id, value, &s.nv.state[kind]))
            }
        }
    } else {
        effects = effects
            .child(fine("Open NVIDIA Broadcast, enable its local gateway and refresh.").wrap())
    }
    row()
        .grow(1.)
        .gap(14.)
        .child(menu)
        .child(
            panel()
                .w(342.)
                .child(title(if kind == "microphone" {
                    "Signal path"
                } else {
                    "Device"
                }))
                .child(devices),
        )
        .child(
            panel()
                .grow(1.)
                .child(title(format!("{} effects", pretty(kind))))
                .child(effects),
        )
}
fn mcp_settings(s: &State) -> El {
    let server = &s.mcp;
    let live = server.running();
    let port = single_line_input(&server.port, rune::tok::type_::BODY, 8.)
        .key("mcpPort")
        .label("Local MCP port")
        .color(c(WHITE))
        .fill(c(BG))
        .border(1., c(LINE))
        .radius(7.)
        .h(36.)
        .w(120.)
        .on_edit(|s: &mut State| &mut s.mcp.port)
        .on_submit(|s: &mut State, _| s.mcp.apply(true, false));
    let mut connection = scroll("mcp-connection")
        .gap(16.)
        .child(
            bar()
                .child(cap("STREAMABLE HTTP"))
                .child(space())
                .child(mono(
                    if live { "LISTENING" } else { "OFFLINE" },
                    if live { GREEN } else { MUTED },
                )),
        )
        .child(
            bar()
                .padding(12.)
                .radius(9.)
                .fill(c(BG))
                .child(mono(server.url(), WHITE))
                .child(space())
                .child(button("Copy URL", false, |s| s.mcp.copy(false))),
        )
        .child(
            bar().child(body("Local port")).child(port).child(
                button(
                    if live { "Apply port" } else { "Start server" },
                    true,
                    |s| s.mcp.apply(true, false),
                )
                .key(if live {
                    "applyMcpPort"
                } else {
                    "startMcpServer"
                }),
            ),
        )
        .child(
            fine("Choose a port from 1024 to 65535. Changing it leaves the audio mix running.")
                .wrap(),
        );
    if !server.problem.is_empty() {
        connection = connection.child(
            label(&server.problem, 13., 500., RED)
                .key("mcpProblem")
                .wrap(),
        );
    }
    connection=connection.child(line()).child(cap("ACCESS KEY"))
        .child(fine("Only share your key with trusted clients. They can start microphones, route application audio and change NVIDIA Broadcast.").wrap())
        .child(bar().child(button("Copy key",false,|s|s.mcp.copy(true)))
            .child(button("Replace key",false,|s|{let live=s.mcp.running();s.mcp.apply(live,true)})))
        .child(fine("Replacing the key disconnects direct HTTP clients until you update them.").wrap());
    if !server.notice.is_empty() {
        connection = connection.child(
            label(&server.notice, 13., 500., GREEN)
                .key("mcpNotice")
                .wrap(),
        )
    }
    let mut header = bar().child(title("Local MCP server")).child(space());
    if live {
        header = header
            .child(button("Stop server", false, |s| s.mcp.apply(false, false)).key("stopMcpServer"))
    } else if server.stop_pending {
        header = header.child(
            button("Retry saving stop", false, |s| s.mcp.apply(false, false))
                .key("retrySavingStop"),
        );
    }
    let info=scroll("mcp-clients").gap(14.)
        .child(bar().child(cap("COMMAND LINE")).child(space()).child(mono(if server.cli_installed{"INSTALLED"}else{"OPTIONAL"},if server.cli_installed{GREEN}else{MUTED})))
        .child(bar().child(button(if live{"Open CLI"}else{"Start server + CLI"},true,|s|s.mcp.open_cli()).key("openCli"))
            .child(button(if server.cli_installed{"Reinstall CLI"}else{"Install CLI"},false,|s|s.mcp.install_cli()).key("installCli")))
        .child(fine(if server.cli_installed{"Run faderbird in a terminal or open a connected prompt here."}else{"Install faderbird for your account or open a connected prompt here."}).wrap())
        .child(mono("faderbird chain --input C1U",GREEN))
        .child(line())
        .child(cap("STDIO"))
        .child(body("Launch Faderbird with the argument --mcp-stdio.").wrap())
        .child(fine("The local client follows your port and key automatically. Keep Faderbird open to control the mixer.").wrap())
        .child(line()).child(cap("DIRECT HTTP"))
        .child(body("Paste the URL and key into your client.").wrap())
        .child(fine("Use Bearer authentication. The server accepts connections from this PC only.").wrap())
        .child(line()).child(cap("ACTIVITY THIS SESSION"))
        .child(bar().child(body("Tool calls")).child(space()).child(mono(server.calls.to_string(),WHITE)))
        .child(bar().child(body("Last tool")).child(space()).child(mono(if server.last_tool.is_empty(){"None"}else{&server.last_tool},MUTED)));
    row()
        .grow(1.)
        .gap(14.)
        .child(
            panel()
                .grow(1.)
                .child(header)
                .child(line())
                .child(connection),
        )
        .child(
            panel()
                .w(408.)
                .child(title("Connect a client"))
                .child(line())
                .child(info),
        )
}
fn loading_mix() -> El {
    col()
        .key("loadingMix")
        .w_full()
        .h_full()
        .fill(c(BG))
        .center()
        .gap(14.)
        .child(logo())
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    match &s.startup {
        Startup::Ready => {}
        Startup::Loading => return loading_mix().child(fine("Loading your mix…")),
        Startup::Failed(failure) => {
            let message = match failure {
                StartupFailure::Spawn(e) => format!("Could not start the mixer. {e}"),
                StartupFailure::Panicked => "Could not load the mixer.".into(),
            };
            return loading_mix()
                .child(label(message, 14., 500., RED).wrap())
                .child(fine("Close and reopen Faderbird to try again.").key("startupReopen"));
        }
    }
    let view_status = ViewStatus::new(s);
    let main = match s.tab {
        0 => desk::view(s, cx.window_size().0, &view_status),
        1 => routing(s, &view_status),
        2 => broadcast(s),
        3 => mcp_settings(s),
        4 => signal_view(s, &view_status),
        5 => credits::view(s),
        #[cfg(windows)]
        general::TAB => general::view(s),
        PROFILES => profiles::view(s),
        guide::TAB => guide::view(s, &view_status),
        COMPARE => compare::view(s, cx.window_size()),
        _ => {
            let mut mixer = row().grow(1.).gap(14.).child(input_list(s));
            let confirm = source_edit::input_removal_confirm(s);
            if let Some(ch) = s.session.inputs.get(s.selected) {
                let details = inspector(s, ch, cx.window_size().1 < 710.);
                let details = if let Some(confirm) = confirm {
                    col()
                        .w(362.)
                        .gap(10.)
                        .child(confirm)
                        .child(details.grow(1.))
                } else {
                    details
                };
                mixer = mixer.child(chain(s, ch)).child(details);
            } else {
                mixer = mixer.child(
                    panel()
                        .grow(1.)
                        .center()
                        .child(title("Select a microphone to begin"))
                        .child(button("Open Mixer", true, |s| navigate(s, 0))),
                );
                if let Some(confirm) = confirm {
                    mixer = mixer.child(col().w(362.).child(confirm));
                }
            }
            mixer
        }
    };
    let mut foot = bar().key("footerBar").px(24.).h(56.);
    if !s.error.is_empty() {
        foot = foot
            .child(label(&s.error, 13., 500., RED).grow(1.).wrap())
            .child(button("Dismiss", false, |s| s.error.clear()).key("dismissError"))
    } else {
        let main = s.session.main_output();
        foot = foot.child(cap("MAIN OUT"));
        if let Some(i) = main {
            let status = view_status.output(i);
            foot = foot
                .child(body(&s.session.outputs[i].device.name).truncate())
                .child(meters::output(s, i, status, 155.))
                .child(status.badge().key("mainOutStatus"));
        } else {
            foot = foot
                .child(body("No output").key("mainOutStatus"))
                .child(meters::stereo(Default::default(), 155., false));
        }
        let mode = main.map_or(OutputMode::Stereo, |i| s.session.outputs[i].mode);
        foot = foot
            .child(space())
            .child(mono(format!("48 kHz   /   {}", mode.name()), DIM).key("mainOutMode"))
            .child(button("Routing", false, |s| navigate(s, 1)).key("footerRouting"))
    }
    let mut footer = col().w_full();
    if let Some(problem) = s.session_store.load_error() {
        let mut recovery = bar()
            .key("sessionRecoveryBanner")
            .w_full()
            .px(24.)
            .py(10.)
            .fill(c(WINE));
        if s.session_store.confirm_replace {
            recovery = recovery
                .child(
                    label(
                        format!(
                            "Back up {} and replace it with the current session?",
                            s.session_store.file_name()
                        ),
                        13.,
                        500.,
                        WHITE,
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(
                    button("Cancel", false, |s| s.session_store.confirm_replace = false)
                        .key("cancelRecoverSession"),
                )
                .child(
                    button("Confirm replace", true, |s| s.recover_session_with_backup())
                        .key("confirmRecoverSession"),
                );
        } else {
            recovery = recovery
                .child(
                    label(
                        format!(
                            "Session not loaded ({problem}). Autosave is paused to protect {}.",
                            s.session_store.file_name()
                        ),
                        13.,
                        500.,
                        RED,
                    )
                    .grow(1.)
                    .wrap(),
                )
                .child(
                    button("Retry load", false, |s| s.retry_session_load()).key("retrySessionLoad"),
                )
                .child(
                    button("Back up & replace", true, |s| {
                        s.session_store.confirm_replace = true
                    })
                    .key("recoverSession"),
                );
        }
        footer = footer
            .child(line().key("sessionBannerRule"))
            .child(recovery);
    } else if let Some(warning) = s.session_save_warning() {
        footer = footer.child(line().key("sessionBannerRule")).child(
            bar()
                .key("sessionSaveWarning")
                .w_full()
                .px(24.)
                .py(10.)
                .fill(c(WINE))
                .child(label(warning, 13., 500., 0xf0c574).grow(1.).wrap())
                .child(
                    button("Retry now", false, |s| s.retry_session_save()).key("retrySessionSave"),
                ),
        );
    }
    footer = footer.child(foot);
    col()
        .w_full()
        .h_full()
        .fill(c(BG))
        .child(top(s, &view_status))
        .child(
            col()
                .px(20.)
                .grow(1.)
                .child(main.key(format!("page{}", s.tab))),
        )
        .child(footer)
}

#[cfg(test)]
pub(crate) fn route_cache_state(count: usize) -> State {
    let mut s = State::test_state();
    s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
        supported: true,
        driver_installed: false,
        connected: false,
    });
    s.session.add_bus(Device {
        id: "phones".into(),
        name: "Headphones".into(),
    });
    s.session.outputs[0].duck_db = 12.;
    for i in 0..count {
        let mic = Device {
            id: format!("mic{i}"),
            name: format!("Mic {i}"),
        };
        s.devices.inputs.push(mic.clone());
        s.session.inputs.push(Channel::new(mic, 1));
    }
    let first = &mut s.session.inputs[0];
    first.fallback = Some(Device {
        id: "backup".into(),
        name: "Headset".into(),
    });
    s.capture_revisions.insert(first.source.id.clone(), 7);
    for stage in &mut first.stages {
        stage.on = stage.kind == Fx::Compress;
    }
    s.meters = crate::audio::Meters::for_session(&s.session);
    s.meters.frames = 480;
    s.meters.loudness[0].duck_reduction_db = 6.;
    s.meters.test_backup(0, true);
    for meter in &mut s.meters.inputs {
        meter.audible = true;
        meter.raw = 0.25;
        meter.peak = 0.25;
    }
    let first = &mut s.meters.inputs[0];
    first.peak = 0.;
    first.levels[Fx::Compress as usize].before = first.raw;
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::Volume;
    use crate::model::{ORDER, Session};
    use rune::accesskit::{Action as Ak, ActionData::NumericValue};
    use std::sync::mpsc;

    #[test]
    fn blank_fields_keep_an_accessible_caret_after_clearing() {
        let mut rt = rune::Runtime::new(
            rune::TextEdit::default(),
            |edit, _| {
                single_line_input(edit, rune::tok::type_::BODY, 8.)
                    .label("Profile name")
                    .placeholder("Name this mix", c(MUTED))
                    .size(160., 34.)
                    .on_edit(|edit: &mut rune::TextEdit| edit)
            },
            (320., 100.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        for value in ["", "A mix", ""] {
            rt.update(|edit, _| *edit = rune::TextEdit::new(value));
            rt.frame(0.02);
            let tree = rt.accessibility_tree();
            let (_, field) = tree
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some("Profile name"))
                .unwrap();
            assert_eq!(field.value(), Some(value));
            let caret = field
                .text_selection()
                .expect("missing text selection")
                .focus;
            assert!(field.children().contains(&caret.node));
            assert_eq!(caret.character_index, value.len());
        }
    }

    #[test]
    fn renamed_mic_cannot_be_added_twice() {
        let mut state = State::test_state();
        state.session.inputs.push(channel("mic"));
        let mut renamed = state.session.inputs[0].source.clone();
        renamed.name = "New name".into();
        state.devices.inputs.push(renamed.clone());
        add_input(&mut state, &renamed);
        assert_eq!(state.session.inputs.len(), 1);
    }

    #[test]
    fn pending_mute_actions_follow_devices_across_row_removal() {
        let mut state = State::test_state();
        for id in ["first", "target", "last"] {
            state.session.inputs.push(channel(id));
        }
        for id in ["first", "target", "last"] {
            state.session.add_bus(Device {
                id: id.into(),
                name: id.into(),
            });
        }
        let mute_input = toggle_input_mute("target".into());
        let mute_output = toggle_output_mute("target".into());
        state.session.inputs.remove(0);
        state.session.remove_bus(0);
        mute_input(&mut state);
        mute_output(&mut state);
        assert!(state.session.inputs[0].mute && state.session.outputs[0].mute);
        state.session.inputs.remove(0);
        state.session.remove_bus(0);
        mute_input(&mut state);
        mute_output(&mut state);
        assert!(!state.session.inputs[0].mute && !state.session.outputs[0].mute);
    }

    fn runtime(s: State) -> rune::Runtime<State> {
        let mut rt = rune::Runtime::new(
            s,
            view,
            (1220., 810.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        rt.frame(0.);
        rt
    }

    fn channel(id: &str) -> Channel {
        Channel::new(
            Device {
                id: id.into(),
                name: format!("Mic {id}"),
            },
            0,
        )
    }

    fn run_ui(f: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn fallback_picker_publishes_and_saves_only_valid_changes() {
        run_ui(|| {
            let mut s = State::test_state();
            s.tab = TUNE;
            s.inspector = Inspector::Input;
            s.session.inputs.push(channel("one"));
            s.session.add_bus(Device::virtual_mic());
            s.session.inputs[0].sends[0] = true;
            let backup = channel("backup").source;
            s.devices.inputs = vec![
                s.session.inputs[0].source.clone(),
                backup.clone(),
                channel("NVIDIA Broadcast").source,
            ];
            s.engine = Some(crate::audio::test_engine_for(&s.session));
            let (tx, updates) = std::sync::mpsc::channel();
            s.live_sink = Some(tx);
            let mut expected = s.session.clone();
            let mut rt = rune::Runtime::new(
                s,
                |s, _| input_editor(s, &s.session.inputs[s.selected]),
                (400., 1100.),
                rune::Env::new(true, 1.),
            );
            rt.frame(0.);
            let press = |rt: &mut rune::Runtime<State>, name: &str| {
                let [x, y, w, h] = rt.find_by_role("button", name).unwrap().rect;
                rt.pointer_down(x + w / 2., y + h / 2.);
                rt.pointer_up(x + w / 2., y + h / 2.);
                rt.frame(0.02);
            };
            press(&mut rt, "Mic NVIDIA Broadcast");
            assert!(rt.state.error.contains("Broadcast"));
            assert!(rt.state.session == expected && rt.state.save.is_none());
            assert!(updates.try_recv().is_err());
            assert_eq!(rt.state.engine.as_ref().unwrap().edit, 0);

            for (name, fallback, edit) in [("Mic backup", Some(backup), 1), ("None", None, 2)] {
                expected.inputs[0].fallback = fallback;
                press(&mut rt, name);
                assert!(rt.state.error.is_empty());
                assert!(rt.state.session == expected && rt.state.save.is_some());
                assert!(updates.try_recv().unwrap() == expected && updates.try_recv().is_err());
                assert_eq!(rt.state.engine.as_ref().unwrap().edit, edit);

                rt.state.save = None;
                press(&mut rt, name);
                assert!(rt.state.session == expected && rt.state.save.is_none());
                assert!(updates.try_recv().is_err());
                assert_eq!(rt.state.engine.as_ref().unwrap().edit, edit);
            }
        });
    }

    #[test]
    fn route_cache_signal_check_and_choose_mic() {
        fn check_view(rt: &rune::Runtime<State>, expected: &str, backup: bool) {
            let elements = rt.elements();
            if rt.state.tab == 4 {
                let signal = crate::signal::report(&rt.state, 0);
                assert_eq!(signal["why_silent"]["status"], expected);
                for (key, field) in [
                    ("whySilentStatus", "status"),
                    ("whySilentSummary", "summary"),
                ] {
                    let element = elements
                        .iter()
                        .find(|e| e.key.as_deref() == Some(key))
                        .unwrap();
                    assert_eq!(
                        element.text.as_deref(),
                        signal["why_silent"][field].as_str()
                    );
                }
                assert_eq!(
                    elements.iter().any(|e| {
                        e.text.as_deref() == Some("Headset (backup)  →  Headphones")
                    }),
                    backup
                );
            } else {
                assert_eq!(rt.find("guideBackupWarning").is_some(), backup);
                let badge = if backup { "BACKUP MIC" } else { "SELECTED" };
                assert!(elements.iter().any(|e| e.text.as_deref() == Some(badge)));
            }
        }

        run_ui(|| {
            for (tab, name) in [(4, "Signal check"), (guide::TAB, "Choose Mic")] {
                for count in [1, 64] {
                    let mut s = route_cache_state(count);
                    if tab == guide::TAB {
                        guide::open(&mut s);
                    } else {
                        s.tab = tab;
                    }
                    s.engine = Some(crate::audio::test_engine_for(&s.session));
                    let (mut rt, checks) = crate::signal::count_topology_checks(|| runtime(s));
                    println!("{name}, {count} inputs, current: {checks} topology checks");
                    assert_eq!(checks, 1);
                    check_view(&rt, "Chain quiet", true);

                    rt.update(|s, _| s.session.inputs[count - 1].source.name.push('!'));
                    let (_, checks) = crate::signal::count_topology_checks(|| rt.frame(1.));
                    println!("{name}, {count} inputs, stale: {checks} topology checks");
                    assert_eq!(checks, 1);
                    // Let the outgoing guide rows settle after the backup warning disappears.
                    rt.frame(2.);
                    check_view(&rt, "Updating meters", false);

                    rt.update(|s, _| s.engine = None);
                    let (_, checks) = crate::signal::count_topology_checks(|| rt.frame(3.));
                    println!("{name}, {count} inputs, standby: {checks} topology checks");
                    assert_eq!(checks, 0);
                    check_view(&rt, "Standby", false);
                }
            }
        });
    }

    #[test]
    fn fallback_picker_ignores_stale_or_ineligible_presses() {
        let mut s = State::test_state();
        s.session.inputs = vec![channel("one"), channel("two")];
        for ch in &mut s.session.inputs {
            ch.fallback = Some(channel("old").source);
        }
        s.session.add_bus(Device::virtual_mic());
        s.engine = Some(crate::audio::test_engine_for(&s.session));
        let (tx, updates) = std::sync::mpsc::channel();
        s.live_sink = Some(tx);
        let before = s.session.clone();
        let primary = s.session.inputs[0].source.clone();
        let cable = channel("cable").source;
        let backup = channel("backup").source;
        s.devices.inputs = vec![primary.clone(), cable.clone(), backup.clone()];
        let choose = pick_fallback("one".into(), Some(backup));
        let clear = pick_fallback("one".into(), None);

        s.inspector = Inspector::Effect;
        choose(&mut s);
        clear(&mut s);
        s.inspector = Inspector::Input;
        s.select(1);
        choose(&mut s);
        clear(&mut s);
        s.select(0);
        pick_fallback("one".into(), Some(primary))(&mut s);
        pick_fallback("one".into(), Some(cable))(&mut s);
        s.devices.inputs[2].name = "NVIDIA Broadcast".into();
        choose(&mut s);
        s.devices.inputs.pop();
        choose(&mut s);

        assert!(s.session == before && s.save.is_none() && s.error.is_empty());
        assert!(updates.try_recv().is_err());
        assert_eq!(s.engine.as_ref().unwrap().edit, 0);
    }

    #[test]
    fn signal_check_names_unselected_backups_and_waits_for_current_preview_levels() {
        run_ui(|| {
            let mut s = State::test_state();
            s.tab = 4;
            s.session.inputs = vec![channel("one"), channel("two")];
            s.session.inputs[1].fallback = Some(Device {
                id: "backup".into(),
                name: "Headset".into(),
            });
            s.engine = Some(crate::audio::test_engine());
            let mut preview = s.session.clone();
            preview.audition = Some(0);
            s.meters = crate::audio::Meters::for_session(&preview);
            s.meters.frames = 480;
            s.meters.inputs[0].raw = 0.5;
            s.meters.inputs[0].processed = 0.5;
            s.meters.test_backup(1, true);
            s.meters.inputs[1].raw = 0.25;
            let mut rt = runtime(s);
            let visible = |rt: &rune::Runtime<State>, peak| {
                let text = readout(peak);
                rt.elements()
                    .iter()
                    .any(|e| e.text.as_deref() == Some(text.as_str()))
            };
            assert!(
                rt.find_by_role("button", "Mic two · Backup mic · Headset")
                    .is_ok()
            );
            assert!(!visible(&rt, 0.5));
            assert!(visible(&rt, 0.25));
            rt.update(|s, _| {
                s.meters = crate::audio::Meters::for_session(&s.session);
                s.meters.frames = 960;
                s.meters.inputs[0].raw = 0.5;
            });
            rt.frame(0.02);
            assert!(visible(&rt, 0.5));
            assert!(rt.find_by_role("button", "Mic two").is_ok());
        });
    }

    #[test]
    fn rejected_plugin_enable_keeps_the_live_preset_preview() {
        run_ui(|| {
            let dir = tempfile::tempdir().unwrap();
            let bundle = dir.path().join("Missing.vst3");
            let mut s = State::test_state();
            s.plugins.push(bundle.clone());
            let mut ch = channel("mic");
            ch.plugin = Some(bundle.clone());
            s.session.inputs.push(ch);
            s.tab = TUNE;
            s.set_inspector(Inspector::Presets);
            s.start_preset_preview("Busy room");
            let preview = s.active_preset_preview().unwrap().clone();
            let (tx, updates) = mpsc::channel();
            s.live_sink = Some(tx);
            let mut rt = runtime(s);
            let key = "stageTogglemic|Plugin";
            rt.update(|_, tx| tx.scroll_into_view(key));
            rt.frame(0.02);
            rt.click(key);
            assert!(rt.state.active_preset_preview() == Some(&preview));
            assert!(rt.state.error.contains("Rescan"));
            assert!(rt.state.save.is_none() && updates.try_recv().is_err());

            std::fs::create_dir(&bundle).unwrap();
            rt.click(key);
            assert!(rt.state.inspector == Inspector::Effect && rt.state.fx == Fx::Plugin);
            assert!(rt.state.active_preset_preview().is_none());
            assert!(updates.try_recv().unwrap().inputs[0].active(Fx::Plugin));
            assert!(updates.try_recv().is_err());
            std::fs::remove_dir(bundle).unwrap();
            rt.click("effectEnablemic|Plugin");
            assert!(!updates.try_recv().unwrap().inputs[0].active(Fx::Plugin));
        });
    }

    #[test]
    fn control_values_path_reselection_bypasses_without_losing_automation() {
        run_ui(|| {
            let dir = tempfile::tempdir().unwrap();
            let mut s = State::test_state();
            s.tab = TUNE;
            s.fx = Fx::Plugin;
            s.plugins = vec![
                dir.path().join("First.vst3"),
                dir.path().join("Second.vst3"),
            ];
            for path in &s.plugins {
                std::fs::write(path, b"").unwrap();
            }
            let mut ch = channel("mic");
            ch.plugin = Some(s.plugins[0].clone());
            ch.controls.insert(7, 0.25);
            s.session.inputs.push(ch);
            s.toggle_stage("mic", Fx::Plugin);
            let mut rt = runtime(s);
            let tap = |rt: &mut rune::Runtime<State>, name: &str| {
                let [x, y, w, h] = rt
                    .elements()
                    .iter()
                    .find(|e| e.label.as_deref() == Some(name))
                    .unwrap()
                    .visible;
                let (x, y) = (x + w / 2., y + h / 2.);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.frame(0.02);
            };
            assert!(rt.state.session.inputs[0].active(Fx::Plugin));
            tap(&mut rt, "First");
            let ch = &rt.state.session.inputs[0];
            assert_eq!(ch.plugin.as_ref(), Some(&rt.state.plugins[0]));
            assert_eq!(ch.controls, [(7, 0.25)].into());
            assert!(!ch.active(Fx::Plugin));

            rt.update(|s, _| s.toggle_stage("mic", Fx::Plugin));
            rt.frame(0.02);
            assert!(rt.state.session.inputs[0].active(Fx::Plugin));
            tap(&mut rt, "Second");
            let ch = &rt.state.session.inputs[0];
            assert_eq!(ch.plugin.as_ref(), Some(&rt.state.plugins[1]));
            assert!(ch.controls.is_empty());
            assert!(!ch.active(Fx::Plugin));

            // A rescan can finish before the previous buttons leave the screen.
            let before = rt.state.session.clone();
            rt.state.plugins.clear();
            rt.state.save = None;
            tap(&mut rt, "First");
            assert!(rt.state.session == before && rt.state.save.is_none());
        });
    }

    #[test]
    fn tune_and_signal_check_label_the_dry_insert_meter() {
        run_ui(|| {
            for tab in [TUNE, 4] {
                let mut s = State::test_state();
                s.tab = tab;
                s.fx = Fx::Plugin;
                s.session.inputs.push(channel("mic"));
                s.engine = Some(crate::audio::test_engine());
                s.meters = crate::audio::Meters::for_session(&s.session);
                s.meters.frames = 480;
                s.meters.inputs[0].plugin_meter_dry = true;
                let mut rt = runtime(s);
                let dry = |rt: &rune::Runtime<State>| {
                    rt.elements()
                        .iter()
                        .any(|e| e.text.as_deref() == Some(crate::signal::DRY_PLUGIN_NOTE))
                };
                assert!(dry(&rt), "tab {tab}");
                rt.update(|s, _| s.meters.inputs[0].plugin_meter_dry = false);
                rt.frame(0.02);
                assert!(!dry(&rt));
            }
        });
    }

    #[test]
    fn live_scope_fits_minimum_window_and_uses_one_threshold_scale() {
        run_ui(|| {
            let mut s = State::test_state();
            s.tab = TUNE;
            s.fx = Fx::Gate;
            s.session.inputs.push(channel("one"));
            let level = StageLevel {
                before: crate::dsp::amp(-24.),
                after: crate::dsp::amp(-34.),
                ..Default::default()
            };
            s.meters.inputs.push(Default::default());
            s.meters.inputs[0].levels[Fx::Gate as usize] = level;
            s.history.fill(level);

            let mut rt = rune::Runtime::new(s, view, (1070., 650.), rune::Env::new(true, 1.));
            rt.frame(0.);
            let elements = rt.elements();
            let plot = |name| {
                let plot = elements
                    .iter()
                    .find(|e| e.label.as_deref() == Some(name))
                    .unwrap();
                assert_eq!(plot.rect, plot.visible);
                plot.rect
            };
            let before = plot("Before level history");
            let after = plot("After level history");
            assert_eq!(before[1..], after[1..]);
            assert!(before[0] + before[2] < after[0]);
            assert!(after[0] + after[2] <= 1070.);
            for expected in [
                "Before", "After", "-24.0 dB", "-34.0 dB", "-10.0 dB", "dBFS", "−80", "0",
                "−3.2 s", "Now",
            ] {
                let readout = elements
                    .iter()
                    .find(|e| e.text.as_deref() == Some(expected));
                assert!(
                    readout.is_some_and(|e| e.rect == e.visible && !e.text_cut),
                    "{expected} is missing or clipped",
                );
            }

            let y = before[1] + 35.5;
            let (_, lo, hi, _, _) = Fx::Gate.params()[0];
            for (pane, to_y, expected) in [
                (before, y, -34.5),
                (after, y, -34.5),
                (after, after[1], hi),
                (before, before[1] + before[3] - 1., lo),
            ] {
                let x = pane[0] + pane[2] * 0.5;
                rt.pointer_down(x, y + 3.);
                rt.pointer_move(x, to_y);
                rt.pointer_up(x, to_y);
                rt.frame(0.02);
                let gate = rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|stage| stage.kind == Fx::Gate)
                    .unwrap();
                assert_eq!(gate.values[0], expected);
            }
        });
    }

    #[test]
    fn tune_drags_and_drafts_cancel_on_source_deletion() {
        run_ui(|| {
            let mut s = State::test_state();
            s.tab = TUNE;
            s.fx = Fx::Gate;
            s.session.inputs = vec![channel("one"), channel("two")];
            s.selected = 0;
            let mut rt = runtime(s);

            // 1. Parameter slider drag cancelled across MCP deletion (after frame commit).
            let default_gate = Stage::new(Fx::Gate).values[0];
            let (x, y) = rt.find("paramone|Gate|0Track").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x + 40., y);
            rt.frame(0.02);
            assert_ne!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|fx| fx.kind == Fx::Gate)
                    .unwrap()
                    .values[0],
                default_gate
            );
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.select(0);
                s.changed();
            });
            rt.frame(0.02);
            rt.state.save = None;
            rt.pointer_move(x + 80., y);
            rt.pointer_up(x + 80., y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|fx| fx.kind == Fx::Gate)
                    .unwrap()
                    .values[0],
                default_gate
            );

            // 2. Parameter slider stale closure BEFORE frame commit, including removing last input.
            let (x, y) = rt.find("paramtwo|Gate|0Track").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            rt.state.save = None;
            rt.update(|s, _| {
                s.session.inputs.clear();
                s.select(0);
            });
            rt.pointer_move(x + 60., y);
            rt.pointer_up(x + 60., y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert!(rt.state.session.inputs.is_empty());

            // 3. Dynamics graph drag cancelled across source deletion.
            rt.update(|s, _| {
                s.session.inputs = vec![channel("one"), channel("two")];
                s.select(0);
                s.fx = Fx::Gate;
                s.inspector = Inspector::Effect;
            });
            rt.frame(0.02);
            let (x, y) = rt.find("dynamicsGraphone|Gate").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x, y - 10.);
            rt.frame(0.02);
            assert_ne!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|fx| fx.kind == Fx::Gate)
                    .unwrap()
                    .values[0],
                default_gate
            );
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.select(0);
                s.changed();
            });
            rt.frame(0.02);
            rt.state.save = None;
            rt.pointer_move(x, y - 24.);
            rt.pointer_up(x, y - 24.);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|fx| fx.kind == Fx::Gate)
                    .unwrap()
                    .values[0],
                default_gate
            );

            // 4. Input editor balance (pan) and sync delay drags cancelled across source deletion.
            rt.update(|s, _| {
                s.session.inputs = vec![channel("one"), channel("two")];
                s.select(0);
                s.inspector = Inspector::Input;
            });
            rt.frame(0.02);
            for key in ["panoneTrack", "delayoneTrack"] {
                let (x, y) = rt.find(key).unwrap();
                rt.pointer_down(x, y);
                rt.pointer_move(x + 35., y);
                rt.frame(0.02);
                rt.update(|s, _| {
                    s.session.inputs.remove(0);
                    s.select(0);
                    s.changed();
                });
                rt.frame(0.02);
                rt.state.save = None;
                rt.pointer_move(x + 70., y);
                rt.pointer_up(x + 70., y);
                rt.frame(0.02);
                assert!(rt.state.save.is_none());
                assert_eq!(rt.state.session.inputs[0].pan, 0.);
                assert_eq!(rt.state.session.inputs[0].delay, 0.);
                rt.update(|s, _| {
                    s.session.inputs.insert(0, channel("one"));
                    s.select(0);
                    s.inspector = Inspector::Input;
                });
                rt.frame(0.02);
            }

            // 5. VST3 plugin control drag cancelled across source deletion AND plugin swap.
            rt.update(|s, _| {
                let mut one = channel("one");
                one.plugin = Some("a.vst3".into());
                let mut two = channel("two");
                two.plugin = Some("a.vst3".into());
                s.session.inputs = vec![one, two];
                s.meters.controls = vec![
                    vec![(7, "Drive".into(), 0.5)].into(),
                    vec![(7, "Drive".into(), 0.5)].into(),
                ];
                s.select(0);
                s.fx = Fx::Plugin;
                s.inspector = Inspector::Effect;
            });
            rt.frame(0.02);
            let (x, y) = rt.find("vstone|a.vst3|7Track").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x + 30., y);
            rt.frame(0.02);
            assert!(rt.state.session.inputs[0].controls.contains_key(&7));
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.meters.controls.remove(0);
                s.select(0);
                s.changed();
            });
            rt.frame(0.02);
            rt.state.save = None;
            rt.pointer_move(x + 70., y);
            rt.pointer_up(x + 70., y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert!(rt.state.session.inputs[0].controls.is_empty());

            // Same input, plugin swapped mid-drag before frame commit.
            let (x, y) = rt.find("vsttwo|a.vst3|7Track").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(rt.state.session.inputs[0].controls.contains_key(&7));
            rt.state.save = None;
            rt.update(|s, _| {
                s.session.inputs[0].plugin = Some("b.vst3".into());
                s.session.inputs[0].controls.clear();
            });
            rt.pointer_move(x + 60., y);
            rt.pointer_up(x + 60., y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert!(rt.state.session.inputs[0].controls.is_empty());

            // 6. Number edit draft key is scoped to source ID and does not attach to next input.
            rt.update(|s, _| {
                s.session.inputs = vec![channel("one"), channel("two")];
                s.select(0);
                s.fx = Fx::Eq;
                s.inspector = Inspector::Effect;
            });
            rt.frame(0.02);
            let (x, y) = rt.find("paramone|Eq|1").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert!(rt.find("numberField").is_some());
            rt.key(rune::Key::Text("-5".into()).into());
            rt.frame(0.02);
            // Simulate source removal leaving stale draft key behind.
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.selected = 0;
            });
            rt.frame(0.02);
            assert!(rt.find("numberField").is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .find(|fx| fx.kind == Fx::Eq)
                    .unwrap()
                    .values[1],
                0.
            );
            rt.state.save = None;
        });
    }

    #[test]
    fn tune_reorder_and_param_drag_handle_mid_drag_stage_reorder() {
        run_ui(|| {
            let mut s = State::test_state();
            s.tab = TUNE;
            s.fx = Fx::Gate;
            s.session.inputs = vec![channel("one"), channel("two")];
            s.selected = 0;
            let mut rt = runtime(s);

            // 1. Stage grip drag cancels safely when MCP reorders stages mid-drag (after frame).
            let (x, y) = rt.find("gripone|Gate").unwrap();
            let (_, next_y) = rt.find("gripone|Expand").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x, next_y);
            rt.frame(0.02);
            assert!(rt.state.drag.is_some());
            rt.update(|s, _| {
                let stages = &mut s.session.inputs[0].stages;
                let pos = stages.iter().position(|fx| fx.kind == Fx::Gate).unwrap();
                let gate = stages.remove(pos);
                stages.insert(10, gate);
            });
            let expected_order: Vec<Fx> = rt.state.session.inputs[0]
                .stages
                .iter()
                .map(|fx| fx.kind)
                .collect();
            rt.frame(0.02);
            rt.pointer_move(x, next_y + 49.);
            rt.pointer_up(x, next_y + 49.);
            rt.frame(0.02);
            assert!(rt.state.drag.is_none());
            assert!(rt.state.save.is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .map(|fx| fx.kind)
                    .collect::<Vec<_>>(),
                expected_order
            );

            // 2. Stage grip stale closure BEFORE frame commit when another stage shifts Expand's slot.
            let (x, y) = rt.find("gripone|Expand").unwrap();
            let (_, down_y) = rt.find("gripone|Eq").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x, down_y);
            rt.frame(0.02);
            assert!(rt.state.drag.is_some());
            rt.update(|s, _| {
                let stages = &mut s.session.inputs[0].stages;
                let hp = stages.remove(0);
                stages.insert(8, hp);
            });
            let expected_order: Vec<Fx> = rt.state.session.inputs[0]
                .stages
                .iter()
                .map(|fx| fx.kind)
                .collect();
            // Deliver pointer_up immediately without rebuilding the frame first.
            rt.pointer_up(x, down_y);
            rt.frame(0.02);
            assert!(rt.state.drag.is_none());
            assert!(rt.state.save.is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .map(|fx| fx.kind)
                    .collect::<Vec<_>>(),
                expected_order
            );

            // 3. Parameter slider drag survives stage reorder without indexing stale stage position.
            // Reset stages to default order and select Gate (index 4, 5 params).
            rt.update(|s, _| {
                s.session.inputs[0] = channel("one");
                s.fx = Fx::Gate;
                s.inspector = Inspector::Effect;
            });
            rt.frame(0.02);
            let default_release = Stage::new(Fx::Gate).values[4];
            let (x, y) = rt.find("paramone|Gate|4Track").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            // Move 0-parameter Suppression into Gate's old index 4 and Gate to index 10.
            // A stale stages[4].values[4] closure would panic here.
            rt.update(|s, _| {
                let stages = &mut s.session.inputs[0].stages;
                let gate_pos = stages.iter().position(|fx| fx.kind == Fx::Gate).unwrap();
                let gate = stages.remove(gate_pos);
                stages.insert(10, gate);
                let sup_pos = stages
                    .iter()
                    .position(|fx| fx.kind == Fx::Suppression)
                    .unwrap();
                let sup = stages.remove(sup_pos);
                stages.insert(4, sup);
            });
            rt.pointer_move(x + 90., y);
            rt.pointer_up(x + 90., y);
            rt.frame(0.02);
            rt.state.save = None;
            assert_eq!(rt.state.session.inputs[0].stages[4].kind, Fx::Suppression);
            assert!(rt.state.session.inputs[0].stages[4].values.is_empty());
            let gate = rt.state.session.inputs[0]
                .stages
                .iter()
                .find(|fx| fx.kind == Fx::Gate)
                .unwrap();
            assert_ne!(gate.values[4], default_release);

            // 4. Stage grip drag cancelled safely on source deletion (other input untouched, and last input empty).
            let (x, y) = rt.find("gripone|HighPass").unwrap();
            let (_, next_y) = rt.find("gripone|Echo").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x, next_y);
            rt.frame(0.02);
            assert!(rt.state.drag.is_some());
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.select(0);
                s.changed();
            });
            rt.frame(0.02);
            rt.state.save = None;
            rt.pointer_move(x, next_y + 49.);
            rt.pointer_up(x, next_y + 49.);
            rt.frame(0.02);
            assert!(rt.state.drag.is_none());
            assert!(rt.state.save.is_none());
            assert_eq!(
                rt.state.session.inputs[0]
                    .stages
                    .iter()
                    .map(|fx| fx.kind)
                    .collect::<Vec<_>>(),
                ORDER
            );

            // Last input removed mid-drag before frame commit.
            let (x, y) = rt.find("griptwo|HighPass").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(rt.state.drag.is_some());
            rt.update(|s, _| {
                s.session.inputs.clear();
                s.select(0);
            });
            rt.pointer_move(x, y + 49.);
            rt.pointer_up(x, y + 49.);
            rt.frame(0.02);
            assert!(rt.state.drag.is_none());
            assert!(rt.state.save.is_none());
        });
    }

    fn fader_runtime() -> (rune::Runtime<State>, mpsc::Receiver<Session>) {
        let mut s = State::test_state();
        s.tab = TUNE;
        s.inspector = Inspector::Input;
        s.session.inputs.push(channel("mic"));
        s.session.inputs[0].gain = -6.;
        let (tx, rx) = mpsc::channel();
        s.live_sink = Some(tx);
        (runtime(s), rx)
    }

    #[test]
    fn fader_drag_publishes_once_per_change_against_the_current_gain() {
        run_ui(|| {
            let (mut rt, rx) = fader_runtime();
            let (x, y) = rt.find("inputGainmicTrack").unwrap();
            // The midpoint is already -6 dB. A no-op must not cancel the drag.
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert!(rx.try_recv().is_err());

            rt.pointer_move(x + 11., y);
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[0].gain, -3.);
            assert!(rt.state.save.take().is_some());
            assert!(rx.try_recv().unwrap() == rt.state.session);
            rt.pointer_move(x + 12., y);
            rt.frame(0.02);
            assert!(rt.state.save.is_none());
            assert!(rx.try_recv().is_err());

            // Another editor changes the gain before the next event on the same tick.
            rt.update(|s, _| s.session.inputs[0].gain = -17.);
            rt.pointer_move(x + 10., y);
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[0].gain, -3.);
            assert!(rx.try_recv().unwrap() == rt.state.session);
            rt.pointer_move(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[0].gain, -6.);
            assert!(rx.try_recv().unwrap() == rt.state.session);
            assert!(rx.try_recv().is_err());
        });
    }

    #[test]
    fn fader_drafts_preserve_precision_and_only_close_on_the_matching_no_op() {
        run_ui(|| {
            let (mut rt, rx) = fader_runtime();
            rt.click("inputGainmic");
            rt.key(rune::Key::Text("25".into()).into());
            rt.click("applyNumber");
            assert!(rt.state.number.as_ref().unwrap().invalid);
            assert!(rt.accessibility_action("panmicTrack", Ak::SetValue, Some(NumericValue(0.2))));
            rt.frame(0.02);
            assert!(rt.state.number.as_ref().unwrap().invalid);
            assert!(rt.accessibility_action(
                "inputGainmicTrack",
                Ak::SetValue,
                Some(NumericValue(-6.1))
            ));
            rt.frame(0.02);
            assert!(rt.state.number.is_none());
            assert!(rt.state.save.is_none());
            assert!(rx.try_recv().is_err());

            rt.click("inputGainmic");
            rt.key(rune::Key::Text("−6.125".into()).into());
            rt.key(rune::Key::Enter.into());
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[0].gain, -6.125);
            assert!(rt.state.number.is_none());
            assert!(rt.state.save.take().is_some());
            assert!(rx.try_recv().unwrap() == rt.state.session);
            rt.click("inputGainmic");
            rt.click("applyNumber");
            assert!(rt.state.number.is_none());
            assert!(rt.state.save.is_none());
            assert!(rx.try_recv().is_err());
        });
    }

    #[test]
    fn fader_accessible_sets_and_steps_publish_only_distinct_pan_values() {
        run_ui(|| {
            let (mut rt, rx) = fader_runtime();
            for value in [37.1, 37.4] {
                assert!(rt.accessibility_action(
                    "panmicTrack",
                    Ak::SetValue,
                    Some(NumericValue(value))
                ));
            }
            rt.frame(0.02);
            assert_eq!(rt.state.session.inputs[0].pan, 0.37);
            for action in [Ak::Increment, Ak::Decrement] {
                assert!(rt.accessibility_action("panmicTrack", action, None));
                rt.frame(0.02);
            }
            let pans: Vec<_> = rx.try_iter().map(|mix| mix.inputs[0].pan).collect();
            assert_eq!(pans, [0.37, 0.38, 0.37]);
        });
    }

    #[test]
    fn fader_edits_validate_targets_before_accepting_equal_values() {
        use FaderEdit::{Accepted, MixerChanged, Rejected};

        let mut s = State::test_state();
        s.session.inputs.push(channel("mic"));
        s.session.add_bus(Device::virtual_mic());
        let id = s.session.outputs[0].device.id.clone();
        let send = send_gain("mic".into(), id.clone());
        let master = output_gain(id.clone());
        let duck = output_ducking(id);
        assert_eq!(send(&mut s, 0.), Accepted);
        assert_eq!(master(&mut s, 0.), Accepted);
        assert_eq!(duck(&mut s, 0.), Accepted);
        s.session.remove_bus(0);
        assert_eq!(send(&mut s, 0.), Rejected);
        assert_eq!(master(&mut s, 0.), Rejected);
        assert_eq!(duck(&mut s, 0.), Rejected);

        let delay = input_delay("mic".into());
        let threshold = stage_param("mic".into(), Fx::Gate, 0);
        s.inspector = Inspector::Input;
        assert_eq!(delay(&mut s, 0.), Accepted);
        s.inspector = Inspector::Effect;
        assert_eq!(delay(&mut s, 0.), Rejected);
        s.fx = Fx::Gate;
        let value = Stage::new(Fx::Gate).values[0];
        assert_eq!(threshold(&mut s, value), Accepted);
        s.fx = Fx::Plugin;
        assert_eq!(threshold(&mut s, value), Rejected);

        s.session.inputs[0].plugin = Some("a.vst3".into());
        s.meters.controls = vec![vec![(7, "Drive".into(), 0.5)].into()];
        let drive = plugin_control("mic".into(), s.session.inputs[0].plugin.clone(), 7);
        assert_eq!(drive(&mut s, 50.), MixerChanged);
        assert_eq!(drive(&mut s, 50.), Accepted);
        assert_eq!(drive(&mut s, 62.5), MixerChanged);
        assert_eq!(s.session.inputs[0].controls[&7], 0.625);
        s.session.inputs[0].plugin = Some("b.vst3".into());
        assert_eq!(drive(&mut s, 62.5), Rejected);
        s.session.inputs[0].plugin = Some("a.vst3".into());
        s.meters.controls.clear();
        assert_eq!(drive(&mut s, 62.5), Rejected);
    }

    #[cfg(windows)]
    #[test]
    fn routing_offers_explicit_repair_for_a_stranded_mic() {
        let mut s = volume_state();
        s.mic_error = crate::STALE_MIC.into();
        let mut rt = rune::Runtime::new(s, view, (1220., 810.), rune::Env::new(true, 1.));
        assert!(rt.state.attaching.is_none());
        rt.update(|s, _| s.engine = Some(crate::audio::test_engine_for(&s.session)));
        assert!(rt.find("repairMic").is_none());
        rt.update(|s, _| s.engine = None);
        rt.click("repairMic");
        assert!(rt.state.configuring_mic() && rt.state.attaching.is_some());
    }

    fn volume_state() -> State {
        let mut s = State::test_state();
        s.tab = 1;
        s.desk.test_virtual_mic = Some(route_status::VirtualMicProbe {
            supported: true,
            driver_installed: true,
            connected: false,
        });
        s.devices.outputs.push(Device {
            id: "speakers".into(),
            name: "Speakers".into(),
        });
        s.devices.volumes.insert(
            "speakers".into(),
            Volume {
                percent: 40.,
                mute: false,
            },
        );
        s
    }

    #[test]
    fn windows_volume_commands_preserve_verification_and_send_review() {
        run_ui(|| {
            let mut s = volume_state();
            s.session.inputs.push(channel("mic"));
            s.session.add_bus(s.devices.outputs[0].clone());
            s.session.inputs[0].sends[0] = true;
            let before = s.session.clone();
            let (tx, rx) = mpsc::channel();
            s.live_sink = Some(tx);
            s.engine = Some(crate::audio::test_engine_for(&s.session));
            s.meters = crate::audio::Meters::for_session(&s.session);
            s.meters.frames = 4 * crate::dsp::N as u64;
            s.meters.inputs[0].audible = true;
            s.meters.inputs[0].raw = 0.4;
            s.meters.inputs[0].peak = 0.3;
            s.meters.inputs[0].window = crate::audio::WindowPeaks {
                raw: 0.4,
                stereo: 0.3,
                mono: 0.3,
            };
            guide::open(&mut s);
            let mut rt = runtime(s);
            rt.click("guideStep4");
            rt.update(|s, _| {
                observe_guide(s);
                // Silence the meters so only a retained verification can show the banner.
                s.meters.inputs[0].raw = 0.;
                s.meters.inputs[0].peak = 0.;
                s.meters.inputs[0].window = Default::default();
            });
            rt.frame(0.02);
            assert!(rt.find("guideVerifiedBanner").is_some());
            rt.update(|s, _| s.tab = 0);
            rt.frame(0.02);
            rt.click("deskMatrix");
            rt.click("matrixSendmic|speakers");
            rt.click("matrixReview");
            assert!(rt.find("matrixReviewPanel").is_some());

            // Keep the review open while exercising the volume callbacks in Routing.
            rt.update(|s, _| s.tab = 1);
            rt.frame(0.02);
            for value in [40_f32, 73.125] {
                rt.click("volumespeakers");
                rt.key(rune::Key::Text(value.to_string()).into());
                rt.click("applyNumber");
                assert!(rt.state.number.is_none());
                let calls = rt.state.volume_calls.as_mut().unwrap();
                assert_eq!(calls.as_slice(), &[("speakers".into(), Some(value), None)]);
                calls.clear();
            }
            let (x, y) = rt.find("volumespeakersTrack").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            rt.pointer_move(x + 58., y);
            rt.pointer_up(x + 58., y);
            rt.frame(0.02);
            let calls = rt.state.volume_calls.as_ref().unwrap();
            assert_eq!(calls.first(), Some(&("speakers".into(), Some(50.), None)));
            assert_eq!(calls.last(), Some(&("speakers".into(), Some(75.), None)));
            assert_eq!(rt.state.devices.volumes["speakers"].percent, 75.);
            assert!(rt.state.error.is_empty());
            assert!(rt.state.session == before);
            assert!(rt.state.save.is_none());
            assert!(rx.try_recv().is_err());
            rt.update(|s, _| s.tab = 0);
            rt.frame(0.02);
            assert!(rt.find("matrixReviewPanel").is_some());
            rt.update(|s, _| s.tab = guide::TAB);
            rt.frame(0.02);
            assert!(rt.find("guideVerifiedBanner").is_some());
        });
    }

    #[test]
    fn windows_volume_drag_and_draft_cancel_on_device_disappearance() {
        run_ui(|| {
            let mut s = volume_state();
            let speakers = s.devices.outputs[0].clone();
            s.devices.outputs.push(Device {
                id: "headphones".into(),
                name: "Headphones".into(),
            });
            s.devices.volumes.insert(
                "headphones".into(),
                Volume {
                    percent: 65.,
                    mute: false,
                },
            );
            let mut rt = runtime(s);

            // 1. Device disappears mid-drag (after frame commit): headphones shifting to index 0 is untouched.
            let (x, y) = rt.find("volumespeakersTrack").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_move(x + 25., y);
            rt.frame(0.02);
            let calls = rt.state.volume_calls.as_ref().unwrap();
            assert!(!calls.is_empty());
            assert!(calls.iter().all(|(id, _, _)| id == "speakers"));
            rt.state.volume_calls.as_mut().unwrap().clear();
            assert!(rt.state.save.is_none());
            rt.update(|s, _| {
                s.devices.outputs.remove(0);
                s.devices.volumes.remove("speakers");
            });
            rt.frame(0.02);
            rt.pointer_move(x + 70., y);
            rt.pointer_up(x + 70., y);
            rt.frame(0.02);
            assert!(rt.state.volume_calls.as_ref().unwrap().is_empty());
            assert!(rt.state.error.is_empty());
            assert!(rt.state.save.is_none());
            assert_eq!(rt.state.devices.volumes["headphones"].percent, 65.);
            assert!(!rt.state.devices.volumes["headphones"].mute);

            // 2. Device disappears mid-drag BEFORE frame commit: stale closure does not index outputs[0] (headphones).
            rt.update(|s, _| {
                s.devices.outputs.insert(0, speakers.clone());
                s.devices.volumes.insert(
                    "speakers".into(),
                    Volume {
                        percent: 40.,
                        mute: false,
                    },
                );
            });
            rt.frame(0.02);
            let (x, y) = rt.find("volumespeakersTrack").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(!rt.state.volume_calls.as_ref().unwrap().is_empty());
            rt.state.volume_calls.as_mut().unwrap().clear();
            assert!(rt.state.save.is_none());
            rt.update(|s, _| {
                s.devices.outputs.remove(0);
                s.devices.volumes.remove("speakers");
            });
            rt.pointer_move(x + 60., y);
            rt.pointer_up(x + 60., y);
            rt.frame(0.02);
            assert!(rt.state.volume_calls.as_ref().unwrap().is_empty());
            assert!(rt.state.error.is_empty());
            assert!(rt.state.save.is_none());
            assert_eq!(rt.state.devices.volumes["headphones"].percent, 65.);

            // 3. Number edit draft key is scoped to endpoint ID and does not attach to headphones.
            rt.update(|s, _| {
                s.devices.outputs.insert(0, speakers.clone());
                s.devices.volumes.insert(
                    "speakers".into(),
                    Volume {
                        percent: 40.,
                        mute: false,
                    },
                );
            });
            rt.frame(0.02);
            let (x, y) = rt.find("volumespeakers").unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.02);
            assert!(rt.find("numberField").is_some());
            rt.key(rune::Key::Text("85".into()).into());
            rt.frame(0.02);
            rt.state.volume_calls.as_mut().unwrap().clear();
            rt.update(|s, _| {
                s.devices.outputs.remove(0);
                s.devices.volumes.remove("speakers");
            });
            rt.frame(0.02);
            assert!(rt.find("numberField").is_none());
            assert!(rt.state.volume_calls.as_ref().unwrap().is_empty());
            assert_eq!(rt.state.devices.volumes["headphones"].percent, 65.);

            // 4. Last output device disappears mid-drag before frame commit without panicking.
            let (x, y) = rt.find("volumeheadphonesTrack").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.02);
            assert!(!rt.state.volume_calls.as_ref().unwrap().is_empty());
            rt.state.volume_calls.as_mut().unwrap().clear();
            assert!(rt.state.save.is_none());
            rt.update(|s, _| {
                s.devices.outputs.clear();
                s.devices.volumes.clear();
            });
            rt.pointer_move(x + 50., y);
            rt.pointer_up(x + 50., y);
            rt.frame(0.02);
            assert!(rt.state.volume_calls.as_ref().unwrap().is_empty());
            assert!(rt.state.error.is_empty());
            assert!(rt.state.save.is_none());
        });
    }
}
