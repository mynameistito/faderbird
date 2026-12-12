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
    name: "VoxArc",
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
    let input = rune::text_input(&credits.search, rune::tok::type_::BODY)
        .key("creditsSearch")
        .label("Search by package, version or license")
        .single_line()
        .placeholder("Search by package, version or license", c(MUTED))
        .fill(c(BG))
        .border(1., c(LINE))
        .color(c(WHITE))
        .radius(7.)
        .h(36.)
        .grow(1.)
        .padding(8.)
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

pub(super) fn view(s: &State) -> El {
    let left = panel()
        .w(308.)
        .child(logo())
        .child(mono(format!("v{}   /   MIT", APP.version), GREEN))
        .child(line())
        .child(body("Built with Rust and Rune."))
        .child(fine("Select a license to read the included notices. Links marked ↗ open a website or download source files.").wrap())
        .child(button("VoxArc license", false, |s| s.credits.reading = Some(&APP)).key("voxarcLicense"))
        .child(link("VoxArc on GitHub", APP.source))
        .child(link("Setup guide", "https://github.com/mynameistito/voxarc#readme"))
        .child(space())
        .child(fine("© 2026 My Name is Tito and VoxArc contributors").wrap());
    let right = match s.credits.reading {
        Some(entry) => reader(entry),
        None => catalog(&s.credits),
    };
    row().grow(1.).gap(14.).child(left).child(right)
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
