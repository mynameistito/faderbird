//! Dedicated view for saving, reviewing, recalling and deleting full mix profiles.
use super::*;
use crate::profiles::{self, Profile};

#[derive(Default)]
pub(crate) struct Profiles {
    name: rune::TextEdit,
    selected: Option<String>,
    review_revision: u64,
    confirm_overwrite: Option<String>,
    confirm_delete: Option<String>,
    notice: String,
}

impl Profiles {
    pub(crate) fn clear_confirmations(&mut self) {
        self.confirm_overwrite = None;
        self.confirm_delete = None;
        self.notice.clear();
    }

    fn review(&mut self, name: Option<String>) {
        self.selected = name;
        self.review_revision = self.review_revision.wrapping_add(1);
    }

    pub(crate) fn profile_changed(&mut self, name: &str, replacement: Option<&str>) {
        if self.selected.as_deref() == Some(name) {
            self.review(replacement.map(str::to_owned));
            self.notice.clear();
        }
        if self.confirm_overwrite.as_deref() == Some(name) {
            self.confirm_overwrite = None;
        }
        if self.confirm_delete.as_deref() == Some(name) {
            self.confirm_delete = None;
        }
    }

    pub(crate) fn reset_after_recall(&mut self) {
        self.selected = None;
        self.clear_confirmations();
    }

    fn close_review(&mut self) {
        self.selected = None;
        self.confirm_overwrite = None;
        self.confirm_delete = None;
    }
}

fn commit_save(s: &mut State, name: &str, replace: bool) {
    match s.save_profile(name, replace) {
        Ok(summary) => {
            let mut msg = if summary.replaced {
                format!("Updated \"{}\".", summary.name)
            } else {
                format!("Saved \"{}\".", summary.name)
            };
            if summary.excluded_apps > 0 {
                let noun = if summary.excluded_apps == 1 {
                    "app channel"
                } else {
                    "app channels"
                };
                msg.push_str(&format!(
                    " Excluded {} session-only {noun}.",
                    summary.excluded_apps
                ));
            }
            if summary.bypassed_plugins > 0 {
                msg.push_str(" VST3 inserts saved bypassed.");
            }
            s.profiles_ui.review(Some(summary.name));
            s.profiles_ui.name = rune::TextEdit::new(String::new());
            s.profiles_ui.confirm_overwrite = None;
            s.profiles_ui.confirm_delete = None;
            s.profiles_ui.notice = msg;
            s.error.clear();
        }
        Err(e) => {
            s.profiles_ui.confirm_overwrite = None;
            s.error = format!("{e:#}");
        }
    }
}

fn request_save(s: &mut State) {
    s.profiles_ui.confirm_delete = None;
    s.profiles_ui.notice.clear();
    let raw = s.profiles_ui.name.text.trim().to_owned();
    if let Err(e) = profiles::validate_name(&raw) {
        s.profiles_ui.confirm_overwrite = None;
        s.error = format!("{e:#}");
        return;
    }
    if s.profiles.problem.is_some() {
        s.profiles_ui.confirm_overwrite = None;
        s.error =
            "Repair or remove profiles.json and reopen Faderbird before saving profiles.".into();
        return;
    }
    if let Some(existing) = s.profiles.find(&raw) {
        s.profiles_ui.confirm_overwrite = Some(existing.name.clone());
        s.error.clear();
        return;
    }
    commit_save(s, &raw, false);
}

fn format_db(db: f32) -> String {
    if db == 0. {
        "0 dB".into()
    } else if db.fract() == 0. {
        format!("{db:+.0} dB")
    } else {
        format!("{db:+.1} dB")
    }
}

