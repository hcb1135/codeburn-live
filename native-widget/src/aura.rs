use std::f32::consts::PI;

/// 最高层级瞬态裂纹闪电触发阈值（tok/s）
pub const LIGHTNING_THRESHOLD_TPS: f64 = 500.0;

pub type Rgb = [u8; 3];

#[derive(Debug, Clone)]
pub struct SpeedAuraProfile {
    pub intensity: f32,
    pub laps_per_sec: f32,
    pub track_alphas: [f32; 3],
    pub trail_fraction: f32,
    /// 恒定为 1.0：不以光条粗细区分速度，防止满速过粗过曝
    #[allow(dead_code)]
    pub width_scale: f32,
    pub rim_alpha: f32,
    pub spark_rate_per_sec: f32,
    pub lightning_power: f32,
    pub lightning_rate_per_sec: f32,
    #[allow(dead_code)]
    pub lightning_max_bolts: usize,
    pub primary_rgb: Rgb,
    pub secondary_rgb: Rgb,
    #[allow(dead_code)]
    pub stage_label: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct PerimeterSample {
    pub x: f32,
    pub y: f32,
    /// 指向卡片内部的单位法向量
    pub nx: f32,
    pub ny: f32,
    /// 顺时针单位切向量
    pub tx: f32,
    pub ty: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}

#[derive(Debug, Clone)]
pub struct Spark {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub life: f32,
    pub max_life: f32,
    pub size: f32,
    pub rgb: Rgb,
}

/// 连续折线分支（单条 PathGeometry 整体描边，彻底杜绝逐段 DrawLine + Round Cap 产生的拐点亮珠）
#[derive(Debug, Clone)]
pub struct CrackPolyline {
    pub points: Vec<Pt>,
    /// 每个顶点距击穿源头的归一化深度 [0..1]
    pub depths: Vec<f32>,
    /// 0=主裂纹，1=一级主分叉，2=二级毛细龟裂纹
    pub order: u8,
}

#[derive(Debug, Clone)]
pub struct LightningCrackTree {
    pub breach: Pt,
    pub breach_u: f32,
    pub polylines: Vec<CrackPolyline>,
    pub hue_rgb: Rgb,
    pub accent_rgb: Rgb,
    pub age: f32,
    /// 快速劈开、快速消散（0.15~0.28s 瞬态生命周期）
    pub max_age: f32,
    pub flicker_seed: f32,
}

/// 轻量级快速 PRNG（零外部依赖）
#[derive(Debug, Clone)]
pub struct FastRng {
    state: u64,
}

impl FastRng {
    pub fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed },
        }
    }

    pub fn next_f32(&mut self) -> f32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        ((x >> 40) as f32) / ((1u32 << 24) as f32)
    }

    pub fn range(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }
}

#[inline]
pub fn clamp01(v: f32) -> f32 {
    v.clamp(0.0, 1.0)
}

#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    if edge1 <= edge0 {
        return if x >= edge1 { 1.0 } else { 0.0 };
    }
    let t = clamp01((x - edge0) / (edge1 - edge0));
    t * t * (3.0 - 2.0 * t)
}

fn lerp_rgb(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [
        lerp(a[0] as f32, b[0] as f32, t).round() as u8,
        lerp(a[1] as f32, b[1] as f32, t).round() as u8,
        lerp(a[2] as f32, b[2] as f32, t).round() as u8,
    ]
}

const PRIMARY_STOPS: &[(f64, Rgb)] = &[
    (0.0, [56, 216, 255]),    // 亮电光天蓝
    (90.0, [48, 238, 255]),   // 鲜明极光青
    (220.0, [129, 146, 255]), // 亮电感靛蓝
    (370.0, [212, 148, 255]), // 鲜明高能紫
    (500.0, [118, 242, 255]), // 雷霆亮极青
    (800.0, [196, 238, 255]), // 冰白电青
];

const SECONDARY_STOPS: &[(f64, Rgb)] = &[
    (0.0, [36, 198, 255]),    // 亮天蓝
    (110.0, [148, 160, 255]), // 亮紫靛
    (260.0, [196, 118, 255]), // 鲜明霓虹紫
    (430.0, [255, 134, 200]), // 亮炽粉紫
    (520.0, [255, 220, 68]),  // 亮雷霆金
    (850.0, [255, 244, 156]), // 浅雷金
];

fn sample_color_ramp(stops: &[(f64, Rgb)], tps: f64) -> Rgb {
    if tps <= stops[0].0 {
        return stops[0].1;
    }
    for i in 1..stops.len() {
        let (t0, c0) = stops[i - 1];
        let (t1, c1) = stops[i];
        if tps <= t1 {
            let t = ((tps - t0) / (t1 - t0).max(1e-6)) as f32;
            return lerp_rgb(c0, c1, t);
        }
    }
    stops[stops.len() - 1].1
}

