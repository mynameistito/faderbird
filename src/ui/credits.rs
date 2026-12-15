use super::*;
use std::{collections::HashMap, sync::LazyLock};

const PAGE_SIZE: usize = 32;
const NOTICE_FILE: &str = include_str!("../../THIRD-PARTY-NOTICES.txt");
const INDEX: &str = include_str!("../../assets/dependencies.tsv");

#[derive(Default)]
pub(crate) struct Credits {
    search: rune::TextEdit,
    page: usize,
    reading: Option<&'static Entry>,
}

struct Entry {
    name: &'static str,
    version: &'static str,
    license: &'static str,
    source: &'static str,
    terms: Terms,
}
enum Terms {
    Local(Vec<&'static str>),
    Link(&'static str),
    Broadcast,
}

static APP: LazyLock<Entry> = LazyLock::new(|| Entry {
    name: "Faderbird",
    version: env!("CARGO_PKG_VERSION"),
    license: "MIT",
    source: env!("CARGO_PKG_REPOSITORY"),
    terms: Terms::Local(vec![include_str!("../../LICENSE")]),
});

// tools/notices.py groups identical texts under a list of exact name/version pairs.
// Keep references into the bundled file so multi-licensed packages can show every text.
static ENTRIES: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let mut texts: HashMap<_, Vec<_>> = HashMap::new();
    for section in NOTICE_FILE
        .split("\n========================================================================\n")
        .skip(1)
    {
        if let Some((names, text)) = section.split_once("\n\n") {
            for id in names.split(", ") {
                texts.entry(id).or_default().push(text.trim());
            }
        }
    }
    let mut entries = vec![
        Entry {
            name: "NVIDIA Broadcast",
            version: "Optional · HTTP",
            license: "NVIDIA EULA",
            source: "https://www.nvidia.com/en-us/geforce/broadcasting/broadcast-app/",
            terms: Terms::Broadcast,
        },
        Entry {
            name: "usbip-win2",
            version: "Optional · Windows",
            license: "BSD-2-Clause",
            source: "https://github.com/vadimgrn/usbip-win2/releases/tag/v.0.9.8.1",
            terms: Terms::Link("https://github.com/vadimgrn/usbip-win2/blob/v.0.9.8.1/LICENSE.txt"),
        },
        Entry {
            name: "TDR Nova",
            version: "Optional · VST3",
            license: "Freeware EULA guide",
            source: "https://www.tokyodawn.net/tdr-nova/",
            terms: Terms::Link(
                "https://docs.tokyodawn.net/installing-and-registering-your-tdr-plugins/",
            ),
        },
        Entry {
            name: "GitHub CLI",
            version: "Optional · Private releases",
            license: "MIT",
            source: "https://cli.github.com/",
            terms: Terms::Link("https://github.com/cli/cli/blob/trunk/LICENSE"),
        },
        Entry {
            name: "Inno Setup",
            version: "Windows packaging",
            license: "Inno Setup license",
            source: "https://jrsoftware.org/isinfo.php",
            terms: Terms::Link("https://jrsoftware.org/files/is/license.txt"),
        },
    ];
    for row in INDEX.lines() {
        let mut fields = row.split('\t');
        if let (Some(name), Some(version), Some(license), Some(source)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        {
            entries.push(Entry {
                name,
                version,
                license,
                source,
                terms: Terms::Local(
                    texts
                        .remove(format!("{name} {version}").as_str())
                        .unwrap_or_default(),
                ),
            });
        }
    }
    entries
});

fn open(s: &mut State, tx: &mut rune::Tx, url: &'static str) {
    if tx.open_url(url).is_err() {
        s.error = "Could not open the link in your browser.".into();
    }
}
fn link(name: &str, url: &'static str) -> El {
    bar()
        .px(12.)
        .h(32.)
        .radius(7.)
        .fill(c(RAISED))
        .hover(c(LINE))
        .role("button")
        .label(name)
        .focusable(true)
        .on_press(move |s: &mut State, tx: &mut rune::Tx| open(s, tx, url))
        .child(label(name, 13., 600., WHITE))
        .child(space())
        .child(mono("↗", GREEN))
}

fn source(item: &Entry) -> El {
    let title = if item.source.starts_with("https://crates.io/api/") {
        "Source .crate"
    } else {
        "Project"
    };
    link(title, item.source)
        .w(136.)
        .label(format!("{title} for {} {}", item.name, item.version))
}

fn reader(item: &'static Entry) -> El {
    static EULA: LazyLock<String> = LazyLock::new(|| {
        if cfg!(windows)
            && let Some(programs) = std::env::var_os("ProgramFiles")
            && let Ok(text) = std::fs::read_to_string(
                std::path::PathBuf::from(programs)
                    .join("NVIDIA Corporation/NVIDIA Broadcast/EULA.txt"),
            )
        {
            return text;
        }
        "NVIDIA Broadcast is optional. Open EULA.txt in the NVIDIA Broadcast installation folder on Windows to read the terms for your installed version.".into()
    });
    let mut content = scroll(&format!("license-{}-{}", item.name, item.version)).gap(15.);
    let paragraphs: &[&str] = match &item.terms {
        Terms::Local(texts) if !texts.is_empty() => texts,
        Terms::Broadcast => &[EULA.as_str()],
        _ => &["See THIRD-PARTY-NOTICES.txt in the installation folder for the full text."],
    };
    for (i, notice) in paragraphs.iter().enumerate() {
        if paragraphs.len() > 1 {
            content = content.child(mono(
                format!("NOTICE {} / {}", i + 1, paragraphs.len()),
                GREEN,
            ));
        }
        content = content.child(
            text(*notice)
                .font(TextStyle::new(13., 450.).lh(19.))
                .color(c(WHITE))
                .wrap_anywhere()
                .selectable(true),
        );
    }
    panel()
        .grow(1.)
        .child(
            bar()
                .child(button("‹  Back", false, |s| s.credits.reading = None).key("backToCredits"))
                .child(title(item.name).grow(1.).wrap_anywhere())
                .child(source(item)),
        )
        .child(
            bar()
                .child(fine(item.version))
                .child(mono(item.license, GREEN).grow(1.).wrap()),
        )
        .child(line())
        .child(content)
}

fn matches(query: &str) -> Vec<&'static Entry> {
    let query = query.trim().to_lowercase();
    ENTRIES
        .iter()
        .filter(|e| {
            query.split_whitespace().all(|term| {
                [e.name, e.version, e.license]
                    .iter()
                    .any(|v| v.to_lowercase().contains(term))
            })
        })
        .collect()
}

