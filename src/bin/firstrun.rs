//! 首启动画：`firstrun::World::execute`。
//!
//! 「半影纪元」· 日食版 —— 一次完整的半影叙事。纯软件渲染：
//! 所有画面都由 egui painter 的代码图元逐帧画出（径向渐变三角扇、发光叠层线、
//! 拖尾粒子、三维圆环透视），不读位图、不用 WebView、不加载任何素材。
//!
//! 设计原则：每一幕都有一件"正在发生的事"（位移、遮蔽、扩散、坍缩），
//! 画面永远在朝一个方向走，绝不让一个静态构图靠正弦空转撑时长。
//! 六幕约 20 秒：
//!   ① 点火 0.25s——中心光核点燃放大，光辐呼吸，扫描线掠过，四角框线浮现；
//!   ② 横越 2.1s——暗影盘自右下切入，逐帧遮蔽光核，星野被透镜牵动；
//!   ③ 全食 5.7s——暗影盘正合，环形金边与日冕流苏点亮，全场压暗；
//!   ④ 扩散 6.1s——暗影盘退向左上露出新月，半影波逐圈外推、尘埃外漂，
//!      工程刻度线横竖各扫过一次；
//!   ⑤ 收束 10.1s——波、盘、光、尘同时向心坍缩，白点蓄势、爆闪；
//!   ⑥ 成形 12.3s——光粒落位成三维 Penumbra 环，转定一周，
//!      浮现 `Penumbra`，淡出归黑。
//!
//! 播放时机（ide_state 把关）：第一次启动自动播、以后不播；
//! `--first-run=force` 仅调试预览，不落盘“看过”标记；
//! `--intro-seek=秒` 仅调试跳时预览（从第 N 秒起播），同样不落盘。

use super::*;
use egui::{vec2, Mesh, Pos2, Rect, Shape, Stroke};

// ===== 时间轴（秒）=====
const T_IGNITE: f32 = 0.25; // 光核点火
const T_DISC_IN: f32 = 2.10; // 暗影盘自右下切入
const T_TOTALITY: f32 = 5.70; // 暗影盘正合，日冕点亮
const T_EXIT: f32 = 9.10; // 暗影盘退向左上、离开画面
const T_WAVE: f32 = 6.10; // 半影波第一圈出生
const T_GRID: f32 = 7.20; // 测量刻度线开始扫过
const T_GRID_END: f32 = 9.80;
const T_CONTRACT: f32 = 10.10; // 光影向心收束
const T_BURST: f32 = 12.30; // 白点爆炸
const T_FORM_END: f32 = 16.80; // 粒子落位成三维环
const T_TEXT: f32 = 17.20; // Penumbra 浮现
const T_FADE: f32 = 18.90; // 光芒淡出
const T_END: f32 = 20.60; // 归于黑暗

const TAU: f32 = std::f32::consts::TAU;

pub(crate) enum Outcome {
    Continue,
    Done,
}

// ===== 预生成的静态结构 =====

struct Star {
    x: f32,
    y: f32,
    r: f32,
    phase: f32,
    speed: f32,
    bright: f32,
}

/// 半影尘埃：收束前缓慢外漂的微粒。
struct Mote {
    ang: f32,
    r0: f32,
    speed: f32,
    spin: f32,
    phase: f32,
    size: f32,
    warm: bool,
}

struct Particle {
    u: f32,
    v: f32,
    delay: f32,
    burst: f32,
    size: f32,
    tint: f32,
}

pub(crate) struct World {
    started: Instant,
    /// `--intro-freeze`：调试定格在 seek 时刻，方便逐幕审画面。
    freeze: Option<f32>,
    stars: Vec<Star>,
    motes: Vec<Mote>,
    particles: Vec<Particle>,
}

impl World {
    pub(crate) fn new() -> Self {
        let mut rng = Rng::new(0x5EED_1A7E);

        let mut stars = Vec::with_capacity(300);
        for _ in 0..300 {
            stars.push(Star {
                x: rng.f(),
                y: rng.f(),
                r: 0.32 + rng.f() * 1.15,
                phase: rng.f() * TAU,
                speed: 0.15 + rng.f() * 1.7,
                bright: 0.10 + rng.f() * 0.9,
            });
        }

        let mut motes = Vec::with_capacity(110);
        for _ in 0..110 {
            motes.push(Mote {
                ang: rng.f() * TAU,
                r0: rng.f(),
                speed: 0.55 + rng.f() * 1.1,
                spin: (rng.f() - 0.5) * 0.05,
                phase: rng.f() * TAU,
                size: 0.7 + rng.f() * 1.5,
                warm: rng.f() < 0.45,
            });
        }

        let mut particles = Vec::with_capacity(560);
        for _ in 0..560 {
            particles.push(Particle {
                u: rng.f() * TAU,
                v: rng.f() * TAU,
                delay: rng.f() * 0.30,
                burst: 0.5 + rng.f() * 0.95,
                size: 0.65 + rng.f() * 1.55,
                tint: rng.f(),
            });
        }

        // `--intro-seek=秒`：调试预览用，从第 N 秒起播，不改任何落盘行为。
        let seek: f32 = env::args()
            .find_map(|a| a.strip_prefix("--intro-seek=").map(|s| s.parse::<f32>().unwrap_or(0.0)))
            .unwrap_or(0.0)
            .clamp(0.0, T_END);
        let freeze = env::args().any(|a| a == "--intro-freeze").then_some(seek);

        Self {
            started: Instant::now() - Duration::from_secs_f32(seek),
            freeze,
            stars,
            motes,
            particles,
        }
    }