fn sidebar(s: &State, selected_name: Option<&str>) -> El {
    let app_channels = s
        .session
        .inputs
        .iter()
        .filter(|ch| ch.source.app().is_some())
        .count();

    let field = single_line_input(&s.profiles_ui.name, rune::tok::type_::BODY, 8.)
        .key("profileName")
        .label("Profile name")
        .placeholder("Name this mix", c(MUTED))
        .grow(1.)
        .h(34.)
        .radius(7.)
        .fill(c(BG))
        .border(1., c(LINE))
        .color(c(WHITE))
        .on_edit(|s: &mut State| {
            s.profiles_ui.confirm_overwrite = None;
            s.profiles_ui.notice.clear();
            &mut s.profiles_ui.name
        })
        .on_submit(|s: &mut State, _| request_save(s));

    let mut side = panel()
        .w(384.)
        .child(
            bar()
                .child(
                    button("‹  Mixer", false, |s| {
                        s.profiles_ui.clear_confirmations();
                        s.error.clear();
                        s.tab = 0;
                    })
                    .label("Back to Mixer")
                    .key("profilesBack"),
                )
                .child(title("Mix profiles"))
                .child(space())
                .child(mono(s.profiles.len().to_string(), MUTED)),
        )
        .child(cap("SAVE CURRENT MIX"))
        .child(
            bar()
                .child(field)
                .child(button("Save", false, request_save).key("saveProfile")),
        );

    if let Some(existing) = &s.profiles_ui.confirm_overwrite {
        let target = existing.clone();
        side = side.child(
            col()
                .padding(10.)
                .gap(8.)
                .radius(8.)
                .fill(c(WINE))
                .border(1., c(0x854152))
                .child(body(format!("Overwrite \"{target}\" with the current mix?")).wrap())
                .child(
                    bar()
                        .gap(6.)
                        .child(space())
                        .child(
                            button("Cancel", false, |s| s.profiles_ui.confirm_overwrite = None)
                                .key("cancelOverwriteProfile"),
                        )
                        .child(
                            button("Overwrite", true, move |s| {
                                if s.profiles_ui.confirm_overwrite.as_ref() == Some(&target) {
                                    commit_save(s, &target, true);
                                }
                            })
                            .key("confirmOverwriteProfile"),
                        ),
                ),
        );
    }

    if app_channels > 0 {
        let noun = if app_channels == 1 {
            "app channel is"
        } else {
            "app channels are"
        };
        side = side.child(
            label(
                format!("{app_channels} session-only {noun} excluded when saving."),
                12.,
                550.,
                0xf0c574,
            )
            .wrap(),
        );
    }

    side = side.child(
        fine("Saves chains, gains, sends, output levels, modes and media ducking, fallbacks and hotkeys. Excludes app audio, A/B swaps, active VST3 state and Broadcast.")
            .wrap(),
    );

    if !s.profiles_ui.notice.is_empty() {
        side = side.child(label(&s.profiles_ui.notice, 12., 550., GREEN).wrap());
    }

    let mut list = scroll("profilesList").gap(8.);
    if let Some(err) = &s.profiles.problem {
        list = list.child(
            col()
                .padding(12.)
                .gap(6.)
                .radius(9.)
                .fill(c(WINE))
                .border(1., c(0x854152))
                .child(label(err, 13., 550., RED).wrap())
                .child(
                    fine("The existing profiles.json file was preserved untouched. Repair or remove it and reopen Faderbird.")
                        .wrap(),
                ),
        );
    } else if s.profiles.is_empty() {
        list = list.child(fine("No saved profiles yet. Name your current mix above.").wrap());
    } else {
        let matches_now = profiles::matches_session(&s.session);
        for (i, profile) in s.profiles.iter().enumerate() {
            let name = profile.name.clone();
            let selected = selected_name == Some(name.as_str());
            let mut card = col()
                .radius(9.)
                .padding(12.)
                .gap(8.)
                .fill(c(if selected { 0x2b2129 } else { RAISED }))
                .border(1., c(if selected { 0x994353 } else { LINE }));

            if s.profiles_ui.confirm_delete.as_deref() == Some(name.as_str()) {
                let target = name.clone();
                card = card
                    .child(body(format!("Delete \"{name}\"?")).wrap())
                    .child(
                        bar()
                            .gap(6.)
                            .child(space())
                            .child(
                                button("Cancel", false, |s| s.profiles_ui.confirm_delete = None)
                                    .key("cancelDeleteProfile"),
                            )
                            .child(
                                button("Delete", true, move |s| {
                                    if s.profiles_ui.confirm_delete.as_ref() != Some(&target) {
                                        return;
                                    }
                                    s.profiles_ui.confirm_delete = None;
                                    match s.profiles.remove(&target) {
                                        Ok(removed) => {
                                            s.profiles_ui.profile_changed(&removed, None);
                                            s.profiles_ui.notice = format!("Deleted \"{target}\".");
                                            s.error.clear();
                                        }
                                        Err(e) => s.error = format!("{e:#}"),
                                    }
                                })
                                .key("confirmDeleteProfile"),
                            ),
                    );
            } else {
                let select_name = name.clone();
                let delete_name = name.clone();
                let mut head = bar()
                    .gap(6.)
                    .child(
                        bar()
                            .grow(1.)
                            .gap(6.)
                            .role("button")
                            .focusable(true)
                            .label(format!("Review profile {name}"))
                            .key(format!("selectProfile{i}"))
                            .on_press(move |s: &mut State| {
                                let Some(profile) = s.profiles.find(&select_name) else {
                                    return;
                                };
                                s.profiles_ui.review(Some(profile.name.clone()));
                                s.profiles_ui.confirm_delete = None;
                                s.profiles_ui.confirm_overwrite = None;
                                s.error.clear();
                            })
                            .child(label(&name, 14., 650., WHITE).grow(1.).wrap())
                            .child(if matches_now(profile) {
                                mono("CURRENT", GREEN)
                            } else {
                                mono(if selected { "REVIEWING" } else { "REVIEW" }, MUTED)
                            }),
                    )
                    .child(
                        button("×", false, move |s| {
                            s.profiles_ui.confirm_delete = Some(delete_name.clone());
                            s.profiles_ui.confirm_overwrite = None;
                            s.profiles_ui.notice.clear();
                        })
                        .label(format!("Delete {name}"))
                        .key(format!("deleteProfile{i}")),
                    );
                let src = profile.session.inputs.len();
                let dst = profile.session.outputs.len();
                let summary = format!(
                    "{src} {} · {dst} {}",
                    if src == 1 { "source" } else { "sources" },
                    if dst == 1 { "output" } else { "outputs" },
                );
                if selected {
                    head = head.px(2.);
                }
                card = card.child(head).child(fine(summary));
            }
            list = list.child(card);
        }
    }

    side.child(line()).child(cap("SAVED PROFILES")).child(list)
}