/// 全连续无级变速能量配置（与 v0.9.39 SpeedAuraCanvas.tsx 1:1 严格对齐）
pub fn compute_aura_profile(raw_tps: f64) -> SpeedAuraProfile {
    let tps = if raw_tps.is_finite() && raw_tps > 0.0 {
        raw_tps
    } else {
        0.0
    };
    let primary_rgb = sample_color_ramp(PRIMARY_STOPS, tps);
    let secondary_rgb = sample_color_ramp(SECONDARY_STOPS, tps);

    if tps <= 0.4 {
        return SpeedAuraProfile {
            intensity: 0.0,
            laps_per_sec: 0.0,
            track_alphas: [0.0, 0.0, 0.0],
            trail_fraction: 0.0,
            width_scale: 1.0,
            rim_alpha: 0.0,
            spark_rate_per_sec: 0.0,
            lightning_power: 0.0,
            lightning_rate_per_sec: 0.0,
            lightning_max_bolts: 0,
            primary_rgb,
            secondary_rgb,
            stage_label: "待机",
        };
    }

    let log_norm = clamp01(((tps / 26.0).ln_1p() / (720.0_f64 / 26.0).ln_1p()) as f32);
    let lin_norm = clamp01((tps / 680.0) as f32);
    let intensity = clamp01(log_norm * 0.56 + lin_norm * 0.44);

    // 整体下调各档转速（胶囊 0.18 -> 1.15 圈/秒，展开面板在 step 中按周长再温和缩放），杜绝视觉糊圈
    let laps_per_sec = 0.18 + 0.97 * intensity.powf(1.32);
    let tps_f = tps as f32;
    // 最多 2 条 180° 严格对称轨道（彻底取消第 3 轨），从数学上杜绝高速/满速首尾相连
    let track_alphas = [
        smoothstep(0.4, 10.0, tps_f),
        smoothstep(160.0, 340.0, tps_f),
        0.0,
    ];

    // 严格约束单条光束占周长比例：低速单轨 0.25，中高速双轨收敛在 0.24~0.28（任意速度均保留 >= 22% 清晰暗区间隙）
    let trail_fraction = lerp(0.24, 0.28, intensity) * (1.0 - 0.10 * track_alphas[1]);
    let width_scale = 1.0;
    // 压低静态全周底环，避免高速时底环把两条光束之间的暗区间隙连成一整圈
    let rim_alpha = lerp(0.08, 0.20, intensity);
    let spark_rate_per_sec = smoothstep(35.0, 560.0, tps_f) * 38.0;

    let (lightning_power, lightning_rate_per_sec, lightning_max_bolts) =
        if tps >= LIGHTNING_THRESHOLD_TPS {
            let over = clamp01(((tps - LIGHTNING_THRESHOLD_TPS) / 360.0) as f32);
            (
                0.36 + 0.64 * over.powf(0.78),
                lerp(3.2, 7.8, over),
                (lerp(2.0, 4.0, over).round() as usize).clamp(2, 4),
            )
        } else {
            (0.0, 0.0, 0)
        };

    let stage_label = if tps >= LIGHTNING_THRESHOLD_TPS {
        "裂纹闪电"
    } else if tps >= 300.0 {
        "超频流光"
    } else if tps >= 120.0 {
        "高速流光"
    } else {
        "流光运行"
    };

    SpeedAuraProfile {
        intensity,
        laps_per_sec,
        track_alphas,
        trail_fraction,
        width_scale,
        rim_alpha,
        spark_rate_per_sec,
        lightning_power,
        lightning_rate_per_sec,
        lightning_max_bolts,
        primary_rgb,
        secondary_rgb,
        stage_label,
    }
}

