//! Real-time traffic area chart.
//!
//! Two smoothed curves (download in `chart_down`, upload in `chart_up`) with
//! soft vertical-gradient fills, a 4-line grid matching the dashboard's empty
//! state, end-point "current" markers and a hover crosshair with a small
//! floating readout (time + up/down values). The chart never paints an opaque
//! background so it sits cleanly on any card or block surface.

use chrono::TimeZone;
use eframe::egui::{
    Align2, Color32, CornerRadius, Mesh, Pos2, Rect, Sense, Shape, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use flclash_core::model::TrafficPoint;

use crate::theme;

use super::util;
use super::format_speed;

/// Sample count per curve segment for the Catmull-Rom smoothing.
const SUBDIV: usize = 8;

fn catmull_rom(p0: Pos2, p1: Pos2, p2: Pos2, p3: Pos2, t: f32) -> Pos2 {
    let t2 = t * t;
    let t3 = t2 * t;
    let x = 0.5
        * ((2.0 * p1.x)
            + (-p0.x + p2.x) * t
            + (2.0 * p0.x - 5.0 * p1.x + 4.0 * p2.x - p3.x) * t2
            + (-p0.x + 3.0 * p1.x - 3.0 * p2.x + p3.x) * t3);
    let y = 0.5
        * ((2.0 * p1.y)
            + (-p0.y + p2.y) * t
            + (2.0 * p0.y - 5.0 * p1.y + 4.0 * p2.y - p3.y) * t2
            + (-p0.y + 3.0 * p1.y - 3.0 * p2.y + p3.y) * t3);
    pos2(x, y)
}

/// Smooth a polyline of raw data points using Catmull-Rom interpolation.
fn smooth_points(raw: &[Pos2], plot: Rect) -> Vec<Pos2> {
    let n = raw.len();
    if n < 2 {
        return raw.to_vec();
    }
    let mut out = Vec::with_capacity((n - 1) * SUBDIV + 1);
    for i in 0..n - 1 {
        let p0 = if i == 0 { raw[0] } else { raw[i - 1] };
        let p1 = raw[i];
        let p2 = raw[i + 1];
        let p3 = if i + 2 < n { raw[i + 2] } else { raw[n - 1] };
        for k in 0..SUBDIV {
            let t = k as f32 / SUBDIV as f32;
            let mut pt = catmull_rom(p0, p1, p2, p3, t);
            pt.y = pt.y.clamp(plot.top(), plot.bottom());
            out.push(pt);
        }
    }
    out.push(raw[n - 1]);
    out
}

fn time_label(ts: i64) -> String {
    chrono::Local
        .timestamp_opt(ts, 0)
        .single()
        .map(|dt| dt.format("%H:%M:%S").to_string())
        .unwrap_or_default()
}

/// Area fill under a smoothed curve, fading from the curve (stronger) to the
/// baseline (fully transparent).
fn area_mesh(samples: &[Pos2], baseline: f32, color: Color32, top_alpha: u8) -> Mesh {
    let mut mesh = Mesh::default();
    let n = samples.len();
    if n < 2 {
        return mesh;
    }
    let top = util::alpha(color, top_alpha);
    let bottom = util::alpha(color, 0);
    for p in samples {
        mesh.colored_vertex(pos2(p.x, p.y), top);
        mesh.colored_vertex(pos2(p.x, baseline), bottom);
    }
    for i in 0..n - 1 {
        let a = (i * 2) as u32;
        let b = (i * 2 + 1) as u32;
        let c = ((i + 1) * 2) as u32;
        let d = ((i + 1) * 2 + 1) as u32;
        mesh.add_triangle(a, c, b);
        mesh.add_triangle(c, d, b);
    }
    mesh
}

fn curve_stroke<'a>(samples: &[Pos2], color: Color32, width: f32) -> impl Iterator<Item = Shape> + 'a {
    let pts: Vec<Pos2> = samples.to_vec();
    let glow = Shape::line(pts.clone(), Stroke::new(width + 4.0, util::alpha(color, 16)));
    let line = Shape::line(pts, Stroke::new(width, color));
    [glow, line].into_iter()
}

/// Draw the traffic chart into `ui` at `height` points tall, filling the
/// available width. `points` are oldest-first samples; empty input still draws
/// the grid so the card keeps its shape.
pub fn traffic_chart(ui: &mut Ui, points: &[TrafficPoint], height: f32) {
    let theme = theme::current(ui.ctx());
    let p = theme.palette.clone();
    let dark = theme.dark;
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let painter = ui.painter_at(rect);

    // Plot region: small headroom for the peak label, a touch of bottom air.
    let plot = Rect::from_min_max(
        pos2(rect.left() + 1.0, rect.top() + 15.0),
        pos2(rect.right() - 1.0, rect.bottom() - 5.0),
    );

    // Grid: four hairline rows, matching the dashboard's empty-state chart.
    for i in 0..4 {
        let y = plot.top() + plot.height() * (i as f32 / 3.0);
        let alpha = if i == 3 { 0.5 } else { 0.32 };
        painter.line_segment(
            [pos2(plot.left(), y), pos2(plot.right(), y)],
            Stroke::new(1.0, util::alpha(p.outline_variant, (alpha * 255.0) as u8)),
        );
    }

    let n = points.len();
    if n == 0 {
        return;
    }

    let max_up = points.iter().map(|pt| pt.up).max().unwrap_or(0) as f32;
    let max_down = points.iter().map(|pt| pt.down).max().unwrap_or(0) as f32;
    let peak = max_up.max(max_down).max(1.0);
    let y_max = peak * 1.10;

    let x_of = |i: usize| -> f32 {
        if n <= 1 {
            plot.center().x
        } else {
            plot.left() + plot.width() * (i as f32 / (n - 1) as f32)
        }
    };
    let y_of = |v: f32| -> f32 { plot.bottom() - (v / y_max).clamp(0.0, 1.0) * plot.height() };

    let raw_up: Vec<Pos2> = points
        .iter()
        .enumerate()
        .map(|(i, pt)| pos2(x_of(i), y_of(pt.up as f32)))
        .collect();
    let raw_down: Vec<Pos2> = points
        .iter()
        .enumerate()
        .map(|(i, pt)| pos2(x_of(i), y_of(pt.down as f32)))
        .collect();
    let up = smooth_points(&raw_up, plot);
    let down = smooth_points(&raw_down, plot);

    // Fills, drawn back-to-front: the larger (usually download) series first,
    // then the other on top with a little more presence.
    let fill_alpha = if dark { 66u8 } else { 46u8 };
    painter.add(Shape::mesh(area_mesh(
        &down,
        plot.bottom(),
        p.chart_down,
        fill_alpha,
    )));
    painter.add(Shape::mesh(area_mesh(
        &up,
        plot.bottom(),
        p.chart_up,
        fill_alpha,
    )));

    // Curves.
    for shape in curve_stroke(&down, p.chart_down, 2.0) {
        painter.add(shape);
    }
    for shape in curve_stroke(&up, p.chart_up, 1.9) {
        painter.add(shape);
    }

    // Current-value dots at the newest sample, ringed with the card colour so
    // they read as a marker rather than a blip on the line.
    let ring = p.card;
    for (sample, color) in [(&down, p.chart_down), (&up, p.chart_up)] {
        if let Some(last) = sample.last() {
            painter.circle_filled(*last, 4.6, ring);
            painter.circle_filled(*last, 3.2, color);
        }
    }

    // Y-axis maximum label (top-left, dim) and a "now" current label at the
    // bottom-right in the page's neutral ink.
    painter.text(
        pos2(plot.left() + 2.0, rect.top() + 1.0),
        Align2::LEFT_TOP,
        format_speed(peak as u64),
        theme::proportional(10.5),
        util::alpha(p.on_surface_variant, 210),
    );
    if let Some(last) = points.last() {
        let cur = format!("{}  ↓{}  ↑{}", time_label(last.time), format_speed(last.down), format_speed(last.up));
        painter.text(
            pos2(plot.right() - 2.0, rect.top() + 1.0),
            Align2::RIGHT_TOP,
            cur,
            theme::proportional(10.5),
            util::alpha(p.on_surface_variant, 190),
        );
    }

    // Hover crosshair + floating readout.
    if let Some(pointer) = resp.hover_pos() {
        if plot.contains(pointer) && n > 0 {
            let t = ((pointer.x - plot.left()) / plot.width().max(1.0)).clamp(0.0, 1.0);
            let idx = (t * (n - 1) as f32).round() as usize;
            let idx = idx.min(n - 1);
            let x = x_of(idx);
            painter.line_segment(
                [pos2(x, plot.top()), pos2(x, plot.bottom())],
                Stroke::new(1.0, util::alpha(p.on_surface_variant, 96)),
            );
            let pt = &points[idx];
            let yu = y_of(pt.up as f32);
            let yd = y_of(pt.down as f32);
            for (y, color) in [(yd, p.chart_down), (yu, p.chart_up)] {
                painter.circle_filled(pos2(x, y), 5.0, util::alpha(color, 44));
                painter.circle_filled(pos2(x, y), 3.0, color);
            }
            // Readout pill.
            let time = time_label(pt.time);
            let line1 = format!("↓ {}", format_speed(pt.down));
            let line2 = format!("↑ {}", format_speed(pt.up));
            let g_time = painter.layout_no_wrap(time, theme::medium(10.5), p.on_surface_variant);
            let g_down = painter.layout_no_wrap(line1, theme::medium(11.0), util::mix(p.chart_down, p.on_surface, 0.15));
            let g_up = painter.layout_no_wrap(line2, theme::medium(11.0), util::mix(p.chart_up, p.on_surface, 0.15));
            let w = g_time.size().x.max(g_down.size().x).max(g_up.size().x) + 20.0;
            let h = g_time.size().y + g_down.size().y + g_up.size().y + 16.0;
            let mut x0 = x + 12.0;
            if x0 + w > rect.right() - 2.0 {
                x0 = x - 12.0 - w;
            }
            let y0 = (rect.top() + 6.0).max(rect.bottom() - h - 2.0).min(rect.top() + 6.0);
            let card = Rect::from_min_size(pos2(x0, y0), vec2(w, h));
            let shadow = eframe::egui::Shadow {
                offset: [0, 6],
                blur: 18,
                spread: 0,
                color: util::alpha(p.shadow, 150),
            };
            painter.add(shadow.as_shape(card, CornerRadius::same(9)));
            painter.rect_filled(card, 9.0, p.floating);
            painter.rect_stroke(
                card,
                9.0,
                Stroke::new(1.0, p.outline_variant),
                StrokeKind::Inside,
            );
            let tx = card.left() + 10.0;
            let ty = card.top() + 7.0;
            painter.galley(pos2(tx, ty), g_time, p.on_surface_variant);
            painter.galley(pos2(tx, ty + 14.5), g_down, p.on_surface);
            painter.galley(pos2(tx, ty + 14.5 + 15.0), g_up, p.on_surface);
        }
    }

}