    pub(crate) fn execute(&mut self, _app: &mut IdeApp, ctx: &egui::Context) -> Outcome {
        let t = match self.freeze {
            Some(v) => v,
            None => self.started.elapsed().as_secs_f32(),
        };
        if t >= T_END {
            return Outcome::Done;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            return Outcome::Done;
        }

        let screen = ctx.content_rect();
        if screen.width() < 8.0 || screen.height() < 8.0 {
            ctx.request_repaint_after(Duration::from_millis(16));
            return Outcome::Continue;
        }
        let scale = screen.height().min(screen.width()) / 900.0;
        let unit = scale * 620.0; // 场景基准半径（px）
        let center = Pos2::new(
            screen.left() + screen.width() * 0.50,
            screen.top() + screen.height() * 0.47,
        );

        // 暗影盘路径：右下切入 → 正合 → 退向左上；遮蔽度由真实几何推出。
        let disc_r = 0.152 * unit;
        let light_r = 0.082 * unit;
        let disc_pos = if t < T_TOTALITY {
            let f = ease_in_out_cubic(smoothstep(T_DISC_IN, T_TOTALITY, t));
            Pos2::new(center.x + 0.80 * unit, center.y + 0.58 * unit).lerp(center, f)
        } else {
            let f = ease_in_out_cubic(smoothstep(T_TOTALITY, T_EXIT, t));
            center.lerp(
                Pos2::new(center.x - 0.95 * unit, center.y - 0.62 * unit),
                f,
            )
        };
        let cover = (1.0 - (disc_pos - center).length() / (disc_r + light_r)).clamp(0.0, 1.0);
        let contract = smoothstep(T_CONTRACT, T_BURST, t);

        let mut skip = false;
        egui::Area::new(egui::Id::unique("firstrun_world"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let rect = ui.max_rect();
                let _ = ui.interact(rect, egui::Id::unique("firstrun_block"), egui::Sense::click());
                let p = ui.painter().clone();

                draw_background(&p, rect, &self.stars, center, unit, (t, cover, contract));
                draw_frame_marks(&p, rect, t, contract);

                if t < T_BURST {
                    draw_eclipse(
                        &p,
                        center,
                        unit,
                        t,
                        cover,
                        contract,
                        disc_pos,
                        disc_r,
                        light_r,
                    );
                    draw_waves(&p, center, unit, t, contract);
                    draw_motes(&p, center, unit, t, &self.motes, cover, contract);
                    draw_grid_sweep(&p, rect, t, unit, contract);
                    if contract > 0.01 {
                        draw_white_point(&p, center, unit, t);
                    }
                } else {
                    draw_finale(&p, &self.particles, center, unit, t);
                }

                let fade = smoothstep(T_FADE, T_END, t);
                draw_wordmark(&p, center, scale, t, fade);

                // 跳过入口：很轻，1.2s 后才出现。
                if t > 1.2 && t < T_FADE {
                    let skip_rect = Rect::from_min_size(
                        Pos2::new(rect.right() - 122.0, rect.top() + 28.0),
                        vec2(90.0, 27.0),
                    );
                    if ui
                        .put(
                            skip_rect,
                            egui::Button::new(
                                RichText::new("Esc 跳过")
                                    .size(10.0)
                                    .color(Color32::from_rgba_unmultiplied(182, 194, 210, 115)),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(egui::Stroke::new(
                                1.0,
                                Color32::from_rgba_unmultiplied(82, 98, 118, 46),
                            )),
                        )
                        .clicked()
                    {
                        skip = true;
                    }
                }

                // 爆炸瞬间的白闪。
                let flash = (1.0 - ((t - T_BURST).abs() / 0.28)).clamp(0.0, 1.0);
                if t > T_BURST - 0.28 && t < T_BURST + 0.30 && flash > 0.0 {
                    p.rect_filled(
                        rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(255, 252, 244, (52.0 * flash) as u8),
                    );
                }

                // 收尾黑幕。
                if fade > 0.0 {
                    p.rect_filled(
                        rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(
                            0,
                            0,
                            0,
                            (255.0 * ease_in_cubic(fade)) as u8,
                        ),
                    );
                }
            });

        if skip {
            return Outcome::Done;
        }
        ctx.request_repaint_after(Duration::from_millis(if self.freeze.is_some() {
            200
        } else {
            16
        }));
        Outcome::Continue
    }
}

// ===== 背景：深空星野（缓慢平移 + 透镜牵动） + 星云薄雾 =====

fn draw_background(
    p: &egui::Painter,
    rect: Rect,
    stars: &[Star],
    center: Pos2,
    unit: f32,
    // 时间、遮蔽度、收束度三个量总是一起走，打成一包省得参数表过长。
    (t, cover, contract): (f32, f32, f32),
) {
    p.rect_filled(rect, 0.0, Color32::from_rgb(3, 4, 10));

    // 星云薄雾：三团极低透明度的径向渐变，缓慢漂移。
    let nebula = [
        (0.22_f32, 0.30_f32, 150.0_f32, (30_u8, 52_u8, 110_u8), 13_u8),
        (0.78, 0.34, 175.0, (84, 34, 60), 11),
        (0.52, 0.78, 200.0, (44, 40, 96), 10),
    ];
    let t_drift = t.min(T_CONTRACT);
    for (fx, fy, r, col, alpha) in nebula {
        let drift = 0.020 * (t_drift * 0.12 + fx * 8.0).sin();
        let pos = Pos2::new(
            rect.left() + (fx + drift) * rect.width(),
            rect.top() + (fy - drift) * rect.height(),
        );
        radial_glow(
            p,
            pos,
            r * unit / 620.0,
            Color32::from_rgba_unmultiplied(col.0, col.1, col.2, alpha),
            Color32::TRANSPARENT,
        );
    }

    // 星野整体缓慢平移（视差：越亮的星走得越快），收束期被向心吸走。
    let star_alpha = smoothstep(0.0, 1.3, t) * (1.0 - 0.30 * cover) * (1.0 - 0.60 * ease_in_quart(contract));
    if star_alpha <= 0.01 {
        return;
    }
    let lens = 0.55 * rect.height().min(rect.width());
    let warp = 0.55 + 1.10 * cover + 3.40 * contract;
    for s in stars {
        let twinkle = 0.42 + 0.58 * (t * s.speed + s.phase).sin().abs();
        let x = (s.x - 0.0045 * t_drift * s.speed).rem_euclid(1.0);
        let y = (s.y - 0.0022 * t_drift * s.speed).rem_euclid(1.0);
        let raw = Pos2::new(
            rect.left() + x * rect.width(),
            rect.top() + y * rect.height(),
        );
        // 引力透镜：光核附近的星点被弯成弧、轻微拉开。
        let pos = lens_warp(center, raw, lens, warp * (0.6 + 0.5 * s.bright));
        let a = (255.0 * s.bright * twinkle * star_alpha) as u8;
        p.circle_filled(
            pos,
            s.r * (1.0 - 0.5 * contract),
            Color32::from_rgba_unmultiplied(192, 222, 255, a),
        );
    }
}

/// 透镜弯曲：把光核附近的点沿切向扭一点、径向推一点。
fn lens_warp(core: Pos2, pos: Pos2, lens: f32, k: f32) -> Pos2 {
    let d = pos - core;
    let dist = d.length();
    if dist < 6.0 || dist > lens {
        return pos;
    }
    let w = (1.0 - dist / lens).max(0.0);
    let ang = d.y.atan2(d.x) + w * w * k;
    let nd = dist * (1.0 + 0.16 * w * w);
    core + vec2(ang.cos() * nd, ang.sin() * nd)
}

// ===== 四角框线（工程取景） + 开场扫描线 =====

fn draw_frame_marks(p: &egui::Painter, rect: Rect, t: f32, contract: f32) {
    let a = smoothstep(0.7, 1.7, t) * (1.0 - contract);
    if a > 0.01 {
        let inset = 26.0;
        let arm = 34.0;
        let line = Color32::from_rgba_unmultiplied(96, 118, 152, (52.0 * a) as u8);
        let tick = Color32::from_rgba_unmultiplied(96, 118, 152, (34.0 * a) as u8);
        let corners = [
            (rect.left() + inset, rect.top() + inset, 1.0f32, 1.0f32),
            (rect.right() - inset, rect.top() + inset, -1.0, 1.0),
            (rect.left() + inset, rect.bottom() - inset, 1.0, -1.0),
            (rect.right() - inset, rect.bottom() - inset, -1.0, -1.0),
        ];
        for (x, y, sx, sy) in corners {
            let c0 = Pos2::new(x, y);
            p.line_segment([c0, Pos2::new(x + arm * sx, y)], Stroke::new(1.2, line));
            p.line_segment([c0, Pos2::new(x, y + arm * sy)], Stroke::new(1.2, line));
            for k in 1..=3 {
                let d = arm * k as f32 / 4.0;
                p.line_segment(
                    [Pos2::new(x + d * sx, y), Pos2::new(x + d * sx, y + 4.5 * sy)],
                    Stroke::new(1.0, tick),
                );
                p.line_segment(
                    [Pos2::new(x, y + d * sy), Pos2::new(x + 4.5 * sx, y + d * sy)],
                    Stroke::new(1.0, tick),
                );
            }
        }
    }

    // 开场扫描线：自上而下掠过一次，带渐隐拖尾，只属于第一幕。
    if t > 0.35 && t < 2.1 {
        let sa = 1.0 - smoothstep(1.25, 2.05, t);
        if sa > 0.01 {
            let f = ease_out_cubic(smoothstep(0.35, 1.7, t));
            let y = rect.top() + rect.height() * (0.05 + 0.56 * f);
            p.line_segment(
                [Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)],
                Stroke::new(0.8, Color32::from_rgba_unmultiplied(150, 196, 255, (64.0 * sa) as u8)),
            );
            for i in 1..=4 {
                let ty = y - i as f32 * 5.0;
                let ta = (sa * 20.0 * (1.0 - i as f32 / 5.0)) as u8;
                p.line_segment(
                    [Pos2::new(rect.left(), ty), Pos2::new(rect.right(), ty)],
                    Stroke::new(0.7, Color32::from_rgba_unmultiplied(150, 196, 255, ta)),
                );
            }
        }
    }
}

