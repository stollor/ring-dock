//! Atrium 设计规范里本程序实际用到的取值。
//! 圆环不是任务栏：时钟字号随圆心，CPU / 内存保留各自的数据色。
//! 容器圆角用同一条解析 G3 曲线；点击判断直接解隐式方程。

pub const POP_RESPONSE: f32 = 0.36;
pub const POP_BOUNCE: f32 = 0.38;
pub const FADE_IN: f32 = 0.16;
pub const FADE_OUT: f32 = 0.12;
pub const SCALE_OUT: f32 = 0.13;
pub const POP_FROM_SCALE: f32 = 0.92;
pub const CLOSE_SCALE: f32 = 0.95;

pub const GAP_S: f32 = 10.0;
pub const GAP_M: f32 = 12.0;
pub const GAP_L: f32 = 14.0;
pub const POPUP_GAP: f32 = GAP_M;
pub const EDGE: f32 = GAP_M;
pub const PANEL_RADIUS: f32 = 22.0;
pub const PLATE_RADIUS: f32 = 12.0;
pub const MIN_CORNER: f32 = 6.0;

pub const HEADER_Y: f32 = 12.0;
pub const HEADER_H: f32 = 32.0;
pub const CLOSE_W: f32 = 32.0;
pub const EDIT_W: f32 = 56.0;
pub const HEADER_GAP: f32 = 8.0;
pub const HEADER_INSET: f32 = 12.0;
pub const DELETE_HIT: f32 = 16.0;

pub const WHITE: (f32, f32, f32) = (1.0, 1.0, 1.0);
pub const GLASS: (f32, f32, f32) = (28.0 / 255.0, 28.0 / 255.0, 30.0 / 255.0);
pub const ACCENT: (f32, f32, f32) = (10.0 / 255.0, 132.0 / 255.0, 1.0);
pub const WARNING: (f32, f32, f32) = (1.0, 69.0 / 255.0, 58.0 / 255.0);
pub const PRIMARY_A: f32 = 0.96;
pub const SECONDARY_A: f32 = 0.76;
pub const WEAK_A: f32 = 0.56;
pub const DIVIDER_A: f32 = 0.24;
pub const HOVER_A: f32 = 0.20;
pub const CARD_A: f32 = 0.08;
pub const HALO_A: f32 = 0.32;
pub const GLASS_PANEL_A: f32 = 0.92;

pub fn close_box(panel_w: f32) -> (f32, f32, f32, f32) {
    (
        panel_w - HEADER_INSET - CLOSE_W,
        HEADER_Y,
        CLOSE_W,
        HEADER_H,
    )
}

pub fn edit_box(panel_w: f32) -> (f32, f32, f32, f32) {
    let (x, _, _, _) = close_box(panel_w);
    (x - HEADER_GAP - EDIT_W, HEADER_Y, EDIT_W, HEADER_H)
}

pub fn capsule_radius(height: f32) -> f32 {
    height * 0.5
}

pub fn concentric(outer: f32, inset: f32) -> f32 {
    (outer - inset).max(MIN_CORNER)
}

pub fn ease_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub struct Spring {
    pub omega: f32,
    pub zeta: f32,
}

impl Spring {
    pub fn pop() -> Self {
        Self {
            omega: std::f32::consts::TAU / POP_RESPONSE,
            zeta: 1.0 - POP_BOUNCE,
        }
    }

    /// 欠阻尼解析解。t = 0 时回到 (x0, v0)。
    pub fn sample(&self, x0: f32, v0: f32, target: f32, t: f32) -> (f32, f32) {
        let t = t.max(0.0);
        let omega = self.omega;
        let zeta = self.zeta.clamp(0.0, 0.999);
        let a = x0 - target;
        let wd = omega * (1.0 - zeta * zeta).sqrt();
        if wd < 1.0e-4 {
            let exp = (-omega * t).exp();
            let drift = v0 + omega * a;
            let x = target + (a + drift * t) * exp;
            let v = (drift - omega * (a + drift * t)) * exp;
            return (x, v);
        }
        let b = (v0 + zeta * omega * a) / wd;
        let exp = (-zeta * omega * t).exp();
        let cos = (wd * t).cos();
        let sin = (wd * t).sin();
        let osc = a * cos + b * sin;
        let osc_d = -a * wd * sin + b * wd * cos;
        (target + exp * osc, (-zeta * omega * osc + osc_d) * exp)
    }
}

