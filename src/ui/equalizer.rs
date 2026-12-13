use super::*;
use rune::{Shape, canvas};

pub(super) fn bands(source_id: &str, fx: &Stage, selected: usize) -> El {
    let mut tabs = bar().gap(7.);
    for (i, name) in ["Low", "Mid", "High"].into_iter().enumerate() {
        let id = source_id.to_owned();
        let gain = (fx.values[i * 3 + 1] * 100.).round() / 100.;
        tabs = tabs.child(
            button(format!("{name}  {gain:+}"), i == selected, move |s| {
                if s.inspector == Inspector::Effect
                    && s.fx == Fx::Eq
                    && s.session
                        .inputs
                        .get(s.selected)
                        .is_some_and(|ch| ch.source.id == id)
                {
                    s.eq_band = i;
                    s.number = None;
                }
            })
            .px(5.)
            .w(102.)
            .key(format!("eq{source_id}|{name}"))
            .label(format!("{name} band, {gain} dB")),
        );
    }
    tabs
}

pub(super) fn curve(fx: &Stage, band: usize, compact: bool) -> El {
    const LEFT: f32 = 32.;
    const WIDTH: usize = 272;
    const RIGHT: f32 = LEFT + WIDTH as f32;
    let height = if compact { 110. } else { 136. };
    let mid = height * 0.5 + 2.;
    let half = mid - 31.;
    let x = |hz: f32| LEFT + (hz / 20.).log10() * WIDTH as f32 / 3.;
    let response = crate::dsp::eq_response(&fx.values);
    let samples: Vec<_> = (0..=WIDTH)
        .map(|i| response(20. * 1000_f32.powf(i as f32 / WIDTH as f32)))
        .collect();
    let focus = fx.values[band * 3];
    let gain = response(focus);
    let peak = samples.iter().fold(gain.abs(), |max, v| max.max(v.abs()));
    let range = 6. * (peak / 6.).ceil().max(1.);
    let y = |db: f32| mid - db * half / range;
    let ink = if fx.on { GREEN } else { MUTED };
    let mut graph = el().size(320., height).fill(c(0x111217)).radius(8.);
    let mut shape = Shape::new();
    for db in [-range, 0., range] {
        shape = shape.stroke(
            [[LEFT, y(db)], [RIGHT, y(db)]],
            1.,
            c(if db == 0. { 0x50515c } else { LINE }),
        );
        let tick = if db == 0. {
            "0".into()
        } else {
            format!("{db:+.0}")
        };
        graph = graph.child(mono(tick, MUTED).absolute(6., y(db) - 7.));
    }
    for (hz, label) in [
        (20., "20"),
        (100., "100"),
        (1000., "1k"),
        (10000., "10k"),
        (20000., "20k"),
    ] {
        let at = x(hz);
        shape = shape.stroke([[at, mid - half], [at, mid + half]], 1., c(LINE));
        graph =
            graph.child(mono(label, MUTED).absolute(at - 3.5 * label.len() as f32, height - 21.));
    }
    let points: Vec<_> = samples
        .iter()
        .enumerate()
        .map(|(i, db)| [LEFT + i as f32, y(*db)])
        .collect();
    let mut area = points.clone();
    area.extend([[RIGHT, mid + half], [LEFT, mid + half]]);
    shape = shape
        .fill(area, c(ink).alpha(0.09))
        .stroke(
            [[x(focus), mid - half], [x(focus), mid + half]],
            1.,
            c(RED).alpha(0.65),
        )
        .stroke(points, 2., c(ink));
    let readout = format!("{focus} Hz   {gain:+.1} dB");
    graph
        .child(
            canvas(shape)
                .size(320., height)
                .absolute(0., 0.)
                .label(format!("Combined EQ gain at {focus} Hz is {gain:+.1} dB")),
        )
        .child(
            el().size(8., 8.)
                .radius(4.)
                .border(2., c(WHITE))
                .fill(c(RED))
                .absolute(x(focus) - 4., y(gain) - 4.),
        )
        .child(
            bar()
                .w(300.)
                .absolute(10., 6.)
                .child(fine(if fx.on {
                    "Combined EQ · dB"
                } else {
                    "Preview · bypassed"
                }))
                .child(space())
                .child(mono(readout, ink)),
        )
}