fn catalog(credits: &Credits) -> El {
    let input = single_line_input(&credits.search, rune::tok::type_::BODY, 8.)
        .key("creditsSearch")
        .label("Search by package, version or license")
        .placeholder("Search by package, version or license", c(MUTED))
        .fill(c(BG))
        .border(1., c(LINE))
        .color(c(WHITE))
        .radius(7.)
        .h(36.)
        .grow(1.)
        .on_edit(|s: &mut State| {
            s.credits.page = 0;
            &mut s.credits.search
        });
    let results = matches(&credits.search.text);
    let pages = results.len().div_ceil(PAGE_SIZE);
    let page = credits.page.min(pages.saturating_sub(1));
    let first = page * PAGE_SIZE;
    let last = results.len().min(first + PAGE_SIZE);
    let mut list = scroll(&format!("license-list-{page}"));
    for (i, &entry) in results[first..last].iter().enumerate() {
        let mark = if matches!(entry.terms, Terms::Link(_)) {
            "↗"
        } else {
            "›"
        };
        let action = bar()
            .w(194.)
            .px(6.)
            .gap(5.)
            .radius(6.)
            .hover(c(RAISED))
            .key(format!("license{i}"))
            .role("button")
            .focusable(true)
            .label(format!("Read {} {} license", entry.name, entry.version))
            .on_press(move |s: &mut State, tx: &mut rune::Tx| match &entry.terms {
                Terms::Link(url) => open(s, tx, url),
                _ => s.credits.reading = Some(entry),
            })
            .child(mono(entry.license, GREEN).grow(1.).wrap())
            .child(body(mark));
        list = list
            .child(
                bar()
                    .child(
                        col()
                            .gap(4.)
                            .grow(1.)
                            .child(body(entry.name).wrap_anywhere())
                            .child(fine(entry.version)),
                    )
                    .child(action)
                    .child(source(entry)),
            )
            .child(line());
    }
    let mut footer = bar()
        .child(fine(if results.is_empty() {
            "No matches. Try another name or license.".into()
        } else {
            format!("{}–{last} of {}", first + 1, results.len())
        }))
        .child(space());
    if page > 0 {
        footer = footer.child(
            button("Previous", false, move |s| s.credits.page = page - 1).key("creditsPrevious"),
        );
    }
    if page + 1 < pages {
        footer = footer
            .child(button("Next", false, move |s| s.credits.page = page + 1).key("creditsNext"));
    }
    panel()
        .grow(1.)
        .child(title("Third-party software"))
        .child(
            bar().child(input).child(
                button("Clear", false, |s| s.credits = Credits::default()).key("clearCredits"),
            ),
        )
        .child(list)
        .child(footer)
}

