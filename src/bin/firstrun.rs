//! 首启动画：`firstrun::World::execute`。
//!
//! **world.execute(me)** —— 一次"世界被执行"的演示，不是品牌宣传片。
//!
//! 全部画面由代码逐帧算出来：线框球体的每个顶点是三角函数的即时结果，
//! 扫描环、指令流、递归栈、收束成的光标与窗口框，都是每帧按当前时间重算的
//! 折线与多边形。没有位图、没有视频、没有预烘焙的关键帧，也没有"提前建好的模型"——
//! 换句话说，把 `t` 换成任意一个数，画面都能独立算出来（`--intro-seek` 就是靠这个）。
//!
//! 五幕共 38 秒（要求 30–45 秒）：
//!   ① 0.0–4.2  调用：光标闪烁，逐字敲出 `world.execute(me);`，`me` 被选中，括号震一下；
//!   ② 4.2–12.5 构造：线框世界按经线顺序被"画"出来，点云从虚空落到球面；
//!   ③ 12.5–22.0 执行：一条扫描环自下而上穿过世界，身后留下已执行的亮带与指令流；
//!   ④ 22.0–30.5 递归：世界套世界，三层栈帧同轴缩小，最内层就是 `me`；
//!   ⑤ 30.5–38.0 收束：所有几何收进一根光标，光标张开成窗口框，落款，淡出。
//!
//! 播放时机（ide_state 把关）：第一次启动自动播、以后不播；
//! `--first-run=force` 仅调试预览，不落盘"看过"标记；
//! `--intro-seek=秒` 从第 N 秒起播（画面完全由 t 算出，所以跳到哪一帧都对得上）；
//! `--intro-freeze` 配合 seek 定格，方便逐幕审图。

use super::*;
use egui::{pos2, vec2, Align2, FontId, Pos2, Rect, Shape, Stroke};

// ===== 时间轴（秒）=====
const T_TYPE_START: f32 = 0.55; // 开始敲字
const T_TYPE_STEP: f32 = 0.118; // 每个字符的间隔
const T_COMPILE: f32 = 3.15; // 回车，编译涟漪
const T_BUILD: f32 = 4.20; // 世界开始构造
const T_BUILD_END: f32 = 7.10; // 线框画完、点云落位
const T_SCAN: f32 = 12.50; // 扫描环起跑
const T_SCAN_END: f32 = 21.60; // 扫描环抵达北极
const T_RECURSE: f32 = 22.00; // 递归栈展开
const T_COLLAPSE: f32 = 30.50; // 收束成光标
const T_FRAME: f32 = 33.40; // 光标张开成窗口框
const T_SIGN: f32 = 35.10; // 落款浮现
const T_FADE: f32 = 36.60;
const T_END: f32 = 38.00; // 归黑

const TAU: f32 = std::f32::consts::TAU;

pub(crate) enum Outcome {
    Continue,
    Done,
}

// ===== 调色板 =====
const BG: Color32 = Color32::from_rgb(5, 7, 11);
const INK: Color32 = Color32::from_rgb(226, 236, 250);
const CYAN: Color32 = Color32::from_rgb(79, 216, 255);
const WARM: Color32 = Color32::from_rgb(255, 176, 74);

/// 三维点：只有位置，没有材质——所有外观都在投影后按深度算。
#[derive(Clone, Copy)]
struct V3 {
    x: f32,
    y: f32,
    z: f32,
}

impl V3 {
    fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }
    fn rot_y(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self::new(self.x * c + self.z * s, self.y, -self.x * s + self.z * c)
    }
    fn rot_x(self, a: f32) -> Self {
        let (s, c) = a.sin_cos();
        Self::new(self.x, self.y * c - self.z * s, self.y * s + self.z * c)
    }
    fn mul(self, k: f32) -> Self {
        Self::new(self.x * k, self.y * k, self.z * k)
    }
}

/// 一条待画的线段：投影后的两端 + 亮度权重。
struct Seg {
    a: Pos2,
    b: Pos2,
    w: f32,
}

/// 一个"指令粒子"：贴着某条纬线跑，用来表现"世界正在被逐条执行"。
struct Token {
    lat: f32,
    lon0: f32,
    speed: f32,
    delay: f32,
    len: f32,
}

pub(crate) struct World {
    started: Instant,
    /// `--intro-freeze`：定时定格，方便逐幕审画面。
    freeze: Option<f32>,
    /// 落向球面的点云：随机初值，构造期插值到球面。
    dust: Vec<(V3, f32)>,
    tokens: Vec<Token>,
    /// 敲字用的字符序列（含光标位）。
    script: &'static str,
}

