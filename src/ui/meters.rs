//! Post-processing channel levels and post-limiter destination levels.
use super::*;
use crate::audio::StereoMeter;

const ZONES: [(f32, f32, u32, u32); 3] = [
    (-60., -20., 0x183b30, 0x40d987),
    (-20., -9., 0x514022, 0xffcf4b),
    (-9., 0., 0x50232e, 0xff5062),
];

fn fraction(level_db: f32) -> f32 {
    ((level_db + 60.) / 60.).clamp(0., 1.)
}

pub(super) fn output(s: &State, i: usize, status: route_status::OutputStatus, width: f32) -> El {
    use route_status::OutputStatus;
    let meter = if matches!(status, OutputStatus::Signal(_) | OutputStatus::Quiet) {
        s.meters.stereo_outputs.get(i).copied().unwrap_or_default()
    } else {
        StereoMeter::default()
    };
    stereo(meter, width, false)
}

pub(super) fn stereo(meter: StereoMeter, width: f32, scale: bool) -> El {
    let gutter = if scale { 16. } else { 0. };
    let w = width - gutter;
    let h = if scale { 8. } else { 5. };
    let height = 2. * h + 2.;
    let mut shape = Shape::new();
    for i in 0..2 {
        let y = h * 0.5 + i as f32 * (h + 2.);
        let end = fraction(db(meter.level[i])) * w;
        for (lo, hi, dark, bright) in ZONES {
            let x = fraction(lo) * w;
            let right = fraction(hi) * w;
            shape = shape.segment([x, y], [right, y], h, LineCap::Butt, c(dark));
            if end > x {
                shape = shape.segment([x, y], [end.min(right), y], h, LineCap::Butt, c(bright));
            }
        }
        let held = fraction(db(meter.held[i])) * w;
        if held > 0. {
            let x = held.clamp(1., w - 1.);
            shape = shape.segment(
                [x, y - h / 2.],
                [x, y + h / 2.],
                2.,
                LineCap::Butt,
                c(WHITE),
            );
        }
    }
    let mut root = el().size(width, height + if scale { 15. } else { 0. });
    if scale {
        let tick = |v: String| {
            text(v)
                .font(TextStyle::new(10., 550.).mono().lh(11.))
                .color(c(MUTED))
        };
        root = root
            .child(tick("L".into()).absolute(0., -1.))
            .child(tick("R".into()).absolute(0., h + 1.));
        for step in 0..=20 {
            let level = -60 + step * 3;
            let x = fraction(level as f32) * w;
            if step > 0 && step < 20 {
                shape = shape.segment([x, 0.], [x, height], 1., LineCap::Butt, c(BG).alpha(0.65));
            }
            if step % 2 == 0 {
                let label = if level == 0 {
                    "0 dB".into()
                } else {
                    level.to_string()
                };
                let size = label.len() as f32 * 6.;
                root = root.child(
                    tick(label).absolute(gutter + (x - size / 2.).clamp(0., w - size), height + 3.),
                );
            }
        }
    }
    root.child(
        canvas(shape)
            .size(w, height)
            .absolute(gutter, 0.)
            .label(format!(
                "Left {}, right {}",
                readout(meter.level[0]),
                readout(meter.level[1])
            )),
    )
}