// ===== 日食主戏：光核 + 光辐 + 暗影盘 + 环缘 + 日冕 =====

#[allow(clippy::too_many_arguments)]
fn draw_eclipse(
    p: &egui::Painter,
    center: Pos2,
    unit: f32,
    t: f32,
    cover: f32,
    contract: f32,
    disc_pos: Pos2,
    disc_r: f32,
    light_r: f32,
) {
    let ignite = smoothstep(T_IGNITE, T_IGNITE + 0.95, t);
    if ignite <= 0.01 {
        return;
    }
    let dim = 1.0 - 0.35 * cover;
    let pulse = 0.5 + 0.5 * (t * 2.3).sin();

    // 光辐：12 道细长光束缓慢转动、长度呼吸，收束期回缩。
    let ray_a = 26.0 * dim * (0.55 + 0.45 * pulse) * (1.0 - 0.8 * contract) * ignite;
    for i in 0..12 {
        let ang = i as f32 / 12.0 * TAU + t * 0.10;
        let breathe = 0.72 + 0.28 * (t * 0.9 + i as f32 * 1.7).sin();
        let len = (0.30 + 0.16 * ((i as f32 * 2.1).sin() * 0.5 + 0.5))
            * unit
            * breathe
            * (1.0 - 0.75 * contract);
        let dir = vec2(ang.cos(), ang.sin());
        let base = light_r * 1.15;
        for k in 0..3 {
            let f0 = k as f32 / 3.0;
            let f1 = (k as f32 + 1.0) / 3.0;
            let p0 = center + dir * (base + len * f0);
            let p1 = center + dir * (base + len * f1);
            let a = (ray_a * (1.0 - f0) * (1.0 - f0)) as u8;
            p.line_segment(
                [p0, p1],
                Stroke::new(
                    2.2 * unit / 620.0,
                    Color32::from_rgba_unmultiplied(255, 214, 160, a / 3),
                ),
            );
            p.line_segment(
                [p0, p1],
                Stroke::new(
                    0.7 * unit / 620.0,
                    Color32::from_rgba_unmultiplied(255, 226, 180, a),
                ),
            );
        }
    }

    // 光核：软边亮球 + 炽白芯 + 分层暖辉。
    let lr = light_r * (0.92 + 0.10 * pulse) * (0.35 + 0.65 * ignite);
    for (mult, alpha) in [(4.2f32, 14.0f32), (2.8, 22.0), (1.9, 36.0), (1.3, 60.0)] {
        radial_glow(
            p,
            center,
            lr * mult * (0.95 + 0.10 * pulse),
            Color32::from_rgba_unmultiplied(
                255,
                196,
                120,
                (alpha * dim * ignite * (1.0 - 0.55 * contract)) as u8,
            ),
            Color32::TRANSPARENT,
        );
    }
    radial_glow(
        p,
        center,
        lr * 1.18,
        Color32::from_rgba_unmultiplied(255, 252, 240, (255.0 * dim * ignite) as u8),
        Color32::from_rgba_unmultiplied(255, 226, 176, (36.0 * dim * ignite) as u8),
    );
    p.circle_filled(
        center,
        lr * 0.42,
        Color32::from_rgba_unmultiplied(255, 254, 248, (255.0 * dim * ignite) as u8),
    );

    // 暗影盘：遮在光核之上，从右下横越到左上。
    if t > T_DISC_IN - 0.1 && t < T_EXIT + 0.2 {
        let corona = smoothstep(0.60, 0.96, cover);
        // 盘外暖晕（画在盘之下）：让暗影轮廓在星野中读得出来。
        radial_glow(
            p,
            disc_pos,
            disc_r * 2.3,
            Color32::from_rgba_unmultiplied(255, 196, 128, (10.0 + 16.0 * corona) as u8),
            Color32::TRANSPARENT,
        );
        p.circle_filled(disc_pos, disc_r, Color32::from_rgba_unmultiplied(10, 11, 20, 255));
        // 盘面：极淡的深紫红晕，避免死黑一块。
        radial_glow(
            p,
            disc_pos + vec2(-disc_r * 0.16, -disc_r * 0.16),
            disc_r * 1.02,
            Color32::from_rgba_unmultiplied(22, 16, 32, 16),
            Color32::TRANSPARENT,
        );

        // 环缘：朝光源一侧更亮（背光轮廓）；正合时整圈点亮。
        let to_light = center - disc_pos;
        let base_ang = to_light.y.atan2(to_light.x);
        let uniform = smoothstep(0.86, 0.97, cover);
        let rim_total = (70.0 + 170.0 * cover * cover) * ignite;
        p.circle_stroke(
            disc_pos,
            disc_r,
            Stroke::new(
                2.6 * unit / 620.0,
                Color32::from_rgba_unmultiplied(255, 190, 120, (rim_total * 0.22) as u8),
            ),
        );
        p.circle_stroke(
            disc_pos,
            disc_r,
            Stroke::new(
                1.0 * unit / 620.0,
                Color32::from_rgba_unmultiplied(255, 214, 158, (rim_total * 0.55) as u8),
            ),
        );
        let segs = 40;
        for i in 0..segs {
            let a0 = base_ang - 1.25 + 2.5 * i as f32 / segs as f32;
            let a1 = base_ang - 1.25 + 2.5 * (i as f32 + 1.0) / segs as f32;
            let da = ((a0 + a1) * 0.5 - base_ang).abs();
            let w = (1.0 - da / 1.35).max(0.0).powi(2) * (1.0 - uniform) + uniform;
            let a = ((36.0 + 150.0 * cover) * w * ignite) as u8;
            if a < 2 {
                continue;
            }
            let q = |ang: f32| disc_pos + vec2(ang.cos(), ang.sin()) * disc_r;
            p.line_segment(
                [q(a0), q(a1)],
                Stroke::new(
                    1.6 * unit / 620.0,
                    hot_color(0.55 + 0.30 * w, a),
                ),
            );
        }

        // 日冕：接近正合时点亮，14 道流苏向外吹。
        if corona > 0.01 {
            for i in 0..14 {
                let ang = i as f32 / 14.0 * TAU
                    + t * 0.055
                    + (i as f32 * 2.3).sin() * 0.06;
                let flick = 0.55 + 0.45 * (t * 1.3 + i as f32 * 2.7).sin().abs();
                let len = disc_r
                    * (1.15 + 1.15 * ((i as f32 * 1.7).sin() * 0.5 + 0.5))
                    * (0.75 + 0.5 * corona)
                    * flick;
                let dir = vec2(ang.cos(), ang.sin());
                for k in 0..3 {
                    let f0 = k as f32 / 3.0;
                    let f1 = (k as f32 + 1.0) / 3.0;
                    let p0 = disc_pos + dir * (disc_r * 1.02 + len * f0);
                    let p1 = disc_pos + dir * (disc_r * 1.02 + len * f1);
                    let a = ((70.0 * corona) * (1.0 - f0) * (1.0 - f0)) as u8;
                    p.line_segment(
                        [p0, p1],
                        Stroke::new(
                            2.0 * unit / 620.0,
                            Color32::from_rgba_unmultiplied(255, 198, 132, a / 3),
                        ),
                    );
                    p.line_segment(
                        [p0, p1],
                        Stroke::new(
                            0.65 * unit / 620.0,
                            Color32::from_rgba_unmultiplied(255, 222, 176, a),
                        ),
                    );
                }
            }
        }
    }
}

