//! 首启引导与 IDE 本地状态（A6）。
//!
//! 状态放在 `%LOCALAPPDATA%\Penumbra\ide-state.json`（没有就用当前目录），只记
//! “欢迎页看过没有”“上次用的主题”这类本机偏好；项目配置仍然只认 `.pnbproj`。

use super::*;

#[derive(Default)]
pub(crate) struct IdeState {
    /// 结构版本。0/缺失 = 改名前的旧文件，2 = 当前结构。
    /// 加这个字段是为了"以后还能再迁一次"：没有版本号的迁移逻辑只能靠猜。
    pub version: u32,
    pub first_run: bool,
    /// 欢迎页被显式关闭过的时间戳（秒），仅用于展示。
    pub welcomed_at: u64,
    /// 最近打开过的项目 / 文件。只给启动页“选旧的”用，**不**在启动时自动打开任何东西。
    pub recent: Vec<String>,
    /// 编辑器字号。以前只有内存里一份，重启就回 15，改过也白改。
    pub font_size: f32,
    /// 按文件类型记的字号（`pnb` / `md` / `krt` …）。
    /// 看一眼 Markdown 想放大，回头改 `.pnb` 又不该跟着变大——这是两件事。
    pub font_by_kind: std::collections::BTreeMap<String, f32>,
    /// 自动保存 / 自动分析。默认都开，用户关掉后要记住。
    pub autosave: bool,
    pub auto_check: bool,
    /// 底部构建控制台 / 右侧检查器 / 项目树是否显示全部示例文件。
    /// 这三项都是"用户拖过一次就再也不想重拖"的东西，重启回默认很烦。
    pub show_output: bool,
    pub show_inspector: bool,
    pub show_examples: bool,
}

pub(crate) const STATE_VERSION: u32 = 3;

/// 状态根目录。`ANTUMBRA_STATE_DIR` 只给测试与本机多实例调试用：
/// 没有它，单测会往用户真实的 `%LOCALAPPDATA%` 里写状态，跑一次测试就改一次用户设置。
fn state_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("ANTUMBRA_STATE_DIR") {
        return PathBuf::from(dir);
    }
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn state_path() -> PathBuf {
    state_root().join("Antumbra").join("ide-state.json")
}

fn legacy_state_path() -> PathBuf {
    // 旧版状态写在 %LOCALAPPDATA%\Penumbra 下。改名后先读新文件，读不到再读旧的，
    // 否则用户第一次启动新版本会觉得"最近项目全没了"。
    state_root().join("Penumbra").join("ide-state.json")
}

pub(crate) fn load_state() -> IdeState {
    let new_path = state_path();
    let old_path = legacy_state_path();
    // 先读新位置；读不到再读旧位置。旧位置能读到时顺手迁到新位置——
    // 否则每次启动都要回退一次，而且用户永远看不到"已迁移"这件事发生。
    let migrated_from = match std::fs::read_to_string(&new_path) {
        Ok(t) => Some((t, false)),
        Err(_) => std::fs::read_to_string(&old_path).ok().map(|t| (t, true)),
    };
    let Some((text, from_legacy)) = migrated_from else {
        // 没有状态文件 ⇒ 第一次启动。
        return IdeState {
            version: STATE_VERSION,
            first_run: true,
            welcomed_at: 0,
            recent: Vec::new(),
            font_size: 15.0,
            font_by_kind: std::collections::BTreeMap::new(),
            autosave: true,
            auto_check: true,
            show_output: true,
            show_inspector: true,
            show_examples: false,
        };
    };
    let state = IdeState {
        version: parse_num(&text, "\"version\":")
            .map(|v| v as u32)
            .unwrap_or(0),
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
        font_by_kind: parse_font_by_kind(&text),
        autosave: parse_bool(&text, "\"autosave\":").unwrap_or(true),
        auto_check: parse_bool(&text, "\"auto_check\":").unwrap_or(true),
        show_output: parse_bool(&text, "\"show_output\":").unwrap_or(true),
        show_inspector: parse_bool(&text, "\"show_inspector\":").unwrap_or(true),
        show_examples: parse_bool(&text, "\"show_examples\":").unwrap_or(false),
    };
    if from_legacy {
        // 迁移 = 用当前结构写一份到新位置。旧文件保持原样不动：
        // 用户若回退到旧版，旧版仍然读得到自己的设置。
        let mut migrated = state;
        migrated.version = STATE_VERSION;
        let _ = save_state(&migrated);
        return migrated;
    }
    state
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

/// `"font_by_kind": {"pnb": 15, "md": 13}` → 表。坏数据一律当没有，
/// 一条坏了不影响其它条：这个文件是"偏好"，不是数据。
fn parse_font_by_kind(text: &str) -> std::collections::BTreeMap<String, f32> {
    let mut out = std::collections::BTreeMap::new();
    let Some(rest) = text.split("\"font_by_kind\":").nth(1) else {
        return out;
    };
    let body = match (rest.find('{'), rest.find('}')) {
        (Some(a), Some(b)) if b > a => &rest[a + 1..b],
        _ => return out,
    };
    for item in body.split(',') {
        let mut parts = item.split(':');
        let (Some(k), Some(v)) = (parts.next(), parts.next()) else {
            continue;
        };
        let key = k.trim().trim_matches('"').trim().to_ascii_lowercase();
        let Ok(val) = v.trim().parse::<f32>() else {
            continue;
        };
        if !key.is_empty() && (11.0..=28.0).contains(&val) {
            out.insert(key, val);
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
    let fonts = state
        .font_by_kind
        .iter()
        .map(|(k, v)| format!("\"{}\": {}", escape(k), v))
        .collect::<Vec<_>>()
        .join(", ");
    let text = format!(
        "{{\n  \"version\": {},\n  \"first_run\": {},\n  \"welcomed_at\": {},\n  \"font_size\": {},\n  \"font_by_kind\": {{{}}},\n  \"autosave\": {},\n  \"auto_check\": {},\n  \"show_output\": {},\n  \"show_inspector\": {},\n  \"show_examples\": {},\n  \"recent\": [{}]\n}}\n",
        STATE_VERSION,
        state.first_run,
        state.welcomed_at,
        state.font_size,
        fonts,
        state.autosave,
        state.auto_check,
        state.show_output,
        state.show_inspector,
        state.show_examples,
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

