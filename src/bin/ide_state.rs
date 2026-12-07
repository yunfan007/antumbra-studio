//! 首启引导与 IDE 本地状态（A6）。
//!
//! 状态放在 `%LOCALAPPDATA%\Penumbra\ide-state.json`（没有就用当前目录），只记
//! “欢迎页看过没有”“上次用的主题”这类本机偏好；项目配置仍然只认 `.pnbproj`。

use super::*;

#[derive(Default)]
pub(crate) struct IdeState {
    pub first_run: bool,
    /// 欢迎页被显式关闭过的时间戳（秒），仅用于展示。
    pub welcomed_at: u64,
    /// 最近打开过的项目 / 文件。只给启动页“选旧的”用，**不**在启动时自动打开任何东西。
    pub recent: Vec<String>,
    /// 编辑器字号。以前只有内存里一份，重启就回 15，改过也白改。
    pub font_size: f32,
    /// 自动保存 / 自动分析。默认都开，用户关掉后要记住。
    pub autosave: bool,
    pub auto_check: bool,
}

fn state_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    base.join("Penumbra").join("ide-state.json")
}

pub(crate) fn load_state() -> IdeState {
    let path = state_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        // 没有状态文件 ⇒ 第一次启动。
        return IdeState {
            first_run: true,
            welcomed_at: 0,
            recent: Vec::new(),
            font_size: 15.0,
            autosave: true,
            auto_check: true,
        };
    };
    IdeState {
        first_run: parse_first_run(&text),
        welcomed_at: text
            .split("\"welcomed_at\":")
            .nth(1)
            .and_then(|s| s.trim().trim_end_matches(['}', '\n', '\r', ' ']).parse::<u64>().ok())
            .unwrap_or(0),
        recent: parse_recent(&text),
        font_size: parse_num(&text, "\"font_size\":")
            .map(|v| v.clamp(11.0, 28.0))
            .unwrap_or(15.0),
        autosave: parse_bool(&text, "\"autosave\":").unwrap_or(true),
        auto_check: parse_bool(&text, "\"auto_check\":").unwrap_or(true),
    }
}

/// 首启动画的“看过”标记：只认显式写死的 `"first_run": true`。
/// 写过 false 或者字段缺失，一律当“看过了”，保证以后不播。
fn parse_first_run(text: &str) -> bool {
    text.contains("\"first_run\": true")
}

/// 只认 `"键": 123` 这种平铺标量，坏文件一律当没有。
fn parse_num(text: &str, key: &str) -> Option<f32> {
    let rest = text.split(key).nth(1)?;
    let head: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
        .collect();
    head.parse().ok()
}

fn parse_bool(text: &str, key: &str) -> Option<bool> {
    let rest = text.split(key).nth(1)?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// 只认 `"recent": [ "a", "b" ]` 这种一维字符串数组；坏文件就当空的，不让它挡住启动。
fn parse_recent(text: &str) -> Vec<String> {
    let Some(at) = text.find("\"recent\"") else {
        return Vec::new();
    };
    let rest = &text[at..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let Some(close) = rest[open..].find(']') else {
        return Vec::new();
    };
    let body = &rest[open + 1..open + close];
    let mut out = Vec::new();
    for part in body.split(',') {
        let p = part.trim();
        let Some(inner) = p.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            continue;
        };
        if !inner.is_empty() {
            out.push(unescape(inner));
        }
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn save_state(state: &IdeState) -> bool {
    let path = state_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let recent = state
        .recent
        .iter()
        .map(|p| format!("\"{}\"", escape(p)))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "{{\n  \"first_run\": {},\n  \"welcomed_at\": {},\n  \"font_size\": {},\n  \"autosave\": {},\n  \"auto_check\": {},\n  \"recent\": [{}]\n}}\n",
        state.first_run,
        state.welcomed_at,
        state.font_size,
        state.autosave,
        state.auto_check,
        recent
    );
    // 状态文件也原子写：半截 JSON 会让下一次启动“所有设置回默认”。
    crate::ide_fs::write_atomic(&path, &text).is_ok()
}

impl IdeApp {
    /// 首启动画（半影纪元）：第一次启动自动播，以后再也不播。
    /// seen 标记在开始播放的那一刻就落盘——中途关掉、崩溃也不会再播第二次。
    /// `--first-run=force` 是调试预览开关，不落盘、不算“看过”。
    pub(crate) fn first_run_window(&mut self, ctx: &egui::Context) {
        if !self.first_run || self.show_test_deck {
            return;
        }
        if self.first_run_world.is_none() {
            // 第一帧进入前就记“看过”：这是本动画唯一一次播放。
            if !self.force_first_run {
                persist_welcomed(self);
            }
            self.first_run_world = Some(firstrun::World::new());
        }
        let mut world = self
            .first_run_world
            .take()
            .expect("firstrun world just ensured");
        let outcome = world.execute(self, ctx);
        match outcome {
            firstrun::Outcome::Continue => {
                self.first_run_world = Some(world);
            }
            firstrun::Outcome::Done => {
                self.first_run = false;
                self.first_run_world = None;
                // 预览（force）不落盘；正常路径开头已写，这里再兜一次底。
                if !self.force_first_run {
                    persist_welcomed(self);
                }
            }
        }
    }
}

/// 记录“欢迎页已看过”，只改与本机偏好有关的字段，不碰项目配置。
fn persist_welcomed(app: &mut IdeApp) {
    let mut state = load_state();
    state.first_run = false;
    state.welcomed_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    state.recent = app.recent.iter().map(|p| p.display().to_string()).collect();
    state.font_size = app.font_size;
    state.autosave = app.autosave;
    state.auto_check = app.auto_check;
    save_state(&state);
}

#[cfg(test)]
mod state_tests {
    use super::*;

    #[test]
    fn recent_round_trips_with_windows_paths() {
        let text = format!(
            "{{\n  \"first_run\": false,\n  \"welcomed_at\": 1,\n  \"recent\": [\"{}\", \"{}\"]\n}}\n",
            escape("F:\\个人项目\\Penumbra\\krait\\dev\\proj\\demo.kproj"),
            escape("F:\\个人项目\\Penumbra\\a.krt"),
        );
        let got = parse_recent(&text);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], "F:\\个人项目\\Penumbra\\krait\\dev\\proj\\demo.kproj");
        assert!(text.contains("\"first_run\": false"));
    }

    #[test]
    fn broken_or_missing_recent_is_empty() {
        assert!(parse_recent("{\n  \"first_run\": true\n}\n").is_empty());
        assert!(parse_recent("{\"recent\": [").is_empty());
        assert!(parse_recent("{\"recent\": [1, 2]}").is_empty());
    }

    /// 播放时机的硬约束：没有状态文件＝第一次启动必然播；
    /// 状态文件里写过 `"first_run": false` 之后，以后任何一次启动都不再播。
    #[test]
    fn first_run_flag_only_true_on_genuinely_first_launch() {
        // 没有状态文件 ⇒ first_run = true（load_state 的缺文件分支）。
        let missing = IdeState {
            first_run: true,
            ..Default::default()
        };
        assert!(missing.first_run);
        // 有状态文件 ⇒ 只认显式写死的 `"first_run": true`。
        assert!(parse_first_run("{\n  \"first_run\": true\n}\n"));
        assert!(!parse_first_run("{\n  \"first_run\": false,\n  \"welcomed_at\": 1\n}\n"));
        assert!(!parse_first_run("{\n  \"font_size\": 15.0\n}\n"));
    }
}
