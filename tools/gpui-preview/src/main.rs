//! GPUI display of the same ring scene, for a side-by-side cost measurement.
//! This window is a normal transparent popup. It does not embed into the desktop.
use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    App, Application, Bounds, Context, Path, PathBuilder, Pixels, Render, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, canvas, point,
    prelude::*, px, quad, rgb, size,
};

const FRAMES: u32 = 180;

struct Scene {
    started: Instant,
    out: String,
    items: usize,
    paths: Vec<(Path<Pixels>, u32, f32)>,
    frame: u32,
    first_render: Option<Instant>,
    last_render: Option<Instant>,
    intervals_us: Vec<u64>,
    build_us: Vec<u64>,
    paint_us: Vec<u64>,
    last_paint_us: Rc<Cell<u64>>,
    reported: bool,
}

impl Scene {
    fn new(started: Instant, out: String, items: usize) -> Self {
        Self {
            started,
            out,
            items,
            paths: ring_paths(),
            frame: 0,
            first_render: None,
            last_render: None,
            intervals_us: Vec::new(),
            build_us: Vec::new(),
            paint_us: Vec::new(),
            last_paint_us: Rc::new(Cell::new(0)),
            reported: false,
        }
    }

    fn write_report(&mut self) {
        if self.reported {
            return;
        }
        self.reported = true;
        let startup_us = self
            .first_render
            .map(|t| t.duration_since(self.started).as_micros() as u64)
            .unwrap_or(0);
        let report = serde_json::json!({
            "renderer": "gpui-d3d11",
            "items": self.items,
            "frames": self.frame,
            "startup_to_first_render_us": startup_us,
            "frame_interval": summarize(&self.intervals_us),
            "element_build": summarize(&self.build_us),
            "paint": summarize(&self.paint_us),
            "private_working_set_bytes": private_working_set_bytes(),
        });
        if let Err(error) = std::fs::write(&self.out, report.to_string()) {
            eprintln!("gpui bench write failed: {error}");
        }
        println!("{report}");
    }
}

impl Render for Scene {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        if self.first_render.is_none() {
            self.first_render = Some(now);
        }
        if let Some(previous) = self.last_render {
            self.intervals_us
                .push(now.duration_since(previous).as_micros() as u64);
        }
        if self.frame > 0 {
            self.paint_us.push(self.last_paint_us.get());
        }
        self.last_render = Some(now);
        let build_started = Instant::now();
        let paths = self.paths.clone();
        let hand = hand_path(380.0, 230.0, 118.0, self.frame);
        let items = self.items;
        let paint_slot = self.last_paint_us.clone();
        self.frame += 1;
        let finished = self.frame >= FRAMES;
        if finished {
            self.write_report();
            window.on_next_frame(|_, cx| cx.quit());
        } else {
            window.request_animation_frame();
        }
        self.build_us.push(build_started.elapsed().as_micros() as u64);

        canvas(
            move |_, _, _| {},
            move |_, _, window, _| {
                let paint_started = Instant::now();
                for (path, hex, alpha) in paths {
                    window.paint_path(path, tint(hex, alpha));
                }
                window.paint_path(hand, tint(0x7CFFD4, 0.95));
                paint_cells(window, items);
                paint_slot.set(paint_started.elapsed().as_micros() as u64);
            },
        )
        .size_full()
    }
}

fn tint(hex: u32, alpha: f32) -> gpui::Rgba {
    let mut color = rgb(hex);
    color.a = alpha;
    color
}

fn ring_paths() -> Vec<(Path<Pixels>, u32, f32)> {
    let mut paths = Vec::new();
    paths.push((disc_path(380.0, 230.0, 108.0), 0x14324A, 0.72));
    let span = 360.0 / 8.0;
    let gap = 4.0;
    for index in 0..8 {
        let start = -90.0 + index as f32 * span + gap / 2.0;
        let end = start + span - gap;
        paths.push((arc_path(380.0, 230.0, 156.0, start, end), 0xD7E7F2, 0.38));
    }
    paths
}