// ===== 半影波：逐圈外推的椭圆波前 =====

fn draw_waves(p: &egui::Painter, center: Pos2, unit: f32, t: f32, contract: f32) {
    const WAVE_LIFE: f32 = 3.4;
    for i in 0..5 {
        let age = t - (T_WAVE + i as f32 * 0.72);
        if age <= 0.0 || age >= WAVE_LIFE {
            continue;
        }
        let e = ease_out_cubic(age / WAVE_LIFE);
        let r = (0.05 + 0.86 * e) * unit * (1.0 - 0.92 * contract);
        // 收束期波前被向心抽回，反而提亮——坍缩要看得见“力道”。
        let a = ((1.0 - age / WAVE_LIFE).powi(2) * 46.0 * (1.0 + 1.6 * contract)) as u8;
        if a < 2 {
            continue;
        }
        let wob = 1.0 + 0.018 * (t * 0.9 + i as f32).sin();
        for (scale, alpha_mult, width) in [(1.0f32, 1.0f32, 1.0f32), (0.64, 0.45, 0.7)] {
            let rr = r * scale * wob;
            let pts: Vec<Pos2> = (0..=90)
                .map(|k| {
                    let ang = k as f32 / 90.0 * TAU;
                    Pos2::new(
                        center.x + ang.cos() * rr,
                        center.y + ang.sin() * rr * 0.86,
                    )
                })
                .collect();
            let col = Color32::from_rgba_unmultiplied(255, 200, 140, (a as f32 * alpha_mult) as u8);
            p.add(Shape::line(
                pts.clone(),
                Stroke::new(3.6 * width * unit / 620.0, col.gamma_multiply(0.18)),
            ));
            p.add(Shape::line(pts, Stroke::new(0.85 * width * unit / 620.0, col)));
        }
    }
}