fn overview_panel() -> El {
    panel()
        .grow(1.)
        .child(title("Review before recall"))
        .child(
            fine("Select a saved profile on the left to inspect its sources, destinations and missing devices before recalling.")
                .wrap(),
        )
        .child(line())
        .child(cap("PRESERVED IN PROFILES"))
        .child(
            body("Microphones, speaker audio loopbacks, effect chains, gains, pan, sync delay, mute, solo, mono, routing sends, output levels, modes and media ducking, fallback mics, echo reference and push keys.")
                .wrap(),
        )
        .child(line())
        .child(cap("EXCLUDED BY DESIGN"))
        .child(
            fine("Session-only app audio channels, A/B preset comparisons, live meters, active VST3 insert state (plugins stay bypassed), NVIDIA Broadcast settings and Windows master volume.")
                .wrap(),
        )
        .child(line())
        .child(cap("SAFE RECALL"))
        .child(
            fine("Recalling works in Standby only, never starts audio automatically, never substitutes missing devices and rejects feedback loops.")
                .wrap(),
        )
        .child(space())
}

fn review_panel(s: &State, profile: &Profile) -> El {
    let report = profiles::review(profile, &s.devices, s.mic.is_some());
    let live = s.engine.is_some();
    let stopping = s.retiring.is_some();
    let feedback_risk = s.feedback(&profile.session);
    let can_recall = !live && !stopping && !feedback_risk;
    let current_apps = s
        .session
        .inputs
        .iter()
        .filter(|ch| ch.source.app().is_some())
        .count();

    let mut content = scroll("profileReview").gap(10.);

    if live {
        content = content.child(
            col()
                .padding(10.)
                .radius(8.)
                .fill(c(0x2d2419))
                .border(1., c(0x6b532e))
                .child(
                    label(
                        "Mix is live. Stop the mix in the top bar before recalling this profile.",
                        13.,
                        600.,
                        0xf0c574,
                    )
                    .wrap(),
                ),
        );
    } else if stopping {
        content = content.child(
            label(
                "Audio devices are still closing. Wait a moment before recalling.",
                13.,
                600.,
                0xf0c574,
            )
            .wrap(),
        );
    }

    if feedback_risk {
        content = content.child(
            col()
                .padding(10.)
                .radius(8.)
                .fill(c(WINE))
                .border(1., c(0x854152))
                .child(
                    label(
                        "Feedback risk. Choose a physical mic in NVIDIA Broadcast and refresh devices before recalling.",
                        13.,
                        600.,
                        RED,
                    )
                    .wrap(),
                ),
        );
    }

    let missing = report.missing_count();
    if missing > 0 {
        let noun = if missing == 1 { "device" } else { "devices" };
        content = content.child(
            col()
                .padding(10.)
                .radius(8.)
                .fill(c(0x2d2419))
                .border(1., c(0x6b532e))
                .child(
                    label(
                        format!(
                            "{missing} saved {noun} not currently detected. Recalling keeps saved IDs without choosing substitute devices."
                        ),
                        12.,
                        550.,
                        0xf0c574,
                    )
                    .wrap(),
                ),
        );
    }

    if report.bypassed_plugins > 0 {
        content = content
            .child(fine("VST3 inserts in this profile remain bypassed after recall.").wrap());
    }

    if current_apps > 0 {
        let noun = if current_apps == 1 {
            "app channel"
        } else {
            "app channels"
        };
        content = content.child(
            fine(format!(
                "Recalling clears {current_apps} active session-only {noun} from the current mix."
            ))
            .wrap(),
        );
    }

    content = content.child(cap("SOURCES"));
    if report.sources.is_empty() {
        content = content.child(fine("No sources in this profile."));
    }
    for (i, src) in report.sources.iter().enumerate() {
        let mut details = vec![
            format!("Gain {}", format_db(src.gain)),
            format!("{} effects", src.active_effects),
        ];
        if src.mute {
            details.push("Muted".into());
        }
        if src.solo {
            details.push("Solo".into());
        }
        if let Some(key) = &src.hotkey {
            details.push(key.clone());
        }
        if src.has_plugin {
            details.push("VST3 bypassed".into());
        }
        let routes = if src.sends.is_empty() {
            "No sends".into()
        } else {
            format!("→ {}", src.sends.join(", "))
        };
        let mut card = col()
            .padding(11.)
            .gap(5.)
            .radius(9.)
            .fill(c(RAISED))
            .child(
                bar()
                    .gap(8.)
                    .child(mono(format!("{:02}", i + 1), RED))
                    .child(body(&src.name).grow(1.).wrap())
                    .child(mono(src.kind, MUTED))
                    .child(mono(
                        if src.available { "READY" } else { "MISSING" },
                        if src.available { GREEN } else { 0xf0c574 },
                    )),
            )
            .child(fine(details.join("  ·  ")).wrap())
            .child(fine(routes).wrap());
        if let Some((fb_name, fb_ok)) = &src.fallback {
            card = card.child(
                bar()
                    .gap(6.)
                    .child(fine(format!("Fallback: {fb_name}")).grow(1.).wrap())
                    .child(mono(
                        if *fb_ok { "READY" } else { "MISSING" },
                        if *fb_ok { GREEN } else { 0xf0c574 },
                    )),
            );
        }
        content = content.child(card);
    }

    content = content.child(line()).child(cap("DESTINATIONS"));
    if report.destinations.is_empty() {
        content = content.child(fine("No destinations in this profile."));
    }
    for (i, dst) in report.destinations.iter().enumerate() {
        let mut details = vec![
            format!("Output {}", format_db(dst.gain)),
            dst.mode.name().into(),
            if dst.duck_db == 0. {
                "Ducking off".into()
            } else {
                format!("Duck media {} dB", dst.duck_db)
            },
            format!(
                "{} {}",
                dst.send_count,
                if dst.send_count == 1 { "send" } else { "sends" }
            ),
        ];
        if dst.mute {
            details.push("Muted".into());
        }
        let status = if dst.available {
            ("READY", GREEN)
        } else if dst.is_mixer {
            ("OFFLINE", 0xf0c574)
        } else {
            ("MISSING", 0xf0c574)
        };
        content = content.child(
            col()
                .padding(11.)
                .gap(5.)
                .radius(9.)
                .fill(c(RAISED))
                .child(
                    bar()
                        .gap(8.)
                        .child(mono(format!("{:02}", i + 1), RED))
                        .child(body(&dst.name).grow(1.).wrap())
                        .child(mono(status.0, status.1)),
                )
                .child(fine(details.join("  ·  ")).wrap()),
        );
    }

    if let Some(ref_info) = &report.reference {
        content = content.child(line()).child(cap("ECHO REFERENCE")).child(
            bar()
                .padding(11.)
                .radius(9.)
                .fill(c(RAISED))
                .child(body(&ref_info.name).grow(1.).wrap())
                .child(mono(
                    if ref_info.available {
                        "READY"
                    } else {
                        "MISSING"
                    },
                    if ref_info.available { GREEN } else { 0xf0c574 },
                )),
        );
    }

    let target = profile.name.clone();
    let revision = s.profiles_ui.review_revision;
    // Present the updated review and its new Recall target in the same frame.
    panel()
        .instant_changes()
        .grow(1.)
        .child(
            bar()
                .child(title(&profile.name).grow(1.).wrap())
                .child(
                    button("Refresh devices", false, State::refresh_devices).key("profilesRefresh"),
                )
                .child(
                    button("Close", false, |s| {
                        s.profiles_ui.close_review();
                        s.error.clear();
                    })
                    .key("closeProfileReview"),
                ),
        )
        .child(line())
        .child(content)
        .child(line())
        .child(
            bar()
                .key(format!("recallActions{revision}"))
                .child(
                    fine("Standby only. Audio will not start automatically.")
                        .grow(1.)
                        .wrap(),
                )
                .child(
                    button("Cancel", false, |s| {
                        s.profiles_ui.close_review();
                        s.error.clear();
                    })
                    .key("cancelRecallProfile"),
                )
                .child(
                    button("Recall in Standby", can_recall, move |s| {
                        if s.tab != PROFILES
                            || s.profiles_ui.review_revision != revision
                            || s.profiles_ui.selected.as_ref() != Some(&target)
                        {
                            return;
                        }
                        if let Err(e) = s.recall_profile(&target) {
                            s.error = format!("{e:#}");
                        }
                    })
                    .label(format!("Recall {} in Standby", profile.name))
                    .key("confirmRecallProfile"),
                ),
        )
}