impl World {
    pub(crate) fn new() -> Self {
        let mut rng = Rng::new(0x77_0E1D_EE01);

        let mut dust = Vec::with_capacity(420);
        for _ in 0..420 {
            // 初值散在一个扁立方体里，落位后贴在球面上。
            dust.push((
                V3::new(
                    rng.f() * 2.0 - 1.0,
                    (rng.f() * 2.0 - 1.0) * 0.72,
                    rng.f() * 2.0 - 1.0,
                ),
                rng.f(),
            ));
        }

        let mut tokens = Vec::with_capacity(90);
        for i in 0..90 {
            let f = i as f32 / 90.0;
            tokens.push(Token {
                lat: (f * 2.0 - 1.0) * 1.32,
                lon0: rng.f() * TAU,
                speed: 0.55 + rng.f() * 0.85,
                delay: f * 1.9,
                len: 0.10 + rng.f() * 0.22,
            });
        }

        let seek: f32 = env::args()
            .find_map(|a| a.strip_prefix("--intro-seek=").map(|s| s.parse::<f32>().unwrap_or(0.0)))
            .unwrap_or(0.0)
            .clamp(0.0, T_END);
        let freeze = env::args().any(|a| a == "--intro-freeze").then_some(seek);

        Self {
            started: Instant::now() - Duration::from_secs_f32(seek),
            freeze,
            dust,
            tokens,
            script: "world.execute(me);",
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
        // 一帧一算：不靠"上一帧"，这样 seek 到任意时刻都能自成画面。
        ctx.request_repaint();

        let scale = screen.height().min(screen.width()) / 900.0;
        let unit = scale * 620.0;
        let center = pos2(
            screen.left() + screen.width() * 0.5,
            screen.top() + screen.height() * 0.5,
        );

        let mut skip = false;
        egui::Area::new(egui::Id::unique("firstrun_world"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let rect = ui.max_rect();
                let _ = ui.interact(rect, egui::Id::unique("firstrun_block"), egui::Sense::click());
                let p = ui.painter().clone();

                p.rect_filled(rect, 0.0, BG);
                if env::args().any(|a| a == "--intro-debug") {
                    // 调试：标出 screen、area rect 与中心点，用来核对坐标。
                    p.rect_stroke(
                        screen,
                        0.0,
                        Stroke::new(3.0, Color32::from_rgb(255, 0, 0)),
                        egui::StrokeKind::Inside,
                    );
                    p.rect_stroke(
                        rect,
                        0.0,
                        Stroke::new(3.0, Color32::from_rgb(0, 255, 0)),
                        egui::StrokeKind::Inside,
                    );
                    p.line_segment(
                        [pos2(center.x, rect.top()), pos2(center.x, rect.bottom())],
                        Stroke::new(2.0, Color32::from_rgb(255, 255, 0)),
                    );
                    p.line_segment(
                        [pos2(rect.left(), center.y), pos2(rect.right(), center.y)],
                        Stroke::new(2.0, Color32::from_rgb(255, 255, 0)),
                    );
                    p.text(
                        rect.left_top() + vec2(8.0, 8.0),
                        Align2::LEFT_TOP,
                        format!(
                            "screen {:.0}x{:.0} @ {:.0},{:.0} | area {:.0}x{:.0}",
                            screen.width(),
                            screen.height(),
                            screen.left(),
                            screen.top(),
                            rect.width(),
                            rect.height()
                        ),
                        FontId::monospace(12.0),
                        Color32::from_rgb(0, 255, 0),
                    );
                }
                draw_backdrop(&p, rect, t, unit);

                if t < T_BUILD {
                    draw_invocation(&p, center, unit, t, self.script);
                } else if t < T_COLLAPSE {
                    draw_world(&p, center, unit, t, &self.dust, &self.tokens);
                    draw_hud(&p, rect, t);
                } else {
                    draw_resolve(&p, rect, center, unit, t);
                }

                // 收尾压黑：最后 1.4 秒把画面吃掉。
                let fade = smoothstep(T_FADE, T_END, t);
                if fade > 0.0 {
                    p.rect_filled(
                        rect,
                        0.0,
                        Color32::from_rgba_unmultiplied(0, 0, 0, (255.0 * fade) as u8),
                    );
                }

                if t > 1.0 && t < T_FADE {
                    let skip_rect = Rect::from_min_size(
                        pos2(rect.right() - 118.0, rect.top() + 26.0),
                        vec2(88.0, 26.0),
                    );
                    if ui
                        .put(
                            skip_rect,
                            egui::Button::new(
                                RichText::new("Esc 跳过")
                                    .size(10.0)
                                    .color(Color32::from_rgba_unmultiplied(170, 186, 206, 110)),
                            )
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::new(
                                1.0,
                                Color32::from_rgba_unmultiplied(90, 108, 130, 42),
                            )),
                        )
                        .clicked()
                    {
                        skip = true;
                    }
                }
            });

        if skip {
            return Outcome::Done;
        }
        Outcome::Continue
    }
}

// ===== 第一幕：调用 =====