// Keep the summary short at the minimum window size. The release page
// includes the full notes, links, platform instructions and limitations.
fn highlights(notes: &str) -> impl Iterator<Item = String> + '_ {
    fn plain_bullet(line: &str) -> Option<String> {
        let bullet = line.strip_prefix("- ")?;
        let mut text = String::with_capacity(bullet.len());
        let mut chars = bullet.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => {
                    // Consume each escape from tools/release.py before interpreting Markdown.
                    let escaped = chars.next_if(|&next| r"\`*_[]<>".contains(next));
                    text.push(escaped.unwrap_or(ch));
                }
                ']' if chars.peek() == Some(&'(') => return None,
                '*' if chars.next_if_eq(&'*').is_some() => {}
                '`' => {}
                _ => text.push(ch),
            }
        }
        (!text.trim().is_empty()).then_some(text)
    }

    let lines = notes.lines().map(str::trim);
    let mut changes = lines.clone();
    if !changes.any(|line| line.starts_with("## What changed since ")) {
        changes = lines;
    }
    changes
        .take_while(|line| !line.starts_with("## "))
        .filter_map(plain_bullet)
        .take(4)
}

fn updates(s: &State) -> El {
    use crate::updates::Screen;
    let mut content = scroll("desktopUpdates").gap(15.);
    let mut action = None;
    match &s.updates.screen {
        Screen::Idle => {}
        Screen::Busy(message) => {
            content = content
                .child(body(*message))
                .child(fine("You can keep mixing."));
        }
        Screen::Current => {
            content = content
                .child(label("You're up to date", 18., 650., GREEN))
                .child(fine("There is no newer stable release on GitHub."));
        }
        Screen::Error(error) => {
            content = content
                .child(label("Update stopped", 17., 650., RED))
                .child(body(error).wrap())
                .child(link("GitHub CLI", "https://cli.github.com/"));
        }
        Screen::Available(offer) => {
            content = content
                .child(label(
                    format!("Faderbird {} is available", offer.version),
                    18.,
                    650.,
                    GREEN,
                ))
                .child(fine(format!("{}  ·  {:.1} MB", offer.filename(), offer.mb())).wrap())
                .child(
                    fine("Downloading keeps your mix running. You decide when to install.").wrap(),
                )
                .child(line())
                .child(cap("WHAT'S NEW"));
            let mut notes = highlights(&offer.notes).peekable();
            if notes.peek().is_none() {
                content = content
                    .child(body("See Releases on GitHub for the full release notes.").wrap());
            }
            for note in notes {
                content = content.child(
                    row()
                        .gap(9.)
                        .child(mono("•", GREEN))
                        .child(body(note).grow(1.).wrap()),
                );
            }
            action = Some(
                button("Download and verify", true, |s| s.updates.download()).key("downloadUpdate"),
            );
        }
        Screen::Ready(package) => {
            let ready = format!("Faderbird {} is ready", package.offer.version);
            let signature = "The checksum matches the GitHub release. These builds do not have publisher certificates.";
            content = content
                .child(label(ready, 18., 650., GREEN))
                .child(body(package.offer.filename()).wrap())
                .child(mono("SHA-256 verified", GREEN))
                .child(fine(signature).wrap())
                .child(line());
            let text = if cfg!(windows) {
                "Faderbird will close, install the update and restart in standby. Your saved devices, effects and presets stay in place. Add app audio again after restarting."
            } else {
                "Finish the upgrade in your system installer. Quit Faderbird before applying the update, then open the updated app."
            };
            if s.engine.is_some() {
                content = content.child(
                    label(
                        "Your mix is live. Closing Faderbird interrupts audio.",
                        14.,
                        650.,
                        0xf0c574,
                    )
                    .wrap(),
                );
            }
            content = content.child(body(text).wrap());
            action = Some(
                button(
                    if cfg!(windows) {
                        "Install and restart"
                    } else {
                        "Open installer"
                    },
                    true,
                    |s| {
                        if let Err(error) =
                            s.session_store.flush_for_update(&mut s.save, &s.session)
                        {
                            s.error = format!("Could not save your mix. {error}");
                            return;
                        }
                        s.updates.install();
                    },
                )
                .key("installUpdate"),
            );
        }
        Screen::Started(path) => {
            #[cfg(target_os = "linux")]
            {
                content = content.child(body("If a package installer opened, finish there. Otherwise paste this command into a terminal, close Faderbird and run the command.").wrap());
                if let Some(command) = crate::updates::apt_command(path) {
                    let copy = if s.updates.clipboard.is_some() {
                        "Copied · Copy again"
                    } else {
                        "Copy install command"
                    };
                    content = content.child(body(&command).wrap()).child(
                        button(copy, false, move |s| {
                            match arboard::Clipboard::new().and_then(|mut clipboard| {
                                clipboard.set_text(command.clone())?;
                                Ok(clipboard)
                            }) {
                                Ok(clipboard) => s.updates.clipboard = Some(clipboard),
                                Err(_) => s.error = "Could not copy the install command.".into(),
                            }
                        })
                        .key("copyInstallCommand"),
                    );
                } else {
                    content = content.child(fine(path.display().to_string()).wrap());
                }
            }
            #[cfg(not(target_os = "linux"))]
            {
                content = content
                    .child(body("Complete the update in your system installer."))
                    .child(fine(path.display().to_string()).wrap());
            }
        }
    }
    let mut actions = bar()
        .child(link("Releases on GitHub", crate::updates::RELEASES).w(192.))
        .child(space());
    if !s.updates.busy() {
        if let Some(action) = action {
            actions = actions
                .child(
                    button("Discard", false, |s| {
                        if !s.updates.busy() {
                            s.updates = Default::default();
                        }
                    })
                    .key("discardUpdate"),
                )
                .child(action);
        } else {
            actions = actions
                .child(button("Check again", false, |s| s.updates.check()).key("checkAgain"));
        }
    }
    panel()
        .grow(1.)
        .child(bar().child(title("Software update")).child(space()).child(
            button("Back to licenses", false, |s| s.updates.visible = false).key("backToLicenses"),
        ))
        .child(mono(format!("INSTALLED    {}", APP.version), MUTED))
        .child(line())
        .child(content)
        .child(line())
        .child(actions)
}

