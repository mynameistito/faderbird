use super::*;

fn save(s: &mut State, replace: bool) {
    let Some(ch) = s.session.inputs.get(s.selected) else {
        return;
    };
    s.remove_preset = None;
    match s.presets.save(ch, &s.preset_name.text, replace) {
        Ok(()) => {
            s.preset_name = rune::TextEdit::new(String::new());
            s.error.clear();
        }
        Err(e) => s.error = format!("{e:#}"),
    }
}

fn apply(s: &mut State, name: Option<&str>) {
    let Some(ch) = s.session.inputs.get_mut(s.selected) else {
        return;
    };
    match s.presets.apply(ch, name) {
        Ok(()) => {
            s.remove_preset = None;
            s.history.fill(Default::default());
            s.error.clear();
            s.changed();
        }
        Err(e) => s.error = format!("{e:#}"),
    }
}

pub(super) fn view(s: &State, ch: &Channel) -> El {
    let current = s.presets.current(ch).unwrap_or("Custom tuning");
    let mut panel = panel()
        .w(362.)
        .child(
            bar()
                .child(title("Voice presets"))
                .child(space())
                .child(button("Done", false, |s| s.inspector = Inspector::Effect)),
        )
        .child(
            bar()
                .child(mono(format!("CH {:02}", s.selected + 1), RED))
                .child(
                    body(
                        ch.source
                            .name
                            .trim_start_matches("Microphone (")
                            .trim_end_matches(')'),
                    )
                    .grow(1.)
                    .wrap(),
                ),
        )
        .child(fine("Gain, routing, echo cancellation and VST3 stay with this input.").wrap());
    if let Some(previous) = s.presets.alternate(ch) {
        panel = panel.child(
            col()
                .padding(12.)
                .gap(6.)
                .fill(c(BG))
                .radius(9.)
                .child(
                    bar()
                        .child(mono("NOW", GREEN))
                        .child(body(current).grow(1.).wrap()),
                )
                .child(
                    bar()
                        .child(fine(previous).grow(1.).wrap())
                        .child(button("Swap A/B", false, |s| apply(s, None)).key("swapPreset")),
                ),
        );
    }
    let field = rune::text_input(&s.preset_name, rune::tok::type_::BODY)
        .key("presetName")
        .label("Preset name")
        .single_line()
        .placeholder("Name this sound", c(MUTED))
        .grow(1.)
        .h(34.)
        .padding(8.)
        .radius(7.)
        .fill(c(BG))
        .border(1., c(LINE))
        .color(c(WHITE))
        .on_edit(|s: &mut State| &mut s.preset_name)
        .on_submit(|s: &mut State, _| save(s, false));
    let replace = s
        .presets
        .find(&s.preset_name.text)
        .is_some_and(|p| !p.built_in());
    panel = panel.child(
        bar().child(field).child(
            button(if replace { "Replace" } else { "Save" }, false, move |s| {
                save(s, replace)
            })
            .key("savePreset"),
        ),
    );
    let mut list = scroll("presets");
    if let Some(err) = &s.presets.problem {
        list = list.child(label(err, 13., 500., RED).wrap());
    }
    let mut group = None;
    for (i, preset) in s.presets.iter().enumerate() {
        if group != Some(preset.built_in()) {
            group = Some(preset.built_in());
            list = list.child(cap(if preset.built_in() {
                "BUILT-IN"
            } else {
                "SAVED"
            }));
        }
        let name = preset.name.clone();
        let active = preset.matches(ch);
        let mut entry = col()
            .radius(9.)
            .padding(12.)
            .gap(6.)
            .fill(c(if active { WINE } else { RAISED }))
            .border(1., c(if active { 0x854152 } else { LINE }));
        let mut actions = bar().gap(6.).child(body(&name).grow(1.).wrap());
        if active {
            actions = actions.child(mono("ACTIVE", GREEN));
        } else {
            let target = name.clone();
            actions = actions.child(
                button("Apply", false, move |s| apply(s, Some(&target)))
                    .label(format!("Apply {name}"))
                    .key(format!("applyPreset{i}")),
            );
        }
        if !preset.built_in() {
            if s.remove_preset.as_ref() == Some(&name) {
                let target = name.clone();
                actions = bar()
                    .gap(6.)
                    .child(fine(format!("Delete {name}?")).grow(1.).wrap())
                    .child(button("Cancel", false, |s| s.remove_preset = None))
                    .child(
                        button("Delete", true, move |s| {
                            s.remove_preset = None;
                            if let Err(e) = s.presets.remove(&target) {
                                s.error = format!("{e:#}")
                            }
                        })
                        .key("confirmDeletePreset"),
                    );
            } else {
                let target = name.clone();
                actions = actions.child(
                    button("×", false, move |s| s.remove_preset = Some(target.clone()))
                        .label(format!("Delete {name}"))
                        .key(format!("deletePreset{i}")),
                );
            }
        }
        let note = if preset.built_in() {
            preset.description.to_owned()
        } else {
            format!("{} active effects", preset.effects().count())
        };
        entry = entry.child(actions).child(fine(note).wrap());
        list = list.child(entry);
    }
    panel.child(list)
}