fn draw_invocation(p: &egui::Painter, center: Pos2, unit: f32, t: f32, script: &str) {
    let chars: Vec<char> = script.chars().collect();
    // 打字进度：每 0.118 秒一个字，打完后留 0.9 秒读。
    let typed = (((t - T_TYPE_START) / T_TYPE_STEP).floor() as i32).clamp(0, chars.len() as i32) as usize;
    let text: String = chars[..typed].iter().collect();

    let size = (unit * 0.058).clamp(15.0, 44.0);
    let font = FontId::monospace(size);
    let base = pos2(center.x, center.y - unit * 0.02);

    // 让整行居中：先量出完整行的宽度，再左对齐排。
    let full: String = chars.iter().collect();
    let full_w = measure(p, &full, &font);
    let left = base.x - full_w * 0.5;
    let line_h = size * 1.4;

    // 底衬：一条极细的基线，随打字延伸。
    let typed_w = measure(p, &text, &font);
    p.line_segment(
        [pos2(left, base.y + line_h * 0.62), pos2(left + typed_w.max(1.0), base.y + line_h * 0.62)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(90, 190, 230, 46)),
    );

    // 语法着色：把 `world`、`execute`、`me` 分开画，逐字定位。
    let mut x = left;
    let mut idx = 0usize;
    for (i, ch) in chars.iter().enumerate() {
        if i >= typed {
            break;
        }
        let col = match () {
            _ if i < 5 => CYAN,
            _ if i < 13 => INK,
            _ if i == 13 || i == 16 || i == 17 => Color32::from_rgb(150, 168, 190),
            _ if i == 14 || i == 15 => WARM,
            _ => INK,
        };
        let s: String = ch.to_string();
        p.text(pos2(x, base.y), Align2::LEFT_CENTER, &s, font.clone(), col);
        x += measure(p, &s, &font);
        idx = i;
    }
    let _ = idx;

    // 光标：打完前常亮，打完后按 1.1 秒周期闪。
    let typing = (t - T_TYPE_START) < T_TYPE_STEP * chars.len() as f32;
    let blink = if typing {
        1.0
    } else {
        let ph = ((t - T_COMPILE) % 1.1) / 1.1;
        if ph < 0.5 {
            1.0
        } else {
            0.0
        }
    };
    if blink > 0.5 {
        let cx = if typed >= chars.len() { left + full_w } else { x };
        p.line_segment(
            [pos2(cx + 2.0, base.y - size * 0.52), pos2(cx + 2.0, base.y + size * 0.52)],
            Stroke::new(2.0, Color32::from_rgba_unmultiplied(226, 240, 255, 220)),
        );
    }

    // `me` 被选中：一层很淡的底色块，随编译涟漪加强。
    if typed >= 16 {
        let before: String = chars[..14].iter().collect();
        let me: String = chars[14..16].iter().collect();
        let bx = left + measure(p, &before, &font);
        let mw = measure(p, &me, &font);
        let hi = 0.28 + 0.34 * smoothstep(T_COMPILE - 0.2, T_COMPILE + 0.5, t);
        p.rect_filled(
            Rect::from_min_size(
                pos2(bx - 1.0, base.y - size * 0.66),
                vec2(mw + 2.0, size * 1.32),
            ),
            2.0,
            Color32::from_rgba_unmultiplied(255, 176, 74, (72.0 * hi) as u8),
        );
    }

    // 编译涟漪：三圈圆角矩形从行框向外扩散，只活 1 秒。
    let rt = t - T_COMPILE;
    if rt > 0.0 && rt < 1.0 {
        let w = full_w + size * 2.0;
        let h = size * 2.6;
        for k in 0..3 {
            let f = ((rt - k as f32 * 0.08) / 0.9).clamp(0.0, 1.0);
            if f <= 0.0 || f >= 1.0 {
                continue;
            }
            let grow = 1.0 + f * 0.55;
            let alpha = ((1.0 - f) * 90.0) as u8;
            p.rect_stroke(
                Rect::from_center_size(base, vec2(w * grow, h * grow)),
                size * 0.7,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 210, 255, alpha)),
                egui::StrokeKind::Outside,
            );
        }
        // "编译通过"的一行小字，1 秒后消失。
        p.text(
            pos2(center.x, base.y + size * 2.4),
            Align2::CENTER_CENTER,
            "1 frame · 0 errors",
            FontId::monospace(size * 0.46),
            Color32::from_rgba_unmultiplied(140, 200, 225, (150.0 * (1.0 - rt)) as u8),
        );
    }
}

fn measure(p: &egui::Painter, s: &str, font: &FontId) -> f32 {
    p.layout_no_wrap(s.to_owned(), font.clone(), Color32::WHITE)
        .size()
        .x
}

// ===== 第二、三、四幕：世界 =====