pub(super) fn view(s: &State) -> El {
    let selected = s
        .profiles_ui
        .selected
        .as_deref()
        .and_then(|name| s.profiles.find(name));
    let right = match selected {
        Some(profile) => review_panel(s, profile).key("profileReviewPanel"),
        None => overview_panel().key("profilesOverview"),
    };
    row()
        .grow(1.)
        .gap(14.)
        .child(sidebar(s, selected.map(|p| p.name.as_str())))
        .child(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{broadcast::Broadcast, model::Session};
    use std::{path::PathBuf, sync::mpsc, thread};

    fn tap(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("{key} missing"));
        assert!(
            (0.0..=1070.0).contains(&x) && (0.0..=650.0).contains(&y),
            "{key} out of 1070x650 viewport at ({x}, {y})"
        );
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        rt.state.save = None;
    }

    fn type_profile_name(rt: &mut rune::Runtime<State>, text: &str) {
        tap(rt, "profileName");
        rt.key(rune::Key::Text(text.into()).into());
        rt.frame(0.02);
    }

    fn assert_profile_badge(rt: &rune::Runtime<State>, index: usize, name: &str, badge: &str) {
        let elements = rt.elements();
        let key = format!("selectProfile{index}");
        let selector = elements
            .iter()
            .find(|el| el.key.as_deref() == Some(key.as_str()))
            .unwrap_or_else(|| panic!("{key} missing"));
        let prefix = format!("{}/", selector.path);
        let labels = elements
            .iter()
            .filter(|el| el.path.starts_with(&prefix))
            .filter_map(|el| el.text.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(labels, [name, badge], "{key}");
    }

    fn assert_list_message(rt: &rune::Runtime<State>, message: &str) {
        assert!(rt.find("selectProfile0").is_none());
        assert!(
            rt.elements()
                .iter()
                .any(|el| el.text.as_deref() == Some(message))
        );
    }

    #[test]
    fn profiles_ui_workflow_guards_and_exclusions_at_minimum_window() {
        thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let dir = tempfile::tempdir().unwrap();
                let store_path = dir.path().join("profiles.json");

                let mut s = State::test_state();
                s.profiles = profiles::Library::open(store_path.clone());
                s.session.add_bus(Device::virtual_mic());
                s.session.outputs[0].gain = -2.5;
                s.session.outputs[0].duck_db = 7.5;
                s.session.add_bus(Device {
                    id: "phones".into(),
                    name: "Headphones (USB)".into(),
                });
                s.session.outputs[1].gain = -7.0;
                s.session.outputs[1].mute = true;
                s.session.outputs[1].mode = OutputMode::Mono;
                s.session.broadcast_mix = true;

                let mut mic = Channel::new(
                    Device {
                        id: "mic-main".into(),
                        name: "Microphone (PodMic)".into(),
                    },
                    2,
                );
                mic.gain = 3.5;
                mic.pan = 0.2;
                mic.delay = 20.0;
                mic.key = 0x78;
                mic.talk = true;
                mic.fallback = Some(Device {
                    id: "mic-missing".into(),
                    name: "Microphone (Backup)".into(),
                });
                mic.sends = vec![true, true];
                mic.send_gain = vec![-1.5, -10.0];
                mic.stages.swap(0, 4);
                mic.stages
                    .iter_mut()
                    .find(|st| st.kind == Fx::Plugin)
                    .unwrap()
                    .on = true;
                mic.plugin = Some(PathBuf::from("C:/VST3/Effect.vst3"));
                mic.alternate = Some(vec![Stage::new(Fx::HighPass)].into());
                s.session.inputs.push(mic);

                // Session-only app channel must be excluded on save.
                let mut app = Channel::new(
                    Device {
                        id: "pid:5555:424242".into(),
                        name: "CallApp.exe · 5555".into(),
                    },
                    2,
                );
                app.sends = vec![false, true];
                s.session.inputs.push(app);

                // Only mic-main and phones are connected; fallback & Faderbird Mic are missing/offline.
                s.devices.inputs = vec![
                    Device {
                        id: "mic-main".into(),
                        name: "Microphone (PodMic)".into(),
                    },
                    Device {
                        id: "mic-substitute".into(),
                        name: "Microphone (Other)".into(),
                    },
                ];
                s.devices.outputs = vec![Device {
                    id: "phones".into(),
                    name: "Headphones (USB)".into(),
                }];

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

                // Accessible Profiles action on Mixer opens dedicated view.
                tap(&mut rt, "deskProfiles");
                assert_eq!(rt.state.tab, PROFILES);
                assert_list_message(&rt, "No saved profiles yet. Name your current mix above.");

                // Empty name produces actionable error without writing disk.
                tap(&mut rt, "saveProfile");
                assert!(!rt.state.error.is_empty());
                assert!(!store_path.exists());

                // Save named profile from current mix.
                type_profile_name(&mut rt, "Podcast");
                tap(&mut rt, "saveProfile");
                assert!(rt.state.error.is_empty());
                assert_eq!(rt.state.profiles.len(), 1);
                assert!(rt.state.profiles_ui.notice.contains("Excluded 1"));
                assert!(rt.state.profiles_ui.notice.contains("VST3"));
                assert!(rt.find("confirmRecallProfile").is_some());
                assert_profile_badge(&rt, 0, "Podcast", "CURRENT");

                // Back returns to Mixer cleanly.
                tap(&mut rt, "profilesBack");
                assert_eq!(rt.state.tab, 0);
                tap(&mut rt, "deskProfiles");
                assert_eq!(rt.state.tab, PROFILES);

                // A session-only edit keeps the saved mix current.
                rt.update(|s, _| s.session.inputs[1].gain = -6.0);
                rt.frame(0.02);
                assert_profile_badge(&rt, 0, "Podcast", "CURRENT");

                // Mutate live state and introduce stale selections/edits.
                rt.update(|s, _| {
                    s.session.inputs[0].gain = -12.0;
                    s.session.outputs[1].mode = OutputMode::Swap;
                    s.session.outputs[0].duck_db = 0.;
                    s.session.inputs.push(Channel::new(
                        Device {
                            id: "mic-substitute".into(),
                            name: "Microphone (Other)".into(),
                        },
                        2,
                    ));
                    s.selected = 2;
                    s.inspector = Inspector::Input;
                    s.eq_band = 2;
                    s.preset_name = rune::TextEdit::new("stale");
                    s.remove_preset = Some("stale".into());
                    s.number = Some(NumberEdit {
                        key: "stale".into(),
                        field: rune::TextEdit::new("1"),
                        invalid: false,
                    });
                    s.meters.frames = 42;
                    s.start_when_ready = true;
                });
                rt.frame(0.02);
                assert_profile_badge(&rt, 0, "Podcast", "REVIEWING");

                // Overwrite requires explicit confirmation; cancel preserves existing profile.
                type_profile_name(&mut rt, "podcast");
                tap(&mut rt, "saveProfile");
                assert!(rt.find("confirmOverwriteProfile").is_some());
                assert_eq!(
                    rt.state.profiles.find("Podcast").unwrap().session.inputs[0].gain,
                    3.5
                );
                tap(&mut rt, "cancelOverwriteProfile");
                assert!(rt.find("confirmOverwriteProfile").is_none());
                assert_eq!(
                    rt.state.profiles.find("Podcast").unwrap().session.inputs[0].gain,
                    3.5
                );

                // Save a second profile, confirm overwrite, then cancel and confirm delete.
                rt.update(|s, _| s.profiles_ui.name = rune::TextEdit::new(String::new()));
                rt.frame(0.02);
                type_profile_name(&mut rt, "Calls");
                tap(&mut rt, "saveProfile");
                assert_eq!(rt.state.profiles.len(), 2);
                assert_profile_badge(&rt, 0, "Calls", "CURRENT");
                assert_profile_badge(&rt, 1, "Podcast", "REVIEW");

                // Recompute badges on each edit without changing the selection.
                rt.update(|s, _| s.session.outputs[1].mode = OutputMode::Mono);
                rt.frame(0.02);
                assert_profile_badge(&rt, 0, "Calls", "REVIEWING");
                assert_profile_badge(&rt, 1, "Podcast", "REVIEW");
                rt.update(|s, _| s.session.outputs[1].mode = OutputMode::Swap);
                rt.frame(0.02);
                assert_profile_badge(&rt, 0, "Calls", "CURRENT");
                assert_profile_badge(&rt, 1, "Podcast", "REVIEW");

                type_profile_name(&mut rt, "Calls");
                tap(&mut rt, "saveProfile");
                tap(&mut rt, "confirmOverwriteProfile");
                assert!(rt.state.profiles_ui.notice.contains("Updated"));

                tap(&mut rt, "deleteProfile0");
                assert!(rt.find("confirmDeleteProfile").is_some());
                tap(&mut rt, "cancelDeleteProfile");
                assert_eq!(rt.state.profiles.len(), 2);

                tap(&mut rt, "deleteProfile0");
                tap(&mut rt, "confirmDeleteProfile");
                assert_eq!(rt.state.profiles.len(), 1);
                assert!(rt.state.profiles.find("Calls").is_none());

                // Selecting a profile opens review without recalling immediately; cancel closes review.
                tap(&mut rt, "selectProfile0");
                assert_profile_badge(&rt, 0, "Podcast", "REVIEWING");
                assert_eq!(rt.state.session.inputs[0].gain, -12.0);
                assert!(rt.elements().iter().any(|el| {
                    el.text
                        .as_deref()
                        .is_some_and(|text| text.contains("Duck media 7.5 dB"))
                }));
                assert!(rt.find("confirmRecallProfile").is_some());
                tap(&mut rt, "cancelRecallProfile");
                assert_profile_badge(&rt, 0, "Podcast", "REVIEW");
                assert!(rt.find("confirmRecallProfile").is_none());
                assert_eq!(rt.state.session.inputs[0].gain, -12.0);

                // Standby guard blocks recall while retiring audio devices.
                tap(&mut rt, "selectProfile0");
                let (done_tx, done_rx) = mpsc::channel::<()>();
                rt.update(|s, _| {
                    s.retiring = Some(thread::spawn(move || {
                        let _ = done_rx.recv();
                    }));
                });
                rt.frame(0.02);
                tap(&mut rt, "confirmRecallProfile");
                assert!(rt.state.error.contains("still closing"));
                assert_eq!(rt.state.tab, PROFILES);
                assert_eq!(rt.state.session.inputs[0].gain, -12.0);
                drop(done_tx);
                rt.update(|s, _| {
                    if let Some(handle) = s.retiring.take() {
                        let _ = handle.join();
                    }
                    s.error.clear();
                });
                rt.frame(0.02);

                // Explicit standby recall restores snapshot, keeps missing IDs, keeps plugin bypassed,
                // never auto-starts audio, never calls Broadcast, and clears stale state.
                tap(&mut rt, "confirmRecallProfile");
                assert_eq!(rt.state.tab, 0);
                assert!(rt.state.error.is_empty());
                assert!(rt.state.engine.is_none());
                assert!(!rt.state.start_when_ready);
                assert!(rt.state.waiting.is_none());
                assert_eq!(rt.state.session.inputs.len(), 1);
                let restored = &rt.state.session.inputs[0];
                assert_eq!(restored.source.id, "mic-main");
                assert_eq!(restored.fallback.as_ref().unwrap().id, "mic-missing");
                assert_eq!(restored.gain, 3.5);
                assert_eq!(restored.pan, 0.2);
                assert_eq!(restored.delay, 20.0);
                assert_eq!(restored.key, 0x78);
                assert_eq!(restored.sends, [true, true]);
                assert_eq!(restored.send_gain, [-1.5, -10.0]);
                assert_eq!(restored.stages[0].kind, Fx::Gate);
                assert!(!restored.active(Fx::Plugin));
                assert!(restored.alternate.is_none());
                assert_eq!(rt.state.session.outputs[0].gain, -2.5);
                assert_eq!(rt.state.session.outputs[0].duck_db, 7.5);
                assert_eq!(rt.state.session.outputs[1].duck_db, 0.);
                assert_eq!(rt.state.session.outputs[1].gain, -7.0);
                assert!(rt.state.session.outputs[1].mute);
                assert_eq!(rt.state.session.outputs[1].mode, OutputMode::Mono);
                assert_eq!(rt.state.selected, 0);
                assert!(rt.state.inspector == Inspector::Effect);
                assert_eq!(rt.state.eq_band, 0);
                assert!(rt.state.preset_name.text.is_empty());
                assert!(rt.state.remove_preset.is_none());
                assert!(rt.state.number.is_none());
                assert_eq!(rt.state.meters.frames, 0);

                tap(&mut rt, "deskProfiles");
                assert_profile_badge(&rt, 0, "Podcast", "CURRENT");

                let broken_path = dir.path().join("broken-profiles.json");
                std::fs::write(&broken_path, b"corrupt-data").unwrap();
                rt.update(|s, _| s.profiles = profiles::Library::open(broken_path));
                rt.frame(0.02);
                assert_list_message(&rt, rt.state.profiles.problem.as_deref().unwrap());
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn standby_and_broadcast_feedback_guards_block_unsafe_recall() {
        assert!(State::check_standby(true, false).is_err());
        assert!(State::check_standby(false, true).is_err());
        assert!(State::check_standby(false, false).is_ok());

        let dir = tempfile::tempdir().unwrap();
        let mut s = State::test_state();
        s.profiles = profiles::Library::open(dir.path().join("profiles.json"));
        s.nv = Broadcast {
            devices: serde_json::json!({
                "microphones": [
                    {"id": "phys", "name": "Microphone (C-1U)", "active": true},
                    {"id": "mix", "name": format!("Microphone ({})", crate::microphone::NAME), "active": false}
                ]
            }),
            ..Default::default()
        };
        let mut nv_session = Session::default();
        nv_session.add_bus(Device::virtual_mic());
        let mut nv_in = Channel::new(
            Device {
                id: "nv-mic".into(),
                name: "Microphone (NVIDIA Broadcast)".into(),
            },
            1,
        );
        nv_in.sends[0] = true;
        nv_session.inputs.push(nv_in);
        s.session = nv_session;
        s.save_profile("NV Return", false).unwrap();

        // Replace current session with a clean mic and switch Broadcast active mic to Faderbird Mic.
        s.session = Session::default();
        s.session.add_bus(Device::virtual_mic());
        s.nv.devices["microphones"][0]["active"] = false.into();
        s.nv.devices["microphones"][1]["active"] = true.into();

        let err = s.recall_profile("NV Return").unwrap_err();
        assert!(err.to_string().contains("Feedback risk"));
        assert!(s.session.inputs.is_empty());
        assert!(s.waiting.is_none());
        assert!(s.engine.is_none());

        // Unreadable profiles.json blocks saving via UI and leaves disk untouched.
        let broken_path = dir.path().join("broken-profiles.json");
        std::fs::write(&broken_path, b"corrupt-data").unwrap();
        let mut broken = State::test_state();
        broken.profiles = profiles::Library::open(broken_path.clone());
        broken.session.add_bus(Device::virtual_mic());
        broken.profiles_ui.name = rune::TextEdit::new("Fresh");
        request_save(&mut broken);
        assert!(broken.error.contains("profiles.json"));
        assert_eq!(std::fs::read(&broken_path).unwrap(), b"corrupt-data");
    }
}