// ===== 半影尘埃：缓慢外漂的微粒 =====

fn draw_motes(
    p: &egui::Painter,
    center: Pos2,
    unit: f32,
    t: f32,
    motes: &[Mote],
    cover: f32,
    contract: f32,
) {
    for m in motes {
        let r = (m.r0 + 0.030 * t * m.speed).rem_euclid(1.15) * unit * (1.0 - 0.88 * contract);
        let ang = m.ang + t * m.spin;
        let pos = center + vec2(ang.cos(), ang.sin()) * r;
        let tw = 0.35 + 0.65 * (t * (1.1 + m.speed) + m.phase).sin().abs();
        let fall = (1.0 - r / (1.15 * unit)).max(0.0);
        let a = (tw * fall * 66.0 * (1.0 - 0.4 * cover) * (1.0 + 1.8 * contract)) as u8;
        if a < 3 {
            continue;
        }
        let col = if m.warm {
            (255, 206, 150)
        } else {
            (150, 205, 255)
        };
        p.circle_filled(
            pos,
            m.size * unit / 620.0 * (1.0 - 0.4 * contract),
            Color32::from_rgba_unmultiplied(col.0, col.1, col.2, a),
        );
    }
}

// ===== 工程刻度：横竖各扫过一次的测量线 =====