fn draw_world(
    p: &egui::Painter,
    center: Pos2,
    unit: f32,
    t: f32,
    dust: &[(V3, f32)],
    tokens: &[Token],
) {
    // 构造期：线框按经线顺序被画出来；随后旋转、扫描、递归。
    let build = smoothstep(T_BUILD, T_BUILD_END, t);
    let yaw = 0.50 * (t - T_BUILD).max(0.0);
    let tilt = -0.34 + 0.05 * (t * 0.33).sin();
    let base_r = unit * 0.335;

    let recur = smoothstep(T_RECURSE, T_RECURSE + 1.4, t);
    let scan = if t >= T_SCAN && t < T_RECURSE + 0.8 {
        Some(ease_in_out_cubic(smoothstep(T_SCAN, T_SCAN_END, t)))
    } else {
        None
    };

    // 背景辉光：一层薄薄的冷光，让球体像浮在真空里。
    let breathe = 0.55 + 0.45 * (t * 0.7).sin();
    glow(p, center, base_r * 2.1, 46.0 * breathe);

    // 主世界：完整线框。
    draw_sphere(p, center, base_r, yaw, tilt, build, 1.0, t);

    // 递归：两层内嵌世界 + 右侧栈帧表。内层只保留两圈纬线与一条经线，
    // 克制到刚好能读出"又一层"，不至于把球糊成一团。
    if recur > 0.0 {
        // 外层先挂上 frame 0。
        let lab_x = center.x + base_r * 1.32;
        let lab_font = FontId::monospace((unit * 0.019).clamp(8.0, 14.0));
        for k in 0..=2 {
            let f = if k == 0 {
                recur
            } else {
                smoothstep(T_RECURSE + 0.22 * k as f32, T_RECURSE + 0.22 * k as f32 + 0.95, t)
            };
            if f <= 0.0 {
                continue;
            }
            let r = if k == 0 { base_r } else { base_r * (1.0 - 0.27 * k as f32 * f) };
            let cy = center.y + if k == 0 { 0.0 } else { base_r * 0.13 * k as f32 * f };
            if k > 0 {
                draw_shell(
                    p,
                    pos2(center.x, cy),
                    r,
                    yaw * 1.2,
                    tilt,
                    0.62 - 0.16 * k as f32,
                    f,
                );
            }
            // 标签一律排在球体右侧，引线由球缘拉出去，避免压在经线上。
            let label = match k {
                0 => "frame 0 · world",
                1 => "frame 1 · world",
                _ => "frame 2 · me",
            };
            let col = if k == 2 {
                WARM
            } else {
                Color32::from_rgb(150, 190, 230)
            };
            let ly = cy - base_r * 0.30 + base_r * 0.30 * k as f32;
            p.line_segment(
                [pos2(center.x + r * 1.01, ly), pos2(lab_x - 8.0, ly)],
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 160, 210, (70.0 * f) as u8)),
            );
            p.circle_filled(
                pos2(center.x + r * 1.01, ly),
                1.6,
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), (190.0 * f) as u8),
            );
            p.text(
                pos2(lab_x, ly),
                Align2::LEFT_CENTER,
                label,
                lab_font.clone(),
                Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), (205.0 * f) as u8),
            );
        }

        // 最内层的 `me`：一个十字准星，替代容易压线的文字。
        let f = smoothstep(T_RECURSE + 1.5, T_RECURSE + 2.5, t);
        if f > 0.0 {
            let c = pos2(center.x, center.y + base_r * 0.26 * recur);
            let s = 7.0 + 5.0 * f;
            let a = (220.0 * f) as u8;
            p.line_segment(
                [pos2(c.x - s, c.y), pos2(c.x + s, c.y)],
                Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 176, 74, a)),
            );
            p.line_segment(
                [pos2(c.x, c.y - s), pos2(c.x, c.y + s)],
                Stroke::new(1.2, Color32::from_rgba_unmultiplied(255, 176, 74, a)),
            );
            p.circle_stroke(
                c,
                s * 1.7,
                Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(255, 176, 74, (a as f32 * 0.45) as u8),
                ),
            );
        }
    }

    // 点云：从虚空落到球面，递归开始时淡出。
    if t < T_RECURSE + 1.0 {
        let land = smoothstep(T_BUILD + 0.4, T_BUILD_END + 0.9, t);
        let fade = 1.0 - smoothstep(T_RECURSE, T_RECURSE + 1.0, t);
        let mut pts: Vec<(Pos2, f32)> = Vec::with_capacity(dust.len());
        for (v, seed) in dust {
            let target = normalize(*v);
            let src = v.mul(1.9);
            let mixed = lerp3(src, target, ease_in_out_cubic(land));
            let q = mixed.rot_y(yaw).rot_x(tilt).mul(base_r);
            let (pos, w) = project(q, center, unit);
            if w > 0.02 {
                pts.push((pos, w * (0.35 + seed * 0.65)));
            }
        }
        for (pos, w) in pts {
            p.circle_filled(
                pos,
                0.8 + w * 1.2,
                Color32::from_rgba_unmultiplied(
                    (140.0 + 80.0 * w) as u8,
                    (200.0 + 40.0 * w) as u8,
                    255,
                    (50.0 + 130.0 * w * land * fade) as u8,
                ),
            );
        }
    }

    // 第三幕：一条自上而下的扫描光束。光走过的部分被"算实"（格点亮起），
    // 没走到的仍是空线框——这比进度条更直接地说明"世界正在被执行"。
    if let Some(f) = scan {
        let top = center.y - base_r * 1.06;
        let bot = center.y + base_r * 1.06;
        let y = top + (bot - top) * f;
        let half = base_r * 1.12;

        for (w, a) in [(10.0f32, 22u8), (3.2, 80), (1.4, 245)] {
            p.line_segment(
                [pos2(center.x - half, y), pos2(center.x + half, y)],
                Stroke::new(w, Color32::from_rgba_unmultiplied(170, 240, 255, a)),
            );
        }
        // 两端对位标。
        for dir in [-1.0f32, 1.0] {
            let x = center.x + half * dir;
            p.line_segment(
                [pos2(x, y - 9.0), pos2(x, y + 9.0)],
                Stroke::new(1.4, Color32::from_rgba_unmultiplied(170, 240, 255, 210)),
            );
        }

        // 已算实的格点：只在光束上方，越靠近光束越亮。
        let dlat = 0.135;
        let dlon = TAU / 34.0;
        let mut lat = -1.40;
        while lat < 1.40 {
            let mut lon = 0.0;
            while lon < TAU {
                lon += dlon;
                let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(base_r);
                let (pos, z) = project(v, center, base_r);
                if z <= 0.06 || pos.y >= y {
                    continue;
                }
                let near = (1.0 - (y - pos.y) / (base_r * 0.55)).clamp(0.0, 1.0);
                let a = (80.0 + 140.0 * near) * z;
                p.circle_filled(
                    pos,
                    1.0 + 0.8 * z,
                    Color32::from_rgba_unmultiplied(150, 235, 255, a as u8),
                );
            }
            lat += dlat;
        }
    }

    // 赤道心跳：一圈始终亮着的呼吸光，说明这颗世界在跑。
    if t > T_BUILD {
        let pulse = 0.5 + 0.5 * (t * 1.8).sin();
        draw_ring(
            p,
            center,
            base_r * 1.002,
            0.0,
            yaw,
            tilt,
            1.0,
            (18.0 + 26.0 * pulse) as u8,
            false,
        );
    }

    if t >= T_SCAN - 0.6 && recur < 0.99 {
        for tk in tokens {
            let alive = smoothstep(T_SCAN - 0.6 + tk.delay, T_SCAN + 1.2 + tk.delay, t)
                * (1.0 - recur);
            if alive <= 0.0 {
                continue;
            }
            let lon = tk.lon0 + t * tk.speed;
            let a = sph(tk.lat, lon).rot_y(yaw).rot_x(tilt).mul(base_r);
            let b = sph(tk.lat, lon + tk.len).rot_y(yaw).rot_x(tilt).mul(base_r);
            let (pa, wa) = project(a, center, unit);
            let (pb, wb) = project(b, center, unit);
            if wa <= 0.05 || wb <= 0.05 {
                continue;
            }
            let w = (wa + wb) * 0.5;
            p.line_segment(
                [pa, pb],
                Stroke::new(
                    1.5,
                    Color32::from_rgba_unmultiplied(255, 190, 110, (170.0 * w * alive) as u8),
                ),
            );
        }
    }
}

