#![windows_subsystem = "windows"]

//! Antumbra Studio：Penumbra 与 Krait 共用的原生 Rust 工作台。
//!
//! 采用 Penumbra 自己的三栏工作台：左侧项目树、中间文档画布、右侧检查器，
//! 底部是构建控制台。品牌、色值与标识依《Dfrisc俱乐部基本纲要》第五十八章。

use eframe::egui::text::{CCursor, CCursorRange, LayoutJob};
use eframe::egui::widgets::text_edit::TextEditState;
use eframe::egui::{
    self, Align, Align2, Color32, FontData, FontDefinitions, FontFamily, FontId, Key, Layout,
    RichText, ScrollArea, TextBuffer, TextEdit, TextFormat,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    env, fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    rc::Rc,
    sync::{
        atomic::{AtomicU8, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

#[allow(dead_code)]
#[path = "../project.rs"]
mod project;

#[allow(dead_code)]
#[path = "../ast.rs"]
mod ast;

#[allow(dead_code)]
#[path = "../builtin_types.rs"]
mod builtin_types;

#[allow(dead_code)]
#[path = "../cpp.rs"]
mod cpp;

#[allow(dead_code)]
#[path = "../diag.rs"]
mod diag;

#[allow(dead_code)]
#[path = "../lexer.rs"]
mod lexer;

#[allow(dead_code)]
#[path = "../parser.rs"]
mod parser;

#[allow(dead_code)]
#[path = "../pnbi.rs"]
mod pnbi;

#[allow(dead_code)]
#[path = "../ty.rs"]
mod ty;

#[allow(dead_code)]
#[path = "../builtin.rs"]
mod builtin;

#[allow(dead_code)]
#[path = "../ide_frontend.rs"]
mod ide_frontend;

#[allow(dead_code)]
#[path = "../form_design.rs"]
mod form_design;

// IDE 的「添加 DLL 库」向导和命令行 `pnb dll import` 共用同一份 PE 导出表解析，
// 不各写一套：否则两边生成的 deps/<别名>.pnb 会不一致。
#[allow(dead_code)]
#[path = "../dll_import.rs"]
mod dll_import;

#[path = "test_mode.rs"]
mod test_mode;

#[path = "ide_probe.rs"]
mod ide_probe;
mod ide_crash;
mod ide_backup;
mod ide_clipboard;
mod ide_backend;
mod ide_commands;
mod ide_state;
// 单实例（C14）：命名互斥体 + 请求文件转发，双击文件交给已开窗口。
mod single_instance;
/// Windows 任务栏图标（AUMID + ICON_BIG）。别把它塞进 `single_instance`：
/// 那个模块管"只跑一份"，这个管"跑起来长什么样"，混在一起以后没法单独改。
mod taskbar;
mod ide_debug_view;
mod ide_designer_ui;
mod ide_editor_util;
mod ide_widgets;
mod ide_krait;
mod ide_rename;
mod ide_bus;
mod ide_fs;
mod firstrun;
use ide_clipboard::*;
use ide_backend::*;
use ide_state::*;
use ide_debug_view::*;
use ide_designer_ui::*;
use ide_editor_util::*;
use ide_widgets::*;

use builtin_types::BUILTIN_TYPES;
use form_design::{DesignerForm, WidgetKind};
use ide_frontend::{completion_candidates, validate_source, KEYWORDS};

const APP_NAME: &str = "Antumbra Studio";
const APP_VERSION: &str = "v0.1.0";
const DFRISC_BLUE: Color32 = Color32::from_rgb(27, 58, 92);
const DFRISC_ORANGE: Color32 = Color32::from_rgb(240, 122, 30);
const DFRISC_SILVER: Color32 = Color32::from_rgb(192, 198, 206);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThemeMode {
    Dark,
    Light,
    /// 高对比度：纯黑底 + 纯白字 + 高饱和语法色，给低视力与强光环境用。
    /// 走深色底座（标题栏/滚动条不用另画一套），但配色全部拉满。
    Contrast,
}

impl ThemeMode {
    fn id(self) -> u8 {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::Contrast => 2,
        }
    }

    fn is_dark(self) -> bool {
        matches!(self, Self::Dark | Self::Contrast)
    }

    /// 主题循环：深 → 浅 → 高对比 → 深。菜单与 `theme` 命令共用这一处。
    fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::Contrast,
            Self::Contrast => Self::Dark,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Dark => "Antumbra 深色",
            Self::Light => "Antumbra 浅色",
            Self::Contrast => "Antumbra 高对比度",
        }
    }
}

#[derive(Clone, Copy)]
enum EditAction {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    SelectAll,
}

struct Palette {
    bg: Color32,
    panel: Color32,
    panel_alt: Color32,
    editor_bg: Color32,
    border: Color32,
    text: Color32,
    muted: Color32,
    accent: Color32,
    accent_dim: Color32,
    hover: Color32,
    selection_text: Color32,
    on_accent: Color32,
    green: Color32,
    red: Color32,
    amber: Color32,
    keyword: Color32,
    ty: Color32,
    string: Color32,
    number: Color32,
    comment: Color32,
    func: Color32,
    status_bg: Color32,
    status_text: Color32,
}

static THEME: AtomicU8 = AtomicU8::new(0);

static DARK: Palette = Palette {
    // Visual Studio 2022 深色主题的官方口径：
    // 窗口 #1E1E1E、面板 #252526、工具栏/标题 #2D2D30、分隔线 #3F3F46、强调 #007ACC。
    bg: Color32::from_rgb(30, 30, 30),
    panel: Color32::from_rgb(37, 37, 38),
    panel_alt: Color32::from_rgb(45, 45, 48),
    editor_bg: Color32::from_rgb(30, 30, 30),
    border: Color32::from_rgb(63, 63, 70),
    text: Color32::from_rgb(212, 212, 212),
    muted: Color32::from_rgb(153, 153, 153),
    accent: Color32::from_rgb(0, 122, 204),
    accent_dim: Color32::from_rgb(38, 79, 120),
    hover: Color32::from_rgb(63, 63, 70),
    selection_text: Color32::from_rgb(255, 255, 255),
    on_accent: Color32::from_rgb(255, 255, 255),
    green: Color32::from_rgb(106, 153, 85),
    red: Color32::from_rgb(244, 135, 113),
    amber: Color32::from_rgb(220, 220, 170),
    keyword: Color32::from_rgb(86, 156, 214),
    ty: Color32::from_rgb(78, 201, 176),
    string: Color32::from_rgb(206, 145, 120),
    number: Color32::from_rgb(181, 206, 168),
    comment: Color32::from_rgb(106, 153, 85),
    func: Color32::from_rgb(220, 220, 170),
    status_bg: Color32::from_rgb(0, 122, 204),
    status_text: Color32::from_rgb(255, 255, 255),
};

static LIGHT: Palette = Palette {
    // Visual Studio 2022 浅色主题：窗口 #F3F3F3、面板 #EFEFEF、强调 #007ACC。
    bg: Color32::from_rgb(243, 243, 243),
    panel: Color32::from_rgb(239, 239, 239),
    panel_alt: Color32::from_rgb(229, 229, 229),
    editor_bg: Color32::from_rgb(255, 255, 255),
    border: Color32::from_rgb(204, 204, 204),
    text: Color32::from_rgb(30, 30, 30),
    muted: Color32::from_rgb(110, 110, 110),
    accent: Color32::from_rgb(0, 122, 204),
    accent_dim: Color32::from_rgb(173, 214, 255),
    hover: Color32::from_rgb(229, 241, 251),
    selection_text: Color32::from_rgb(30, 30, 30),
    on_accent: Color32::from_rgb(255, 255, 255),
    green: Color32::from_rgb(0, 128, 0),
    red: Color32::from_rgb(163, 21, 21),
    amber: Color32::from_rgb(121, 94, 38),
    keyword: Color32::from_rgb(0, 0, 255),
    ty: Color32::from_rgb(43, 145, 175),
    string: Color32::from_rgb(163, 21, 21),
    number: Color32::from_rgb(9, 134, 88),
    comment: Color32::from_rgb(0, 128, 0),
    func: Color32::from_rgb(121, 94, 38),
    status_bg: Color32::from_rgb(0, 122, 204),
    status_text: Color32::from_rgb(255, 255, 255),
};

static CONTRAST: Palette = Palette {
    // 高对比度：底 #000000、字 #FFFFFF、强调 #FFD400（黄）。
    // 语法色取"黑白之外仍能彼此分开"的一组：青 / 亮绿 / 橙 / 品红。
    bg: Color32::from_rgb(0, 0, 0),
    panel: Color32::from_rgb(0, 0, 0),
    panel_alt: Color32::from_rgb(12, 12, 12),
    editor_bg: Color32::from_rgb(0, 0, 0),
    border: Color32::from_rgb(255, 255, 255),
    text: Color32::from_rgb(255, 255, 255),
    muted: Color32::from_rgb(200, 200, 200),
    accent: Color32::from_rgb(255, 212, 0),
    accent_dim: Color32::from_rgb(74, 62, 0),
    hover: Color32::from_rgb(38, 38, 38),
    selection_text: Color32::from_rgb(0, 0, 0),
    on_accent: Color32::from_rgb(0, 0, 0),
    green: Color32::from_rgb(0, 255, 0),
    red: Color32::from_rgb(255, 90, 90),
    amber: Color32::from_rgb(255, 212, 0),
    keyword: Color32::from_rgb(0, 240, 255),
    ty: Color32::from_rgb(0, 255, 128),
    string: Color32::from_rgb(255, 160, 0),
    number: Color32::from_rgb(180, 255, 120),
    comment: Color32::from_rgb(190, 190, 190),
    func: Color32::from_rgb(255, 230, 90),
    status_bg: Color32::from_rgb(0, 0, 0),
    status_text: Color32::from_rgb(255, 212, 0),
};

fn pal() -> &'static Palette {
    match THEME.load(Ordering::Relaxed) {
        1 => &LIGHT,
        2 => &CONTRAST,
        _ => &DARK,
    }
}

fn rgb_of(c: Color32) -> (u8, u8, u8) {
    (c.r(), c.g(), c.b())
}

fn theme_file() -> Option<PathBuf> {
    env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Antumbra").join("studio.theme"))
}

fn legacy_theme_file() -> Option<PathBuf> {
    // 旧版把主题放在 %APPDATA%\Penumbra 下。改名后先读新路径，读不到才回退旧路径，
    // 免得用户刚设好的深浅色被一次改名重置。
    env::var_os("APPDATA").map(|dir| PathBuf::from(dir).join("Penumbra").join("studio.theme"))
}

fn load_theme() -> ThemeMode {
    let read = |p: PathBuf| fs::read_to_string(p).ok();
    let mut text = theme_file().and_then(|p| read(p));
    if text.is_none() {
        text = legacy_theme_file().and_then(|p| read(p));
    }
    match text {
        Some(t) if t.trim().eq_ignore_ascii_case("light") => ThemeMode::Light,
        Some(t)
            if t.trim().eq_ignore_ascii_case("contrast")
                || t.trim().eq_ignore_ascii_case("high-contrast") =>
        {
            ThemeMode::Contrast
        }
        Some(_) => ThemeMode::Dark,
        // 用户从没选过主题：跟系统走。系统开了高对比度就用墨白，
        // 否则用深色——这是"没偏好"时的默认，不是替用户做主。
        None => {
            if system_high_contrast() {
                ThemeMode::Contrast
            } else {
                ThemeMode::Dark
            }
        }
    }
}

/// 系统是否开了"高对比度"。
///
/// 读 `SPI_GETHIGHCONTRAST`：这是读屏用户最常用的开关，开了以后
/// 应用还坚持自己的浅色方案，等于把可读性最好的那套配色藏起来。
#[cfg(windows)]
fn system_high_contrast() -> bool {
    use windows_sys::Win32::UI::Accessibility::HIGHCONTRASTW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, SPI_GETHIGHCONTRAST,
    };
    const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            std::mem::size_of::<HIGHCONTRASTW>() as u32,
            &mut hc as *mut HIGHCONTRASTW as *mut core::ffi::c_void,
            0,
        )
    };
    ok != 0 && (hc.dwFlags & HCF_HIGHCONTRASTON) != 0
}

#[cfg(not(windows))]
fn system_high_contrast() -> bool {
    false
}

/// 每两秒看一次系统高对比度开关；用户自己选过主题就不再跟随。
///
/// 返回 `Some(想要的模式)` 表示"该跟着切了"，由调用方去应用——
/// 这里不做切换，是因为切换要碰 egui 上下文和状态行。
fn system_theme_wish() -> Option<ThemeMode> {
    use std::sync::{Mutex, OnceLock};
    static LAST: OnceLock<Mutex<std::time::Instant>> = OnceLock::new();
    let cell = LAST.get_or_init(|| Mutex::new(std::time::Instant::now()));
    {
        let Ok(mut t) = cell.lock() else { return None };
        if t.elapsed() < Duration::from_secs(2) {
            return None;
        }
        *t = std::time::Instant::now();
    }
    // 新旧两处只要有一个主题文件，就说明用户自己选过，不再跟随系统。
    let explicit = theme_file().map(|p| p.exists()).unwrap_or(false)
        || legacy_theme_file().map(|p| p.exists()).unwrap_or(false);
    if explicit {
        return None;
    }
    Some(if system_high_contrast() {
        ThemeMode::Contrast
    } else {
        ThemeMode::Dark
    })
}


fn save_theme(mode: ThemeMode) {
    let Some(path) = theme_file() else {
        return;
    };
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let text = match mode {
        ThemeMode::Dark => "dark",
        ThemeMode::Light => "light",
        ThemeMode::Contrast => "contrast",
    };
    let _ = fs::write(path, text);
}


fn is_ident_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 当前光标前这一行是否仍是代码（不在字符串或注释里）。
/// 自动补全只在代码上下文弹出，避免在注释和字符串里打断输入。
fn completion_scan<I: Iterator<Item = char>>(chars: I) -> bool {
    let mut in_string = false;
    let mut escaped = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;
    let mut chars = chars.peekable();
    while let Some(c) = chars.next() {
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
            }
            continue;
        }
        if in_block_comment {
            if c == '*' && chars.peek() == Some(&'/') {
                chars.next();
                in_block_comment = false;
            }
            continue;
        }
        if escaped {
            escaped = false;
            continue;
        }
        if in_string {
            if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '/' => match chars.peek() {
                Some('/') => {
                    chars.next();
                    in_line_comment = true;
                }
                Some('*') => {
                    chars.next();
                    in_block_comment = true;
                }
                _ => {}
            },
            _ => {}
        }
    }
    !in_string && !in_line_comment && !in_block_comment
}

#[cfg(test)]
fn completion_context_is_code(text: &str) -> bool {
    completion_scan(text.chars())
}

fn completion_at_is_code(text: &str, char_index: usize) -> bool {
    completion_scan(text.chars().take(char_index))
}

#[derive(Clone, Default)]
struct CompletionState {
    open: bool,
    selected: usize,
    word: String,
    dismissed_word: Option<String>,
}

impl CompletionState {
    fn load(ui: &egui::Ui, editor_id: egui::Id) -> Self {
        ui.data(|data| data.get_temp(editor_id.with("pnb_completion_state")))
            .unwrap_or_default()
    }

    fn store(self, ui: &egui::Ui, editor_id: egui::Id) {
        ui.data_mut(|data| data.insert_temp(editor_id.with("pnb_completion_state"), self));
    }
}

/// 光标前的标识符片段，返回字符下标范围和片段本身。
fn completion_word(text: &str, cursor: usize) -> (std::ops::Range<usize>, String) {
    let cursor = cursor.min(text.chars().count());
    let start = text
        .chars()
        .take(cursor)
        .enumerate()
        .filter(|&(_, c)| !is_ident_char(c))
        .last()
        .map(|(index, _)| index + 1)
        .unwrap_or(0);
    (start..cursor, text.chars().skip(start).take(cursor - start).collect())
}

/// 把光标前的标识符片段替换为补全候选，返回新光标位置。
fn replace_completion_word(
    text: &mut String,
    char_range: &std::ops::Range<usize>,
    insert: &str,
) -> usize {
    let byte_start = text
        .char_indices()
        .nth(char_range.start)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    let byte_end = text
        .char_indices()
        .nth(char_range.end)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    text.replace_range(byte_start..byte_end, insert);
    char_range.start + insert.chars().count()
}

/// Penumbra 代码编辑区的补全候选：关键字、内建类型、本文件声明符号、常用成员。
fn completion_items(text: &str, word: &str, cursor: usize) -> Vec<(String, &'static str)> {
    let cursor_line = text
        .chars()
        .take(cursor.min(text.chars().count()))
        .filter(|&c| c == '\n')
        .count()
        + 1;
    completion_candidates("<editor>", text, cursor_line, word)
        .into_iter()
        .map(|candidate| (candidate.label, candidate.kind))
        .collect()
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobKind {
    Check,
    Build,
    Run,
    Disassemble,
    /// 外挂的 CLI 子命令（cabi/abi/pack/types…），输出原样进控制台。
    Tool,
}

impl JobKind {
    fn label(self) -> &'static str {
        match self {
            JobKind::Check => "检查",
            JobKind::Build => "构建",
            JobKind::Run => "运行",
            JobKind::Disassemble => "反汇编",
            JobKind::Tool => "命令",
        }
    }
    fn verb(self) -> &'static str {
        match self {
            JobKind::Check => "check",
            JobKind::Build => "build",
            JobKind::Run => "run",
            JobKind::Disassemble => "dis",
            JobKind::Tool => "",
        }
    }

    /// `kc` 的子命令名和 `pnb` 不完全一样：反汇编是 `disasm`。
    fn krait_verb(self) -> &'static str {
        match self {
            JobKind::Disassemble => "disasm",
            JobKind::Tool => "",
            other => other.verb(),
        }
    }
}

struct JobResult {
    kind: JobKind,
    ok: bool,
    output: String,
    silent: bool,
    /// 这次任务是 `kc` 跑的（Krait），输出与诊断格式和 `pnb` 不同。
    krait: bool,
    /// 进程根本没起来（编译器路径错）。这时别把上一次的日志冲掉，
    /// 只把“起不来”的原因追加进去。
    spawn_failed: bool,
}

#[derive(Clone)]
enum Pending {
    Quit,
    CloseDoc(usize, String),
    SwitchProject(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BottomTab {
    Output,
    Errors,
    Intermediate,
}

#[derive(Clone)]
struct Document {
    id: u64,
    path: Option<PathBuf>,
    code: String,
    dirty: bool,
    cursor_line: usize,
    cursor_col: usize,
    jump_line: Option<usize>,
    designer: Option<DesignerForm>,
    /// 还没落盘时的标签名：Krait 工作区里新建的是 `.krt`，不能一律写成 `.pnb`。
    untitled: &'static str,
    /// 上次读/写磁盘时的 `(mtime 毫秒, 字节数)`。用来发现“文件在 IDE 外被改过”，
    /// 免得自动保存把别人刚提交的版本悄悄盖掉。
    disk_stamp: Option<(u64, u64)>,
    /// 上次读/写磁盘时的内容指纹。mtime 可能被工具保留、或精度不够，
    /// 保存前再比一次内容，才不会把外部改动当成自己写的。
    disk_hash: Option<u64>,
    /// 高亮排版缓存：文本指纹 + 字号 + 主题 → 已排好的 Galley。
    /// 25 000 行的文件每帧重新分词要二十多毫秒，光标闪一下都卡。
    highlight_cache: Rc<std::cell::RefCell<Option<CachedHighlight>>>,
    /// 行号槽也有同样的问题：25000 行每帧重排一遍行号会白烧 CPU。
    gutter_cache: Rc<std::cell::RefCell<Option<CachedHighlight>>>,
}

struct CachedHighlight {
    hash: u64,
    font_size: f32,
    dark: bool,
    wrap_width: f32,
    galley: Arc<egui::Galley>,
}

/// 行号槽缓存键：行数、断点集合、当前执行行、字号与主题任一变化都要重排。
fn gutter_hash(
    lines: usize,
    breaks: &BTreeSet<u32>,
    debug_line: Option<u32>,
    font_size: f32,
    dark: bool,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut mix = |v: u64| {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(lines as u64);
    for line in breaks {
        mix(*line as u64);
    }
    mix(debug_line.map(|l| l as u64 + 1).unwrap_or(0));
    mix(font_size.to_bits() as u64);
    mix(dark as u64);
    h
}

fn code_hash(text: &str) -> u64 {
    // FNV-1a：够快，用来判“内容有没有变”，不用于安全。
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for b in text.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// `.viproj` 是当前界面设计格式；`.pnbform` 作为旧版由解析器自动迁移。
fn is_design_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("viproj") || ext.eq_ignore_ascii_case("pnbform")
}

impl Document {
    fn new(id: u64, path: Option<PathBuf>, code: String) -> Self {
        let designer = path
            .as_ref()
            .filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(is_design_ext)
            })
            .map(|_| DesignerForm::parse_viproj(&code).0);
        let disk_stamp = path.as_deref().and_then(file_stamp);
        let disk_hash = if path.is_some() {
            Some(code_hash(&code))
        } else {
            None
        };
        Self {
            id,
            path,
            code,
            dirty: false,
            cursor_line: 1,
            cursor_col: 1,
            jump_line: None,
            designer,
            untitled: "未命名.pnb",
            disk_stamp,
            disk_hash,
            highlight_cache: Rc::new(std::cell::RefCell::new(None)),
            gutter_cache: Rc::new(std::cell::RefCell::new(None)),
        }
    }
    fn titled(mut self, untitled: &'static str) -> Self {
        self.untitled = untitled;
        self
    }
    fn is_designer(&self) -> bool {
        self.path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .is_some_and(is_design_ext)
    }
    fn title(&self) -> String {
        self.path
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| self.untitled.to_string())
    }
    fn ext(&self) -> &str {
        self.path
            .as_ref()
            .and_then(|p| p.extension())
            .and_then(|s| s.to_str())
            .unwrap_or_else(|| self.untitled.rsplit('.').next().unwrap_or("pnb"))
    }
    /// 断点归属键：同一路径开两个标签共用一份断点，未命名文档才按 id 分开。
    fn break_key(&self) -> String {
        match &self.path {
            Some(path) => path.to_string_lossy().to_string(),
            None => format!("untitled:{}", self.id),
        }
    }
    /// 源文件声明的模块名。编译器 `@@STOP` 给的是 `module::func`，
    /// 只有同模块的文档才该显示这一行。
    fn module_name(&self) -> String {
        for raw in self.code.lines().take(200) {
            let line = raw.trim_start_matches('\u{feff}').trim_start();
            if line.starts_with("//") || line.starts_with('#') || line.is_empty() {
                continue;
            }
            for kw in ["namespace ", "module "] {
                if let Some(rest) = line.strip_prefix(kw) {
                    let name = rest
                        .trim()
                        .trim_end_matches('{')
                        .trim_end_matches(';')
                        .trim();
                    if !name.is_empty()
                        && name
                            .chars()
                            .all(|c| c.is_alphanumeric() || c == '.' || c == '_')
                    {
                        return name.to_string();
                    }
                }
            }
        }
        self.path
            .as_ref()
            .and_then(|p| p.file_stem())
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "main".to_string())
    }
}

#[derive(Default)]
struct DesignerAction {
    changed: bool,
    generate: bool,
    save: bool,
    /// 工具条或 Ctrl+Z 请求撤销一步。
    undo: bool,
    /// 工具条或 Ctrl+Shift+Z / Ctrl+Y 请求重做一步。
    redo: bool,
}

/// 设计器的撤销/重做栈：存整份表单快照。
///
/// 为什么是快照而不是命令流：设计器的每次改动（拖动、改属性、删控件、绑事件）
/// 都同时动结构、几何和事件表，写成命令容易漏字段；整份克隆最笨但不会错，
/// 表单规模在几百个控件以内，克隆开销可以忽略。上限 64 步，超出丢最旧的。
#[derive(Clone, Default)]
struct DesignerHistory {
    undo: Vec<DesignerForm>,
    redo: Vec<DesignerForm>,
}

const DESIGNER_HISTORY_LIMIT: usize = 64;

/// IDE 的「添加 DLL 库」向导状态。
///
/// 和命令行 `pnb dll import` 是一回事，只是把参数做成窗口：选一枚 .dll，
/// 读出导出表，写出 `deps/<别名>.pnb`，再登记进工程 `[references] dlls`。
struct DllWizard {
    path: String,
    /// 留空则按文件名自动推导（user32.dll → User32）。
    alias: String,
    message: String,
    ok: bool,
}

impl Default for DllWizard {
    fn default() -> Self {
        Self {
            path: String::new(),
            alias: String::new(),
            message: "选一枚 .dll：向导读导出表，生成 deps/<别名>.pnb 并登记到工程。".into(),
            ok: false,
        }
    }
}

/// 别名必须是合法标识符：非 ASCII 字母数字下划线换下划线，首位是数字则补 `_`，
/// 首字母大写（和命令行推导出来的风格一致）。空串退回 `Dll`。
fn sanitize_alias(raw: &str) -> String {
    let mut s = String::new();
    for (i, c) in raw.chars().enumerate() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if i == 0 && c.is_ascii_digit() {
                s.push('_');
            }
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('_') {
            s.push('_');
        }
    }
    let trimmed = s.trim_end_matches('_').to_string();
    if trimmed.is_empty() {
        return "Dll".into();
    }
    // 首字符是数字时补下划线，否则生成出来的 `type 2foo = ...` 不是合法声明
    let with_head = if trimmed.starts_with(|c: char| c.is_ascii_digit()) {
        format!("_{trimmed}")
    } else {
        trimmed
    };
    let mut cs = with_head.chars();
    match cs.next() {
        Some(f) => f.to_ascii_uppercase().to_string() + cs.as_str(),
        None => "Dll".into(),
    }
}

impl DesignerHistory {
    fn record(&mut self, before: DesignerForm) {
        self.undo.push(before);
        if self.undo.len() > DESIGNER_HISTORY_LIMIT {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn undo_step(&mut self, current: &DesignerForm) -> Option<DesignerForm> {
        let prev = self.undo.pop()?;
        self.redo.push(current.clone());
        Some(prev)
    }

    fn redo_step(&mut self, current: &DesignerForm) -> Option<DesignerForm> {
        let next = self.redo.pop()?;
        self.undo.push(current.clone());
        Some(next)
    }
}

#[derive(Clone)]
struct DesignerViewState {
    filter: String,
    zoom: f32,
    show_grid: bool,
    events_tab: bool,
}

impl Default for DesignerViewState {
    fn default() -> Self {
        Self {
            filter: String::new(),
            zoom: 1.0,
            show_grid: true,
            events_tab: false,
        }
    }
}

#[derive(Clone)]
struct Diagnostic {
    file: String,
    line: usize,
    error: bool,
    message: String,
}

#[derive(Clone)]
struct OutlineItem {
    line: usize,
    indent: usize,
    kind: &'static str,
    name: String,
}

#[derive(Clone)]
struct SearchHit {
    path: PathBuf,
    line: usize,
    preview: String,
}

/// 内容指纹：判断“这段代码分析过没有”，避免同一份内容反复跑编译器。
fn code_stamp(id: u64, code: &str) -> (u64, u64) {
    let mut hash = 0u64;
    for byte in code.as_bytes() {
        hash = hash.wrapping_mul(131).wrapping_add(*byte as u64);
    }
    (id, hash)
}

/// 轻量大纲扫描：只认声明行，不调用完整解析器，保证大文件下也不会卡编辑。
fn outline_items(code: &str) -> Vec<OutlineItem> {
    let mut out = Vec::new();
    for (index, raw) in code.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty()
            || line.starts_with("//")
            || line.starts_with("/*")
            || line.starts_with('*')
            || line.starts_with('#')
        {
            continue;
        }
        let decl = line
            .rsplit_once("] ")
            .map(|(_, rest)| rest.trim())
            .unwrap_or(line);
        let indent = raw.len() - raw.trim_start().len();
        let (kind, name) = if let Some(rest) = decl.strip_prefix("namespace ") {
            ("namespace", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("struct ") {
            ("struct", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("class ") {
            ("class", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("enum ") {
            ("enum", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("trait ") {
            ("trait", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("impl ") {
            ("impl", first_name(rest))
        } else if let Some(rest) = decl.strip_prefix("fn ") {
            ("fn", first_name(rest))
        } else if let Some((name, _)) = function_name(decl) {
            ("fn", name)
        } else {
            continue;
        };
        if name.is_empty() || name.starts_with('{') {
            continue;
        }
        out.push(OutlineItem {
            line: index + 1,
            indent,
            kind,
            name,
        });
    }
    out
}

fn first_name(text: &str) -> String {
    text.split(|c: char| c.is_whitespace() || c == '(' || c == '{' || c == '<' || c == ':')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches(|c: char| matches!(c, ';' | ',' | ')' | '}'))
        .to_string()
}

fn function_name(line: &str) -> Option<(String, usize)> {
    // 逐个看每个 `(`：泛型返回类型 `Result<(), WinError> Main()` 里也有括号，
    // 只有“括号后面紧跟函数体/返回类型”的那个才是声明的参数表。
    for (open, ch) in line.char_indices() {
        if ch != '(' {
            continue;
        }
        let before = line[..open].trim_end();
        if before.is_empty() || before.contains('=') {
            continue;
        }
        // 调用形如 `app.Push(`：名字前面是点，直接跳过。
        if before.ends_with('.') {
            continue;
        }
        let mut depth = 0i32;
        let mut close = None;
        for (i, c) in line[open..].char_indices() {
            match c {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            continue;
        };
        let tail = line[close + 1..].trim_start();
        // 声明后面只能跟函数体、返回类型或分号；语句里的调用没有这些尾巴。
        let declarative = tail.is_empty()
            || tail.starts_with('{')
            || tail.starts_with(';')
            || tail.starts_with("->")
            || tail.starts_with(':')
            || tail.starts_with("returns")
            || tail.starts_with("throws")
            || tail.starts_with('[');
        if !declarative {
            continue;
        }
        let name = before.split_whitespace().last()?.trim();
        let head = before[..before.len() - name.len()].trim_end();
        // `return Ok(());` 这类语句的括号也长得像参数表，靠前一个词把它挡掉。
        let prev = head.split_whitespace().last().unwrap_or("");
        if ["return", "let", "new", "await", "else", "in"].contains(&prev) {
            continue;
        }
        let bare = name
            .rsplit(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("");
        if bare.is_empty() {
            continue;
        }
        const NOT_FN: &[&str] = &[
            "if", "for", "while", "switch", "match", "return", "let", "using", "try", "catch",
            "finally", "case", "default", "do", "else", "guard", "sizeof", "typeof", "new",
        ];
        if NOT_FN.contains(&bare) {
            continue;
        }
        return Some((bare.to_string(), open));
    }
    None
}

#[derive(Clone)]
enum FsNode {
    Dir(String, Vec<FsNode>),
    File(PathBuf, String),
}

#[derive(Clone, Debug)]
struct DebugFrameView {
    index: usize,
    name: String,
    line: u32,
}

struct DebugSession {
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<String>,
    stopped: bool,
    ended: bool,
    line: u32,
    /// `@@STOP` 里的模块名；多文件工程用它决定执行行画在哪个标签。
    module: Option<String>,
    function: String,
    frames: Vec<DebugFrameView>,
    locals: Vec<(usize, String)>,
}

struct SelfCheckReport {
    at: String,
    rows: Vec<ide_probe::CheckRow>,
}

impl SelfCheckReport {
    fn counts(&self) -> (usize, usize, usize) {
        let pass = self.rows.iter().filter(|r| r.level == ide_probe::Level::Pass).count();
        let warn = self.rows.iter().filter(|r| r.level == ide_probe::Level::Warn).count();
        let fail = self.rows.iter().filter(|r| r.level == ide_probe::Level::Fail).count();
        (pass, warn, fail)
    }
}

/// 界面上的“语言”只有两种。工程、诊断、构建都先问它，避免把另一门语言的
/// 语法和工具链套过来。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lang {
    Penumbra,
    Krait,
}

impl Lang {
    fn label(self) -> &'static str {
        match self {
            Self::Penumbra => "Penumbra",
            Self::Krait => "Krait",
        }
    }

    fn of_path(path: &Path) -> Option<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match ext.as_str() {
            "pnb" | "pnbi" | "pnbproj" | "pnbform" | "viproj" | "pnbsln" => Some(Self::Penumbra),
            "krt" | "kproj" => Some(Self::Krait),
            _ => None,
        }
    }

    fn template(self) -> &'static str {
        match self {
            Self::Penumbra => "console",
            Self::Krait => "krait",
        }
    }
}

/// 工程扫描在后台跑，带序号：只认最后一次请求的结果，切工程时旧结果直接丢。
struct ScanResult {
    seq: u64,
    files: Vec<PathBuf>,
}

/// 后台格式化的结果：回到界面线程再改进文档，避免 `kc fmt` 卡住一帧。
struct FmtResult {
    path: PathBuf,
    result: Result<String, String>,
}

/// 项目内搜索的结果。逐文件读盘放后台，界面只等最后一份。
struct SearchDone {
    seq: u64,
    hits: Vec<SearchHit>,
}

/// 大文件在后台读：几十 MB 的日志/生成物用 `read_to_string` 会冻住窗口。
struct OpenedDoc {
    path: PathBuf,
    result: Result<String, std::io::Error>,
}

/// Krait 调试入口的草稿：CLI 的 `kc run --break/--step/--async-threads`
/// 在 IDE 里没有别的输入框可用，单独开一个小窗把它们摆出来。
#[derive(Default)]
struct KraitRunDialog {
    line: String,
    step: String,
    threads: String,
}

/// VS 式属性页：左边一列页签，右边一页只放一类设置。
const PENUMBRA_PROP_PAGES: [(&str, &str); 5] = [
    ("应用程序", "程序集名称、入口文件与输出类型；按“应用”才写回 .pnbproj。"),
    ("生成", "输出目录、编译器与不安全代码开关；各配置的产物路径在“生成配置”里。"),
    ("源文件", "源码根目录、额外模块与构建时要排除的目录。"),
    ("引用", "引用的 .pnbdll 类库；构建时会复制到输出目录。"),
    ("生成配置", "Debug / Release 等配置各自的输出目录。"),
];
const KRAIT_PROP_PAGES: [(&str, &str); 3] = [
    ("应用程序", "kc 读取的 name / src / outDir；相对路径以 .kproj 所在目录为准。"),
    ("生成", "Krait 由 kc 直接构建，没有 Debug/Release 与后端选项。"),
    ("引用", "krait.toml 的 [dependencies]：构建与 kc pkg verify 按它找库。"),
];

/// 一个窗口只服务一种工作区：Penumbra 工程、Krait 工程，或者只是打开了一个目录。
/// 之前是两个 `Option` 并存，切换工程时旧的那个忘了清就会串味；收成一个枚举后，
/// “当前是什么工程”只有一个答案，构建/运行/属性页也不必各自判两次。
#[derive(Clone)]
enum Workspace {
    Files,
    Penumbra(Box<project::ProjectConfig>),
    Krait(ide_krait::KraitProject),
}

impl Workspace {
    fn penumbra(&self) -> Option<&project::ProjectConfig> {
        match self {
            Self::Penumbra(p) => Some(p.as_ref()),
            _ => None,
        }
    }

    fn krait(&self) -> Option<&ide_krait::KraitProject> {
        match self {
            Self::Krait(p) => Some(p),
            _ => None,
        }
    }

    fn is_files(&self) -> bool {
        matches!(self, Self::Files)
    }

    fn name(&self) -> Option<String> {
        match self {
            Self::Files => None,
            Self::Penumbra(p) => Some(p.name.clone()),
            Self::Krait(p) => Some(format!("{}（Krait）", p.name)),
        }
    }

    fn file(&self) -> Option<PathBuf> {
        match self {
            Self::Files => None,
            Self::Penumbra(p) => Some(p.file.clone()),
            Self::Krait(p) => Some(p.path.clone()),
        }
    }
}

/// F2 重命名对话框：旧名从光标处取，新名手输，先预览命中再一次性落盘。
#[derive(Default)]
struct RenameDialog {
    open: bool,
    from: String,
    to: String,
    focus: bool,
    preview: Vec<ide_rename::Hit>,
    note: String,
    /// 预览之后又改了名字，预览就作废，免得看着旧清单替换新名字。
    stale: bool,
}

/// Krait 工程属性的编辑草稿：三个 `kc` 会读的字段，写回时只换这几行。
#[derive(Clone, PartialEq, Eq)]
struct KraitPropsDraft {
    path: PathBuf,
    name: String,
    src: String,
    out_dir: String,
}

/// 输出面板的上限：超过就只留末尾，并明说省略了多少。
/// 一个跑飞的循环能往 stdout 里灌几百 MB，不设限会让 egui 每帧重排整段文本。
const OUTPUT_MAX_LINES: usize = 20_000;
const OUTPUT_MAX_BYTES: usize = 4 * 1024 * 1024;
/// 控制台每帧只排版末尾这么多行；完整日志仍在 `output` 里，复制菜单给全文。
/// 不设这个上限时，跑飞的程序能把 4 MB 日志每帧重排一遍，界面直接卡死。
const OUTPUT_RENDER_LINES: usize = 1200;
const OUTPUT_RENDER_BYTES: usize = 256 * 1024;
/// 超过这个大小就不做分词高亮，只上单色：几十万字节的文件每键全量重排
/// 会把编辑器拖到没法用，宁可少颜色也要能打字。
const HIGHLIGHT_MAX_BYTES: usize = 128 * 1024;
/// 超过这个大小的文件在后台线程读，别让 `read_to_string` 卡住一帧。
const OPEN_ASYNC_BYTES: u64 = 2 * 1024 * 1024;
/// 子进程输出最多攒这么多字节，再多的行只计数（防止跑飞的循环吃光内存）。
const PIPE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// 取末尾窗口给 TextEdit 排版，返回 `(切片, 跳过的行数)`。
/// 从后往前数换行，同时受行数与字节数两个上限约束。
fn output_render_tail(text: &str, max_lines: usize, max_bytes: usize) -> (&str, usize) {
    let total_lines = text.lines().count();
    // 末尾的换行不是“一行”，先排除它，剩下的 [..end] 就是真实内容。
    let end = text.trim_end_matches('\n').len();
    if end == 0 {
        return ("", 0);
    }
    // start 先落在最后一行的行首，再逐行往前退。
    let mut start = text[..end].rfind('\n').map(|p| p + 1).unwrap_or(0);
    let mut lines = 1usize;
    while lines < max_lines && start > 0 && end - start < max_bytes {
        // start 是行首，start-1 必是结尾那个换行（单字节、字符边界）；
        // 退过它再找上一个换行，就是上一行行首。别用 start-2 直接减字节数：
        // 那会切进多字节字符（如全角 '）'）中间，一渲染就 panic 闪退。
        let before = &text[..start - 1];
        start = before.rfind('\n').map(|p| p + 1).unwrap_or(0);
        lines += 1;
    }
    // 行数满足但字节超了：从尾部再切到字节上限内。
    if end - start > max_bytes {
        let mut cut = end - max_bytes;
        while cut < end && !text.is_char_boundary(cut) {
            cut += 1;
        }
        while cut < end && text.as_bytes()[cut] == b'\n' {
            cut += 1;
        }
        start = start.max(cut);
    }
    let tail = &text[start..end];
    let skipped = total_lines.saturating_sub(tail.lines().count());
    (tail, skipped)
}

fn cap_output(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    let mut dropped = 0usize;
    if total > OUTPUT_MAX_LINES {
        dropped = total - OUTPUT_MAX_LINES;
        lines.drain(..dropped);
    }
    let mut body = lines.join("\n");
    if body.len() > OUTPUT_MAX_BYTES {
        let mut start = body.len() - OUTPUT_MAX_BYTES;
        while start < body.len() && !body.is_char_boundary(start) {
            start += 1;
        }
        body = body[start..].to_string();
        dropped += 1;
    }
    if dropped > 0 {
        format!(
            "…（前面 {dropped} 行、或超过 {} MB 的输出已省略，只保留末尾）\n{body}",
            OUTPUT_MAX_BYTES / 1024 / 1024
        )
    } else {
        body
    }
}

/// 文件指纹：mtime 毫秒 + 字节数。够用来发现“IDE 外被改过”，又不必读全文。
fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    ide_fs::stamp(path)
}

/// 原子写：先写同目录临时文件再改名。断电或崩溃时最坏留下一个 `.tmp`，
/// 不会把源文件截成半截。
fn write_source(path: &Path, text: &str) -> std::io::Result<()> {
    ide_fs::write_atomic(path, text)
}

/// 子进程管道泵：按行读、非法 UTF-8 用 lossy 替换而不是直接停住，
/// 同时把行写进共享缓冲（stdout/stderr 共用一个缓冲，顺序才接近控制台）。
/// 缓冲超过 8 MB 后只计数不再攒；不然一个 `while true { print }` 能把内存吃光。
fn pump_pipe<R: Read>(
    pipe: R,
    buf: Arc<Mutex<String>>,
    tx: Sender<String>,
    dropped: Arc<std::sync::atomic::AtomicUsize>,
) {
    let mut reader = BufReader::new(pipe);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\n', '\r']).to_string();
        // 入缓冲和发通道必须在同一把锁里：两个泵线程（stdout/stderr）
        // 分开做的话，界面会先收到后到的行，顺序和最终日志对不上。
        let keep = if let Ok(mut g) = buf.lock() {
            if g.len() < PIPE_MAX_BYTES {
                g.push_str(&line);
                g.push('\n');
                let _ = tx.send(line);
                true
            } else {
                false
            }
        } else {
            false
        };
        if !keep {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// 只要行、不留缓冲：调试器输出用。非 UTF-8 照样 lossy 解码，
/// 不因为一个坏字节把后面的协议行全吞掉。
fn pump_lines<R: Read, F>(pipe: R, mut map: F, tx: Sender<String>)
where
    F: FnMut(String) -> String,
{
    let mut reader = BufReader::new(pipe);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        match reader.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {}
            Err(_) => break,
        }
        let line = String::from_utf8_lossy(&raw);
        let line = line.trim_end_matches(['\n', '\r']).to_string();
        let _ = tx.send(map(line));
    }
}

/// 停一个进程连同它的子进程（native 构建会再拉 cl.exe/link.exe）。
fn kill_tree(child: &mut Child) {
    #[cfg(windows)]
    {
        let pid = child.id().to_string();
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags_hidden()
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// `Command::creation_flags` 的小包装，避免每处都写 `use`。
trait HiddenWindow {
    fn creation_flags_hidden(&mut self) -> &mut Self;
}

impl HiddenWindow for Command {
    fn creation_flags_hidden(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            self.creation_flags(CREATE_NO_WINDOW);
        }
        self
    }
}

struct IdeApp {
    root: PathBuf,
    /// 当前工作区。Penumbra / Krait / 纯目录三选一，不再允许“两个工程同时开着”。
    workspace: Workspace,
    files: Vec<PathBuf>,
    filter: String,
    documents: Vec<Document>,
    active: usize,
    /// 上一次界面帧里的活动文档；用来发现“切了标签”，好把诊断清掉。
    active_seen: usize,
    next_doc_id: u64,
    context_doc: u64,
    context_selection: Option<CCursorRange>,

    font_size: f32,
    /// 按文件类型记住的字号。Ctrl+滚轮调的是"这一类文件"，切换标签时按类型套回来。
    font_by_kind: std::collections::BTreeMap<String, f32>,
    /// 当前生效的字号属于哪一类（上次套用时的类型），避免每帧重算覆盖用户刚调的。
    font_kind: String,
    /// 刚粘贴进来的"看起来是文件路径"的内容（E20）。只在这一帧成立，点掉就没了。
    clip_path: Option<PathBuf>,
    /// 上一次看单实例请求文件的时刻（C14）。每 400ms 看一次，不必每帧读盘。
    request_poll: Instant,
    /// 副光标（A3）：char 下标，不含主光标。Alt+↑/↓ 按列增减，Esc 清空。
    multi_carets: Vec<usize>,
    theme: ThemeMode,
    brand_icon: egui::TextureHandle,
    output: String,
    /// 输出面板排版缓存：死循环刷屏时每帧重排上千行会把界面拖死。
    output_cache: Rc<std::cell::RefCell<Option<CachedHighlight>>>,
    output_ok: bool,
    busy: bool,
    job: Option<JobKind>,
    /// 当前任务是不是后台静默分析：静默任务不往输出面板里灌行，也不弹面板。
    job_silent: bool,
    /// 下一次有输出（或任务成功结束）时先把旧日志和旧诊断清掉。
    /// 起进程失败时不清，免得“编译器路径错了”顺手把上一次的构建日志抹了。
    job_clear_pending: bool,
    status: String,
    compiler: PathBuf,
    /// Krait 编译器 `kc.exe`：打开 `.krt` / `.kproj` 时用它，不碰 `pnb.exe`。
    krait: PathBuf,
    config: String,
    backend: Backend,

    show_output: bool,
    show_inspector: bool,
    debug: Option<test_mode::Auth>,
    show_debug_tools: bool,
    debug_examples: Vec<PathBuf>,
    debug_sel: usize,
    show_debug_splash: bool,
    show_test_deck: bool,
    test_log: Vec<String>,
    test_last_action: Instant,
    frame_mon: ide_probe::FrameMonitor,
    selfcheck: Option<SelfCheckReport>,
    show_layout_overlay: bool,
    debug_breaks: BTreeMap<String, BTreeSet<u32>>,
    debug_watches: BTreeMap<usize, String>,
    debug_watch_input: String,
    debug_session: Option<DebugSession>,
    pending_debug: bool,
    bottom_tab: BottomTab,
    diagnostics: Vec<Diagnostic>,
    disasm: String,
    auto_check: bool,
    /// 自动保存：停手一会儿就把改过的文件写回磁盘，改完不用记得按 Ctrl+S。
    autosave: bool,
    /// 上一次自动保存的时间，用来给状态栏“已自动保存”留一口气。
    autosaved_at: Option<Instant>,
    /// 上一次自动分析过的（文档 id，内容指纹）。内容没变就不重复编。
    checked: Option<(u64, u64)>,
    show_examples: bool,
    last_edit: Instant,
    /// 外部改动轮询节流：每秒最多读一次活动文件。
    last_disk_check: Instant,
    pending: Option<Pending>,

    find_open: bool,
    find_query: String,
    /// 上次查找用的词；换词就从光标重新开始，不接着上一处往后跳。
    find_query_last: String,
    /// 上次命中的结束位置（文档 id，字符下标）。没有它，“下一个”会一直停在
    /// 当前行的第一处，因为查找起点是行首。
    find_state: Option<(u64, usize)>,
    focus_find: bool,
    replace_open: bool,
    replace_query: String,
    focus_replace: bool,
    show_goto: bool,
    goto_query: String,
    focus_goto: bool,
    show_quick_open: bool,
    quick_query: String,
    focus_quick: bool,
    show_global_search: bool,
    global_query: String,
    focus_global: bool,
    global_results: Vec<SearchHit>,
    global_status: String,
    /// 这个窗口这次是"项目内搜索"还是"查找引用"：同一套结果列表，标题与提示不同。
    global_is_references: bool,

    show_new_project: bool,
    np_name: String,
    np_dir: String,
    /// 新建项目对话框当前选中的模板：console / lib / gui / sln / slngui。
    np_kind: String,
    /// 启动页只在本次启动的首次操作前显示；一旦打开项目或文件就收起。
    start_page: bool,
    /// 引用管理器里待添加的类库路径。
    ref_input: String,
    /// 工具 → 添加 DLL 库（向导）：`None` 表示窗口关闭。
    dll_wizard: Option<DllWizard>,
    show_about: bool,
    /// 帮助 → 崩溃报告：本地报告列表与预览（从不上传）。
    show_crash_reports: bool,
    crash_list: Vec<(std::path::PathBuf, u64, String)>,
    crash_preview: Option<String>,
    /// 启动时发现的残留备份：`(备份文件, 原文件, 内容)`。
    recovery_items: Vec<(std::path::PathBuf, std::path::PathBuf, String)>,
    show_recovery: bool,
    /// 对比视图：`(条目下标, 备份内容, 磁盘内容或空)`。
    recovery_preview: Option<(usize, String, String)>,
    /// 命令面板（A5）：Ctrl+Shift+P。
    palette_open: bool,
    /// 首次启动（A6）：欢迎动画只弹一次。
    first_run: bool,
    /// 首启动画的运行态；关闭后置空，下次强开时重新计时。
    first_run_world: Option<firstrun::World>,
    /// `--first-run=force`：调试预览，不落盘“看过”标记。
    force_first_run: bool,
    palette_query: String,
    focus_palette: bool,
    show_shortcuts: bool,
    show_dfrisc_guide: bool,
    /// 工程级重命名（F2）对话框的状态。
    rename: RenameDialog,
    settings_draft: Option<project::ProjectConfig>,
    /// 属性对话框左页签选中项与“应用”基线（和草稿比就知道脏没脏）。
    settings_page: usize,
    settings_baseline: Option<project::ProjectConfig>,
    /// Krait 工程属性草稿；`None` 表示窗口没开。
    krait_props: Option<KraitPropsDraft>,
    krait_page: usize,
    /// “引用”页编辑的 `krait.toml`（路径 + 文本）；`None` 表示属性窗没开。
    krait_manifest: Option<(PathBuf, String)>,
    /// 新增依赖的三个输入框：名字 / 版本要求 / 路径（留空表示纯版本依赖）。
    krait_dep_name: String,
    krait_dep_ver: String,
    krait_dep_path: String,
    krait_baseline: Option<KraitPropsDraft>,
    /// Krait 运行参数草稿；`None` 表示窗口没开。
    krait_run: Option<KraitRunDialog>,
    dialog_error: Option<String>,
    recent: Vec<PathBuf>,

    /// 命令总线：有 Authorization 才开机，没有就是空的 Option，一次磁盘都不碰。
    bus_auth: Option<test_mode::Auth>,
    bus_last_poll: Instant,
    bus_wait: Option<ide_bus::BusWait>,
    bus_shot: Option<(String, PathBuf)>,
    bus_shot_tx: Sender<std::sync::Arc<egui::ColorImage>>,
    bus_shot_rx: Receiver<std::sync::Arc<egui::ColorImage>>,

    tx: Sender<JobResult>,
    rx: Receiver<JobResult>,
    /// 正在跑的子进程：留给"停止"按钮 kill。`None` 表示没有前台任务在跑。
    job_child: std::sync::Arc<std::sync::Mutex<Option<Child>>>,
    /// 用户按过"停止"：等结果回来时把状态写成"已停止"，不写成失败。
    job_stopped: bool,
    /// 子进程的逐行输出：编译/运行期间实时进控制台，不用等它结束。
    job_line_tx: Sender<String>,
    job_line_rx: Receiver<String>,
    /// 文件树扫描：工作区切得快时只应用最后一次结果。
    scan_tx: Sender<ScanResult>,
    scan_rx: Receiver<ScanResult>,
    scan_seq: u64,
    scan_pending: bool,
    /// 刚打开工程：等后台扫描回来再挑第一个源文件，避免拿上一个工程的树做决定。
    open_first_after_scan: bool,
    /// 后台格式化：`kc fmt` 不占界面线程。
    fmt_tx: Sender<FmtResult>,
    fmt_rx: Receiver<FmtResult>,
    /// 项目内搜索也走后台：大工程逐文件读盘要好几秒。
    search_tx: Sender<SearchDone>,
    search_rx: Receiver<SearchDone>,
    search_seq: u64,
    search_pending: bool,
    /// 后台打开大文件：读盘不占界面线程。
    open_tx: Sender<OpenedDoc>,
    open_rx: Receiver<OpenedDoc>,
    open_pending: BTreeSet<PathBuf>,
}

impl IdeApp {
    // ---------------------------------------------------------------- 构造与启动
    fn new(
        cc: &eframe::CreationContext<'_>,
        debug: Option<test_mode::Auth>,
        open: Option<PathBuf>,
    ) -> Self {
        Self::boot(&cc.egui_ctx, debug, open)
    }

    /// 真正的构造函数：只吃一个 egui 上下文，测试里也能开一个不建窗口的实例。
    fn boot(ctx: &egui::Context, debug: Option<test_mode::Auth>, open: Option<PathBuf>) -> Self {
        let force_first_run = env::args().any(|a| a == "--first-run=force");
        let theme = load_theme();
        setup_style(ctx, theme);
        if let Some(auth) = &debug {
            auth.audit("启动 内部调试");
        }
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        // 启动不记忆上次的项目：只把工作目录当作新建项目的默认位置，
        // 项目要由用户在启动页显式新建或打开。
        let loaded: Option<project::ProjectConfig> = None;
        let root = cwd;
        let config = loaded
            .as_ref()
            .map(|p| p.default_config.clone())
            .filter(|c| {
                loaded
                    .as_ref()
                    .map(|p| p.config_names().iter().any(|n| n.eq_ignore_ascii_case(c)))
                    .unwrap_or(false)
            })
            .unwrap_or_else(|| "Debug".into());
        let compiler = loaded
            .as_ref()
            .and_then(|p| p.compiler_path())
            .filter(|p| p.is_file())
            .unwrap_or_else(|| find_compiler(&root));
        let krait = find_kc(&root);
        // 原生后端只对内部调试环境开放：没有 TestMode 凭据就是纯 VM。
        let internal = debug.is_some() || test_mode::probe().is_some();
        let backend = if internal {
            loaded
                .as_ref()
                .map(|p| Backend::from_project(&p.backend))
                .unwrap_or(Backend::Vm)
        } else {
            Backend::Vm
        };
        let entry = loaded.as_ref().map(|p| p.entry_path());
        let files = if loaded.is_some() {
            visible_files(
                scan_project_files(loaded.as_ref(), &root),
                &root,
                entry.as_deref(),
                false,
            )
        } else {
            Vec::new()
        };

        let saved = load_state();
        let (shot_tx, shot_rx) = std::sync::mpsc::channel();
        // 通道必须成对建：两个 `channel()` 的 tx/rx 各连各的，消息永远收不到。
        let (job_line_tx, job_line_rx) = mpsc::channel();
        let (job_tx, job_rx) = mpsc::channel();
        let (scan_tx, scan_rx) = mpsc::channel();
        let (fmt_tx, fmt_rx) = mpsc::channel();
        let (search_tx, search_rx) = mpsc::channel();
        let (open_tx, open_rx) = mpsc::channel();
        let brand_icon = ctx.load_texture(
            "penumbra-128",
            egui::ColorImage::from_rgba_unmultiplied(
                [128, 128],
                &include_bytes!("../../assets/penumbra-128.rgba")[..],
            ),
            egui::TextureOptions::LINEAR,
        );

        let mut app = Self {
            root,
            workspace: match loaded {
                Some(c) => Workspace::Penumbra(Box::new(c)),
                None => Workspace::Files,
            },
            files,
            filter: String::new(),
            documents: Vec::new(),
            active: 0,
            active_seen: 0,
            next_doc_id: 1,
            context_doc: 0,
            context_selection: None,
            font_size: saved.font_size.clamp(11.0, 28.0),
            font_by_kind: saved.font_by_kind.clone(),
            font_kind: String::new(),
            clip_path: None,
            request_poll: Instant::now(),
            multi_carets: Vec::new(),
            theme,
            brand_icon,
            output: String::new(),
            output_cache: Rc::new(std::cell::RefCell::new(None)),
            output_ok: true,
            busy: false,
            job: None,
            job_silent: false,
            job_clear_pending: false,
            bus_auth: test_mode::probe(),
            bus_last_poll: Instant::now(),
            bus_wait: None,
            bus_shot: None,
            bus_shot_tx: shot_tx,
            bus_shot_rx: shot_rx,
            status: "就绪".into(),
            compiler,
            krait,
            config,
            backend,
            show_output: saved.show_output,
            show_inspector: saved.show_inspector,
            show_debug_splash: false,
            show_test_deck: debug.is_some(),
            test_log: vec!["TESTMODE 内核已接管会话".into()],
            test_last_action: Instant::now(),
            frame_mon: ide_probe::FrameMonitor::new(),
            selfcheck: None,
            show_layout_overlay: false,
            debug_breaks: BTreeMap::new(),
            debug_watches: BTreeMap::new(),
            debug_watch_input: String::new(),
            debug_session: None,
            pending_debug: false,
            debug,
            show_debug_tools: false,
            debug_examples: Vec::new(),
            debug_sel: 0,
            bottom_tab: BottomTab::Output,
            diagnostics: Vec::new(),
            disasm: String::new(),
            auto_check: saved.auto_check,
            autosave: saved.autosave,
            autosaved_at: None,
            checked: None,
            show_examples: saved.show_examples,
            last_edit: Instant::now(),
            last_disk_check: Instant::now(),
            pending: None,
            find_open: false,
            find_query: String::new(),
            find_query_last: String::new(),
            find_state: None,
            focus_find: false,
            replace_open: false,
            replace_query: String::new(),
            focus_replace: false,
            show_goto: false,
            goto_query: String::new(),
            focus_goto: false,
            show_quick_open: false,
            quick_query: String::new(),
            focus_quick: false,
            show_global_search: false,
            global_query: String::new(),
            focus_global: false,
            global_results: Vec::new(),
            global_status: String::new(),
            global_is_references: false,
            show_new_project: false,
            np_name: "MyPenumbraApp".into(),
            np_dir: String::new(),
            np_kind: "console".into(),
            start_page: true,
            ref_input: String::new(),
            dll_wizard: None,
            show_about: false,
            show_crash_reports: false,
            crash_list: Vec::new(),
            crash_preview: None,
            recovery_items: Vec::new(),
            show_recovery: false,
            recovery_preview: None,
            palette_open: false,
            first_run: force_first_run || saved.first_run,
            force_first_run,
            first_run_world: None,
            palette_query: String::new(),
            focus_palette: false,
            show_shortcuts: false,
            show_dfrisc_guide: false,
            rename: RenameDialog::default(),
            settings_draft: None,
            settings_page: 0,
            settings_baseline: None,
            krait_props: None,
            krait_page: 0,
            krait_manifest: None,
            krait_dep_name: String::new(),
            krait_dep_ver: String::new(),
            krait_dep_path: String::new(),
            krait_baseline: None,
            krait_run: None,
            dialog_error: None,
            recent: saved
                .recent
                .iter()
                .map(PathBuf::from)
                .filter(|p| p.is_file())
                .take(8)
                .collect(),
            tx: job_tx,
            rx: job_rx,
            job_child: std::sync::Arc::new(std::sync::Mutex::new(None)),
            job_stopped: false,
            job_line_tx,
            job_line_rx,
            scan_tx,
            scan_rx,
            scan_seq: 0,
            scan_pending: false,
            open_first_after_scan: false,
            fmt_tx,
            fmt_rx,
            search_tx,
            search_rx,
            search_seq: 0,
            search_pending: false,
            open_tx,
            open_rx,
            open_pending: BTreeSet::new(),
        };
        if let Some(path) = open {
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_project = ext == "pnbproj";
            if is_project {
                app.load_project(&path);
            } else if ext == "kproj" {
                // 双击工程文件进来：直接把工作区切到工程的源码目录。
                app.load_krait_project(&path);
            } else {
                if app.workspace.is_files() {
                    if let Some(dir) = path.parent() {
                        if let Some(project_file) = project::find_in_dir(dir) {
                            app.load_project(&project_file);
                        }
                    }
                }
                // 从资源管理器双击进来的 .krt/.kproj：工作目录以文件所在目录为准，
                // 否则 cwd 可能是 System32，Krait 的构建产物会落到别处。
                if app.workspace.is_files() && ide_krait::is_krait_path(&path) {
                    if let Some(dir) = path.parent() {
                        if dir.is_dir() {
                            app.root = dir.to_path_buf();
                            app.files = visible_files(
                                scan_project_files(None, &app.root),
                                &app.root,
                                Some(path.as_path()),
                                false,
                            );
                        }
                    }
                }
                app.open_document(path);
            }
        }
        // 上次是不是被强杀了？有残留备份就先摆出来问一句，别默默覆盖也别默默丢弃。
        app.scan_recovery();
        app
    }

    /// 扫描未保存缓冲的残留备份。与磁盘一致的直接删（那说明已经存过），
    /// 剩下的是真正"只在内存里最后编辑过"的内容。
    fn scan_recovery(&mut self) {
        let roots: Vec<std::path::PathBuf> = {
            let mut v = Vec::new();
            if self.project_path().is_some() {
                v.push(ide_backup::backup_dir(Some(self.root.as_path())));
            }
            // 散文件也会写到用户目录，两处都看一遍。
            let user = ide_backup::backup_dir(None);
            if !v.iter().any(|p| p == &user) {
                v.push(user);
            }
            v
        };
        let mut items = Vec::new();
        for dir in roots {
            for (bak, src, text) in ide_backup::list(&dir) {
                if ide_backup::same_as_disk(&src, &text) {
                    let _ = std::fs::remove_file(&bak);
                    let _ = std::fs::remove_file(bak.with_extension("path"));
                    continue;
                }
                items.push((bak, src, text));
            }
        }
        if items.is_empty() {
            return;
        }
        ide_crash::note_op(format!("发现 {} 份未保存备份", items.len()));
        self.status = format!(
            "上次没有正常退出：有 {} 个文件的编辑没存盘，可在“恢复”窗口里处理",
            items.len()
        );
        self.recovery_items = items;
        self.show_recovery = true;
    }

    /// 编辑中的文档按秒级节流写备份；已一致/已保存的把备份删掉。
    fn backup_tick(&mut self) {
        if self.documents.is_empty() {
            return;
        }
        if self.last_edit.elapsed() < Duration::from_millis(1000) {
            return;
        }
        let dir = if self.project_path().is_some() {
            ide_backup::backup_dir(Some(self.root.as_path()))
        } else {
            ide_backup::backup_dir(None)
        };
        for d in &self.documents {
            let Some(p) = d.path.as_ref() else { continue };
            if d.dirty {
                if let Err(e) = ide_backup::write(&dir, p, &d.code) {
                    // 备份失败不影响编辑，只记一行，别弹窗打断。
                    ide_crash::note_op(format!("备份失败 {}：{e}", p.display()));
                }
            } else {
                ide_backup::remove(&dir, p);
            }
        }
    }

    fn active_doc(&self) -> Option<&Document> {
        self.documents.get(self.active)
    }

    fn active_doc_mut(&mut self) -> Option<&mut Document> {
        self.documents.get_mut(self.active)
    }

    // ---------------------------------------------------------------- 主题与外观
    fn set_theme(&mut self, ctx: &egui::Context, mode: ThemeMode) {
        if self.theme == mode {
            return;
        }
        self.theme = mode;
        apply_theme(ctx, mode);
        save_theme(mode);
        self.status = format!("主题：{}", mode.label());
    }

    /// 内部调试环境：有 TestMode 凭据（Authorization）才算。
    fn internal_mode(&self) -> bool {
        self.bus_auth.is_some()
    }

    /// 后端切换只属于 TestMode 内部台；进入普通工作台后连凭据在也不放开。
    fn backend_switch_allowed(&self) -> bool {
        self.show_test_deck && self.internal_mode()
    }

    /// 不在 TestMode 内部台就夹回 VM；工程文件里写了 native 也一样。
    fn enforce_backend(&mut self) {
        if !self.backend_switch_allowed() && self.backend != Backend::Vm {
            self.backend = Backend::Vm;
            self.status = "该后端仅供命令行与内部模式，已切回 VM 字节码".into();
        }
    }

    fn project_name(&self) -> String {
        self.workspace
            .name()
            .unwrap_or_else(|| "未打开项目".into())
    }

    fn active_path(&self) -> Option<PathBuf> {
        self.documents.get(self.active).and_then(|d| d.path.clone())
    }

    fn project_path(&self) -> Option<PathBuf> {
        self.workspace.file()
    }

    /// 只切工作区目录，不动工程（找不到工程文件时用）。
    // ---------------------------------------------------------------- 工程与目录
    fn open_directory(&mut self, dir: &Path) {
        if !self.save_all() {
            return;
        }
        self.root = dir.to_path_buf();
        self.workspace = Workspace::Files;
        self.documents.clear();
        self.active = 0;
        self.start_page = false;
        self.refresh_files();
        self.compiler = find_compiler(&self.root);
        self.krait = find_kc(&self.root);
        self.status = "已切换项目目录（未找到工程文件）".into();
    }

    /// 关工程回启动页：跟 VS 一样，关掉工程不是关掉窗口。
    fn close_project(&mut self) {
        self.documents.clear();
        self.active = 0;
        self.workspace = Workspace::Files;
        self.diagnostics.clear();
        self.output.clear();
        self.disasm.clear();
        self.start_page = true;
        self.refresh_files();
        self.status = "已关闭工程".into();
    }

    /// 刷新文件树。目录大时扫描会花上百毫秒，这里全部交给后台线程：
    /// 界面只记一个“待刷新”，结果回来再换 `files`，不阻塞输入和重绘。
    fn refresh_files(&mut self) {
        // 单元测试没有事件循环，等不到下一帧，直接同步扫。
        if cfg!(test) {
            self.scan_files_blocking();
            return;
        }
        self.scan_seq += 1;
        self.scan_pending = true;
        let seq = self.scan_seq;
        let root = self.root.clone();
        let workspace = self.workspace.clone();
        let show_examples = self.show_examples;
        let tx = self.scan_tx.clone();
        thread::spawn(move || {
            let entry = workspace.penumbra().map(|p| p.entry_path());
            let all = scan_project_files(workspace.penumbra(), &root);
            let all = filter_files_for_workspace(all, &workspace);
            let files = visible_files(all, &root, entry.as_deref(), show_examples);
            let _ = tx.send(ScanResult { seq, files });
        });
    }

    fn scan_files_blocking(&mut self) {
        let entry = self.workspace.penumbra().map(|p| p.entry_path());
        let all = scan_project_files(self.workspace.penumbra(), &self.root);
        let all = filter_files_for_workspace(all, &self.workspace);
        self.files = visible_files(all, &self.root, entry.as_deref(), self.show_examples);
    }

    /// 只应用最新一次扫描结果；旧序号直接丢，避免切工程时树来回跳。
    fn poll_scan(&mut self) {
        let mut newest: Option<ScanResult> = None;
        while let Ok(result) = self.scan_rx.try_recv() {
            if newest.as_ref().map(|n| result.seq >= n.seq).unwrap_or(true) {
                newest = Some(result);
            }
        }
        if let Some(result) = newest {
            if result.seq == self.scan_seq {
                self.files = result.files;
                self.scan_pending = false;
                if std::mem::take(&mut self.open_first_after_scan) && self.documents.is_empty() {
                    let first = if self.workspace.krait().is_some() {
                        self.files
                            .iter()
                            .find(|f| ide_krait::is_krait_path(f))
                            .cloned()
                    } else {
                        self.files.first().cloned()
                    };
                    match first {
                        Some(path) => self.open_document(path),
                        None => self.new_file(),
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- 文档打开与关闭
    fn open_document(&mut self, path: PathBuf) {
        // 工程文件不是源码：`.pnbproj` / `.kproj` 走各自的工程加载路径，
        // 否则会把 JSON 当文本摊在编辑器里，构建也就跟着错。
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if ext == "pnbproj" || ext == "kproj" {
            self.request_project(path);
            return;
        }
        let is_form = path
            .extension()
            .map(|e| {
                let e = e.to_string_lossy().to_ascii_lowercase();
                e == "viproj" || e == "pnbform"
            })
            .unwrap_or(false);
        if is_form && self.workspace.penumbra().is_none() {
            // 窗体设计器是项目工作区的一部分，不提供脱离项目的独立视图。
            self.status = "窗体设计器只在项目内可用：请先新建或打开项目".into();
            return;
        }
        if let Some(i) = self
            .documents
            .iter()
            .position(|d| d.path.as_ref() == Some(&path))
        {
            self.active = i;
            self.start_page = false;
            return;
        }
        // 大文件在后台读：读盘本身也可能几百毫秒，
        // 这期间窗口别定住。小文件照旧同步读，打开是“瞬间”的。
        let len = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if !cfg!(test) && len > OPEN_ASYNC_BYTES {
            if self.open_pending.contains(&path) {
                self.status = format!("{} 正在打开…", rel_path(&self.root, &path));
                return;
            }
            self.open_pending.insert(path.clone());
            let tx = self.open_tx.clone();
            self.status = format!(
                "正在打开 {}（{} KiB，后台读取）",
                rel_path(&self.root, &path),
                len / 1024
            );
            thread::spawn(move || {
                let result = fs::read_to_string(&path);
                let _ = tx.send(OpenedDoc { path, result });
            });
            return;
        }
        let result = fs::read_to_string(&path);
        self.install_opened_document(path, result);
    }

    /// 读盘结果回到界面线程之后才建文档：根目录切换、状态栏、活动页签
    /// 这些都要在 UI 线程做。
    fn install_opened_document(&mut self, path: PathBuf, result: Result<String, std::io::Error>) {
        ide_crash::note_file(&path);
        match result {
            Ok(code) => {
                // 没有项目的时候，工作目录跟着打开的文件走。否则从对话框打开一个
                // 别的盘上的文件后，构建产物会试图写进 C:\Windows\System32\build。
                // 工程开着时不跟着走：工程根是构建/产物目录的依据，散开的文件只当标签。
                if self.workspace.is_files() && !path.starts_with(&self.root) {
                    if let Some(dir) = path.parent() {
                        if dir.is_dir() {
                            self.root = dir.to_path_buf();
                            // 新目录的树也交给后台，打开文件不等扫描。
                            self.refresh_files();
                        }
                    }
                }
                let had_bom = code.starts_with('\u{feff}');
                let big_kib = code.len() / 1024;
                let big = code.len() > HIGHLIGHT_MAX_BYTES;
                let id = self.next_doc_id;
                self.next_doc_id += 1;
                self.documents
                    .push(Document::new(id, Some(path.clone()), code));
                self.active = self.documents.len() - 1;
                self.start_page = false;
                self.status = if had_bom && ide_krait::is_krait_path(&path) {
                    // IDE 能读带 BOM 的文本，kc 明确拒收；先说清楚，别等检查报错。
                    format!(
                        "已打开 {}（文件带 UTF-8 BOM，kc 会拒绝检查）",
                        rel_path(&self.root, &path)
                    )
                } else if big {
                    format!(
                        "已打开 {}（{} KiB，已关闭语法高亮以保证输入不卡）",
                        rel_path(&self.root, &path),
                        big_kib
                    )
                } else {
                    format!("已打开 {}", rel_path(&self.root, &path))
                };
            }
            Err(e) => {
                self.status = if e.kind() == std::io::ErrorKind::InvalidData {
                    format!(
                        "打开失败：{} 不是 UTF-8 文本；请先另存为 UTF-8（GBK/ANSI 编码要转换）",
                        rel_path(&self.root, &path)
                    )
                } else {
                    format!("打开失败：{e}")
                };
            }
        }
    }

    fn poll_open_documents(&mut self) {
        while let Ok(done) = self.open_rx.try_recv() {
            self.open_pending.remove(&done.path);
            // 后台读的过程中用户又打开了同一个文件（已存在就直接切过去），
            // 这里不要再插一份。
            let already = self
                .documents
                .iter()
                .any(|d| d.path.as_ref() == Some(&done.path));
            if !already {
                self.install_opened_document(done.path, done.result);
            }
        }
    }

    fn remember_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(8);
        self.persist_recent();
    }

    /// 只落“启动页上能点的那几条”，不记打开的文档、光标、面板布局——
    /// 启动时该是什么样就是什么样，不替用户恢复工作现场。
    fn persist_recent(&self) {
        // 单测不碰用户真实的 ide-state.json。
        #[cfg(test)]
        {
        }
        #[cfg(not(test))]
        {
            let mut state = load_state();
            state.recent = self.recent.iter().map(|p| p.display().to_string()).collect();
            save_state(&state);
        }
    }

    /// 当前文档属于哪一类字号：取扩展名小写，无路径的新建文档按 `pnb`。
    /// 只看"类型"不看具体文件：同一类文件里调过一次，同类都应跟着变。
    // ---------------------------------------------------------------- 字体与字号
    fn font_kind_of(&self) -> String {
        self.documents
            .get(self.active)
            .and_then(|d| d.path.as_ref())
            .and_then(|p| p.extension())
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_else(|| "pnb".to_string())
    }

    /// 切了标签（或换了类型）时把该类记住的字号套回来；同类不动，免得每帧覆盖。
    fn sync_font_kind(&mut self) {
        let kind = self.font_kind_of();
        if kind == self.font_kind {
            return;
        }
        self.font_kind = kind.clone();
        if let Some(v) = self.font_by_kind.get(&kind).copied() {
            self.font_size = v.clamp(11.0, 28.0);
        }
    }

    /// 调字号：记在"当前类"名下，全局 `font_size` 只做没记过时的兜底。
    fn adjust_font(&mut self, delta: f32) {
        let v = (self.font_size + delta).clamp(11.0, 28.0);
        if (v - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = v;
        let kind = self.font_kind_of();
        self.font_kind = kind.clone();
        self.font_by_kind.insert(kind, v);
        self.save_prefs();
    }

    fn reset_font(&mut self) {
        self.font_size = 15.0;
        let kind = self.font_kind_of();
        self.font_kind = kind.clone();
        self.font_by_kind.insert(kind, 15.0);
        self.save_prefs();
    }

    /// Ctrl+滚轮 = 调当前类文件的字号。没有修饰键时滚轮照旧归滚动条，
    /// 所以这里只在按住 Ctrl 时才吃掉滚动量。
    /// 注意：不判断"有没有弹窗"——egui 的弹窗判定是 crate 私有 API，
    /// 在弹窗上按 Ctrl+滚轮会顺带调字号：无害，但不算完美。
    fn font_wheel(&mut self, ctx: &egui::Context) {
        let (dy, ctrl) = ctx.input(|i| (i.smooth_scroll_delta.y, i.modifiers.ctrl));
        if !ctrl || dy.abs() < 0.5 {
            return;
        }
        self.adjust_font(if dy > 0.0 { 1.0 } else { -1.0 });
        // 吃掉滚动量：不然同一帧里编辑区还会跟着滚一段。
        ctx.input_mut(|i| i.smooth_scroll_delta = egui::Vec2::ZERO);
    }

    /// 字号、自动保存、自动分析这些设置要能活过重启。
    fn save_prefs(&self) {
        #[cfg(not(test))]
        {
            let mut state = load_state();
            state.font_size = self.font_size;
            state.font_by_kind = self.font_by_kind.clone();
            state.autosave = self.autosave;
            state.auto_check = self.auto_check;
            state.show_output = self.show_output;
            state.show_inspector = self.show_inspector;
            state.show_examples = self.show_examples;
            state.recent = self.recent.iter().map(|p| p.display().to_string()).collect();
            save_state(&state);
        }
    }

    // ---------------------------------------------------------------- 保存与另存
    fn new_file(&mut self) {
        let id = self.next_doc_id;
        self.next_doc_id += 1;
        let krait = self.workspace.krait().is_some();
        let (code, untitled) = if krait {
            (krait_starter_code(), "未命名.krt")
        } else {
            (starter_code(), "未命名.pnb")
        };
        self.documents
            .push(Document::new(id, None, code).titled(untitled));
        self.active = self.documents.len() - 1;
        self.start_page = false;
        self.status = if krait {
            "新建 Krait 源文件".into()
        } else {
            "新建源文件".into()
        };
    }

    fn save_doc(&mut self, idx: usize) -> bool {
        self.save_doc_mode(idx, true)
    }

    /// `arm` 为真时，第一次发现“磁盘被外部改过”只提醒并把指纹更新到当前，
    /// 用户再按一次保存才覆盖；自动保存永远走 `arm = false`，绝不悄悄盖掉。
    fn save_doc_mode(&mut self, idx: usize, arm: bool) -> bool {
        if idx >= self.documents.len() {
            return false;
        }
        if self.documents[idx].path.is_none() {
            return self.save_as_doc(idx);
        }
        let path = self.documents[idx].path.clone().unwrap();
        let current = file_stamp(&path);
        // 内容指纹比 mtime 可靠：git checkout、格式化工具、甚至某些编辑器
        // 可以保留 mtime/大小，只看 stamp 会把外部改动漏过去。
        let disk_text = fs::read_to_string(&path).ok();
        let content_changed = match (self.documents[idx].disk_hash, disk_text.as_deref()) {
            (Some(old), Some(text)) => old != code_hash(text),
            (Some(_), None) => true,
            _ => false,
        };
        let stamp_changed = match (self.documents[idx].disk_stamp, current) {
            (Some(old), Some(new)) => old != new,
            // 文件在 IDE 外被删了也算“外部改动”：直接写会把删掉的文件
            // 又悄悄长回来，用户看不出是保存干的。
            (Some(_), None) => true,
            _ => false,
        };
        let conflict = content_changed || stamp_changed;
        if conflict {
            if arm {
                // 记住“已经提醒过一次”，再按保存才覆盖。
                self.documents[idx].disk_stamp = current;
                if let Some(text) = disk_text.as_deref() {
                    self.documents[idx].disk_hash = Some(code_hash(text));
                } else {
                    // 文件已经被删掉：记住“磁盘上什么都没有”，
                    // 用户第二次确认保存时才重新创建。
                    self.documents[idx].disk_hash = None;
                }
                self.status = format!(
                    "{} 在 IDE 外被改过；再按一次保存会用编辑器里的内容覆盖（或“文件 → 重新载入”放弃本地修改）",
                    rel_path(&self.root, &path)
                );
            } else {
                // 自动保存不更新指纹：留着冲突，下次手动保存仍然会提醒。
                self.status = format!(
                    "自动保存跳过 {}：磁盘上的文件已被外部修改",
                    rel_path(&self.root, &path)
                );
            }
            return false;
        }
        match write_source(&path, &self.documents[idx].code) {
            Ok(()) => {
                self.documents[idx].dirty = false;
                self.documents[idx].disk_stamp = file_stamp(&path);
                self.documents[idx].disk_hash = Some(code_hash(&self.documents[idx].code));
                // 已经落盘，备份就没用了；留着会让下次启动误报"上次崩溃"。
                let bdir = if self.project_path().is_some() {
                    ide_backup::backup_dir(Some(self.root.as_path()))
                } else {
                    ide_backup::backup_dir(None)
                };
                ide_backup::remove(&bdir, &path);
                self.status = format!("已保存 {}", rel_path(&self.root, &path));
                true
            }
            Err(e) => {
                self.status = format!("保存失败：{e}");
                false
            }
        }
    }

    /// 放弃本地修改，从磁盘重新读一份。外面改过文件、又不想覆盖时用。
    fn reload_active_doc(&mut self) {
        let Some(doc) = self.documents.get(self.active) else {
            return;
        };
        let Some(path) = doc.path.clone() else {
            self.status = "未命名的文档没有磁盘版本".into();
            return;
        };
        match fs::read_to_string(&path) {
            Ok(code) => {
                self.documents[self.active].code = code;
                self.documents[self.active].dirty = false;
                self.documents[self.active].disk_stamp = file_stamp(&path);
                self.documents[self.active].disk_hash =
                    Some(code_hash(&self.documents[self.active].code));
                self.documents[self.active].highlight_cache.borrow_mut().take();
                self.documents[self.active].jump_line = Some(1);
                self.status = format!("已重新载入 {}", rel_path(&self.root, &path));
            }
            Err(e) => self.status = format!("重新载入失败：{e}"),
        }
    }

    fn save_active(&mut self) -> bool {
        self.save_doc(self.active)
    }

    fn save_all(&mut self) -> bool {
        for i in 0..self.documents.len() {
            if self.documents[i].dirty && !self.save_doc(i) {
                return false;
            }
        }
        true
    }

    fn save_as_doc(&mut self, idx: usize) -> bool {
        if idx >= self.documents.len() {
            return false;
        }
        let title = if self.documents[idx].title().starts_with("未命名.") {
            if self.workspace.krait().is_some() {
                "main.krt".to_string()
            } else {
                "main.pnb".to_string()
            }
        } else {
            self.documents[idx].title()
        };
        // 当前语言的源码过滤器排最前，另存为默认就落在对的扩展名上；
        // 另一门语言的过滤器一个都不挂，免得存出串味的文件。
        let dialog = rfd::FileDialog::new();
        let dialog = if self.workspace.krait().is_some() {
            dialog
                .add_filter("Krait 源文件", &["krt"])
                .add_filter("Krait 工程", &["kproj"])
        } else {
            dialog
                .add_filter("Penumbra 源文件", &["pnb"])
                .add_filter("Penumbra 投影", &["pnbi"])
                .add_filter("Penumbra 项目", &["pnbproj"])
        };
        let dialog = dialog.set_file_name(&title);
        let dialog = if self.root.is_dir() {
            dialog.set_directory(&self.root)
        } else {
            dialog
        };
        let Some(path) = dialog.save_file() else {
            self.status = "保存已取消".into();
            return false;
        };
        match write_source(&path, &self.documents[idx].code) {
            Ok(()) => {
                self.documents[idx].path = Some(path.clone());
                self.documents[idx].dirty = false;
                self.documents[idx].disk_stamp = file_stamp(&path);
                self.refresh_files();
                self.status = format!("已保存 {}", rel_path(&self.root, &path));
                true
            }
            Err(e) => {
                self.status = format!("保存失败：{e}");
                false
            }
        }
    }

    fn close_doc(&mut self, idx: usize) {
        if idx >= self.documents.len() {
            return;
        }
        let doc_key = self.documents[idx].break_key();
        // 同一个文件可能开了两个标签：只有最后一个标签关掉时才丢断点。
        let still_open = self
            .documents
            .iter()
            .enumerate()
            .any(|(i, d)| i != idx && d.break_key() == doc_key);
        if !still_open {
            self.debug_breaks.remove(&doc_key);
        }
        self.documents.remove(idx);
        if self.documents.is_empty() {
            self.active = 0;
        } else if self.active > idx || self.active >= self.documents.len() {
            self.active = self.active.saturating_sub(1);
            self.active = self.active.min(self.documents.len() - 1);
        }
    }

    fn request_close_doc(&mut self, idx: usize) {
        if idx >= self.documents.len() {
            return;
        }
        if self.documents[idx].dirty {
            let title = self.documents[idx].title();
            self.pending = Some(Pending::CloseDoc(idx, title));
        } else {
            self.close_doc(idx);
        }
    }

    // ---------------------------------------------------------------- 工程加载
    fn load_project(&mut self, path: &Path) {
        ide_crash::note_op(format!("打开项目：{}", path.display()));
        ide_crash::clear_files();
        match project::load(path) {
            Ok(cfg) => {
                self.root = cfg.root.clone();
                self.config = cfg.default_config.clone();
                self.backend = Backend::from_project(&cfg.backend);
                self.enforce_backend();
                if !cfg
                    .config_names()
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&self.config))
                {
                    self.config = cfg
                        .config_names()
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "Debug".into());
                }
                self.compiler = cfg
                    .compiler_path()
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| find_compiler(&self.root));
                self.workspace = Workspace::Penumbra(Box::new(cfg));
                self.documents.clear();
                self.active = 0;
                self.start_page = false;
                self.remember_recent(path);
                self.refresh_files();
                self.output.clear();
                self.diagnostics.clear();
                self.status = format!("已加载项目 {}", self.project_name());
                if let Some(entry) = self
                    .workspace
                    .penumbra()
                    .map(|p| p.entry_path())
                    .filter(|p| p.is_file())
                {
                    self.open_document(entry);
                } else if cfg!(test) {
                    // 测试里扫描是同步的，树已经就绪。
                    if let Some(first) = self.files.first().cloned() {
                        self.open_document(first);
                    } else {
                        self.new_file();
                    }
                } else {
                    // 界面上树还在后台扫：等结果回来再挑第一个源文件。
                    self.open_first_after_scan = true;
                }
            }
            Err(e) => self.dialog_error = Some(e),
        }
    }

    fn request_project(&mut self, path: PathBuf) {
        if self.documents.iter().any(|d| d.dirty) {
            self.pending = Some(Pending::SwitchProject(path));
        } else if ide_krait::is_krait_path(&path) {
            self.load_krait_project(&path);
        } else {
            self.load_project(&path);
        }
    }

    /// 打开 `.kproj`：把工作区切到工程的源码目录，之后构建/运行都交给 `kc <工程>`，
    /// 多文件工程才不会退化成“一次只编一个 .krt”。
    fn load_krait_project(&mut self, path: &Path) {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                self.dialog_error = Some(format!("读不了 {}：{e}", path.display()));
                return;
            }
        };
        let p = ide_krait::parse_project(path, &text);
        if !p.src.is_dir() {
            self.dialog_error = Some(format!("工程里的源码目录不存在：{}", p.src.display()));
            return;
        }
        self.root = p.src.clone();
        self.workspace = Workspace::Krait(p);
        self.documents.clear();
        self.active = 0;
        self.start_page = false;
        self.remember_recent(path);
        self.refresh_files();
        self.output.clear();
        self.diagnostics.clear();
        self.status = format!("已加载 Krait 工程 {}", self.project_name());
        if cfg!(test) {
            if let Some(first) = self
                .files
                .iter()
                .find(|f| ide_krait::is_krait_path(f))
                .cloned()
                .or_else(|| self.files.first().cloned())
            {
                self.open_document(first);
            }
        } else {
            self.open_first_after_scan = true;
        }
    }

    fn open_project_dialog(&mut self) {
        // 已经在某个工程里时，快捷键只挑同一门语言的工程；要换语言走「项目」菜单。
        match &self.workspace {
            Workspace::Penumbra(_) => return self.open_project_dialog_for(Lang::Penumbra),
            Workspace::Krait(_) => return self.open_project_dialog_for(Lang::Krait),
            Workspace::Files => {}
        }
        let dialog = rfd::FileDialog::new()
            .add_filter("Penumbra 项目 / Krait 工程", &["pnbproj", "kproj"])
            .set_directory(&self.root);
        if let Some(path) = dialog.pick_file() {
            self.request_project(path);
        }
    }

    /// 只挑一种语言的工程文件：从「项目 → Penumbra/Krait」进来时用，
    /// 免得对话框里混着另一门语言的工程。
    fn open_project_dialog_for(&mut self, lang: Lang) {
        let (title, extensions) = match lang {
            Lang::Penumbra => ("Penumbra 项目", ["pnbproj"]),
            Lang::Krait => ("Krait 工程", ["kproj"]),
        };
        let dialog = rfd::FileDialog::new()
            .add_filter(title, &extensions)
            .set_directory(&self.root);
        if let Some(path) = dialog.pick_file() {
            self.request_project(path);
        }
    }

    fn open_file_dialog(&mut self) {
        // 工程开着时只列本语言的源码；纯目录才两种都给。
        let (title, extensions) = match &self.workspace {
            Workspace::Penumbra(_) => (
                "Penumbra 文件",
                vec!["pnb", "pnbi", "pnbproj", "pnbform", "viproj"],
            ),
            Workspace::Krait(_) => ("Krait 文件", vec!["krt", "kproj"]),
            Workspace::Files => (
                "Penumbra / Krait 文件",
                vec!["pnb", "pnbi", "pnbproj", "pnbform", "viproj", "krt", "kproj"],
            ),
        };
        let dialog = rfd::FileDialog::new()
            .add_filter(title, &extensions)
            .set_directory(&self.root);
        if let Some(path) = dialog.pick_file() {
            self.open_document(path);
        }
    }

    fn open_new_project_dialog(&mut self, kind: &str) {
        self.np_kind = kind.to_string();
        self.show_new_project = true;
        self.np_dir = self.root.display().to_string();
    }

    /// 打开一个目录：先认目录里的工程文件（`.pnbproj` / `.kproj`），
    /// 都没有才当纯目录打开。VS 双击文件夹时也是先找项目，不会直接摊源码树。
    pub(crate) fn open_folder(&mut self, dir: &Path) {
        if let Some(project_file) = project::find_in_dir(dir) {
            self.request_project(project_file);
            return;
        }
        if let Some(project_file) = find_krait_in_dir(dir) {
            self.request_project(project_file);
            return;
        }
        self.open_directory(dir);
    }

    fn open_folder_dialog(&mut self) {
        if let Some(dir) = rfd::FileDialog::new()
            .set_directory(&self.root)
            .pick_folder()
        {
            self.open_folder(&dir);
        }
    }

    // ---------------------------------------------------------------- 构建与运行任务
    fn start_job(&mut self, kind: JobKind) {
        self.start_job_inner(kind, false);
    }

    fn native_header_path(&self) -> Option<PathBuf> {
        if let Some(p) = self.workspace.penumbra() {
            let stem = Path::new(&p.entry)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("program");
            return Some(
                p.output_for_backend(&self.config, stem, "native")
                    .with_extension("h"),
            );
        }
        let path = self.active_path()?;
        let rel = path.strip_prefix(&self.root).unwrap_or(&path);
        let stem = rel
            .with_extension("")
            .to_string_lossy()
            .replace(['\\', '/', ':'], "_");
        Some(self.root.join("build").join(format!("{stem}.h")))
    }

    fn open_native_header(&mut self) {
        let Some(path) = self.native_header_path() else {
            self.status = "请先打开一个文件".into();
            return;
        };
        if !path.is_file() {
            self.status = "尚未生成 ABI 头；请先用“构建”生成原生产物".into();
            return;
        }
        self.open_document(path);
    }

    /// Krait 的产物目录：先 <工作区>/build，写不进去就退到源文件旁边的 build。
    fn krait_build_dir(&self, src: &Path) -> PathBuf {
        // 打开了 `.kproj` 就按工程的 outDir 走，和 `kc build` 的命令行行为一致；
        // 写不进去再退到默认位置，别因为一个只读目录就让构建失败。
        if let Some(p) = self.workspace.krait() {
            if fs::create_dir_all(&p.out_dir).is_ok() {
                return p.out_dir.clone();
            }
        }
        // 工作区本身就叫 build 时不再套一层，免得出现 build/build。
        let already_build = self
            .root
            .file_name()
            .map(|n| n.to_string_lossy().eq_ignore_ascii_case("build"))
            .unwrap_or(false);
        let primary = if already_build {
            self.root.clone()
        } else {
            self.root.join("build")
        };
        if fs::create_dir_all(&primary).is_ok() {
            return primary;
        }
        let fallback = src
            .parent()
            .map(|p| p.join("build"))
            .unwrap_or_else(|| PathBuf::from("build"));
        let _ = fs::create_dir_all(&fallback);
        fallback
    }

    /// Krait 产物路径：`.kproj` 按工程名命名（`kc build <kproj> -o <目录>` 就是这么写的），
    /// 单个 `.krt` 按文件名词干。反汇编要拿它，不能拿当前标签的文件名硬拼。
    fn krait_artifact(&self, src: &Path) -> PathBuf {
        let stem = self
            .workspace
            .krait()
            .filter(|p| src.starts_with(&p.src))
            .map(|p| p.name.clone())
            .unwrap_or_else(|| {
                src.file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("program")
                    .to_string()
            });
        self.krait_build_dir(src).join(format!("{stem}.umbx"))
    }

    fn start_job_inner(&mut self, kind: JobKind, silent: bool) {
        self.enforce_backend();
        if self.busy {
            if !silent {
                self.status = "已有任务在进行".into();
            }
            return;
        }
        if !silent && !self.save_all() {
            return;
        }
        // 工程工作区先定语言：Penumbra 工程里即便打开了 `.krt`，也不会临时改用 kc
        // 去编它；Krait 工程同理。只有纯目录才按当前文件的扩展名判断。
        let file_krait = self
            .active_path()
            .map(|p| ide_krait::is_krait_path(&p))
            .unwrap_or(false);
        let is_krait = match &self.workspace {
            Workspace::Krait(_) => true,
            Workspace::Penumbra(_) => false,
            Workspace::Files => file_krait,
        };
        let krait_src = if is_krait {
            self.active_path()
                .filter(|p| ide_krait::is_krait_path(p))
                // 和 VS 一样：当前标签不是源码也能构建/运行整个工程。
                .or_else(|| self.workspace.krait().map(|p| p.path.clone()))
        } else {
            None
        };
        if kind == JobKind::Run && !is_krait && !self.backend.can_run() {
            self.status =
                "原生后端只生成 .asm/.h；请用 C++ 工具链链接后运行，或切回 VM 字节码".into();
            return;
        }
        let mut args: Vec<String> = vec![if is_krait {
            kind.krait_verb()
        } else {
            kind.verb()
        }
        .to_string()];
        if let Some(src) = &krait_src {
            // Krait：所有子命令都由 kc 提供，产物放在 build/ 下。
            // 打开了 `.kproj` 且当前文件在该工程的源码目录里时，按整个工程走，
            // 否则只编当前这一个文件。
            let in_proj = self
                .workspace
                .krait()
                .filter(|p| src.starts_with(&p.src));
            let target = in_proj.map(|p| p.path.clone()).unwrap_or_else(|| src.clone());
            if kind == JobKind::Disassemble {
                let img = self.krait_artifact(src);
                if !img.is_file() {
                    self.status = format!("还没有 {}；先构建一次", rel_path(&self.root, &img));
                    return;
                }
                args.push(img.display().to_string());
            } else {
                args.push(target.display().to_string());
                if kind == JobKind::Build {
                    // 产物放 <工作区>/build；工作区写不进去就退到源文件旁边，别让用户
                    // 因为一个只读目录就构建不了。
                    let out_dir = self.krait_build_dir(src);
                    args.push("-o".into());
                    if target.extension().and_then(|s| s.to_str()) == Some("kproj") {
                        args.push(out_dir.display().to_string());
                    } else {
                        let stem = src
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .unwrap_or("program");
                        args.push(out_dir.join(format!("{stem}.umbx")).display().to_string());
                    }
                }
            }
        } else if let Some(p) = self.workspace.penumbra() {
            args.push("--project".into());
            args.push(p.file.display().to_string());
            if kind != JobKind::Disassemble {
                args.push("--config".into());
                args.push(self.config.clone());
            }
            if kind == JobKind::Build {
                args.push("--backend".into());
                args.push(self.backend.project_value().into());
            }
        } else {
            let Some(path) = self.active_path() else {
                self.status = "请先打开一个文件，或创建一个 .pnbproj 项目".into();
                return;
            };
            args.push(path.display().to_string());
            if self.root.join("proj").is_dir() {
                args.push("--proj".into());
                args.push("proj".into());
            }
            if kind == JobKind::Build {
                let rel = path.strip_prefix(&self.root).unwrap_or(&path);
                let stem = rel
                    .with_extension("")
                    .to_string_lossy()
                    .replace(['\\', '/', ':'], "_");
                let out_dir = self.root.join("build");
                let _ = fs::create_dir_all(&out_dir);
                args.push("--backend".into());
                args.push(self.backend.project_value().into());
                args.push("-o".into());
                args.push(
                    out_dir
                        .join(format!("{stem}.{}", self.backend.extension()))
                        .display()
                        .to_string(),
                );
                if self.backend == Backend::Vm {
                    args.push("--exe".into());
                    args.push(out_dir.join(format!("{stem}.exe")).display().to_string());
                }
            }
        }

        // 语言规范要求：`var` 允许使用，但 IDE 对每一处 `var` 给出提示。
        // CLI 默认保持构建日志干净，因此由 IDE 显式打开该开关。
        // 这是 Penumbra 前端的开关；`kc` 没有 `var`，也不认这个参数，别塞给它。
        if kind == JobKind::Check
            && !is_krait
            && !args.iter().any(|a| a == "--warn-var")
        {
            args.push("--warn-var".into());
        }
        // 项目属性里的编译器配置项：构建/运行时原样传下去（Krait 走自己的 kc，不带这两个）。
        if !is_krait && matches!(kind, JobKind::Build | JobKind::Run) {
            let cfg = self
                .workspace
                .penumbra()
                .map(|p| p.file.clone())
                .and_then(|f| pnb_runtime::project::load(&f).ok());
            if let Some(cfg) = cfg {
                if !cfg.optimize.is_empty() {
                    args.push("--optimize".into());
                    args.push(cfg.optimize.clone());
                }
                if !cfg.warnings.is_empty() && cfg.warnings != "default" {
                    args.push("--warn".into());
                    args.push(cfg.warnings.clone());
                }
            }
        }

        let compiler = if is_krait {
            self.krait.clone()
        } else {
            self.compiler.clone()
        };
        self.launch_job(compiler, args, kind, silent, is_krait, format!("{}中...", kind.label()));
    }

    /// 统一的子进程入口：编译器和参数已经就绪，这里只负责起进程、回传输出。
    fn launch_job(&mut self, compiler: PathBuf, args: Vec<String>, kind: JobKind, silent: bool, is_krait: bool, status: String) {
        let root = self.root.clone();
        let tx = self.tx.clone();
        if !silent {
            // 旧日志等第一行输出（或任务成功结束）时再清；
            // 起进程就失败的话要保留上一次的日志。
            self.job_clear_pending = true;
            self.output_ok = true;
            self.show_output = true;
        }
        self.busy = true;
        self.job = Some(kind);
        self.job_silent = silent;
        self.status = status;
        if !silent {
            if let Some(auth) = &self.debug {
                let detail = args
                    .iter()
                    .skip(1)
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                auth.audit(&format!("{} {}", kind.label(), detail));
            }
        }

        let child_slot = self.job_child.clone();
        let line_tx = self.job_line_tx.clone();

        thread::spawn(move || {
            let mut cmd = Command::new(&compiler);
            cmd.current_dir(&root);
            cmd.args(&args);
            cmd.stdout(Stdio::piped());
            cmd.stderr(Stdio::piped());
            cmd.creation_flags_hidden();
            let (ok, output, spawn_failed) = match cmd.spawn() {
                Ok(mut child) => {
                    let out_pipe = child.stdout.take();
                    let err_pipe = child.stderr.take();
                    *child_slot.lock().unwrap() = Some(child);
                    // stdout / stderr 共用一个缓冲、各自一个泵线程：
                    // 谁先到谁先落，顺序和真实控制台一致，也不会因为
                    // 非法 UTF-8 字节把整段输出吞掉。
                    let buf = Arc::new(Mutex::new(String::new()));
                    let dropped = Arc::new(std::sync::atomic::AtomicUsize::new(0));
                    let mut pumps = Vec::new();
                    if let Some(p) = out_pipe {
                        let b = buf.clone();
                        let t = line_tx.clone();
                        let d = dropped.clone();
                        pumps.push(thread::spawn(move || pump_pipe(p, b, t, d)));
                    }
                    if let Some(p) = err_pipe {
                        let b = buf.clone();
                        let t = line_tx.clone();
                        let d = dropped.clone();
                        pumps.push(thread::spawn(move || pump_pipe(p, b, t, d)));
                    }
                    for h in pumps {
                        let _ = h.join();
                    }
                    // 句柄被"停止"按钮取走就说明是我们杀的，别当成编译器报错。
                    let (status, cancelled) = {
                        let mut g = child_slot.lock().unwrap();
                        match g.take() {
                            Some(mut c) => (c.wait().ok(), false),
                            None => (None, true),
                        }
                    };
                    let mut text = buf.lock().map(|g| g.clone()).unwrap_or_default();
                    let skipped = dropped.load(Ordering::Relaxed);
                    if skipped > 0 {
                        text.push_str(&format!(
                            "…（另有 {skipped} 行输出因为超过 {} MB 没有保留）\n",
                            PIPE_MAX_BYTES / 1024 / 1024
                        ));
                    }
                    if cancelled {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str("（已停止）\n");
                    }
                    let success = status.map(|s| s.success()).unwrap_or(false);
                    (success, text, false)
                }
                Err(e) => (
                    false,
                    format!("无法启动编译器：{e}\n请确认 kc.exe / pnb.exe 在同一目录，或在项目属性里指定编译器路径。"),
                    true,
                ),
            };
            let _ = tx.send(JobResult {
                kind,
                ok,
                output,
                silent,
                krait: is_krait,
                spawn_failed,
            });
        });
    }

    /// 停掉前台任务：kill 子进程，结果回来时状态写"已停止"。
    fn stop_job(&mut self) {
        if !self.busy {
            return;
        }
        self.job_stopped = true;
        let taken = self.job_child.lock().unwrap().take();
        if let Some(mut child) = taken {
            kill_tree(&mut child);
        }
        self.status = "已停止（用户中断）".into();
    }

    /// 关窗 / 退出时兜底：任务、调试会话都不许留孤儿进程。
    fn stop_background_processes(&mut self) {
        self.job_stopped = true;
        let taken = self.job_child.lock().unwrap().take();
        if let Some(mut child) = taken {
            kill_tree(&mut child);
        }
        self.close_debug_session();
    }

    /// 编译器的命令行有什么，IDE 就有什么：统一从这里起外部命令。
    /// `krait` 决定用 `kc` 还是 `pnb`；`label` 是状态栏和控制台里显示的名字。
    // ---------------------------------------------------------------- 工具链命令
    fn run_tool(&mut self, krait: bool, args: Vec<String>, label: &str) {
        if self.busy {
            self.status = "已有任务在进行".into();
            return;
        }
        ide_crash::note_op(format!("运行工具：{label}（{}）", if krait { "Krait" } else { "Penumbra" }));
        if !self.save_all() {
            return;
        }
        let compiler = if krait {
            self.krait.clone()
        } else {
            self.compiler.clone()
        };
        self.launch_job(
            compiler,
            args,
            JobKind::Tool,
            false,
            krait,
            format!("{label}中..."),
        );
    }

    /// 当前工作区里适合交给 CLI 的目标：工程文件优先，其次活动文档。
    fn cli_target(&self) -> Option<PathBuf> {
        if let Some(p) = self.workspace.krait() {
            return Some(p.path.clone());
        }
        if let Some(p) = self.workspace.penumbra() {
            return Some(p.file.clone());
        }
        self.active_path()
    }

    /// 选一个产物目录；取消就返回 None，不拿默认目录硬跑。
    fn pick_out_dir(&self, sub: &str) -> Option<PathBuf> {
        let base = self.root.join(sub);
        let _ = fs::create_dir_all(&base);
        rfd::FileDialog::new()
            .set_title("选择输出目录")
            .set_directory(&base)
            .pick_folder()
    }

    fn penumbra_cabi(&mut self) {
        let Some(dir) = self.pick_out_dir("build") else {
            return;
        };
        let mut args = vec!["cabi".to_string()];
        if let Some(p) = self.workspace.penumbra() {
            args.push("--project".into());
            args.push(p.file.display().to_string());
        } else {
            let Some(src) = self.active_path().filter(|p| {
                p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("pnb"))
            }) else {
                self.status = "先打开 .pnb 源文件或 .pnbproj 工程，再导出 C ABI".into();
                return;
            };
            args.push(src.display().to_string());
        }
        args.push("-o".into());
        args.push(dir.display().to_string());
        self.run_tool(false, args, "导出 C ABI 动态库");
    }

    fn krait_cabi(&mut self) {
        let Some(dir) = self.pick_out_dir("build") else {
            return;
        };
        let Some(target) = self.cli_target().filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("krt") || e.eq_ignore_ascii_case("kproj"))
        }) else {
            self.status = "先打开 .krt 文件或 .kproj 工程，再导出 C ABI".into();
            return;
        };
        self.run_tool(
            true,
            vec![
                "cabi".into(),
                target.display().to_string(),
                "-o".into(),
                dir.display().to_string(),
            ],
            "导出 C ABI 动态库",
        );
    }

    /// `pnb pack --image x.pnbx -o app.exe`：把已经构建好的映像包成独立程序。
    fn penumbra_pack(&mut self) {
        let Some(image) = self.debug_image_path().filter(|p| p.is_file()) else {
            self.status = "还没有 .pnbx 映像；先构建一次".into();
            return;
        };
        let stem = image
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("app")
            .to_string();
        let Some(out) = rfd::FileDialog::new()
            .set_title("打包为可执行文件")
            .set_directory(image.parent().unwrap_or(&self.root))
            .set_file_name(format!("{stem}.exe"))
            .save_file()
        else {
            return;
        };
        self.run_tool(
            false,
            vec![
                "pack".into(),
                "--image".into(),
                image.display().to_string(),
                "-o".into(),
                out.display().to_string(),
            ],
            "打包映像",
        );
    }

    fn penumbra_types(&mut self) {
        // `types` 吃源文件或 --image，不吃 .pnbproj：工程里取入口源文件。
        let target = if let Some(p) = self.workspace.penumbra() {
            p.entry_path()
        } else {
            match self.active_path() {
                Some(p) => p,
                None => {
                    self.status = "先打开源文件或工程".into();
                    return;
                }
            }
        };
        let mut args = vec!["types".to_string(), target.display().to_string()];
        if self.workspace.penumbra().is_none() && self.root.join("proj").is_dir() {
            args.push("--proj".into());
            args.push("proj".into());
        }
        self.run_tool(false, args, "导出类型表");
    }

    /// `pnb link`：链接整工程的模块关系（CLI 只打印结果，不产文件）。
    fn penumbra_link(&mut self) {
        let mut args = vec!["link".to_string()];
        if let Some(p) = self.workspace.penumbra() {
            args.push(p.entry_path().display().to_string());
            if let Some(dir) = p.file.parent() {
                args.push("--proj".into());
                args.push(dir.display().to_string());
            }
        } else if let Some(src) = self.active_path() {
            args.push(src.display().to_string());
            if self.root.join("proj").is_dir() {
                args.push("--proj".into());
                args.push("proj".into());
            }
        } else {
            self.status = "先打开源文件或工程".into();
            return;
        }
        self.run_tool(false, args, "链接");
    }

    /// `pnb run --image x.pnbx`：跑上次构建出来的映像，不再编译。
    fn penumbra_run_image(&mut self) {
        let Some(image) = self.debug_image_path().filter(|p| p.is_file()) else {
            self.status = "还没有 .pnbx 映像；先构建一次".into();
            return;
        };
        self.run_tool(
            false,
            vec![
                "run".into(),
                "--image".into(),
                image.display().to_string(),
            ],
            "运行映像",
        );
    }

    fn penumbra_abi(&mut self) {
        let Some(dir) = self.pick_out_dir("build") else {
            return;
        };
        self.run_tool(
            false,
            vec!["abi".into(), "-o".into(), dir.display().to_string()],
            "生成 C/C++ 调用包",
        );
    }

    fn penumbra_lib_info(&mut self) {
        let Some(file) = rfd::FileDialog::new()
            .set_title("选择 .pnbdll")
            .set_directory(&self.root)
            .add_filter("Penumbra 类库", &["pnbdll", "dll"])
            .pick_file()
        else {
            return;
        };
        self.run_tool(
            false,
            vec!["lib".into(), "info".into(), file.display().to_string()],
            "读取类库信息",
        );
    }

    /// Krait 这边把 `kc` 的整组子命令挂上来：tokens/index/test/doc/pkg/bcl/fmt。
    fn krait_tool(&mut self, verb: &str, label: &str) {
        // 每个子命令吃的东西不一样：tokens 只吃单个 .krt，index/test 要目录。
        let target = match verb {
            "tokens" => match self
                .active_path()
                .filter(|p| {
                    ide_krait::is_krait_path(p)
                        && p.extension()
                            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("krt"))
                })
            {
                Some(p) => p,
                None => {
                    self.status = "打印 token 需要先打开一个 .krt 文件".into();
                    return;
                }
            },
            "index" | "test" => self
                .workspace
                .krait()
                .map(|p| p.src.clone())
                .or_else(|| self.active_path().and_then(|p| p.parent().map(Path::to_path_buf)))
                .unwrap_or_else(|| self.root.clone()),
            _ => match self.cli_target() {
                Some(p) => p,
                None => {
                    self.status = "先打开 .krt 文件或 .kproj 工程".into();
                    return;
                }
            },
        };
        self.run_tool(
            true,
            vec![verb.into(), target.display().to_string()],
            label,
        );
    }

    fn krait_fmt_check(&mut self) {
        let Some(target) = self.cli_target() else {
            self.status = "先打开 .krt 文件或 .kproj 工程".into();
            return;
        };
        self.run_tool(
            true,
            vec!["fmt".into(), target.display().to_string(), "--check".into()],
            "检查排版",
        );
    }

    fn krait_doc(&mut self) {
        let Some(target) = self.cli_target() else {
            self.status = "先打开 .krt 文件或 .kproj 工程".into();
            return;
        };
        let stem = self
            .project_name()
            .replace(['（', '）'], "")
            .split(['（', ' ', '/', '\\'])
            .next()
            .unwrap_or("docs")
            .to_string();
        let Some(out) = rfd::FileDialog::new()
            .set_title("导出文档")
            .set_directory(&self.root)
            .set_file_name(format!("{stem}-api.md"))
            .save_file()
        else {
            return;
        };
        self.run_tool(
            true,
            vec![
                "doc".into(),
                target.display().to_string(),
                "-o".into(),
                out.display().to_string(),
            ],
            "导出文档",
        );
    }

    fn krait_cbyte(&mut self, pack: bool) {
        if pack {
            let Some(manifest) = rfd::FileDialog::new()
                .set_title("选择 cbyte 清单")
                .set_directory(&self.root)
                .add_filter("cbyte 清单", &["json"])
                .pick_file()
            else {
                return;
            };
            let Some(target) = self.cli_target() else {
                self.status = "先打开 .krt 文件或 .kproj 工程".into();
                return;
            };
            let Some(out) = rfd::FileDialog::new()
                .set_title("保存 cbyte 包")
                .set_directory(&self.root)
                .set_file_name("bundle.cbyt")
                .save_file()
            else {
                return;
            };
            self.run_tool(
                true,
                vec![
                    "cbyte".into(),
                    "pack".into(),
                    manifest.display().to_string(),
                    target.display().to_string(),
                    "-o".into(),
                    out.display().to_string(),
                ],
                "打包 cbyte",
            );
        } else {
            let Some(pkg) = rfd::FileDialog::new()
                .set_title("选择 .cbyt 包")
                .set_directory(&self.root)
                .add_filter("cbyte 包", &["cbyt"])
                .pick_file()
            else {
                return;
            };
            self.run_tool(
                true,
                vec![
                    "cbyte".into(),
                    "check".into(),
                    pkg.display().to_string(),
                ],
                "校验 cbyte",
            );
        }
    }

    fn krait_run_window(&mut self, ctx: &egui::Context) {
        if self.krait_run.is_none() {
            return;
        }
        let Some(target) = self.cli_target() else {
            self.krait_run = None;
            self.status = "先打开 .krt 文件或 .kproj 工程".into();
            return;
        };
        let mut action: Option<Vec<String>> = None;
        let mut close = false;
        if let Some(draft) = self.krait_run.as_mut() {
            egui::Window::new("Krait 运行参数")
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .collapsible(false)
                .resizable(false)
                .default_width(420.0)
                .show(ctx, |ui| {
                    ui.label(
                        RichText::new("对应 kc run 的 --break / --step / --async-threads")
                            .color(pal().muted)
                            .size(10.5),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("在第 N 行停下");
                        ui.add(
                            TextEdit::singleline(&mut draft.line)
                                .desired_width(70.0)
                                .hint_text("N"),
                        );
                        if ui.button("停下").clicked() {
                            let mut args = vec!["run".to_string(), target.display().to_string()];
                            if let Ok(n) = draft.line.trim().parse::<u32>() {
                                args.push("--break".into());
                                args.push(n.to_string());
                            } else {
                                ui.label(RichText::new("行号要是数字").color(pal().red).size(10.0));
                            }
                            if args.len() > 2 {
                                action = Some(args);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("单步 N 条");
                        ui.add(
                            TextEdit::singleline(&mut draft.step)
                                .desired_width(70.0)
                                .hint_text("N"),
                        );
                        if ui.button("单步").clicked() {
                            let mut args = vec!["run".to_string(), target.display().to_string()];
                            if let Ok(n) = draft.step.trim().parse::<u32>() {
                                args.push("--step".into());
                                args.push(n.to_string());
                            } else {
                                ui.label(RichText::new("步数要是数字").color(pal().red).size(10.0));
                            }
                            if args.len() > 2 {
                                action = Some(args);
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label("并发 worker");
                        ui.add(
                            TextEdit::singleline(&mut draft.threads)
                                .desired_width(70.0)
                                .hint_text("1"),
                        );
                        ui.label(
                            RichText::new("大于 1 时加 --async-threads")
                                .color(pal().muted)
                                .size(9.5),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("直接运行").clicked() {
                            action = Some(vec!["run".to_string(), target.display().to_string()]);
                        }
                        if ui.button("取消").clicked() {
                            close = true;
                        }
                    });
                });
            // 三个入口共用并发参数：谁按下去都带上。
            if let Some(args) = action.as_mut() {
                if let Ok(n) = draft.threads.trim().parse::<u32>() {
                    if n > 1 {
                        args.push("--async-threads".into());
                        args.push(n.to_string());
                    }
                }
            }
        }
        if let Some(args) = action {
            self.krait_run = None;
            self.run_tool(true, args, "运行 Krait");
        } else if close {
            self.krait_run = None;
        }
    }

    fn krait_pkg(&mut self, verify: bool) {
        let root = self
            .workspace
            .krait()
            .and_then(|p| p.path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.root.clone());
        self.run_tool(
            true,
            vec![
                "pkg".into(),
                if verify { "verify".into() } else { "lock".into() },
                root.display().to_string(),
            ],
            if verify { "校验依赖" } else { "生成依赖锁" },
        );
    }

    // ---------------------------------------------------------------- 调试
    fn debug_image_path(&self) -> Option<PathBuf> {
        if let Some(p) = self.workspace.penumbra() {
            let stem = Path::new(&p.entry)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("program");
            return Some(p.output_for_config(&self.config, stem));
        }
        let path = self.active_path()?;
        let rel = path.strip_prefix(&self.root).unwrap_or(&path);
        let stem = rel
            .with_extension("")
            .to_string_lossy()
            .replace(['\\', '/', ':'], "_");
        Some(self.root.join("build").join(format!("{stem}.pnbx")))
    }

    fn start_code_debug(&mut self) {
        // 语言隔离：工程是哪种语言就走哪套调试器。Krait 走 `kc run --debug` 的
        // 交互式会话，Penumbra 走 `pnb debug`；两边协议同一套 @@ 前缀。
        let is_krait = match &self.workspace {
            Workspace::Krait(_) => true,
            Workspace::Penumbra(_) => false,
            Workspace::Files => self
                .active_path()
                .map(|p| ide_krait::is_krait_path(&p))
                .unwrap_or(false),
        };
        if is_krait {
            if self.busy {
                self.status = "上一次运行还没结束，稍后再启动调试".into();
                return;
            }
            if self.debug_session.is_some() {
                self.close_debug_session();
            }
            if self.cli_target().is_none() {
                self.status = "先打开一个 .krt 文件，或创建 Krait 工程".into();
                return;
            }
            if !self.krait.is_file() {
                self.status = format!("找不到 Krait 编译器：{}", self.krait.display());
                return;
            }
            if !self.save_all() {
                return;
            }
            self.spawn_debug_process();
            return;
        }
        if !self.backend.can_debug() {
            self.status = "原生后端不支持 VM 行级调试；请切回 VM 字节码".into();
            return;
        }
        if self.busy {
            self.status = "构建仍在进行，稍后再启动调试".into();
            return;
        }
        if self.debug_session.is_some() {
            self.close_debug_session();
        }
        if self.workspace.penumbra().is_none() && self.active_path().is_none() {
            self.status = "请先打开一个 .pnb 文件，或创建项目".into();
            return;
        }
        if !self.compiler.is_file() {
            self.status = format!("找不到编译器：{}", self.compiler.display());
            return;
        }
        if !self.save_all() {
            return;
        }
        self.pending_debug = true;
        self.start_job(JobKind::Build);
        self.status = "构建后启动代码调试...".into();
    }

    fn spawn_debug_process(&mut self) {
        let is_krait = match &self.workspace {
            Workspace::Krait(_) => true,
            Workspace::Penumbra(_) => false,
            Workspace::Files => self
                .active_path()
                .map(|p| ide_krait::is_krait_path(&p))
                .unwrap_or(false),
        };
        let (program, args, what) = if is_krait {
            let Some(target) = self.cli_target() else {
                self.status = "请先打开一个 .krt 文件，或创建 Krait 工程".into();
                return;
            };
            if !self.krait.is_file() {
                self.status = format!("找不到 Krait 编译器：{}", self.krait.display());
                return;
            }
            let mut args = vec![
                "run".to_string(),
                target.display().to_string(),
                "--debug".to_string(),
            ];
            let key = self.documents[self.active].break_key();
            if let Some(lines) = self.debug_breaks.get(&key) {
                for line in lines {
                    args.push("--break".into());
                    // kc 的调试协议仍是裸行号（单文件入口），也别把别的文件的断点混进来。
                    args.push(line.to_string());
                }
            }
            (self.krait.clone(), args, target)
        } else {
            let Some(image) = self.debug_image_path() else {
                self.status = "请先打开一个 .pnb 文件，或创建项目".into();
                return;
            };
            if !image.is_file() {
                self.status = format!("找不到中间码：{}", image.display());
                return;
            }
            let mut args = vec![
                "debug".to_string(),
                "--image".to_string(),
                image.display().to_string(),
            ];
            for line in self.active_break_lines() {
                args.push("--break".into());
                args.push(line.to_string());
            }
            if let Some(func) = self.workspace.penumbra().map(|p| p.run_function.clone()) {
                if !func.trim().is_empty() {
                    args.push("--fn".into());
                    args.push(func);
                }
            }
            (self.compiler.clone(), args, image)
        };
        let mut cmd = Command::new(&program);
        cmd.current_dir(&self.root);
        cmd.args(&args);
        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                self.status = format!("无法启动调试器：{err}");
                return;
            }
        };
        let Some(stdin) = child.stdin.take() else {
            self.status = "调试器没有 stdin".into();
            kill_tree(&mut child);
            return;
        };
        let (tx, rx) = mpsc::channel::<String>();
        if let Some(stdout) = child.stdout.take() {
            let tx_out = tx.clone();
            thread::spawn(move || pump_lines(stdout, |l| l, tx_out));
        }
        if let Some(stderr) = child.stderr.take() {
            let tx_err = tx.clone();
            thread::spawn(move || {
                pump_lines(stderr, |l| format!("@@STDERR\t{l}"), tx_err)
            });
        }
        self.output.clear();
        self.output_ok = true;
        self.show_output = true;
        self.bottom_tab = BottomTab::Output;
        self.debug_session = Some(DebugSession {
            child,
            stdin,
            rx,
            stopped: false,
            ended: false,
            line: 0,
            module: None,
            function: String::new(),
            frames: Vec::new(),
            locals: Vec::new(),
        });
        self.output.push_str(&format!(
            "调试会话：{}  （断点 {} 个）\n",
            what.display(),
            self.break_count()
        ));
        self.status = "等待调试器停在入口...".into();
        if let Some(auth) = &self.debug {
            auth.audit("启动 代码调试");
        }
    }

    fn debug_send(&mut self, command: &str) {
        let Some(session) = &mut self.debug_session else {
            return;
        };
        let _ = session.stdin.write_all(command.as_bytes());
        let _ = session.stdin.write_all(b"\n");
        let _ = session.stdin.flush();
    }

    fn close_debug_session(&mut self) {
        if let Some(mut session) = self.debug_session.take() {
            let _ = session.stdin.write_all(b"q\n");
            let _ = session.stdin.flush();
            kill_tree(&mut session.child);
        }
    }

    /// 断点按文件存（同一路径的两个标签共用），并带模块名发给调试器：
    /// 只记行号的话，多文件工程里所有文件的第 5 行都会命中。
    fn toggle_breakpoint(&mut self) {
        let Some(doc) = self.documents.get(self.active) else {
            return;
        };
        let doc_key = doc.break_key();
        let module = doc.module_name();
        let is_krait = ide_krait::is_krait_ext(doc.ext());
        let is_designer = doc.is_designer();
        if is_designer {
            return;
        }
        let line = doc.cursor_line as u32;
        let set = self.debug_breaks.entry(doc_key.clone()).or_default();
        if set.contains(&line) {
            set.remove(&line);
            let empty = set.is_empty();
            if empty {
                self.debug_breaks.remove(&doc_key);
            }
            self.status = format!("已移除第 {line} 行断点");
            if self.debug_session.is_some() {
                let spec = if is_krait {
                    line.to_string()
                } else {
                    format!("{module}:{line}")
                };
                self.debug_send(&format!("delete {spec}"));
            }
        } else {
            set.insert(line);
            self.status = format!("已在第 {line} 行设置断点");
            if self.debug_session.is_some() {
                let spec = if is_krait {
                    line.to_string()
                } else {
                    format!("{module}:{line}")
                };
                self.debug_send(&format!("break {spec}"));
            }
        }
        // Krait/Penumbra 两边的调试器都认 break/delete，会话在跑就立刻同步；
        // 不在跑就只记在集合里，下次启动时作为 --break 参数带过去。
    }

    /// 所有已打开文档的断点，统一带模块名发给调试器。
    /// 只发当前标签的断点，会导致在 A 文件下好断点、从 B 启动调试时全部失效。
    fn active_break_lines(&self) -> Vec<String> {
        let mut out = BTreeSet::new();
        for doc in &self.documents {
            let Some(lines) = self.debug_breaks.get(&doc.break_key()) else {
                continue;
            };
            let module = doc.module_name();
            for line in lines {
                out.insert(format!("{module}:{line}"));
            }
        }
        out.into_iter().collect()
    }

    fn break_count(&self) -> usize {
        self.debug_breaks.values().map(|s| s.len()).sum()
    }

    fn poll_debug(&mut self) {
        let Some(session) = &self.debug_session else {
            return;
        };
        let mut lines = Vec::new();
        while lines.len() < 96 {
            match session.rx.try_recv() {
                Ok(line) => lines.push(line),
                Err(_) => break,
            }
        }
        for line in lines {
            self.consume_debug_line(&line);
        }
        // 被调试的程序如果死循环打印，协议行同样会把面板撑爆。
        if self.output.len() > OUTPUT_MAX_BYTES * 2 {
            self.output = cap_output(&self.output);
        }
        let exited = self
            .debug_session
            .as_mut()
            .and_then(|s| s.child.try_wait().ok().flatten())
            .is_some();
        if exited {
            if let Some(session) = &mut self.debug_session {
                if !session.ended {
                    session.ended = true;
                    session.stopped = false;
                    self.output.push_str("── 调试器已退出（未收到 END）\n");
                    self.status = "调试器已退出".into();
                }
            }
        }
    }

    fn consume_debug_line(&mut self, line: &str) {
        if let Some(rest) = line.strip_prefix("@@STOP\t") {
            let mut parts = rest.splitn(2, '\t');
            let line_no = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
            let function = parts.next().unwrap_or("").to_string();
            let module = function
                .rsplit_once("::")
                .map(|(module, _)| module.to_string());
            if let Some(session) = &mut self.debug_session {
                session.stopped = true;
                session.line = line_no;
                session.module = module.clone();
                session.function = function.clone();
                session.frames.clear();
                session.locals.clear();
            }
            // 优先跳到声明了该模块的标签；找不到才落回当前标签。
            let target = module.as_deref().and_then(|module| {
                self.documents
                    .iter()
                    .position(|doc| doc.module_name() == module)
            });
            let target = target.unwrap_or(self.active);
            for doc in &mut self.documents {
                doc.jump_line = None;
            }
            self.active = target;
            if let Some(doc) = self.documents.get_mut(target) {
                doc.jump_line = Some(line_no as usize);
            }
            self.output.push_str(&format!("● 暂停在第 {line_no} 行  {function}\n"));
            self.status = format!("调试暂停：第 {line_no} 行");
            self.test_note(format!("DEBUG STOP {line_no} {function}"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@FRAME\t") {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() >= 4 {
                let index = parts[0].parse().unwrap_or(0);
                let line_no = parts[1].parse().unwrap_or(0);
                if let Some(session) = &mut self.debug_session {
                    session.frames.push(DebugFrameView {
                        index,
                        name: parts[2].to_string(),
                        line: line_no,
                    });
                }
                self.output
                    .push_str(&format!("  #{index} {}  第 {line_no} 行\n", parts[2]));
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("@@LOCAL\t") {
            let parts: Vec<&str> = rest.splitn(3, '\t').collect();
            if parts.len() == 3 {
                if let (Ok(frame), Ok(slot)) = (parts[0].parse::<usize>(), parts[1].parse::<usize>()) {
                    if let Some(session) = &mut self.debug_session {
                        if Some(frame) == session.frames.last().map(|f| f.index) {
                            session.locals.push((slot, parts[2].to_string()));
                        }
                    }
                    // Krait 的文本自带“名字 = 值”，再套一层 slot 就成了三重等号。
                    if parts[2].contains(" = ") {
                        self.output.push_str(&format!("      {}\n", parts[2]));
                    } else {
                        self.output.push_str(&format!("      slot {slot} = {}\n", parts[2]));
                    }
                }
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("@@WATCH\t") {
            let parts: Vec<&str> = rest.splitn(2, '\t').collect();
            if parts.len() == 2 {
                if let Ok(slot) = parts[0].parse::<usize>() {
                    self.debug_watches.insert(slot, parts[1].to_string());
                }
            }
            return;
        }
        if let Some(rest) = line.strip_prefix("@@INFO\t") {
            self.output.push_str(&format!("      {rest}\n"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@END\t") {
            let parts: Vec<&str> = rest.splitn(2, '\t').collect();
            if let Some(session) = &mut self.debug_session {
                session.ended = true;
                session.stopped = false;
            }
            let steps = parts.first().copied().unwrap_or("?");
            let result = parts.get(1).copied().unwrap_or("");
            self.output
                .push_str(&format!("── 调试结束：步数 {steps}，结果 {result}\n"));
            self.status = format!("调试结束：{result}");
            self.test_note(format!("DEBUG END {result}"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@ERROR\t") {
            if let Some(session) = &mut self.debug_session {
                session.ended = true;
                session.stopped = false;
            }
            self.output.push_str(&format!("ERR {rest}\n"));
            self.output_ok = false;
            self.status = format!("调试失败：{rest}");
            self.test_note(format!("DEBUG ERR {rest}"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@OUT\t") {
            self.output.push_str(&format!("prog> {rest}\n"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@LOG\t") {
            self.output.push_str(&format!("log> {rest}\n"));
            return;
        }
        if let Some(rest) = line.strip_prefix("@@STDERR\t") {
            self.output.push_str(&format!("stderr> {rest}\n"));
            return;
        }
        if line.starts_with("@@HINT") || line.starts_with("@@OK") {
            return;
        }
        if !line.is_empty() {
            self.output.push_str(line);
            self.output.push('\n');
        }
    }

    fn debug_bar(&mut self, ui: &mut egui::Ui) {
        let Some(session) = &self.debug_session else {
            return;
        };
        let stopped = session.stopped;
        let ended = session.ended;
        let line = session.line;
        let function = session.function.clone();
        let frames = session.frames.clone();
        let locals = session.locals.clone();
        let mut action: Option<&'static str> = None;
        let mut add_watch: Option<usize> = None;
        let mut clear_watches = false;

        egui::Panel::top("debug_bar")
            .exact_size(92.0)
            .frame(
                egui::Frame::NONE
                    .fill(Color32::from_rgb(18, 13, 10))
                    .stroke(egui::Stroke::new(1.0, DFRISC_ORANGE))
                    .inner_margin(egui::Margin::symmetric(10, 5)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(if ended {
                            "DEBUG // 已结束"
                        } else if stopped {
                            "DEBUG // 已暂停"
                        } else {
                            "DEBUG // 运行中"
                        })
                        .monospace()
                        .strong()
                        .size(11.0)
                        .color(if ended {
                            pal().muted
                        } else if stopped {
                            DFRISC_ORANGE
                        } else {
                            Color32::from_rgb(124, 255, 178)
                        }),
                    );
                    if line > 0 {
                        ui.label(
                            RichText::new(format!("L{line}  {function}"))
                                .monospace()
                                .size(10.0)
                                .color(pal().text),
                        );
                    }
                    if !ended {
                        if ui
                            .add_enabled(stopped, egui::Button::new("继续 (F5)"))
                            .on_disabled_hover_text("程序正在运行")
                            .clicked()
                        {
                            action = Some("continue");
                        }
                        if ui
                            .add_enabled(stopped, egui::Button::new("跳过 (F10)"))
                            .on_disabled_hover_text("程序正在运行")
                            .on_hover_text("执行到同一调用深度的下一行，不进入被调函数")
                            .clicked()
                        {
                            action = Some("next");
                        }
                        if ui
                            .add_enabled(stopped, egui::Button::new("进入 (F11)"))
                            .on_disabled_hover_text("程序正在运行")
                            .on_hover_text("进入下一行调用的函数")
                            .clicked()
                        {
                            action = Some("step");
                        }
                        if ui
                            .add_enabled(stopped, egui::Button::new("跳出 (Shift+F11)"))
                            .on_disabled_hover_text("程序正在运行")
                            .on_hover_text("执行到当前函数返回")
                            .clicked()
                        {
                            action = Some("finish");
                        }
                        if ui
                            .add_enabled(stopped, egui::Button::new("停止 (Shift+F5)"))
                            .clicked()
                        {
                            action = Some("stop");
                        }
                    }
                    ui.separator();
                    if ui
                        .button(format!("断点 {}", self.break_count()))
                        .on_hover_text("F9：在当前行切换断点")
                        .clicked()
                    {
                        action = Some("break");
                    }
                    if ui.button("关闭").clicked() {
                        action = Some("close");
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} 帧", frames.len()))
                                .monospace()
                                .size(9.0)
                                .color(pal().muted),
                        );
                    });
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    if !frames.is_empty() {
                        ui.label(
                            RichText::new(
                                frames
                                    .iter()
                                    .rev()
                                    .take(3)
                                    .map(|f| format!("#{} {}:{}", f.index, f.name, f.line))
                                    .collect::<Vec<_>>()
                                    .join("  ←  "),
                            )
                            .monospace()
                            .size(8.5)
                            .color(pal().muted),
                        );
                        ui.separator();
                    }
                    if locals.is_empty() {
                        ui.label(
                            RichText::new("（无局部变量）")
                                .monospace()
                                .size(9.0)
                                .color(pal().muted),
                        );
                    }
                    for (slot, value) in locals.iter().take(18) {
                        ui.label(
                            RichText::new(format!("slot{slot}={value}"))
                                .monospace()
                                .size(9.0)
                                .color(DFRISC_SILVER),
                        );
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("监视")
                            .monospace()
                            .size(9.0)
                            .color(pal().muted),
                    );
                    ui.add(
                        TextEdit::singleline(&mut self.debug_watch_input)
                            .desired_width(54.0)
                            .hint_text("slot"),
                    );
                    if ui.small_button("+").on_hover_text("添加监视槽").clicked() {
                        add_watch = self.debug_watch_input.trim().parse::<usize>().ok();
                    }
                    if ui.small_button("清空").clicked() {
                        clear_watches = true;
                    }
                    for (slot, value) in self.debug_watches.iter().take(6) {
                        ui.label(
                            RichText::new(format!("watch{slot}={value}"))
                                .monospace()
                                .size(9.0)
                                .color(DFRISC_ORANGE),
                        );
                    }
                });
            });

        if let Some(slot) = add_watch {
            self.debug_watches.insert(slot, "…".into());
            self.debug_send(&format!("watch {slot}"));
        }
        if clear_watches {
            self.debug_watches.clear();
        }

        match action {
            Some("continue") => self.debug_send("continue"),
            Some("next") => self.debug_send("next"),
            Some("step") => self.debug_send("step"),
            Some("finish") => self.debug_send("finish"),
            Some("stop") => {
                self.debug_send("quit");
                self.close_debug_session();
                self.status = "调试已停止".into();
            }
            Some("break") => self.toggle_breakpoint(),
            Some("close") => {
                self.close_debug_session();
                self.status = "调试会话已关闭".into();
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- 外部改动、自动保存与自检
    fn bus_screenshot_event(&mut self, ctx: &egui::Context) {
        if self.bus_shot.is_none() {
            return;
        }
        // 像素由 eframe 在下一帧读回，从通道里取；还没到就再等一帧。
        if !self.bus_screenshot_ready() {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    /// 外部改动轮询：活动文件在 IDE 外被改过，且本地没有未保存修改时直接重载；
    /// 本地有修改时只提示冲突，绝不替用户决定覆盖哪一边。
    fn check_external_changes(&mut self) {
        if self.last_disk_check.elapsed() < Duration::from_millis(1000) {
            return;
        }
        self.last_disk_check = Instant::now();
        let Some(doc) = self.documents.get(self.active) else {
            return;
        };
        let Some(path) = doc.path.clone() else {
            return;
        };
        let Ok(text) = fs::read_to_string(&path) else {
            return;
        };
        let hash = code_hash(&text);
        if doc.disk_hash == Some(hash) {
            return;
        }
        if doc.dirty {
            self.status = format!(
                "{} 在 IDE 外被改过；本地也有未保存修改，保存前请先决定覆盖还是重新载入",
                rel_path(&self.root, &path)
            );
            return;
        }
        let doc = &mut self.documents[self.active];
        doc.code = text;
        doc.dirty = false;
        doc.disk_hash = Some(hash);
        doc.disk_stamp = file_stamp(&path);
        doc.highlight_cache.borrow_mut().take();
        doc.jump_line = Some(doc.cursor_line.max(1));
        self.status = format!("已重新载入 {}（磁盘被外部修改）", rel_path(&self.root, &path));
    }

    /// 停手 1.2 秒就把脏文件写回磁盘。没名字的新文件不偷偷弹保存框，留给用户自己 Ctrl+S。
    fn autosave_tick(&mut self) {
        if !self.autosave || self.documents.is_empty() {
            return;
        }
        if self.last_edit.elapsed() < Duration::from_millis(1200) {
            return;
        }
        let dirty: Vec<usize> = self
            .documents
            .iter()
            .enumerate()
            .filter(|(_, d)| d.dirty && d.path.is_some())
            .map(|(i, _)| i)
            .collect();
        if dirty.is_empty() {
            return;
        }
        let mut saved = 0usize;
        let mut failed: Option<String> = None;
        for idx in dirty {
            // 自动保存不抢外部改动：有冲突就跳过并在状态栏说清楚，
            // 让用户自己决定是覆盖还是重新载入。
            if self.save_doc_mode(idx, false) {
                saved += 1;
            } else if failed.is_none() {
                // save_doc_mode 已经把原因写进状态栏，这里只留第一条。
                failed = Some(self.status.clone());
            }
        }
        if saved == 0 {
            if let Some(msg) = failed {
                self.status = msg;
            }
            return;
        }
        self.autosaved_at = Some(Instant::now());
        self.status = match failed {
            Some(msg) => format!("已自动保存 {saved} 个文件；{msg}"),
            None => format!("已自动保存 {saved} 个文件"),
        };
    }

    fn auto_check_tick(&mut self) {
        if !self.auto_check || self.busy || self.documents.is_empty() {
            return;
        }
        if self.last_edit.elapsed() < Duration::from_millis(900) {
            return;
        }
        let idx = self.active;
        let Some(doc) = self.documents.get(idx) else {
            return;
        };
        if doc.path.is_none() || doc.is_designer() {
            return;
        }
        // 语言隔离：工程是哪种语言，就只用那套编译器检查。Penumbra 工程里打开
        // 的 `.krt` 只是文本，不跑 Krait 语法审核；反过来也一样。
        let doc_lang = doc.path.as_deref().and_then(Lang::of_path);
        let workspace_lang = match &self.workspace {
            Workspace::Penumbra(_) => Some(Lang::Penumbra),
            Workspace::Krait(_) => Some(Lang::Krait),
            Workspace::Files => None,
        };
        if let Some(lang) = workspace_lang {
            if doc_lang != Some(lang) {
                return;
            }
        }
        if doc_lang.is_none() {
            return;
        }
        // 内容没变就别再跑一遍编译器；自动保存不再参与判断，
        // 保存和“分析”是两件事，各自按自己的时机走。
        let stamp = code_stamp(doc.id, &doc.code);
        if self.checked == Some(stamp) {
            return;
        }
        self.checked = Some(stamp);
        if self.documents[idx].dirty {
            self.save_doc(idx);
        }
        self.start_job_inner(JobKind::Check, true);
    }

    fn poll_job(&mut self) {
        // 子进程逐行输出：边跑边进控制台，别等它退出了才一次性刷。
        // 后台静默分析不往面板里写：它一改代码就自己跑，写进去会把用户
        // 关掉的输出面板重新弹出来，还冲掉上一次构建的日志。
        let mut streamed = false;
        while let Ok(line) = self.job_line_rx.try_recv() {
            if self.job_silent {
                continue;
            }
            if self.job_clear_pending {
                self.output.clear();
                self.diagnostics.clear();
                self.job_clear_pending = false;
            }
            if !self.output.is_empty() && !self.output.ends_with('\n') {
                self.output.push('\n');
            }
            self.output.push_str(&line);
            self.output.push('\n');
            if self.output.len() > OUTPUT_MAX_BYTES * 2 {
                self.output = cap_output(&self.output);
            }
            streamed = true;
        }
        if streamed && !self.job_silent {
            self.show_output = true;
        }
        if let Ok(r) = self.rx.try_recv() {
            self.busy = false;
            self.job = None;
            self.job_silent = false;
            let stopped_by_user = std::mem::take(&mut self.job_stopped);
            self.output_ok = r.ok;
            let diags = if r.krait {
                ide_krait::parse_diagnostics(&r.output)
            } else {
                parse_diagnostics(&r.output)
            };
            if r.kind == JobKind::Disassemble {
                self.disasm = r.output;
                self.bottom_tab = BottomTab::Intermediate;
                self.show_output = true;
                self.status = if r.ok {
                    "中间代码已刷新".into()
                } else {
                    "反汇编失败".into()
                };
                return;
            }
            // `r.output` 下面要判断“失败但没给位置”，先记下非空性再搬进面板。
            let had_output = !r.output.trim().is_empty();
            if !r.silent {
                self.job_clear_pending = false;
                if r.spawn_failed && !self.output.is_empty() {
                    // 编译器都没起来，上一次的日志还留着；把原因追加上去，
                    // 别让用户以为上一次构建的成功/失败凭空消失。
                    if !self.output.ends_with('\n') {
                        self.output.push('\n');
                    }
                    self.output.push_str("—— 本次任务未能启动 ——\n");
                    self.output.push_str(&r.output);
                } else {
                    self.output = cap_output(&r.output);
                }
            }
            self.diagnostics = diags;
            // 这一批诊断属于此刻的前台文件；把 active_seen 对齐，
            // 否则下一帧的“切了标签就清诊断”会把刚编出来的结果一起清掉。
            self.active_seen = self.active;
            if !r.ok && self.diagnostics.iter().any(|d| d.error) {
                self.bottom_tab = BottomTab::Errors;
                self.show_output = true;
            }
            let errors = self.diagnostics.iter().filter(|d| d.error).count();
            let warnings = self.diagnostics.iter().filter(|d| !d.error).count();
            self.status = if r.ok {
                match r.kind {
                    JobKind::Check if r.silent => format!("分析通过（{warnings} 个警告）"),
                    JobKind::Check if warnings > 0 => {
                        format!("检查通过（{warnings} 个警告）")
                    }
                    JobKind::Check => "检查通过".into(),
                    JobKind::Build => self.backend.build_ok_text().to_string(),
                    JobKind::Run => "运行结束".into(),
                    JobKind::Disassemble => "中间代码已刷新".into(),
                    JobKind::Tool => "命令完成".into(),
                }
            } else if r.silent {
                if errors == 0 && warnings == 0 && had_output {
                    "分析失败（错误没有带位置，见输出）".into()
                } else {
                    format!("分析：{errors} 个错误，{warnings} 个警告")
                }
            } else if errors == 0 && warnings == 0 && had_output {
                // 编译器失败但没给“位置 + 严重度”的行（K-P002、读不出文件这类）：
                // 说清楚去看输出，别让错误页显示 0 条还写“检查失败”。
                format!("{}失败（错误没有带位置，见输出）", r.kind.label())
            } else {
                format!("{}失败", r.kind.label())
            };
            if stopped_by_user {
                self.status = "已停止（用户中断）".into();
            }
            if r.kind == JobKind::Build && r.ok && self.pending_debug {
                self.pending_debug = false;
                self.spawn_debug_process();
            } else if r.kind == JobKind::Build && !r.ok {
                self.pending_debug = false;
            }
        }
    }

    /// 跳到 `文件:行`。诊断里的路径一般相对工作区，也有相对工程文件目录的写法，
    /// 两个基准都试一下；都找不到就明说，不要把当前文件的光标挪到别的行。
    fn jump_to(&mut self, path: &str, line: usize) {
        let raw = Path::new(path);
        let mut candidates: Vec<PathBuf> = if raw.is_absolute() {
            vec![raw.to_path_buf()]
        } else {
            let mut list = vec![self.root.join(raw)];
            if let Some(dir) = self.project_path().and_then(|p| p.parent().map(Path::to_path_buf)) {
                list.push(dir.join(raw));
            }
            list
        };
        candidates.retain(|p| p.is_file());
        let Some(target) = candidates.into_iter().next() else {
            self.status = format!("找不到文件：{path}");
            return;
        };
        self.open_document(target.clone());
        if self
            .active_path()
            .map(|active| ide_bus::same_path(&active, &target))
            .unwrap_or(false)
        {
            if let Some(doc) = self.active_doc_mut() {
                doc.jump_line = Some(line.max(1));
            }
        }
    }

    fn find_next(&mut self) {
        self.find_in_direction(true);
    }

    fn find_prev(&mut self) {
        self.find_in_direction(false);
    }

    fn find_in_direction(&mut self, forward: bool) {
        if self.find_query.is_empty() {
            return;
        }
        let Some(doc) = self.active_doc() else { return };
        // 起点接着上一次命中往后走；没有上一次就从光标处开始。
        // 以前固定用“当前行行首”，按第二下 F3 又找到同一处，等于卡死。
        let caret = line_char_index(&doc.code, doc.cursor_line)
            + doc.cursor_col.saturating_sub(1);
        let same_query = self.find_query_last == self.find_query;
        let start_char = match self.find_state {
            Some((id, at)) if same_query && id == doc.id => {
                if forward {
                    at
                } else {
                    at.saturating_sub(1)
                }
            }
            _ => {
                if forward {
                    caret
                } else {
                    caret.saturating_sub(1)
                }
            }
        };
        let start = char_to_byte(&doc.code, start_char);
        let found = find_range_in(&doc.code, &self.find_query, start, forward, true);
        let Some((byte, byte_end)) = found else {
            self.find_state = None;
            self.status = format!("找不到 \"{}\"", self.find_query);
            return;
        };
        let (line, _) = line_col(&doc.code, byte_to_char(&doc.code, byte));
        let id = doc.id;
        // 往后找记“命中结束”，往前找记“命中开始”，否则反向会反复命中同一处。
        let anchor = if forward {
            byte_to_char(&doc.code, byte_end)
        } else {
            byte_to_char(&doc.code, byte)
        };
        if let Some(doc) = self.active_doc_mut() {
            doc.jump_line = Some(line);
        }
        self.find_query_last = self.find_query.clone();
        self.find_state = Some((id, anchor));
        self.status = format!("找到 \"{}\"（第 {line} 行）", self.find_query);
    }

    fn replace_current(&mut self) {
        if self.find_query.is_empty() {
            self.status = "查找内容为空".into();
            return;
        }
        let Some(doc) = self.active_doc() else { return };
        let caret = line_char_index(&doc.code, doc.cursor_line)
            + doc.cursor_col.saturating_sub(1);
        let same_query = self.find_query_last == self.find_query;
        let start_char = match self.find_state {
            Some((id, at)) if same_query && id == doc.id => at,
            _ => caret,
        };
        let start = char_to_byte(&doc.code, start_char);
        let Some((byte_start, byte_end)) =
            find_range_in(&doc.code, &self.find_query, start, true, true)
        else {
            self.find_state = None;
            self.status = format!("找不到 \"{}\"", self.find_query);
            return;
        };
        let id = doc.id;
        let replacement = self.replace_query.clone();
        let mut line = 1;
        let mut after_char = start_char;
        if let Some(doc) = self.active_doc_mut() {
            doc.code.replace_range(byte_start..byte_end, &replacement);
            let after = byte_start + replacement.len();
            line = line_col(&doc.code, byte_to_char(&doc.code, after)).0;
            after_char = byte_to_char(&doc.code, after);
            doc.dirty = true;
            doc.jump_line = Some(line);
        }
        self.find_query_last = self.find_query.clone();
        self.find_state = Some((id, after_char));
        self.last_edit = Instant::now();
        self.status = format!("已替换 1 处（第 {line} 行）");
    }

    fn replace_all(&mut self) {
        if self.find_query.is_empty() {
            self.status = "查找内容为空".into();
            return;
        }
        let query = self.find_query.clone();
        let replacement = self.replace_query.clone();
        let Some(doc) = self.active_doc_mut() else { return };
        let source = doc.code.as_str();
        let hay = source.to_ascii_lowercase();
        let needle = query.to_ascii_lowercase();
        if needle.is_empty() {
            self.status = "查找内容为空".into();
            return;
        }
        let mut out = String::with_capacity(source.len());
        let mut last = 0;
        let mut from = 0;
        let mut count = 0usize;
        let mut first_line = None;
        while let Some(pos) = hay[from..].find(&needle) {
            let start = from + pos;
            let end = start + needle.len();
            out.push_str(&source[last..start]);
            out.push_str(&replacement);
            if first_line.is_none() {
                first_line = Some(line_col(source, byte_to_char(source, start)).0);
            }
            last = end;
            from = end;
            count += 1;
        }
        if count == 0 {
            self.status = format!("找不到 \"{}\"", query);
            return;
        }
        out.push_str(&source[last..]);
        doc.code = out;
        doc.dirty = true;
        if let Some(line) = first_line {
            doc.jump_line = Some(line);
        }
        self.find_state = None;
        self.find_query_last = self.find_query.clone();
        self.last_edit = Instant::now();
        self.status = format!("已替换 {count} 处");
    }

    fn go_to_line(&mut self, requested: usize) {
        let Some(doc) = self.active_doc_mut() else {
            self.status = "没有打开的文档".into();
            return;
        };
        let line = requested.max(1).min(doc.code.lines().count().max(1));
        doc.jump_line = Some(line);
        self.status = format!("已转到第 {line} 行");
    }

    /// 取活动文档光标处的标识符。找不到就退回"当前行第一个标识符"——    /// 查找引用本来就该容忍光标停在哪一格。
    fn identifier_at_cursor(&self) -> Option<String> {
        let doc = self.active_doc()?;
        let line = doc.code.lines().nth(doc.cursor_line.saturating_sub(1))?;
        ident_at_line(line, doc.cursor_col.saturating_sub(1))
    }

    /// 查找引用 = 用光标处的标识符跑一次项目内文本搜索。
    /// 不做语义级引用分析（那要整图求解）：文本级足够回答"哪些文件提到它"，
    /// 结果面板里逐条点开就能核对，比给出一个"精确但可能漏"的列表更诚实。
    fn find_references(&mut self) {
        let Some(word) = self.identifier_at_cursor() else {
            self.status = "光标处没有可查找的标识符".into();
            return;
        };
        self.global_query = word.clone();
        self.global_is_references = true;
        self.show_global_search = true;
        self.focus_global = false;
        self.run_global_search();
        self.status = format!("查找引用：{word}");
    }

    fn run_global_search(&mut self) {        let query = self.global_query.trim().to_string();
        self.global_results.clear();
        if query.is_empty() {
            self.global_status = "输入要搜索的文字".into();
            return;
        }
        self.search_seq += 1;
        let seq = self.search_seq;
        let files = self.files.clone();
        let tx = self.search_tx.clone();
        self.search_pending = true;
        self.global_status = format!("搜索中... {} 个文件", files.len());
        thread::spawn(move || {
            let needle = query.to_ascii_lowercase();
            let mut hits = Vec::new();
            'files: for path in files {
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                for (index, line) in text.lines().enumerate() {
                    if !line.to_ascii_lowercase().contains(&needle) {
                        continue;
                    }
                    let preview: String = line.trim().chars().take(120).collect();
                    hits.push(SearchHit {
                        path: path.clone(),
                        line: index + 1,
                        preview,
                    });
                    if hits.len() >= 500 {
                        break 'files;
                    }
                }
            }
            let _ = tx.send(SearchDone { seq, hits });
        });
    }

    fn poll_search(&mut self) {
        let mut newest: Option<SearchDone> = None;
        while let Ok(done) = self.search_rx.try_recv() {
            if newest.as_ref().map(|n| done.seq >= n.seq).unwrap_or(true) {
                newest = Some(done);
            }
        }
        if let Some(done) = newest {
            if done.seq == self.search_seq {
                self.global_status = format!("找到 {} 处", done.hits.len());
                self.global_results = done.hits;
                self.search_pending = false;
            }
        }
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(Key::P)) {
            self.palette_open = true;
            self.focus_palette = true;
            self.palette_query.clear();
        }
        // F2：不占 Ctrl，和 VS 的“重命名符号”同键位；对话框开着时不再重复开。
        if ctx.input(|i| !i.modifiers.command && i.key_pressed(Key::F2)) && !self.rename.open {
            self.open_rename();
        }
        // F12：转到定义；Shift+F12：查找引用。和 VS 同键位。
        if ctx.input(|i| !i.modifiers.command && i.modifiers.shift && i.key_pressed(Key::F12)) {
            self.find_references();
        } else if ctx.input(|i| !i.modifiers.command && i.key_pressed(Key::F12)) {
            self.goto_definition();
        }
        // Ctrl+Shift+I：格式化文档（Krait 交给 kc fmt）。
        if ctx.input(|i| i.modifiers.command && i.modifiers.shift && i.key_pressed(Key::I)) {
            self.format_document();
        }
        let flags = ctx.input(|i| {
            let cmd = i.modifiers.command;
            let shift = i.modifiers.shift;
            (
                cmd && i.key_pressed(Key::N),
                cmd && i.key_pressed(Key::O) && !shift,
                cmd && shift && i.key_pressed(Key::O),
                cmd && i.key_pressed(Key::S) && !shift,
                cmd && shift && i.key_pressed(Key::S),
                cmd && i.key_pressed(Key::W),
                cmd && i.key_pressed(Key::K),
                cmd && (i.key_pressed(Key::B) || (shift && i.key_pressed(Key::B))),
                i.key_pressed(Key::F5),
                cmd && i.key_pressed(Key::F),
                cmd && i.key_pressed(Key::Tab),
                cmd && shift && i.key_pressed(Key::T),
                cmd && shift && i.key_pressed(Key::D),
                cmd && shift && i.key_pressed(Key::G),
                i.key_pressed(Key::F9),
                i.key_pressed(Key::F10),
                shift && i.key_pressed(Key::F5),
                !shift && i.key_pressed(Key::F11),
                shift && i.key_pressed(Key::F11),
            )
        });
        if flags.0 {
            self.new_file();
        }
        if flags.1 {
            self.open_file_dialog();
        }
        if flags.2 {
            self.open_project_dialog();
        }
        if flags.3 {
            self.save_active();
        }
        if flags.4 {
            self.save_as_doc(self.active);
        }
        if flags.5 {
            self.request_close_doc(self.active);
        }
        if flags.6 {
            self.start_job(JobKind::Check);
        }
        if flags.7 {
            self.start_job(JobKind::Build);
        }
        if flags.8 {
            if self.debug_session.as_ref().is_some_and(|s| s.stopped) {
                self.debug_send("continue");
            } else {
                self.start_job(JobKind::Run);
            }
        }
        if flags.9 {
            self.find_open = true;
            self.focus_find = true;
            self.find_state = None;
        }
        if flags.10 && !self.documents.is_empty() {
            self.active = (self.active + 1) % self.documents.len();
        }
        if flags.11 {
            let next = self.theme.next();
            self.set_theme(ctx, next);
        }
        if flags.12 && self.debug.is_some() {
            self.show_test_deck = true;
        }
        if flags.13 {
            self.show_dfrisc_guide = !self.show_dfrisc_guide;
        }
        if flags.14 {
            self.toggle_breakpoint();
        }
        if flags.15 && self.debug_session.as_ref().is_some_and(|s| s.stopped) {
            self.debug_send("next");
        }
        if flags.16 {
            // Shift+F5：有调试会话就停调试，否则停掉正在跑的构建/运行。
            if self.debug_session.is_some() {
                self.debug_send("quit");
                self.close_debug_session();
                self.status = "调试已停止".into();
            } else {
                self.stop_job();
            }
        }
        if flags.17 && self.debug_session.as_ref().is_some_and(|s| s.stopped) {
            self.debug_send("step");
        }
        if flags.18 && self.debug_session.as_ref().is_some_and(|s| s.stopped) {
            self.debug_send("finish");
        }

        let (next_find, prev_find, replace_key, goto_key, quick_key, global_key) =
            ctx.input(|i| {
                let cmd = i.modifiers.command;
                let shift = i.modifiers.shift;
                (
                    !shift && i.key_pressed(Key::F3),
                    shift && i.key_pressed(Key::F3),
                    cmd && i.key_pressed(Key::H),
                    cmd && !shift && i.key_pressed(Key::G),
                    cmd && i.key_pressed(Key::P),
                    cmd && shift && i.key_pressed(Key::F),
                )
            });
        if next_find {
            self.find_next();
        }
        if prev_find {
            self.find_prev();
        }
        if replace_key {
            self.find_open = true;
            self.replace_open = true;
            self.focus_replace = true;
            self.find_state = None;
        }
        if goto_key {
            self.show_goto = true;
            self.focus_goto = true;
        }
        if quick_key {
            self.show_quick_open = true;
            self.focus_quick = true;
        }
        if global_key {
            self.show_global_search = true;
            self.focus_global = true;
        }
    }

    fn edit_active(&mut self, ctx: &egui::Context, action: EditAction) {
        let Some(active) = self.documents.get(self.active) else {
            return;
        };
        let editor_id = egui::Id::unique(("editor", active.id));
        let changed = apply_edit_action(
            ctx,
            editor_id,
            &mut self.documents[self.active].code,
            action,
        );
        if changed {
            self.documents[self.active].dirty = true;
            self.last_edit = Instant::now();
        }
    }

    fn handle_close(&mut self, ctx: &egui::Context) {
        if !ctx.input(|i| i.viewport().close_requested()) {
            return;
        }
        // 开着自动保存就当“退出即保存”：有名字的文件直接写回，别拿一个
        // “还有未保存的修改”把已经存过的东西再问一遍。外部改过的文件不写，
        // 留给用户自己决定。
        if self.autosave {
            for i in 0..self.documents.len() {
                if self.documents[i].dirty {
                    self.save_doc_mode(i, false);
                }
            }
        }
        // 还有存不掉的修改（自动保存没开，或保存撞上外部改动）：
        // 先把关闭拦下来问用户，别在这时候把还在跑的编译器杀掉。
        if self.documents.iter().any(|d| d.dirty) {
            self.pending = Some(Pending::Quit);
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            return;
        }
        // 确认要关了才收进程：关窗时把正在跑的编译器连同子进程一起收掉，
        // 否则 kc/pnb 变孤儿，一直占着 build 目录里的产物。
        self.stop_background_processes();
        self.save_prefs();
    }

    fn execute_pending(&mut self, ctx: &egui::Context, pending: Pending) {
        match pending {
            Pending::Quit => {
                self.stop_background_processes();
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Pending::CloseDoc(i, _) => self.close_doc(i),
            Pending::SwitchProject(p) => {
                if ide_krait::is_krait_path(&p) {
                    self.load_krait_project(&p);
                } else {
                    self.load_project(&p);
                }
            }
        }
    }

    fn pending_modal(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.pending.clone() else {
            return;
        };
        let mut choice: Option<&str> = None;
        let title = match &pending {
            Pending::Quit => "退出 Antumbra Studio",
            Pending::CloseDoc(_, _) => "关闭文档",
            Pending::SwitchProject(_) => "切换项目",
        };
        let message = match &pending {
            Pending::Quit => "还有未保存的修改。保存后退出？".to_string(),
            Pending::CloseDoc(_, name) => format!("{name} 还有未保存的修改。"),
            Pending::SwitchProject(_) => "切换项目会重新加载工作区。保存当前修改？".to_string(),
        };
        egui::Window::new(title)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(RichText::new(message).color(pal().text));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("保存").color(pal().bg))
                                .fill(pal().accent),
                        )
                        .clicked()
                    {
                        choice = Some("save");
                    }
                    if ui.button("放弃修改").clicked() {
                        choice = Some("discard");
                    }
                    if ui.button("取消").clicked() {
                        choice = Some("cancel");
                    }
                });
            });
        match choice {
            Some("save") => {
                let saved = match &pending {
                    Pending::CloseDoc(i, _) => self.save_doc(*i),
                    _ => self.save_all(),
                };
                if saved {
                    self.pending = None;
                    self.execute_pending(ctx, pending);
                }
            }
            Some("discard") => {
                match &pending {
                    Pending::CloseDoc(i, _) => {
                        if let Some(d) = self.documents.get_mut(*i) {
                            d.dirty = false;
                        }
                    }
                    _ => {
                        for d in &mut self.documents {
                            d.dirty = false;
                        }
                    }
                }
                self.pending = None;
                self.execute_pending(ctx, pending);
            }
            Some("cancel") => self.pending = None,
            _ => {}
        }
    }

    fn title_bar(&mut self, ui: &mut egui::Ui) {
        let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
        let bar = egui::Panel::top("titlebar")
            .exact_size(32.0)
            .frame(egui::Frame::NONE.fill(pal().panel_alt))
            .show(ui, |ui| {
                let rect = ui.max_rect();
                let btn = egui::vec2(46.0, rect.height());
                let close_rect =
                    egui::Rect::from_min_size(egui::pos2(rect.right() - btn.x, rect.top()), btn);
                let max_rect = close_rect.translate(egui::vec2(-btn.x, 0.0));
                let min_rect = max_rect.translate(egui::vec2(-btn.x, 0.0));

                // VS 2022 风格窗口按钮：无常态底色，悬停显示浅色底（关闭为红底白叉）。
                let caption_button =
                    |ui: &mut egui::Ui, rect: egui::Rect, kind: u8| -> bool {
                        let resp = ui.interact(
                            rect,
                            ui.scope_id().with(("caption", kind)),
                            egui::Sense::click(),
                        );
                        let hovered = resp.hovered();
                        let is_close = kind == 2;
                        if hovered {
                            ui.painter().rect_filled(
                                rect,
                                0.0,
                                if is_close {
                                    Color32::from_rgb(0xE8, 0x11, 0x23)
                                } else {
                                    egui::Color32::from_white_alpha(24)
                                },
                            );
                        }
                        let stroke = egui::Stroke::new(
                            1.0,
                            if hovered && is_close {
                                Color32::WHITE
                            } else {
                                pal().text
                            },
                        );
                        let c = rect.center();
                        let p = ui.painter();
                        match kind {
                            0 => {
                                p.hline((c.x - 5.0)..=(c.x + 5.0), c.y, stroke);
                            }
                            1 => {
                                p.rect_stroke(
                                    egui::Rect::from_center_size(c, egui::vec2(9.0, 9.0)),
                                    0.0,
                                    stroke,
                                    egui::StrokeKind::Inside,
                                );
                            }
                            _ => {
                                p.line_segment(
                                    [
                                        egui::pos2(c.x - 4.5, c.y - 4.5),
                                        egui::pos2(c.x + 4.5, c.y + 4.5),
                                    ],
                                    stroke,
                                );
                                p.line_segment(
                                    [
                                        egui::pos2(c.x + 4.5, c.y - 4.5),
                                        egui::pos2(c.x - 4.5, c.y + 4.5),
                                    ],
                                    stroke,
                                );
                            }
                        }
                        resp.clicked()
                    };
                if caption_button(ui, min_rect, 0) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                if caption_button(ui, max_rect, 1) {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if caption_button(ui, close_rect, 2) {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                }

                let drag_rect = egui::Rect::from_min_max(
                    rect.left_top(),
                    egui::pos2(min_rect.left(), rect.bottom()),
                );
                let drag = ui.interact(
                    drag_rect,
                    ui.scope_id().with("title_drag"),
                    egui::Sense::click_and_drag(),
                );
                if drag.drag_started() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                }
                if drag.double_clicked() {
                    ui.ctx()
                        .send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }

                let mut left = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(egui::Rect::from_min_size(
                            rect.left_top() + egui::vec2(10.0, 0.0),
                            egui::vec2(drag_rect.width(), rect.height()),
                        ))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                left.add(
                    egui::Image::new((self.brand_icon.id(), egui::vec2(18.0, 18.0)))
                        .corner_radius(0),
                );
                left.add_space(8.0);
                left.label(
                    RichText::new(APP_NAME)
                        .color(pal().text)
                        .size(11.5),
                );
            });
        let _ = bar;
    }

    /// 无边框窗口下自绘的窗口边缘缩放热区。
    fn resize_edges(ui: &mut egui::Ui) {
        use egui::viewport::ResizeDirection;
        let area = ui.max_rect();
        let edge = 5.0;
        let corner = 14.0;
        let items: [(egui::Rect, ResizeDirection, &str); 8] = [
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.left() + corner, area.top()),
                    // 顶部缩放带避开右上角窗口按钮，否则按钮上半截被热区吃掉。
                    egui::pos2((area.right() - 168.0).max(area.left() + corner), area.top() + edge),
                ),
                ResizeDirection::North,
                "rz_n",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.left() + corner, area.bottom() - edge),
                    egui::pos2(area.right() - corner, area.bottom()),
                ),
                ResizeDirection::South,
                "rz_s",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.right() - edge, area.top() + corner),
                    egui::pos2(area.right(), area.bottom() - corner),
                ),
                ResizeDirection::East,
                "rz_e",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.left(), area.top() + corner),
                    egui::pos2(area.left() + edge, area.bottom() - corner),
                ),
                ResizeDirection::West,
                "rz_w",
            ),
            (
                egui::Rect::from_min_max(
                    area.left_top(),
                    egui::pos2(area.left() + corner, area.top() + corner),
                ),
                ResizeDirection::NorthWest,
                "rz_nw",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.right() - corner, area.top()),
                    egui::pos2(area.right(), area.top() + corner),
                ),
                ResizeDirection::NorthEast,
                "rz_ne",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.left(), area.bottom() - corner),
                    egui::pos2(area.left() + corner, area.bottom()),
                ),
                ResizeDirection::SouthWest,
                "rz_sw",
            ),
            (
                egui::Rect::from_min_max(
                    egui::pos2(area.right() - corner, area.bottom() - corner),
                    egui::pos2(area.right(), area.bottom()),
                ),
                ResizeDirection::SouthEast,
                "rz_se",
            ),
        ];
        for (rect, dir, id) in items {
            let resp = ui.interact(rect, ui.scope_id().with(id), egui::Sense::drag());
            if resp.drag_started() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::BeginResize(dir));
            }
        }
    }

    /// 已在跑的实例用：每 400ms 看一次"别人想让我打开的文件"（C14）。
    fn poll_single_instance(&mut self) {
        if self.request_poll.elapsed() < Duration::from_millis(400) {
            return;
        }
        self.request_poll = Instant::now();
        if let Some(path) = single_instance::take_request() {
            self.open_document(path);
            self.status = "已从另一个窗口转入打开请求".into();
        }
    }

    /// 粘贴内容如果是"一个真实存在的文件路径"，就记下来给提示条用（E20）。    /// 判定故意从严：含换行、超长、不是文件，一律不提示——把一段代码认成路径比不提示更烦。
    fn detect_pasted_path(&mut self, ctx: &egui::Context) {
        if self.clip_path.is_some() {
            return;
        }
        let pasted = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Paste(t) => Some(t.clone()),
                _ => None,
            })
        });
        let Some(text) = pasted else { return };
        let t = text.trim().trim_matches('"').trim();
        if t.is_empty() || t.len() > 260 || t.contains('\n') || t.contains('\r') {
            return;
        }
        // Windows 路径带盘符或反斜杠；纯单词不当路径（`Handle` 这种粘贴很常见）。
        if !(t.contains('\\') || t.contains(":/") || t.starts_with('/')) {
            return;
        }
        let p = PathBuf::from(t);
        if p.is_file() {
            self.clip_path = Some(p);
        }
    }

    /// 提示条本体：一行字 + 「打开」「忽略」，出现在菜单正下方。
    fn clip_path_hint(&mut self, ui: &mut egui::Ui) {
        let Some(path) = self.clip_path.clone() else {
            return;
        };
        egui::Panel::top("clip-path-hint")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal().panel)
                    .inner_margin(egui::Margin::symmetric(10, 2)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("剪贴板里是一个文件路径：")
                            .size(9.5)
                            .color(pal().muted),
                    );
                    ui.label(
                        RichText::new(path.display().to_string())
                            .size(9.5)
                            .color(pal().accent),
                    )
                    .on_hover_text(path.display().to_string());
                    if ui.small_button("打开").clicked() {
                        self.open_document(path.clone());
                        self.clip_path = None;
                    }
                    if ui.small_button("忽略").clicked() {
                        self.clip_path = None;
                    }
                });
            });
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        // 剪贴板提示条挂在菜单下面：不挡编辑区，看得见就点得到。
        self.clip_path_hint(ui);
        egui::Panel::top("menu")
            .exact_size(22.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal().panel_alt)
                    .inner_margin(egui::Margin::symmetric(8, 0)),
            )
            .show(ui, |ui| {
                egui::MenuBar::new().ui(ui, |ui| {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Image::new((self.brand_icon.id(), egui::vec2(16.0, 16.0)))
                            .corner_radius(0),
                    )
                    .on_hover_text("Antumbra Studio");
                    ui.add_space(10.0);
                    ui.menu_button("文件", |ui| {
                        if menu_row(ui, "新建文件", "Ctrl+N") {
                            self.new_file();
                        }
                        // 项目管理按语言分层：第一层选语言，第二层才是新建/打开。
                        ui.menu_button("新建项目", |ui| {
                            for lang in [Lang::Penumbra, Lang::Krait] {
                                if menu_row(ui, lang.label(), "") {
                                    self.open_new_project_dialog(lang.template());
                                }
                            }
                        });
                        ui.menu_button("打开项目", |ui| {
                            for lang in [Lang::Penumbra, Lang::Krait] {
                                if menu_row(ui, lang.label(), "") {
                                    self.open_project_dialog_for(lang);
                                }
                            }
                        });
                        if menu_row(ui, "打开文件", "Ctrl+O") {
                            self.open_file_dialog();
                        }
                        if menu_row(ui, "打开文件夹", "") {
                            self.open_folder_dialog();
                        }
                        ui.separator();
                        if menu_row(ui, "保存", "Ctrl+S") {
                            self.save_active();
                        }
                        if menu_row(ui, "另存为", "Ctrl+Shift+S") {
                            self.save_as_doc(self.active);
                        }
                        if menu_row(ui, "全部保存", "") {
                            self.save_all();
                        }
                        if menu_row(ui, "重新载入", "") {
                            self.reload_active_doc();
                        }
                        ui.separator();
                        if menu_row(ui, "关闭文档", "Ctrl+W") {
                            self.request_close_doc(self.active);
                        }
                        if menu_row(ui, "关闭工程", "") {
                            self.exec(ui.ctx(), ide_commands::Command::CloseProject);
                        }
                        if menu_row(ui, "退出", "") {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    });
                    // 「项目」菜单第一层就是语言：选完语言才出现那门语言的操作，
                    // 两个工程体系在界面上各自成条，不混在一起。
                    ui.menu_button("项目", |ui| {
                        for lang in [Lang::Penumbra, Lang::Krait] {
                            ui.menu_button(lang.label(), |ui| {
                                if menu_row(ui, "新建...", "") {
                                    self.open_new_project_dialog(lang.template());
                                }
                                if menu_row(ui, "打开...", "Ctrl+Shift+O") {
                                    self.open_project_dialog_for(lang);
                                }
                                ui.separator();
                                if menu_row(ui, "关闭工程", "") {
                                    self.exec(ui.ctx(), ide_commands::Command::CloseProject);
                                }
                            });
                        }
                    });
                    ui.menu_button("编辑", |ui| {
                        if menu_row(ui, "撤销", "Ctrl+Z") {
                            self.edit_active(ui.ctx(), EditAction::Undo);
                        }
                        if menu_row(ui, "重做", "Ctrl+Y") {
                            self.edit_active(ui.ctx(), EditAction::Redo);
                        }
                        ui.separator();
                        if menu_row(ui, "剪切", "Ctrl+X") {
                            self.edit_active(ui.ctx(), EditAction::Cut);
                        }
                        if menu_row(ui, "复制", "Ctrl+C") {
                            self.edit_active(ui.ctx(), EditAction::Copy);
                        }
                        if menu_row(ui, "粘贴", "Ctrl+V") {
                            self.edit_active(ui.ctx(), EditAction::Paste);
                        }
                        if menu_row(ui, "全选", "Ctrl+A") {
                            self.edit_active(ui.ctx(), EditAction::SelectAll);
                        }
                        ui.separator();
                        if menu_row(ui, "重命名符号", "F2") {
                            self.open_rename();
                        }
                        if menu_row(ui, "转到定义", "F12") {
                            self.goto_definition();
                        }
                        if menu_row(ui, "查找引用", "Shift+F12") {
                            self.find_references();
                        }
                        if menu_row(ui, "格式化文档", "Ctrl+Shift+I") {
                            self.format_document();
                        }
                        ui.separator();
                        if menu_row(ui, "查找", "Ctrl+F") {
                            self.find_open = true;
                            self.focus_find = true;
                        }
                        if menu_row(ui, "查找下一个", "F3") {
                            self.find_next();
                        }
                        if menu_row(ui, "查找上一个", "Shift+F3") {
                            self.find_prev();
                        }
                        if menu_row(ui, "替换", "Ctrl+H") {
                            self.find_open = true;
                            self.replace_open = true;
                            self.focus_replace = true;
                        }
                        ui.separator();
                        if menu_row(ui, "转到行", "Ctrl+G") {
                            self.show_goto = true;
                            self.focus_goto = true;
                        }
                        if menu_row(ui, "快速打开", "Ctrl+P") {
                            self.show_quick_open = true;
                            self.focus_quick = true;
                        }
                        if menu_row(ui, "项目内搜索", "Ctrl+Shift+F") {
                            self.show_global_search = true;
                            self.focus_global = true;
                        }
                    });
                    ui.menu_button("视图", |ui| {
                        if ui.button("放大字体").clicked() {
                            self.adjust_font(1.0);
                        }
                        if ui.button("缩小字体").clicked() {
                            self.adjust_font(-1.0);
                        }
                        if ui.button("重置缩放").clicked() {
                            self.reset_font();
                        }
                        ui.separator();
                        if ui
                            .checkbox(&mut self.show_examples, "显示全部示例文件")
                            .changed()
                        {
                            self.refresh_files();
                            self.save_prefs();
                        }
                        if ui
                            .checkbox(&mut self.show_output, "构建控制台")
                            .changed()
                        {
                            self.save_prefs();
                        }
                        if ui
                            .checkbox(&mut self.show_inspector, "右侧检查器")
                            .changed()
                        {
                            self.save_prefs();
                        }
                    });
                    // 菜单结构向 Visual Studio 看齐：文件 / 编辑 / 视图 / 项目 / 生成 / 调试 / 工具 / 帮助。
                    ui.menu_button("生成", |ui| {
                        let krait_ws = self.workspace.krait().is_some();
                        if krait_ws {
                            // Krait 没有 Debug/Release 之说，配置选择在这里只会误导。
                            ui.label(
                                RichText::new("Krait 由 kc 直接构建，无 Debug/Release 配置")
                                    .color(pal().muted)
                                    .size(11.0),
                            );
                        } else {
                            ui.label(RichText::new("构建配置").color(pal().muted).size(11.0));
                            let names = self
                                .workspace
                                .penumbra()
                                .map(|p| p.config_names())
                                .unwrap_or_else(|| vec!["Debug".into(), "Release".into()]);
                            for name in names {
                                if ui.selectable_label(self.config == name, &name).clicked() {
                                    self.config = name;
                                }
                            }
                        }
                        ui.separator();
                        if menu_row(ui, "检查", "Ctrl+K") {
                            self.start_job(JobKind::Check);
                        }
                        if menu_row(ui, "构建", "Ctrl+B") {
                            self.start_job(JobKind::Build);
                        }
                        if menu_row(ui, "运行", "F5") {
                            self.start_job(JobKind::Run);
                        }
                        if menu_row(ui, "开始调试（VM 行级）", "F9 断点 / F10 单步") {
                            self.start_code_debug();
                        }
                        if ui.button("查看反汇编").clicked() {
                            self.start_job(JobKind::Disassemble);
                        }
                        // 编译器 CLI 有的子命令，这里都能点到；不要求用户开终端。
                        ui.menu_button("命令行工具", |ui| {
                            let krait_ctx = self.workspace.krait().is_some()
                                || self
                                    .active_path()
                                    .is_some_and(|p| ide_krait::is_krait_path(&p));
                            if krait_ctx {
                                if menu_row(ui, "打印 token 流", "") {
                                    self.krait_tool("tokens", "打印 token");
                                }
                                if menu_row(ui, "重建索引", "") {
                                    self.krait_tool("index", "建立索引");
                                }
                                if menu_row(ui, "运行测试", "") {
                                    self.krait_tool("test", "运行测试");
                                }
                                if menu_row(ui, "运行参数（断点/单步/并发）...", "") {
                                    self.krait_run = Some(KraitRunDialog {
                                        line: String::new(),
                                        step: String::new(),
                                        threads: "1".into(),
                                    });
                                }
                                if menu_row(ui, "检查排版（不改文件）", "") {
                                    self.krait_fmt_check();
                                }
                                if menu_row(ui, "导出文档...", "") {
                                    self.krait_doc();
                                }
                                if menu_row(ui, "生成依赖锁", "") {
                                    self.krait_pkg(false);
                                }
                                if menu_row(ui, "校验依赖", "") {
                                    self.krait_pkg(true);
                                }
                                if menu_row(ui, "列出内建函数", "") {
                                    self.run_tool(true, vec!["bcl".into()], "列出内建函数");
                                }
                                ui.separator();
                                if menu_row(ui, "cbyte 打包...", "") {
                                    self.krait_cbyte(true);
                                }
                                if menu_row(ui, "cbyte 校验...", "") {
                                    self.krait_cbyte(false);
                                }
                                if menu_row(ui, "导出 C ABI 动态库...", "") {
                                    self.krait_cabi();
                                }
                            } else {
                                if menu_row(ui, "类型表", "") {
                                    self.penumbra_types();
                                }
                                if menu_row(ui, "链接（模块关系）", "") {
                                    self.penumbra_link();
                                }
                                if menu_row(ui, "运行已构建映像", "") {
                                    self.penumbra_run_image();
                                }
                                if menu_row(ui, "打包映像为 EXE...", "") {
                                    self.penumbra_pack();
                                }
                                if menu_row(ui, "生成 C/C++ 调用包...", "") {
                                    self.penumbra_abi();
                                }
                                if menu_row(ui, "导出 C ABI 动态库...", "") {
                                    self.penumbra_cabi();
                                }
                                if menu_row(ui, "读取类库信息...", "") {
                                    self.penumbra_lib_info();
                                }
                                ui.separator();
                                if menu_row(ui, "定位 MSVC（真实探针）", "") {
                                    self.run_tool(
                                        false,
                                        vec!["toolchain".into(), "--probe".into()],
                                        "探测工具链",
                                    );
                                }
                                if menu_row(ui, "诊断码说明", "") {
                                    self.run_tool(
                                        false,
                                        vec!["explain".into()],
                                        "查询诊断码",
                                    );
                                }
                            }
                        });
                        ui.separator();
                        if ui
                            .checkbox(&mut self.auto_check, "自动分析（保存后检查）")
                            .changed()
                        {
                            self.save_prefs();
                        }
                        if ui
                            .checkbox(&mut self.autosave, "自动保存（停手 1.2 秒写盘）")
                            .changed()
                        {
                            self.save_prefs();
                        }
                        ui.separator();
                        if ui.button("项目属性...").clicked() {
                            self.open_settings();
                        }
                        // 内部工具并到"工具"里：一级菜单只留 VS 那八项。
                        if self.debug.is_some() {
                            ui.separator();
                            if ui.button("TestMode 内部台").clicked() {
                                self.show_test_deck = true;
                            }
                            if ui.button("内部调试工具（Ctrl+Shift+D）").clicked() {
                                self.open_debug_tools();
                            }
                            if ui.button("打开审计日志").clicked() {
                                self.open_audit_log();
                            }
                        }
                    });
                    // 调试：单独一项，和 Visual Studio 的"调试"菜单对齐。
                    ui.menu_button("调试", |ui| {
                        if menu_row(ui, "启动调试（F9 断点 / F10 单步）", "F9") {
                            self.start_code_debug();
                        }
                        if menu_row(ui, "继续", "F5") {
                            self.debug_send("continue");
                        }
                        if menu_row(ui, "停止", "Shift+F5") {
                            self.debug_send("quit");
                        }
                        ui.separator();
                        if menu_row(ui, "单步（进入/跳过/跳出）", "F10/F11") {
                            self.status = "调试条上可用：进入 step / 跳过 next / 跳出 out".into();
                        }
                    });
                    ui.menu_button("工具", |ui| {
                        let krait_ws = self.workspace.krait().is_some();
                        if ui
                            .button(if krait_ws {
                                "Krait 工程属性..."
                            } else {
                                "添加/编辑项目属性..."
                            })
                            .clicked()
                        {
                            self.open_settings();
                        }
                        ui.separator();
                        // 窗体设计器依赖 Krait 没有的 GUI 库，置灰并写清原因；
                        // 引用（krait.toml 的 [dependencies]）和 Facula 两边都有，照常可用。
                        if krait_ws {
                            // 唯一真正缺的是 GUI 库，所以只有窗体设计器那四项不适用；
                            // 引用（deps）和 Facula 都是 Krait 工程本来就有的东西。
                            const WHY: &str = "Krait 没有自带 GUI 库，窗体设计器与界面代码生成不适用";
                            menu_row_off(ui, "新建界面（.viproj）", "", WHY);
                            menu_row_off(ui, "保存界面（.viproj）", "", WHY);
                            menu_row_off(ui, "生成界面代码", "", WHY);
                            menu_row_off(ui, "预览界面（构建并运行）", "", WHY);
                            ui.separator();
                            if ui.button("引用管理...").clicked() {
                                self.open_settings();
                                if self.krait_props.is_some() {
                                    self.krait_page = 2;
                                }
                            }
                            if ui
                                .button("添加 DLL 库（向导）...")
                                .on_hover_text("读 DLL 导出表，生成 deps/<别名>.pnb 并登记到工程")
                                .clicked()
                            {
                                self.dll_wizard = Some(DllWizard::default());
                            }
                            if ui.button("项目管理（Facula）").clicked() {
                                self.launch_facula();
                            }
                        } else {
                            if ui.button("新建界面（.viproj）").clicked() {
                                self.new_form();
                            }
                            if ui.button("保存界面（.viproj）").clicked() {
                                if self.documents.get(self.active).is_some_and(Document::is_designer) {
                                    self.save_active();
                                } else {
                                    self.status = "当前活动文档不是 .viproj 界面".into();
                                }
                            }
                            if ui.button("生成界面代码").clicked() {
                                if self.documents.get(self.active).is_some_and(Document::is_designer) {
                                    let active = self.active;
                                    self.generate_designer_code(active, true);
                                } else {
                                    self.status = "当前活动文档不是 .viproj 界面".into();
                                }
                            }
                            if ui.button("预览界面（构建并运行）").clicked() {
                                if self.documents.get(self.active).is_some_and(Document::is_designer) {
                                    let active = self.active;
                                    self.generate_designer_code(active, false);
                                }
                                self.start_job(JobKind::Run);
                            }
                            ui.separator();
                            if ui.button("引用管理...").clicked() {
                                self.open_settings();
                                // 引用管理直接落到“引用”页，省得自己再点一遍。
                                if self.settings_draft.is_some() {
                                    self.settings_page = 3;
                                }
                            }
                            if ui
                                .button("添加 DLL 库（向导）...")
                                .on_hover_text("读 DLL 导出表，生成 deps/<别名>.pnb 并登记到工程")
                                .clicked()
                            {
                                self.dll_wizard = Some(DllWizard::default());
                            }
                            ui.separator();
                            if ui.button("项目管理（Facula）").clicked() {
                                self.launch_facula();
                            }
                        }
                        ui.separator();
                        if ui.button("重新加载项目文件").clicked() {
                            if let Some(path) = self.project_path() {
                                self.request_project(path);
                            }
                        }
                        if ui.button("刷新项目树").clicked() {
                            self.refresh_files();
                        }
                    });
                    ui.menu_button("帮助", |ui| {
                        if ui.button("Dfrisc 规范与标识").clicked() {
                            self.show_dfrisc_guide = true;
                        }
                        if ui.button("快捷键").clicked() {
                            self.show_shortcuts = true;
                        }
                        if ui.button(format!("关于 {APP_NAME}")).clicked() {
                            self.show_about = true;
                        }
                        if ui.button("崩溃报告").clicked() {
                            self.crash_list = ide_crash::list_reports();
                            self.crash_preview = None;
                            self.show_crash_reports = true;
                        }
                    });
                    ui.menu_button("主题", |ui| {
                        let ctx = ui.ctx().clone();
                        let dark_label = if self.theme == ThemeMode::Dark {
                            "* 深色 · 深海"
                        } else {
                            "   深色 · 深海"
                        };
                        let light_label = if self.theme == ThemeMode::Light {
                            "* 浅色 · 银砂"
                        } else {
                            "   浅色 · 银砂"
                        };
                        let contrast_label = if self.theme == ThemeMode::Contrast {
                            "* 高对比度 · 墨白"
                        } else {
                            "   高对比度 · 墨白"
                        };
                        if menu_row(ui, dark_label, "") {
                            self.set_theme(&ctx, ThemeMode::Dark);
                        }
                        if menu_row(ui, light_label, "") {
                            self.set_theme(&ctx, ThemeMode::Light);
                        }
                        if menu_row(ui, contrast_label, "") {
                            self.set_theme(&ctx, ThemeMode::Contrast);
                        }
                    });
                    if let Some(auth) = &self.debug {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let show_user = ui.ctx().content_rect().width() >= 100.0 * 7.5;
                            let text = if show_user {
                                format!("内部调试  {}", auth.user)
                            } else {
                                "内部调试".to_string()
                            };
                            internal_badge(ui, &text);
                        });
                    }
                });
            });
    }

    fn toolbar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("toolbar")
            .exact_size(34.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal().panel)
                    .inner_margin(egui::Margin::symmetric(8, 3)),
            )
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    egui::Frame::NONE
                        .fill(pal().panel)
                        .corner_radius(egui::CornerRadius::same(0))
                        .inner_margin(egui::Margin::symmetric(0, 0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let flat = |t: &str| {
                                    egui::Button::new(
                                        RichText::new(t).size(11.5).color(pal().text),
                                    )
                                    .fill(pal().panel_alt)
                                    .stroke(egui::Stroke::NONE)
                                    .corner_radius(egui::CornerRadius::same(0))
                                    .min_size(egui::vec2(46.0, 22.0))
                                };
                                if ui.add(flat("新建")).on_hover_text("Ctrl+N").clicked() {
                                    self.new_file();
                                }
                                if ui.add(flat("打开")).on_hover_text("Ctrl+O").clicked() {
                                    self.open_file_dialog();
                                }
                                if ui.add(flat("保存")).on_hover_text("Ctrl+S").clicked() {
                                    self.save_active();
                                }
                            });
                        });
                    ui.add_space(8.0);
                    // Krait 没有 Debug/Release 之说：配置下拉在这里是误导，换成工程本身的信息。
                    let krait_ws = self.workspace.krait().cloned();
                    if let Some(krait) = &krait_ws {
                        ui.label(RichText::new("Krait 工程").color(pal().muted).size(9.5));
                        ui.label(RichText::new(&krait.name).color(pal().amber))
                            .on_hover_text(format!("产物目录：{}", krait.out_dir.display()));
                        ui.add_space(4.0);
                    } else {
                        let names = self
                            .workspace
                            .penumbra()
                            .map(|p| p.config_names())
                            .unwrap_or_else(|| vec!["Debug".into(), "Release".into()]);
                        ui.label(RichText::new("配置").color(pal().muted).size(9.5));
                        egui::ComboBox::from_id_salt("config_combo")
                            .selected_text(RichText::new(&self.config).color(pal().amber))
                            .width(82.0)
                            .show_ui(ui, |ui| {
                                for name in names {
                                    ui.selectable_value(&mut self.config, name.clone(), name);
                                }
                            });
                        ui.add_space(4.0);
                    }
                    if krait_ws.is_some() {
                        // 后端是 Penumbra 的概念；Krait 只有 kc 一条路，不摆一个假选项。
                    } else {
                        // 普通工作台只读：后端选择只属于 TestMode 内部台。
                        ui.label(
                            RichText::new(self.backend.label())
                                .color(pal().muted)
                                .size(9.5),
                        )
                        .on_hover_text("编译后端在普通工作台固定为 VM；原生 x64 只在 TestMode 内部台切换");
                    }
                    ui.add_space(8.0);
                    if ui.button("检查").on_hover_text("Ctrl+K").clicked() {
                        self.start_job(JobKind::Check);
                    }
                    if ui
                        .add(
                            egui::Button::new(RichText::new("构建").color(pal().text))
                                .fill(pal().panel_alt)
                                .corner_radius(egui::CornerRadius::same(5)),
                        )
                        .on_hover_text(if krait_ws.is_some() {
                            "Ctrl+B\n产物：<产物目录>/<工程名>.umbx".to_string()
                        } else {
                            format!(
                                "Ctrl+B\n产物：{}",
                                self.backend.profile().artifact_hint
                            )
                        })
                        .clicked()
                    {
                        self.start_job(JobKind::Build);
                    }
                    if self.backend == Backend::Vm || krait_ws.is_some() {
                        if play_button(ui, "运行").clicked() {
                            self.start_job(JobKind::Run);
                        }
                        if self.busy
                            && ui
                                .button("停止")
                                .on_hover_text("杀掉正在跑的子进程（Shift+F5 亦可）")
                                .clicked()
                        {
                            self.stop_job();
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("调试").color(DFRISC_ORANGE))
                                    .fill(pal().panel_alt)
                                    .corner_radius(egui::CornerRadius::same(5)),
                            )
                            .on_hover_text("启动 VM 行级调试（F9 断点 / F10 单步）")
                            .clicked()
                        {
                            self.start_code_debug();
                        }
                    } else {
                        ui.add_enabled(false, egui::Button::new("运行"))
                            .on_disabled_hover_text(
                                "原生后端只产出 .asm/.h，请用 C++ 工具链链接后运行",
                            );
                    }
                    if ui
                        .button("反汇编")
                        .on_hover_text("查看反汇编")
                        .clicked()
                    {
                        self.start_job(JobKind::Disassemble);
                    }
                    if self.backend.emits_header()
                        && ui
                            .button("ABI 头")
                            .on_hover_text("打开上次生成的 C++ 头文件")
                            .clicked()
                    {
                        self.open_native_header();
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        // 指示灯跟着当前文件走：.krt/.kproj 看 kc，其余看 pnb。
                        let krait_doc = self
                            .active_doc()
                            .map(|d| ide_krait::is_krait_ext(d.ext()))
                            .unwrap_or(false);
                        let (tool, path) = if krait_doc {
                            ("kc", &self.krait)
                        } else {
                            ("pnb", &self.compiler)
                        };
                        let ok = path.is_file();
                        let color = if ok { pal().green } else { pal().red };
                        let label = if ok {
                            format!("● {tool}")
                        } else {
                            format!("● 缺少 {tool}")
                        };
                        ui.label(RichText::new(label).color(color).strong().size(10.5))
                            .on_hover_text(if ok {
                                path.display().to_string()
                            } else {
                                format!("缺少编译器：{}", path.display())
                            });
                    });
                });
            });
    }

    fn solution_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::left("solution")
            .resizable(true)
            .default_size(250.0)
            .min_size(190.0)
            .max_size(270.0)
            .frame(
                egui::Frame::NONE
                    .fill(pal().panel)
                    .inner_margin(egui::Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| {
                let panel_width = ui.available_width();
                egui::Frame::NONE
                    .fill(pal().panel_alt)
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_width((panel_width - 20.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (bar, _) = ui.allocate_exact_size(
                                egui::vec2(3.0, 15.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                bar,
                                egui::CornerRadius::same(2),
                                pal().accent,
                            );
                            ui.label(RichText::new("解决方案资源管理器").strong().size(11.5));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("刷新").clicked() {
                                    self.refresh_files();
                                }
                            });
                        });
                    });
                ui.add_space(8.0);
                egui::Frame::NONE
                    .fill(pal().panel_alt)
                    .corner_radius(egui::CornerRadius::same(0))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.set_width((panel_width - 20.0).max(0.0));
                        ui.label(
                            RichText::new(self.project_name())
                                .color(pal().text)
                                .strong()
                                .size(12.5),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(self.root.display().to_string())
                                .color(pal().muted)
                                .size(9.0),
                        );
                        if let Some(path) = self.project_path() {
                            let name = path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .to_string();
                            ui.add_space(4.0);
                            if ui
                                .selectable_label(
                                    false,
                                    RichText::new(name)
                                        .color(pal().accent)
                                        .size(10.0),
                                )
                                .on_hover_text("打开项目文件")
                                .clicked()
                            {
                                self.open_document(path);
                            }
                        }
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    let filter_resp = ui.add(
                        TextEdit::singleline(&mut self.filter)
                            .hint_text("筛选文件…")
                            .desired_width(f32::INFINITY),
                    );
                    let _ = text_edit_context_menu(ui.ctx(), &filter_resp, &mut self.filter);
                    ui.add_space(6.0);
                });
                ui.add_space(2.0);
                let files = self.files.clone();
                let root = self.root.clone();
                let active = self.active_path();
                let query = self.filter.to_lowercase();
                let mut clicked: Option<PathBuf> = None;
                ScrollArea::vertical()
                    .id_salt("solution_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(6.0);
                        if query.is_empty() {
                            // 引用节点：与 VS 的“引用”分组同位置，列出项目实际链接的类库。
                            if let Some(p) = self.workspace.penumbra() {
                                if !p.references.is_empty() {
                                    ui.label(
                                        RichText::new(format!("引用（{}）", p.references.len()))
                                            .color(pal().muted)
                                            .size(11.0),
                                    );
                                    for r in p.references.clone() {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("▸ 类库").color(pal().green).size(10.5),
                                            );
                                            ui.label(
                                                RichText::new(r.clone())
                                                    .color(pal().text)
                                                    .size(11.0),
                                            )
                                            .on_hover_text("构建时加载该 .pnbdll 的元数据并复制到输出目录");
                                        });
                                    }
                                    ui.separator();
                                }
                            }
                            // Krait 工程把依赖也摆在树顶，和 Penumbra 的“引用”同位置；
                            // 解析与构建仍由 kc 做，这里只负责看得见。
                            if let Some(p) = self.workspace.krait() {
                                if !p.deps.is_empty() {
                                    ui.label(
                                        RichText::new(format!("依赖（{}）", p.deps.len()))
                                            .color(pal().muted)
                                            .size(11.0),
                                    );
                                    for dep in p.deps.clone() {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new("▸ 包").color(pal().green).size(10.5),
                                            );
                                            ui.label(
                                                RichText::new(dep.clone())
                                                    .color(pal().text)
                                                    .size(11.0),
                                            )
                                            .on_hover_text("由 kc 在构建时解析并链接");
                                        });
                                    }
                                    ui.separator();
                                }
                            }
                            let nodes = build_tree(&files, &root);
                            render_nodes(ui, &nodes, &root, active.as_deref(), &mut clicked);
                        } else {
                            let mut shown = 0;
                            for path in files {
                                let rel = rel_path(&root, &path);
                                if !rel.to_lowercase().contains(&query) {
                                    continue;
                                }
                                shown += 1;
                                let selected = active.as_ref().map(|p| p == &path).unwrap_or(false);
                                if file_row(ui, &path, &rel, selected, &rel) {
                                    clicked = Some(path);
                                }
                            }
                            if shown == 0 {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("没有匹配的文件")
                                        .color(pal().muted)
                                        .size(11.0),
                                );
                            }
                        }
                        ui.add_space(8.0);
                    });
                // 拖文件进项目树：松手就打开它。落在工程根内的顺手刷新一次树，
                // 让刚丢进来的文件立刻出现在列表里。
                let hovering = ui.rect_contains_pointer(ui.max_rect());
                let dragging = ui.input(|i| !i.raw.hovered_files.is_empty());
                if dragging && hovering {
                    ui.painter().rect_stroke(
                        ui.max_rect().shrink(2.0),
                        egui::CornerRadius::same(4),
                        egui::Stroke::new(1.5, pal().accent),
                        egui::StrokeKind::Inside,
                    );
                }
                let dropped: Vec<PathBuf> = ui.input(|i| {
                    i.raw
                        .dropped_files
                        .iter()
                        .filter_map(|f| {
                            let p = f.path();
                            if p.as_os_str().is_empty() {
                                None
                            } else {
                                Some(p.to_path_buf())
                            }
                        })
                        .collect()
                });
                if hovering && !dropped.is_empty() {
                    let mut touched_project = false;
                    for path in dropped {
                        if !path.is_file() {
                            continue;
                        }
                        // 只有 .pnb 进 modules：别的类型塞进去会让构建失败，只打开。
                        let is_pnb = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .map(|e| e.eq_ignore_ascii_case("pnb"))
                            .unwrap_or(false);
                        // adopt 要 &mut 工程，open_document 要 &mut self：
                        // 先算出"落到哪、要不要复制、提示什么"，再统一打开，避免借用冲突。
                        let mut target = path.clone();
                        let mut note: Option<String> = None;
                        if is_pnb {
                            if let Workspace::Penumbra(cfg) = &mut self.workspace {
                                match adopt_file_into_project(cfg, &path) {
                                    Ok(p) => {
                                        touched_project = true;
                                        let name = p
                                            .strip_prefix(&cfg.root)
                                            .unwrap_or(&p)
                                            .to_string_lossy()
                                            .replace('\\', "/");
                                        note = Some(format!("已加入工程：{name}"));
                                        target = p;
                                    }
                                    Err(e) => {
                                        note = Some(format!("加入工程失败：{e}（已直接打开）"));
                                    }
                                }
                            }
                        }
                        if target == path {
                            touched_project |= path.starts_with(&self.root);
                        }
                        self.open_document(target);
                        if let Some(n) = note {
                            self.status = n;
                        }
                    }
                    if touched_project {
                        self.refresh_files();
                    }
                }
                if let Some(path) = clicked {
                    self.open_document(path);
                }
            });
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        if self.documents.is_empty() {
            return;
        }
        egui::Frame::NONE
            .fill(pal().panel_alt)
            .inner_margin(egui::Margin::symmetric(0, 4))
            .show(ui, |ui| {
                ScrollArea::horizontal()
                    .id_salt("tabs")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for i in 0..self.documents.len() {
                                let title = self.documents[i].title();
                                let dirty = self.documents[i].dirty;
                                let selected = i == self.active;
                                let label = if dirty {
                                    format!("{title}  •")
                                } else {
                                    title
                                };
                                let color = if selected { pal().text } else { pal().muted };
                                egui::Frame::NONE
                                    .fill(if selected {
                                        pal().editor_bg
                                    } else {
                                        pal().panel_alt
                                    })
                                    .stroke(egui::Stroke::new(1.0, pal().border))
                                    .corner_radius(egui::CornerRadius::same(0))
                                    .inner_margin(egui::Margin::symmetric(10, 5))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            let text = ui.add(
                                                egui::Button::new(
                                                    RichText::new(label).color(color).size(11.5),
                                                )
                                                .frame(false),
                                            );
                                            if text
                                                .on_hover_text(
                                                    self.documents[i]
                                                        .path
                                                        .as_ref()
                                                        .map(|p| rel_path(&self.root, p))
                                                        .unwrap_or_else(|| "未命名".into()),
                                                )
                                                .clicked()
                                            {
                                                self.active = i;
                                            }
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        RichText::new("×")
                                                            .color(pal().muted)
                                                            .size(10.0),
                                                    )
                                                    .frame(false),
                                                )
                                                .on_hover_text("关闭")
                                                .clicked()
                                            {
                                                self.request_close_doc(i);
                                            }
                                        });
                                    });
                                ui.add_space(3.0);
                            }
                            // 标签右侧的空白：和 VS Code 一样双击开新文件。
                            // 做成一个吃掉剩余宽度的按钮，避免"点到 Frame 上没反应"的失落感。
                            let rest = ui.available_width().max(0.0);
                            let blank = ui.allocate_response(
                                egui::vec2(rest, 22.0),
                                egui::Sense::click(),
                            );
                            if blank.double_clicked() {
                                self.new_file();
                            }
                            blank.on_hover_text("双击新建文件");
                        });
                    });
            });
    }

    fn designer_page(&mut self, ui: &mut egui::Ui, active: usize) {
        if self.documents[active].designer.is_none() {
            let code = self.documents[active].code.clone();
            self.documents[active].designer = Some(DesignerForm::parse_viproj(&code).0);
        }
        let Some(mut form) = self.documents[active].designer.take() else {
            return;
        };
        // 撤销/重做栈挂在 egui 的临时数据上，键只用窗体标题：
        // 切走再切回同一窗体仍然保留历史，关掉窗体才丢。
        let history_id = egui::Id::unique(("designer_history", form.title.clone()));
        let mut history = ui
            .data(|d| d.get_temp::<DesignerHistory>(history_id))
            .unwrap_or_default();
        let before = form.clone();
        let action = designer_ui(ui, &mut form);
        let mut changed = action.changed;
        if changed {
            history.record(before);
        }
        if action.undo {
            if let Some(prev) = history.undo_step(&form) {
                form = prev;
                changed = true;
            }
        }
        if action.redo {
            if let Some(next) = history.redo_step(&form) {
                form = next;
                changed = true;
            }
        }
        if changed {
            let text = form.to_viproj();
            let doc = &mut self.documents[active];
            if doc.code != text {
                doc.code = text;
                doc.dirty = true;
                self.last_edit = Instant::now();
            }
        }
        let generate = action.generate;
        let save = action.save;
        self.documents[active].designer = Some(form);
        ui.data_mut(|d| d.insert_temp(history_id, history));
        if save {
            self.save_active();
        }
        if generate {
            self.generate_designer_code(active, true);
        }
    }

    fn generate_designer_code(&mut self, active: usize, open: bool) {
        let Some(path) = self.documents[active].path.clone() else {
            self.status = "当前窗体尚未保存，无法生成代码".into();
            return;
        };
        let Some(form) = self.documents[active].designer.as_ref() else {
            return;
        };
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Form")
            .to_string();
        let source = {
            // 先读回上一次生成的源文件，把它里面手写的事件函数体保留下来。
            let out = path.with_file_name(format!("{stem}.generated.pnb"));
            let previous = fs::read_to_string(&out).ok();
            form.generate_source_preserving(&stem, previous.as_deref())
        };
        let out = path.with_file_name(format!("{stem}.generated.pnb"));
        if let Err(diags) = validate_source(&rel_path(&self.root, &out), &source) {
            self.diagnostics = diags
                .iter()
                .map(|d| Diagnostic {
                    file: d.file.clone(),
                    line: d.line as usize,
                    error: matches!(d.level, crate::diag::Level::Error),
                    message: d.msg.clone(),
                })
                .collect();
            self.bottom_tab = BottomTab::Errors;
            self.status = format!(
                "生成器产出的代码未通过编译器 parser：{} 条诊断",
                self.diagnostics.len()
            );
            return;
        }
        if let Err(e) = write_source(&out, &source) {
            self.status = format!("生成代码失败：{e}");
            return;
        }
        if self.compiler.is_file() {
            // 以前在这里同步 `output()`：点一下“生成”界面就冻住等编译器。
            // 改成和别的检查一样投进任务队列，输出和诊断照旧进面板。
            self.launch_job(
                self.compiler.clone(),
                vec!["check".into(), out.display().to_string()],
                JobKind::Check,
                false,
                false,
                "正在检查生成的代码...".into(),
            );
        } else {
            self.status = format!("已生成 {}", rel_path(&self.root, &out));
        }
        self.refresh_files();
        if let Some(i) = self
            .documents
            .iter()
            .position(|d| d.path.as_ref() == Some(&out))
        {
            self.documents[i].code = source;
            self.documents[i].dirty = false;
            // 刚由设计器写盘，指纹要对上，否则下一次保存会误报“外部改过”。
            self.documents[i].disk_stamp = file_stamp(&out);
            if open {
                self.active = i;
            }
            return;
        }
        if open {
            self.open_document(out);
        }
    }

    fn new_form(&mut self) {
        if self.workspace.penumbra().is_none() {
            self.status = "窗体设计器只在项目内可用：请先新建或打开项目".into();
            return;
        }
        let dir = if self.root.join("src").is_dir() {
            self.root.join("src")
        } else {
            self.root.clone()
        };
        if let Err(e) = fs::create_dir_all(&dir) {
            self.status = format!("创建窗体目录失败：{e}");
            return;
        }
        let mut n = 1usize;
        let path = loop {
            let candidate = dir.join(format!("Form{n}.viproj"));
            if !candidate.exists() {
                break candidate;
            }
            n += 1;
        };
        let form = DesignerForm::new(&format!("Form{n}"));
        if let Err(e) = write_source(&path, &form.to_viproj()) {
            self.status = format!("新建窗体失败：{e}");
            return;
        }
        self.refresh_files();
        self.status = format!("已新建 {}", rel_path(&self.root, &path));
        self.open_document(path);
    }

    fn inspector_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_inspector {
            return;
        }
        let outline = self
            .active_doc()
            .map(|d| {
                if ide_krait::is_krait_ext(d.ext()) {
                    ide_krait::outline(&d.code)
                } else {
                    outline_items(&d.code)
                }
            })
            .unwrap_or_default();
        let doc = self.active_doc().map(|d| {
            (
                d.title(),
                d.path
                    .as_ref()
                    .map(|p| rel_path(&self.root, p))
                    .unwrap_or_else(|| "未命名".into()),
                d.cursor_line,
                d.cursor_col,
                d.dirty,
                d.code.lines().count().max(1),
            )
        });
        let project_name = self.project_name();
        let root = self.root.display().to_string();
        let config = self.config.clone();
        let krait_doc = self
            .active_doc()
            .map(|d| ide_krait::is_krait_ext(d.ext()))
            .unwrap_or(false);
        // Krait 工程没有 Debug/Release，也没有“后端”可选：这两行换成工程真实的构建方式。
        let krait_project = self.workspace.krait().cloned();
        let (tool_name, compiler_ok) = if krait_doc {
            ("kc", self.krait.is_file())
        } else {
            ("pnb", self.compiler.is_file())
        };
        let errors = self.diagnostics.iter().filter(|d| d.error).count();
        let warnings = self.diagnostics.iter().filter(|d| !d.error).count();
        let busy = self.busy;
        let job = self.job.map(JobKind::label);

        egui::Panel::right("inspector")
            .resizable(true)
            .default_size(228.0)
            .min_size(190.0)
            .max_size(340.0)
            .frame(egui::Frame::NONE.fill(pal().panel))
            .show(ui, |ui| {
                let panel_width = ui.available_width();
                egui::Frame::NONE
                    .fill(pal().panel_alt)
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        ui.set_width((panel_width - 20.0).max(0.0));
                        ui.horizontal(|ui| {
                            let (bar, _) = ui.allocate_exact_size(
                                egui::vec2(3.0, 15.0),
                                egui::Sense::hover(),
                            );
                            ui.painter().rect_filled(
                                bar,
                                egui::CornerRadius::same(2),
                                pal().accent,
                            );
                            ui.label(RichText::new("检查器").strong().size(12.5));
                            ui.label(RichText::new("DETAILS").color(pal().muted).size(8.5));
                        });
                    });
                ScrollArea::vertical()
                    .id_salt("inspector_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let content_width = ui.available_width();
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new("当前文档")
                                    .color(pal().muted)
                                    .size(9.0),
                            );
                        });
                        egui::Frame::NONE
                            .fill(pal().panel_alt)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width((content_width - 20.0).max(0.0));
                                if let Some((title, path, line, col, dirty, lines)) = &doc {
                                    ui.label(
                                        RichText::new(title)
                                            .color(pal().text)
                                            .strong()
                                            .size(12.0),
                                    );
                                    ui.add_space(2.0);
                                    ui.label(
                                        RichText::new(path)
                                            .color(pal().muted)
                                            .size(9.0),
                                    );
                                    ui.add_space(6.0);
                                    ui.horizontal(|ui| {
                                        info_chip(ui, &format!("{lines} 行"), pal().ty);
                                        info_chip(ui, &format!("{line}:{col}"), pal().muted);
                                        if *dirty {
                                            info_chip(ui, "未保存", pal().amber);
                                        }
                                    });
                                } else {
                                    ui.label(
                                        RichText::new("没有打开的文档")
                                            .color(pal().muted)
                                            .size(11.0),
                                    );
                                }
                            });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(RichText::new("大纲").color(pal().muted).size(9.0));
                            ui.label(
                                RichText::new(format!("{} 项", outline.len()))
                                    .color(pal().muted)
                                    .size(8.5),
                            );
                        });
                        egui::Frame::NONE
                            .fill(pal().panel_alt)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.set_width((content_width - 16.0).max(0.0));
                                if outline.is_empty() {
                                    ui.label(
                                        RichText::new("当前文件没有可列出的声明")
                                            .color(pal().muted)
                                            .size(10.0),
                                    );
                                }
                                for item in &outline {
                                    let pad = (item.indent / 2).min(8) as f32 * 6.0;
                                    let color = match item.kind {
                                        "fn" => pal().accent,
                                        "struct" | "class" | "enum" | "trait" => pal().ty,
                                        "impl" => pal().amber,
                                        _ => pal().muted,
                                    };
                                    ui.horizontal(|ui| {
                                        ui.add_space(pad);
                                        let label = format!("{}  {}", item.kind, item.name);
                                        if ui
                                            .selectable_label(
                                                false,
                                                RichText::new(label).color(color).size(10.0),
                                            )
                                            .clicked()
                                        {
                                            if let Some(doc) = self.active_doc_mut() {
                                                doc.jump_line = Some(item.line);
                                            }
                                        }
                                    });
                                }
                            });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(RichText::new("构建").color(pal().muted).size(9.0));
                        });
                        egui::Frame::NONE
                            .fill(pal().panel_alt)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width((content_width - 20.0).max(0.0));
                                if let Some(krait) = &krait_project {
                                    inspector_kv(
                                        ui,
                                        "构建",
                                        "kc build（无 Debug/Release）".into(),
                                        pal().muted,
                                    );
                                    let out_name = krait
                                        .out_dir
                                        .file_name()
                                        .map(|n| n.to_string_lossy().to_string())
                                        .unwrap_or_else(|| krait.out_dir.display().to_string());
                                    inspector_kv(ui, "产物", out_name, pal().amber);
                                } else {
                                    inspector_kv(ui, "配置", config, pal().amber);
                                    inspector_kv(
                                        ui,
                                        "后端",
                                        self.backend.label().to_string(),
                                        pal().accent,
                                    );
                                }
                                inspector_kv(
                                    ui,
                                    tool_name,
                                    if compiler_ok {
                                        "已连接".into()
                                    } else {
                                        "缺失".into()
                                    },
                                    if compiler_ok { pal().green } else { pal().red },
                                );
                                inspector_kv(
                                    ui,
                                    "诊断",
                                    format!("{errors} 错误 / {warnings} 警告"),
                                    if errors > 0 {
                                        pal().red
                                    } else if warnings > 0 {
                                        pal().amber
                                    } else {
                                        pal().green
                                    },
                                );
                                if busy {
                                    ui.add_space(4.0);
                                    ui.horizontal(|ui| {
                                        ui.spinner();
                                        ui.label(
                                            RichText::new(format!(
                                                "{}中…",
                                                job.unwrap_or("任务")
                                            ))
                                            .color(pal().amber)
                                            .size(10.0),
                                        );
                                    });
                                }
                            });
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(RichText::new("快捷操作").color(pal().muted).size(9.0));
                        });
                        ui.add_space(4.0);
                        let width = (ui.available_width() - 20.0).max(120.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            if ui
                                .add_sized(
                                    [width, 25.0],
                                    egui::Button::new("检查    Ctrl+K")
                                        .corner_radius(egui::CornerRadius::same(5)),
                                )
                                .clicked()
                            {
                                self.start_job(JobKind::Check);
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            if ui
                                .add_sized(
                                    [width, 25.0],
                                    egui::Button::new("构建    Ctrl+B")
                                        .fill(pal().panel_alt)
                                        .corner_radius(egui::CornerRadius::same(5)),
                                )
                                .clicked()
                            {
                                self.start_job(JobKind::Build);
                            }
                        });
                        if self.backend == Backend::Vm {
                            ui.horizontal(|ui| {
                                ui.add_space(10.0);
                                if ui
                                    .add_sized(
                                        [width, 27.0],
                                        egui::Button::new(
                                            RichText::new("运行    F5")
                                                .color(pal().on_accent)
                                                .strong(),
                                        )
                                        .fill(pal().accent)
                                        .corner_radius(egui::CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    self.start_job(JobKind::Run);
                                }
                            });
                        }
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            ui.label(RichText::new("项目").color(pal().muted).size(9.0));
                        });
                        egui::Frame::NONE
                            .fill(pal().panel_alt)
                            .corner_radius(egui::CornerRadius::same(6))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width((content_width - 20.0).max(0.0));
                                ui.label(
                                    RichText::new(project_name)
                                        .color(pal().text)
                                        .strong()
                                        .size(11.0),
                                );
                                ui.add_space(2.0);
                                ui.label(
                                    RichText::new(root)
                                        .color(pal().muted)
                                        .size(9.0),
                                );
                            });
                        ui.add_space(10.0);
                    });
            });
    }

    fn editor_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(pal().bg))
            .show(ui, |ui| {
                if self.start_page || self.documents.is_empty() {
                    self.start_page_ui(ui);
                    return;
                }
                self.tabs(ui);
                ui.add_space(4.0);
                if self.documents[self.active].is_designer() {
                    if self.workspace.penumbra().is_none() {
                        ui.add_space(20.0);
                        ui.label(
                            RichText::new("窗体设计器只在项目内可用：请先新建或打开项目")
                                .color(pal().muted)
                                .size(11.0),
                        );
                        return;
                    }
                    let active = self.active;
                    self.designer_page(ui, active);
                    return;
                }
                self.find_bar(ui);
                ui.add_space(4.0);
                let active = self.active;
                let font_size = self.font_size;
                let jump = self.documents[active].jump_line.take();
                let doc_id = self.documents[active].id;
                let editor_id = egui::Id::unique(("editor", doc_id));
                let context_selection = if ui.input(|i| i.pointer.secondary_pressed())
                    && ui.rect_contains_pointer(ui.max_rect())
                {
                    let selection = TextEditState::load(ui.ctx(), editor_id)
                        .and_then(|s| s.cursor.char_range())
                        .filter(|r| !r.is_empty());
                    self.context_doc = doc_id;
                    self.context_selection = selection;
                    selection
                } else if self.context_doc == doc_id {
                    self.context_selection
                } else {
                    None
                };
                let project_ext = self.documents[active].ext().to_string();
                let highlight_cache = self.documents[active].highlight_cache.clone();
                let gutter_cache = self.documents[active].gutter_cache.clone();
                let dark = self.theme.is_dark();
                let break_key = self.documents[active].break_key();
                let doc_module = self.documents[active].module_name();
                let break_lines: BTreeSet<u32> = self
                    .debug_breaks
                    .get(&break_key)
                    .cloned()
                    .unwrap_or_default();
                // 调试暂停只在同一个模块的文档里画执行行；
                // 否则切到任意标签都会看到同一条“正在执行”。
                let debug_line = self
                    .debug_session
                    .as_ref()
                    .filter(|s| s.stopped)
                    .filter(|s| {
                        s.module.is_none() || s.module.as_deref() == Some(doc_module.as_str())
                    })
                    .map(|s| s.line);
                let code = &mut self.documents[active].code;
                let lines = code.lines().count().max(1);
                // 底下那条面包屑也要占一行：只减 8px 的话它会被裁掉，
                // 于是路径、行数、混合缩进提示全都"看不见但存在"。
                let editor_height = (ui.available_height() - 26.0).max(160.0);
                let mut changed = false;
                let mut cursor = None;
                let mut rename_wanted = false;
                let mut goto_wanted = false;
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    egui::Frame::NONE
                        .fill(pal().editor_bg)
                        .stroke(egui::Stroke::new(1.0, pal().border))
                        .corner_radius(egui::CornerRadius::same(7))
                        .show(ui, |ui| {
                            // 有横向滚动：长行不折行，行号槽与逻辑行一对一，
                            // 折行后“行号点在中间”的错位就没有了。
                            // 宽度按最长行估一个有限值，别给 egui 一个
                            // 无限宽的最小尺寸。
                            ScrollArea::both()
                                .id_salt("editor_scroll")
                                .max_height(editor_height)
                                .min_scrolled_height(editor_height)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    let viewport_w = ui.available_width();
                                    let longest = code
                                        .lines()
                                        .map(|l| l.chars().count())
                                        .max()
                                        .unwrap_or(0);
                                    let text_w =
                                        (longest as f32 * font_size * 0.62).min(40_000.0);
                                    ui.set_min_width(viewport_w);
                                    ui.set_max_width(
                                        viewport_w.max(text_w + 90.0).min(40_000.0),
                                    );
                                    ui.horizontal_top(|ui| {
                                        ui.add_space(10.0);
                                        let gutter_key =
                                            gutter_hash(lines, &break_lines, debug_line, font_size, dark);
                                        let cached_gutter = gutter_cache
                                            .borrow()
                                            .as_ref()
                                            .filter(|c| c.hash == gutter_key)
                                            .map(|c| c.galley.clone());
                                        let galley = match cached_gutter {
                                            Some(galley) => galley,
                                            None => {
                                                let mut gutter = LayoutJob::default();
                                                for n in 1..=lines {
                                                    let current = debug_line == Some(n as u32);
                                                    let mark = if current {
                                                        "▶"
                                                    } else if break_lines.contains(&(n as u32)) {
                                                        "●"
                                                    } else {
                                                        " "
                                                    };
                                                    gutter.append(
                                                        &format!("{n:>3}{mark}"),
                                                        0.0,
                                                        TextFormat {
                                                            font_id: FontId::monospace(font_size),
                                                            color: if current {
                                                                DFRISC_ORANGE
                                                            } else {
                                                                pal().comment
                                                            },
                                                            ..Default::default()
                                                        },
                                                    );
                                                    gutter.append(
                                                        "\n",
                                                        0.0,
                                                        TextFormat {
                                                            font_id: FontId::monospace(font_size),
                                                            color: pal().comment,
                                                            ..Default::default()
                                                        },
                                                    );
                                                }
                                                let galley =
                                                    ui.fonts_mut(|fonts| fonts.layout_job(gutter));
                                                *gutter_cache.borrow_mut() =
                                                    Some(CachedHighlight {
                                                        hash: gutter_key,
                                                        font_size,
                                                        dark,
                                                        wrap_width: f32::INFINITY,
                                                        galley: galley.clone(),
                                                    });
                                                galley
                                            }
                                        };
                                        ui.add(
                                            egui::Label::new(galley)
                                                .selectable(false),
                                        );
                                        ui.add_space(8.0);
                                        if let Some(line) = jump {
                                            let idx = line_char_index(code, line);
                                            let mut state =
                                                TextEditState::load(ui.ctx(), editor_id)
                                                    .unwrap_or_default();
                                            state.cursor.set_char_range(Some(CCursorRange::one(
                                                CCursor::new(idx),
                                            )));
                                            state.store(ui.ctx(), editor_id);
                                        }
                                        let selection_before =
                                            if ui.input(|i| i.pointer.secondary_pressed()) {
                                                TextEditState::load(ui.ctx(), editor_id)
                                                    .and_then(|s| s.cursor.char_range())
                                                    .filter(|r| !r.is_empty())
                                            } else {
                                                None
                                            };
                                        let mut layouter =
                                            |ui: &egui::Ui,
                                             text: &dyn TextBuffer,
                                             _wrap_width: f32| {
                                                let source = text.as_str();
                                                let hash = code_hash(source);
                                                if let Some(cached) = highlight_cache.borrow().as_ref() {
                                                    if cached.hash == hash
                                                        && cached.font_size == font_size
                                                        && cached.dark == dark
                                                        && cached.wrap_width == f32::INFINITY
                                                    {
                                                        return cached.galley.clone();
                                                    }
                                                }
                                                // 大文件不做分词高亮：25000 行一次要 20 ms 以上，
                                                // 每敲一个键都重排会把编辑器拖成幻灯片。
                                                // 超过阈值就退回单色，至少还能编辑。
                                                let mut job = if source.len() > HIGHLIGHT_MAX_BYTES {
                                                    LayoutJob::simple(
                                                        source.to_string(),
                                                        FontId::monospace(font_size),
                                                        pal().text,
                                                        f32::INFINITY,
                                                    )
                                                } else if project_ext == "pnbproj" {
                                                    highlight_project(source, font_size)
                                                } else if ide_krait::is_krait_ext(&project_ext) {
                                                    ide_krait::highlight(source, font_size)
                                                } else {
                                                    highlight(source, font_size)
                                                };
                                                // 不软换行：wrap 宽度给了可用宽度就会折行，
                                                // 一旦折行，行号槽（一行一个号）就和正文对不齐。
                                                job.wrap.max_width = f32::INFINITY;
                                                let galley = ui.ctx().fonts_mut(|f| f.layout_job(job));
                                                *highlight_cache.borrow_mut() = Some(CachedHighlight {
                                                    hash,
                                                    font_size,
                                                    dark,
                                                    wrap_width: f32::INFINITY,
                                                    galley: galley.clone(),
                                                });
                                                galley
                                            };
                                        let completion_enabled =
                                            matches!(project_ext.as_str(), "pnb" | "pnbi" | "krt");
                                        let krait_editor = project_ext == "krt";
                                        let mut completion =
                                            CompletionState::load(ui, editor_id);
                                        let mut accepted_suggestion = false;

                                        // 补全弹层打开时，先在文本编辑器看到按键之前截住
                                        // 上下键、Enter/Tab 和 Escape，避免它们同时移动光标或换行。
                                        if completion_enabled && completion.open {
                                            let cursor_for_completion =
                                                TextEditState::load(ui.ctx(), editor_id)
                                                    .and_then(|s| s.cursor.char_range())
                                                    .map(|range| range.primary.index.0)
                                                    .unwrap_or_else(|| code.chars().count());
                                            let (word_range, word) =
                                                completion_word(code, cursor_for_completion);
                                            let items = if completion_at_is_code(
                                                code,
                                                word_range.start,
                                            ) {
                                                if krait_editor {
                                                    ide_krait::completion_items(code, &word)
                                                } else {
                                                    completion_items(
                                                        code,
                                                        &word,
                                                        word_range.start,
                                                    )
                                                }
                                            } else {
                                                Vec::new()
                                            };

                                            if items.is_empty() {
                                                completion.open = false;
                                            } else {
                                                let down = ui.input_mut(|input| {
                                                    input.consume_key(
                                                        egui::Modifiers::NONE,
                                                        egui::Key::ArrowDown,
                                                    )
                                                });
                                                let up = ui.input_mut(|input| {
                                                    input.consume_key(
                                                        egui::Modifiers::NONE,
                                                        egui::Key::ArrowUp,
                                                    )
                                                });
                                                let len = items.len();
                                                if down {
                                                    completion.selected =
                                                        (completion.selected + 1) % len;
                                                }
                                                if up {
                                                    completion.selected = if completion.selected == 0
                                                    {
                                                        len - 1
                                                    } else {
                                                        completion.selected - 1
                                                    };
                                                }
                                                let accept = ui.input_mut(|input| {
                                                    input.consume_key(
                                                        egui::Modifiers::NONE,
                                                        egui::Key::Enter,
                                                    )
                                                        || input.consume_key(
                                                            egui::Modifiers::NONE,
                                                            egui::Key::Tab,
                                                        )
                                                });
                                                let dismiss = ui.input_mut(|input| {
                                                    input.consume_key(
                                                        egui::Modifiers::NONE,
                                                        egui::Key::Escape,
                                                    )
                                                });
                                                if dismiss {
                                                    completion.open = false;
                                                    completion.dismissed_word =
                                                        Some(word.clone());
                                                } else if accept {
                                                    let index =
                                                        completion.selected.min(len - 1);
                                                    let insert = items[index].0.clone();
                                                    let new_cursor = replace_completion_word(
                                                        code,
                                                        &word_range,
                                                        &insert,
                                                    );
                                                    let mut state = TextEditState::load(
                                                        ui.ctx(),
                                                        editor_id,
                                                    )
                                                    .unwrap_or_default();
                                                    state.cursor.set_char_range(Some(
                                                        CCursorRange::one(CCursor::new(new_cursor)),
                                                    ));
                                                    state.store(ui.ctx(), editor_id);
                                                    completion.open = false;
                                                    completion.dismissed_word = None;
                                                    completion.word = insert;
                                                    accepted_suggestion = true;
                                                    changed = true;
                                                }
                                            }
                                        }

                                        // 回车要沿用本行缩进。TextEdit 自己只会插一个裸 `\n`，
                                        // 于是每写一层 `{` 就得手动补空格。这里在它处理
                                        // 事件之前先把 Enter 吃掉，插入“换行 + 行首缩进”，
                                        // 再把光标挪到缩进之后。补全弹层开着时不动，
                                        // 那是“确认补全”的 Enter。
                                        if !completion.open
                                            && ui.memory(|m| m.has_focus(editor_id))
                                            && ui.input_mut(|i| {
                                                i.consume_key(
                                                    egui::Modifiers::NONE,
                                                    egui::Key::Enter,
                                                )
                                            })
                                        {
                                            let mut state =
                                                TextEditState::load(ui.ctx(), editor_id)
                                                    .unwrap_or_default();
                                            let range = state
                                                .cursor
                                                .char_range()
                                                .unwrap_or_else(|| {
                                                    CCursorRange::one(CCursor::new(0))
                                                });
                                            let start = range.primary.index.0
                                                .min(range.secondary.index.0)
                                                .min(code.chars().count());
                                            let end = range.primary.index.0
                                                .max(range.secondary.index.0)
                                                .min(code.chars().count());
                                            let indent = current_indent(code, start);
                                            let insert = format!("\n{indent}");
                                            let s = char_to_byte(code, start);
                                            let e = char_to_byte(code, end);
                                            code.replace_range(s..e, &insert);
                                            let caret =
                                                start + insert.chars().count();
                                            state.cursor.set_char_range(Some(
                                                CCursorRange::one(CCursor::new(caret)),
                                            ));
                                            state.store(ui.ctx(), editor_id);
                                            changed = true;
                                        }

                                        // —— 选中即包裹 ——
                                        // 有选区时打 ( [ { " ' ，直接把选区包起来并把光标留在里面；
                                        // 没选区就把这个字符原样放回事件队列，交给 TextEdit 正常插入。
                                        if ui.memory(|m| m.has_focus(editor_id)) {
                                            let state0 = TextEditState::load(ui.ctx(), editor_id)
                                                .unwrap_or_default();
                                            let sel0 = state0
                                                .cursor
                                                .char_range()
                                                .map(|r| {
                                                    (
                                                        r.primary.index.0.min(r.secondary.index.0),
                                                        r.primary.index.0.max(r.secondary.index.0),
                                                    )
                                                })
                                                .filter(|(a, b)| b > a);
                                            if let Some((a, b)) = sel0 {
                                                let mut opener: Option<char> = None;
                                                ui.input_mut(|i| {
                                                    if let Some(pos) = i.events.iter().position(|e| {
                                                        matches!(
                                                            e,
                                                            egui::Event::Text(t)
                                                                if t.chars().count() == 1
                                                                    && matches!(
                                                                        t.chars().next().unwrap(),
                                                                        '(' | '['
                                                                            | '{'
                                                                            | '"'
                                                                            | '\''
                                                                    )
                                                        )
                                                    }) {
                                                        if let egui::Event::Text(t) = &i.events[pos] {
                                                            opener = t.chars().next();
                                                        }
                                                        i.events.remove(pos);
                                                    }
                                                });
                                                if let Some(open) = opener {
                                                    let close = match open {
                                                        '(' => ')',
                                                        '[' => ']',
                                                        '{' => '}',
                                                        _ => open,
                                                    };
                                                    let total = code.chars().count();
                                                    let a = a.min(total);
                                                    let b = b.min(total);
                                                    let inner: String =
                                                        code.chars().skip(a).take(b - a).collect();
                                                    let insert =
                                                        format!("{open}{inner}{close}");
                                                    let sb = char_to_byte(code, a);
                                                    let eb = char_to_byte(code, b);
                                                    code.replace_range(sb..eb, &insert);
                                                    let mut state = state0.clone();
                                                    state.cursor.set_char_range(Some(
                                                        CCursorRange::two(
                                                            CCursor::new(a + 1),
                                                            CCursor::new(b + 1),
                                                        ),
                                                    ));
                                                    state.store(ui.ctx(), editor_id);
                                                    changed = true;
                                                }
                                            }
                                        }

                                        // —— Ctrl+D：选中下一个同词 ——
                                        // 没有选区时先把光标处的词选中，再按一次跳到它的下一次出现。
                                        // 只移动选区不改文本，所以不会让文件变"未保存"。
                                        if ui.memory(|m| m.has_focus(editor_id))
                                            && ui.input_mut(|i| {
                                                i.consume_key(
                                                    egui::Modifiers::COMMAND,
                                                    egui::Key::D,
                                                )
                                            })
                                        {
                                            let mut state = TextEditState::load(ui.ctx(), editor_id)
                                                .unwrap_or_default();
                                            let chars: Vec<char> = code.chars().collect();
                                            let cur = state.cursor.char_range().map(|r| {
                                                (
                                                    r.primary.index.0.min(r.secondary.index.0),
                                                    r.primary.index.0.max(r.secondary.index.0),
                                                )
                                            });
                                            let (mut a, mut b) = cur.unwrap_or((0, 0));
                                            if a == b {
                                                if let Some((s, e)) = word_span_at(&chars, a) {
                                                    a = s;
                                                    b = e;
                                                }
                                            }
                                            let mut moved = false;
                                            if b > a && b <= chars.len() {
                                                let needle: Vec<char> =
                                                    chars[a..b].to_vec();
                                                let n = needle.len();
                                                let mut i2 = b;
                                                while i2 + n <= chars.len() {
                                                    if chars[i2..i2 + n] == needle[..] {
                                                        state.cursor.set_char_range(Some(
                                                            CCursorRange::two(
                                                                CCursor::new(i2),
                                                                CCursor::new(i2 + n),
                                                            ),
                                                        ));
                                                        moved = true;
                                                        break;
                                                    }
                                                    i2 += 1;
                                                }
                                                if !moved {
                                                    // 已经是最后一次出现：从文件头绕回第一次。
                                                    for j in 0..b {
                                                        if j + n <= chars.len()
                                                            && chars[j..j + n] == needle[..]
                                                        {
                                                            state.cursor.set_char_range(Some(
                                                                CCursorRange::two(
                                                                    CCursor::new(j),
                                                                    CCursor::new(j + n),
                                                                ),
                                                            ));
                                                            break;
                                                        }
                                                    }
                                                }
                                            } else {
                                                state.cursor.set_char_range(Some(
                                                    CCursorRange::one(CCursor::new(b)),
                                                ));
                                            }
                                            state.store(ui.ctx(), editor_id);
                                            ui.ctx().request_repaint();
                                        }

                                        // 多光标要在编辑前后各留一份快照，才知道这一帧改了什么。
                                        let before_chars: Vec<char> = code.chars().collect();
                                        let output = TextEdit::multiline(code)
                                            .id(editor_id)
                                            .font(FontId::monospace(font_size))
                                            .code_editor()
                                            .desired_width(f32::INFINITY)
                                            .desired_rows(lines.max(20))
                                            // egui 默认把 Tab 当“切换焦点”，代码编辑器里
                                            // 按 Tab 会直接跳走，连缩进都打不出来。
                                            .event_filter(egui::EventFilter {
                                                tab: true,
                                                ..Default::default()
                                            })
                                            .frame(egui::Frame::NONE)
                                            .layouter(&mut layouter)
                                            .show(ui);
                                        let typed = output.response.changed();
                                        changed |= typed;

                                        // —— A3 多光标 ——
                                        // Alt+↓/↑：在下一行/上一行同列加一条副光标（列编辑的经典操作，
                                        // 也不用去抢 TextEdit 的点击事件）。Esc：清空。
                                        let (add_dir, clear_multi) = ui.input(|i| {
                                            (
                                                if i.modifiers.alt
                                                    && i.key_pressed(egui::Key::ArrowDown)
                                                {
                                                    1i32
                                                } else if i.modifiers.alt
                                                    && i.key_pressed(egui::Key::ArrowUp)
                                                {
                                                    -1i32
                                                } else {
                                                    0i32
                                                },
                                                i.key_pressed(egui::Key::Escape),
                                            )
                                        });
                                        if clear_multi && !self.multi_carets.is_empty() {
                                            self.multi_carets.clear();
                                        }
                                        if add_dir != 0 {
                                            let chars: Vec<char> = code.chars().collect();
                                            let primary = output
                                                .cursor_range
                                                .map(|r| r.primary.index.0)
                                                .unwrap_or(0)
                                                .min(chars.len());
                                            let (line, col) = line_col_of(&chars, primary);
                                            let target_line =
                                                (line as i32 + add_dir).max(0) as usize;
                                            let at = offset_of_line_col(&chars, target_line, col);
                                            if at != primary && at <= chars.len() {
                                                if self.multi_carets.contains(&at) {
                                                    self.multi_carets.retain(|c| *c != at);
                                                } else {
                                                    self.multi_carets.push(at);
                                                }
                                                self.multi_carets.sort_unstable();
                                            }
                                        }
                                        if typed && !self.multi_carets.is_empty() {
                                            mirror_edit_to_carets(
                                                &mut self.multi_carets,
                                                &before_chars,
                                                code,
                                            );
                                        }
                                        // 副光标要能看见，否则用户不知道自己在往哪几行同时打字。
                                        if !self.multi_carets.is_empty() {
                                            let total = code.chars().count();
                                            let origin = output.galley_pos.to_vec2()
                                                - egui::vec2(output.galley.rect.left(), 0.0);
                                            let stroke = egui::Stroke::new(
                                                1.4,
                                                egui::Color32::from_rgb(120, 205, 255),
                                            );
                                            for &c in &self.multi_carets {
                                                let caret = CCursor::new(c.min(total));
                                                let r = output
                                                    .galley
                                                    .pos_from_cursor(caret)
                                                    .translate(origin);
                                                ui.painter().vline(
                                                    r.left(),
                                                    r.y_range(),
                                                    stroke,
                                                );
                                            }
                                        }

                                        let cursor_after = output
                                            .cursor_range
                                            .map(|range| range.primary.index.0)
                                            .unwrap_or_else(|| code.chars().count());
                                        let (word_range, word) =
                                            completion_word(code, cursor_after);
                                        let items = if completion_enabled
                                            && completion_at_is_code(code, word_range.start)
                                        {
                                            if krait_editor {
                                                ide_krait::completion_items(code, &word)
                                            } else {
                                                completion_items(code, &word, word_range.start)
                                            }
                                        } else {
                                            Vec::new()
                                        };
                                        if word != completion.word {
                                            completion.selected = 0;
                                            completion.word = word.clone();
                                            if completion.dismissed_word.as_deref()
                                                != Some(word.as_str())
                                            {
                                                completion.dismissed_word = None;
                                            }
                                        }
                                        if items.is_empty() || accepted_suggestion {
                                            completion.open = false;
                                        } else if (completion.open || typed)
                                            && completion.dismissed_word.as_deref()
                                                != Some(word.as_str())
                                            {
                                                completion.open = true;
                                            }
                                        if output.response.clicked() {
                                            completion.open = false;
                                        }

                                        // 用浮层跟在光标下方，而不是像 egui 内建弹层那样
                                        // 锚在整块编辑器顶部。这样长文件里补全也贴着正在输入的那一行。
                                        let mut clicked_suggestion = None;
                                        if completion.open && !items.is_empty() {
                                            let cursor = output
                                                .cursor_range
                                                .map(|range| range.primary)
                                                .unwrap_or_else(|| output.galley.end());
                                            let caret_rect = output
                                                .galley
                                                .pos_from_cursor(cursor)
                                                .translate(
                                                    output.galley_pos.to_vec2()
                                                        - egui::vec2(
                                                            output.galley.rect.left(),
                                                            0.0,
                                                        ),
                                                );
                                            egui::Area::new(
                                                editor_id.with("pnb_completion_popup"),
                                            )
                                            .order(egui::Order::Foreground)
                                            .fixed_pos(egui::pos2(
                                                caret_rect.left(),
                                                caret_rect.bottom() + 3.0,
                                            ))
                                            .constrain(true)
                                            .show(ui.ctx(), |ui| {
                                                egui::Frame::popup(ui.style()).show(ui, |ui| {
                                                    ui.set_min_width(238.0);
                                                    ui.set_max_width(300.0);
                                                    for (index, (name, kind)) in
                                                        items.iter().enumerate()
                                                    {
                                                        let selected =
                                                            index == completion.selected;
                                                        let text = egui::RichText::new(format!(
                                                            "{name}    {kind}"
                                                        ))
                                                        .size(11.5)
                                                        .monospace();
                                                        let response = ui.add(
                                                            egui::Button::selectable(
                                                                selected, text,
                                                            )
                                                            .min_size(egui::vec2(
                                                                ui.available_width(),
                                                                0.0,
                                                            )),
                                                        );
                                                        if response.clicked() {
                                                            clicked_suggestion = Some(index);
                                                        }
                                                    }
                                                });
                                            });
                                        }

                                        if let Some(index) = clicked_suggestion {
                                            let insert = items[index].0.clone();
                                            let new_cursor = replace_completion_word(
                                                code,
                                                &word_range,
                                                &insert,
                                            );
                                            let mut state =
                                                TextEditState::load(ui.ctx(), editor_id)
                                                    .unwrap_or_default();
                                            state.cursor.set_char_range(Some(CCursorRange::one(
                                                CCursor::new(new_cursor),
                                            )));
                                            state.store(ui.ctx(), editor_id);
                                            completion.open = false;
                                            completion.dismissed_word = None;
                                            completion.word = insert;
                                            changed = true;
                                            ui.memory_mut(|memory| memory.request_focus(editor_id));
                                        }

                                        completion.store(ui, editor_id);
                                        if output.response.context_menu_opened()
                                            || selection_before.is_some()
                                        {
                                            if let Some(range) =
                                                selection_before.or(context_selection)
                                            {
                                                let mut state =
                                                    TextEditState::load(ui.ctx(), editor_id)
                                                        .unwrap_or_default();
                                                state.cursor.set_char_range(Some(range));
                                                state.store(ui.ctx(), editor_id);
                                            }
                                        }
                                        let response = output.response;
                                        let mut menu_action = None;
                                        response.context_menu(|ui| {
                                            ui.set_min_width(214.0);
                                            if menu_row(ui, "撤销", "Ctrl+Z") {
                                                menu_action = Some(EditAction::Undo);
                                            }
                                            if menu_row(ui, "重做", "Ctrl+Y") {
                                                menu_action = Some(EditAction::Redo);
                                            }
                                            ui.separator();
                                            if menu_row(ui, "剪切", "Ctrl+X") {
                                                menu_action = Some(EditAction::Cut);
                                            }
                                            if menu_row(ui, "复制", "Ctrl+C") {
                                                menu_action = Some(EditAction::Copy);
                                            }
                                            if menu_row(ui, "粘贴", "Ctrl+V") {
                                                menu_action = Some(EditAction::Paste);
                                            }
                                            if menu_row(ui, "全选", "Ctrl+A") {
                                                menu_action = Some(EditAction::SelectAll);
                                            }
                                            ui.separator();
                                            if menu_row(ui, "重命名符号", "F2") {
                                                rename_wanted = true;
                                            }
                                            if menu_row(ui, "转到定义", "F12") {
                                                goto_wanted = true;
                                            }
                                        });
                                        if let Some(action) = menu_action {
                                            // 菜单项点击发生在右键之后的另一个帧；这里再次从
                                            // context_selection 恢复选区，避免 TextEdit 已折叠光标。
                                            if let Some(range) =
                                                selection_before.or(context_selection)
                                            {
                                                let mut state =
                                                    TextEditState::load(ui.ctx(), editor_id)
                                                        .unwrap_or_default();
                                                state.cursor.set_char_range(Some(range));
                                                state.store(ui.ctx(), editor_id);
                                            }
                                            changed |= apply_edit_action(
                                                ui.ctx(),
                                                editor_id,
                                                code,
                                                action,
                                            );
                                        }
                                        cursor = output.cursor_range.map(|r| r.primary.index);
                                    });
                                });
                        });
                });
                if changed {
                    self.documents[active].dirty = true;
                    self.last_edit = Instant::now();
                }
                if let Some(idx) = cursor {
                    let (line, col) = line_col(&self.documents[active].code, idx.into());
                    self.documents[active].cursor_line = line;
                    self.documents[active].cursor_col = col;
                }
                if rename_wanted {
                    // 光标位置已经落到右键处，这里再取词才准。
                    self.open_rename();
                }
                if goto_wanted {
                    self.goto_definition();
                }
                self.breadcrumb(ui, active);
            });
    }

    fn breadcrumb(&mut self, ui: &mut egui::Ui, active: usize) {
        // 右键菜单里的动作不能就地做：这里借的是 documents 的不可变引用，
        // 真去开资源管理器/写剪贴板得等这个借用结束，所以先攒下来。
        let mut copy_to: Option<String> = None;
        let mut reveal: Option<PathBuf> = None;
        if let Some(doc) = self.documents.get(active) {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                let path = doc
                    .path
                    .as_ref()
                    .map(|p| rel_path(&self.root, p))
                    .unwrap_or_else(|| "未命名".into());
                let abs = doc.path.clone();
                let resp = ui.label(RichText::new(path.clone()).color(pal().muted).size(10.0));
                let abs_for_menu = abs.clone();
                resp.context_menu(|ui| {
                    if ui.button("复制相对路径").clicked() {
                        copy_to = Some(path.clone());
                        ui.close();
                    }
                    if abs_for_menu.is_some() && ui.button("复制绝对路径").clicked() {
                        copy_to = abs_for_menu
                            .as_ref()
                            .map(|p| p.display().to_string());
                        ui.close();
                    }
                    if abs_for_menu.is_some() && ui.button("在资源管理器中显示").clicked() {
                        reveal = abs_for_menu.clone();
                        ui.close();
                    }
                });
                // 混合缩进：同一份文件里既有 Tab 起头又有空格起头，缩进宽度会随编辑器变，
                // 只在超过一行缩进时提一句，避免把纯空格的小文件也提示一遍。
                if has_mixed_indent(&doc.code) {
                    ui.add_space(6.0);
                    ui.label(RichText::new("混合缩进").color(pal().amber).size(9.5))
                        .on_hover_text("这份文件里同时有 Tab 缩进和空格缩进；按 Shift+Alt+F 统一");
                }
                // 全角空格（A1）：词法层已经把它当空白放过，不再报错，但中文输入法下
                // 它极容易被误打，而且"看着和半角一样"。这里只提示数量，不改写；
                // 真要清掉，按 Shift+Alt+F（格式化会把行内全角空格换成半角）。
                let wide = fullwidth_space_count(&doc.code);
                if wide > 0 {
                    ui.add_space(6.0);
                    ui.label(RichText::new(format!("全角空格 {wide}")).color(pal().amber).size(9.5))
                        .on_hover_text(
                            "这份文件里有全角空格（U+3000）：编译器按普通空格处理，不报错；\
                             但和半角空格看起来一样，建议用 Shift+Alt+F 统一",
                        );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new(format!("UTF-8   {} 行", doc.code.lines().count().max(1)))
                            .color(pal().muted)
                            .size(9.5),
                    );
                    if doc.dirty {
                        ui.label(RichText::new("* 未保存").color(pal().amber).size(10.0));
                    }
                });
            });
        }
        if let Some(text) = copy_to {
            ui.ctx().copy_text(text.clone());
            let _ = clipboard_set(&text);
        }
        if let Some(path) = reveal {
            reveal_in_explorer(ui.ctx(), &path);
        }
    }

    fn find_bar(&mut self, ui: &mut egui::Ui) {
        if !self.find_open {
            return;
        }
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            let resp = ui.add(
                TextEdit::singleline(&mut self.find_query)
                    .hint_text("查找...")
                    .desired_width(220.0)
                    .id(egui::Id::unique("find_query")),
            );
            if self.focus_find {
                resp.request_focus();
                self.focus_find = false;
            }
            // 改了查找词就从头开始：接着上一个词的位置找，会漏掉前面的命中。
            if resp.changed() {
                self.find_state = None;
            }
            let _ = text_edit_context_menu(ui.ctx(), &resp, &mut self.find_query);
            if ui.button("下一个").clicked() {
                self.find_next();
            }
            if ui.button("上一个").clicked() {
                self.find_prev();
            }
            if ui
                .selectable_label(self.replace_open, "替换")
                .on_hover_text("Ctrl+H")
                .clicked()
            {
                self.replace_open = !self.replace_open;
                self.focus_replace = self.replace_open;
            }
            if ui.button("关闭").clicked() {
                self.find_open = false;
                self.replace_open = false;
            }
        });
        if self.replace_open {
            ui.horizontal(|ui| {
                ui.add_space(12.0);
                let resp = ui.add(
                    TextEdit::singleline(&mut self.replace_query)
                        .hint_text("替换为...")
                        .desired_width(220.0)
                        .id(egui::Id::unique("replace_query")),
                );
                if self.focus_replace {
                    resp.request_focus();
                    self.focus_replace = false;
                }
                let _ = text_edit_context_menu(ui.ctx(), &resp, &mut self.replace_query);
                if ui.button("替换").clicked() {
                    self.replace_current();
                }
                if ui.button("全部替换").clicked() {
                    self.replace_all();
                }
            });
        }
        ui.add_space(2.0);
    }

    fn start_page_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(24.0);
        let width = ui.available_width();
        ui.with_layout(Layout::left_to_right(Align::TOP), |ui| {
            ui.add_space(28.0);
            ui.vertical(|ui| {
                ui.set_width((width * 0.50 - 40.0).max(340.0));
                ui.label(
                    RichText::new("Antumbra Studio")
                        .color(pal().text)
                        .size(17.0),
                );
                ui.label(
                    RichText::new("语言工作台 · 从模板开始")
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.add_space(18.0);
                ui.label(
                    RichText::new("新建项目")
                        .color(pal().text)
                        .strong()
                        .size(13.0),
                );
                ui.label(
                    RichText::new("选择模板，填写名称与位置。")
                        .color(pal().muted)
                        .size(9.5),
                );
                ui.add_space(8.0);
                let card_width = ui.available_width();
                for (kind, title, hint) in [
                    (
                        "console",
                        "控制台应用",
                        "src/<项目名>.pnb + Result<(), WinError> Main",
                    ),
                    ("lib", "类库", "构建 .pnbdll，供其他项目引用"),
                    (
                        "slngui",
                        "图形界面解决方案",
                        "Lib + App 双项目，引用链已接好（图形项目唯一入口）",
                    ),
                ] {
                    if start_template_card(ui, card_width, title, hint) {
                        self.open_new_project_dialog(kind);
                    }
                    ui.add_space(6.0);
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.button("打开项目...").clicked() {
                        self.open_project_dialog();
                    }
                    if ui.button("打开文件...").clicked() {
                        self.open_file_dialog();
                    }
                    if ui.button("打开文件夹...").clicked() {
                        self.open_folder_dialog();
                    }
                });
            });
            ui.add_space(16.0);
            ui.separator();
            ui.add_space(16.0);
            ui.vertical(|ui| {
                ui.set_width((width * 0.44 - 40.0).max(280.0));
                ui.label(
                    RichText::new("历史项目")
                        .color(pal().text)
                        .strong()
                        .size(13.0),
                );
                ui.label(
                    RichText::new("上次开过的项目 / 文件，点一条接着用。启动时不自动打开任何东西。")
                        .color(pal().muted)
                        .size(9.0),
                );
                ui.add_space(8.0);
                let recent = self.recent.clone();
                if recent.is_empty() {
                    egui::Frame::NONE
                        .fill(pal().panel_alt)
                        .stroke(egui::Stroke::new(1.0, pal().border))
                        .corner_radius(egui::CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(12, 14))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(
                                RichText::new("还没有打开过的项目。左边新建一个，或者点“打开项目…”。")
                                    .color(pal().muted)
                                    .size(10.5),
                            );
                        });
                } else {
                    let mut pick: Option<PathBuf> = None;
                    for path in recent {
                        let name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_else(|| path.display().to_string());
                        let dir = path
                            .parent()
                            .map(|d| d.display().to_string())
                            .unwrap_or_default();
                        let row = egui::Button::new(
                            RichText::new(format!("{name}\n{dir}"))
                                .color(pal().text)
                                .size(10.5),
                        )
                        .corner_radius(egui::CornerRadius::same(5));
                        if ui
                            .add_sized([ui.available_width(), 42.0], row)
                            .clicked()
                        {
                            pick = Some(path);
                        }
                        ui.add_space(5.0);
                    }
                    if let Some(path) = pick {
                        let ext = path
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        if ext == "pnbproj" || ext == "kproj" {
                            self.request_project(path);
                        } else {
                            self.open_document(path);
                        }
                    }
                }
            });
        });
    }

    fn output_panel(&mut self, ui: &mut egui::Ui) {
        if !self.show_output {
            return;
        }
        egui::Panel::bottom("output")
            .resizable(true)
            .default_size(155.0)
            .min_size(90.0)
            .max_size(300.0)
            .frame(egui::Frame::NONE.fill(pal().panel))
            .show(ui, |ui| {
                let panel_width = ui.available_width();
                egui::Frame::NONE
                    .fill(pal().panel_alt)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_width((panel_width - 20.0).max(0.0));
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("构建控制台")
                                    .color(pal().text)
                                    .strong()
                                    .size(11.0),
                            );
                            ui.add_space(8.0);
                            let errors = self.diagnostics.iter().filter(|d| d.error).count();
                            let warnings = self.diagnostics.iter().filter(|d| !d.error).count();
                            for (tab, text) in [
                                (BottomTab::Output, "输出".to_string()),
                                (
                                    BottomTab::Errors,
                                    format!("诊断  {errors} / {warnings}"),
                                ),
                                (BottomTab::Intermediate, "反汇编".to_string()),
                            ] {
                                let selected = self.bottom_tab == tab;
                                if ui
                                    .add(
                                        egui::Button::new(
                                            RichText::new(text)
                                                .color(if selected {
                                                    pal().accent
                                                } else {
                                                    pal().muted
                                                })
                                                .strong()
                                                .size(10.5),
                                        )
                                        .fill(if selected {
                                            pal().accent_dim
                                        } else {
                                            Color32::TRANSPARENT
                                        })
                                        .stroke(egui::Stroke::NONE)
                                        .corner_radius(egui::CornerRadius::same(5)),
                                    )
                                    .clicked()
                                {
                                    self.bottom_tab = tab;
                                }
                            }
                            if self.busy {
                                ui.spinner();
                                ui.label(
                                    RichText::new(format!(
                                        "{}中…",
                                        self.job.map(JobKind::label).unwrap_or("任务")
                                    ))
                                    .color(pal().amber)
                                    .size(10.5),
                                );
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("关闭").clicked() {
                                    self.show_output = false;
                                }
                                if ui
                                    .small_button("复制")
                                    .on_hover_text("复制当前页全部内容")
                                    .clicked()
                                {
                                    let text = match self.bottom_tab {
                                        BottomTab::Output => self.output.clone(),
                                        BottomTab::Errors => self
                                            .diagnostics
                                            .iter()
                                            .map(|d| {
                                                format!(
                                                    "{}  {}:{}  {}\n",
                                                    if d.error { "错误" } else { "警告" },
                                                    d.file,
                                                    d.line,
                                                    d.message
                                                )
                                            })
                                            .collect::<String>(),
                                        BottomTab::Intermediate => self.disasm.clone(),
                                    };
                                    if !text.is_empty() {
                                        ui.ctx().copy_text(text.clone());
                                        let _ = clipboard_set(&text);
                                        self.status = "已复制控制台内容".to_string();
                                    }
                                }
                                if ui.small_button("清空").clicked() {
                                    // 只清日志。诊断和错误列表是另一件事，
                                    // 顺手清掉会让“错误”页突然空掉、还得重跑一遍。
                                    self.output.clear();
                                }
                            });
                        });
                    });
                match self.bottom_tab {
                    BottomTab::Output => self.output_view(ui),
                    BottomTab::Errors => self.error_view(ui),
                    BottomTab::Intermediate => self.intermediate_view(ui),
                }
            });
    }

    fn output_view(&mut self, ui: &mut egui::Ui) {
        let output_cache = self.output_cache.clone();
        let dark = self.theme.is_dark();
        ScrollArea::vertical()
            .id_salt("output_scroll")
            .stick_to_bottom(true)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                if self.output.is_empty() {
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new("构建或运行后，编译器输出会显示在这里。")
                                .color(pal().muted)
                                .size(11.0),
                        );
                    });
                } else {
                    let (tail, skipped) =
                        output_render_tail(&self.output, OUTPUT_RENDER_LINES, OUTPUT_RENDER_BYTES);
                    if skipped > 0 {
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.label(
                                RichText::new(format!(
                                    "… 只显示末尾（跳过 {skipped} 行）；右键“复制全部输出”可拿全文"
                                ))
                                .color(pal().muted)
                                .size(11.0),
                            );
                        });
                    }
                    let mut layouter =
                        |ui: &egui::Ui, text: &dyn TextBuffer, wrap_width: f32| {
                            let source = text.as_str();
                            let hash = code_hash(source);
                            if let Some(cached) = output_cache.borrow().as_ref() {
                                if cached.hash == hash
                                    && cached.font_size == 12.0
                                    && cached.dark == dark
                                    && cached.wrap_width == wrap_width
                                {
                                    return cached.galley.clone();
                                }
                            }
                            let line_count = source.split('\n').count().max(1);
                            let mut job = LayoutJob::default();
                            job.wrap.max_width = wrap_width;
                            for (index, line) in source.split('\n').enumerate() {
                                let format = TextFormat::simple(
                                    FontId::monospace(12.0),
                                    line_color(line),
                                );
                                job.append(line, 0.0, format.clone());
                                if index + 1 < line_count {
                                    job.append("\n", 0.0, format);
                                }
                            }
                            let galley = ui.fonts_mut(|fonts| fonts.layout_job(job));
                            *output_cache.borrow_mut() = Some(CachedHighlight {
                                hash,
                                font_size: 12.0,
                                dark,
                                wrap_width,
                                galley: galley.clone(),
                            });
                            galley
                        };
                    let mut output_text = tail;
                    let response = ui.add(
                        TextEdit::multiline(&mut output_text)
                            .font(FontId::monospace(12.0))
                            .desired_width(ui.available_width())
                            .desired_rows(tail.split('\n').count().max(1))
                            .layouter(&mut layouter)
                            .frame(egui::Frame::NONE)
                            .margin(egui::Margin::symmetric(12, 2)),
                    );
                    let output_copy = self.output.clone();
                    response.context_menu(|ui| {
                        if ui.button("复制全部输出").clicked() {
                            ui.ctx().copy_text(output_copy.clone());
                            let _ = clipboard_set(&output_copy);
                        }
                    });
                }
            });
    }

    fn error_view(&mut self, ui: &mut egui::Ui) {
        let mut open: Option<(String, usize)> = None;
        ScrollArea::vertical()
            .id_salt("errors_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                if self.diagnostics.is_empty() {
                    ui.label(
                        RichText::new("没有诊断信息。")
                            .color(pal().muted)
                            .size(11.0),
                    );
                }
                for d in &self.diagnostics {
                    let color = if d.error { pal().red } else { pal().amber };
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        let label = format!(
                            "{}  {}:{}  {}",
                            if d.error { "错误" } else { "警告" },
                            d.file,
                            d.line,
                            d.message
                        );
                        if ui
                            .selectable_label(false, RichText::new(label).color(color).size(11.0))
                            .clicked()
                        {
                            open = Some((d.file.clone(), d.line));
                        }
                    });
                }
            });
        if let Some((file, line)) = open {
            self.jump_to(&file, line);
        }
    }

    fn intermediate_view(&mut self, ui: &mut egui::Ui) {
        ScrollArea::both()
            .id_salt("intermediate_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(4.0);
                if self.disasm.is_empty() {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("尚未生成反汇编。")
                                .color(pal().muted)
                                .size(11.0),
                        );
                        if ui.button("生成").clicked() {
                            self.start_job(JobKind::Disassemble);
                        }
                    });
                } else {
                for line in self.disasm.lines() {
                    let color = if line.starts_with(' ') || line.starts_with('\t') {
                        pal().text
                    } else {
                        pal().accent
                    };
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(if line.is_empty() { " " } else { line })
                                .font(FontId::monospace(12.0))
                                .color(color),
                        );
                    });
                }
                }
            });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("status")
            .exact_size(24.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(pal().status_bg)
                    .inner_margin(egui::Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, pal().status_bg);
                ui.painter().hline(
                    rect.x_range(),
                    rect.top(),
                    egui::Stroke::new(1.0, Color32::from_rgb(0, 90, 158)),
                );
                ui.horizontal_centered(|ui| {
                    ui.add_space(12.0);
                    ui.label(
                        RichText::new("●")
                            .color(pal().status_text)
                            .size(8.0),
                    );
                    ui.label(
                        RichText::new(self.project_name())
                            .color(pal().status_text)
                            .strong()
                            .size(10.5),
                    );
                    if self.debug.is_some() {
                        internal_badge(ui, "调试模式");
                    }
                    ui.label(
                        RichText::new("·")
                            .color(pal().status_text.gamma_multiply(0.45))
                            .size(10.5),
                    );
                    // Krait 只有 kc 一条路，没有后端可选，别显示成 VM 字节码。
                    let mode_text = if let Some(p) = self.workspace.krait() {
                        let out_name = p
                            .out_dir
                            .file_name()
                            .map(|n| n.to_string_lossy().to_string())
                            .unwrap_or_else(|| p.out_dir.display().to_string());
                        format!("Krait  产物 {out_name}")
                    } else {
                        format!("{}  {}", self.config, self.backend.label())
                    };
                    ui.label(
                        RichText::new(mode_text)
                            .color(pal().status_text.gamma_multiply(0.72))
                            .size(10.0),
                    );
                    if let Some(doc) = self.active_doc() {
                        ui.label(
                            RichText::new("·")
                                .color(pal().status_text.gamma_multiply(0.45))
                                .size(10.5),
                        );
                        ui.label(
                            RichText::new(doc.title())
                                .color(pal().status_text)
                                .size(10.0),
                        );
                        ui.label(
                            RichText::new(format!("{}:{}", doc.cursor_line, doc.cursor_col))
                                .color(pal().status_text.gamma_multiply(0.65))
                                .size(9.5),
                        );
                        if doc.dirty {
                            ui.label(
                                RichText::new("未保存")
                                    .color(pal().amber)
                                    .size(9.5),
                            );
                        } else if self.autosave
                            && self
                                .autosaved_at
                                .map(|t| t.elapsed() < Duration::from_secs(6))
                                .unwrap_or(false)
                        {
                            ui.label(
                                RichText::new("已自动保存")
                                    .color(pal().status_text.gamma_multiply(0.7))
                                    .size(9.5),
                            );
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.add_space(12.0);
                        // 右组从右往左排：宽度不够时先牺牲“自动保存/自动分析”，
                        // 保证编码与任务状态永远看得见，而不是被窗口边缘切掉。
                        let roomy = ui.available_width() > 150.0;
                        ui.label(
                            RichText::new("UTF-8")
                                .color(pal().status_text.gamma_multiply(0.68))
                                .size(9.5),
                        );
                        if roomy {
                            ui.label(
                                RichText::new("·")
                                    .color(pal().status_text.gamma_multiply(0.45))
                                    .size(10.5),
                            );
                            let save_resp = ui.add(
                                egui::Label::new(
                                    RichText::new(if self.autosave {
                                        "自动保存"
                                    } else {
                                        "手动保存"
                                    })
                                    .color(pal().status_text.gamma_multiply(0.8))
                                    .size(9.5),
                                )
                                .sense(egui::Sense::click()),
                            );
                            let save_resp = save_resp.on_hover_text("点击切换：自动保存 / 手动保存");
                            if save_resp.clicked() {
                                self.autosave = !self.autosave;
                                self.save_prefs();
                                self.status = if self.autosave {
                                    "已开自动保存：停止输入 1 秒后写盘".into()
                                } else {
                                    "已改手动保存：Ctrl+S 才写盘".into()
                                };
                            }
                            let check_resp = ui.add(
                                egui::Label::new(
                                    RichText::new(if self.auto_check {
                                        "自动分析"
                                    } else {
                                        "手动分析"
                                    })
                                    .color(pal().status_text.gamma_multiply(0.8))
                                    .size(9.5),
                                )
                                .sense(egui::Sense::click()),
                            );
                            let check_resp =
                                check_resp.on_hover_text("点击切换：改完就分析 / 只按 Ctrl+B 分析");
                            if check_resp.clicked() {
                                self.auto_check = !self.auto_check;
                                self.save_prefs();
                                self.status = if self.auto_check {
                                    "已开自动分析：停手 800 毫秒后查一遍".into()
                                } else {
                                    "已改手动分析：Ctrl+B 才查".into()
                                };
                            }
                            ui.label(
                                RichText::new("·")
                                    .color(pal().status_text.gamma_multiply(0.45))
                                    .size(10.5),
                            );
                        }
                        if self.busy {
                            ui.spinner();
                        }
                        ui.label(
                            RichText::new(&self.status)
                                .color(pal().status_text.gamma_multiply(0.85))
                                .size(9.5),
                        );
                    });
                });
            });
    }
    fn debug_splash_window(&mut self, ctx: &egui::Context) {
        if !self.show_debug_splash {
            return;
        }
        let Some(auth) = &self.debug else {
            self.show_debug_splash = false;
            return;
        };
        let program = env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_else(|| "antumbra.exe".into());
        let mut close = false;
        let mut open_tools = false;
        egui::Window::new("内部调试 · 启动")
            .anchor(Align2::CENTER_CENTER, egui::vec2(0.0, -20.0))
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_width(440.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new((self.brand_icon.id(), egui::vec2(38.0, 38.0)))
                            .corner_radius(8),
                    );
                    internal_badge(ui, "内部调试");
                    ui.label(
                        RichText::new(format!("{program}「内部调试」"))
                            .color(pal().text)
                            .strong()
                            .size(12.0),
                    );
                });
                ui.label(
                    RichText::new("Dfrisc俱乐部 · 科技工作团")
                        .color(pal().muted)
                        .size(9.0),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("操作员：{}", auth.user))
                        .color(pal().text)
                        .size(11.0),
                );
                ui.label(
                    RichText::new("Authorization 校验通过，内部调试工具已启用。")
                        .color(pal().muted)
                        .size(10.5),
                );
                ui.label(
                    RichText::new("本次会话的操作会追加写入 audit.log。")
                        .color(pal().muted)
                        .size(10.5),
                );
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("进入工作台")
                                    .color(pal().on_accent),
                            )
                            .fill(pal().accent)
                            .corner_radius(egui::CornerRadius::same(5)),
                        )
                        .clicked()
                    {
                        close = true;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("内部调试工具")
                                    .color(pal().text),
                            )
                            .fill(pal().panel)
                            .stroke(egui::Stroke::new(1.0, pal().accent))
                            .corner_radius(egui::CornerRadius::same(5)),
                        )
                        .clicked()
                    {
                        open_tools = true;
                    }
                });
            });
        if open_tools {
            self.show_debug_splash = false;
            self.open_debug_tools();
        }
        if close {
            self.show_debug_splash = false;
        }
    }

    fn open_debug_tools(&mut self) {
        self.show_debug_splash = false;
        self.show_debug_tools = true;
        if self.debug_examples.is_empty() {
            self.refresh_debug_examples();
        }
        if let Some(auth) = &self.debug {
            auth.audit("打开 内部调试工具");
        }
    }

    fn refresh_debug_examples(&mut self) {
        // 示例扫描只针对用户工程自己的 examples/，工具链示例不进入产品目录。
        let dir = self.root.join("examples");
        let mut files = Vec::new();
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pnb"))
                {
                    files.push(path);
                }
            }
        }
        files.sort_by(|a, b| {
            a.file_name()
                .unwrap_or_default()
                .cmp(b.file_name().unwrap_or_default())
        });
        self.debug_examples = files;
        self.debug_sel = self.debug_sel.min(self.debug_examples.len().saturating_sub(1));
        self.status = format!("内部调试：{} 个示例", self.debug_examples.len());
    }

    fn open_audit_log(&mut self) {
        let Some(auth) = &self.debug else {
            return;
        };
        auth.audit("打开 audit.log");
        let path = auth.audit_path().to_path_buf();
        #[cfg(windows)]
        {
            let _ = Command::new("notepad.exe").arg(path).spawn();
        }
        #[cfg(not(windows))]
        {
            let _ = path;
        }
    }

    fn start_debug_example(&mut self, kind: JobKind) {
        if self.busy {
            self.status = "已有任务在进行".into();
            return;
        }
        let Some(path) = self.debug_examples.get(self.debug_sel).cloned() else {
            self.status = "请先选择一个示例".into();
            return;
        };
        if let Some(auth) = &self.debug {
            auth.audit(&format!(
                "{} 示例 {}",
                kind.label(),
                rel_path(&self.root, &path)
            ));
        }
        let root = self.root.clone();
        let compiler = self.compiler.clone();
        let tx = self.tx.clone();
        let mut args = vec![kind.verb().to_string(), path.display().to_string()];
        if kind == JobKind::Run {
            args.push("--allow-unsafe".into());
        }
        self.output.clear();
        self.output_ok = true;
        self.diagnostics.clear();
        self.show_output = true;
        self.busy = true;
        self.job = Some(kind);
        self.status = format!("内部调试：{}示例...", kind.label());
        thread::spawn(move || {
            let mut cmd = Command::new(&compiler);
            cmd.current_dir(&root);
            cmd.args(&args);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let (ok, output) = match cmd.output() {
                Ok(out) => {
                    let mut text = String::new();
                    if !out.stdout.is_empty() {
                        text.push_str(&String::from_utf8_lossy(&out.stdout));
                    }
                    if !out.stderr.is_empty() {
                        if !text.is_empty() && !text.ends_with('\n') {
                            text.push('\n');
                        }
                        text.push_str(&String::from_utf8_lossy(&out.stderr));
                    }
                    (out.status.success(), text)
                }
                Err(e) => (false, format!("无法启动 pnb.exe：{e}")),
            };
            let _ = tx.send(JobResult {
                kind,
                ok,
                output,
                silent: false,
                krait: false,
                spawn_failed: false,
            });
        });
    }

    fn test_note(&mut self, message: impl Into<String>) {
        let elapsed = self.test_last_action.elapsed().as_secs_f32();
        self.test_log.push(format!("[{elapsed:06.2}s] {}", message.into()));
        if self.test_log.len() > 240 {
            self.test_log.drain(0..self.test_log.len() - 240);
        }
    }

    /// 每帧采样一次，压力测试期间持续请求重绘。
    fn frame_tick(&mut self, ctx: &egui::Context) {
        if self.frame_mon.sample() {
            ctx.request_repaint();
        }
    }

    /// 只检查 IDE 自身：文档索引、游标、诊断、配色、布局、字体、进程状态。
    fn run_selfcheck(&mut self, ctx: &egui::Context) {
        use ide_probe::{CheckRow, Level};

        let mut rows: Vec<CheckRow> = Vec::new();
        let len = self.documents.len();

        let index_ok = len == 0 || self.active < len;
        rows.push(CheckRow::new(
            "文档索引",
            if index_ok { Level::Pass } else { Level::Fail },
            format!("active={} · 已打开 {}", self.active, len),
        ));

        let mut bad_cursor = 0usize;
        for doc in &self.documents {
            let lines = doc.code.lines().count().max(1);
            if doc.cursor_line == 0 || doc.cursor_line > lines || doc.cursor_col == 0 {
                bad_cursor += 1;
            }
        }
        rows.push(CheckRow::new(
            "游标边界",
            if bad_cursor == 0 { Level::Pass } else { Level::Fail },
            format!("{bad_cursor} 个文档的行列越界"),
        ));

        let mut seen = HashSet::new();
        let mut duplicated = 0usize;
        for doc in &self.documents {
            if let Some(path) = &doc.path {
                let key = path.to_string_lossy().to_lowercase();
                if !seen.insert(key) {
                    duplicated += 1;
                }
            }
        }
        rows.push(CheckRow::new(
            "文档唯一",
            if duplicated == 0 { Level::Pass } else { Level::Warn },
            format!("{duplicated} 个重复路径"),
        ));

        let bad_diag = self
            .diagnostics
            .iter()
            .filter(|d| d.line == 0 || d.message.trim().is_empty())
            .count();
        rows.push(CheckRow::new(
            "诊断完整",
            if bad_diag == 0 { Level::Pass } else { Level::Fail },
            format!("{} 条诊断 · {bad_diag} 条缺行号或正文", self.diagnostics.len()),
        ));

        let font_ok = (9.0..=28.0).contains(&self.font_size);
        rows.push(CheckRow::new(
            "字号范围",
            if font_ok { Level::Pass } else { Level::Warn },
            format!("{:.1} pt", self.font_size),
        ));

        rows.push(CheckRow::new(
            "编译器路径",
            if self.compiler.is_file() { Level::Pass } else { Level::Warn },
            self.compiler.display().to_string(),
        ));

        let (config_level, config_detail) = match self.workspace.penumbra() {
            None => (Level::Pass, "未打开项目".to_string()),
            Some(p) => {
                let known = p
                    .config_names()
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&self.config));
                (
                    if known { Level::Pass } else { Level::Fail },
                    format!("配置 {} · 项目 {}", self.config, p.name),
                )
            }
        };
        rows.push(CheckRow::new("项目配置", config_level, config_detail));

        let c = pal();
        let text_ratio = ide_probe::contrast_ratio(rgb_of(c.text), rgb_of(c.bg));
        let muted_ratio = ide_probe::contrast_ratio(rgb_of(c.muted), rgb_of(c.bg));
        let accent_ratio = ide_probe::contrast_ratio(rgb_of(c.on_accent), rgb_of(c.accent));
        let contrast_level = if text_ratio < 4.5 || accent_ratio < 3.0 {
            Level::Fail
        } else if muted_ratio < 3.0 {
            Level::Warn
        } else {
            Level::Pass
        };
        rows.push(CheckRow::new(
            "配色对比度",
            contrast_level,
            format!(
                "text/bg {text_ratio:.2}:1 · muted/bg {muted_ratio:.2}:1 · on-accent {accent_ratio:.2}:1"
            ),
        ));

        let rect = ctx.content_rect();
        let layout_level = if rect.width() < 1024.0 || rect.height() < 640.0 {
            Level::Warn
        } else {
            Level::Pass
        };
        rows.push(CheckRow::new(
            "布局预算",
            layout_level,
            format!("{:.0} × {:.0} @ {:.2}x", rect.width(), rect.height(), ctx.pixels_per_point()),
        ));

        let out_len = self.output.len();
        rows.push(CheckRow::new(
            "输出缓冲",
            if out_len > 4 * 1024 * 1024 { Level::Warn } else { Level::Pass },
            format!("{out_len} 字节 · {} 行", self.output.lines().count()),
        ));

        let (audit_level, audit_detail) = match &self.debug {
            Some(auth) if auth.auth_path().is_file() => {
                (Level::Pass, auth.auth_path().display().to_string())
            }
            Some(auth) => (
                Level::Fail,
                format!("Authorization 缺失：{}", auth.auth_path().display()),
            ),
            None => (Level::Fail, "没有调试会话".to_string()),
        };
        rows.push(CheckRow::new("审计入口", audit_level, audit_detail));

        let session_ok = !(self.pending_debug && self.debug_session.is_some());
        rows.push(CheckRow::new(
            "调试会话",
            if session_ok { Level::Pass } else { Level::Warn },
            format!(
                "pending={} · session={}",
                self.pending_debug,
                self.debug_session.is_some()
            ),
        ));

        let style = ctx.style_of(if self.theme.is_dark() {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        let styles = &style.text_styles;
        let style_ok = styles.contains_key(&egui::TextStyle::Body)
            && styles.contains_key(&egui::TextStyle::Monospace);
        rows.push(CheckRow::new(
            "字体样式",
            if style_ok { Level::Pass } else { Level::Fail },
            format!("{} 项文本样式", styles.len()),
        ));

        let (pass, warn, fail) = (
            rows.iter().filter(|r| r.level == Level::Pass).count(),
            rows.iter().filter(|r| r.level == Level::Warn).count(),
            rows.iter().filter(|r| r.level == Level::Fail).count(),
        );
        self.selfcheck = Some(SelfCheckReport {
            at: test_mode::utc_now(),
            rows,
        });
        if let Some(auth) = &self.debug {
            auth.audit(&format!("自检 结构自检 pass={pass} warn={warn} fail={fail}"));
        }
        self.test_note(format!("SELFTEST pass={pass} warn={warn} fail={fail}"));
    }

    /// 把自检结果与运行态写成一页纯文本，便于贴回问题记录。
    fn selfcheck_text(&self, ctx: &egui::Context) -> String {
        let fp = ide_probe::footprint();
        let rect = ctx.content_rect();
        let mut out = String::new();
        out.push_str("ANTUMBRA STUDIO // IDE SELF-CHECK\n");
        out.push_str(&format!(
            "at={}\nroot={}\nscreen={:.0}x{:.0} dpi={:.2} font={:.1}\n",
            self.selfcheck.as_ref().map(|r| r.at.as_str()).unwrap_or("-"),
            self.root.display(),
            rect.width(),
            rect.height(),
            ctx.pixels_per_point(),
            self.font_size,
        ));
        out.push_str(&format!(
            "frames={} avg={:.2}ms p95={:.2}ms max={:.2}ms jank={}\n",
            self.frame_mon.total(),
            self.frame_mon.avg(),
            self.frame_mon.p95(),
            self.frame_mon.max(),
            self.frame_mon.jank(),
        ));
        out.push_str(&format!(
            "process ws={:.1}MB peak={:.1}MB handles={} gdi={} user={}\n",
            fp.working_set as f64 / 1_048_576.0,
            fp.peak_working_set as f64 / 1_048_576.0,
            fp.handles,
            fp.gdi,
            fp.user,
        ));
        out.push_str(&format!(
            "docs={} files={} diagnostics={} output={}B\n",
            self.documents.len(),
            self.files.len(),
            self.diagnostics.len(),
            self.output.len(),
        ));
        match &self.selfcheck {
            None => out.push_str("checks=（未运行）\n"),
            Some(report) => {
                let (pass, warn, fail) = report.counts();
                out.push_str(&format!("checks: {pass} pass / {warn} warn / {fail} fail\n"));
                for row in &report.rows {
                    out.push_str(&format!(
                        "[{}] {:<10} {}\n",
                        row.level.tag(),
                        row.name,
                        row.detail
                    ));
                }
            }
        }
        out
    }

    fn write_selfcheck(&mut self, ctx: &egui::Context) {
        let body = self.selfcheck_text(ctx);
        let path = self.root.join(".testmode_selfcheck.txt");
        match fs::write(&path, body) {
            Ok(()) => {
                self.test_note(format!("REPORT {}", path.display()));
                if let Some(auth) = &self.debug {
                    auth.audit("自检 导出报告");
                }
            }
            Err(err) => self.test_note(format!("ERR 报告写入失败：{err}")),
        }
    }

    /// 布局网格：只画在 IDE 窗口上，用来核对分栏、留白与 DPI。
    fn layout_overlay(&self, ctx: &egui::Context) {
        if !self.show_layout_overlay || self.debug.is_none() {
            return;
        }
        let rect = ctx.content_rect();
        let painter = ctx.debug_painter();
        let minor = egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(124, 255, 178, 20));
        let mut x = rect.left();
        while x <= rect.right() {
            painter.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
                minor,
            );
            x += 16.0;
        }
        let mut y = rect.top();
        while y <= rect.bottom() {
            painter.line_segment(
                [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                minor,
            );
            y += 16.0;
        }
        let frame = Color32::from_rgba_unmultiplied(255, 77, 77, 190);
        painter.rect_stroke(
            rect.shrink(0.5),
            0,
            egui::Stroke::new(1.5, frame),
            egui::StrokeKind::Inside,
        );
        painter.rect_stroke(
            rect.shrink(24.0),
            0,
            egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 193, 94, 120)),
            egui::StrokeKind::Inside,
        );
        let center = rect.center();
        painter.line_segment(
            [
                egui::pos2(center.x, rect.top()),
                egui::pos2(center.x, rect.bottom()),
            ],
            egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 77, 77, 90)),
        );
        painter.line_segment(
            [
                egui::pos2(rect.left(), center.y),
                egui::pos2(rect.right(), center.y),
            ],
            egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 77, 77, 90)),
        );
        painter.text(
            rect.left_top() + egui::vec2(8.0, 5.0),
            Align2::LEFT_TOP,
            format!(
                "LAYOUT {:.0} × {:.0} @ {:.2}x · font {:.1} · panels {}",
                rect.width(),
                rect.height(),
                ctx.pixels_per_point(),
                self.font_size,
                self.documents.len()
            ),
            FontId::monospace(9.5),
            Color32::from_rgb(207, 216, 228),
        );
        if let Some(pointer) = ctx.input(|i| i.pointer.hover_pos()) {
            painter.circle_stroke(
                pointer,
                7.0,
                egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(124, 255, 178, 160)),
            );
            painter.text(
                pointer + egui::vec2(11.0, 9.0),
                Align2::LEFT_TOP,
                format!("{:.0},{:.0}", pointer.x, pointer.y),
                FontId::monospace(8.5),
                Color32::from_rgb(124, 255, 178),
            );
        }
    }

    /// TestMode 专用全屏内部台。刻意不复用普通工作台的三栏样式：
    /// 近黑底、红色内部标识、绿色终端输出、细线边框与更大的信息密度。
    fn test_deck(&mut self, ctx: &egui::Context) {
        let Some(auth) = &self.debug else {
            self.show_test_deck = false;
            return;
        };
        let screen = ctx.content_rect();
        let user = auth.user.clone();
        let role = auth.role.clone();
        let session = auth.session.clone();
        let permissions = auth.permissions.clone();
        let permission_text = auth.permission_line();
        let can_grant = auth.can("perm.grant");
        let can_snapshot = auth.can("ide.snapshot");
        let audit_tail = auth.audit_tail(14);
        let auth_path = auth.auth_path().display().to_string();
        let audit_path = auth.audit_path().display().to_string();

        let bg = Color32::from_rgb(5, 7, 10);
        let panel = Color32::from_rgb(10, 13, 18);
        let panel_alt = Color32::from_rgb(14, 19, 26);
        let line = Color32::from_rgb(34, 42, 54);
        let red = Color32::from_rgb(255, 77, 77);
        let green = Color32::from_rgb(124, 255, 178);
        let amber = Color32::from_rgb(255, 193, 94);
        let dim = Color32::from_rgb(105, 116, 132);
        let text = Color32::from_rgb(207, 216, 228);

        let mut action: Option<&'static str> = None;
        let mut grant: Option<String> = None;

        egui::Area::new(egui::Id::unique("testmode_deck"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                ui.set_min_size(screen.size());
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 0.0, bg);
                // 细扫描线，只作为“内部台”的材质，不承载信息。
                let mut y = rect.top();
                while y < rect.bottom() {
                    ui.painter().line_segment(
                        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
                        egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(34, 42, 54, 80)),
                    );
                    y += 4.0;
                }
                ui.add_space(14.0);
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("TESTMODE // INTERNAL DECK")
                            .monospace()
                            .strong()
                            .size(18.0)
                            .color(red),
                    );
                    ui.label(RichText::new("·").color(dim));
                    ui.label(
                        RichText::new(format!("{user} / {role}"))
                            .monospace()
                            .size(12.0)
                            .color(text),
                    );
                    ui.label(RichText::new("·").color(dim));
                    ui.label(
                        RichText::new(session.clone())
                            .monospace()
                            .size(10.0)
                            .color(amber),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new("进入工作台").monospace().color(text),
                                )
                                .fill(panel_alt)
                                .stroke(egui::Stroke::new(1.0, line))
                                .corner_radius(0.0),
                            )
                            .clicked()
                        {
                            action = Some("workbench");
                        }
                        if ui
                            .add_enabled(
                                can_snapshot,
                                egui::Button::new(
                                    RichText::new("导出快照").monospace().color(text),
                                )
                                .fill(panel_alt)
                                .stroke(egui::Stroke::new(1.0, line))
                                .corner_radius(0.0),
                            )
                            .on_hover_text("把当前 IDE 状态写入项目根目录的 .testmode_snapshot.txt")
                            .on_disabled_hover_text("需要权限 ide.snapshot")
                            .clicked()
                        {
                            action = Some("snapshot");
                        }
                    });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("SCOPE / 只看 IDE 自身：渲染节奏、进程占用、布局、配色与内部状态；不编译、不运行被编辑的代码")
                            .monospace()
                            .size(8.5)
                            .color(dim),
                    );
                });
                ui.add_space(6.0);
                ui.painter().line_segment(
                    [
                        egui::pos2(rect.left() + 18.0, ui.cursor().top()),
                        egui::pos2(rect.right() - 18.0, ui.cursor().top()),
                    ],
                    egui::Stroke::new(1.0, red),
                );
                ui.add_space(8.0);

                let main_height = (ui.available_height() - 190.0).max(260.0);
                ui.horizontal_top(|ui| {
                    ui.add_space(18.0);
                    ui.vertical(|ui| {
                        ui.set_width(292.0);
                        ui.set_height(main_height);
                        egui::Frame::NONE
                            .fill(panel)
                            .stroke(egui::Stroke::new(1.0, line))
                            .corner_radius(0.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("SESSION / 身份")
                                        .monospace()
                                        .strong()
                                        .size(11.0)
                                        .color(red),
                                );
                                ui.add_space(6.0);
                                self.deck_kv(ui, "USER", &user, text, dim);
                                self.deck_kv(ui, "ROLE", &role, text, amber);
                                self.deck_kv(ui, "SESSION", &session, text, amber);
                                self.deck_kv(ui, "PERMS", &permission_text, text, dim);
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("AUTHORIZATION")
                                        .monospace()
                                        .size(9.0)
                                        .color(dim),
                                );
                                ui.label(
                                    RichText::new(&auth_path)
                                        .monospace()
                                        .size(9.0)
                                        .color(dim),
                                );
                                ui.add_space(10.0);
                                ui.separator();
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("RUNTIME / 运行态")
                                        .monospace()
                                        .strong()
                                        .size(11.0)
                                        .color(red),
                                );
                                self.deck_kv(ui, "DOC", &format!("{} 个文档", self.documents.len()), text, dim);
                                self.deck_kv(ui, "ACTIVE", &self.active_doc_label(), text, dim);
                                self.deck_kv(ui, "JOB", &format!("{:?}", self.job), text, amber);
                                self.deck_kv(ui, "BUSY", if self.busy { "TRUE" } else { "FALSE" }, text, if self.busy { amber } else { green });
                                self.deck_kv(ui, "DIAG", &format!("{} 错误 / {} 警告", self.diagnostics.iter().filter(|d| d.error).count(), self.diagnostics.iter().filter(|d| !d.error).count()), text, dim);
                                self.deck_kv(ui, "THEME", if self.theme.is_dark() { "深海" } else { "银砂" }, text, dim);
                                // 后端切换只在这一页出现：普通工作台永远只读。
                                let mut deck_backend = self.backend;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(format!("{:<8}", "BACKEND")).monospace().size(9.0).color(dim));
                                    ui.selectable_value(
                                        &mut deck_backend,
                                        Backend::Vm,
                                        RichText::new("VM").monospace().size(9.5).color(green),
                                    );
                                    ui.selectable_value(
                                        &mut deck_backend,
                                        Backend::Native,
                                        RichText::new("ASM").monospace().size(9.5).color(amber),
                                    );
                                });
                                if deck_backend != self.backend {
                                    self.backend = deck_backend;
                                    self.test_note(format!("BACKEND → {}", self.backend.label()));
                                }
                                self.deck_kv(ui, "DT", &format!("{:.2} ms", ctx.input(|i| i.stable_dt) * 1000.0), text, dim);
                                self.deck_kv(ui, "DPP", &format!("{:.2}", ctx.pixels_per_point()), text, dim);
                            });
                    });

                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.set_width((screen.width() - 292.0 - 330.0 - 80.0).max(380.0));
                        ui.set_height(main_height);
                        egui::Frame::NONE
                            .fill(panel)
                            .stroke(egui::Stroke::new(1.0, line))
                            .corner_radius(0.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                let section = |ui: &mut egui::Ui, title: &str| {
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(title)
                                            .monospace()
                                            .strong()
                                            .size(10.5)
                                            .color(red),
                                    );
                                    ui.add_space(3.0);
                                };
                                ScrollArea::vertical()
                                    .id_salt("testmode_middle")
                                    .auto_shrink([false, false])
                                    .max_height(main_height - 22.0)
                                    .show(ui, |ui| {
                                        section(ui, "FRAME / 渲染循环");
                                        ui.horizontal_wrapped(|ui| {
                                            self.deck_stat(ui, "FPS", &format!("{:.0}", self.frame_mon.fps()), green, panel_alt);
                                            self.deck_stat(ui, "AVG", &format!("{:.2}", self.frame_mon.avg()), green, panel_alt);
                                            self.deck_stat(ui, "P95", &format!("{:.2}", self.frame_mon.p95()), amber, panel_alt);
                                            self.deck_stat(ui, "MAX", &format!("{:.2}", self.frame_mon.max()), red, panel_alt);
                                        });
                                        ui.add_space(4.0);
                                        self.deck_kv(ui, "PASSES", &format!("{}", self.frame_mon.total()), text, dim);
                                        self.deck_kv(
                                            ui,
                                            "JANK",
                                            &format!("{} 帧 > 33 ms", self.frame_mon.jank()),
                                            text,
                                            if self.frame_mon.jank() > 0 { amber } else { green },
                                        );
                                        self.deck_kv(
                                            ui,
                                            "STRESS",
                                            self.frame_mon.stress_text().unwrap_or("未运行"),
                                            text,
                                            if self.frame_mon.stress_running() { amber } else { dim },
                                        );
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if self.deck_command(ui, "压力 120 帧", "ide.stress", green) {
                                                action = Some("stress");
                                            }
                                            let overlay_label = if self.show_layout_overlay {
                                                "关闭布局网格"
                                            } else {
                                                "开启布局网格"
                                            };
                                            if self.deck_command(ui, overlay_label, "ide.overlay", amber) {
                                                action = Some("overlay");
                                            }
                                        });

                                        section(ui, "PROCESS / 进程占用");
                                        let fp = ide_probe::footprint();
                                        self.deck_kv(
                                            ui,
                                            "WS",
                                            &format!("{:.1} MB", fp.working_set as f64 / 1_048_576.0),
                                            text,
                                            dim,
                                        );
                                        self.deck_kv(
                                            ui,
                                            "PEAK",
                                            &format!("{:.1} MB", fp.peak_working_set as f64 / 1_048_576.0),
                                            text,
                                            dim,
                                        );
                                        self.deck_kv(ui, "HANDLES", &format!("{}", fp.handles), text, dim);
                                        self.deck_kv(
                                            ui,
                                            "GDI",
                                            &format!("{}", fp.gdi),
                                            text,
                                            if fp.gdi > 8000 { red } else { dim },
                                        );
                                        self.deck_kv(
                                            ui,
                                            "USER",
                                            &format!("{}", fp.user),
                                            text,
                                            if fp.user > 8000 { red } else { dim },
                                        );

                                        section(ui, "LAYOUT / 布局与字体");
                                        self.deck_kv(
                                            ui,
                                            "SCREEN",
                                            &format!("{:.0} × {:.0}", screen.width(), screen.height()),
                                            text,
                                            dim,
                                        );
                                        self.deck_kv(
                                            ui,
                                            "DPI",
                                            &format!("{:.2}x", ctx.pixels_per_point()),
                                            text,
                                            dim,
                                        );
                                        self.deck_kv(ui, "FONT", &format!("{:.1} pt", self.font_size), text, dim);
                                        let style = ctx.style_of(if self.theme.is_dark() {
                                            egui::Theme::Dark
                                        } else {
                                            egui::Theme::Light
                                        });
                                        let styles = &style.text_styles;
                                        let mut style_line = String::new();
                                        for key in [
                                            egui::TextStyle::Body,
                                            egui::TextStyle::Button,
                                            egui::TextStyle::Small,
                                            egui::TextStyle::Monospace,
                                        ] {
                                            if let Some(font) = styles.get(&key) {
                                                style_line.push_str(&format!("{:?} {:.1}  ", key, font.size));
                                            }
                                        }
                                        self.deck_kv(ui, "STYLES", style_line.trim(), text, dim);

                                        section(ui, "PALETTE / 对比度");
                                        let c = pal();
                                        let text_ratio = ide_probe::contrast_ratio(rgb_of(c.text), rgb_of(c.bg));
                                        let muted_ratio = ide_probe::contrast_ratio(rgb_of(c.muted), rgb_of(c.bg));
                                        let accent_ratio = ide_probe::contrast_ratio(rgb_of(c.on_accent), rgb_of(c.accent));
                                        self.deck_kv(ui, "TEXT/BG", &format!("{text_ratio:.2}:1"), text, if text_ratio < 4.5 { red } else { green });
                                        self.deck_kv(ui, "MUTED/BG", &format!("{muted_ratio:.2}:1"), text, if muted_ratio < 3.0 { amber } else { green });
                                        self.deck_kv(ui, "ON/ACCENT", &format!("{accent_ratio:.2}:1"), text, if accent_ratio < 3.0 { red } else { green });

                                        section(ui, "INVARIANTS / 结构自检");
                                        match &self.selfcheck {
                                            None => {
                                                ui.label(
                                                    RichText::new("尚未运行：只检查 IDE 自身，不编译也不运行被编辑的代码。")
                                                        .monospace()
                                                        .size(8.5)
                                                        .color(dim),
                                                );
                                            }
                                            Some(report) => {
                                                let (pass, warn, fail) = report.counts();
                                                self.deck_kv(ui, "RUN", &report.at, text, dim);
                                                self.deck_kv(
                                                    ui,
                                                    "SUM",
                                                    &format!("{pass} 通过 · {warn} 提醒 · {fail} 失败"),
                                                    text,
                                                    if fail > 0 { red } else if warn > 0 { amber } else { green },
                                                );
                                                for row in &report.rows {
                                                    let color = match row.level {
                                                        ide_probe::Level::Pass => green,
                                                        ide_probe::Level::Warn => amber,
                                                        ide_probe::Level::Fail => red,
                                                    };
                                                    ui.horizontal_wrapped(|ui| {
                                                        ui.label(RichText::new(row.level.tag()).monospace().size(8.5).color(color));
                                                        ui.label(RichText::new(row.name).monospace().size(9.0).color(text));
                                                        ui.label(RichText::new(&row.detail).monospace().size(8.5).color(dim));
                                                    });
                                                }
                                            }
                                        }
                                        ui.add_space(4.0);
                                        ui.horizontal_wrapped(|ui| {
                                            if self.deck_command(ui, "运行结构自检", "ide.selftest", green) {
                                                action = Some("selftest");
                                            }
                                            if self.deck_command(ui, "导出报告", "ide.selftest", green) {
                                                action = Some("report");
                                            }
                                            if self.deck_command(ui, "复制报告", "ide.selftest", green) {
                                                action = Some("copyreport");
                                            }
                                        });

                                        section(ui, "COMMAND BUS / 内部命令");
                                        ui.horizontal_wrapped(|ui| {
                                            if self.deck_command(ui, "刷新工程树", "ide.inspect", green) {
                                                action = Some("refresh");
                                            }
                                            if self.deck_command(ui, "重载项目", "ide.reload", green) {
                                                action = Some("reload");
                                            }
                                            if self.deck_command(ui, "读取审计", "audit.read", green) {
                                                action = Some("audit");
                                            }
                                            if self.deck_command(ui, "翻转主题", "theme.force", amber) {
                                                action = Some("theme");
                                            }
                                        });

                                        section(ui, "PERMISSION MATRIX / 权限矩阵");
                                        for permission in [
                                            "debug",
                                            "ide.inspect",
                                            "ide.snapshot",
                                            "ide.reload",
                                            "ide.selftest",
                                            "ide.stress",
                                            "ide.overlay",
                                            "audit.read",
                                            "perm.grant",
                                            "theme.force",
                                        ] {
                                            let allowed = permissions.iter().any(|p| p == permission) || role.eq_ignore_ascii_case("architect");
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(if allowed { "●" } else { "○" })
                                                        .monospace()
                                                        .color(if allowed { green } else { dim }),
                                                );
                                                ui.label(
                                                    RichText::new(permission)
                                                        .monospace()
                                                        .size(9.0)
                                                        .color(if allowed { text } else { dim }),
                                                );
                                                if !allowed && can_grant
                                                    && ui
                                                        .add(
                                                            egui::Button::new(RichText::new("+ 授予").monospace().size(8.5).color(amber))
                                                                .fill(panel_alt)
                                                                .stroke(egui::Stroke::new(1.0, line))
                                                                .corner_radius(0.0),
                                                        )
                                                        .clicked()
                                                    {
                                                        grant = Some(permission.to_string());
                                                    }
                                            });
                                        }
                                    });
                            });
                    });

                    ui.add_space(12.0);
                    ui.vertical(|ui| {
                        ui.set_width(318.0);
                        ui.set_height(main_height);
                        egui::Frame::NONE
                            .fill(panel)
                            .stroke(egui::Stroke::new(1.0, line))
                            .corner_radius(0.0)
                            .inner_margin(12.0)
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new("AUDIT TAIL / 审计尾部")
                                        .monospace()
                                        .strong()
                                        .size(11.0)
                                        .color(red),
                                );
                                ui.add_space(5.0);
                                ui.label(
                                    RichText::new(&audit_path)
                                        .monospace()
                                        .size(8.5)
                                        .color(dim),
                                );
                                ui.add_space(5.0);
                                egui::Frame::NONE
                                    .fill(Color32::from_rgb(4, 6, 9))
                                    .stroke(egui::Stroke::new(1.0, line))
                                    .inner_margin(8.0)
                                    .show(ui, |ui| {
                                        ScrollArea::vertical()
                                            .id_salt("testmode_audit_tail")
                                            .max_height(main_height - 120.0)
                                            .show(ui, |ui| {
                                                if audit_tail.is_empty() {
                                                    ui.label(RichText::new("（无审计记录）").monospace().size(9.0).color(dim));
                                                }
                                                for entry in &audit_tail {
                                                    ui.label(
                                                        RichText::new(entry)
                                                            .monospace()
                                                            .size(8.5)
                                                            .color(green),
                                                    );
                                                }
                                            });
                                    });
                            });
                    });
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.add_space(18.0);
                    ui.label(
                        RichText::new("TERMINAL / 内部台事件")
                            .monospace()
                            .strong()
                            .size(10.0)
                            .color(red),
                    );
                    ui.label(RichText::new("· 最近 240 条 · 只写入本会话").monospace().size(8.5).color(dim));
                });
                ui.add_space(3.0);
                egui::Frame::NONE
                    .fill(Color32::from_rgb(3, 5, 7))
                    .stroke(egui::Stroke::new(1.0, line))
                    .inner_margin(9.0)
                    .show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("testmode_terminal")
                            .stick_to_bottom(true)
                            .max_height(118.0)
                            .show(ui, |ui| {
                                for entry in &self.test_log {
                                    ui.label(
                                        RichText::new(entry)
                                            .monospace()
                                            .size(9.5)
                                            .color(if entry.contains("ERR") { red } else { green }),
                                    );
                                }
                            });
                    });
                ui.add_space(8.0);
            });

        if let Some(permission) = grant {
            if let Some(auth) = &mut self.debug {
                match auth.grant(&permission) {
                    Ok(()) => self.test_note(format!("GRANT {permission}")),
                    Err(err) => self.test_note(format!("ERR {err}")),
                }
            }
        }
        match action {
            Some("workbench") => {
                self.show_test_deck = false;
                // 离开内部台就不再允许原生后端；工程里写过 native 也在这里回落。
                self.enforce_backend();
                self.test_note("切换普通工作台");
            }
            Some("selftest") => {
                self.run_selfcheck(ctx);
            }
            Some("report") => {
                self.write_selfcheck(ctx);
            }
            Some("copyreport") => {
                let body = self.selfcheck_text(ctx);
                ctx.copy_text(body);
                self.test_note("复制自检报告到剪贴板");
            }
            Some("stress") => {
                self.frame_mon.begin_stress(120);
                ctx.request_repaint();
                self.test_note("STRESS 120 帧");
            }
            Some("overlay") => {
                self.show_layout_overlay = !self.show_layout_overlay;
                let state = if self.show_layout_overlay { "ON" } else { "OFF" };
                self.test_note(format!("布局网格 {state}"));
                ctx.request_repaint();
            }
            Some("refresh") => {
                self.refresh_files();
                self.test_note("刷新工程树");
            }
            Some("reload") => {
                if let Some(path) = self.project_path() {
                    self.request_project(path);
                    self.test_note("重载项目配置");
                } else {
                    self.test_note("ERR 当前没有 .pnbproj");
                }
            }
            Some("audit") => {
                self.open_audit_log();
                self.test_note("读取 audit.log");
            }
            Some("theme") => {
                let next = self.theme.next();
                self.set_theme(ctx, next);
                self.test_note(format!("THEME → {}", next.label()));
            }
            Some("snapshot") => {
                let path = self.root.join(".testmode_snapshot.txt");
                let fp = ide_probe::footprint();
                let checks = self
                    .selfcheck
                    .as_ref()
                    .map(|report| {
                        let (pass, warn, fail) = report.counts();
                        format!("{pass}/{warn}/{fail}")
                    })
                    .unwrap_or_else(|| "-".into());
                let body = format!(
                    "TestMode snapshot\nuser={}\nrole={}\nsession={}\nroot={}\nactive={}\ndocs={}\nfiles={}\nrows={}\ndiagnostics={}\nbusy={}\njob={:?}\nbackend={}\ntheme={}\ncompiler={}\nstatus={}\nframes={}\nframe_avg={:.2}\nframe_p95={:.2}\nframe_max={:.2}\njank={}\nworking_set={}\npeak_working_set={}\nhandles={}\ngdi={}\nuser_objects={}\nchecks={}\n",
                    user,
                    role,
                    session,
                    self.root.display(),
                    self.active_doc_label(),
                    self.documents.len(),
                    self.files.len(),
                    self.output.lines().count(),
                    self.diagnostics.len(),
                    self.busy,
                    self.job,
                    self.backend.label(),
                    if self.theme.is_dark() { "deep-sea" } else { "silver-sand" },
                    self.compiler.display(),
                    self.status,
                    self.frame_mon.total(),
                    self.frame_mon.avg(),
                    self.frame_mon.p95(),
                    self.frame_mon.max(),
                    self.frame_mon.jank(),
                    fp.working_set,
                    fp.peak_working_set,
                    fp.handles,
                    fp.gdi,
                    fp.user,
                    checks,
                );
                match fs::write(&path, body) {
                    Ok(()) => self.test_note(format!("SNAPSHOT {}", path.display())),
                    Err(err) => self.test_note(format!("ERR 快照写入失败：{err}")),
                }
            }
            _ => {}
        }
    }

    fn deck_kv(&self, ui: &mut egui::Ui, key: &str, value: &str, text: Color32, dim: Color32) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{key:<8}")).monospace().size(9.0).color(dim));
            ui.label(RichText::new(value).monospace().size(9.5).color(text));
        });
    }

    fn deck_stat(&self, ui: &mut egui::Ui, label: &str, value: &str, color: Color32, fill: Color32) {
        egui::Frame::NONE
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, color))
            .inner_margin(7.0)
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(label).monospace().size(8.0).color(color));
                    ui.label(RichText::new(value).monospace().strong().size(15.0).color(color));
                });
            });
    }

    fn deck_command(&self, ui: &mut egui::Ui, label: &str, permission: &str, color: Color32) -> bool {
        let allowed = self
            .debug
            .as_ref()
            .map(|a| a.can(permission))
            .unwrap_or(false);
        ui.add_enabled(
            allowed,
            egui::Button::new(RichText::new(label).monospace().size(9.5).color(if allowed { color } else { Color32::from_rgb(70, 78, 90) }))
                .fill(Color32::from_rgb(14, 19, 26))
                .stroke(egui::Stroke::new(1.0, Color32::from_rgb(34, 42, 54)))
                .corner_radius(0.0),
        )
        .on_disabled_hover_text(format!("需要权限 {permission}"))
        .clicked()
    }

    fn active_doc_label(&self) -> String {
        self.documents
            .get(self.active)
            .map(|d| {
                d.path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "未命名".into())
            })
            .unwrap_or_else(|| "（无文档）".into())
    }

    fn debug_tools_window(&mut self, ctx: &egui::Context) {
        if !self.show_debug_tools {
            return;
        }
        if self.debug.is_none() {
            self.show_debug_tools = false;
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::F6)) {
            self.start_debug_example(JobKind::Check);
        }
        if ctx.input(|i| i.key_pressed(Key::F7)) {
            self.start_debug_example(JobKind::Run);
        }
        let Some(auth) = &self.debug else {
            return;
        };
        let user = auth.user.clone();
        let role = auth.role.clone();
        let session = auth.session.clone();
        let permission_text = auth.permission_line();
        let audit_path = auth.audit_path().display().to_string();
        let auth_file = auth.auth_path().display().to_string();
        let examples = self.debug_examples.clone();
        let selected = self.debug_sel;
        let mut choose: Option<usize> = None;
        let mut action: Option<&'static str> = None;
        let mut open_doc = false;
        let mut close = false;
        egui::Window::new("内部调试工具")
            .default_width(560.0)
            .min_width(460.0)
            .resizable(true)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new((self.brand_icon.id(), egui::vec2(24.0, 24.0)))
                            .corner_radius(5),
                    );
                    internal_badge(ui, "高权限");
                    ui.label(
                        RichText::new(format!("操作员：{user}"))
                            .color(pal().text)
                            .strong()
                            .size(11.5),
                    );
                    ui.label(
                        RichText::new(format!("{role} · {session}"))
                            .monospace()
                            .color(pal().amber)
                            .size(9.0),
                    );
                });
                ui.add_space(2.0);
                ui.label(
                    RichText::new(format!("权限：{permission_text}"))
                        .monospace()
                        .color(pal().muted)
                        .size(9.0),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("选择示例后可直接检查/运行，不需要先编辑或打开文档。F6 检查，F7 运行。")
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.add_space(6.0);
                egui::Frame::NONE
                    .fill(pal().editor_bg)
                    .stroke(egui::Stroke::new(1.0, pal().border))
                    .corner_radius(egui::CornerRadius::same(5))
                    .inner_margin(egui::Margin::symmetric(6, 4))
                    .show(ui, |ui| {
                        ScrollArea::vertical()
                            .id_salt("debug_examples")
                            .max_height(240.0)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if examples.is_empty() {
                                    ui.label(
                                        RichText::new("没有找到 dev/examples/*.pnb")
                                            .color(pal().muted)
                                            .size(10.5),
                                    );
                                }
                                for (i, path) in examples.iter().enumerate() {
                                    let label = rel_path(&self.root, path);
                                    if ui
                                        .selectable_label(
                                            i == selected,
                                            RichText::new(label)
                                                .color(if i == selected {
                                                    pal().selection_text
                                                } else {
                                                    pal().text
                                                })
                                                .size(10.5),
                                        )
                                        .clicked()
                                    {
                                        choose = Some(i);
                                    }
                                }
                            });
                    });
                ui.add_space(4.0);
                ui.label(RichText::new(format!("audit.log：{audit_path}"))
                    .color(pal().muted)
                    .size(9.0));
                ui.label(RichText::new(format!("Authorization：{auth_file}"))
                    .color(pal().muted)
                    .size(9.0));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("检查").clicked() {
                        action = Some("check");
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("运行").color(pal().on_accent),
                            )
                            .fill(pal().accent)
                            .corner_radius(egui::CornerRadius::same(5)),
                        )
                        .clicked()
                    {
                        action = Some("run");
                    }
                    if ui.button("打开源码").clicked() {
                        open_doc = true;
                    }
                    if ui.button("刷新列表").clicked() {
                        action = Some("refresh");
                    }
                    if ui.button("审计日志").clicked() {
                        action = Some("audit");
                    }
                });
                ui.add_space(6.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
            });
        if let Some(i) = choose {
            self.debug_sel = i;
        }
        if open_doc {
            if let Some(path) = self.debug_examples.get(self.debug_sel).cloned() {
                if let Some(auth) = &self.debug {
                    auth.audit(&format!("打开源码 {}", rel_path(&self.root, &path)));
                }
                self.open_document(path);
            }
        }
        match action {
            Some("check") => self.start_debug_example(JobKind::Check),
            Some("run") => self.start_debug_example(JobKind::Run),
            Some("refresh") => self.refresh_debug_examples(),
            Some("audit") => self.open_audit_log(),
            _ => {}
        }
        if close {
            self.show_debug_tools = false;
        }
    }

    /// 当前工作区里参与改名的源码文件：Penumbra 工程按 sources 扫，Krait 工程扫工程根，
    /// 纯目录就是打开的目录；工程文件（.pnbproj/.kproj）不参与。
    fn rename_targets(&self) -> Vec<PathBuf> {
        // 直接用文件树里已经扫好的那份（后台线程刚扫过、且已按语言过滤），
        // 不再为了按一下 F2/F12 重新走一遍磁盘。
        let mut all = if self.files.is_empty() {
            scan_project_files(self.workspace.penumbra(), &self.root)
        } else {
            self.files.clone()
        };
        all.retain(|p| ide_rename::is_source_path(p));
        all
    }

    /// F12：转到定义。只看声明位置（`fn`/`def`/`kind`/`space` …），找不到就说清楚。
    fn goto_definition(&mut self) {
        let Some(doc) = self.documents.get(self.active) else {
            self.status = "没有打开的文档".into();
            return;
        };
        let line_start = line_char_index(&doc.code, doc.cursor_line);
        let cursor = line_start + doc.cursor_col.saturating_sub(1);
        let Some(word) = ide_rename::word_at(&doc.code, cursor) else {
            self.status = "光标处没有标识符".into();
            return;
        };
        let targets = self.rename_targets();
        match ide_rename::definitions(&targets, &word) {
            Ok(hits) if !hits.is_empty() => {
                let first = hits[0].clone();
                let where_ = format!(
                    "{}:{}",
                    rel_path(&self.root, &first.path),
                    first.line
                );
                self.jump_to(&first.path.to_string_lossy(), first.line);
                self.status = if hits.len() == 1 {
                    format!("{word} 定义在 {where_}")
                } else {
                    format!("{word} 有 {} 处定义，先跳到 {where_}", hits.len())
                };
            }
            Ok(_) => self.status = format!("工作区里没找到 {word} 的定义"),
            Err(e) => self.status = format!("查找定义失败：{e}"),
        }
    }

    /// Ctrl+Shift+I：格式化文档。Krait 走 `kc fmt`（原地重写后读回），
    /// Penumbra 这边还没有格式化器，就说清楚而不是假装成功。
    fn format_document(&mut self) {
        if self.documents.is_empty() {
            self.status = "没有打开的文档".into();
            return;
        }
        let idx = self.active;
        let Some(path) = self.documents[idx].path.clone() else {
            self.status = "先保存再格式化（未命名文件没有落盘路径）".into();
            return;
        };
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if ext != "krt" {
            self.status = "Penumbra 还没有格式化器；Krait 文件可以 Ctrl+Shift+I".into();
            return;
        }
        if !self.save_doc(idx) {
            return;
        }
        // 测试没有事件循环，落同步路径；界面上交给后台线程，`kc fmt` 不再卡帧。
        if cfg!(test) {
            let result = run_kc_fmt(&self.krait, &self.root, &path);
            self.apply_fmt(FmtResult { path, result });
            return;
        }
        self.status = format!("格式化中... {}", rel_path(&self.root, &path));
        let kc = self.krait.clone();
        let root = self.root.clone();
        let tx = self.fmt_tx.clone();
        let target = path.clone();
        thread::spawn(move || {
            let result = run_kc_fmt(&kc, &root, &target);
            let _ = tx.send(FmtResult {
                path: target,
                result,
            });
        });
    }

    /// 后台格式化结果回到界面线程：只改那个文档，用户这期间换了标签也不串。
    fn poll_fmt(&mut self) {
        while let Ok(done) = self.fmt_rx.try_recv() {
            self.apply_fmt(done);
        }
    }

    fn apply_fmt(&mut self, done: FmtResult) {
        let shown = rel_path(&self.root, &done.path);
        match done.result {
            Ok(text) => {
                // 后台跑的时候用户可能关过标签，下标会移位：按路径重新找这个文档。
                let idx = self
                    .documents
                    .iter()
                    .position(|d| d.path.as_deref() == Some(done.path.as_path()));
                match idx {
                    Some(i) if !self.documents[i].dirty => {
                        self.documents[i].code = text;
                        // `kc fmt` 刚刚改过磁盘，指纹跟着更新，
                        // 不然下一次保存会把“自己格的”当成外部改动。
                        self.documents[i].disk_stamp = file_stamp(&done.path);
                        self.status = format!("已格式化 {shown}");
                    }
                    Some(i) => {
                        // 磁盘上已经格式化过了，但编辑区里还有没保存的改动，不能拿旧文本盖掉。
                        self.documents[i].disk_stamp = file_stamp(&done.path);
                        self.status = format!("已格式化 {shown}（编辑中的改动未覆盖，保存后请再按一次）");
                    }
                    None => {
                        self.status = format!("已格式化 {shown}（文档已关闭，改动留在磁盘上）");
                    }
                }
            }
            Err(reason) => self.status = format!("格式化失败：{reason}"),
        }
    }

    /// F2 的入口：旧名默认取光标处的标识符，取不到就留空让用户手填。
    fn open_rename(&mut self) {
        let Some(doc) = self.documents.get(self.active) else {
            self.status = "没有打开的文档，重命名无从下手".into();
            return;
        };
        let line_start = line_char_index(&doc.code, doc.cursor_line);
        let cursor = line_start + doc.cursor_col.saturating_sub(1);
        let from = ide_rename::word_at(&doc.code, cursor).unwrap_or_default();
        let note = if from.is_empty() {
            "光标处没有标识符：手动填旧名，或把光标放到要改的名字上再按 F2".to_string()
        } else {
            format!("范围：当前工作区 {} 个源文件", self.rename_targets().len())
        };
        self.rename = RenameDialog {
            open: true,
            from,
            to: String::new(),
            focus: true,
            preview: Vec::new(),
            note,
            stale: false,
        };
    }

    fn rename_preview(&mut self) {
        let from = self.rename.from.trim().to_string();
        if !ide_rename::valid_ident(&from) {
            self.rename.note = "旧名不是合法标识符".into();
            return;
        }
        let targets = self.rename_targets();
        match ide_rename::plan(&targets, &from) {
            Ok(hits) => {
                let files = hits
                    .iter()
                    .map(|h| h.path.clone())
                    .collect::<HashSet<_>>()
                    .len();
                self.rename.note =
                    format!("{files} 个文件、{} 处命中（注释与字符串不算）", hits.len());
                self.rename.preview = hits;
                self.rename.stale = false;
            }
            Err(e) => self.rename.note = format!("预览失败：{e}"),
        }
    }

    /// 落盘 + 同步缓冲区。UI 和命令总线共用这一条路径，避免两边行为不一致。
    fn rename_apply_to(&mut self, from: &str, to: &str) -> Result<(usize, usize), String> {
        if !ide_rename::valid_ident(from) {
            return Err("旧名不是合法标识符".into());
        }
        if !ide_rename::valid_ident(to) {
            return Err("新名必须是合法标识符（字母或下划线开头）".into());
        }
        if from == to {
            return Err("新名字和旧名字一样".into());
        }
        // 改名是在磁盘源码上做的，未落盘的编辑如果留在缓冲区里，改完就会被当成
        // “已保存”——那条改动既没进文件、也会在关标签时被丢掉。所以先存。
        // 但“未命名”的新文件存盘要弹另存为对话框，命令总线里弹框会把调用方挂住，
        // 这种情况直接拒绝，让人先自己另存。
        if self
            .documents
            .iter()
            .any(|d| d.dirty && d.path.is_none())
        {
            return Err("有未保存的新文件，先另存为再改名".into());
        }
        if !self.save_all() {
            return Err("还有文档没保存成功，改名已中止".into());
        }
        let targets = self.rename_targets();
        let (report, changed) =
            ide_rename::apply(&targets, from, to).map_err(|e| format!("重命名失败：{e}"))?;
        for doc in self.documents.iter_mut() {
            let Some(path) = doc.path.clone() else {
                continue;
            };
            if changed.iter().any(|c| ide_bus::same_path(c, &path)) {
                if let Some(updated) = ide_rename::replace_in_text(&doc.code, from, to) {
                    doc.code = updated;
                }
                doc.dirty = false;
            }
        }
        self.refresh_files();
        Ok((report.files, report.hits))
    }

    /// 先落盘再同步已打开的缓冲区：缓冲区里有未保存的编辑，不能整份重读，
    /// 所以对同一份文本按同样的规则再替换一次，替换完它就是磁盘上的版本。
    fn rename_apply(&mut self) {
        let from = self.rename.from.trim().to_string();
        let to = self.rename.to.trim().to_string();
        match self.rename_apply_to(&from, &to) {
            Ok((files, hits)) => {
                self.rename.open = false;
                self.rename.preview.clear();
                self.status = format!("已重命名 {from} → {to}：{files} 个文件 / {hits} 处");
            }
            Err(e) => self.rename.note = e,
        }
    }

    fn rename_window(&mut self, ctx: &egui::Context) {
        if !self.rename.open {
            return;
        }
        let mut close = false;
        let mut preview = false;
        let mut apply = false;
        egui::Window::new("重命名符号")
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("整词替换当前工作区的源码；注释与字符串里的同名词不动。")
                        .color(pal().muted)
                        .size(10.5),
                );
                ui.add_space(8.0);
                egui::Grid::new("rename_grid")
                    .num_columns(2)
                    .spacing([10.0, 8.0])
                    .show(ui, |ui| {
                        ui.label(RichText::new("旧名").color(pal().muted));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.rename.from)
                                .desired_width(360.0)
                                .font(egui::FontId::monospace(12.0)),
                        );
                        if self.rename.focus {
                            resp.request_focus();
                            self.rename.focus = false;
                        }
                        if resp.changed() {
                            self.rename.stale = true;
                        }
                        ui.end_row();
                        ui.label(RichText::new("新名").color(pal().muted));
                        let resp = ui.add(
                            egui::TextEdit::singleline(&mut self.rename.to)
                                .desired_width(360.0)
                                .font(egui::FontId::monospace(12.0)),
                        );
                        if resp.changed() {
                            self.rename.stale = true;
                        }
                        ui.end_row();
                    });
                ui.add_space(6.0);
                ui.label(RichText::new(&self.rename.note).color(pal().muted).size(10.0));
                if !self.rename.preview.is_empty() {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical()
                        .max_height(200.0)
                        .show(ui, |ui| {
                            for hit in &self.rename.preview {
                                let rel = hit
                                    .path
                                    .strip_prefix(&self.root)
                                    .unwrap_or(&hit.path)
                                    .display()
                                    .to_string();
                                ui.label(
                                    RichText::new(format!(
                                        "{rel}:{}:{}  {}",
                                        hit.line, hit.col, hit.text
                                    ))
                                    .font(egui::FontId::monospace(11.0))
                                    .size(10.0)
                                    .color(pal().muted),
                                );
                            }
                        });
                }
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("预览").color(pal().bg))
                                .fill(pal().accent),
                        )
                        .clicked()
                    {
                        preview = true;
                    }
                    let can_apply = !self.rename.stale || self.rename.preview.is_empty();
                    if ui
                        .add_enabled(can_apply, egui::Button::new("全部替换"))
                        .on_hover_text("直接按旧名重新扫描并写盘，不必先预览")
                        .clicked()
                    {
                        apply = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if preview {
            self.rename_preview();
        }
        if apply {
            self.rename_apply();
        }
        if close {
            self.rename.open = false;
            self.rename.preview.clear();
        }
    }

    /// “项目属性”：按工作区类型走。Penumbra 有完整属性页，Krait 只有 `kc` 认的
    /// 三个字段（name/src/outDir），就给一个能改这三样的窗口，别假装没有工程。
    fn open_settings(&mut self) {
        if let Some(p) = self.workspace.penumbra() {
            self.settings_page = 0;
            self.settings_baseline = Some(p.clone());
            self.settings_draft = Some(p.clone());
            return;
        }
        if let Some(p) = self.workspace.krait() {
            let dir = p.path.parent().map(Path::to_path_buf).unwrap_or_default();
            let rel = |path: &Path| -> String {
                path.strip_prefix(&dir)
                    .map(|rest| rest.display().to_string())
                    .unwrap_or_else(|_| path.display().to_string())
            };
            let draft = KraitPropsDraft {
                path: p.path.clone(),
                name: p.name.clone(),
                src: rel(&p.src),
                out_dir: rel(&p.out_dir),
            };
            // 引用页编辑的是 krait.toml（kc pkg / 构建真正读的清单），不是 .kproj。
            let manifest = dir.join("krait.toml");
            let text = fs::read_to_string(&manifest).unwrap_or_default();
            self.krait_manifest = Some((manifest, text));
            self.krait_dep_name.clear();
            self.krait_dep_ver = "^1.0.0".into();
            self.krait_dep_path.clear();
            self.krait_page = 0;
            self.krait_baseline = Some(draft.clone());
            self.krait_props = Some(draft);
            return;
        }
        self.status = "当前没有打开的工程文件：先新建或打开 .pnbproj / .kproj".into();
    }

    /// 把 Krait 属性写回 `.kproj`，再按新字段重载工程（源码目录可能变了）。
    fn save_krait_props(&mut self, draft: KraitPropsDraft) -> bool {
        let name = draft.name.trim();
        let src = draft.src.trim();
        let out_dir = draft.out_dir.trim();
        if name.is_empty() {
            self.status = "工程名不能为空".into();
            return false;
        }
        let text = match fs::read_to_string(&draft.path) {
            Ok(text) => text,
            Err(e) => {
                self.status = format!("读不了工程文件：{e}");
                return false;
            }
        };
        let mut updated = text;
        if !name.is_empty() {
            updated = ide_krait::set_json_str(&updated, "name", name);
        }
        if !src.is_empty() && src != "." {
            updated = ide_krait::set_json_str(&updated, "src", src);
        }
        if !out_dir.is_empty() && out_dir != "." {
            updated = ide_krait::set_json_str(&updated, "outDir", out_dir);
        }
        if let Err(e) = write_source(&draft.path, &updated) {
            self.status = format!("写不了工程文件：{e}");
            return false;
        }
        if let Some((path, text)) = &self.krait_manifest {
            if let Err(e) = write_source(path, text) {
                self.status = format!("写不了 {}：{e}", path.display());
                return false;
            }
        }
        if !self.save_all() {
            return false;
        }
        self.load_krait_project(&draft.path);
        self.status = format!("Krait 工程属性已保存：{}", name);
        true
    }

    fn krait_props_window(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.krait_props.take() else {
            return;
        };
        let mut page = self.krait_page;
        let mut action: Option<u8> = None; // 0 确定，1 取消，2 应用
        let body_w = 600.0;
        let body_h = 360.0;
        let title = format!(
            "属性 - {}",
            if draft.name.trim().is_empty() {
                "Krait 工程"
            } else {
                draft.name.trim()
            }
        );
        egui::Window::new(title)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .default_size([body_w + 200.0, body_h + 185.0])
            .max_width(body_w + 200.0)
            .max_height(body_h + 185.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("配置(C):").color(pal().muted).size(10.5));
                    ui.label(RichText::new("默认").size(10.5));
                    ui.add_space(18.0);
                    ui.label(RichText::new("平台(P):").color(pal().muted).size(10.5));
                    ui.label(RichText::new("任意 CPU").size(10.5));
                });
                ui.add_space(4.0);
                ui.separator();
                ui.horizontal_top(|ui| {
                    let (nav_rect, _) =
                        ui.allocate_exact_size(egui::vec2(136.0, body_h), egui::Sense::hover());
                    ui.painter().rect_filled(nav_rect, 0.0, pal().panel_alt);
                    {
                        let mut nav = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(nav_rect.shrink(8.0))
                                .layout(Layout::top_down(Align::LEFT)),
                        );
                        nav.label(RichText::new("属性页").color(pal().muted).size(9.5));
                        nav.add_space(4.0);
                        for (i, (name, _)) in KRAIT_PROP_PAGES.iter().enumerate() {
                            let item = egui::Button::selectable(page == i, *name)
                                .wrap_mode(egui::TextWrapMode::Truncate)
                                .min_size(egui::vec2(120.0, 24.0));
                            if nav.add(item).clicked() {
                                page = i;
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(body_w, body_h),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("krait_props_body")
                                .max_width(body_w)
                                .max_height(body_h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width(body_w);
                                    let (name, desc) = KRAIT_PROP_PAGES[page];
                                    ui.label(RichText::new(name).strong().size(13.5));
                                    ui.label(RichText::new(desc).color(pal().muted).size(10.5));
                                    ui.add_space(8.0);
                                    ui.separator();
                                    ui.add_space(8.0);
                                    match page {
                                        0 => {
                                            egui::Grid::new("krait_props_app")
                                                .num_columns(2)
                                                .spacing([14.0, 8.0])
                                                .min_col_width(150.0)
                                                .show(ui, |ui| {
                                                    ui.label("工程名");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.name)
                                                            .desired_width(220.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("工程文件");
                                                    ui.label(
                                                        RichText::new(
                                                            draft.path.display().to_string(),
                                                        )
                                                        .color(pal().muted)
                                                        .size(10.5),
                                                    );
                                                    ui.end_row();
                                                    ui.label("源码目录");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.src)
                                                            .desired_width(220.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("产物目录");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.out_dir)
                                                            .desired_width(220.0),
                                                    );
                                                    ui.end_row();
                                                });
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "相对路径以 .kproj 所在目录为准；保存后工程会按新目录重新加载。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                        2 => {
                                            if self.krait_manifest.is_none() {
                                                ui.label(
                                                    RichText::new("没有可编辑的 krait.toml")
                                                        .color(pal().muted)
                                                        .size(10.5),
                                                );
                                            } else {
                                                let exists = self
                                                    .krait_manifest
                                                    .as_ref()
                                                    .is_some_and(|(p, _)| p.is_file());
                                                let shown = self
                                                    .krait_manifest
                                                    .as_ref()
                                                    .map(|(p, _)| p.display().to_string())
                                                    .unwrap_or_default();
                                                ui.label(
                                                    RichText::new(if exists {
                                                        format!("{shown} · [dependencies]")
                                                    } else {
                                                        format!(
                                                            "{shown}（还不存在，第一次加依赖时新建）"
                                                        )
                                                    })
                                                    .color(pal().muted)
                                                    .size(10.0),
                                                );
                                                ui.add_space(4.0);
                                                let deps = self
                                                    .krait_manifest
                                                    .as_ref()
                                                    .map(|(_, t)| ide_krait::manifest_deps(t))
                                                    .unwrap_or_default();
                                                let mut drop_name: Option<String> = None;
                                                egui::Frame::new()
                                                    .fill(pal().panel_alt)
                                                    .inner_margin(egui::Margin::same(6))
                                                    .show(ui, |ui| {
                                                        ui.set_width(body_w - 16.0);
                                                        if deps.is_empty() {
                                                            ui.label(
                                                                RichText::new(
                                                                    "（空）没有声明依赖，构建不会去找任何子包。",
                                                                )
                                                                .color(pal().muted)
                                                                .size(10.5),
                                                            );
                                                        }
                                                        for dep in &deps {
                                                            ui.horizontal(|ui| {
                                                                ui.label(
                                                                    RichText::new(&dep.name)
                                                                        .size(11.5)
                                                                        .color(pal().text),
                                                                );
                                                                ui.label(
                                                                    RichText::new(if dep
                                                                        .version
                                                                        .is_empty()
                                                                    {
                                                                        "（未写版本）".to_string()
                                                                    } else {
                                                                        dep.version.clone()
                                                                    })
                                                                    .size(10.5)
                                                                    .color(pal().muted),
                                                                );
                                                                ui.label(
                                                                    RichText::new(if dep
                                                                        .path
                                                                        .is_empty()
                                                                    {
                                                                        "无 path".to_string()
                                                                    } else {
                                                                        dep.path.clone()
                                                                    })
                                                                    .size(10.0)
                                                                    .color(if dep.path.is_empty() {
                                                                        pal().red
                                                                    } else {
                                                                        pal().muted
                                                                    }),
                                                                );
                                                                ui.with_layout(
                                                                    Layout::right_to_left(
                                                                        Align::Center,
                                                                    ),
                                                                    |ui| {
                                                                        if ui
                                                                            .small_button("移除")
                                                                            .clicked()
                                                                        {
                                                                            drop_name = Some(
                                                                                dep.name.clone(),
                                                                            );
                                                                        }
                                                                    },
                                                                );
                                                            });
                                                        }
                                                    });
                                                if let Some(gone) = drop_name {
                                                    if let Some((_, text)) =
                                                        self.krait_manifest.as_mut()
                                                    {
                                                        let next = ide_krait::remove_manifest_dep(
                                                            text, &gone,
                                                        );
                                                        *text = next;
                                                    }
                                                    self.status = format!(
                                                        "已移除依赖 {gone}（点“应用”才落盘）"
                                                    );
                                                }
                                                ui.add_space(6.0);
                                                ui.horizontal(|ui| {
                                                    ui.label("名称");
                                                    ui.add(
                                                        TextEdit::singleline(
                                                            &mut self.krait_dep_name,
                                                        )
                                                        .desired_width(110.0)
                                                        .hint_text("libb"),
                                                    );
                                                    ui.label("版本");
                                                    ui.add(
                                                        TextEdit::singleline(
                                                            &mut self.krait_dep_ver,
                                                        )
                                                        .desired_width(84.0)
                                                        .hint_text("^1.0.0"),
                                                    );
                                                    ui.label("路径");
                                                    ui.add(
                                                        TextEdit::singleline(
                                                            &mut self.krait_dep_path,
                                                        )
                                                        .desired_width(130.0)
                                                        .hint_text("../libb"),
                                                    );
                                                });
                                                ui.add_space(4.0);
                                                ui.horizontal(|ui| {
                                                    if ui.button("添加/更新").clicked() {
                                                        let name = self
                                                            .krait_dep_name
                                                            .trim()
                                                            .to_string();
                                                        let ver = self
                                                            .krait_dep_ver
                                                            .trim()
                                                            .to_string();
                                                        let path = self
                                                            .krait_dep_path
                                                            .trim()
                                                            .to_string();
                                                        if name.is_empty() {
                                                            self.status =
                                                                "依赖名不能为空".into();
                                                        } else if ver.is_empty() {
                                                            self.status = format!(
                                                                "{name} 要写版本要求（kc 不接受 *）"
                                                            );
                                                        } else {
                                                            let base = match self
                                                                .krait_manifest
                                                                .as_ref()
                                                            {
                                                                Some((_, t))
                                                                    if t.contains("[package]") =>
                                                                {
                                                                    t.clone()
                                                                }
                                                                _ => ide_krait::new_manifest(
                                                                    if draft.name.trim().is_empty() {
                                                                        "app"
                                                                    } else {
                                                                        draft.name.trim()
                                                                    },
                                                                ),
                                                            };
                                                            let next = ide_krait::set_manifest_dep(
                                                                &base, &name, &ver, &path,
                                                            );
                                                            if let Some((_, text)) =
                                                                self.krait_manifest.as_mut()
                                                            {
                                                                *text = next;
                                                            }
                                                            self.krait_dep_name.clear();
                                                            self.status = format!(
                                                                "已写入依赖 {name}（点“应用”才落盘）"
                                                            );
                                                        }
                                                    }
                                                    ui.label(
                                                        RichText::new(
                                                            "版本写法同 krait.toml：精确 1.2.3 或 ^1.2.3；路径相对工程目录。",
                                                        )
                                                        .color(pal().muted)
                                                        .size(9.5),
                                                    );
                                                });
                                                ui.add_space(8.0);
                                                ui.label(
                                                    RichText::new(
                                                        "编辑的是 krait.toml，构建与 kc pkg verify 都读它；IDE 不替你下载包，也不改 krait.lock——保存后再跑一次“生成依赖锁”。",
                                                    )
                                                    .color(pal().muted)
                                                    .size(10.5),
                                                );
                                            }
                                        }
                                        _ => {
                                            egui::Grid::new("krait_props_build")
                                                .num_columns(2)
                                                .spacing([14.0, 8.0])
                                                .min_col_width(150.0)
                                                .show(ui, |ui| {
                                                    ui.label("编译器");
                                                    ui.label(
                                                        RichText::new(
                                                            self.krait.display().to_string(),
                                                        )
                                                        .color(if self.krait.is_file() {
                                                            pal().text
                                                        } else {
                                                            pal().red
                                                        })
                                                        .size(10.5),
                                                    );
                                                    ui.end_row();
                                                    ui.label("构建方式");
                                                    ui.label(
                                                        RichText::new(
                                                            "kc <工程文件>（无 Debug/Release、无后端切换）",
                                                        )
                                                        .color(pal().muted)
                                                        .size(10.5),
                                                    );
                                                    ui.end_row();
                                                    ui.label("产物");
                                                    ui.label(
                                                        RichText::new("<产物目录>/<工程名>.umbx")
                                                            .color(pal().muted)
                                                            .size(10.5),
                                                    );
                                                    ui.end_row();
                                                });
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "Krait 的工具链选项由 kc 自己决定；这里只读，免得给出改了不起作用的开关。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                    }
                                });
                        },
                    );
                });
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let dirty = self
                        .krait_baseline
                        .as_ref()
                        .is_none_or(|base| base != &draft);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(dirty, egui::Button::new("应用")).clicked() {
                            action = Some(2);
                        }
                        if ui.button("取消").clicked() {
                            action = Some(1);
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("确定").color(pal().bg))
                                    .fill(pal().accent),
                            )
                            .clicked()
                        {
                            action = Some(0);
                        }
                    });
                });
            });
        self.krait_page = page;
        match action {
            Some(1) => {
                self.krait_props = None;
                self.krait_baseline = None;
                self.krait_manifest = None;
            }
            Some(0) | Some(2) => {
                let keep = draft.clone();
                if self.save_krait_props(draft) {
                    self.krait_baseline = Some(keep.clone());
                    if action == Some(2) {
                        self.krait_props = Some(keep);
                    } else {
                        self.krait_props = None;
                        self.krait_baseline = None;
                        self.krait_manifest = None;
                    }
                } else {
                    self.krait_props = Some(keep);
                }
            }
            _ => self.krait_props = Some(draft),
        }
    }

    /// 写回 `.pnbproj` 并同步工作区；成功才关窗/更新基线。
    fn apply_project_settings(&mut self, draft: project::ProjectConfig) -> bool {
        match draft.save() {
            Ok(()) => {
                self.root = draft.root.clone();
                if !draft
                    .config_names()
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(&self.config))
                {
                    self.config = draft
                        .config_names()
                        .first()
                        .cloned()
                        .unwrap_or_else(|| "Debug".into());
                }
                self.compiler = draft
                    .compiler_path()
                    .filter(|p| p.is_file())
                    .unwrap_or_else(|| find_compiler(&self.root));
                self.backend = Backend::from_project(&draft.backend);
                self.enforce_backend();
                self.workspace = Workspace::Penumbra(Box::new(draft));
                self.refresh_files();
                self.status = "项目属性已保存".into();
                true
            }
            Err(e) => {
                self.dialog_error = Some(e);
                false
            }
        }
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(mut draft) = self.settings_draft.take() else {
            return;
        };
        let mut page = self.settings_page;
        let mut action: Option<u8> = None; // 0 确定，1 取消，2 应用
        let body_w = 660.0;
        let body_h = 440.0;
        let title = format!(
            "属性 - {}",
            if draft.name.trim().is_empty() {
                "Penumbra 项目"
            } else {
                draft.name.trim()
            }
        );
        egui::Window::new(title)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .default_size([body_w + 200.0, body_h + 185.0])
            .max_width(body_w + 200.0)
            .max_height(body_h + 185.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("配置(C):").size(10.5));
                    let names = draft.config_names();
                    egui::ComboBox::from_id_salt("props_config")
                        .selected_text(draft.default_config.clone())
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            for name in names {
                                ui.selectable_value(&mut draft.default_config, name.clone(), name);
                            }
                        });
                    ui.add_space(18.0);
                    ui.label(RichText::new("平台(P):").color(pal().muted).size(10.5));
                    ui.label(RichText::new("任意 CPU").size(10.5));
                });
                ui.add_space(4.0);
                ui.separator();
                ui.horizontal_top(|ui| {
                    let (nav_rect, _) =
                        ui.allocate_exact_size(egui::vec2(136.0, body_h), egui::Sense::hover());
                    ui.painter().rect_filled(nav_rect, 0.0, pal().panel_alt);
                    {
                        let mut nav = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(nav_rect.shrink(8.0))
                                .layout(Layout::top_down(Align::LEFT)),
                        );
                        nav.label(RichText::new("属性页").color(pal().muted).size(9.5));
                        nav.add_space(4.0);
                        for (i, (name, _)) in PENUMBRA_PROP_PAGES.iter().enumerate() {
                            let item = egui::Button::selectable(page == i, *name)
                                .wrap_mode(egui::TextWrapMode::Truncate)
                                .min_size(egui::vec2(120.0, 24.0));
                            if nav.add(item).clicked() {
                                page = i;
                            }
                        }
                    }
                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(8.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(body_w, body_h),
                        Layout::top_down(Align::LEFT),
                        |ui| {
                            egui::ScrollArea::vertical()
                                .id_salt("props_body")
                                .max_width(body_w)
                                .max_height(body_h)
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width(body_w);
                                    let (name, desc) = PENUMBRA_PROP_PAGES[page];
                                    ui.label(RichText::new(name).strong().size(13.5));
                                    ui.label(RichText::new(desc).color(pal().muted).size(10.5));
                                    ui.add_space(8.0);
                                    ui.separator();
                                    ui.add_space(8.0);
                                    match page {
                                        0 => {
                                            let mut configs = draft.config_names();
                                            if configs.is_empty() {
                                                configs.push("Debug".into());
                                            }
                                            egui::Grid::new("props_app")
                                                .num_columns(2)
                                                .spacing([14.0, 8.0])
                                                .min_col_width(150.0)
                                                .show(ui, |ui| {
                                                    ui.label("程序集名称");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.name)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("入口文件");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.entry)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("输出类型");
                                                    egui::ComboBox::from_id_salt("props_kind")
                                                        .selected_text(if draft.kind == "lib" {
                                                            "类库 (.pnbdll)"
                                                        } else {
                                                            "可执行程序 (.exe)"
                                                        })
                                                        .width(220.0)
                                                        .show_ui(ui, |ui| {
                                                            ui.selectable_value(
                                                                &mut draft.kind,
                                                                "exe".into(),
                                                                "可执行程序 (.exe)",
                                                            );
                                                            ui.selectable_value(
                                                                &mut draft.kind,
                                                                "lib".into(),
                                                                "类库 (.pnbdll)",
                                                            );
                                                        });
                                                    ui.end_row();
                                                    ui.label("默认配置");
                                                    egui::ComboBox::from_id_salt("props_default_cfg")
                                                        .selected_text(draft.default_config.clone())
                                                        .width(150.0)
                                                        .show_ui(ui, |ui| {
                                                            for name in &configs {
                                                                ui.selectable_value(
                                                                    &mut draft.default_config,
                                                                    name.clone(),
                                                                    name,
                                                                );
                                                            }
                                                        });
                                                    ui.end_row();
                                                    ui.label("目标后端");
                                                    draft.backend = "vm".into();
                                                    ui.label(
                                                        RichText::new("VM 字节码（.pnbx）")
                                                            .color(pal().muted),
                                                    );
                                                    ui.end_row();
                                                    // 编译器配置项：直接落进 .pnbproj，构建命令行会带下去。
                                                    ui.label("优化级别");
                                                    egui::ComboBox::from_id_salt("props_optimize")
                                                        .selected_text(match draft.optimize.as_str() {
                                                            "none" => "不优化 (none)",
                                                            "size" => "体积优先 (size)",
                                                            _ => "速度优先 (speed)",
                                                        })
                                                        .width(220.0)
                                                        .show_ui(ui, |ui| {
                                                            ui.selectable_value(
                                                                &mut draft.optimize,
                                                                "none".into(),
                                                                "不优化 (none)",
                                                            );
                                                            ui.selectable_value(
                                                                &mut draft.optimize,
                                                                "speed".into(),
                                                                "速度优先 (speed)",
                                                            );
                                                            ui.selectable_value(
                                                                &mut draft.optimize,
                                                                "size".into(),
                                                                "体积优先 (size)",
                                                            );
                                                        });
                                                    ui.end_row();
                                                    ui.label("警告级别");
                                                    egui::ComboBox::from_id_salt("props_warn")
                                                        .selected_text(match draft.warnings.as_str() {
                                                            "all" => "全部 (all)",
                                                            "off" => "关闭 (off)",
                                                            _ => "默认 (default)",
                                                        })
                                                        .width(220.0)
                                                        .show_ui(ui, |ui| {
                                                            ui.selectable_value(
                                                                &mut draft.warnings,
                                                                "default".into(),
                                                                "默认 (default)",
                                                            );
                                                            ui.selectable_value(
                                                                &mut draft.warnings,
                                                                "all".into(),
                                                                "全部 (all)",
                                                            );
                                                            ui.selectable_value(
                                                                &mut draft.warnings,
                                                                "off".into(),
                                                                "关闭 (off)",
                                                            );
                                                        });
                                                    ui.end_row();
                                                    ui.label("工程文件");
                                                    ui.label(
                                                        RichText::new(
                                                            draft.file.display().to_string(),
                                                        )
                                                        .color(pal().muted)
                                                        .size(10.5),
                                                    );
                                                    ui.end_row();
                                                });
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "输出类型决定产物是 .exe 还是 .pnbdll；改名后构建仍是同一个工程文件。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                        1 => {
                                            egui::Grid::new("props_build")
                                                .num_columns(2)
                                                .spacing([14.0, 8.0])
                                                .min_col_width(150.0)
                                                .show(ui, |ui| {
                                                    ui.label("输出目录");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.output)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("运行入口函数");
                                                    ui.add(
                                                        TextEdit::singleline(
                                                            &mut draft.run_function,
                                                        )
                                                        .desired_width(240.0)
                                                        .hint_text("留空 = Main"),
                                                    );
                                                    ui.end_row();
                                                    ui.label("编译器路径");
                                                    ui.horizontal(|ui| {
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut draft.compiler,
                                                            )
                                                            .desired_width(200.0)
                                                            .hint_text("留空 = 自动查找 pnb.exe"),
                                                        );
                                                        if ui.button("浏览...").clicked() {
                                                            if let Some(file) =
                                                                rfd::FileDialog::new()
                                                                    .set_directory(&draft.root)
                                                                    .add_filter("编译器", &["exe"])
                                                                    .pick_file()
                                                            {
                                                                draft.compiler =
                                                                    file.display().to_string();
                                                            }
                                                        }
                                                    });
                                                    ui.end_row();
                                                    ui.label("投影目录");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.proj)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("BCL 覆盖目录");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.bcl)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("WBL 文件");
                                                    ui.add(
                                                        TextEdit::singleline(&mut draft.wbl)
                                                            .desired_width(240.0),
                                                    );
                                                    ui.end_row();
                                                    ui.label("生成自包含 .exe");
                                                    ui.checkbox(
                                                        &mut draft.emit_exe,
                                                        "构建后额外生成 .exe",
                                                    );
                                                    ui.end_row();
                                                    ui.label("允许不安全代码");
                                                    ui.checkbox(
                                                        &mut draft.allow_unsafe,
                                                        "[Unsafe(CPP)] 内联 C++",
                                                    );
                                                    ui.end_row();
                                                });
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "允许不安全代码默认关闭；勾选后构建才会把内联 C++ 降级为 PNB 中间码。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                        2 => {
                                            ui.label(RichText::new("源码根目录").strong().size(11.0));
                                            editable_strings(ui, &mut draft.sources);
                                            ui.add_space(8.0);
                                            ui.label(RichText::new("额外模块").strong().size(11.0));
                                            editable_strings(ui, &mut draft.modules);
                                            ui.add_space(8.0);
                                            ui.label(RichText::new("排除目录").strong().size(11.0));
                                            editable_strings(ui, &mut draft.exclude);
                                            ui.add_space(8.0);
                                            ui.label(
                                                RichText::new(
                                                    "排除目录只影响扫描与构建，不会删除磁盘上的文件。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                        3 => {
                                            let mut drop_ref: Option<usize> = None;
                                            for (i, r) in draft.references.iter().enumerate() {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(r)
                                                            .color(pal().muted)
                                                            .size(11.0),
                                                    );
                                                    if !draft.root.join(r).exists()
                                                        && !Path::new(r).is_absolute()
                                                    {
                                                        ui.label(
                                                            RichText::new("（文件缺失）")
                                                                .color(pal().red)
                                                                .size(10.5),
                                                        );
                                                    }
                                                    if ui.small_button("移除").clicked() {
                                                        drop_ref = Some(i);
                                                    }
                                                });
                                            }
                                            if let Some(i) = drop_ref {
                                                draft.references.remove(i);
                                            }
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                ui.add(
                                                    TextEdit::singleline(&mut self.ref_input)
                                                        .desired_width(260.0)
                                                        .hint_text("build/debug/Lib.pnbdll"),
                                                );
                                                if ui.button("添加").clicked() {
                                                    let value =
                                                        self.ref_input.trim().to_string();
                                                    if value.is_empty() {
                                                        self.status =
                                                            "引用路径不能为空".into();
                                                    } else if !draft.root.join(&value).exists()
                                                        && !Path::new(&value).is_file()
                                                    {
                                                        self.status =
                                                            format!("引用文件不存在：{value}");
                                                    } else if draft
                                                        .references
                                                        .iter()
                                                        .any(|r| r == &value)
                                                    {
                                                        self.status = "该引用已存在".into();
                                                    } else {
                                                        draft.references.push(value);
                                                        self.ref_input.clear();
                                                    }
                                                }
                                                if ui.button("浏览...").clicked() {
                                                    if let Some(file) = rfd::FileDialog::new()
                                                        .set_directory(&draft.root)
                                                        .add_filter(
                                                            "Penumbra 类库",
                                                            &["pnbdll", "dll"],
                                                        )
                                                        .pick_file()
                                                    {
                                                        let value = file
                                                            .strip_prefix(&draft.root)
                                                            .unwrap_or(&file)
                                                            .display()
                                                            .to_string();
                                                        if !draft
                                                            .references
                                                            .iter()
                                                            .any(|r| r == &value)
                                                        {
                                                            draft.references.push(value);
                                                        }
                                                    }
                                                }
                                            });
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(
                                                    "构建时会加载这些 .pnbdll 的元数据，并复制到输出目录。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                        _ => {
                                            let mut remove_at: Option<usize> = None;
                                            egui::Grid::new("props_cfgs")
                                                .num_columns(3)
                                                .spacing([12.0, 6.0])
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new("名称")
                                                            .color(pal().muted)
                                                            .size(10.5),
                                                    );
                                                    ui.label(
                                                        RichText::new("输出目录")
                                                            .color(pal().muted)
                                                            .size(10.5),
                                                    );
                                                    ui.label("");
                                                    ui.end_row();
                                                    for i in 0..draft.configurations.len() {
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut draft.configurations[i].name,
                                                            )
                                                            .desired_width(130.0),
                                                        );
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut draft.configurations[i].output,
                                                            )
                                                            .desired_width(230.0),
                                                        );
                                                        if ui.small_button("删除").clicked() {
                                                            remove_at = Some(i);
                                                        }
                                                        ui.end_row();
                                                    }
                                                });
                                            if let Some(i) = remove_at {
                                                draft.configurations.remove(i);
                                            }
                                            ui.add_space(6.0);
                                            if ui.button("+ 添加配置").clicked() {
                                                draft.configurations.push(
                                                    project::BuildConfiguration {
                                                        name: "NewConfig".into(),
                                                        output: "build/newconfig".into(),
                                                    },
                                                );
                                            }
                                            ui.add_space(6.0);
                                            ui.label(
                                                RichText::new(
                                                    "构建菜单里的配置名来自这张表；默认配置在“应用程序”页选择。",
                                                )
                                                .color(pal().muted)
                                                .size(10.5),
                                            );
                                        }
                                    }
                                });
                        },
                    );
                });
                ui.add_space(6.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let dirty = self
                        .settings_baseline
                        .as_ref()
                        .is_none_or(|base| base != &draft);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.add_enabled(dirty, egui::Button::new("应用")).clicked() {
                            action = Some(2);
                        }
                        if ui.button("取消").clicked() {
                            action = Some(1);
                        }
                        if ui
                            .add(
                                egui::Button::new(RichText::new("确定").color(pal().bg))
                                    .fill(pal().accent),
                            )
                            .clicked()
                        {
                            action = Some(0);
                        }
                    });
                });
            });
        self.settings_page = page;
        match action {
            Some(1) => {
                self.settings_draft = None;
                self.settings_baseline = None;
            }
            Some(0) | Some(2) => {
                let keep = draft.clone();
                if self.apply_project_settings(draft) {
                    self.settings_baseline = Some(keep.clone());
                    if action == Some(2) {
                        self.settings_draft = Some(keep);
                    } else {
                        self.settings_draft = None;
                        self.settings_baseline = None;
                    }
                } else {
                    self.settings_draft = Some(keep);
                }
            }
            _ => self.settings_draft = Some(draft),
        }
    }
    /// 工具 → 添加 DLL 库：把一枚真实 DLL 的导出表变成可引用的声明文件。
    ///
    /// 只做三件确定的事（和命令行一条命令一致）：读导出表、写 `deps/<别名>.pnb`、
    /// 登记进工程 `[references] dlls`。函数签名仍然要人按真实 ABI 写——
    /// 二进制里没有签名，向导不替人编。
    fn dll_wizard_window(&mut self, ctx: &egui::Context) {
        if self.dll_wizard.is_none() {
            return;
        }
        let (mut path, mut alias, message, ok) = match self.dll_wizard.as_ref() {
            Some(s) => (s.path.clone(), s.alias.clone(), s.message.clone(), s.ok),
            None => return,
        };
        let mut run = false;
        let mut close = false;
        egui::Window::new("添加 DLL 库")
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .default_width(640.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("DLL 路径")
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut path)
                            .hint_text(r"C:\Windows\System32\user32.dll")
                            .desired_width(440.0),
                    );
                    if ui.button("浏览...").clicked() {
                        if let Some(p) = rfd::FileDialog::new()
                            .add_filter("动态库", &["dll", "so"])
                            .pick_file()
                        {
                            path = p.display().to_string();
                            if alias.trim().is_empty() {
                                alias = dll_import::alias_of(&p);
                            }
                        }
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("别名（留空按文件名推导）")
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.add(
                    egui::TextEdit::singleline(&mut alias)
                        .hint_text("User32")
                        .desired_width(220.0),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(&message)
                        .color(if ok { pal().accent } else { pal().muted })
                        .size(9.5),
                );
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("导入").clicked() {
                        run = true;
                    }
                    if ui.button("关闭").clicked() {
                        close = true;
                    }
                });
            });
        if run {
            let result = self.dll_wizard_import(&path, &alias);
            if let Some(state) = self.dll_wizard.as_mut() {
                state.path = path.clone();
                state.alias = alias.clone();
                match result {
                    Ok(msg) => {
                        state.message = msg;
                        state.ok = true;
                    }
                    Err(msg) => {
                        state.message = msg;
                        state.ok = false;
                    }
                }
            }
        } else if close {
            self.dll_wizard = None;
            return;
        }
        if let Some(state) = self.dll_wizard.as_mut() {
            state.path = path;
            state.alias = alias;
        }
    }

    /// 向导的落地动作。失败只回一句能看懂的话，不往 status 里塞英文 panic 信息。
    fn dll_wizard_import(&mut self, path: &str, alias_input: &str) -> Result<String, String> {
        let dll = PathBuf::from(path.trim());
        if dll.as_os_str().is_empty() {
            return Err("请先选一枚 DLL".into());
        }
        if !dll.is_file() {
            return Err(format!("找不到文件：{}", dll.display()));
        }
        let exports = dll_import::read_exports(&dll)?;
        let raw = if alias_input.trim().is_empty() {
            dll_import::alias_of(&dll)
        } else {
            alias_input.trim().to_string()
        };
        let alias = sanitize_alias(&raw);
        let dll_name = dll
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("lib.dll")
            .to_string();
        let text = dll_import::write_decl(&alias, &dll_name, &exports);
        let dir = self.root.join("deps");
        std::fs::create_dir_all(&dir).map_err(|e| format!("建 deps 目录失败：{e}"))?;
        let decl = dir.join(format!("{alias}.pnb"));
        std::fs::write(&decl, text).map_err(|e| format!("写 {} 失败：{e}", decl.display()))?;
        let mut msg = format!("已生成 deps/{alias}.pnb，读到 {} 个导出符号", exports.len());
        match self.project_path() {
            Some(proj) => match dll_import::register(&proj, &decl) {
                Ok(true) => msg.push_str("；已登记到工程 [references] dlls"),
                Ok(false) => msg.push_str("；工程里本来就有这条登记"),
                Err(e) => msg.push_str(&format!("；登记失败：{e}")),
            },
            None => msg.push_str("；当前没有打开工程，未登记"),
        }
        self.status = msg.clone();
        Ok(msg)
    }

    fn new_project_window(&mut self, ctx: &egui::Context) {
        if !self.show_new_project {
            return;
        }
        let mut create = false;
        let mut close = false;
        egui::Window::new("新建项目")
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .default_width(540.0)
            .show(ctx, |ui| {
                // 第一层先选语言：两门语言的模板、工程文件、工具链都不交叉。
                let current_lang = if self.np_kind == "krait" {
                    Lang::Krait
                } else {
                    Lang::Penumbra
                };
                ui.label(RichText::new("语言").color(pal().muted).size(10.0));
                ui.horizontal(|ui| {
                    for lang in [Lang::Penumbra, Lang::Krait] {
                        if ui
                            .selectable_label(current_lang == lang, lang.label())
                            .clicked()
                        {
                            self.np_kind = lang.template().to_string();
                        }
                    }
                });
                ui.add_space(6.0);
                ui.label(RichText::new("模板").color(pal().muted).size(10.0));
                // 首屏只留两类：图形界面解决方案、控制台应用。图形项目只有
                // 解决方案这一种入口——原来"图形界面应用 / 图形界面解决方案"
                // 两种并存，用户没法判断该点哪个。类库与解决方案收进「更多模板」。
                ui.horizontal_wrapped(|ui| {
                    let primary: &[(&str, &str)] = match current_lang {
                        Lang::Penumbra => {
                            &[("slngui", "图形界面解决方案"), ("console", "控制台应用")]
                        }
                        Lang::Krait => &[("krait", "控制台应用")],
                    };
                    for (kind, label) in primary {
                        if ui
                            .selectable_label(self.np_kind == *kind, *label)
                            .clicked()
                        {
                            self.np_kind = (*kind).to_string();
                        }
                    }
                });
                if current_lang == Lang::Penumbra {
                    egui::CollapsingHeader::new(
                        RichText::new("更多模板").color(pal().muted).size(10.5),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            let extra: &[(&str, &str)] =
                                &[("lib", "类库"), ("sln", "解决方案")];
                            for (kind, label) in extra {
                                if ui
                                    .selectable_label(self.np_kind == *kind, *label)
                                    .clicked()
                                {
                                    self.np_kind = (*kind).to_string();
                                }
                            }
                        });
                        ui.label(
                            RichText::new(
                                "这两种也可以直接从 dev\\examples\\templates\\ 里的示例工程复制起步。",
                            )
                            .color(pal().muted)
                            .size(10.0),
                        );
                    });
                }
                ui.add_space(8.0);
                ui.label("项目名");
                ui.text_edit_singleline(&mut self.np_name);
                ui.add_space(6.0);
                ui.label("位置");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.np_dir);
                    if ui.button("浏览...").clicked() {
                        if let Some(dir) = rfd::FileDialog::new()
                            .set_directory(&self.root)
                            .pick_folder()
                        {
                            self.np_dir = dir.display().to_string();
                        }
                    }
                });
                ui.add_space(10.0);
                let hint = match self.np_kind.as_str() {
                    "lib" => "将创建 <项目名>.pnbproj 与 src/<项目名>.pnb，构建产物是 .pnbdll。",
                    "sln" => "将创建 <项目名>.pnbsln，并生成 App 与 Lib 两个子项目。",
                    "slngui" => {
                        "将在 <项目名>/ 下创建 Lib 与 App 两个项目，并生成 .pnbsln 与 .viproj。"
                    }
                    "krait" => {
                        "将创建 <项目名>.kproj、krait.toml 与 src/main.krt，构建产物走 kc。"
                    }
                    _ => "将创建 <项目名>.pnbproj 与 src/<项目名>.pnb。",
                };
                ui.label(RichText::new(hint).color(pal().muted).size(10.5));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("创建").color(pal().bg))
                                .fill(pal().accent),
                        )
                        .clicked()
                    {
                        create = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        if create {
            if !self.save_all() {
                return;
            }
            let dir = PathBuf::from(self.np_dir.trim());
            let name = sanitize_name(&self.np_name);
            if name.is_empty() {
                self.dialog_error = Some("项目名不能为空".into());
            } else if let Err(e) = fs::create_dir_all(&dir) {
                self.dialog_error = Some(format!("创建目录失败：{e}"));
            } else {
                let kind = self.np_kind.clone();
                let created: Result<PathBuf, String> = match kind.as_str() {
                    "krait" => create_krait_project(&dir, &name),
                    "sln" | "slngui" => {
                        let sln_path = dir.join(format!("{name}.pnbsln"));
                        if sln_path.exists() {
                            Err(format!("项目已存在：{}", sln_path.display()))
                        } else {
                            let solution = if kind == "slngui" {
                                project::Solution::create_gui(&sln_path, &name)
                            } else {
                                project::Solution::create(&sln_path, &name)
                            };
                            solution.map(|_| dir.join("App").join("App.pnbproj"))
                        }
                    }
                    _ => {
                        let path = dir.join(format!("{name}.pnbproj"));
                        if path.exists() {
                            Err(format!("项目已存在：{}", path.display()))
                        } else {
                            let result = if kind == "lib" {
                                project::ProjectConfig::create_kind(
                                    &path,
                                    &name,
                                    project::KIND_LIB,
                                    None,
                                )
                            } else {
                                project::ProjectConfig::create(&path, &name)
                            };
                            result.map(|_| path.clone())
                        }
                    }
                };
                match created {
                    Ok(path) => {
                        self.show_new_project = false;
                        if ide_krait::is_krait_path(&path) {
                            self.load_krait_project(&path);
                        } else {
                            self.load_project(&path);
                        }
                    }
                    Err(e) => self.dialog_error = Some(e),
                }
            }
        } else if close {
            self.show_new_project = false;
        }
    }
    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.show_about {
            return;
        }
        let mut open = true;
        egui::Window::new(format!("关于 {APP_NAME}"))
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.set_width(430.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new((self.brand_icon.id(), egui::vec2(58.0, 58.0)))
                            .corner_radius(12),
                    );
                    ui.vertical(|ui| {
                        ui.label(RichText::new(APP_NAME).size(19.0).strong());
                        ui.label(
                            RichText::new(format!("Dfrisc俱乐部 · 科技工作团  |  {APP_VERSION}"))
                                .color(pal().accent)
                                .size(10.5),
                        );
                        ui.label(
                            RichText::new("原生 Rust 工作台 · eframe/egui")
                                .color(pal().muted)
                                .size(10.0),
                        );
                    });
                });
                ui.add_space(8.0);
                ui.label("面向 Penumbra 的三栏工作台：项目树、文档画布、检查器与构建控制台。");
                ui.add_space(6.0);
                ui.label(
                    RichText::new(
                        "名称与色值依《Dfrisc俱乐部基本纲要》第五十八章；\
                         界面与内部系统条款依第五十六章。图标为 Penumbra 语言字标，不使用会徽。",
                    )
                    .color(pal().muted)
                    .size(10.0),
                );
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("编译器：{}", self.compiler.display()))
                        .color(pal().muted)
                        .size(10.5),
                );
                if let Some(path) = self.project_path() {
                    ui.label(
                        RichText::new(format!("项目文件：{}", path.display()))
                            .color(pal().muted)
                            .size(10.5),
                    );
                }
            });
        self.show_about = open;
    }

    /// 启动恢复：把残留备份摆出来，让用户自己选恢复 / 对比 / 丢弃。
    fn recovery_window(&mut self, ctx: &egui::Context) {
        if !self.show_recovery {
            return;
        }
        let mut open = true;
        let items = self.recovery_items.clone();
        let root = self.root.clone();
        let preview = self.recovery_preview.clone();
        egui::Window::new("恢复未保存的编辑")
            .open(&mut open)
            .default_size([700.0, 480.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "上次进程没有正常退出。下面的内容只在内存里编辑过，没来得及落盘。\
                         恢复会把内容放回编辑器（仍算未保存，需要你自己按保存）。",
                    )
                    .color(pal().muted)
                    .size(10.0),
                );
                ui.add_space(4.0);
                if items.is_empty() {
                    ui.label(RichText::new("（没有待处理的备份）").color(pal().muted));
                    return;
                }
                egui::ScrollArea::vertical()
                    .id_salt("recovery_list")
                    .max_height(200.0)
                    .show(ui, |ui| {
                        for (i, (_, src, text)) in items.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(rel_path(&root, src)).size(10.5),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} 行 / {} 字节",
                                        text.lines().count(),
                                        text.len()
                                    ))
                                    .color(pal().muted)
                                    .size(10.0),
                                );
                                if ui.small_button("恢复").clicked() {
                                    self.apply_recovery(i);
                                }
                                if ui.small_button("对比").clicked() {
                                    let disk = std::fs::read_to_string(src).unwrap_or_default();
                                    self.recovery_preview =
                                        Some((i, text.clone(), disk));
                                }
                                if ui.small_button("丢弃").clicked() {
                                    self.discard_recovery(i);
                                }
                            });
                        }
                    });
                if let Some((idx, backup, disk)) = preview {
                    ui.separator();
                    ui.label(
                        RichText::new(format!("对比：条目 {idx}（左=备份，右=磁盘）"))
                            .color(pal().muted)
                            .size(10.0),
                    );
                    ui.columns(2, |cols| {
                        cols[0].label(RichText::new(format!("备份 {} 行", backup.lines().count())).size(10.0));
                        egui::ScrollArea::vertical()
                            .id_salt("recovery_backup")
                            .max_height(220.0)
                            .show(&mut cols[0], |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut backup.as_str())
                                        .font(egui::TextStyle::Monospace)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                        cols[1].label(
                            RichText::new(format!(
                                "磁盘 {}",
                                if disk.is_empty() {
                                    "（文件已不存在）".to_string()
                                } else {
                                    format!("{} 行", disk.lines().count())
                                }
                            ))
                            .size(10.0),
                        );
                        egui::ScrollArea::vertical()
                            .id_salt("recovery_disk")
                            .max_height(220.0)
                            .show(&mut cols[1], |ui| {
                                ui.add(
                                    egui::TextEdit::multiline(&mut disk.as_str())
                                        .font(egui::TextStyle::Monospace)
                                        .desired_width(f32::INFINITY),
                                );
                            });
                    });
                }
            });
        self.show_recovery = open;
    }

    /// 把一份备份放回编辑器。备份本身**先不删**：用户还要按保存才真正落盘，
    /// 这中间再崩一次仍然能恢复。
    fn apply_recovery(&mut self, idx: usize) {
        let Some((_, src, text)) = self.recovery_items.get(idx).cloned() else {
            return;
        };
        let already = self
            .documents
            .iter()
            .position(|d| d.path.as_deref() == Some(src.as_path()));
        match already {
            Some(i) => {
                self.documents[i].code = text;
                self.documents[i].dirty = true;
                self.active = i;
            }
            None => {
                self.install_opened_document(src.clone(), Ok(text));
                if let Some(i) = self
                    .documents
                    .iter()
                    .position(|d| d.path.as_deref() == Some(src.as_path()))
                {
                    self.documents[i].dirty = true;
                    self.active = i;
                }
            }
        }
        self.recovery_preview = None;
        ide_crash::note_op(format!("恢复备份：{}", src.display()));
        self.status = format!("已恢复 {}（记得保存）", rel_path(&self.root, &src));
    }

    fn discard_recovery(&mut self, idx: usize) {
        let Some((bak, src, _)) = self.recovery_items.get(idx).cloned() else {
            return;
        };
        let _ = std::fs::remove_file(&bak);
        let _ = std::fs::remove_file(bak.with_extension("path"));
        self.recovery_items.remove(idx);
        self.recovery_preview = None;
        ide_crash::note_op(format!("丢弃备份：{}", src.display()));
        if self.recovery_items.is_empty() {
            self.show_recovery = false;
        }
    }

    /// 帮助 → 崩溃报告。只读本地目录，能看、能导出，不能上传。
    fn crash_report_window(&mut self, ctx: &egui::Context) {
        if !self.show_crash_reports {
            return;
        }
        let mut open = true;
        let dir = ide_crash::crash_dir();
        let list = self.crash_list.clone();
        let preview = self.crash_preview.clone();
        egui::Window::new("崩溃报告")
            .open(&mut open)
            .default_size([660.0, 540.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new("报告只落本地磁盘，不联网、不上传。")
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.label(
                    RichText::new(format!("目录：{}", dir.display()))
                        .color(pal().muted)
                        .size(10.0),
                );
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("刷新").clicked() {
                        self.crash_list = ide_crash::list_reports();
                    }
                    if ui.button("导出为 zip").clicked() {
                        let stamp = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs())
                            .unwrap_or(0);
                        let home = std::env::var_os("USERPROFILE")
                            .map(std::path::PathBuf::from)
                            .unwrap_or_else(std::env::temp_dir);
                        let dest = home
                            .join("Desktop")
                            .join(format!("崩溃报告-{stamp}.zip"));
                        match ide_crash::export_zip(&dest) {
                            Ok(p) => self.status = format!("已导出：{}", p.display()),
                            Err(e) => self.status = e,
                        }
                    }
                    if ui.button("打开目录").clicked() {
                        let _ = std::fs::create_dir_all(&dir);
                        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
                    }
                    ui.label(
                        RichText::new(format!("共 {} 份", list.len()))
                            .color(pal().muted)
                            .size(10.0),
                    );
                });
                ui.separator();
                if list.is_empty() {
                    ui.label(RichText::new("（还没有报告——这是好事）").color(pal().muted));
                }
                egui::ScrollArea::vertical()
                    .id_salt("crash_list")
                    .max_height(if preview.is_some() { 160.0 } else { 380.0 })
                    .show(ui, |ui| {
                        for (path, size, stamp) in list.iter() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{stamp}  {size} 字节"))
                                        .size(10.5),
                                );
                                if ui.small_button("查看").clicked() {
                                    self.crash_preview =
                                        std::fs::read_to_string(path).ok();
                                }
                            });
                        }
                    });
                if let Some(text) = preview {
                    ui.separator();
                    ui.label(
                        RichText::new("预览（等宽，可全选复制）")
                            .color(pal().muted)
                            .size(10.0),
                    );
                    egui::ScrollArea::both()
                        .id_salt("crash_preview")
                        .max_height(240.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::TextEdit::multiline(&mut text.as_str())
                                    .font(egui::TextStyle::Monospace)
                                    .desired_width(f32::INFINITY),
                            );
                        });
                }
            });
        self.show_crash_reports = open;
    }

    fn dfrisc_guide_window(&mut self, ctx: &egui::Context) {
        if !self.show_dfrisc_guide {
            return;
        }
        let mut open = true;
        egui::Window::new("Dfrisc 规范与标识")
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 600.0])
            .show(ctx, |ui| {
                ui.set_width(520.0);
                ui.set_height(520.0);
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::new((self.brand_icon.id(), egui::vec2(44.0, 44.0)))
                            .corner_radius(9),
                    );
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Dfrisc俱乐部")
                                .color(pal().text)
                                .strong()
                                .size(16.0),
                        );
                        ui.label(
                            RichText::new("宣传名：锋帆电竞俱乐部")
                                .color(pal().muted)
                                .size(10.0),
                        );
                    });
                });
                ui.add_space(6.0);
                ScrollArea::vertical()
                    .max_height(500.0)
                    .show(ui, |ui| {
                        section_label(ui, "名称与工具链");
                        ui.label("本工作台为 Dfrisc俱乐部科技工作团内部工具链，产品名为 Antumbra Studio：Penumbra 与 Krait 共用同一个窗口。");
                        ui.add_space(8.0);

                        section_label(ui, "正式色值");
                        for (name, hex, color) in [
                            ("深蓝", "#1B3A5C", DFRISC_BLUE),
                            ("橙", "#F07A1E", DFRISC_ORANGE),
                            ("银灰", "#C0C6CE", DFRISC_SILVER),
                        ] {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("■").color(color).size(14.0));
                                ui.label(RichText::new(name).color(pal().text).size(10.5));
                                ui.label(
                                    RichText::new(hex)
                                        .color(pal().muted)
                                        .monospace()
                                        .size(10.0),
                                );
                            });
                        }
                        ui.label(
                            RichText::new("会徽、会旗与各机关徽标使用上述色值，不得改易。")
                                .color(pal().muted)
                                .size(9.5),
                        );
                        ui.add_space(8.0);

                        section_label(ui, "会徽形制");
                        ui.label(
                            "单帆帆船：宽 100、高 130；帆之左缘自下而上斜削如刃，右侧收于帆骨，\
                             帆面正中偏后留一空隙以示帆骨之厚；上缘附一小叶作帆头，下缘作弧形收束。",
                        );
                        ui.label(
                            RichText::new("不得变形、涂改、拆分、拼接，或以其他方式损害标识完整性。")
                                .color(pal().muted)
                                .size(9.5),
                        );
                        ui.add_space(8.0);

                        section_label(ui, "文书命名与版本");
                        ui.label("文件名：机关代字-文种-事由-日期-版本号，段间用半角连接号。");
                        ui.label("示例：中秘-通知-文件命名规范-20261110-v1.0");
                        ui.label("事由不超过 24 字；禁用「最终」「最新」「修改」「定稿版」「新建」「未命名」。");
                        ui.label("版本：v 加主版本号、次版本号；草稿用 d 加序号。");
                        ui.label("定稿加「-定稿」，副本加「-副本」，废止加「-废止」；版本号不得跳号、回退或复用。");
                        ui.add_space(8.0);

                        section_label(ui, "书籍号");
                        ui.label("九位：语言类别代码 1 位、内容类别代码 2 位、连接号、年份 2 位、流水号 3 位。");
                        ui.label(
                            RichText::new("代码与内容类别见《Dfrisc俱乐部书籍号代码设置令》（令字〔2026〕第 005 号）。")
                                .color(pal().muted)
                                .size(9.5),
                        );
                        ui.add_space(8.0);

                        section_label(ui, "内部系统");
                        ui.label("界面与规则变更应提前七日公告；版本定期发布，功能下线提前十四日公告。");
                        ui.label("帮助内容随版本更新；重大版本上线前完成压力测试与故障演练并归档。");
                    });
            });
        self.show_dfrisc_guide = open;
    }

    fn goto_window(&mut self, ctx: &egui::Context) {
        if !self.show_goto {
            return;
        }
        let mut open = true;
        let mut submit = false;
        egui::Window::new("转到行")
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(RichText::new("输入行号，跳转到当前文档的对应位置。").color(pal().muted).size(10.0));
                let resp = ui.add(
                    TextEdit::singleline(&mut self.goto_query)
                        .hint_text("行号，例如 42")
                        .desired_width(180.0)
                        .id(egui::Id::unique("goto_line_query")),
                );
                if self.focus_goto {
                    resp.request_focus();
                    self.focus_goto = false;
                }
                let _ = text_edit_context_menu(ui.ctx(), &resp, &mut self.goto_query);
                if (resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    || ui.button("转到").clicked()
                {
                    submit = true;
                }
            });
        if submit {
            match self.goto_query.trim().parse::<usize>() {
                Ok(line) => {
                    self.go_to_line(line);
                    self.show_goto = false;
                }
                Err(_) => self.status = "行号必须是正整数".into(),
            }
        } else {
            self.show_goto = open;
        }
    }

    fn quick_open_window(&mut self, ctx: &egui::Context) {
        if !self.show_quick_open {
            return;
        }
        let mut open = true;
        let mut pick: Option<PathBuf> = None;
        let mut first: Option<PathBuf> = None;
        let query = self.quick_query.to_ascii_lowercase();
        egui::Window::new("快速打开")
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(true)
            .default_width(520.0)
            .show(ctx, |ui| {
                let resp = ui.add(
                    TextEdit::singleline(&mut self.quick_query)
                        .hint_text("输入文件名或路径片段...")
                        .desired_width(f32::INFINITY)
                        .id(egui::Id::unique("quick_open_query")),
                );
                if self.focus_quick {
                    resp.request_focus();
                    self.focus_quick = false;
                }
                let _ = text_edit_context_menu(ui.ctx(), &resp, &mut self.quick_query);
                ui.add_space(4.0);
                // 先算完再排：命中与否、命中在哪几个字符、排多高，都要在渲染之前定下来，
                // 否则列表顺序会跟着这一帧的滚动位置变。
                let mut hits: Vec<(i32, String, Vec<bool>, PathBuf)> = Vec::new();
                for path in &self.files {
                    let rel = rel_path(&self.root, path);
                    if query.is_empty() {
                        hits.push((0, rel, Vec::new(), path.clone()));
                        continue;
                    }
                    if let Some((score, mask)) = fuzzy_score(&rel, &query) {
                        hits.push((score, rel, mask, path.clone()));
                    }
                }
                hits.sort_by(|a, b| {
                    b.0.cmp(&a.0)
                        .then_with(|| a.1.chars().count().cmp(&b.1.chars().count()))
                        .then_with(|| a.1.cmp(&b.1))
                });
                ScrollArea::vertical()
                    .id_salt("quick_open_list")
                    .max_height(340.0)
                    .show(ui, |ui| {
                        for (_, rel, mask, path) in &hits {
                            if first.is_none() {
                                first = Some(path.clone());
                            }
                            let job = if mask.is_empty() {
                                egui::text::LayoutJob::simple_singleline(
                                    rel.clone(),
                                    FontId::monospace(11.0),
                                    pal().text,
                                )
                            } else {
                                fuzzy_job(rel, mask, pal().text, pal().accent)
                            };
                            let row = ui.add(
                                egui::Label::new(job)
                                    .sense(egui::Sense::click())
                                    .selectable(false),
                            );
                            if row.clicked() {
                                pick = Some(path.clone());
                                break;
                            }
                        }
                        if first.is_none() {
                            ui.label(RichText::new("没有匹配的文件").color(pal().muted).size(10.5));
                        }
                    });
                if ui.input(|i| i.key_pressed(Key::Enter)) && pick.is_none() {
                    pick = first.clone();
                }
            });
        if let Some(path) = pick {
            self.open_document(path);
            self.show_quick_open = false;
        } else {
            self.show_quick_open = open;
        }
    }

    fn global_search_window(&mut self, ctx: &egui::Context) {
        if !self.show_global_search {
            return;
        }
        let mut open = true;
        let mut submit = false;
        let mut pick: Option<(PathBuf, usize)> = None;
        let refs = self.global_is_references;
        egui::Window::new(if refs { "查找引用" } else { "项目内搜索" })
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(true)
            .default_width(620.0)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let resp = ui.add(
                        TextEdit::singleline(&mut self.global_query)
                            .hint_text(if refs {
                                "查的是光标处的标识符，可改"
                            } else {
                                "在当前项目的文件里搜索..."
                            })
                            .desired_width(430.0)
                            .id(egui::Id::unique("global_search_query")),
                    );
                    if self.focus_global {
                        resp.request_focus();
                        self.focus_global = false;
                    }
                    let _ = text_edit_context_menu(ui.ctx(), &resp, &mut self.global_query);
                    if ui.button("搜索").clicked()
                        || (resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                    {
                        submit = true;
                    }
                });
                if !self.global_status.is_empty() {
                    ui.label(
                        RichText::new(&self.global_status)
                            .color(pal().muted)
                            .size(9.5),
                    );
                }
                ui.add_space(4.0);
                ScrollArea::vertical()
                    .id_salt("global_search_list")
                    .max_height(380.0)
                    .show(ui, |ui| {
                        for hit in &self.global_results {
                            let rel = rel_path(&self.root, &hit.path);
                            let label = format!("{rel}:{}  {}", hit.line, hit.preview);
                            if ui
                                .selectable_label(false, RichText::new(label).size(10.0))
                                .clicked()
                            {
                                pick = Some((hit.path.clone(), hit.line));
                            }
                        }
                    });
            });
        if submit {
            self.run_global_search();
        }
        if let Some((path, line)) = pick {
            self.open_document(path);
            if let Some(doc) = self.active_doc_mut() {
                doc.jump_line = Some(line);
            }
            self.show_global_search = false;
            self.global_is_references = false;
        } else {
            self.show_global_search = open;
            if !open {
                self.global_is_references = false;
            }
        }
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        if !self.show_shortcuts {
            return;
        }
        let mut open = true;
        egui::Window::new("快捷键")
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                for (k, v) in [
                    ("Ctrl+Z", "撤销"),
                    ("Ctrl+Y", "重做"),
                    ("Ctrl+X", "剪切"),
                    ("Ctrl+C", "复制"),
                    ("Ctrl+V", "粘贴"),
                    ("Ctrl+A", "全选"),
                    ("Ctrl+N", "新建文件"),
                    ("Ctrl+O", "打开文件"),
                    ("Ctrl+Shift+O", "打开项目"),
                    ("Ctrl+S", "保存"),
                    ("Ctrl+Shift+S", "另存为"),
                    ("Ctrl+W", "关闭文档"),
                    ("Ctrl+K", "检查"),
                    ("Ctrl+B", "构建"),
                    ("F5", "运行"),
                    ("Ctrl+F", "查找"),
                    ("F3 / Shift+F3", "下一个 / 上一个匹配"),
                    ("Ctrl+H", "查找并替换"),
                    ("Ctrl+G", "转到行"),
                    ("Ctrl+P", "快速打开文件"),
                    ("Ctrl+Shift+F", "项目内搜索"),
                    ("Shift+F12", "查找引用"),
                    ("F2", "重命名符号"),
                    ("Ctrl+Shift+I", "格式化文档"),
                    ("Ctrl+Tab", "切换文档"),
                    ("Ctrl+Shift+T", "切换主题"),
                    ("Ctrl+Shift+G", "Dfrisc 规范与标识"),
                ] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(k).color(pal().accent).size(11.0));
                        ui.label(RichText::new(v).color(pal().text).size(11.0));
                    });
                }
            });
        self.show_shortcuts = open;
    }

    fn error_window(&mut self, ctx: &egui::Context) {
        if self.dialog_error.is_none() {
            return;
        }
        let mut open = true;
        let msg = self.dialog_error.clone().unwrap_or_default();
        let mut acknowledged = false;
        egui::Window::new(APP_NAME)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .collapsible(false)
            .resizable(false)
            .show(ctx, |ui| {
                ui.label(RichText::new(msg).color(pal().red).size(11.5));
                if ui.button("确定").clicked() {
                    acknowledged = true;
                }
            });
        if !open || acknowledged {
            self.dialog_error = None;
        }
    }
}

// ---------------------------------------------------------------- 每帧渲染
impl eframe::App for IdeApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 任务栏图标：首帧窗口可能还没完全建好，设不上就下一帧再试（设上后是一次原子读）。
        taskbar::tick();
        // 主动开 AccessKit：默认要等 UIA/读屏客户端发 InitialTreeRequested 才建树，
        // 首次连上会有几帧是空树，读屏软件读到的就是"窗口，无内容"。
        // 这个调用只是置一个 flag，幂等，每帧调没有额外代价。
        ui.ctx().enable_accesskit();
        // 界面缩放覆盖：只给回归测试用（ANTUMBRA_UI_SCALE=1.5 之类），
        // 用来在 100%/150%/200% 三档下检查有没有压破布局，不必改系统 DPI 再重登。
        // 只在第一帧设一次，之后交还给用户自己的 Ctrl+加号缩放。
        {
            static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
            static APPLIED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
            let s = *SCALE.get_or_init(|| {
                std::env::var("ANTUMBRA_UI_SCALE")
                    .ok()
                    .and_then(|v| v.trim().parse::<f32>().ok())
                    .filter(|v| *v >= 0.5 && *v <= 4.0)
                    .unwrap_or(0.0)
            });
            if s > 0.0 && APPLIED.set(()).is_ok() {
                ui.ctx().set_zoom_factor(s);
            }
        }
        self.frame_tick(ui.ctx());
        // 用户没选过主题时跟系统高对比度开关走；选过就尊重选择，不再插手。
        if let Some(want) = system_theme_wish() {
            if want != self.theme {
                self.theme = want;
                apply_theme(ui.ctx(), want);
                self.status = format!("跟随系统高对比度：{}", want.label());
            }
        }
        self.handle_close(ui.ctx());
        // 字号按文件类型：切标签先套回该类的值，再处理 Ctrl+滚轮。
        self.sync_font_kind();
        self.font_wheel(ui.ctx());
        self.detect_pasted_path(ui.ctx());
        self.poll_single_instance();
        self.poll_job();
        self.poll_scan();
        self.poll_open_documents();
        self.poll_fmt();
        self.poll_search();
        if self.scan_pending {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        if self.search_pending {
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }
        // 有任务在跑：状态行与实时输出都要动，主动要帧，否则要等下一次鼠标动作。
        if self.busy {
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        }
        self.poll_debug();
        // 诊断自带文件路径，点击会先打开对应文件，所以切标签不用清。
        // 以前切换就清空，导致“切回去看一眼再切回来，错误页空了”，
        // 还得为了看一眼重新编译一遍。
        self.active_seen = self.active;
        if self.debug.is_some() && self.show_test_deck {
            self.test_deck(ui.ctx());
            if self.busy || self.debug_session.is_some() {
                ui.ctx().request_repaint_after(Duration::from_millis(80));
            }
            return;
        }
        self.autosave_tick();
        self.backup_tick();
        self.check_external_changes();
        // 外部编辑器/git 改文件不会通知 IDE：空闲时每秒醒来一次看盘。
        ui.ctx().request_repaint_after(Duration::from_secs(1));
        self.auto_check_tick();
        self.handle_shortcuts(ui.ctx());
        self.command_palette(ui.ctx());
        self.first_run_window(ui.ctx());
        self.title_bar(ui);
        self.menu_bar(ui);
        self.toolbar(ui);
        self.debug_bar(ui);
        if self.debug_session.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(80));
        }
        self.status_bar(ui);
        self.output_panel(ui);
        self.solution_panel(ui);
        self.inspector_panel(ui);
        self.editor_panel(ui);
        Self::resize_edges(ui);
        self.pending_modal(ui.ctx());
        self.settings_window(ui.ctx());
        self.krait_props_window(ui.ctx());
        self.rename_window(ui.ctx());
        self.new_project_window(ui.ctx());
        self.dll_wizard_window(ui.ctx());
        self.krait_run_window(ui.ctx());
        self.goto_window(ui.ctx());
        self.quick_open_window(ui.ctx());
        self.global_search_window(ui.ctx());
        self.about_window(ui.ctx());
        self.crash_report_window(ui.ctx());
        self.recovery_window(ui.ctx());
        self.dfrisc_guide_window(ui.ctx());
        self.shortcuts_window(ui.ctx());
        self.error_window(ui.ctx());
        self.debug_splash_window(ui.ctx());
        self.debug_tools_window(ui.ctx());
        self.layout_overlay(ui.ctx());
        // 命令总线：截图落地和请求处理都放在画完之后，不打断本帧布局。
        self.bus_screenshot_event(ui.ctx());
        self.bus_tick(ui.ctx());
    }
}

fn editable_strings(ui: &mut egui::Ui, items: &mut Vec<String>) {
    let mut remove: Option<usize> = None;
    for (i, item) in items.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            let resp = ui.add(TextEdit::singleline(item).desired_width(420.0));
            let _ = text_edit_context_menu(ui.ctx(), &resp, item);
            if ui.small_button("x").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        items.remove(i);
    }
    if ui.button("+ 添加").clicked() {
        items.push(String::new());
    }
}

/// 跑一次 `kc fmt` 并把结果读回来。界面线程和后台线程调的是同一个实现，
/// 免得测试走一条、真实路径走另一条。
fn run_kc_fmt(kc: &Path, root: &Path, path: &Path) -> Result<String, String> {
    let mut cmd = Command::new(kc);
    cmd.current_dir(root);
    cmd.arg("fmt").arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("无法运行 kc fmt：{e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = stderr
            .lines()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("kc fmt 返回非 0，且没有说明");
        return Err(first.to_string());
    }
    fs::read_to_string(path).map_err(|e| format!("格式化后读回失败：{e}"))
}

/// 工作区决定树里该出现哪门语言的文件：Penumbra 工程不摊 `.krt`，Krait 工程
/// 不摊 `.pnb`。纯目录（Files）保持原样，由文件自己的扩展名决定怎么检查。
fn filter_files_for_workspace(all: Vec<PathBuf>, workspace: &Workspace) -> Vec<PathBuf> {
    let lang = match workspace {
        Workspace::Penumbra(_) => Some(Lang::Penumbra),
        Workspace::Krait(_) => Some(Lang::Krait),
        Workspace::Files => None,
    };
    filter_files_for_lang(all, lang)
}

fn filter_files_for_lang(all: Vec<PathBuf>, lang: Option<Lang>) -> Vec<PathBuf> {
    match lang {
        Some(Lang::Penumbra) => all
            .into_iter()
            .filter(|path| !ide_krait::is_krait_path(path))
            .collect(),
        Some(Lang::Krait) => all
            .into_iter()
            .filter(|path| ide_krait::is_krait_path(path))
            .collect(),
        None => all,
    }
}

fn build_tree(files: &[PathBuf], root: &Path) -> Vec<FsNode> {
    fn insert(items: &mut Vec<FsNode>, parts: &[String], path: &Path) {
        if parts.is_empty() {
            return;
        }
        if parts.len() == 1 {
            items.push(FsNode::File(path.to_path_buf(), parts[0].clone()));
            return;
        }
        if let Some(FsNode::Dir(name, children)) = items
            .iter_mut()
            .find(|n| matches!(n, FsNode::Dir(n, _) if n == &parts[0]))
        {
            let _ = name;
            insert(children, &parts[1..], path);
            return;
        }
        let mut children = Vec::new();
        insert(&mut children, &parts[1..], path);
        items.push(FsNode::Dir(parts[0].clone(), children));
    }
    let mut nodes = Vec::new();
    for p in files {
        let rel = p
            .strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .replace('\\', "/");
        let parts: Vec<String> = rel.split('/').map(|s| s.to_string()).collect();
        insert(&mut nodes, &parts, p);
    }
    sort_nodes(&mut nodes);
    nodes
}

/// 兜底：无论窗口是正常关、panic 还是被进程管理器收走，
/// 退出时都不留子进程。正常的“文件 → 退出”和关窗路径已经提前调过，
/// 这里是最后一道网。
// ---------------------------------------------------------------- 退出清理
impl Drop for IdeApp {
    fn drop(&mut self) {
        self.stop_background_processes();
    }
}

fn sort_nodes(nodes: &mut [FsNode]) {
    nodes.sort_by(|a, b| match (a, b) {
        (FsNode::Dir(a, _), FsNode::Dir(b, _)) => a.to_lowercase().cmp(&b.to_lowercase()),
        (FsNode::Dir(_, _), FsNode::File(_, _)) => std::cmp::Ordering::Less,
        (FsNode::File(_, _), FsNode::Dir(_, _)) => std::cmp::Ordering::Greater,
        (FsNode::File(_, a), FsNode::File(_, b)) => a.to_lowercase().cmp(&b.to_lowercase()),
    });
    for n in nodes {
        if let FsNode::Dir(_, children) = n {
            sort_nodes(children);
        }
    }
}

fn char_to_byte(code: &str, char_idx: usize) -> usize {
    code.char_indices()
        .nth(char_idx)
        .map(|(i, _)| i)
        .unwrap_or(code.len())
}

fn byte_to_char(code: &str, byte: usize) -> usize {
    code[..byte.min(code.len())].chars().count()
}

// ——— 多光标（A3）的地基 ———
//
// egui 的 `TextEdit` 只有一条光标，想在它上面做多光标有两条路：
// ① 自建编辑内核；② 保持单光标可编辑，把"其他光标"当成需要**同步施加**的编辑点。
// 这里走 ②：TextEdit 照常处理主光标，我们每帧比对"改动前/后"的文本，
// 求出这一次编辑的 (位置, 删了几个字符, 插了什么)，再在每个副光标处重放一遍。
// 好处是不用接管输入法、撤销、选区；代价是撤销只会撤销主光标那一次（已在清单里写明）。

/// `(起始 char 下标, 删掉的字符数, 插入的字符串)`：编辑前后文本的最小差异。
/// 用公共前缀 + 公共后缀定位，单次编辑事件下结果唯一。
fn text_edit_delta(before: &[char], after: &[char]) -> Option<(usize, usize, String)> {
    if before == after {
        return None;
    }
    let mut p = 0usize;
    while p < before.len() && p < after.len() && before[p] == after[p] {
        p += 1;
    }
    let mut s = 0usize;
    while s < before.len() - p
        && s < after.len() - p
        && before[before.len() - 1 - s] == after[after.len() - 1 - s]
    {
        s += 1;
    }
    let removed = before.len() - p - s;
    let inserted: String = after[p..after.len() - s].iter().collect();
    Some((p, removed, inserted))
}

/// `(行, 列)`：行列都从 0 数，列按字符数算（制表符算 1 列，够用）。
fn line_col_of(chars: &[char], idx: usize) -> (usize, usize) {
    let idx = idx.min(chars.len());
    let mut line = 0usize;
    let mut col = 0usize;
    for &c in &chars[..idx] {
        if c == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// `(行, 列)` → char 下标；列超出该行长度时贴到行尾。
fn offset_of_line_col(chars: &[char], line: usize, col: usize) -> usize {
    let mut cur_line = 0usize;
    let mut i = 0usize;
    while i < chars.len() && cur_line < line {
        if chars[i] == '\n' {
            cur_line += 1;
        }
        i += 1;
    }
    let mut c = 0usize;
    while i < chars.len() && chars[i] != '\n' && c < col {
        i += 1;
        c += 1;
    }
    i
}

/// 把主光标这一帧的编辑重放到每条副光标上（A3）。
///
/// 先按主编辑的位移把副光标搬到"新文本坐标系"，再从后往前施加，
/// 否则前面的插入会把后面的下标顶偏。删除按"光标前 N 个字符"处理，
/// 与退格一致；跨行删除时按实际字符数退，不会吃掉换行之外的东西。
fn mirror_edit_to_carets(carets: &mut Vec<usize>, before: &[char], after: &mut String) {
    let now: Vec<char> = after.chars().collect();
    let Some((p, removed, inserted)) = text_edit_delta(before, &now) else {
        return;
    };
    let ins_len = inserted.chars().count();
    let mut mapped: Vec<usize> = Vec::with_capacity(carets.len());
    for &c in carets.iter() {
        // 主编辑在 c 之前：整段位移；正好压在 c 上：塌到编辑起点。
        let shifted = if c >= p + removed {
            c + ins_len - removed
        } else if c > p {
            p
        } else {
            c
        };
        mapped.push(shifted.min(now.len()));
    }
    mapped.sort_unstable();
    mapped.dedup();

    let mut text: Vec<char> = now;
    // 从后往前，保证还没处理的下标不受影响。
    for idx in (0..mapped.len()).rev() {
        let at = mapped[idx].min(text.len());
        if ins_len > 0 {
            for (k, ch) in inserted.chars().enumerate() {
                text.insert(at + k, ch);
            }
            mapped[idx] = at + ins_len;
        } else if removed > 0 {
            let start = at.saturating_sub(removed);
            let end = at.min(text.len());
            if start < end {
                text.drain(start..end);
            }
            mapped[idx] = start;
        }
    }
    *after = text.into_iter().collect();
    *carets = mapped;
}

/// 取 `char_idx` 所在行的缩进（行首空白），用于回车自动缩进。
fn current_indent(code: &str, char_idx: usize) -> String {
    let byte = char_to_byte(code, char_idx);
    let line_start = code[..byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
    code[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

fn line_char_index(code: &str, line: usize) -> usize {
    // 按真正的 `\n` 数行：CRLF 文件里每行有两个字符，用 `lines()` 的
    // 行宽累加会少算一个 `\r`，行号越大偏得越多（跳到第 100 行会落到第 95 行）。
    if line <= 1 {
        return 0;
    }
    let mut chars = 0usize;
    let mut seen = 1usize;
    for ch in code.chars() {
        if ch == '\n' {
            seen += 1;
            if seen == line {
                return chars + 1;
            }
        }
        chars += 1;
    }
    chars
}

/// ASCII 大小写不敏感的单次查找；中文/UTF-8 字节保持不变，返回原串中的字节区间。
fn find_range_in(
    code: &str,
    query: &str,
    start: usize,
    forward: bool,
    wrap: bool,
) -> Option<(usize, usize)> {
    if query.is_empty() {
        return None;
    }
    let hay = code.to_ascii_lowercase();
    let needle = query.to_ascii_lowercase();
    let bound = start.min(code.len());
    let found = if forward {
        hay[bound..]
            .find(&needle)
            .map(|offset| bound + offset)
            .or_else(|| wrap.then(|| hay.find(&needle)).flatten())
    } else {
        hay[..bound]
            .rfind(&needle)
            .or_else(|| wrap.then(|| hay.rfind(&needle)).flatten())
    };
    found.map(|start| (start, start + needle.len()))
}

fn sanitize_name(name: &str) -> String {
    name.trim()
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 新建 Krait 工程：`<名字>.kproj` + `krait.toml` + `src/main.krt`。
/// 三件东西都是 `kc` 直接认的默认形态，建完就能 F5 跑起来。
fn create_krait_project(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let proj = dir.join(format!("{name}.kproj"));
    if proj.exists() {
        return Err(format!("项目已存在：{}", proj.display()));
    }
    if !ide_rename::valid_ident(name) {
        return Err("Krait 模块名必须是合法标识符（字母或下划线开头）".into());
    }
    let src_dir = dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("创建源码目录失败：{e}"))?;
    let kproj = format!(
        "{{\n  \"name\": \"{name}\",\n  \"src\": \"src\",\n  \"outDir\": \"build\"\n}}\n"
    );
    fs::write(&proj, kproj).map_err(|e| format!("写不了工程文件：{e}"))?;
    let toml = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
    fs::write(dir.join("krait.toml"), toml).map_err(|e| format!("写不了 krait.toml：{e}"))?;
    let main = format!(
        "module {name};\n\ndef main() returns int {{\n    Print(\"hello from {name}\");\n    return 0;\n}}\n"
    );
    fs::write(src_dir.join("main.krt"), main).map_err(|e| format!("写不了 main.krt：{e}"))?;
    Ok(proj)
}

fn setup_style(ctx: &egui::Context, mode: ThemeMode) {
    let mut fonts = FontDefinitions::default();
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts
            .font_data
            .insert("ui".into(), FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "ui".into());
    }
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\simhei.ttf") {
        fonts
            .font_data
            .insert("cjk".into(), FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .push("cjk".into());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("cjk".into());
    }
    if let Ok(bytes) = fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts
            .font_data
            .insert("code".into(), FontData::from_owned(bytes).into());
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "code".into());
    }
    ctx.set_fonts(fonts);

    apply_theme(ctx, mode);
}

fn apply_theme(ctx: &egui::Context, mode: ThemeMode) {
    THEME.store(mode.id(), Ordering::Relaxed);
    let p = pal();
    let mut visuals = if mode.is_dark() {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    visuals.override_text_color = Some(p.text);
    visuals.panel_fill = p.panel;
    visuals.window_fill = p.panel;
    visuals.extreme_bg_color = p.editor_bg;
    visuals.faint_bg_color = p.panel_alt;
    visuals.selection.bg_fill = p.accent_dim;
    visuals.selection.stroke = egui::Stroke::new(1.0, p.selection_text);
    visuals.hyperlink_color = p.accent;
    visuals.window_stroke = egui::Stroke::new(1.0, p.border);
    visuals.window_corner_radius = egui::CornerRadius::same(0);
    visuals.menu_corner_radius = egui::CornerRadius::same(2);
    visuals.widgets.inactive.bg_fill = p.panel_alt;
    visuals.widgets.inactive.weak_bg_fill = p.panel_alt;
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = egui::Stroke::new(1.0, p.text);
    visuals.widgets.inactive.corner_radius = egui::CornerRadius::same(2);
    visuals.widgets.hovered.bg_fill = p.hover;
    visuals.widgets.hovered.weak_bg_fill = p.hover;
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, p.border);
    visuals.widgets.hovered.fg_stroke = egui::Stroke::new(1.0, p.text);
    visuals.widgets.hovered.corner_radius = egui::CornerRadius::same(2);
    visuals.widgets.active.bg_fill = p.accent_dim;
    visuals.widgets.active.weak_bg_fill = p.accent_dim;
    visuals.widgets.active.fg_stroke = egui::Stroke::new(1.0, p.selection_text);
    visuals.widgets.active.corner_radius = egui::CornerRadius::same(2);
    visuals.widgets.noninteractive.corner_radius = egui::CornerRadius::same(2);
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, p.border);
    visuals.widgets.noninteractive.fg_stroke = egui::Stroke::new(1.0, p.text);

    // 高对比度把描边加粗到 2px：1px 白框在缩放屏上会糊成灰。
    if mode == ThemeMode::Contrast {
        visuals.window_stroke = egui::Stroke::new(2.0, p.border);
        visuals.widgets.inactive.bg_stroke = egui::Stroke::new(2.0, p.border);
        visuals.widgets.hovered.bg_stroke = egui::Stroke::new(2.0, p.border);
        visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(2.0, p.border);
        visuals.selection.bg_fill = p.accent;
        visuals.selection.stroke = egui::Stroke::new(1.0, p.text);
    }

    let (preference, theme) = if mode.is_dark() {
        (egui::ThemePreference::Dark, egui::Theme::Dark)
    } else {
        (egui::ThemePreference::Light, egui::Theme::Light)
    };
    ctx.set_theme(preference);
    ctx.set_visuals_of(theme, visuals);

    let mut style = (*ctx.style_of(theme)).clone();
    style.spacing.item_spacing = egui::vec2(6.0, 4.0);
    style.spacing.button_padding = egui::vec2(8.0, 2.0);
    style.spacing.interact_size.y = 22.0;
    style.spacing.menu_margin = egui::Margin::same(4);
    style.spacing.scroll.floating = false;
    style.spacing.scroll.foreground_color = false;
    style.spacing.scroll.bar_width = 10.0;
    style.spacing.scroll.bar_inner_margin = 0.0;
    style.spacing.scroll.bar_outer_margin = 0.0;
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(12.0));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(10.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(13.5));
    ctx.set_style_of(theme, style);
    ctx.send_viewport_cmd(egui::ViewportCommand::SetTheme(if mode.is_dark() {
        egui::SystemTheme::Dark
    } else {
        egui::SystemTheme::Light
    }));
    ctx.request_repaint();
}


fn find_compiler(root: &Path) -> PathBuf {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let mut candidates = Vec::new();
    if let Some(dir) = &exe_dir {
        candidates.push(dir.join("pnb.exe"));
        if let Some(parent) = dir.parent() {
            candidates.push(parent.join("pnb.exe"));
        }
    }
    candidates.push(root.join("target/debug/pnb.exe"));
    candidates.push(root.join("target/release/pnb.exe"));
    candidates.push(PathBuf::from("pnb.exe"));
    for c in candidates {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from("pnb.exe")
}

fn find_kc(root: &Path) -> PathBuf {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let mut candidates = Vec::new();
    if let Some(dir) = &exe_dir {
        candidates.push(dir.join("kc.exe"));
        // exe 在 target/{debug,release}，仓库根在往上两三层；双击启动时 cwd 不可靠，
        // 所以沿 exe 的祖先目录找 krait/target 下的 kc.exe。
        for anc in dir.ancestors().skip(1).take(4) {
            candidates.push(anc.join("kc.exe"));
            // 逐段 join 而不是塞一个带 `/` 的长串：Windows 上后者会把正斜杠原样留在
            // 显示路径里，状态栏与日志里看着像另一套路径风格。
            let krait = anc.join("krait");
            candidates.push(krait.join("target").join("debug").join("kc.exe"));
            candidates.push(krait.join("target").join("release").join("kc.exe"));
            candidates.push(krait.join("kc.exe"));
        }
    }
    let repo_krait = root.join("krait").join("target");
    candidates.push(repo_krait.join("debug").join("kc.exe"));
    candidates.push(repo_krait.join("release").join("kc.exe"));
    candidates.push(PathBuf::from("kc.exe"));
    for c in candidates {
        if c.is_file() {
            return c;
        }
    }
    PathBuf::from("kc.exe")
}

fn scan_project_files(cfg: Option<&project::ProjectConfig>, root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let exclude: HashSet<String> = cfg
        .map(|c| c.exclude.iter().cloned().collect())
        .unwrap_or_else(|| {
            ["target", "build", ".git", ".vscode", ".idea"]
                .iter()
                .map(|s| s.to_string())
                .collect()
        });
    if let Some(c) = cfg {
        for src in &c.sources {
            let dir = project::resolve(root, src);
            if dir.is_dir() {
                walk_files(&dir, &mut out, &exclude, 0);
            }
        }
    } else {
        walk_files(root, &mut out, &exclude, 0);
    }
    out.sort();
    out.dedup();
    out
}

/// 只有本仓库这种“工具链自带示例”的目录才该把 `examples/` 藏起来：
/// 那里的示例是给验证脚本用的，混在用户工程里会被误当成自己的代码。
/// 用户自己的项目里叫 `examples` 的目录是正经代码，瞎藏等于丢文件。
fn examples_are_toolchain_examples(root: &Path) -> bool {
    // 只对“本仓库自己的工具链根目录”折叠 examples/。
    // 以前只认 `dev/examples`，用户工程里只要有个同名目录，
    // 自己的 examples/ 就会被整棵藏掉。
    root.join("dev/tools/verify-all.ps1").is_file()
        && root.join("src/bin/antumbra.rs").is_file()
        && root.join("Cargo.toml").is_file()
}

fn visible_files(
    all: Vec<PathBuf>,
    root: &Path,
    entry: Option<&Path>,
    show_examples: bool,
) -> Vec<PathBuf> {
    if show_examples || !examples_are_toolchain_examples(root) {
        return all;
    }
    all.into_iter()
        .filter(|path| {
            if entry == Some(path.as_path()) {
                return true;
            }
            let rel = path.strip_prefix(root).unwrap_or(path);
            !rel.components().any(|part| {
                part.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case("examples")
            })
        })
        .collect()
}

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>, exclude: &HashSet<String>, depth: usize) {
    if depth > 14 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if exclude.contains(&name) || name.starts_with('.') {
                continue;
            }
            walk_files(&path, out, exclude, depth + 1);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("pnb") | Some("pnbi") | Some("pnbform") | Some("viproj")
                | Some("krt") | Some("kproj")
        ) {
            out.push(path);
        }
    }
}

/// 目录里的 `.kproj`：只认一层，按名字排序取第一个，避免随机挑到多工程目录里的任意一个。
fn find_krait_in_dir(dir: &Path) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("kproj"))
        })
        .collect();
    found.sort();
    found.into_iter().next()
}

/// 快速打开的模糊匹配：按顺序能凑出 query 就算命中，顺带算一个分数。
///
/// 打分规则（刻意保持简单，能解释清楚比"聪明"重要）：
///   · 起始位置、词首（`/`、`_`、`-`、`.` 之后）命中 → +8
///   · 紧挨着上一个命中 → +10；断开的每个 -6
/// 这样"main"命中"main.pnb"一定排在命中"m-a-i-n.pnb"前面：
/// 连成一片比零散命中更像用户想找的那个文件。
/// 返回的 mask 和传入 text 的字符一一对应，给高亮用。
fn fuzzy_score(text: &str, query: &str) -> Option<(i32, Vec<bool>)> {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars.iter().flat_map(|c| c.to_lowercase()).collect();
    let q: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    if q.is_empty() {
        return Some((0, Vec::new()));
    }
    // 大小写折叠可能改变字符数（极少见），对不上就退回原文比较，不做高亮。
    let (hay, exact_len) = if lower.len() == chars.len() {
        (lower, true)
    } else {
        (chars.clone(), false)
    };
    let mut mask = vec![false; chars.len()];
    let mut score = 0i32;
    let mut hi = 0usize;
    let mut prev_hit: Option<usize> = None;
    for &qc in &q {
        let mut found = None;
        while hi < hay.len() {
            if hay[hi] == qc {
                found = Some(hi);
                hi += 1;
                break;
            }
            hi += 1;
        }
        let at = found?;
        if exact_len {
            mask[at] = true;
        }
        let boundary = at == 0
            || matches!(hay[at - 1], '/' | '\\' | '_' | '-' | '.' | ' ');
        score += if boundary { 8 } else { 2 };
        if let Some(p) = prev_hit {
            score += if p + 1 == at { 10 } else { -6 };
        }
        prev_hit = Some(at);
    }
    // 越短越靠前，但不至于让一个短路径盖过一堆词首命中。
    score -= (chars.len() as i32) / 4;
    Some((score.max(0), mask))
}

/// 把命中字符刷成强调色，其余按正文色排在同一行里。
fn fuzzy_job(text: &str, mask: &[bool], base: egui::Color32, hit: egui::Color32) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let mut run = String::new();
    let mut run_hit = mask.first().copied().unwrap_or(false);
    let flush = |job: &mut egui::text::LayoutJob, run: &mut String, on: bool| {
        if run.is_empty() {
            return;
        }
        let color = if on { hit } else { base };
        job.append(
            run.as_str(),
            0.0,
            egui::TextFormat::simple(FontId::monospace(11.0), color),
        );
        run.clear();
    };
    for (i, ch) in text.chars().enumerate() {
        let on = mask.get(i).copied().unwrap_or(false);
        if on != run_hit {
            flush(&mut job, &mut run, run_hit);
            run_hit = on;
        }
        run.push(ch);
    }
    flush(&mut job, &mut run, run_hit);
    job
}

fn rel_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
        .replace('\\', "/")
}

/// 光标（字符下标）所在的标识符范围 `[起, 止)`。
///
/// 和 `ident_at_line` 的区别是：这里按整份文本算下标，给 Ctrl+D 这类
/// 需要"选区落在全文哪个位置"的操作使用。
fn word_span_at(chars: &[char], at: usize) -> Option<(usize, usize)> {
    if chars.is_empty() {
        return None;
    }
    let ident = is_ident_continue;
    let mut i = at.min(chars.len().saturating_sub(1));
    if !ident(chars[i]) && i > 0 && ident(chars[i - 1]) {
        i -= 1;
    }
    if !ident(chars[i]) {
        return None;
    }
    let mut s = i;
    while s > 0 && ident(chars[s - 1]) {
        s -= 1;
    }
    let mut e = i;
    while e < chars.len() && ident(chars[e]) {
        e += 1;
    }
    Some((s, e))
}

/// 同一份文件里既有 Tab 起头的行、又有空格起头的行。
///
/// 只扫前 4000 行：超过这个量级的文件本来就该走格式化，逐行扫全文件
/// 会在每次重绘时白白吃掉几毫秒。
fn has_mixed_indent(code: &str) -> bool {
    let mut tab = false;
    let mut space = false;
    for line in code.lines().take(4000) {
        if line.starts_with('\t') {
            tab = true;
        } else if line.starts_with(' ') {
            space = true;
        }
        if tab && space {
            return true;
        }
    }
    false
}

/// 拖进项目树的文件怎么"真正加入工程"（E19）。
///
/// 规则：
/// - 已经在工程目录里：只登记，不复制；
/// - 在工程外：复制进工程根目录；同名且内容不同就退到 `名字_2.pnb`、`名字_3.pnb`；
/// - 登记 = 写进 `.pnbproj` 的 `[modules] files`，同一个文件重复拖不会写两遍；
/// - 只登记 `.pnb`（别的类型塞进 modules 会让构建失败，调用方只打开不登记）。
fn adopt_file_into_project(
    cfg: &mut project::ProjectConfig,
    path: &Path,
) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .ok_or_else(|| "拖入的路径没有文件名".to_string())?;
    let dest = if path.starts_with(&cfg.root) {
        path.to_path_buf()
    } else {
        let mut dest = cfg.root.join(name);
        if dest.exists() && !same_file_bytes(&dest, path) {
            let stem = Path::new(name)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("file");
            let ext = Path::new(name).extension().and_then(|s| s.to_str());
            let mut k = 2usize;
            loop {
                let cand = match ext {
                    Some(e) => cfg.root.join(format!("{stem}_{k}.{e}")),
                    None => cfg.root.join(format!("{stem}_{k}")),
                };
                if !cand.exists() || same_file_bytes(&cand, path) {
                    dest = cand;
                    break;
                }
                k += 1;
                if k > 99 {
                    return Err("工程根下同名文件太多，放弃复制".into());
                }
            }
        }
        if !dest.exists() {
            fs::copy(path, &dest).map_err(|e| format!("复制到工程目录失败：{e}"))?;
        }
        dest
    };
    let rel = dest
        .strip_prefix(&cfg.root)
        .map_err(|_| "算不出文件在工程内的相对路径".to_string())?
        .to_string_lossy()
        .replace('\\', "/");
    if !cfg.modules.iter().any(|m| m == &rel) {
        cfg.modules.push(rel);
        cfg.save()?;
    }
    Ok(dest)
}

/// 两个文件内容是否相同（拖入同名文件时用来避免多复制一份）。
/// 读失败按"不同"处理：宁可多一个副本，也不要静默覆盖别人的文件。
fn same_file_bytes(a: &Path, b: &Path) -> bool {
    match (fs::read(a), fs::read(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}


/// 前 4000 行里全角空格（U+3000）的个数，最多数到 99（再多没必要精确）。
///
/// 词法层已经把全角空格当空白放过，不再报错（A1），所以这里只负责"让人看见"：
/// 它和半角空格在编辑器里几乎一样宽，不说一句就会被带到提交里。
/// 与 `has_mixed_indent` 一样限 4000 行，避免每次重绘扫大文件。
fn fullwidth_space_count(code: &str) -> usize {
    let mut n = 0usize;
    for line in code.lines().take(4000) {
        n += line.chars().filter(|c| *c == '\u{3000}').count();
        if n >= 99 {
            return 99;
        }
    }
    n
}

/// 在资源管理器里选中这个文件；文件不在时退一步打开它所在目录。
fn reveal_in_explorer(ctx: &egui::Context, path: &Path) {
    let target = if path.exists() {
        format!("/select,\"{}\"", path.display())
    } else if let Some(dir) = path.parent() {
        dir.display().to_string()
    } else {
        return;
    };
    if std::process::Command::new("explorer.exe")
        .arg(&target)
        .spawn()
        .is_err()
    {
        ctx.copy_text(path.display().to_string());
    }
}

fn starter_code() -> String {
    "namespace app.main;\n\nusing System.Console as con;\n\nResult<(), WinError> Main() {\n    con.WriteLine(w\"Hello, Penumbra!\");\n    Ok(())\n}\n".into()
}

fn krait_starter_code() -> String {
    "module app.main;\n\nstatic def main() returns int {\n    Print(\"Hello, Krait!\");\n    return 0;\n}\n".into()
}

fn line_col(code: &str, char_index: usize) -> (usize, usize) {
    let mut line = 1;
    let mut col = 1;
    for (i, ch) in code.chars().enumerate() {
        if i >= char_index {
            break;
        }
        if ch == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

fn line_color(line: &str) -> Color32 {
    let head = line.trim_start();
    if line.contains("检查通过") || line.contains("构建成功") || line.contains("结果 Ok") {
        pal().green
    } else if line.contains("error[")
        || line.contains("error")
        // kc 的诊断行是 `  错误 K-…`，没有英文 error/warning；
        // 只认首词，免得把“0 个错误”这类汇总行也染红。
        || head.starts_with("错误")
    {
        pal().red
    } else if line.contains("warning") || head.starts_with("提示") || head.starts_with("警告") {
        pal().amber
    } else if line.starts_with('[') {
        pal().muted
    } else {
        pal().text
    }
}

fn highlight(code: &str, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut i = 0usize;
    let len = code.len();
    while i < len {
        let rest = &code[i..];
        if rest.starts_with("//") {
            let end = rest.find('\n').map(|n| i + n).unwrap_or(len);
            append(&mut job, &code[i..end], pal().comment, size, false);
            i = end;
            continue;
        }
        if rest.starts_with("w\"") {
            let end = string_end(code, i + 2);
            append(&mut job, &code[i..end], pal().string, size, false);
            i = end;
            continue;
        }
        // 反引号模板串：`…${expr}…`，整段按字符串着色。
        if rest.starts_with('`') {
            let end = code[i + 1..]
                .find('`')
                .map(|n| i + 2 + n)
                .unwrap_or(len);
            append(&mut job, &code[i..end], pal().string, size, false);
            i = end;
            continue;
        }
        // C# 形插值串 $"…" 仍按字符串着色。
        if rest.starts_with("$\"") {
            let end = string_end(code, i + 2);
            append(&mut job, &code[i..end], pal().string, size, false);
            i = end;
            continue;
        }
        if rest.starts_with('"') {
            let end = string_end(code, i + 1);
            append(&mut job, &code[i..end], pal().string, size, false);
            i = end;
            continue;
        }
        let ch = match rest.chars().next() {
            Some(c) => c,
            None => break,
        };
        if ch.is_whitespace() {
            let end = rest
                .char_indices()
                .find(|(_, c)| !c.is_whitespace())
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            append(&mut job, &code[i..end], pal().text, size, false);
            i = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = rest
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '.' || *c == '_'))
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            append(&mut job, &code[i..end], pal().number, size, false);
            i = end;
            continue;
        }
        if is_ident_start(ch) {
            let end = rest
                .char_indices()
                .find(|(_, c)| !is_ident_continue(*c))
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            let word = &code[i..end];
            // 内置类型与"首字母大写的标识符"同色：两者在语言里都是类型名。
            let is_type = BUILTIN_TYPES.contains(&word)
                || word.chars().next().is_some_and(|c| c.is_ascii_uppercase());
            let color = if KEYWORDS.contains(&word) {
                pal().keyword
            } else if is_type {
                pal().ty
            } else {
                let next = code[end..].trim_start();
                if next.starts_with('(') {
                    pal().func
                } else {
                    pal().text
                }
            };
            append(
                &mut job,
                word,
                color,
                size,
                word == "true" || word == "false" || word == "null",
            );
            i = end;
            continue;
        }
        append(
            &mut job,
            &code[i..i + ch.len_utf8()],
            pal().muted,
            size,
            false,
        );
        i += ch.len_utf8();
    }
    job
}

fn highlight_project(code: &str, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    for line in code.split_inclusive('\n') {
        let without_nl = line.trim_end_matches('\n');
        let trimmed = without_nl.trim_start();
        if trimmed.starts_with('#') {
            append(&mut job, without_nl, pal().comment, size, false);
        } else if trimmed.starts_with('[') && trimmed.ends_with(']') {
            append(&mut job, without_nl, pal().ty, size, false);
        } else if let Some(eq) = without_nl.find('=') {
            append(&mut job, &without_nl[..eq], pal().accent, size, false);
            let rhs = &without_nl[eq..];
            split_project_value(rhs, size, &mut job);
        } else {
            append(&mut job, without_nl, pal().text, size, false);
        }
        if line.ends_with('\n') {
            append(&mut job, "\n", pal().text, size, false);
        }
    }
    job
}

fn split_project_value(value: &str, size: f32, job: &mut LayoutJob) {
    let mut i = 0;
    let len = value.len();
    while i < len {
        let rest = &value[i..];
        let ch = rest.chars().next().unwrap();
        if ch == '"' {
            let end = string_end(value, i + 1);
            append(job, &value[i..end], pal().string, size, false);
            i = end;
        } else {
            append(job, &value[i..i + ch.len_utf8()], pal().muted, size, false);
            i += ch.len_utf8();
        }
    }
}

fn append(job: &mut LayoutJob, text: &str, color: Color32, size: f32, italics: bool) {
    if text.is_empty() {
        return;
    }
    job.append(
        text,
        0.0,
        TextFormat {
            font_id: FontId::monospace(size),
            color,
            italics,
            ..Default::default()
        },
    );
}

fn string_end(code: &str, mut i: usize) -> usize {
    let mut escaped = false;
    while i < code.len() {
        let ch = code[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' || ch == '\n' {
            break;
        }
    }
    i
}

fn is_ident_start(ch: char) -> bool {
    ch == '_' || ch.is_alphabetic()
}

fn is_ident_continue(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

/// 从一行里取出 `col`（0 起的字符下标）处的标识符。
///
/// 三条退路按顺序试：光标字符 → 左边一格 → 整行第一个标识符。
/// "查找引用"和"重命名"都调它，光标差一格不该让人以为功能坏了。
fn ident_at_line(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let ident = is_ident_continue;
    let mut i = col.min(chars.len().saturating_sub(1));
    if chars.get(i).copied().map(ident) != Some(true) && i > 0 {
        if chars.get(i - 1).copied().map(ident) == Some(true) {
            i -= 1;
        }
    }
    if chars.get(i).copied().map(ident) == Some(true) {
        let mut s = i;
        while s > 0 && ident(chars[s - 1]) {
            s -= 1;
        }
        let mut e = i;
        while e < chars.len() && ident(chars[e]) {
            e += 1;
        }
        return Some(chars[s..e].iter().collect());
    }
    let mut s = 0;
    while s < chars.len() && !ident(chars[s]) {
        s += 1;
    }
    let mut e = s;
    while e < chars.len() && ident(chars[e]) {
        e += 1;
    }
    if e > s {
        Some(chars[s..e].iter().collect())
    } else {
        None
    }
}

/// 任务栏与标题栏的窗口图标：用 IDE 自己的图，不用语言徽记。
///
/// 语言徽记（`penumbra-128.rgba`）留给窗口内的品牌水印与欢迎页；
/// 两者混用会让“IDE”和“解释器”在任务栏里长得一模一样，切窗口只能靠猜。
fn app_icon() -> egui::IconData {
    egui::IconData {
        rgba: include_bytes!("../../assets/dfrisc-ide-128.rgba").to_vec(),
        width: 128,
        height: 128,
    }
}

fn main() -> eframe::Result<()> {
    // 崩溃钩子要最先装：之后任何一处 panic（含窗口创建失败）都能落一份本地报告。
    // 报告只写 %LOCALAPPDATA%，不联网、不上传。
    ide_crash::install();
    ide_crash::note_op("进程启动");
    // 任务栏身份要在建窗之前定：晚一步，Windows 已经按"谁拉起的"分好组了，
    // 按钮上的图标就会是宿主的（终端/资源管理器），或者干脆空白。
    taskbar::set_app_id("Penumbra.AntumbraStudio");
    // 单实例（C14）：双击文件时，如果已经有一个 Antumbra 在跑，就把路径转给它并退出。
    // 守卫要活到进程结束，所以绑在 main 的局部变量上（`_instance` 不能是 `_`，否则立刻 drop）。
    let open_arg = env::args().skip(1).find(|a| !a.starts_with('-')).map(PathBuf::from);
    let _instance = match single_instance::claim() {
        Some(guard) => guard,
        None => {
            single_instance::forward(open_arg.as_ref());
            single_instance::focus_existing();
            return Ok(());
        }
    };
    // 无人值守自检入口：设置了该变量就立刻 panic 一次，用于验证报告字段齐全。
    // 默认不触发，正常用户永远碰不到。
    if std::env::var_os("ANTUMBRA_PANIC_SELFTEST").is_some() {
        ide_crash::note_op("selftest: 人为触发 panic");
        ide_crash::note_file(std::path::Path::new("selftest/样例.pnb"));
        panic!("selftest: 人为触发，用于验证崩溃报告字段齐全");
    }
    // 必须在创建窗口前声明 DPI 感知，否则进程被系统当作 DPI 无关程序：
    // winit 报告的是 125% 缩放后的物理像素，而 GL 表面只有逻辑尺寸，
    // 结果是整窗按 1.25 放大绘制，右侧与底部各被裁掉约 20%（窗口按钮、状态栏因此“看不见但能点”）。
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let debug = match test_mode::detect() {
        Some(Ok(auth)) => Some(auth),
        Some(Err(reason)) => test_mode::fail(&reason),
        None => None,
    };
    let title = if debug.is_some() {
        let exe = env::current_exe()
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .unwrap_or_else(|| "antumbra.exe".into());
        format!("{exe}「内部调试」")
    } else {
        APP_NAME.to_string()
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([1080.0, 680.0])
            .with_decorations(false)
            .with_maximized(true)
            .with_position([40.0, 30.0])
            .with_icon(app_icon())
            .with_title(title.clone()),
        ..Default::default()
    };
    let open = open_arg.clone();
    // 标题已经定稿（含「内部调试」后缀），任务栏那边按这个标题找窗口。
    taskbar::request(&title);
    eframe::run_native(
        APP_NAME,
        options,
        Box::new(move |cc| Ok(Box::new(IdeApp::new(cc, debug, open)) as Box<dyn eframe::App>)),
    )
}