fn draw_grid_sweep(p: &egui::Painter, rect: Rect, t: f32, unit: f32, contract: f32) {
    if t < T_GRID {
        return;
    }
    let a = (1.0 - contract) * (1.0 - smoothstep(T_GRID_END, T_GRID_END + 0.7, t));
    if a <= 0.01 {
        return;
    }
    let line_col = Color32::from_rgba_unmultiplied(96, 132, 178, (30.0 * a) as u8);
    let tick_col = Color32::from_rgba_unmultiplied(96, 132, 178, (26.0 * a) as u8);
    let step = 22.0 * unit / 620.0 + 8.0;

    // 竖向测量线：左 → 右，带拖尾与刻度。
    let fx = smoothstep(T_GRID, T_GRID_END, t);
    let x = rect.left() + rect.width() * (0.04 + 0.92 * fx);
    p.line_segment(
        [Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())],
        Stroke::new(0.7, line_col),
    );
    for i in 1..=5 {
        let tx = x - i as f32 * 11.0;
        let ta = (a * 14.0 * (1.0 - i as f32 / 6.0)) as u8;
        p.line_segment(
            [Pos2::new(tx, rect.top()), Pos2::new(tx, rect.bottom())],
            Stroke::new(0.7, Color32::from_rgba_unmultiplied(96, 132, 178, ta)),
        );
    }
    let rows = (rect.height() / step) as i32 + 1;
    for k in 0..rows {
        let y = rect.top() + k as f32 * step;
        let len = if k % 5 == 0 { 9.0 } else { 4.5 };
        p.line_segment(
            [Pos2::new(x, y), Pos2::new(x - len, y)],
            Stroke::new(1.0, tick_col),
        );
    }

    // 横向测量线：上 → 下，慢半拍。
    let fy = smoothstep(T_GRID + 0.4, T_GRID_END + 0.4, t);
    let y2 = rect.top() + rect.height() * (0.06 + 0.88 * fy);
    p.line_segment(
        [Pos2::new(rect.left(), y2), Pos2::new(rect.right(), y2)],
        Stroke::new(0.7, line_col),
    );
    let cols = (rect.width() / step) as i32 + 1;
    for k in 0..cols {
        let x2 = rect.left() + k as f32 * step;
        let len = if k % 5 == 0 { 9.0 } else { 4.5 };
        p.line_segment(
            [Pos2::new(x2, y2), Pos2::new(x2, y2 - len)],
            Stroke::new(1.0, tick_col),
        );
    }
}

// ===== 收束末端白点 =====

fn draw_white_point(p: &egui::Painter, center: Pos2, unit: f32, t: f32) {
    let e = smoothstep(T_CONTRACT + 0.6, T_BURST, t);
    let r = (1.1 + 5.2 * e) * unit / 620.0;
    for mult in [5.5, 3.0, 1.6] {
        radial_glow(
            p,
            center,
            r * mult,
            Color32::from_rgba_unmultiplied(255, 252, 244, (26.0 / mult * (0.4 + e)) as u8),
            Color32::TRANSPARENT,
        );
    }
    p.circle_filled(
        center,
        r,
        Color32::from_rgba_unmultiplied(255, 255, 255, (200.0 + 55.0 * e) as u8),
    );
}

