mod samples;

use crate::{
    AppWindow, Candidate, GraphLine, MotionCursor, MotionData, PathLabel, State, TimeLabel,
};
use parking_lot::Mutex;
use samples::{Index, Point, Series};
use slint::{ComponentHandle, Image, ModelRc, VecModel};
use std::{fmt::Write, path::Path, sync::Arc};

fn image(w: f64, h: f64, body: &str) -> Image {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" fill="none" stroke-linecap="round" stroke-linejoin="round">{body}</svg>"#
    );
    Image::load_from_svg_data(svg.as_bytes()).unwrap_or_default()
}

fn curve(s: &Series, health: bool, width: i32, height: i32) -> GraphLine {
    let w = width.clamp(1, 4096) as f64;
    let h = height.clamp(1, 2160) as f64;
    let value = |p: &Point| if health { p.hp } else { p.speed };
    let peak = s.points.iter().map(value).fold(0.0, f64::max);
    let step = if health { 50.0 } else { 200.0 };
    let top = (peak / step).ceil().max(1.0) * step;
    let color = if health { "#97dba0" } else { "#89c8f1" };
    let mut d = String::new();
    let mut prev = None;
    for p in &s.points {
        let x = (p.tick - s.start) as f64 * w / (s.end - s.start) as f64;
        let y = h * (1.0 - value(p) / top);
        if prev != Some(p.tick - 1) {
            // Round cap keeps an isolated sample visible without bridging a gap.
            let _ = write!(d, "M{x:.2} {y:.2}h0.01");
        } else if health {
            let _ = write!(d, "H{x:.2}V{y:.2}");
        } else {
            let _ = write!(d, "L{x:.2} {y:.2}");
        }
        prev = Some(p.tick);
    }
    GraphLine {
        peak: peak.round() as i32,
        top: top as i32,
        trace: image(
            w,
            h,
            &format!(r#"<path stroke="{color}" stroke-width="2.15" d="{d}"/>"#),
        ),
    }
}

fn data(s: &Series, version: i32) -> MotionData {
    let span = s.end - s.start;
    let fraction = |t: i32| (t - s.start) as f32 / span as f32;
    let seconds = span as f64 * s.interval;
    let step = [1, 2, 5, 10, 20, 30, 60, 120, 300, 600, 1200, 3600]
        .into_iter()
        .find(|&n| seconds <= n as f64 * 6.0)
        .unwrap_or(3600);
    let mut labels = vec![];
    for i in -6..=6 {
        let n = i * step;
        let x = fraction(s.cues[0]) + (n as f64 / seconds) as f32;
        if (0.0..=1.0).contains(&x) {
            let text = if n > 0 {
                format!("+{n}s")
            } else {
                format!("{n}s")
            };
            labels.push(TimeLabel {
                fraction: x,
                text: text.into(),
            });
        }
    }
    MotionData {
        version,
        start: s.start,
        end: s.end,
        count: s.points.len() as i32,
        identity: if s.matched_steam {
            "Steam ID matched"
        } else {
            "Demo user ID only"
        }
        .into(),

        times: ModelRc::new(VecModel::from(labels)),
        cues: ModelRc::new(VecModel::from(
            s.cues.iter().copied().map(fraction).collect::<Vec<_>>(),
        )),
        ..Default::default()
    }
}

fn exact(s: &Series, tick: i32) -> Option<&Point> {
    s.points
        .binary_search_by_key(&tick, |p| p.tick)
        .ok()
        .map(|i| &s.points[i])
}

fn reading(point: Option<&Point>) -> MotionCursor {
    match point {
        Some(p) => MotionCursor {
            available: true,
            speed: p.speed.round() as i32,
            hp: p.hp as i32,
            ..Default::default()
        },
        None => MotionCursor::default(),
    }
}

fn inspect(s: &Series, tick: i32, width: i32, height: i32) -> MotionCursor {
    let (w, h) = (width.clamp(100, 4096) as f64, height.clamp(70, 2160) as f64);
    let (mut left, mut right, mut bottom, mut top) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for p in &s.points {
        left = left.min(p.x);
        right = right.max(p.x);
        bottom = bottom.min(p.y);
        top = top.max(p.y);
    }
    let scale = ((w - 88.) / (right - left).max(1.))
        .min((h - 40.) / (top - bottom).max(1.))
        .min(2.);
    let xy = |p: &Point| {
        (
            w / 2. + (p.x - (left + right) / 2.) * scale,
            h / 2. - (p.y - (top + bottom) / 2.) * scale,
        )
    };
    let grid = [10, 25, 50, 100, 200, 500, 1000, 2000, 5000, 10000]
        .into_iter()
        .find(|n| *n as f64 * scale >= 36.)
        .unwrap_or(10000);
    let spacing = (grid as f64 * scale).max(8.);
    let mut svg = String::from(r##"<path stroke="#30312e" d=""##);
    for i in 1..=(w / spacing) as i32 {
        let _ = write!(svg, "M{:.1} 0V{h}", i as f64 * spacing);
    }
    for i in 1..=(h / spacing) as i32 {
        let _ = write!(svg, "M0 {:.1}H{w}", i as f64 * spacing);
    }
    svg.push_str("\"/>");
    let mut before = String::new();
    let mut after = String::new();
    let mut prev: Option<&Point> = None;
    for p in &s.points {
        let (x, y) = xy(p);
        let d = if p.tick <= tick {
            &mut before
        } else {
            &mut after
        };
        if let Some(last) = prev.filter(|last| last.tick + 1 == p.tick) {
            if last.tick == tick {
                let (a, b) = xy(last);
                let _ = write!(d, "M{a:.1} {b:.1}");
            }
            let _ = write!(d, "L{x:.1} {y:.1}");
        } else {
            let _ = write!(d, "M{x:.1} {y:.1}h0.01");
        }
        prev = Some(p);
    }
    for (d, color) in [(before, "#89c8f1"), (after, "#a69a87")] {
        let _ = write!(
            svg,
            r#"<path d="{d}" stroke="{color}" stroke-width="2.6"/>"#
        );
    }
    let mut labels: Vec<PathLabel> = vec![];
    let mut mark = |p: &Point, text: String, frag: bool| {
        let (x, y) = xy(p);
        let color = if frag { "#ffc35f" } else { "#fff0d3" };
        let _ = write!(
            svg,
            r##"<circle cx="{x:.1}" cy="{y:.1}" r="4" stroke="#1a1a18" stroke-width="1.5" fill="{color}"/>"##
        );
        for (dx, dy) in [
            (13., -9.),
            (-61., -9.),
            (8., -29.),
            (-56., -29.),
            (8., 11.),
            (-56., 11.),
            (7., -49.),
            (-55., 31.),
        ] {
            let (a, b) = (x + dx, y + dy);
            if a < 1.
                || a + 48. > w
                || b < 0.
                || b + 18. > h
                || labels
                    .iter()
                    .any(|l| (l.x as f64 - a).abs() < 49. && (l.y as f64 - b).abs() < 19.)
            {
                continue;
            }
            let _ = write!(
                svg,
                r#"<path d="M{x:.1} {y:.1}L{:.1} {:.1}" stroke="{color}"/>"#,
                a + 24.,
                b + 9.
            );
            labels.push(PathLabel {
                text: text.into(),
                x: a as f32,
                y: b as f32,
                frag,
            });
            break;
        }
    };
    for (i, &cue) in s.cues.iter().enumerate() {
        if let Some(p) = exact(s, cue) {
            mark(p, format!("Frag {}", i + 1), true);
        }
    }
    for (p, name) in [(s.points.first(), "First"), (s.points.last(), "Last")] {
        if let Some(p) = p.filter(|p| !s.cues.contains(&p.tick)) {
            mark(p, name.into(), false);
        }
    }
    let point = exact(s, tick);
    let mut cursor = reading(point);
    if let Some(p) = point {
        let (x, y) = xy(p);
        let _ = write!(
            svg,
            r##"<circle cx="{x:.1}" cy="{y:.1}" r="5.5" fill="#a3671e" stroke="#fff0d3" stroke-width="2.4"/>"##
        );
    }
    cursor.path = image(w, h, &svg);
    cursor.labels = ModelRc::new(VecModel::from(labels));
    cursor.grid = grid;
    cursor
}

fn install(ui: &AppWindow, s: Series) {
    let graph = data(&s, ui.get_motion().version.wrapping_add(1));
    let s = std::rc::Rc::new(s);
    let points = s.clone();
    ui.on_motion_reading(move |_, tick| reading(exact(&points, tick)));
    let curves = s.clone();
    ui.on_motion_curve(move |_, health, w, h| curve(&curves, health, w, h));
    ui.on_inspect_motion(move |_, tick, w, h| inspect(&s, tick, w, h));
    ui.set_motion(graph);
}

pub fn fixture(ui: &AppWindow, root: &Path, c: &Candidate) -> anyhow::Result<()> {
    let now = std::time::Instant::now();
    let s = Index::default().load(root, c)?;
    eprintln!("Graph samples loaded in {:?}", now.elapsed());
    eprintln!(
        "Matched {} samples over ticks {}..{}",
        s.points.len(),
        s.start,
        s.end
    );
    install(ui, s);
    Ok(())
}

// A single background reader owns the reusable index. A newer selection supersedes
// queued requests and only the current selection can publish a result.
pub fn bind(ui: &AppWindow, state: Arc<Mutex<State>>) {
    use std::sync::atomic::{AtomicI32, Ordering};
    let latest = Arc::new(AtomicI32::new(0));
    let selection = latest.clone();
    let (send, recv) = std::sync::mpsc::channel::<(i32, std::path::PathBuf, Candidate)>();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut index = Index::default();
        while let Ok(mut job) = recv.recv() {
            while let Ok(newer) = recv.try_recv() {
                job = newer;
            }
            let (id, root, c) = job;
            let result = index.load_current(&root, &c, || selection.load(Ordering::Relaxed) == id);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if ui.get_motion_request() != id {
                    return;
                }
                match result {
                    Ok(s) => install(&ui, s),
                    Err(_) => ui.set_motion(MotionData {
                        message: "No matching player samples in this export.".into(),
                        ..Default::default()
                    }),
                }
            });
        }
    });
    let weak = ui.as_weak();
    let previous = std::cell::RefCell::new(None);
    ui.on_load_motion(move |i| {
        let Some(ui) = weak.upgrade() else { return };
        let state = state.lock();
        let job = state
            .export_root
            .as_ref()
            .zip(state.candidates.get(i as usize));
        let key = job.map(|(root, c)| {
            (
                root.clone(),
                i,
                c.candidate_id.clone(),
                c.source_demo.clone(),
            )
        });
        if *previous.borrow() == key {
            return;
        }
        *previous.borrow_mut() = key;
        let id = ui.get_motion_request().wrapping_add(1);
        latest.store(id, Ordering::Relaxed);
        ui.set_motion_request(id);
        ui.on_motion_reading(|_, _| MotionCursor::default());
        ui.on_motion_curve(|_, _, _, _| GraphLine::default());
        ui.on_inspect_motion(|_, _, _, _| MotionCursor::default());
        ui.set_motion(MotionData {
            message: "Loading movement samples…".into(),
            ..Default::default()
        });
        if let Some((root, c)) = job {
            let _ = send.send((id, root.clone(), c.clone()));
        }
    });
}