/// 线框球：14 条经线 + 8 条纬线，逐帧按 yaw/tilt 重算。
/// 极点附近按 cos(lat) 淡出，避免所有经线在一点上叠成黑结。
#[allow(clippy::too_many_arguments)]
fn draw_sphere(
    p: &egui::Painter,
    center: Pos2,
    r: f32,
    yaw: f32,
    tilt: f32,
    build: f32,
    alpha: f32,
    t: f32,
) {
    let mut back: Vec<Seg> = Vec::new();
    let mut front: Vec<Seg> = Vec::new();

    let meridians = 14;
    let steps = 34;
    let lat_max = 1.40;
    for m in 0..meridians {
        let lon = m as f32 / meridians as f32 * TAU;
        // 构造期错峰生长，之后全满。
        let stagger = 0.62 * (m as f32 / meridians as f32);
        let grow = smoothstep(stagger, stagger + 0.38, build);
        if grow <= 0.0 {
            continue;
        }
        let steps_n = ((steps as f32) * grow).max(1.0) as usize;
        let mut prev: Option<(Pos2, f32, f32)> = None;
        for s in 0..=steps_n {
            let k = s as f32 / steps_n as f32;
            let lat = -lat_max + 2.0 * lat_max * k;
            let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(r);
            let (pos, z) = project(v, center, r);
            if let Some((pp, pz, plat)) = prev {
                let depth = (z + pz) * 0.5;
                let pole = ((lat + plat) * 0.5).cos().abs().powf(0.45);
                let seg = Seg {
                    a: pp,
                    b: pos,
                    w: depth * pole,
                };
                if depth > 0.0 {
                    front.push(seg);
                } else {
                    back.push(seg);
                }
            }
            prev = Some((pos, z, lat));
        }
    }

    let parallels = 8;
    for i in 0..parallels {
        let lat = -1.24 + 2.48 * (i as f32 / (parallels - 1) as f32);
        let grow = smoothstep(0.12, 0.80, build);
        if grow <= 0.0 {
            continue;
        }
        let n = 64;
        let steps_n = ((n as f32) * grow).max(2.0) as usize;
        let mut prev: Option<(Pos2, f32)> = None;
        for s in 0..=steps_n {
            let lon = s as f32 / steps_n as f32 * TAU;
            let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(r);
            let (pos, z) = project(v, center, r);
            if let Some((pp, pz)) = prev {
                let depth = (z + pz) * 0.5;
                let seg = Seg {
                    a: pp,
                    b: pos,
                    w: depth,
                };
                if depth > 0.0 {
                    front.push(seg);
                } else {
                    back.push(seg);
                }
            }
            prev = Some((pos, z));
        }
    }

    let base_a = 60.0 * alpha;
    for seg in &back {
        p.line_segment(
            [seg.a, seg.b],
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(62, 108, 168, (base_a * 0.42) as u8),
            ),
        );
    }
    for seg in &front {
        let k = (0.30 + seg.w * 0.70).clamp(0.0, 1.0);
        let a = ((150.0 + 55.0 * k) * alpha) as u8;
        p.line_segment(
            [seg.a, seg.b],
            Stroke::new(
                1.0 + k * 0.7,
                Color32::from_rgba_unmultiplied(
                    (86.0 + 62.0 * k) as u8,
                    (186.0 + 40.0 * k) as u8,
                    255,
                    a,
                ),
            ),
        );
    }

    // 赤道环的呼吸光，始终亮着，作为"世界在运行"的心跳。
    let _ = t;
}