pub fn g3_params(radius: f32, short_side: f32) -> (f32, f32) {
    let r = radius.max(0.0).min(short_side * 0.5);
    let len = (1.6 * r).min(short_side * 0.5);
    if len <= 1.0e-3 {
        return (0.02, 0.0);
    }
    let v = 1.0 - (1.0 - std::f32::consts::FRAC_1_SQRT_2) * r / len;
    let denom = 1.0 - v * v;
    let a = if denom.abs() < 1.0e-4 {
        0.02
    } else {
        ((2.0 * v * v * v * v - v * v) / denom).max(0.02)
    };
    (a, len)
}

pub fn g3_f(a: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    let t2 = t * t;
    let denom = a + (1.0 - a) * t2;
    if denom <= 1.0e-6 {
        return 0.0;
    }
    t2 * t2 / denom
}

pub fn g3_inv_f(a: f32, g: f32) -> f32 {
    if g <= 0.0 {
        return 0.0;
    }
    if g >= 1.0 {
        return 1.0;
    }
    let b = g * (1.0 - a);
    let u = (b + (b * b + 4.0 * g * a).sqrt()) * 0.5;
    u.max(0.0).sqrt().clamp(0.0, 1.0)
}

pub fn g3_contains(x: f32, y: f32, left: f32, top: f32, w: f32, h: f32, radius: f32) -> bool {
    if w <= 0.0 || h <= 0.0 || x < left || y < top || x > left + w || y > top + h {
        return false;
    }
    let short = w.min(h);
    let r = radius.max(0.0).min(short * 0.5);
    if r <= 0.0 {
        return true;
    }
    if (w - h).abs() <= 0.5 && short * 0.5 - r <= 0.5 {
        let cx = left + w * 0.5;
        let cy = top + h * 0.5;
        let rad = short * 0.5;
        return (x - cx).powi(2) + (y - cy).powi(2) <= rad * rad + 0.25;
    }
    let (a, len) = g3_params(r, short);
    if len <= 0.5 {
        return true;
    }
    let lx = x - left;
    let ly = y - top;
    let dx = if lx < len {
        lx
    } else if lx > w - len {
        w - lx
    } else {
        return true;
    };
    let dy = if ly < len {
        ly
    } else if ly > h - len {
        h - ly
    } else {
        return true;
    };
    // 局部坐标从外角量起。直边接点在 (L, 0)，外侧角点不在图形内。
    g3_f(a, 1.0 - dx / len) + g3_f(a, 1.0 - dy / len) <= 1.0 + 1.0e-4
}