/// 曲率视觉等速相位映射：将匀速时间相位 `u_time` 平滑映射为几何弧长相位 `u_arc`。
/// 原因：在紧圆角/半圆弯道上，恒定欧氏线速度会因角速度骤增与外缘放大效应产生“过弯变快/甩尾”错觉；
/// 通过对圆弧段施加 C1 连续平滑权重，让弯道与直边保持一致的视觉巡航速度，且因 180° 对称性 `map(u + 0.5) == map(u) + 0.5`。
pub fn map_perceptual_u_to_arc_u(
    width: f32,
    height: f32,
    radius: f32,
    inset: f32,
    u_time_raw: f32,
) -> f32 {
    let w = (width - inset * 2.0).max(4.0);
    let h = (height - inset * 2.0).max(4.0);
    let r = (radius - inset).min(w * 0.5).min(h * 0.5).max(0.0);
    if r <= 0.5 {
        return u_time_raw.rem_euclid(1.0);
    }

    let top_len = (w - 2.0 * r).max(0.0);
    let right_len = (h - 2.0 * r).max(0.0);
    let arc_len = (PI * 0.5) * r;
    let perimeter = 2.0 * (top_len + right_len) + 4.0 * arc_len;
    if perimeter <= 1e-4 {
        return u_time_raw.rem_euclid(1.0);
    }

    // 弯道视觉补偿系数：胶囊半圆缓和 45%，展开面板紧圆角缓和 60%
    let is_compact = width <= 96.0;
    let curve_weight = if is_compact { 0.45_f32 } else { 0.60_f32 };

    const N: usize = 256;
    let ds = perimeter / N as f32;
    let mut raw_curve = [0.0_f32; N];
    let seg_bounds = [
        top_len,
        top_len + arc_len,
        top_len + arc_len + right_len,
        top_len + 2.0 * arc_len + right_len,
        2.0 * top_len + 2.0 * arc_len + right_len,
        2.0 * top_len + 3.0 * arc_len + right_len,
        2.0 * top_len + 3.0 * arc_len + 2.0 * right_len,
    ];
    for i in 0..N {
        let d = (i as f32 + 0.5) * ds;
        let in_arc = (d > seg_bounds[0] && d <= seg_bounds[1])
            || (d > seg_bounds[2] && d <= seg_bounds[3])
            || (d > seg_bounds[4] && d <= seg_bounds[5])
            || d > seg_bounds[6];
        raw_curve[i] = if in_arc { 1.0 } else { 0.0 };
    }

    // 周期平滑核（消除直边->圆弧切点处的速度突变感）
    const HALF_K: isize = 5;
    let mut cum_t = [0.0_f32; N + 1];
    let mut acc = 0.0_f32;
    for i in 0..N {
        let mut s_val = 0.0_f32;
        let mut w_sum = 0.0_f32;
        for k in -HALF_K..=HALF_K {
            let idx = (i as isize + k).rem_euclid(N as isize) as usize;
            let kw = (HALF_K + 1 - k.abs()) as f32;
            s_val += raw_curve[idx] * kw;
            w_sum += kw;
        }
        let smooth_c = s_val / w_sum;
        acc += 1.0 + curve_weight * smooth_c;
        cum_t[i + 1] = acc;
    }

    let u_time = u_time_raw.rem_euclid(1.0);
    let target_t = u_time * acc;

    // 二分定位所在小弧段并线性插值，得到单调连续的几何弧长 u_arc
    let mut lo = 0usize;
    let mut hi = N;
    while lo + 1 < hi {
        let mid = (lo + hi) / 2;
        if cum_t[mid] <= target_t {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let t0 = cum_t[lo];
    let t1 = cum_t[lo + 1];
    let frac = if t1 > t0 {
        ((target_t - t0) / (t1 - t0)).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ((lo as f32 + frac) / N as f32).rem_euclid(1.0)
}

/// 精确等弧长真圆弧采样圆角矩形外轮廓（顺时针从顶边左切点开始），与胶囊/展开面板严格同心
pub fn sample_rounded_rect_perimeter(
    width: f32,
    height: f32,
    radius: f32,
    inset: f32,
    u_raw: f32,
) -> PerimeterSample {
    let w = (width - inset * 2.0).max(4.0);
    let h = (height - inset * 2.0).max(4.0);
    let r = (radius - inset).min(w * 0.5).min(h * 0.5).max(0.0);
    let left = inset;
    let top = inset;
    let right = left + w;
    let bottom = top + h;

    let top_len = (w - 2.0 * r).max(0.0);
    let right_len = (h - 2.0 * r).max(0.0);
    let arc_len = (PI * 0.5) * r;
    let perimeter = 2.0 * (top_len + right_len) + 4.0 * arc_len;
    if perimeter <= 0.0 {
        return PerimeterSample {
            x: left,
            y: top,
            nx: 0.0,
            ny: 1.0,
            tx: 1.0,
            ty: 0.0,
        };
    }

    let mut u = u_raw % 1.0;
    if u < 0.0 {
        u += 1.0;
    }
    let mut d = u * perimeter;

    if d <= top_len {
        return PerimeterSample {
            x: left + r + d,
            y: top,
            nx: 0.0,
            ny: 1.0,
            tx: 1.0,
            ty: 0.0,
        };
    }
    d -= top_len;

    if d <= arc_len && r > 0.0 {
        let a = -PI * 0.5 + d / r;
        let (sin, cos) = a.sin_cos();
        return PerimeterSample {
            x: right - r + cos * r,
            y: top + r + sin * r,
            nx: -cos,
            ny: -sin,
            tx: -sin,
            ty: cos,
        };
    }
    d -= arc_len;

    if d <= right_len {
        return PerimeterSample {
            x: right,
            y: top + r + d,
            nx: -1.0,
            ny: 0.0,
            tx: 0.0,
            ty: 1.0,
        };
    }
    d -= right_len;

    if d <= arc_len && r > 0.0 {
        let a = d / r;
        let (sin, cos) = a.sin_cos();
        return PerimeterSample {
            x: right - r + cos * r,
            y: bottom - r + sin * r,
            nx: -cos,
            ny: -sin,
            tx: -sin,
            ty: cos,
        };
    }
    d -= arc_len;

    if d <= top_len {
        return PerimeterSample {
            x: right - r - d,
            y: bottom,
            nx: 0.0,
            ny: -1.0,
            tx: -1.0,
            ty: 0.0,
        };
    }
    d -= top_len;

    if d <= arc_len && r > 0.0 {
        let a = PI * 0.5 + d / r;
        let (sin, cos) = a.sin_cos();
        return PerimeterSample {
            x: left + r + cos * r,
            y: bottom - r + sin * r,
            nx: -cos,
            ny: -sin,
            tx: -sin,
            ty: cos,
        };
    }
    d -= arc_len;

    if d <= right_len {
        return PerimeterSample {
            x: left,
            y: bottom - r - d,
            nx: 1.0,
            ny: 0.0,
            tx: 0.0,
            ty: -1.0,
        };
    }
    d -= right_len;

    let a = if r > 0.0 {
        PI + d.min(arc_len) / r
    } else {
        PI
    };
    let (sin, cos) = a.sin_cos();
    PerimeterSample {
        x: left + r + cos * r,
        y: top + r + sin * r,
        nx: -cos,
        ny: -sin,
        tx: -sin,
        ty: cos,
    }
}

/// 生成最高层级瞬态极细裂纹闪电树（连续折线 PathGeometry，无折点亮珠，控制伸展深度不糊中心文字）
pub fn create_lightning_crack_tree(
    w: f32,
    h: f32,
    r: f32,
    breach_u: f32,
    power: f32,
    rng: &mut FastRng,
) -> LightningCrackTree {
    let is_compact = w <= 96.0;
    let inset = if is_compact { 1.8 } else { 1.8 };
    let breach_sample = sample_rounded_rect_perimeter(w, h, r, inset, breach_u);
    let breach = Pt {
        x: breach_sample.x,
        y: breach_sample.y,
    };
    let mut polylines: Vec<CrackPolyline> = Vec::with_capacity(14);

    // 偏切向斜掠入玻璃表层，既有鲜明裂纹张力又避开正中央核心数字区
    let cx = w * 0.5 + (rng.next_f32() - 0.5) * w * 0.45;
    let cy = h * 0.5 + (rng.next_f32() - 0.5) * h * 0.45;
    let to_center = (cy - breach.y).atan2(cx - breach.x);
    let normal_angle = breach_sample.ny.atan2(breach_sample.nx);
    let mix_x = normal_angle.cos() * 0.45 + to_center.cos() * 0.55;
    let mix_y = normal_angle.sin() * 0.45 + to_center.sin() * 0.55;
    let root_angle = mix_y.atan2(mix_x) + rng.range(-0.32, 0.32);

    let diag = w.hypot(h);
    // 胶囊严格收敛在 w 的 45%~78%（掠边裂开，不斜穿吞没数字）；面板收敛在边缘内侧 24%~38%
    let max_reach = if is_compact {
        w * rng.range(0.48, 0.80) * (0.85 + 0.18 * power)
    } else {
        diag * rng.range(0.24, 0.39) * (0.85 + 0.20 * power)
    };

    #[allow(clippy::too_many_arguments)]
    fn grow_branch(
        polylines: &mut Vec<CrackPolyline>,
        start: Pt,
        angle: f32,
        length: f32,
        d_start: f32,
        d_span: f32,
        order: u8,
        w: f32,
        h: f32,
        is_compact: bool,
        power: f32,
        rng: &mut FastRng,
    ) {
        // 加密步数 + 缩短单步 + 微振幅锯齿，呈真实高频闪电微抖动而非硬折尺
        let step_count: usize = match order {
            0 => if is_compact { 12 } else { 20 },
            1 => if is_compact { 6 } else { 9 },
            _ => if is_compact { 4 } else { 5 },
        };
        let base_step = length / step_count as f32;
        let mut cur = start;
        let mut cur_angle = angle;
        let mut zigzag: f32 = if rng.next_f32() < 0.5 { 1.0 } else { -1.0 };

        let mut points = Vec::with_capacity(step_count + 1);
        let mut depths = Vec::with_capacity(step_count + 1);
        points.push(start);
        depths.push(clamp01(d_start));

        let mut child_spawns: Vec<(Pt, f32, f32, f32, f32, u8)> = Vec::new();

        for i in 0..step_count {
            let kink_mag = match order {
                0 => rng.range(0.14, 0.42),
                1 => rng.range(0.18, 0.50),
                _ => rng.range(0.22, 0.60),
            };
            if i > 0 {
                cur_angle += zigzag * kink_mag;
                if rng.next_f32() < 0.78 {
                    zigzag = -zigzag;
                }
            }
            let step_len = base_step * rng.range(0.68, 1.28);
            let nx = (cur.x + cur_angle.cos() * step_len).clamp(2.0, w - 2.0);
            let ny = (cur.y + cur_angle.sin() * step_len).clamp(2.0, h - 2.0);
            let next = Pt { x: nx, y: ny };

            let frac1 = (i + 1) as f32 / step_count as f32;
            let d1 = clamp01(d_start + d_span * frac1);
            points.push(next);
            depths.push(d1);

            if order == 0 && i >= 1 && i + 2 <= step_count {
                let spawn_chance = if is_compact { 0.34 } else { 0.42 };
                if rng.next_f32() < spawn_chance + power * 0.10 {
                    let side: f32 = if rng.next_f32() < 0.5 { 1.0 } else { -1.0 };
                    let fork_angle = cur_angle + side * rng.range(0.42, 0.96);
                    let fork_len = length * rng.range(0.24, 0.48) * (1.0 - frac1 * 0.35);
                    let fork_span = (1.0 - d1).min(d_span * rng.range(0.28, 0.48)).max(0.12);
                    child_spawns.push((next, fork_angle, fork_len, d1, fork_span, 1));
                }
            } else if order == 1 && i >= 1 && i + 2 <= step_count {
                let micro_chance = if is_compact { 0.24 } else { 0.34 };
                if rng.next_f32() < micro_chance + power * 0.08 {
                    let side: f32 = if rng.next_f32() < 0.5 { 1.0 } else { -1.0 };
                    let micro_angle = cur_angle + side * rng.range(0.45, 1.10);
                    let micro_len = length * rng.range(0.28, 0.52);
                    let micro_span = (1.0 - d1).min(d_span * 0.42).max(0.08);
                    child_spawns.push((next, micro_angle, micro_len, d1, micro_span, 2));
                }
            }

            if (next.x <= 2.2 || next.x >= w - 2.2 || next.y <= 2.2 || next.y >= h - 2.2) && i >= 2 {
                break;
            }
            cur = next;
        }

        if points.len() >= 2 {
            polylines.push(CrackPolyline {
                points,
                depths,
                order,
            });
        }
        for (sp, ang, len, ds, dsp, ord) in child_spawns {
            grow_branch(
                polylines, sp, ang, len, ds, dsp, ord, w, h, is_compact, power, rng,
            );
        }
    }

    grow_branch(
        &mut polylines, breach, root_angle, max_reach, 0.0, 0.92, 0, w, h, is_compact, power, rng,
    );

    let spur_count = if is_compact { 1 } else { 2 };
    for s in 0..spur_count {
        let side: f32 = if s % 2 == 0 { 1.0 } else { -1.0 };
        let spur_angle = root_angle + side * rng.range(0.55, 1.10);
        let spur_len = max_reach * rng.range(0.18, 0.34);
        grow_branch(
            &mut polylines, breach, spur_angle, spur_len, 0.02, 0.34, 1, w, h, is_compact, power,
            rng,
        );
    }

    // 纯净高能电光色板（剔除发脏暗紫/泥黄，保留冰青、电蓝、纯亮电金）
    const PALETTES: &[(Rgb, Rgb)] = &[
        ([103, 232, 249], [254, 240, 138]), // 冰电青 + 高亮雷金
        ([56, 189, 248], [186, 230, 253]),  // 极光电蓝 + 冰白蓝
        ([125, 211, 252], [253, 224, 71]),  // 澄澈天青 + 亮金
    ];
    let idx = ((rng.next_f32() * PALETTES.len() as f32) as usize).min(PALETTES.len() - 1);
    let (hue_rgb, accent_rgb) = PALETTES[idx];

    LightningCrackTree {
        breach,
        breach_u: ((breach_u % 1.0) + 1.0) % 1.0,
        polylines,
        hue_rgb,
        accent_rgb,
        age: 0.0,
        max_age: rng.range(0.15, 0.28),
        flicker_seed: rng.next_f32() * 100.0,
    }
}

fn pick_spread_breach_u(existing: &[LightningCrackTree], hint_u: f32, rng: &mut FastRng) -> f32 {
    if existing.is_empty() {
        return ((hint_u % 1.0) + 1.0) % 1.0;
    }
    let mut best_u = ((hint_u % 1.0) + 1.0) % 1.0;
    let mut best_min_dist = -1.0_f32;
    for attempt in 0..8 {
        let candidate = (hint_u + attempt as f32 / 8.0 + (rng.next_f32() - 0.5) * 0.08 + 1.0) % 1.0;
        let mut min_dist = 1.0_f32;
        for tree in existing {
            let raw = (candidate - tree.breach_u).abs();
            let cyclic = raw.min(1.0 - raw);
            if cyclic < min_dist {
                min_dist = cyclic;
            }
        }
        if min_dist > best_min_dist {
            best_min_dist = min_dist;
            best_u = candidate;
        }
    }
    best_u
}

/// 动画物理状态（临界阻尼弹簧 + 惯性角速度 + 微火花 + 500+ 瞬态裂纹闪电）
pub struct AuraSimState {
    pub smoothed_tps: f64,
    pub tps_velocity: f64,
    pub current_laps_per_sec: f32,
    pub smoothed_crack_level: f32,
    pub phase: f32,
    pub spark_budget: f32,
    pub crack_budget: f32,
    pub sparks: Vec<Spark>,
    pub crack_trees: Vec<LightningCrackTree>,
    pub profile: SpeedAuraProfile,
    pub rng: FastRng,
}

impl AuraSimState {
    pub fn new(seed: u64) -> Self {
        Self {
            smoothed_tps: 0.0,
            tps_velocity: 0.0,
            current_laps_per_sec: 0.0,
            smoothed_crack_level: 0.0,
            phase: 0.0,
            spark_budget: 0.0,
            crack_budget: 0.0,
            sparks: Vec::with_capacity(32),
            crack_trees: Vec::with_capacity(6),
            profile: compute_aura_profile(0.0),
            rng: FastRng::new(seed),
        }
    }

    /// 预置确定状态用于静态截图验收
    pub fn seed_for_snapshot(&mut self, tps: f64, phase: f32, w: f32, h: f32, r: f32) {
        self.smoothed_tps = tps;
        self.tps_velocity = 0.0;
        self.profile = compute_aura_profile(tps);
        self.current_laps_per_sec = self.profile.laps_per_sec;
        self.smoothed_crack_level = self.profile.lightning_power;
        self.phase = phase;
        self.sparks.clear();
        self.crack_trees.clear();

        if self.profile.lightning_power > 0.0 {
            let count = if w <= 96.0 { 2 } else { 3 };
            for i in 0..count {
                let u = (phase + i as f32 / count as f32 + 0.12) % 1.0;
                let mut tree = create_lightning_crack_tree(w, h, r, u, self.profile.lightning_power, &mut self.rng);
                tree.age = 0.055 + i as f32 * 0.015;
                self.crack_trees.push(tree);
            }
        }
    }

    /// 推进一步物理模拟，返回是否仍需继续保持动画帧（返回 false 时彻底停帧，0% CPU）
    pub fn step(&mut self, dt_raw: f32, target_tps: f64, w: f32, h: f32, r: f32) -> bool {
        let dt = dt_raw.clamp(0.001, 0.05);
        let dt64 = dt as f64;
        let target = if target_tps.is_finite() && target_tps > 0.0 {
            target_tps
        } else {
            0.0
        };

        // 临界阻尼弹簧平滑：加速迅捷自然，减速优雅滑行，绝不生硬跳变
        let omega = if target >= self.smoothed_tps { 3.6 } else { 2.15 };
        let diff = target - self.smoothed_tps;
        let spring_force = diff * omega * omega;
        let damping_force = self.tps_velocity * 2.0 * omega;
        self.tps_velocity += (spring_force - damping_force) * dt64;
        self.smoothed_tps = (self.smoothed_tps + self.tps_velocity * dt64).max(0.0);
        if target <= 0.4 && self.smoothed_tps < 0.45 && self.tps_velocity.abs() < 0.5 {
            self.smoothed_tps = 0.0;
            self.tps_velocity = 0.0;
        }

        self.profile = compute_aura_profile(self.smoothed_tps);
        let is_compact = w <= 96.0;
        // 展开面板周长约胶囊 5 倍，按 0.58× 温和换算圈速，保持与胶囊接近的从容巡航速度
        let target_laps = if is_compact {
            self.profile.laps_per_sec
        } else {
            self.profile.laps_per_sec * 0.58
        };
        self.current_laps_per_sec +=
            (target_laps - self.current_laps_per_sec) * (dt * 5.2).min(1.0);
        if self.profile.intensity == 0.0 && self.current_laps_per_sec < 0.015 {
            self.current_laps_per_sec = 0.0;
        }

        let crack_rate = if self.profile.lightning_power > self.smoothed_crack_level {
            5.0
        } else {
            3.2
        };
        self.smoothed_crack_level +=
            (self.profile.lightning_power - self.smoothed_crack_level) * (dt * crack_rate).min(1.0);
        if self.profile.lightning_power == 0.0 && self.smoothed_crack_level < 0.01 {
            self.smoothed_crack_level = 0.0;
        }

        if target <= 0.4
            && self.smoothed_tps <= 0.4
            && self.profile.intensity == 0.0
            && self.smoothed_crack_level == 0.0
            && self.sparks.is_empty()
            && self.crack_trees.is_empty()
        {
            return false;
        }

        self.phase = (self.phase + dt * self.current_laps_per_sec) % 1.0;
        let inset = if is_compact { 1.80 } else { 2.10 };

        // 活跃流光峰值点（按曲率等速映射定位，供火花与闪电击穿点锚定）
        let [a0, a1, _] = self.profile.track_alphas;
        let track_offsets = [0.0_f32, 0.5_f32];
        let track_alphas = [a0, a1];
        let mut active_heads = Vec::with_capacity(2);
        for (&off, &alpha) in track_offsets.iter().zip(track_alphas.iter()) {
            if alpha <= 0.01 {
                continue;
            }
            let peak_u = map_perceptual_u_to_arc_u(w, h, r, inset, self.phase + off);
            let s = sample_rounded_rect_perimeter(w, h, r, inset, peak_u);
            active_heads.push((peak_u, s));
        }

        // 1. 边缘飞溅微电火花
        if self.profile.spark_rate_per_sec > 0.0 && !active_heads.is_empty() {
            self.spark_budget += dt * self.profile.spark_rate_per_sec;
            let max_sparks = if is_compact { 14 } else { 32 };
            while self.spark_budget >= 1.0 {
                self.spark_budget -= 1.0;
                if self.sparks.len() >= max_sparks {
                    break;
                }
                let hi = ((self.rng.next_f32() * active_heads.len() as f32) as usize)
                    .min(active_heads.len() - 1);
                let host = active_heads[hi].1;
                let spd = (if is_compact { 16.0 } else { 30.0 })
                    + self.rng.next_f32() * (22.0 + self.profile.intensity * 46.0);
                let back = -(0.55 + self.rng.next_f32() * 0.65);
                let inward = 0.20 + self.rng.next_f32() * 0.65;
                let max_life = 0.18 + self.rng.next_f32() * 0.22;
                let rgb = if self.smoothed_crack_level > 0.05 {
                    const P: &[Rgb] = &[
                        [255, 255, 255],
                        [103, 232, 249],
                        [253, 224, 71],
                        [192, 132, 252],
                    ];
                    P[((self.rng.next_f32() * 4.0) as usize).min(3)]
                } else {
                    let p = [
                        [255, 255, 255],
                        self.profile.primary_rgb,
                        self.profile.secondary_rgb,
                    ];
                    p[((self.rng.next_f32() * 3.0) as usize).min(2)]
                };
                self.sparks.push(Spark {
                    x: host.x + host.nx * 1.1,
                    y: host.y + host.ny * 1.1,
                    vx: (host.tx * back + host.nx * inward) * spd,
                    vy: (host.ty * back + host.ny * inward) * spd,
                    life: max_life,
                    max_life,
                    size: if is_compact {
                        0.75 + self.rng.next_f32() * 0.65
                    } else {
                        0.95 + self.rng.next_f32() * 0.90
                    },
                    rgb,
                });
            }
        }

        let drag = 0.18_f32.powf(dt);
        self.sparks.retain_mut(|sp| {
            sp.life -= dt;
            if sp.life <= 0.0 {
                return false;
            }
            sp.x += sp.vx * dt;
            sp.y += sp.vy * dt;
            sp.vx *= drag;
            sp.vy *= drag;
            true
        });

        // 2. >= 500 tok/s 最高层级瞬态极细裂纹闪电（快速劈开、快速消散）
        if self.profile.lightning_power > 0.0 && self.profile.lightning_rate_per_sec > 0.0 {
            let max_concurrent = if is_compact { 3 } else { 4 };
            self.crack_budget += dt * self.profile.lightning_rate_per_sec;
            while self.crack_budget >= 1.0 {
                self.crack_budget -= 1.0;
                if self.crack_trees.len() >= max_concurrent {
                    break;
                }
                let host_u = if !active_heads.is_empty() {
                    let hi = ((self.rng.next_f32() * active_heads.len() as f32) as usize)
                        .min(active_heads.len() - 1);
                    active_heads[hi].0
                } else {
                    self.rng.next_f32()
                };
                let breach_u = pick_spread_breach_u(&self.crack_trees, host_u, &mut self.rng);
                let tree = create_lightning_crack_tree(
                    w,
                    h,
                    r,
                    breach_u,
                    self.profile.lightning_power,
                    &mut self.rng,
                );
                self.crack_trees.push(tree);
            }
        } else {
            self.crack_budget = 0.0;
        }

        self.crack_trees.retain_mut(|tree| {
            tree.age += dt;
            tree.age < tree.max_age
        });

        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_at_zero_tps_and_constant_width_across_speeds() {
        let idle = compute_aura_profile(0.0);
        assert_eq!(idle.intensity, 0.0);
        assert_eq!(idle.laps_per_sec, 0.0);
        assert_eq!(idle.track_alphas, [0.0, 0.0, 0.0]);
        assert_eq!(idle.lightning_power, 0.0);

        for tps in [20.0, 120.0, 350.0, 500.0, 800.0] {
            assert_eq!(compute_aura_profile(tps).width_scale, 1.0);
        }
    }

    #[test]
    fn continuous_smooth_transitions_and_500_threshold() {
        let p99 = compute_aura_profile(99.0);
        let p101 = compute_aura_profile(101.0);
        assert!((p101.laps_per_sec - p99.laps_per_sec).abs() < 0.05);
        assert!((p101.track_alphas[1] - p99.track_alphas[1]).abs() < 0.05);

        for below in [0.0, 80.0, 300.0, 499.9] {
            let p = compute_aura_profile(below);
            assert_eq!(p.lightning_power, 0.0);
            assert_eq!(p.lightning_max_bolts, 0);
        }

        let p500 = compute_aura_profile(500.0);
        let p750 = compute_aura_profile(750.0);
        assert!(p500.lightning_power > 0.0);
        assert!(p750.lightning_power > p500.lightning_power);
        assert!(p750.lightning_rate_per_sec > p500.lightning_rate_per_sec);
    }

    #[test]
    fn perimeter_is_strictly_concentric_with_pill_and_panel() {
        for &(w, h, r) in &[(48.0_f32, 176.0_f32, 24.0_f32), (400.0, 600.0, 14.0)] {
            let inset = 1.25;
            let start = sample_rounded_rect_perimeter(w, h, r, inset, 0.0);
            let end = sample_rounded_rect_perimeter(w, h, r, inset, 1.0);
            assert!((end.x - start.x).abs() < 1e-3);
            assert!((end.y - start.y).abs() < 1e-3);

            for i in 0..64 {
                let pt = sample_rounded_rect_perimeter(w, h, r, inset, i as f32 / 64.0);
                assert!((pt.nx.hypot(pt.ny) - 1.0).abs() < 1e-3);
                if (w - 48.0).abs() < 0.1 {
                    if pt.y <= 24.0 {
                        let dist = (pt.x - 24.0).hypot(pt.y - 24.0);
                        assert!((dist - (24.0 - inset)).abs() < 1e-2);
                    } else if pt.y >= 152.0 {
                        let dist = (pt.x - 24.0).hypot(pt.y - 152.0);
                        assert!((dist - (24.0 - inset)).abs() < 1e-2);
                    }
                }
            }
        }
    }

    #[test]
    fn transient_hairline_cracked_lightning_bounds_and_short_life() {
        let mut rng = FastRng::new(42);
        for &(w, h, r) in &[(48.0_f32, 176.0_f32, 24.0_f32), (400.0, 600.0, 14.0)] {
            let tree = create_lightning_crack_tree(w, h, r, 0.25, 0.8, &mut rng);
            assert!(tree.polylines.len() >= 2);
            assert!(tree.max_age >= 0.15 && tree.max_age <= 0.29);
            for pl in &tree.polylines {
                assert_eq!(pl.points.len(), pl.depths.len());
                for pt in &pl.points {
                    assert!(pt.x >= 1.5 && pt.x <= w - 1.5);
                    assert!(pt.y >= 1.5 && pt.y <= h - 1.5);
                }
            }
        }
    }

    #[test]
    fn high_speed_tracks_never_connect_head_to_tail() {
        for tps in [15.0, 90.0, 220.0, 340.0, 500.0, 680.0, 1200.0, 2000.0] {
            let p = compute_aura_profile(tps);
            assert_eq!(p.track_alphas[2], 0.0, "track 3 disabled to guarantee wide gaps");
            let active_tracks = if p.track_alphas[1] > 0.01 { 2.0 } else { 1.0 };
            let coverage = active_tracks * p.trail_fraction;
            assert!(
                coverage <= 0.58,
                "tps={tps} coverage={coverage} would crowd or connect head-to-tail"
            );
            if p.track_alphas[1] > 0.01 {
                let gap = 0.5 - p.trail_fraction;
                assert!(gap >= 0.22, "tps={tps} gap={gap} too narrow between opposing tracks");
            }
            assert!(p.laps_per_sec <= 1.20, "tps={tps} laps={} too frantic", p.laps_per_sec);
        }
    }

    #[test]
    fn curve_compensated_phase_is_monotonic_symmetric_and_calms_curves() {
        for &(w, h, r, inset) in &[(48.0_f32, 176.0_f32, 24.0_f32, 1.80_f32), (400.0, 600.0, 14.0, 2.10)] {
            let mut prev = -0.01_f32;
            for i in 0..64 {
                let u = i as f32 / 64.0;
                let a = map_perceptual_u_to_arc_u(w, h, r, inset, u);
                assert!(a >= prev, "mapping must be monotonically increasing");
                prev = a;

                // 180° 对称性保证两条相对轨道在弯道与直边间距恒等于 0.50
                let opp = map_perceptual_u_to_arc_u(w, h, r, inset, (u + 0.5) % 1.0);
                let diff = (opp - a).rem_euclid(1.0);
                assert!((diff - 0.5).abs() < 1e-3, "180-deg symmetry broken: diff={diff}");
            }
            // 胶囊顶部弯道 (u=0.0) 瞬时几何步进应慢于右侧直边中段 (u=0.25)
            if (w - 48.0).abs() < 0.1 {
                let du_curve = (map_perceptual_u_to_arc_u(w, h, r, inset, 0.02)
                    - map_perceptual_u_to_arc_u(w, h, r, inset, 0.0))
                .rem_euclid(1.0);
                let du_straight = (map_perceptual_u_to_arc_u(w, h, r, inset, 0.27)
                    - map_perceptual_u_to_arc_u(w, h, r, inset, 0.25))
                .rem_euclid(1.0);
                assert!(
                    du_curve < du_straight * 0.85,
                    "curve du={du_curve} should be gentler than straight du={du_straight}"
                );
            }
        }
    }

    #[test]
    fn spring_never_stalls_on_frame_1_from_zero() {
        let mut sim = AuraSimState::new(7);
        let alive = sim.step(0.004, 73.0, 48.0, 176.0, 24.0);
        assert!(alive, "frame 1 accelerating from 0 must keep rAF alive");
        for _ in 0..60 {
            assert!(sim.step(1.0 / 60.0, 73.0, 48.0, 176.0, 24.0));
        }
        assert!(sim.smoothed_tps > 55.0);
    }
}