/// 内嵌世界：两圈纬线 + 一条经线，克制但足以读出"又一层"。
fn draw_shell(p: &egui::Painter, center: Pos2, r: f32, yaw: f32, tilt: f32, alpha: f32, f: f32) {
    let a = (alpha * f * 255.0) as u8;
    for &lat in &[-0.55f32, 0.30] {
        let n = 72;
        let mut prev: Option<(Pos2, f32)> = None;
        for s in 0..=n {
            let lon = s as f32 / n as f32 * TAU;
            let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(r);
            let (pos, z) = project(v, center, r);
            if let Some((pp, pz)) = prev {
                if (z + pz) * 0.5 > -0.05 {
                    p.line_segment(
                        [pp, pos],
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 200, 250, a)),
                    );
                }
            }
            prev = Some((pos, z));
        }
    }
    for &lon in &[0.0f32] {
        let n = 60;
        let mut prev: Option<(Pos2, f32)> = None;
        for s in 0..=n {
            let lat = -1.30 + 2.60 * (s as f32 / n as f32);
            let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(r);
            let (pos, z) = project(v, center, r);
            if let Some((pp, pz)) = prev {
                let pole = lat.cos().abs().powf(0.5);
                if (z + pz) * 0.5 > -0.05 {
                    p.line_segment(
                        [pp, pos],
                        Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(120, 200, 250, (a as f32 * pole) as u8),
                        ),
                    );
                }
            }
            prev = Some((pos, z));
        }
    }
}

/// 一圈柔光：若干层半透明圆叠出径向渐变，比贴图便宜，也不用素材。
fn glow(p: &egui::Painter, center: Pos2, r: f32, strength: f32) {
    let layers = 16;
    for i in 0..layers {
        let k = i as f32 / layers as f32;
        let rr = r * (1.0 - k * 0.72);
        let a = (strength * 0.055 * (1.0 - k)).max(0.0) as u8;
        if a == 0 {
            continue;
        }
        p.circle_filled(center, rr, Color32::from_rgba_unmultiplied(40, 120, 200, a));
    }
}

/// 画球面上某个纬度的一圈线（投影后逐段折线）。
fn draw_ring(
    p: &egui::Painter,
    center: Pos2,
    r: f32,
    lat: f32,
    yaw: f32,
    tilt: f32,
    width: f32,
    alpha: u8,
    hot: bool,
) {
    let n = 110;
    let mut prev: Option<(Pos2, f32)> = None;
    for s in 0..=n {
        let lon = s as f32 / n as f32 * TAU;
        let v = sph(lat, lon).rot_y(yaw).rot_x(tilt).mul(r);
        let (pos, z) = project(v, center, r);
        if let Some((pp, pz)) = prev {
            // 只画朝前的半圈，背面用极淡的线交代存在。
            let front = (z + pz) * 0.5 > 0.0;
            let a = if front {
                alpha
            } else if hot {
                0
            } else {
                (alpha as f32 * 0.18) as u8
            };
            if a > 0 {
                p.line_segment(
                    [pp, pos],
                    Stroke::new(width, Color32::from_rgba_unmultiplied(150, 235, 255, a)),
                );
            }
        }
        prev = Some((pos, z));
    }
}

/// 单位化 + 投影。返回（屏幕点，深度 -1..1，越大越靠前）。
fn project(v: V3, center: Pos2, unit: f32) -> (Pos2, f32) {
    let cam = 3.4;
    let z = (v.z / unit).clamp(-1.0, 1.0);
    let k = cam / (cam - z);
    (pos2(center.x + v.x * k, center.y + v.y * k), z)
}