/// 顺时针轮廓，局部坐标原点在矩形左上角。正圆单独走圆方程。
pub fn g3_contour(w: f32, h: f32, radius: f32) -> Vec<(f32, f32)> {
    if w < 1.0 || h < 1.0 {
        return Vec::new();
    }
    let short = w.min(h);
    let r = radius.max(0.0).min(short * 0.5);
    if r <= 0.05 {
        return vec![(0.0, 0.0), (w, 0.0), (w, h), (0.0, h)];
    }
    if (w - h).abs() <= 0.75 && (short * 0.5 - r).abs() <= 0.75 {
        let n = 48;
        let cx = w * 0.5;
        let cy = h * 0.5;
        let rad = short * 0.5;
        return (0..n)
            .map(|i| {
                let angle = std::f32::consts::TAU * i as f32 / n as f32;
                (cx + rad * angle.cos(), cy + rad * angle.sin())
            })
            .collect();
    }
    let (a, len) = g3_params(r, short);
    let steps = ((len * 2.0).round() as usize).clamp(12, 64);
    let mut points = Vec::with_capacity(steps * 4 + 4);
    let offset = |t: f32| -> (f32, f32) {
        let px = t * len;
        let py = len * (1.0 - g3_inv_f(a, 1.0 - g3_f(a, 1.0 - t)));
        (px, py)
    };
    let push = |points: &mut Vec<(f32, f32)>, from: f32, to: f32, map: &dyn Fn(f32, f32) -> (f32, f32)| {
        for step in 0..=steps {
            let t = from + (to - from) * step as f32 / steps as f32;
            let (px, py) = offset(t);
            let point = map(px, py);
            if points.last().is_none_or(|prev| {
                (prev.0 - point.0).abs() > 0.05 || (prev.1 - point.1).abs() > 0.05
            }) {
                points.push(point);
            }
        }
    };
    // 从顶边右接点顺时针。t=1 贴水平直边，t=0 贴竖直直边。
    push(&mut points, 1.0, 0.0, &|px, py| (w - px, py));
    push(&mut points, 0.0, 1.0, &|px, py| (w - px, h - py));
    push(&mut points, 1.0, 0.0, &|px, py| (px, h - py));
    push(&mut points, 0.0, 1.0, &|px, py| (px, py));
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ease_out_endpoints() {
        assert!((ease_out(0.0) - 0.0).abs() < 1.0e-6);
        assert!((ease_out(1.0) - 1.0).abs() < 1.0e-6);
        assert!(ease_out(0.5) > 0.5);
    }

    #[test]
    fn spring_keeps_start_state_and_arrives() {
        let spring = Spring::pop();
        let (x, v) = spring.sample(0.92, 0.4, 1.0, 0.0);
        assert!((x - 0.92).abs() < 1.0e-4);
        assert!((v - 0.4).abs() < 1.0e-3);
        let (mid, _) = spring.sample(0.92, 0.0, 1.0, 0.155);
        assert!(mid > 0.99, "first arrival {mid}");
        let mut peak = 0.0f32;
        for step in 0..80 {
            let (x, _) = spring.sample(0.92, 0.0, 1.0, step as f32 / 100.0);
            peak = peak.max(x);
        }
        assert!(peak < 1.02, "overshoot {peak}");
        let (settled, speed) = spring.sample(0.92, 0.0, 1.0, 0.6);
        assert!((settled - 1.0).abs() < 0.01, "{settled}");
        assert!(speed.abs() < 0.05, "{speed}");
    }

    #[test]
    fn g3_join_is_flatter_than_a_circle() {
        let (a, len) = g3_params(22.0, 200.0);
        assert!(a >= 0.02);
        assert!((g3_f(a, 0.0)).abs() < 1.0e-6);
        assert!((g3_f(a, 1.0) - 1.0).abs() < 1.0e-4);
        assert!((g3_inv_f(a, g3_f(a, 0.37)) - 0.37).abs() < 1.0e-3);
        let y = |d: f32| {
            let t = 1.0 - d / len;
            len * (1.0 - g3_inv_f(a, 1.0 - g3_f(a, 1.0 - t)))
        };
        let d = 0.35;
        let ratio = y(d) / (d * d);
        assert!(ratio < 0.01, "join curvature should vanish, y/d^2={ratio}");
        let slope = (g3_f(a, 0.002) - g3_f(a, 0.0)) / 0.002;
        assert!(slope.abs() < 1.0e-4, "f' near 0 is {slope}");
    }

    #[test]
    fn g3_hit_matches_corner_and_capsule() {
        assert!(!g3_contains(1.0, 1.0, 0.0, 0.0, 100.0, 100.0, 20.0));
        assert!(g3_contains(20.0, 20.0, 0.0, 0.0, 100.0, 100.0, 20.0));
        assert!(g3_contains(50.0, 20.0, 0.0, 0.0, 100.0, 40.0, 20.0));
        assert!(!g3_contains(1.0, 1.0, 0.0, 0.0, 100.0, 40.0, 20.0));
        assert!(g3_contains(16.0, 16.0, 0.0, 0.0, 32.0, 32.0, 16.0));
        assert!(!g3_contains(0.0, 0.0, 0.0, 0.0, 32.0, 32.0, 16.0));

        let points = g3_contour(180.0, 120.0, 22.0);
        assert!(points.len() > 16);
        let (cx, cy) = (90.0, 60.0);
        for (x, y) in points {
            assert!(
                g3_contains(x, y, 0.0, 0.0, 180.0, 120.0, 22.0),
                "contour left the fill at {x},{y}"
            );
            let dx = x - cx;
            let dy = y - cy;
            let distance = (dx * dx + dy * dy).sqrt().max(1.0);
            let outside_x = x + dx / distance * 2.0;
            let outside_y = y + dy / distance * 2.0;
            assert!(
                !g3_contains(outside_x, outside_y, 0.0, 0.0, 180.0, 120.0, 22.0),
                "outside {outside_x},{outside_y} still hit from {x},{y}"
            );
        }
    }

    #[test]
    fn header_targets_are_at_least_32() {
        let (x, y, w, h) = close_box(400.0);
        assert!(w >= 32.0 && h >= 32.0);
        assert!(x + w <= 400.0 - 12.0 + 0.1);
        assert_eq!(y, HEADER_Y);
        let (ex, _, ew, eh) = edit_box(400.0);
        assert!(ew >= 32.0 && eh >= 32.0);
        assert!(ex + ew + HEADER_GAP <= x + 0.1);
        assert!((capsule_radius(HEADER_H) - 16.0).abs() < 1.0e-4);
        assert!((concentric(22.0, 8.0) - 14.0).abs() < 1.0e-4);
        assert!((concentric(10.0, 8.0) - MIN_CORNER).abs() < 1.0e-4);
    }
}