// ===== 高潮：白点爆炸 → 三维 Penumbra 环状标志 =====

fn draw_finale(p: &egui::Painter, particles: &[Particle], center: Pos2, unit: f32, t: f32) {
    let tau = t - T_BURST;

    // 爆炸闪光。
    let flash = (1.0 - (tau / 0.45).clamp(0.0, 1.0)).powi(2);
    if flash > 0.01 {
        radial_glow(
            p,
            center,
            320.0 * unit / 620.0 * (1.0 - flash * 0.4),
            Color32::from_rgba_unmultiplied(255, 250, 238, (70.0 * flash) as u8),
            Color32::TRANSPARENT,
        );
    }

    // 环旋转一圈后定格（rot: 0 → TAU，ease-in-out）。
    let form_end = T_FORM_END - T_BURST;
    let form = smoothstep(1.35, 3.8, tau);
    let rot = TAU * ease_in_out_cubic(smoothstep(1.7, form_end - 0.15, tau));
    let settle = smoothstep(3.1, form_end, tau);

    // 环骨架：粒子落位后渐显。
    if form > 0.10 {
        radial_glow(
            p,
            center,
            230.0 * unit / 620.0,
            Color32::from_rgba_unmultiplied(255, 186, 104, (7.0 * settle) as u8),
            Color32::TRANSPARENT,
        );
        // 环心压暗：避免暖辉在“洞”里糊成一团。
        radial_glow(
            p,
            center,
            0.24 * unit,
            Color32::from_rgba_unmultiplied(0, 0, 0, 110),
            Color32::TRANSPARENT,
        );
        for v in [0.0_f32, std::f32::consts::PI] {
            let pts: Vec<Pos2> = (0..150)
                .map(|k| torus_point(k as f32 / 149.0 * TAU, v, rot, center, unit))
                .collect();
            p.add(Shape::line(
                pts,
                Stroke::new(
                    (1.0 + 1.3 * settle) * unit / 620.0,
                    Color32::from_rgba_unmultiplied(255, 198, 118, (30.0 * settle) as u8),
                ),
            ));
        }
    }

    // 光粒：慢动作绽放（螺旋外涌 + 拖尾）→ 落到三维环上。
    for part in particles {
        let stag = smoothstep(1.25 + part.delay * 0.8, 3.9, tau);
        let target = torus_point(part.u, part.v, rot, center, unit);
        let burst = burst_pos(part, tau, center, unit);
        let pos = burst.lerp(target, stag);

        let col = mix_color(
            Color32::from_rgb(122, 212, 255),
            Color32::from_rgb(255, 192, 100),
            part.tint,
        );
        // 拖尾：沿运动轨迹采 3 点渐隐。
        for back in 1..=3 {
            let t2 = tau - back as f32 * 0.055;
            let q = burst_pos(part, t2, center, unit)
                .lerp(target, smoothstep(1.25 + part.delay * 0.8, 3.9, t2));
            let ta = ((95.0 + 110.0 * stag) * (1.0 - back as f32 / 4.2)) as u8;
            p.line_segment(
                [q, pos],
                Stroke::new(
                    0.7 * unit / 620.0,
                    Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), ta),
                ),
            );
        }
        // 落位后轻微闪烁，保持“活着”。
        let shimmer = 0.82 + 0.18 * (part.u * 7.0 + t * 1.2).sin();
        let a = ((110.0 + 120.0 * stag) * shimmer) as u8;
        // 柔光晕 + 亮芯，光粒才有“火花感”。
        p.circle_filled(
            pos,
            part.size * unit / 620.0 * (2.1 + 0.9 * stag),
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), a / 4),
        );
        p.circle_filled(
            pos,
            part.size * unit / 620.0 * (0.75 + 0.55 * stag),
            Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), a),
        );
    }

    // 定格后的柔和稳定光。
    if settle > 0.01 {
        radial_glow(
            p,
            center,
            170.0 * unit / 620.0,
            Color32::from_rgba_unmultiplied(255, 206, 130, (5.0 * settle) as u8),
            Color32::TRANSPARENT,
        );
    }
}

/// 爆炸慢动作：螺旋外涌 + 减速。
fn burst_pos(part: &Particle, tau: f32, center: Pos2, unit: f32) -> Pos2 {
    let e = ease_out_cubic((tau / 1.6).clamp(0.0, 1.0));
    let ang = part.u + part.v * 0.30 + tau * 0.22;
    let dist = e * part.burst * 0.42 * unit;
    let swirl = vec2(-ang.sin(), ang.cos()) * dist * 0.24 * (part.tint - 0.5) * 2.0;
    center + vec2(ang.cos(), ang.sin()) * dist + swirl
}