pub(super) fn view(s: &State) -> El {
    use crate::updates::Screen;
    let action = match s.updates.screen {
        Screen::Idle | Screen::Current => "Check for updates",
        Screen::Error(_) => "View update error",
        Screen::Busy(_) => "View progress",
        _ => "View update",
    };
    let left = panel()
        .w(308.)
        .child(logo())
        .child(mono(format!("v{}   /   MIT", APP.version), GREEN))
        .child(button(action, false, |s| s.updates.show()).key("checkForUpdates"))
        .child(line())
        .child(body("Built with Rust and Rune."))
        .child(fine("Select a license to read the included notices. Links marked ↗ open a website or download source files.").wrap())
        .child(button("Faderbird license", false, |s| {
            s.updates.visible = false;
            s.credits.reading = Some(&APP);
        }).key("faderbirdLicense"))
        .child(link("Faderbird on GitHub", APP.source))
        .child(link("Setup guide", "https://github.com/mynameistito/faderbird#readme"))
        .child(space())
        .child(fine("© 2026 My Name is Tito and Faderbird contributors").wrap());
    let right = if s.updates.visible {
        updates(s)
    } else {
        match s.credits.reading {
            Some(entry) => reader(entry),
            None => catalog(&s.credits),
        }
    };
    row().grow(1.).gap(14.).child(left).child(right)
}