fn sph(lat: f32, lon: f32) -> V3 {
    let (sl, cl) = lat.sin_cos();
    let (so, co) = lon.sin_cos();
    V3::new(cl * co, sl, cl * so)
}

fn normalize(v: V3) -> V3 {
    let len = (v.x * v.x + v.y * v.y + v.z * v.z).sqrt().max(1e-4);
    V3::new(v.x / len, v.y / len, v.z / len)
}

fn lerp3(a: V3, b: V3, f: f32) -> V3 {
    V3::new(
        a.x + (b.x - a.x) * f,
        a.y + (b.y - a.y) * f,
        a.z + (b.z - a.z) * f,
    )
}

// ===== HUD：让"被执行"这件事有刻度 =====

fn draw_hud(p: &egui::Painter, rect: Rect, t: f32) {
    let a = smoothstep(T_BUILD, T_BUILD + 0.8, t) * (1.0 - smoothstep(T_COLLAPSE - 0.6, T_COLLAPSE, t));
    if a <= 0.01 {
        return;
    }
    let font = FontId::monospace(11.0);
    let dim = Color32::from_rgba_unmultiplied(120, 150, 180, (110.0 * a) as u8);

    p.text(
        pos2(rect.left() + 30.0, rect.top() + 30.0),
        Align2::LEFT_TOP,
        "world.execute(me)",
        font.clone(),
        dim,
    );
    // 帧号：每 1/24 秒涨一次，纯装饰，但让人相信"在跑"。
    let frames = ((t - T_BUILD).max(0.0) * 24.0) as u64;
    p.text(
        pos2(rect.left() + 30.0, rect.top() + 46.0),
        Align2::LEFT_TOP,
        format!("frame {frames:05}"),
        font.clone(),
        Color32::from_rgba_unmultiplied(90, 120, 150, (80.0 * a) as u8),
    );

    // 顶部一条进度：整段动画的读秒，右侧跟着百分数。
    let total = ((t - T_BUILD) / (T_COLLAPSE - T_BUILD)).clamp(0.0, 1.0);
    let y = rect.top() + 18.0;
    let x0 = rect.left() + 30.0;
    let x1 = rect.right() - 30.0;
    p.line_segment(
        [pos2(x0, y), pos2(x1, y)],
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(60, 80, 100, (70.0 * a) as u8)),
    );
    p.line_segment(
        [pos2(x0, y), pos2(x0 + (x1 - x0) * total, y)],
        Stroke::new(1.4, Color32::from_rgba_unmultiplied(110, 210, 255, (150.0 * a) as u8)),
    );

    // 底部：这一帧真的算了多少东西。
    let ops = 18 * 40 + 9 * 48 + 420 + 90 * 2;
    p.text(
        pos2(rect.left() + 30.0, rect.bottom() - 26.0),
        Align2::LEFT_BOTTOM,
        format!("cpu  {ops} verts/frame  ·  no textures  ·  no video"),
        font,
        Color32::from_rgba_unmultiplied(80, 105, 130, (90.0 * a) as u8),
    );
}

// ===== 背景：极淡的网格与暗角，随幕推进漂移 =====

fn draw_backdrop(p: &egui::Painter, rect: Rect, t: f32, unit: f32) {
    // 暗角：四层逐渐变淡的黑框，便宜且不抢主体。
    for i in 0..4 {
        let k = i as f32;
        let inset = k * unit * 0.02;
        p.rect_stroke(
            rect.shrink(inset),
            0.0,
            Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(14, 20, 30, (26.0 - k * 5.0) as u8),
            ),
            egui::StrokeKind::Inside,
        );
    }

    // 网格：只在中间偏暗处可见，越到边缘越淡。
    let gap = (unit * 0.055).max(18.0);
    let drift = (t * 6.0) % gap;
    let col = Color32::from_rgba_unmultiplied(30, 44, 62, 40);
    let mut x = rect.left() - gap + drift;
    while x < rect.right() {
        p.line_segment(
            [pos2(x, rect.top()), pos2(x, rect.bottom())],
            Stroke::new(1.0, col),
        );
        x += gap;
    }
    let mut y = rect.top() - gap + drift * 0.6;
    while y < rect.bottom() {
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            Stroke::new(1.0, col),
        );
        y += gap;
    }
}

// ===== 第五幕：收束成光标，再张开成窗口 =====