/// 三维圆环面：绕竖轴旋转 + 俯视透视。Penumbra 环状标志。
fn torus_point(u: f32, v: f32, rot: f32, center: Pos2, unit: f32) -> Pos2 {
    let major = 0.265 * unit;
    let minor = 0.068 * unit;
    let x = (major + minor * v.cos()) * u.cos();
    let y = (major + minor * v.cos()) * u.sin();
    let z = minor * v.sin();

    // 绕竖轴（画面 y）旋转。
    let (x2, z2) = (x * rot.cos() - z * rot.sin(), x * rot.sin() + z * rot.cos());
    // 俯视一点。
    let tilt = 0.55_f32;
    let y2 = y * tilt.cos() - z2 * tilt.sin();
    let z3 = y * tilt.sin() + z2 * tilt.cos();
    let persp = 1.0 / (1.0 + z3 / unit.max(1.0));
    center + vec2(x2 * persp, y2 * persp)
}

// ===== 落款文字 =====

fn draw_wordmark(p: &egui::Painter, center: Pos2, scale: f32, t: f32, fade: f32) {
    let a = smoothstep(T_TEXT, T_TEXT + 1.3, t) * (1.0 - fade);
    if a <= 0.004 {
        return;
    }
    let y = center.y + 218.0 * scale;
    // 字距拉开：逐字画，纤细优雅。
    let word = "Penumbra";
    let font = FontId::proportional(44.0 * scale);
    let tracking = 10.0 * scale;
    let chars: Vec<char> = word.chars().collect();
    let mut widths = Vec::with_capacity(chars.len());
    let mut total = 0.0f32;
    for ch in &chars {
        let galley = p.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE);
        widths.push(galley.size().x);
        total += galley.size().x;
    }
    total += tracking * chars.len().saturating_sub(1) as f32;
    let mut x = center.x - total * 0.5;
    for (i, ch) in chars.iter().enumerate() {
        let galley = p.layout_no_wrap(ch.to_string(), font.clone(), Color32::WHITE);
        let pos = Pos2::new(x, y - galley.size().y * 0.5);
        // 主字 + 一层极淡辉光。
        p.galley(
            pos,
            galley.clone(),
            Color32::from_rgba_unmultiplied(255, 240, 214, (26.0 * a) as u8),
        );
        p.galley(
            pos,
            galley,
            Color32::from_rgba_unmultiplied(238, 244, 250, (232.0 * a) as u8),
        );
        x += widths[i] + tracking;
    }
}

// ===== 图元工具 =====

/// 径向渐变圆（三角扇网格），做辉光/星云的柔和过渡。
fn radial_glow(p: &egui::Painter, center: Pos2, radius: f32, inner: Color32, outer: Color32) {
    if radius <= 0.6 || (inner.a() == 0 && outer.a() == 0) {
        return;
    }
    let segs = 44;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(segs + 1);
    mesh.indices.reserve(segs * 3);
    mesh.colored_vertex(center, inner);
    for i in 0..=segs {
        let a = i as f32 / segs as f32 * TAU;
        mesh.colored_vertex(center + vec2(a.cos(), a.sin()) * radius, outer);
    }
    for i in 0..segs as u32 {
        mesh.add_triangle(0, 1 + i, 2 + i);
    }
    p.add(Shape::mesh(mesh));
}

/// 暗红 → 炽金 → 冷蓝白 的连续色带。
fn hot_color(mix: f32, alpha: u8) -> Color32 {
    let (r, g, b) = if mix < 0.5 {
        let f = mix * 2.0;
        (lerp_u8(168, 246, f), lerp_u8(24, 128, f), lerp_u8(18, 38, f))
    } else {
        let f = (mix - 0.5) * 2.0;
        (lerp_u8(246, 158, f), lerp_u8(128, 216, f), lerp_u8(38, 255, f))
    };
    Color32::from_rgba_unmultiplied(r, g, b, alpha)
}

fn mix_color(a: Color32, b: Color32, f: f32) -> Color32 {
    Color32::from_rgb(
        lerp_u8(a.r(), b.r(), f),
        lerp_u8(a.g(), b.g(), f),
        lerp_u8(a.b(), b.b(), f),
    )
}

fn lerp_u8(a: u8, b: u8, f: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * f.clamp(0.0, 1.0)) as u8
}

struct Rng {
    state: u32,
}

impl Rng {
    fn new(seed: u32) -> Self {
        Self { state: seed | 1 }
    }
    fn f(&mut self) -> f32 {
        self.state = self.state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (self.state >> 8) as f32 / 16_777_216.0
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    if a == b {
        return if x < a { 0.0 } else { 1.0 };
    }
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease_in_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * x
}

fn ease_in_quart(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * x * x
}

fn ease_out_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    1.0 - (1.0 - x).powi(3)
}

fn ease_in_out_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
    }
}