#[test]
fn summary_keeps_only_plain_release_highlights() {
    let notes = "# Version\n\n- **Tune** a mic.\n- [More](https://example.org/)\n- Open `Mixer`.\n## Downloads\n- Setup instructions";
    assert_eq!(
        highlights(notes).collect::<Vec<_>>(),
        ["Tune a mic.", "Open Mixer."]
    );
    assert_eq!(highlights(&"- A note\n".repeat(8)).count(), 4);

    let generated = concat!(
        "# Faderbird 0.7.0\n\n",
        "## What changed since 0.6.0\n\n",
        "### New features\n\n",
        "- **Save** a profile.\n",
        "- [More](https://example.org/)\n\n",
        "### Fixes and improvements\n\n",
        "- \n",
        "- Restore `Mixer` settings.\n\n",
        "## Upgrading and recovery\n\n",
        "- Back up your settings.\n\n",
        "## Choose a download\n\n",
        "- **Windows x64** — run the installer.",
    );
    assert_eq!(
        highlights(generated).collect::<Vec<_>>(),
        ["Save a profile.", "Restore Mixer settings."]
    );

    let empty = "- Preamble\n## What changed since 0.6.0\n\n## Upgrading and recovery\n- Back up";
    assert_eq!(highlights(empty).next(), None);
    let five = "## What changed since 0.6.0\n\n### New features\n\n- A\n- B\n- C\n- D\n- E";
    assert_eq!(highlights(five).collect::<Vec<_>>(), ["A", "B", "C", "D"]);
}

#[test]
fn highlights_preserve_literal_characters_in_generated_titles() {
    // Titles escaped by tools/release.py.
    let generated = r"## What changed since 0.6.0

### New features

- feat: route outputs\[0\](left) (#62)
- feat: show \`mic\_gain\` for \<input\> (#63)

### Fixes and improvements

- fix: match C:\\Mix\\\*\*\\\*.wav (#64)";
    assert_eq!(
        highlights(generated).collect::<Vec<_>>(),
        [
            "feat: route outputs[0](left) (#62)",
            "feat: show `mic_gain` for <input> (#63)",
            r"fix: match C:\Mix\**\*.wav (#64)",
        ]
    );
}

#[test]
fn highlights_distinguish_escaped_brackets_from_links() {
    let notes = r"- See [Guide\\](https://example.org/)
- Keep \[path\\\](left)
- Read \[0\](left) and [More](https://example.org/)
- **Open** `C:\Mix\notes`.";
    assert_eq!(
        highlights(notes).collect::<Vec<_>>(),
        [r"Keep [path\](left)", r"Open C:\Mix\notes."]
    );
}

#[test]
fn inventory_resolves_exact_versions_and_all_notices() {
    let bundled = ENTRIES
        .iter()
        .filter_map(|e| match &e.terms {
            Terms::Local(texts) => Some(texts),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(bundled.len(), INDEX.lines().count());
    assert!(
        bundled
            .iter()
            .all(|v| !v.is_empty() && v.iter().all(|s| !s.is_empty()))
    );
    assert!(
        matches("naga MIT")
            .iter()
            .any(|p| matches!(&p.terms,Terms::Local(v) if v.len()>1))
    );
}
