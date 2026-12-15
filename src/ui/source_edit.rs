//! Destructive removal confirmations and standby source replacement.
use super::*;
use crate::model::Bus;
use anyhow::{Context, Result, ensure};

const LIVE_LAST_ERROR: &str = "Stop the mix before removing its last input or output.";
const LIVE_REPLACE_ERROR: &str = "Stop the mix before replacing a source.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    Mic,
    App,
    Playback,
}

impl SourceKind {
    fn of(device: &Device) -> Self {
        if device.app().is_some() {
            Self::App
        } else if device.playback_id().is_some() {
            Self::Playback
        } else {
            Self::Mic
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RemoveConfirm {
    target_id: String,
    target_name: String,
}

#[derive(Clone, Debug, PartialEq)]
struct ReplaceDraft {
    target_id: String,
    candidate: Option<Device>,
    preview_sends: Vec<String>,
    restore_sends: bool,
    show_paused: bool,
}

#[derive(Default)]
pub(crate) struct SourceEdit {
    remove_input: Option<RemoveConfirm>,
    remove_output: Option<RemoveConfirm>,
    replace: Option<ReplaceDraft>,
}

impl SourceEdit {
    pub(crate) fn clear(&mut self) {
        self.remove_input = None;
        self.remove_output = None;
        self.replace = None;
    }

    pub(crate) fn clear_input(&mut self) {
        self.remove_input = None;
        self.replace = None;
    }
}

pub(crate) fn active_send_ids(outputs: &[Bus], ch: &Channel) -> Vec<String> {
    outputs
        .iter()
        .zip(&ch.sends)
        .filter(|(_, on)| **on)
        .map(|(bus, _)| bus.device.id.clone())
        .collect()
}

fn input_send_ids(s: &State, id: &str) -> Option<Vec<String>> {
    let index = input_index(s, id)?;
    Some(active_send_ids(
        &s.session.outputs,
        &s.session.inputs[index],
    ))
}

fn is_missing_source(s: &State, ch: &Channel) -> bool {
    let meter = s.meters.inputs.get(s.selected);
    if meter.is_some_and(|m| m.offline || m.backup) {
        return true;
    }
    match SourceKind::of(&ch.source) {
        SourceKind::Mic => !s.devices.inputs.iter().any(|d| d.id == ch.source.id),
        SourceKind::App => !s
            .devices
            .apps
            .iter()
            .chain(&s.devices.paused_apps)
            .any(|d| d.id == ch.source.id),
        SourceKind::Playback => false,
    }
}

pub(super) fn is_standby(s: &State) -> bool {
    s.engine.is_none()
        && s.retiring
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
}

impl State {
    pub(crate) fn selected_in(&self, inputs: &[Channel]) -> Option<usize> {
        let id = &self.session.inputs.get(self.selected)?.source.id;
        inputs.iter().position(|ch| ch.source.id == *id)
    }

    // `selected` is the surviving source's new position. A fallback at the
    // very same row still represents a new source and must lose the old edits.
    pub(crate) fn inputs_changed(&mut self, selected: Option<usize>, fallback: usize) {
        let exists = |id: &str| self.session.inputs.iter().any(|ch| ch.source.id == id);
        self.source_edit
            .remove_input
            .take_if(|confirm| !exists(&confirm.target_id));
        self.source_edit
            .replace
            .take_if(|draft| !exists(&draft.target_id));

        // Card and routing edits can belong to a different input than the inspector.
        let number = self.number.take().filter(|draft| {
            let key = &draft.key;
            if let Some(id) = key
                .strip_prefix("inputGain")
                .or_else(|| key.strip_prefix("deskGain"))
            {
                return exists(id);
            }
            if let Some(route) = key
                .strip_prefix("sendGain")
                .or_else(|| key.strip_prefix("deskLevel"))
            {
                return self.session.outputs.iter().any(|bus| {
                    route
                        .strip_suffix(&bus.device.id)
                        .and_then(|s| s.strip_suffix('|'))
                        .is_some_and(exists)
                });
            }
            selected.is_some()
                || ["busGain", "deskMaster", "deskDuck", "volume"]
                    .iter()
                    .any(|prefix| key.starts_with(prefix))
        });
        if let Some(index) = selected {
            self.selected = index;
        } else {
            self.inspector = Inspector::Effect;
            self.preset_name = rune::TextEdit::new(String::new());
            self.reset_selection(fallback.min(self.session.inputs.len().saturating_sub(1)));
        }
        // changed() revalidates the audition and publishes once, after selection settles.
        self.changed();
        self.number = number;
    }
}

fn confirm_remove_input(s: &mut State, id: &str) {
    let Some(confirm) = s
        .source_edit
        .remove_input
        .take_if(|confirm| confirm.target_id == id)
    else {
        return;
    };
    let Some(index) = input_index(s, id) else {
        s.error = format!("{} is no longer in the mix.", confirm.target_name);
        return;
    };
    if s.engine.is_some() && s.session.inputs.len() <= 1 {
        s.error = LIVE_LAST_ERROR.into();
        return;
    }
    let selected_id = s
        .session
        .inputs
        .get(s.selected)
        .map(|ch| ch.source.id.clone());
    s.session.inputs.remove(index);
    let selected = selected_id.as_deref().and_then(|id| input_index(s, id));
    s.error.clear();
    s.inputs_changed(selected, index);
}

fn confirm_remove_output(s: &mut State, id: &str) {
    let Some(confirm) = s.source_edit.remove_output.take_if(|c| c.target_id == id) else {
        return;
    };
    let Some(index) = s
        .session
        .outputs
        .iter()
        .position(|bus| bus.device.id == confirm.target_id)
    else {
        s.error = format!("{} is no longer in the mix.", confirm.target_name);
        return;
    };
    if s.engine.is_some() && s.session.outputs.len() <= 1 {
        s.error = LIVE_LAST_ERROR.into();
        return;
    }
    s.session.remove_bus(index);
    s.error.clear();
    s.changed();
}

fn request_remove_input(s: &mut State, id: &str) -> bool {
    let Some(index) = input_index(s, id) else {
        s.error = "That input is no longer in the mix.".into();
        return false;
    };
    if s.engine.is_some() && s.session.inputs.len() <= 1 {
        s.error = LIVE_LAST_ERROR.into();
        return false;
    }
    s.error.clear();
    if s.tab == 0 {
        s.source_edit.remove_output = None;
    }
    s.source_edit.remove_input = Some(RemoveConfirm {
        target_id: id.into(),
        target_name: s.session.inputs[index].source.name.clone(),
    });
    true
}

pub(super) fn input_remove_button(ch: &Channel, caption: &str, key: impl Into<String>) -> El {
    let id = ch.source.id.clone();
    let key: String = key.into();
    button(caption, false, |_| {})
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            if request_remove_input(s, &id) {
                tx.focus("cancelRemoveInput", true);
            }
        })
        .label(format!("Remove {}", ch.source.name))
        .key(key)
}

pub(super) fn input_removal(s: &State, ch: &Channel) -> El {
    let mut block = col().key("inputRemovalIdle").gap(8.);
    if s.engine.is_some() && s.session.inputs.len() <= 1 {
        block = block.child(
            fine("Stop the mix before removing the last input.")
                .key("inputRemovalLiveHint")
                .wrap(),
        );
    }
    block.child(input_remove_button(ch, "Remove input", "removeInput"))
}

fn input_removal_impact(s: &State, ch: &Channel) -> String {
    let active_fx = ch.stages.iter().filter(|st| st.on).count();
    let routed: Vec<&str> = s
        .session
        .outputs
        .iter()
        .zip(&ch.sends)
        .filter(|(_, on)| **on)
        .map(|(bus, _)| bus.device.name.as_str())
        .collect();
    if routed.is_empty() {
        format!(
            "Removes this channel, its signal chain ({active_fx} active), and saved settings. No active sends."
        )
    } else {
        format!(
            "Removes this channel, its signal chain ({active_fx} active), settings, and sends to {}.",
            routed.join(", ")
        )
    }
}

pub(super) fn input_removal_confirm(s: &State) -> Option<El> {
    let confirm = s.source_edit.remove_input.as_ref()?;
    let id = &confirm.target_id;
    let ch = input_index(s, id).map(|index| &s.session.inputs[index]);
    let name = ch.map_or(&confirm.target_name, |ch| &ch.source.name);
    let mut card = col()
        .key(format!("inputRemovalConfirm{id}"))
        .padding(12.)
        .gap(8.)
        .radius(9.)
        .fill(c(BG))
        .border(1., c(0x75404b))
        .child(body(format!("Remove {name}?")).wrap().max_lines(3));
    card = card.child(
        fine(ch.map_or_else(
            || "This input is no longer in the mix.".into(),
            |ch| input_removal_impact(s, ch),
        ))
        .wrap()
        .max_lines(4),
    );
    if ch.is_some_and(|ch| ch.solo) && s.session.inputs.len() > 1 {
        card = card.child(
            label(
                "Solo is active on this input. Removing it changes which other inputs are audible.",
                12.,
                500.,
                0xf0c574,
            )
            .key("inputRemovalSoloHint")
            .wrap(),
        );
    }
    if s.engine.is_some() && s.session.inputs.len() <= 1 && ch.is_some() {
        card = card.child(
            label(LIVE_LAST_ERROR, 12., 550., RED)
                .key("inputRemovalLiveError")
                .wrap(),
        );
    }
    let cancel_id = id.clone();
    let confirm_id = id.clone();
    Some(
        card.child(
            bar()
                .key("inputRemovalActions")
                .gap(8.)
                .child(
                    button("Cancel", false, move |s| {
                        if s.source_edit
                            .remove_input
                            .take_if(|confirm| confirm.target_id == cancel_id)
                            .is_some()
                        {
                            s.error.clear();
                        }
                    })
                    .key("cancelRemoveInput"),
                )
                .child(
                    button("Remove", true, move |s| {
                        confirm_remove_input(s, &confirm_id)
                    })
                    .label(format!("Confirm remove {name}"))
                    .key("confirmRemoveInput"),
                ),
        ),
    )
}

pub(super) fn output_remove_button(s: &State, bus: &Bus) -> El {
    let confirming = s
        .source_edit
        .remove_output
        .as_ref()
        .is_some_and(|confirm| confirm.target_id == bus.device.id);
    if confirming {
        return mono("CONFIRM?", RED).key(format!("removingOutput{}", bus.device.id));
    }
    let id = bus.device.id.clone();
    let name = bus.device.name.clone();
    let confirm_key = format!("confirmRemoveOutput{}", bus.device.id);
    button("Remove", false, |_| {})
        .on_press(move |s: &mut State, tx: &mut rune::Tx| {
            if s.engine.is_some() && s.session.outputs.len() <= 1 {
                s.source_edit.remove_output = None;
                s.error = LIVE_LAST_ERROR.into();
                return;
            }
            s.error.clear();
            if s.tab == 0 {
                s.source_edit.remove_input = None;
            }
            s.source_edit.remove_output = Some(RemoveConfirm {
                target_id: id.clone(),
                target_name: name.clone(),
            });
            tx.focus(format!("cancelRemoveOutput{id}"), true);
            tx.scroll_into_view(confirm_key.clone());
        })
        .label(format!("Remove {}", bus.device.name))
        .key(format!("removeOutput{}", bus.device.id))
}

pub(super) fn output_removal_confirm(s: &State, i: usize, bus: &Bus) -> Option<El> {
    let confirming = s
        .source_edit
        .remove_output
        .as_ref()
        .is_some_and(|confirm| confirm.target_id == bus.device.id);
    if !confirming {
        return None;
    }
    let confirm_id = bus.device.id.clone();
    let mut senders = col()
        .key(format!("outputRemovalSenders{}", bus.device.id))
        .gap(4.)
        .scroll(ScrollSpec::default());
    let mut count = 0;
    for ch in &s.session.inputs {
        if ch.sends.get(i).copied().unwrap_or(false) {
            count += 1;
            senders = senders.child(
                fine(format!("{count}. {}", ch.source.name))
                    .key(format!("outputRemovalSender{}", ch.source.id))
                    .wrap(),
            );
        }
    }
    let mut impact = match count {
        0 => "No inputs are routed here. Saved send levels will be removed.".into(),
        1 => "This active send and its saved level will be removed.".into(),
        _ => format!("{count} active sends and their saved levels will be removed."),
    };
    if count > 3 {
        impact.push_str(" Scroll to review all senders.");
    }
    let mut card = col()
        .key(format!("outputRemovalConfirm{}", bus.device.id))
        .padding(12.)
        .gap(8.)
        .radius(9.)
        .fill(c(BG))
        .border(1., c(0x75404b))
        .child(
            body(format!("Remove {}?", bus.device.name))
                .wrap()
                .max_lines(3),
        )
        .child(fine(impact).wrap());
    if count > 0 {
        card = card.child(senders.h(19. * count.min(3) as f32));
    }
    if bus.device.is_mixer() && s.session.broadcast_mix {
        card = card.child(
            label(
                "Also clears saved NVIDIA Broadcast mix routing.",
                12.,
                500.,
                0xf0c574,
            )
            .key("outputRemovalBroadcastHint")
            .wrap(),
        );
    }
    if s.engine.is_some() && s.session.outputs.len() <= 1 {
        card = card.child(
            label(LIVE_LAST_ERROR, 12., 550., RED)
                .key("outputRemovalLiveError")
                .wrap(),
        );
    }
    Some(
        card.child(
            bar()
                .key(format!("outputRemovalActions{}", bus.device.id))
                .gap(8.)
                .child(
                    button("Cancel", false, |s| {
                        s.source_edit.remove_output = None;
                        s.error.clear();
                    })
                    .key(format!("cancelRemoveOutput{}", bus.device.id)),
                )
                .child(
                    button("Remove", true, move |s| {
                        confirm_remove_output(s, &confirm_id)
                    })
                    .label(format!("Confirm remove {}", bus.device.name))
                    .key(format!("confirmRemoveOutput{}", bus.device.id)),
                ),
        ),
    )
}

pub(super) fn review_mic(s: &mut State, target: &str, candidate: &str) {
    if !is_standby(s) {
        s.error = LIVE_REPLACE_ERROR.into();
        return;
    }
    let Some((i, ch)) = s
        .session
        .inputs
        .iter()
        .enumerate()
        .find(|(_, ch)| ch.source.id == target)
    else {
        return;
    };
    let Some(device) = s.mic_replacement(ch).filter(|d| d.id == candidate) else {
        s.error = "Microphones changed. Refresh and try again.".into();
        return;
    };
    let draft = ReplaceDraft {
        target_id: target.into(),
        candidate: Some(device.clone()),
        preview_sends: active_send_ids(&s.session.outputs, ch),
        restore_sends: false,
        show_paused: false,
    };
    s.desk.close_picker();
    s.set_tab(TUNE);
    s.select(i);
    s.set_inspector(Inspector::Input);
    s.source_edit.replace = Some(draft);
    s.error.clear();
}

pub(crate) fn replace_input(
    s: &mut State,
    target_id: String,
    replacement: &str,
    restore_sends: bool,
    expected_sends: Option<Vec<String>>,
) -> Result<()> {
    let preview_sends = if restore_sends {
        expected_sends.context(
            "Restoring sends requires expected_sends. Review this input's sends in get_status first.",
        )?
    } else {
        // MCP can turn sends off in one request without a prior desktop review.
        input_send_ids(s, &target_id).context("That input is no longer in the mix.")?
    };
    let candidate = s
        .devices
        .inputs
        .iter()
        .chain(&s.devices.apps)
        .chain(&s.devices.paused_apps)
        .find(|d| d.id == replacement)
        .context("Unknown replacement. Run list_devices.")?;
    let draft = ReplaceDraft {
        target_id,
        candidate: Some(candidate.clone()),
        preview_sends,
        restore_sends,
        show_paused: false,
    };
    validate_and_apply_replace(s, &draft)
}

fn validate_and_apply_replace(s: &mut State, draft: &ReplaceDraft) -> Result<()> {
    ensure!(s.engine.is_none() && !s.stopping(), "{LIVE_REPLACE_ERROR}");
    let proposed = draft
        .candidate
        .as_ref()
        .context("Choose a replacement source first.")?;
    let mut next = s.session.clone();
    let index = next
        .inputs
        .iter()
        .position(|ch| ch.source.id == draft.target_id)
        .context("That input is no longer in the mix.")?;
    let old_kind = SourceKind::of(&next.inputs[index].source);
    let new_kind = SourceKind::of(proposed);
    ensure!(
        matches!(old_kind, SourceKind::Mic | SourceKind::App),
        "Only microphones and applications can be replaced here."
    );
    ensure!(
        old_kind == new_kind,
        "Replacement source must be the same type as the current source."
    );
    ensure!(
        proposed.id != draft.target_id,
        "Choose a different source to replace this channel."
    );
    ensure!(
        !next
            .inputs
            .iter()
            .enumerate()
            .any(|(i, ch)| i != index && ch.source.id == proposed.id),
        "That source is already in the mix."
    );
    let fresh_device = match new_kind {
        SourceKind::Mic => {
            ensure!(
                !proposed.cable(),
                "Virtual cable inputs cannot be selected."
            );
            s.devices
                .inputs
                .iter()
                .find(|d| d.id == proposed.id && !d.cable())
                .cloned()
                .context("Selected microphone is no longer available. Refresh and try again.")?
        }
        SourceKind::App => s
            .devices
            .apps
            .iter()
            .chain(&s.devices.paused_apps)
            .find(|d| d.id == proposed.id)
            .cloned()
            .context("App selection expired. Refresh and choose the restarted app again.")?,
        SourceKind::Playback => {
            anyhow::bail!("Only microphones and applications can be replaced here.")
        }
    };

    // Always validate through Devices::new_channel (enforces app presence + live PID/start time).
    let validated = s.devices.new_channel(fresh_device, next.outputs.len())?;

    let ch = &mut next.inputs[index];
    // Output IDs are unique. Require the entire reviewed set in either order,
    // even when confirming that all of those sends should be turned off.
    let current = active_send_ids(&next.outputs, ch);
    ensure!(
        current.len() == draft.preview_sends.len()
            && current.iter().all(|id| draft.preview_sends.contains(id)),
        "Send destinations changed. Review the active sends again before replacing."
    );
    if !draft.restore_sends {
        ch.sends = validated.sends;
    }

    ch.source = validated.source;
    if ch.fallback.as_ref().is_some_and(|fb| fb.id == ch.source.id) {
        ch.fallback = None;
    }
    ch.send_gain.resize(next.outputs.len(), 0.);

    ensure!(
        !next.playback_cycle(),
        "That replacement would create a playback feedback loop."
    );
    ensure!(
        !s.feedback(&next),
        "That replacement would route NVIDIA Broadcast back into itself. Leave sends off or select a physical mic in Broadcast first."
    );

    let selected = s.selected_in(&next.inputs);
    s.session = next;
    s.start_when_ready = false;
    s.meters = crate::audio::Meters::default();
    s.error.clear();
    s.inputs_changed(selected, index);
    Ok(())
}

fn confirm_replace_source(s: &mut State) {
    let Some(mut draft) = s.source_edit.replace.take() else {
        return;
    };
    let reviewing_input = s.inspector == Inspector::Input;
    if let Err(error) = validate_and_apply_replace(s, &draft) {
        s.error = format!("{error:#}");
        if let Some(preview_sends) = input_send_ids(s, &draft.target_id) {
            draft.restore_sends = false;
            draft.preview_sends = preview_sends;
            s.source_edit.replace = Some(draft);
        }
    } else if reviewing_input {
        // Keep the desktop reviewer's input settings open on the replacement.
        s.inspector = Inspector::Input;
    }
}

pub(super) fn replace_section(s: &State, ch: &Channel) -> Option<El> {
    let kind = SourceKind::of(&ch.source);
    if !matches!(kind, SourceKind::Mic | SourceKind::App) {
        return None;
    }
    let draft = s
        .source_edit
        .replace
        .as_ref()
        .filter(|d| d.target_id == ch.source.id);

    let Some(draft) = draft else {
        let missing = is_missing_source(s, ch);
        let standby = is_standby(s);
        let note = if missing && kind == SourceKind::Mic {
            label(
                "Microphone unavailable. Replace the source to keep this channel's tuning.",
                12.,
                500.,
                0xf0c574,
            )
            .wrap()
        } else if missing && kind == SourceKind::App {
            label(
                "App closed or restarted. Replace it with the new app instance to keep this channel's tuning.",
                12.,
                500.,
                0xf0c574,
            )
            .wrap()
        } else {
            fine(match kind {
                SourceKind::Mic => {
                    "Swap to another microphone while keeping this channel's tuning and mix settings."
                }
                SourceKind::App => {
                    "Swap to another app instance while keeping this channel's tuning and mix settings."
                }
                SourceKind::Playback => "",
            })
            .wrap()
        };
        let target_id = ch.source.id.clone();
        let mut section = col()
            .key("replaceSectionIdle")
            .gap(8.)
            .child(cap("REPLACE SOURCE"))
            .child(note);
        if !standby {
            section = section.child(
                fine("Stop the mix before replacing this source.")
                    .key("replaceLiveHint")
                    .wrap(),
            );
        }
        section = section.child(
            button("Replace source", missing && standby, move |s| {
                if s.engine.is_some() || s.stopping() {
                    s.source_edit.replace = None;
                    s.error = LIVE_REPLACE_ERROR.into();
                    return;
                }
                s.error.clear();
                s.source_edit.replace = Some(ReplaceDraft {
                    target_id: target_id.clone(),
                    candidate: None,
                    preview_sends: Vec::new(),
                    restore_sends: false,
                    show_paused: false,
                });
            })
            .key("replaceSource"),
        );
        return Some(section);
    };

    if let Some(proposed) = &draft.candidate {
        let active_destinations: Vec<(&str, &str, f32)> = s
            .session
            .outputs
            .iter()
            .enumerate()
            .filter(|(j, bus)| {
                ch.sends.get(*j).copied().unwrap_or(false)
                    && draft.preview_sends.contains(&bus.device.id)
            })
            .map(|(j, bus)| {
                (
                    bus.device.id.as_str(),
                    bus.device.name.as_str(),
                    ch.send_gain.get(j).copied().unwrap_or(0.),
                )
            })
            .collect();
        let mut card = col()
            .key("replaceSectionReview")
            .padding(12.)
            .gap(8.)
            .radius(9.)
            .fill(c(BG))
            .border(1., c(LINE))
            .child(cap("REVIEW SOURCE REPLACEMENT"))
            .child(fine("Current source"))
            .child(body(&ch.source.name).wrap())
            .child(fine("Proposed source"))
            .child(
                label(&proposed.name, 14., 650., GREEN)
                    .key("replaceProposedSource")
                    .wrap(),
            )
            .child(
                fine(
                    "Preserves signal chain, presets A/B, gain, balance, delay, mono, push key, mute, solo, and send levels.",
                )
                .wrap(),
            );
        if kind == SourceKind::Mic && proposed.name == ch.source.name {
            card = card
                .child(fine(format!("Current ID: {}", ch.source.id)).wrap())
                .child(fine(format!("Proposed ID: {}", proposed.id)).wrap())
                .child(fine("Verify the proposed microphone before restoring sends.").wrap());
        }
        if ch.fallback.as_ref().is_some_and(|fb| fb.id == proposed.id) {
            card = card.child(
                label(
                    "Backup mic matches the proposed source and will be cleared.",
                    12.,
                    500.,
                    0xf0c574,
                )
                .key("replaceFallbackNotice")
                .wrap(),
            );
        }
        if ch.mute || ch.solo {
            let safety = match (ch.mute, ch.solo) {
                (true, true) => "Mute and Solo remain enabled after replacement.",
                (true, false) => "Mute remains enabled after replacement.",
                (false, true) => "Solo remains enabled after replacement.",
                (false, false) => "",
            };
            card = card.child(fine(safety).key("replaceSafetyNotice").wrap());
        }
        card = card.child(line()).child(cap("SEND DESTINATIONS"));
        if active_destinations.is_empty() {
            card = card.child(
                fine("No active sends. All sends will remain off.")
                    .key("replaceSendSummary")
                    .wrap(),
            );
        } else {
            for (dest_id, dest_name, gain_db) in &active_destinations {
                card = card.child(
                    bar()
                        .key(format!("replaceDest-{dest_id}"))
                        .child(body(*dest_name).grow(1.).wrap())
                        .child(mono(format!("{gain_db:+.1} dB"), MUTED)),
                );
            }
            card = card
                .child(
                    bar()
                        .key("replaceRestoreRow")
                        .child(body("Restore active sends").grow(1.).wrap())
                        .child(mono(
                            if draft.restore_sends { "ON" } else { "OFF" },
                            if draft.restore_sends { 0xf0c574 } else { MUTED },
                        ))
                        .child(
                            toggle("Restore active sends", draft.restore_sends, |s| {
                                if let Some(active) = &mut s.source_edit.replace {
                                    active.restore_sends ^= true;
                                }
                            })
                            .key("replaceRestoreSends"),
                        ),
                )
                .child(if draft.restore_sends {
                    label(
                        "Will restore the listed sends. The mix stays in standby.",
                        12.,
                        500.,
                        0xf0c574,
                    )
                    .key("replaceSendSummary")
                    .wrap()
                } else {
                    fine(
                        "Safe default: all sends will start OFF after replacement. Send levels stay saved.",
                    )
                    .key("replaceSendSummary")
                    .wrap()
                });
        }
        if !is_standby(s) {
            card = card.child(
                label(LIVE_REPLACE_ERROR, 12., 550., RED)
                    .key("replaceLiveError")
                    .wrap(),
            );
        }
        card = card.child(
            bar()
                .key("replaceReviewActions")
                .gap(6.)
                .child(
                    button("Back", false, |s| {
                        if let Some(active) = &mut s.source_edit.replace {
                            active.candidate = None;
                            active.restore_sends = false;
                            active.preview_sends.clear();
                        }
                        s.error.clear();
                    })
                    .label("Choose another source")
                    .key("changeReplaceCandidate"),
                )
                .child(
                    button("Cancel", false, |s| {
                        s.source_edit.replace = None;
                        s.error.clear();
                    })
                    .label("Cancel source replacement")
                    .key("cancelReplaceSource"),
                )
                .child(
                    button("Replace", true, confirm_replace_source)
                        .label("Confirm source replacement")
                        .key("confirmReplaceSource"),
                ),
        );
        return Some(card);
    }

    let mut actions = bar()
        .gap(6.)
        .child(button("Refresh", false, State::refresh_devices).key("replaceRefresh"));
    if kind == SourceKind::App && !s.devices.paused_apps.is_empty() {
        let show = draft.show_paused;
        actions = actions.child(
            button(
                if show { "Hide paused" } else { "Show paused" },
                show,
                |s| {
                    if let Some(active) = &mut s.source_edit.replace {
                        active.show_paused = !active.show_paused;
                    }
                },
            )
            .key("replacePaused"),
        );
    }
    actions = actions.child(space()).child(
        button("Cancel", false, |s| {
            s.source_edit.replace = None;
            s.error.clear();
        })
        .key("cancelReplaceSource"),
    );

    let mut card = col()
        .key("replaceSectionPick")
        .padding(12.)
        .gap(8.)
        .radius(9.)
        .fill(c(BG))
        .border(1., c(LINE))
        .child(cap("REPLACE SOURCE"))
        .child(
            fine(match kind {
                SourceKind::Mic => {
                    "Choose a replacement microphone. Nothing changes until you review and confirm."
                }
                SourceKind::App => {
                    "Choose the restarted app instance. Nothing changes until you review and confirm."
                }
                SourceKind::Playback => "",
            })
            .wrap(),
        )
        .child(actions);

    let mut listed = 0usize;
    let candidates: Vec<(Device, bool)> = match kind {
        SourceKind::Mic => s
            .devices
            .inputs
            .iter()
            .filter(|d| !d.cable())
            .map(|d| (d.clone(), false))
            .collect(),
        SourceKind::App => s
            .devices
            .apps
            .iter()
            .map(|d| (d.clone(), false))
            .chain(
                if draft.show_paused {
                    s.devices.paused_apps.as_slice()
                } else {
                    &[]
                }
                .iter()
                .map(|d| (d.clone(), true)),
            )
            .collect(),
        SourceKind::Playback => Vec::new(),
    };
    for (dev, paused) in candidates {
        listed += 1;
        let is_current = dev.id == ch.source.id;
        let is_duplicate = s
            .session
            .inputs
            .iter()
            .enumerate()
            .any(|(i, other)| i != s.selected && other.source.id == dev.id);
        let mut info = col().grow(1.).gap(2.).child(body(&dev.name).wrap());
        if let Some(pid) = dev.app() {
            let status = if paused { "PAUSED  ·  " } else { "" };
            info = info.child(mono(format!("{status}PID {pid}"), MUTED));
        }
        let badge = if is_current {
            label("Current", 12., 600., MUTED)
        } else if is_duplicate {
            label("In mix", 12., 600., 0xf0c574)
        } else {
            label("Select", 12., 600., GREEN)
        };
        let pick_id = dev.id.clone();
        card = card.child(
            bar()
                .key(format!("replacePick-{pick_id}"))
                .px(10.)
                .py(8.)
                .radius(7.)
                .fill(c(RAISED))
                .hover(c(LINE))
                .role("button")
                .focusable(true)
                .label(&dev.name)
                .child(info)
                .child(badge)
                .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                    if is_current {
                        s.error = "Choose a different source to replace this channel.".into();
                        return;
                    }
                    if is_duplicate {
                        s.error = "That source is already in the mix.".into();
                        return;
                    }
                    let Some(active) = s.source_edit.replace.as_ref() else {
                        return;
                    };
                    let preview_sends = input_send_ids(s, &active.target_id).unwrap_or_default();
                    if let Some(active) = &mut s.source_edit.replace {
                        active.candidate = Some(dev.clone());
                        active.preview_sends = preview_sends;
                        active.restore_sends = false;
                    }
                    s.error.clear();
                    tx.scroll_into_view("confirmReplaceSource");
                }),
        );
    }
    if listed == 0 {
        card = card.child(
            fine(match kind {
                SourceKind::Mic => "No microphones found. Connect a mic and click Refresh.",
                SourceKind::App => {
                    "No matching apps found. Start playback or show paused apps, then Refresh."
                }
                SourceKind::Playback => "",
            })
            .wrap(),
        );
    }
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::test_engine as dummy_engine;
    use std::{path::PathBuf, thread};

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        rt.frame(0.5);
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        rt.state.save = None;
    }

    fn run_ui_test(f: impl FnOnce() + Send + 'static) {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(f)
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn incomplete_mix_is_blocked_before_engine_start_with_routing_guidance() {
        let mut s = State::test_state();
        s.tab = 0;
        s.toggle();
        assert!(s.engine.is_none());
        assert_eq!(s.tab, 1);
        assert!(s.error.contains("input") && s.error.contains("output"));
        assert!(s.error.contains("Routing"));

        s.tab = 0;
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.toggle();
        assert!(s.engine.is_none());
        assert_eq!(s.tab, 1);
        assert!(s.error.contains("input") && s.error.contains("Routing"));

        s.tab = 0;
        s.session.outputs.clear();
        s.session.inputs.push(Channel::new(
            Device {
                id: "mic-a".into(),
                name: "Mic A".into(),
            },
            0,
        ));
        s.toggle();
        assert!(s.engine.is_none());
        assert_eq!(s.tab, 1);
        assert!(s.error.contains("output") && s.error.contains("Routing"));

        s.tab = 0;
        s.session.add_bus(Device {
            id: "phones".into(),
            name: "Headphones".into(),
        });
        s.session.inputs[0]
            .stages
            .iter_mut()
            .find(|st| st.kind == Fx::Echo)
            .unwrap()
            .on = true;
        s.toggle();
        assert!(s.engine.is_none());
        assert_eq!(s.tab, 1);
        assert!(s.error.contains("echo reference") && s.error.contains("Routing"));
    }

    #[test]
    fn tune_cards_cancel_and_persist_offline_input_removal() {
        run_ui_test(|| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("session.json");
            let mut s = State::test_state();
            s.session_store = crate::session_store::SessionStore::open(path.clone()).0;
            s.session.add_bus(Device::virtual_mic());
            s.session.inputs = [
                ("desk", "Desk Mic"),
                ("headset", "Headset"),
                ("g321", "G321"),
                ("c1u", "C-1U"),
            ]
            .map(|(id, name)| {
                Channel::new(
                    Device {
                        id: id.into(),
                        name: name.into(),
                    },
                    1,
                )
            })
            .into();
            s.devices.inputs = s.session.inputs[2..]
                .iter()
                .map(|ch| ch.source.clone())
                .collect();
            s.session.inputs[0].sends[0] = true;
            s.session_store.save(&s.session).unwrap();
            s.engine = Some(dummy_engine());
            s.meters = crate::audio::Meters::for_session(&s.session);
            s.meters.inputs[0].offline = true;
            s.meters.inputs[1].offline = true;
            s.tab = TUNE;
            s.selected = 2;
            s.inspector = Inspector::Input;
            let draft = ReplaceDraft {
                target_id: "g321".into(),
                candidate: None,
                preview_sends: Vec::new(),
                restore_sends: false,
                show_paused: false,
            };
            let output_confirm = RemoveConfirm {
                target_id: "voxarc:mic".into(),
                target_name: "Faderbird Mic".into(),
            };
            s.source_edit.replace = Some(draft.clone());
            s.source_edit.remove_output = Some(output_confirm.clone());
            let mut rt = rune::Runtime::new(
                s,
                super::super::view,
                (1070., 650.),
                rune::Env::new(true, 1.),
            );

            rt.click("inputRemoveheadset");
            assert!(rt.find_by_role("button", "Confirm remove Headset").is_ok());
            rt.click("cancelRemoveInput");
            assert_eq!(rt.state.session.inputs.len(), 4);
            assert!(rt.state.save.is_none());
            assert!(rt.find("confirmRemoveInput").is_none());

            rt.update(|_, tx| tx.scroll_into_view("inputRemovec1u"));
            rt.click("inputRemovec1u");
            assert!(rt.find_by_role("button", "Confirm remove C-1U").is_ok());
            rt.click("cancelRemoveInput");

            rt.update(|_, tx| tx.scroll_into_view("inputRemovedesk"));
            rt.click("inputGainheadset");
            rt.click("inputRemovedesk");
            assert!(rt.find_by_role("button", "Confirm remove Desk Mic").is_ok());
            rt.click("confirmRemoveInput");
            assert_eq!(rt.state.session.inputs[rt.state.selected].source.id, "g321");
            assert!(rt.state.inspector == Inspector::Input);
            assert_eq!(rt.state.source_edit.replace.as_ref(), Some(&draft));
            assert_eq!(rt.state.number.as_ref().unwrap().key, "inputGainheadset");
            assert_eq!(
                rt.state.source_edit.remove_output.as_ref(),
                Some(&output_confirm)
            );
            assert!(rt.find("inputRemovedesk").is_none());

            let flush = |s: &mut State, _: &mut rune::Tx| {
                assert!(s.save.is_some());
                s.session_store.flush_now(&mut s.save, &s.session).unwrap();
            };
            let reload = || {
                let mut devices = crate::audio::Devices::default();
                devices.inputs.push(Device {
                    id: "desk".into(),
                    name: "Desk Mic".into(),
                });
                State::init_from(path.clone(), devices, Default::default(), String::new())
            };
            rt.update(flush);
            let saved = reload();
            let ids: Vec<_> = saved
                .session
                .inputs
                .iter()
                .map(|ch| ch.source.id.as_str())
                .collect();
            assert_eq!(ids, ["headset", "g321", "c1u"]);

            rt.update(|s, _| s.engine = None);
            for id in ["headset", "g321", "c1u"] {
                rt.click(&format!("inputRemove{id}"));
                rt.click("confirmRemoveInput");
                assert!(rt.state.number.is_none());
            }
            assert!(rt.state.session.inputs.is_empty());
            assert_eq!(rt.state.selected, 0);
            assert!(rt.find("inputRemovec1u").is_none());
            rt.update(flush);
            assert!(reload().session.inputs.is_empty());
        });
    }

    #[test]
    fn input_and_output_removals_confirm_cancel_and_revalidate_live_guards() {
        run_ui_test(|| {
            let mut s = State::test_state();
            s.session.add_bus(Device::virtual_mic());
            s.session.add_bus(Device {
                id: "phones".into(),
                name: "Headphones".into(),
            });
            s.session.broadcast_mix = true;
            let mut mic_a = Channel::new(
                Device {
                    id: "mic-a".into(),
                    name: "Microphone (Mic A)".into(),
                },
                2,
            );
            mic_a.sends = vec![true, true];
            mic_a.solo = true;
            let mic_b = Channel::new(
                Device {
                    id: "mic-b".into(),
                    name: "Microphone (Mic B)".into(),
                },
                2,
            );
            s.session.inputs = vec![mic_a, mic_b];
            s.tab = TUNE;
            s.selected = 0;
            s.inspector = Inspector::Input;

            let mut rt = rune::Runtime::new(
                s,
                super::super::view,
                (1220., 1100.),
                rune::Env {
                    system_dark: true,
                    scale: 1.,
                },
            );
            rt.frame(0.);

            // A stale confirm must not remove either input after switching targets.
            tap(&mut rt, "inputRemovemic-b");
            tap(&mut rt, "inputRemovemic-a");
            rt.update(|s, _| confirm_remove_input(s, "mic-b"));
            assert_eq!(rt.state.session.inputs.len(), 2);
            tap(&mut rt, "cancelRemoveInput");

            // Input removal requires confirmation and supports cancel.
            tap(&mut rt, "removeInput");
            assert_eq!(rt.state.session.inputs.len(), 2);
            assert!(rt.find("confirmRemoveInput").is_some());
            tap(&mut rt, "cancelRemoveInput");
            assert_eq!(rt.state.session.inputs.len(), 2);
            assert!(rt.find("confirmRemoveInput").is_none());

            // Revalidate on confirm: if MCP removes the other input and starts the mix,
            // confirming removal of the last remaining input must be blocked.
            tap(&mut rt, "removeInput");
            rt.update(|s, _| {
                s.session.inputs.remove(1);
                s.engine = Some(dummy_engine());
            });
            rt.frame(0.02);
            tap(&mut rt, "confirmRemoveInput");
            assert_eq!(rt.state.session.inputs.len(), 1);
            assert_eq!(rt.state.session.inputs[0].source.id, "mic-a");
            assert_eq!(rt.state.error, LIVE_LAST_ERROR);

            // Live last-input guard blocks opening confirmation immediately too.
            tap(&mut rt, "removeInput");
            assert!(rt.find("confirmRemoveInput").is_none());
            assert_eq!(rt.state.error, LIVE_LAST_ERROR);

            // Revalidate stale target identity: if MCP removes mic-a before confirm,
            // confirming must NOT remove mic-b.
            rt.update(|s, _| {
                s.engine = None;
                s.error.clear();
                s.session.inputs.push(Channel::new(
                    Device {
                        id: "mic-b".into(),
                        name: "Microphone (Mic B)".into(),
                    },
                    2,
                ));
            });
            rt.frame(0.02);
            tap(&mut rt, "removeInput");
            rt.update(|s, _| {
                s.session.inputs.remove(0);
                s.selected = 0;
            });
            // Confirming directly via state revalidation must detect missing mic-a.
            rt.update(|s, _| confirm_remove_input(s, "mic-a"));
            assert_eq!(rt.state.session.inputs.len(), 1);
            assert_eq!(rt.state.session.inputs[0].source.id, "mic-b");
            assert!(rt.state.error.contains("no longer in the mix"));

            // In standby, removing the last input succeeds after confirmation.
            rt.frame(0.02);
            tap(&mut rt, "removeInput");
            tap(&mut rt, "confirmRemoveInput");
            assert!(rt.state.session.inputs.is_empty());
            assert!(rt.state.inspector == Inspector::Effect);

            // Output removal in Routing: confirm, cancel, live last-output revalidation, stale target.
            rt.update(|s, _| {
                s.session.inputs.push(Channel::new(
                    Device {
                        id: "mic-a".into(),
                        name: "Microphone (Mic A)".into(),
                    },
                    2,
                ));
                s.tab = 1;
            });
            rt.frame(0.02);

            tap(&mut rt, "removeOutputphones");
            assert_eq!(rt.state.session.outputs.len(), 2);
            assert!(rt.find("confirmRemoveOutputphones").is_some());
            tap(&mut rt, "cancelRemoveOutputphones");
            assert_eq!(rt.state.session.outputs.len(), 2);
            assert!(rt.find("confirmRemoveOutputphones").is_none());

            // Live last-output revalidation on confirm.
            tap(&mut rt, "removeOutputphones");
            rt.update(|s, _| {
                s.session.remove_bus(0);
                s.engine = Some(dummy_engine());
            });
            rt.frame(0.02);
            tap(&mut rt, "confirmRemoveOutputphones");
            assert_eq!(rt.state.session.outputs.len(), 1);
            assert_eq!(rt.state.session.outputs[0].device.id, "phones");
            assert_eq!(rt.state.error, LIVE_LAST_ERROR);

            // Live last-output guard blocks opening confirmation immediately.
            tap(&mut rt, "removeOutputphones");
            assert!(rt.find("confirmRemoveOutputphones").is_none());
            assert_eq!(rt.state.error, LIVE_LAST_ERROR);

            // Stale output target revalidation must not remove the remaining output.
            rt.update(|s, _| {
                s.engine = None;
                s.error.clear();
                s.session.add_bus(Device::virtual_mic());
                s.session.broadcast_mix = true;
            });
            rt.frame(0.02);
            tap(&mut rt, "removeOutputphones");
            rt.update(|s, _| s.session.remove_bus(0));
            rt.update(|s, _| confirm_remove_output(s, "phones"));
            assert_eq!(rt.state.session.outputs.len(), 1);
            assert!(rt.state.session.outputs[0].device.is_mixer());
            assert!(rt.state.error.contains("no longer in the mix"));

            // Standby last output removal succeeds after confirmation and clears broadcast_mix.
            rt.frame(0.02);
            tap(&mut rt, "removeOutputvoxarc:mic");
            tap(&mut rt, "confirmRemoveOutputvoxarc:mic");
            assert!(rt.state.session.outputs.is_empty());
            assert!(!rt.state.session.broadcast_mix);
        });
    }

    #[test]
    fn source_identity_edit_keeps_drafts_only_for_surviving_inputs() {
        let device = |id: &str| Device {
            id: id.into(),
            name: id.into(),
        };
        let mut s = State::test_state();
        s.session.add_bus(device("phones"));
        for id in ["first", "selected", "last"] {
            s.session.inputs.push(Channel::new(device(id), 1));
        }
        s.devices.inputs = vec![device("new"), device("spare")];
        s.tab = TUNE;
        s.selected = 1;
        s.inspector = Inspector::Input;
        let review = ReplaceDraft {
            target_id: "selected".into(),
            candidate: Some(device("spare")),
            preview_sends: vec!["phones".into()],
            restore_sends: true,
            show_paused: false,
        };
        s.source_edit.replace = Some(review.clone());
        let confirm = |id: &str| RemoveConfirm {
            target_id: id.into(),
            target_name: id.into(),
        };
        s.source_edit.remove_input = Some(confirm("first"));
        s.source_edit.remove_output = Some(confirm("phones"));
        let edit = |key: &str| NumberEdit {
            key: key.into(),
            field: rune::TextEdit::new("-3.5"),
            invalid: false,
        };
        s.number = Some(edit("panselected"));
        replace_input(&mut s, "first".into(), "new", false, None).unwrap();
        assert_eq!(s.selected, 1);
        assert!(s.inspector == Inspector::Input);
        assert_eq!(s.source_edit.replace.as_ref(), Some(&review));
        assert!(s.source_edit.remove_input.is_none());
        assert_eq!(s.number.as_ref().unwrap().field.text, "-3.5");

        // A card can be edited independently of the selected input.
        s.number = Some(edit("inputGainnew"));
        assert!(request_remove_input(&mut s, "new"));
        confirm_remove_input(&mut s, "new");
        assert!(s.number.is_none());
        assert_eq!(s.selected, 0);
        assert_eq!(s.source_edit.replace.as_ref(), Some(&review));

        s.number = Some(edit("deskLevellast|phones"));
        s.source_edit.remove_input = Some(confirm("last"));
        replace_input(&mut s, "selected".into(), "new", false, None).unwrap();
        assert!(s.source_edit.replace.is_none());
        assert_eq!(s.source_edit.remove_input, Some(confirm("last")));
        assert_eq!(s.source_edit.remove_output, Some(confirm("phones")));
        assert_eq!(s.number.as_ref().unwrap().key, "deskLevellast|phones");
        confirm_remove_input(&mut s, "last");
        assert!(s.number.is_none());
    }

    #[test]
    fn source_identity_review_refreshes_changed_sends_before_replacement() {
        run_ui_test(|| {
            let mut s = State::test_state();
            let device = |id: &str| Device {
                id: id.into(),
                name: id.into(),
            };
            s.session.add_bus(device("phones"));
            s.session.add_bus(device("monitor"));
            s.session.inputs.push(Channel::new(device("old"), 2));
            s.session.inputs[0].sends.fill(false);
            s.devices.inputs.push(device("new"));
            s.tab = TUNE;
            s.inspector = Inspector::Input;
            let (tx, updates) = std::sync::mpsc::channel();
            s.live_sink = Some(tx);
            let mut rt = rune::Runtime::new(
                s,
                super::super::view,
                (1220., 1100.),
                rune::Env::new(true, 1.),
            );
            rt.click("replaceSource");
            rt.click("replacePick-new");

            // Each change invalidates the preceding review, including an empty set
            // and a swap that leaves the number of destinations unchanged.
            for (sends, restore) in [
                ([true, false], false),
                ([false, true], false),
                ([false, false], false),
                ([true, false], false),
                ([true, true], true),
            ] {
                if restore {
                    rt.click("replaceRestoreSends");
                    assert!(rt.state.source_edit.replace.as_ref().unwrap().restore_sends);
                }
                rt.update(|s, _| s.session.inputs[0].sends = sends.into());
                let before = rt.state.session.clone();
                rt.click("confirmReplaceSource");
                assert!(rt.state.error.contains("Send destinations changed"));
                assert!(rt.state.session == before && rt.state.save.is_none());
                assert!(updates.try_recv().is_err());
                let draft = rt.state.source_edit.replace.as_ref().unwrap();
                assert_eq!(draft.candidate.as_ref().unwrap().id, "new");
                assert!(!draft.restore_sends);
                assert_eq!(
                    draft.preview_sends,
                    active_send_ids(&before.outputs, &before.inputs[0])
                );
                assert_eq!(rt.find("replaceDest-phones").is_some(), sends[0]);
                assert_eq!(rt.find("replaceDest-monitor").is_some(), sends[1]);
            }

            // Only order changed, so confirming the refreshed review is sufficient.
            rt.update(|s, _| s.session.outputs.swap(0, 1));
            rt.click("confirmReplaceSource");
            assert!(rt.state.source_edit.replace.is_none());
            assert!(rt.state.error.is_empty() && rt.state.save.is_some());
            assert_eq!(rt.state.session.inputs[0].source.id, "new");
            assert_eq!(rt.state.session.inputs[0].sends, [false, false]);
            assert!(updates.try_recv().unwrap() == rt.state.session);
            assert!(updates.try_recv().is_err());
        });
    }

    #[test]
    fn replace_missing_mic_preserves_settings_requires_consent_and_enforces_guards() {
        run_ui_test(|| {
            let mut s = State::test_state();
            s.session.add_bus(Device::virtual_mic());
            s.session.add_bus(Device {
                id: "phones".into(),
                name: "Headphones".into(),
            });

            let mic_new = Device {
                id: "mic-new".into(),
                name: "Microphone (USB Pro)".into(),
            };
            let mic_other = Device {
                id: "mic-other".into(),
                name: "Microphone (Desk Cam)".into(),
            };
            let mic_third = Device {
                id: "mic-third".into(),
                name: "Microphone (XLR)".into(),
            };
            let mic_backup = Device {
                id: "mic-backup".into(),
                name: "Microphone (Backup)".into(),
            };
            let mic_nv = Device {
                id: "mic-nv".into(),
                name: "Microphone (NVIDIA Broadcast)".into(),
            };
            let app_dev = Device {
                id: "pid:4242:999".into(),
                name: "Music.exe · 4242".into(),
            };
            s.devices.inputs = vec![
                mic_new.clone(),
                mic_other.clone(),
                mic_third.clone(),
                mic_backup.clone(),
                mic_nv.clone(),
            ];
            s.devices.apps = vec![app_dev.clone()];

            let mut old = Channel::new(
                Device {
                    id: "mic-missing".into(),
                    name: "Microphone (Unplugged)".into(),
                },
                2,
            );
            old.gain = -6.5;
            old.pan = 0.25;
            old.delay = 42.;
            old.mono = false;
            old.mute = true;
            old.solo = true;
            old.key = 0x77;
            old.talk = false;
            old.fallback = Some(mic_new.clone());
            old.sends = vec![true, true];
            old.send_gain = vec![-4., -9.5];
            old.plugin = Some(PathBuf::from("C:/VST3/Test.vst3"));
            old.controls.insert(7, 0.42);
            let gate_pos = old
                .stages
                .iter()
                .position(|st| st.kind == Fx::Gate)
                .unwrap();
            let gate = old.stages.remove(gate_pos);
            old.stages.insert(0, gate);
            old.stages[0].values[0] = -32.;
            old.alternate = Some(old.stages.clone().into());
            let expected_stages = old.stages.clone();
            let expected_alt = old.alternate.clone();

            s.session.inputs = vec![old, Channel::new(mic_other.clone(), 2)];
            s.tab = TUNE;
            s.selected = 0;
            s.inspector = Inspector::Input;
            s.engine = Some(dummy_engine());

            let mut rt = rune::Runtime::new(
                s,
                super::super::view,
                (1070., 650.),
                rune::Env {
                    system_dark: true,
                    scale: 1.,
                },
            );
            rt.frame(0.);

            // Standby-only guard while live.
            tap(&mut rt, "replaceSource");
            assert_eq!(rt.state.error, LIVE_REPLACE_ERROR);
            assert!(rt.find("cancelReplaceSource").is_none());

            // Enter standby and open Replace source.
            rt.update(|s, _| {
                s.engine = None;
                s.error.clear();
            });
            rt.frame(0.02);
            tap(&mut rt, "replaceSource");

            // Never auto-matches a candidate.
            assert!(rt.find("confirmReplaceSource").is_none());
            // Same type only: app candidate must not appear for a mic channel.
            assert!(rt.find(&format!("replacePick-{}", app_dev.id)).is_none());

            // Duplicate rejection when picking a mic already in the mix.
            tap(&mut rt, "replacePick-mic-other");
            assert!(rt.state.error.contains("already in the mix"));
            assert!(rt.find("confirmReplaceSource").is_none());

            // Pick replacement mic -> preview shows proposed source, fallback notice, safe default off.
            tap(&mut rt, "replacePick-mic-new");
            assert!(rt.find("replaceProposedSource").is_some());
            assert!(rt.find("replaceFallbackNotice").is_some());
            assert!(rt.find("replaceRestoreSends").is_some());
            assert!(!rt.state.source_edit.replace.as_ref().unwrap().restore_sends);

            // Cancel leaves original channel completely unchanged.
            tap(&mut rt, "cancelReplaceSource");
            assert_eq!(rt.state.session.inputs[0].source.id, "mic-missing");
            assert_eq!(rt.state.session.inputs[0].sends, vec![true, true]);
            assert_eq!(rt.state.session.inputs[0].fallback, Some(mic_new.clone()));

            // Commit with safe default OFF (do not toggle replaceRestoreSends).
            tap(&mut rt, "replaceSource");
            tap(&mut rt, "replacePick-mic-new");
            rt.state.start_when_ready = true;
            tap(&mut rt, "confirmReplaceSource");
            assert!(!rt.state.start_when_ready);
            assert!(rt.state.engine.is_none());
            assert!(rt.state.error.is_empty());
            let ch = &rt.state.session.inputs[0];
            assert_eq!(ch.source, mic_new);
            assert_eq!(ch.sends, vec![false, false]);
            assert_eq!(ch.send_gain, vec![-4., -9.5]);
            assert_eq!(ch.gain, -6.5);
            assert_eq!(ch.pan, 0.25);
            assert_eq!(ch.delay, 42.);
            assert!(!ch.mono);
            assert!(ch.mute);
            assert!(ch.solo);
            assert_eq!(ch.key, 0x77);
            assert!(!ch.talk);
            assert!(ch.stages == expected_stages);
            assert!(ch.alternate == expected_alt);
            assert_eq!(ch.plugin, Some(PathBuf::from("C:/VST3/Test.vst3")));
            assert_eq!(ch.controls.get(&7), Some(&0.42));
            // Fallback matched the new source so fallback integrity cleared it.
            assert_eq!(ch.fallback, None);

            // Now test explicit consent restoring sends + preserving distinct fallback.
            rt.update(|s, _| {
                s.session.inputs[0].sends = vec![true, false];
                s.session.inputs[0].fallback = Some(mic_backup.clone());
            });
            rt.frame(0.02);
            tap(&mut rt, "replaceSource");
            tap(&mut rt, "replacePick-mic-third");
            tap(&mut rt, "replaceRestoreSends");
            tap(&mut rt, "confirmReplaceSource");
            assert!(rt.state.engine.is_none());
            assert!(rt.state.error.is_empty());
            assert_eq!(rt.state.session.inputs[0].source, mic_third);
            assert_eq!(rt.state.session.inputs[0].sends, vec![true, false]);
            assert_eq!(rt.state.session.inputs[0].send_gain, vec![-4., -9.5]);
            assert_eq!(rt.state.session.inputs[0].fallback, Some(mic_backup));

            // Feedback guard blocks replacing with NVIDIA Broadcast while restoring send to Faderbird Mic.
            tap(&mut rt, "replaceSource");
            tap(&mut rt, "replacePick-mic-nv");
            tap(&mut rt, "replaceRestoreSends");
            tap(&mut rt, "confirmReplaceSource");
            assert_eq!(rt.state.session.inputs[0].source, mic_third);
            assert!(rt.state.error.contains("NVIDIA Broadcast"));
            // Failed feedback guard resets restore_sends back to safe default OFF.
            assert!(!rt.state.source_edit.replace.as_ref().unwrap().restore_sends);

            // Confirming again with sends OFF succeeds safely without feedback.
            tap(&mut rt, "confirmReplaceSource");
            assert!(rt.state.error.is_empty());
            assert_eq!(rt.state.session.inputs[0].source, mic_nv);
            assert_eq!(rt.state.session.inputs[0].sends, vec![false, false]);
            assert!(rt.state.engine.is_none());
        });
    }

    #[test]
    fn replace_restarted_app_rejects_stale_pid_cross_type_and_races() {
        run_ui_test(|| {
            let mut s = State::test_state();
            s.session.add_bus(Device::virtual_mic());
            s.session.add_bus(Device {
                id: "phones".into(),
                name: "Headphones".into(),
            });

            let mic = Device {
                id: "mic-1".into(),
                name: "Microphone (Main)".into(),
            };
            let dead_app = Device {
                id: "pid:999999:11111".into(),
                name: "Player.exe · 999999".into(),
            };
            let stale_app = Device {
                id: "pid:999999:22222".into(),
                name: "Player.exe · 999999".into(),
            };
            s.devices.inputs = vec![mic.clone()];
            s.devices.apps = vec![stale_app.clone()];

            let mut app_ch = Channel::new(dead_app.clone(), 2);
            app_ch.gain = -3.5;
            app_ch.pan = -0.2;
            app_ch.delay = 15.;
            app_ch.sends = vec![true, false];
            app_ch.send_gain = vec![-7., -12.];

            let mut mic_ch = Channel::new(mic.clone(), 2);
            mic_ch.solo = true;

            s.session.inputs = vec![app_ch, mic_ch];
            s.tab = TUNE;
            s.selected = 0;
            s.inspector = Inspector::Input;

            let mut rt = rune::Runtime::new(
                s,
                super::super::view,
                (1070., 650.),
                rune::Env {
                    system_dark: true,
                    scale: 1.,
                },
            );
            rt.frame(0.);

            // Open Replace source for restarted app.
            tap(&mut rt, "replaceSource");
            // Same type only: microphone must not appear as an app replacement candidate.
            assert!(rt.find("replacePick-mic-1").is_none());

            // Stale PID candidate is rejected via Devices::new_channel.
            tap(&mut rt, &format!("replacePick-{}", stale_app.id));
            tap(&mut rt, "confirmReplaceSource");
            assert_eq!(rt.state.session.inputs[0].source, dead_app);
            assert!(!rt.state.error.is_empty());
            // Other channel's solo safety is untouched.
            assert!(rt.state.session.inputs[1].solo);

            // Cross-type programmatic attempt is rejected too.
            let cross_err = validate_and_apply_replace(
                &mut rt.state,
                &ReplaceDraft {
                    target_id: dead_app.id.clone(),
                    candidate: Some(mic.clone()),
                    preview_sends: vec!["voxarc:mic".into()],
                    restore_sends: false,
                    show_paused: false,
                },
            );
            assert!(cross_err.is_err());

            #[cfg(all(windows, not(feature = "portable")))]
            {
                let live_id = crate::audio::test_player_id();
                let live_app = Device {
                    id: live_id.clone(),
                    name: format!("Player.exe · {}", std::process::id()),
                };
                rt.update(|s, _| {
                    s.source_edit.clear();
                    s.error.clear();
                    s.devices.apps.clear();
                    s.devices.paused_apps = vec![live_app.clone()];
                });
                rt.frame(0.02);

                tap(&mut rt, "replaceSource");
                assert!(rt.find(&format!("replacePick-{live_id}")).is_none());
                tap(&mut rt, "replacePaused");
                tap(&mut rt, &format!("replacePick-{live_id}"));

                // Race 1: mix started before confirm -> blocked by standby-only guard.
                rt.update(|s, _| s.engine = Some(dummy_engine()));
                rt.frame(0.02);
                tap(&mut rt, "confirmReplaceSource");
                assert_eq!(rt.state.session.inputs[0].source, dead_app);
                assert_eq!(rt.state.error, LIVE_REPLACE_ERROR);

                // Race 2: duplicate added via MCP before confirm -> rejected.
                rt.update(|s, _| {
                    s.engine = None;
                    s.error.clear();
                    s.session.inputs.push(Channel::new(live_app.clone(), 2));
                });
                rt.frame(0.02);
                tap(&mut rt, "confirmReplaceSource");
                assert_eq!(rt.state.session.inputs[0].source, dead_app);
                assert!(rt.state.error.contains("already in the mix"));

                // Race 3: unconsented extra send enabled before confirm -> rejected when restoring sends.
                rt.update(|s, _| {
                    s.session.inputs.pop();
                    s.error.clear();
                    s.session.inputs[0].sends = vec![true, true];
                });
                rt.frame(0.02);
                tap(&mut rt, "replaceRestoreSends");
                tap(&mut rt, "confirmReplaceSource");
                assert_eq!(rt.state.session.inputs[0].source, dead_app);
                assert!(rt.state.error.contains("Send destinations changed"));

                // Clean commit with explicit consent restores consented sends and preserves settings.
                rt.update(|s, _| {
                    s.session.inputs[0].sends = vec![true, false];
                    s.source_edit.clear();
                    s.error.clear();
                });
                rt.frame(0.02);
                tap(&mut rt, "replaceSource");
                tap(&mut rt, "replacePaused");
                tap(&mut rt, &format!("replacePick-{live_id}"));
                tap(&mut rt, "replaceRestoreSends");
                tap(&mut rt, "confirmReplaceSource");
                assert!(rt.state.error.is_empty());
                assert!(rt.state.engine.is_none());
                let ch = &rt.state.session.inputs[0];
                assert_eq!(ch.source, live_app);
                assert_eq!(ch.gain, -3.5);
                assert_eq!(ch.pan, -0.2);
                assert_eq!(ch.delay, 15.);
                assert_eq!(ch.sends, vec![true, false]);
                assert_eq!(ch.send_gain, vec![-7., -12.]);
                assert!(rt.state.session.inputs[1].solo);
            }
        });
    }
}