fn arc_path(cx: f32, cy: f32, radius: f32, start_deg: f32, end_deg: f32) -> Path<Pixels> {
    let a0 = start_deg.to_radians();
    let a1 = end_deg.to_radians();
    let mut builder = PathBuilder::stroke(px(42.0));
    builder.move_to(point(
        px(cx + radius * a0.cos()),
        px(cy + radius * a0.sin()),
    ));
    builder.arc_to(
        point(px(radius), px(radius)),
        px(0.0),
        (a1 - a0).abs() > std::f32::consts::PI,
        true,
        point(px(cx + radius * a1.cos()), px(cy + radius * a1.sin())),
    );
    builder.build().expect("ring arc")
}

fn disc_path(cx: f32, cy: f32, radius: f32) -> Path<Pixels> {
    let mut builder = PathBuilder::fill();
    builder.move_to(point(px(cx + radius), px(cy)));
    builder.arc_to(
        point(px(radius), px(radius)),
        px(0.0),
        false,
        false,
        point(px(cx - radius), px(cy)),
    );
    builder.arc_to(
        point(px(radius), px(radius)),
        px(0.0),
        false,
        false,
        point(px(cx + radius), px(cy)),
    );
    builder.close();
    builder.build().expect("disc")
}

fn hand_path(cx: f32, cy: f32, orbit: f32, frame: u32) -> Path<Pixels> {
    let angle = frame as f32 * 0.08;
    disc_path(
        cx + orbit * angle.cos(),
        cy + orbit * angle.sin(),
        7.0,
    )
}

fn paint_cells(window: &mut Window, items: usize) {
    let origin_x = 36.0;
    let origin_y = 470.0;
    let cell_w = 164.0;
    let cell_h = 86.0;
    let gap = 10.0;
    for index in 0..items {
        let col = (index % 4) as f32;
        let row = (index / 4) as f32;
        let bounds = Bounds {
            origin: point(
                px(origin_x + col * (cell_w + gap)),
                px(origin_y + row * (cell_h + gap)),
            ),
            size: size(px(cell_w), px(cell_h)),
        };
        window.paint_quad(quad(
            bounds,
            px(16.0),
            tint(0xF4F7FB, 0.22),
            px(1.0),
            gpui::transparent_black(),
            Default::default(),
        ));
    }
}

fn summarize(values: &[u64]) -> serde_json::Value {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let pick = |p: f64| -> u64 {
        if sorted.is_empty() {
            0
        } else {
            sorted[((sorted.len() - 1) as f64 * p).round() as usize]
        }
    };
    serde_json::json!({
        "count": sorted.len(),
        "min_us": sorted.first().copied().unwrap_or(0),
        "median_us": pick(0.50),
        "p95_us": pick(0.95),
        "max_us": sorted.last().copied().unwrap_or(0),
    })
}

fn private_working_set_bytes() -> u64 {
    use windows::Win32::System::ProcessStatus::QueryWorkingSet;
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut buffer = vec![0usize; 1024 * 1024];
    let bytes = (buffer.len() * std::mem::size_of::<usize>()) as u32;
    if unsafe { QueryWorkingSet(GetCurrentProcess(), buffer.as_mut_ptr().cast(), bytes) }.is_err()
    {
        return 0;
    }
    let pages = buffer[0];
    if pages == 0 || pages + 1 > buffer.len() {
        return 0;
    }
    let private_pages = buffer[1..=pages]
        .iter()
        .filter(|entry| *entry & 256 == 0)
        .count();
    private_pages as u64 * 4096
}

fn main() {
    let started = Instant::now();
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "gpui-bench.json".to_string());
    let items = std::env::args()
        .nth(2)
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(24)
        .clamp(1, 48);
    let rows = items.div_ceil(4);
    let height = 500.0 + rows as f32 * 96.0;
    Application::new().run(move |cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(760.0), px(height)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            },
            |_, cx| cx.new(|_| Scene::new(started, out, items)),
        )
        .expect("open gpui window");
        cx.activate(true);
    });
}