fn draw_resolve(p: &egui::Painter, rect: Rect, center: Pos2, unit: f32, t: f32) {
    let coll = smoothstep(T_COLLAPSE, T_COLLAPSE + 2.2, t);
    let frame_f = smoothstep(T_FRAME, T_FRAME + 1.6, t);
    let sign_f = smoothstep(T_SIGN, T_SIGN + 1.2, t);

    // 收束：一圈极细的同心环向中心塌陷，最后只剩一根竖线。
    if coll < 1.0 {
        for k in 0..5 {
            let r = unit * (0.30 + 0.09 * k as f32) * (1.0 - coll * 0.86);
            let a = ((1.0 - coll) * 70.0) as u8;
            p.circle_stroke(
                center,
                r,
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 200, 250, a)),
            );
        }
    }

    // 光标：先是一根竖线，随后成为窗口的左边界。
    let caret_h = unit * 0.10 * (1.0 - frame_f * 0.0);
    let caret_top = center.y - caret_h * 0.5;
    let caret_bot = center.y + caret_h * 0.5;
    let caret_a = (1.0 - smoothstep(T_FRAME + 0.35, T_FRAME + 1.0, t)).clamp(0.0, 1.0);
    if caret_a > 0.0 {
        p.line_segment(
            [pos2(center.x, caret_top), pos2(center.x, caret_bot)],
            Stroke::new(2.0, Color32::from_rgba_unmultiplied(226, 240, 255, (230.0 * caret_a) as u8)),
        );
    }

    // 窗口框：四角括号 + 上下边线，逐段画出来。
    if frame_f > 0.0 {
        let w = unit * 0.72 * (0.35 + 0.65 * frame_f);
        let h = unit * 0.46 * (0.35 + 0.65 * frame_f);
        let r = Rect::from_center_size(center, vec2(w, h));
        let a = (frame_f * 120.0) as u8;
        let col = Color32::from_rgba_unmultiplied(140, 210, 255, a);
        let arm = (unit * 0.06) * frame_f;
        // 四个角
        for (corner, dx, dy) in [
            (r.left_top(), 1.0, 1.0),
            (r.right_top(), -1.0, 1.0),
            (r.left_bottom(), 1.0, -1.0),
            (r.right_bottom(), -1.0, -1.0),
        ] {
            p.line_segment(
                [corner, pos2(corner.x + arm * dx, corner.y)],
                Stroke::new(1.6, col),
            );
            p.line_segment(
                [corner, pos2(corner.x, corner.y + arm * dy)],
                Stroke::new(1.6, col),
            );
        }
        // 标题栏：一条横线 + 右侧三个小点（点排在栏内，不压角标）。
        let bar_y = r.top() + h * 0.16;
        p.line_segment(
            [pos2(r.left() + arm * 0.6, bar_y), pos2(r.right() - arm * 0.6, bar_y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(100, 150, 190, (a as f32 * 0.55) as u8)),
        );
        for i in 0..3 {
            p.circle_filled(
                pos2(r.right() - 54.0 - i as f32 * 13.0, r.top() + h * 0.085),
                2.0,
                Color32::from_rgba_unmultiplied(150, 190, 220, (a as f32 * 0.9) as u8),
            );
        }
    }

    // 落款：主标题 + 一行副题，字距靠逐字排实现（egui 没有 letter-spacing）。
    if sign_f > 0.0 {
        let size = (unit * 0.068).clamp(17.0, 50.0);
        let font = FontId::proportional(size);
        let title = "ANTUMBRA STUDIO";
        let tracking = size * 0.20;
        let widths: Vec<f32> = title
            .chars()
            .map(|c| measure(p, &c.to_string(), &font))
            .collect();
        let total: f32 = widths.iter().sum::<f32>() + tracking * (title.chars().count() as f32 - 1.0);
        let mut x = center.x - total * 0.5;
        let y = center.y + unit * 0.005;
        for (i, c) in title.chars().enumerate() {
            // 逐字浮现：每个字晚 18ms。
            let f = smoothstep(T_SIGN + i as f32 * 0.018, T_SIGN + 0.5 + i as f32 * 0.018, t);
            if f > 0.0 {
                p.text(
                    pos2(x, y),
                    Align2::LEFT_CENTER,
                    &c.to_string(),
                    font.clone(),
                    Color32::from_rgba_unmultiplied(232, 240, 252, (240.0 * f) as u8),
                );
            }
            x += widths[i] + tracking;
        }
        p.text(
            pos2(center.x, y + size * 1.25),
            Align2::CENTER_CENTER,
            "world.execute(you)",
            FontId::monospace(size * 0.42),
            Color32::from_rgba_unmultiplied(130, 170, 205, (190.0 * sign_f) as u8),
        );
    }

    // 极淡的水平扫描线，压住"电子屏"的气质。
    let a = ((0.5 + 0.5 * (t * 2.0).sin()) * 10.0) as u8;
    let mut y = rect.top();
    while y < rect.bottom() {
        p.line_segment(
            [pos2(rect.left(), y), pos2(rect.right(), y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(120, 160, 200, a)),
        );
        y += 4.0;
    }

    let _ = Shape::Noop;
}

// ===== 小工具 =====

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    fn f(&mut self) -> f32 {
        // xorshift64*：够随机，够快，不引依赖。
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        let v = self.0.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 40) as f32) / ((1u64 << 24) as f32)
    }
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    if (b - a).abs() < 1e-6 {
        return if x < a { 0.0 } else { 1.0 };
    }
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn ease_in_out_cubic(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        let f = -2.0 * x + 2.0;
        1.0 - f * f * f / 2.0
    }
}
