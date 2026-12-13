//! 图形界面：按 Windows 资源管理器的习惯做。
//!
//! 四块布局：顶部命令栏、地址栏（前进/后退/向上 + 面包屑 + 搜索）、
//! 左侧导航窗格（项目 / 工作区 / 快照 / 标签 / 对象库）、中间详细信息列表，
//! 下方是「差异 / 详细信息 / 原文」预览窗格，最底一条状态栏。
//!
//! 快照当文件夹用：双击进去就是那次保存的全部文件，再双击文件看原文，
//! 单击看差异。每个动作背后仍是 `core` 里的同一件事，界面不新增语义。

use crate::cli::human;
use crate::core::{fmt_time, Kind, Repo, Snapshot};
use eframe::egui;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 选中文件的预览：差异行、新增数、删除数、原文行、是否二进制
type FilePreview = (Vec<String>, usize, usize, Vec<String>, bool);

const ROW_H: f32 = 24.0;
const HDR_H: f32 = 26.0;
const GAP: f32 = 8.0;

const TOOLBAR_BG: Color32 = Color32::from_rgb(0xF3, 0xF3, 0xF3);
const PANEL_BG: Color32 = Color32::from_rgb(0xF7, 0xF8, 0xFA);
const WHITE: Color32 = Color32::WHITE;
const TEXT: Color32 = Color32::from_rgb(0x1F, 0x23, 0x28);
const MUTED: Color32 = Color32::from_rgb(0x5F, 0x66, 0x70);
const BORDER: Color32 = Color32::from_rgb(0xE1, 0xE4, 0xE8);
const SEL_BG: Color32 = Color32::from_rgb(0xCC, 0xE4, 0xF7);
const HOVER_BG: Color32 = Color32::from_rgb(0xEC, 0xF4, 0xFC);
const ZEBRA_BG: Color32 = Color32::from_rgb(0xFA, 0xFB, 0xFC);
const HDR_BG: Color32 = Color32::from_rgb(0xF0, 0xF2, 0xF5);
const BLUE: Color32 = Color32::from_rgb(0x0B, 0x61, 0xC8);
const GREEN: Color32 = Color32::from_rgb(0x1A, 0x7F, 0x37);
const RED: Color32 = Color32::from_rgb(0xCF, 0x22, 0x2E);
const AMBER: Color32 = Color32::from_rgb(0x9A, 0x67, 0x00);

/// 当前浏览的位置。标签页也是一种位置，和「打开某个文件夹」等价。
#[derive(Clone, PartialEq, Eq, Debug)]
enum View {
    Root,
    Label(String),
    Snapshot(String),
    Worktree,
    Objects,
}

impl View {
    fn is_snap_list(&self) -> bool {
        matches!(self, View::Root | View::Label(_))
    }
}

/// 列表怎么排布。资源管理器的「查看」就在这两档之间切：
/// 详细信息适合看时间/大小/标签，大图标适合"认图不认字"地扫一遍。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ListMode {
    Details,
    Tiles,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    Diff,
    Info,
    Text,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKey {
    Name,
    State,
    Time,
    Files,
    Size,
    Label,
    Id,
    Kind,
}

#[derive(Clone)]
struct SnapRow {
    id: String,
    msg: String,
    label: Option<String>,
    time: u64,
    files: usize,
    size: u64,
    auto: bool,
    head: bool,
}

#[derive(Clone)]
struct FileRow {
    path: String,
    kind: Option<Kind>,
    size: u64,
    hash: Option<String>,
}

/// 界面里的动作先收集、后执行：画的时候只读，避免借用打架。
enum Act {
    Nav(View),
    Back,
    Fwd,
    Up,
    Refresh,
    Init,
    PickFolder,
    RevealRoot,
    RevealPath(PathBuf),
    Save,
    Undo,
    SaveNote,
    SelectSnap(String),
    SelectFile(String),
    OpenSnap(String),
    OpenFile(String),
    AskRestore(String),
    Restore(String),
    Export(String),
    Copy(String),
    SetTab(DetailTab),
    ApplyLabel(String),
    ClearLabel,
    Verify,
    GcDry,
    GcReal,
    ToggleMaint(bool),
    FocusNote,
    FocusLabel,
    /// 地址栏里手敲了一个路径：换到这个目录当仓库根（资源管理器的 Ctrl+L）。
    OpenDir(PathBuf),
    /// 切换「详细信息 / 大图标」。
    SetMode(ListMode),
}

/// 图形界面状态。
///
/// 所有数据都从 `core` 现取，界面只缓存“这一帧要画的东西”：
/// 这样命令行改了仓库，图形界面刷新一下就能看到，不会两套状态打架。
pub struct App {
    repo: Option<Repo>,
    /// 新的在前
    history: Vec<Snapshot>,
    head: Option<String>,
    labels: Vec<String>,
    status: Vec<(String, Kind)>,
    unreadable: Vec<String>,
    work_sizes: BTreeMap<String, u64>,
    snap_sizes: BTreeMap<String, u64>,
    obj_stats: (usize, u64),

    view: View,
    back: Vec<View>,
    fwd: Vec<View>,

    sel_snap: Option<String>,
    sel_file: Option<String>,

    query: String,
    focus_search: bool,
    /// `Some(文本)` = 地址栏正在手敲路径；`None` = 正常的面包屑。
    addr_edit: Option<String>,
    /// 地址栏编辑框要不要抢焦点（刚按下 Ctrl+L 那一帧）。
    addr_focus: bool,
    /// 列表排布：详细信息 / 大图标。
    mode: ListMode,
    /// 上一次写进标题栏的文字。资源管理器会把当前目录写进标题，
    /// 这里跟着走，切换目录时任务栏预览也能看出人在哪。
    win_title: String,

    sort_key: SortKey,
    sort_asc: bool,
    file_sort: SortKey,
    file_sort_asc: bool,

    /// 上一帧画出来的行，给方向键导航用
    nav_snaps: Vec<String>,
    nav_files: Vec<String>,

    msg: String,

    tab: DetailTab,
    diff_path: Option<String>,
    diff_lines: Vec<String>,
    diff_add: usize,
    diff_del: usize,
    text_lines: Vec<String>,
    text_binary: bool,

    note_for: Option<String>,
    note_edit: String,
    focus_note: bool,
    label_input: String,
    focus_label: bool,

    confirm_restore: Option<String>,
    confirm_gc: Option<(usize, u64)>,
    show_maint: bool,
    maint_verify: Option<Vec<String>>,
    maint_msg: String,

    status_msg: String,
    status_at: f64,
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl App {
    /// 建界面：装字体、按系统主题选配色、把传入目录当仓库根打开。
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>) -> App {
        install_cjk(&cc.egui_ctx);
        install_style(&cc.egui_ctx);
        let cwd = initial.unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| ".".into()));
        // 找不到仓库也先指到这个目录：这样「初始化仓库」有地方可落。
        let repo = Some(Repo::find(&cwd).unwrap_or_else(|| Repo::at(cwd.clone())));
        let mut app = App {
            repo,
            history: Vec::new(),
            head: None,
            labels: Vec::new(),
            status: Vec::new(),
            unreadable: Vec::new(),
            work_sizes: BTreeMap::new(),
            snap_sizes: BTreeMap::new(),
            obj_stats: (0, 0),
            view: View::Root,
            back: Vec::new(),
            fwd: Vec::new(),
            sel_snap: None,
            sel_file: None,
            query: String::new(),
            focus_search: false,
            addr_edit: None,
            addr_focus: false,
            mode: ListMode::Details,
            win_title: String::new(),
            sort_key: SortKey::Time,
            sort_asc: false,
            file_sort: SortKey::Name,
            file_sort_asc: true,
            nav_snaps: Vec::new(),
            nav_files: Vec::new(),
            msg: String::new(),
            tab: DetailTab::Info,
            diff_path: None,
            diff_lines: Vec::new(),
            diff_add: 0,
            diff_del: 0,
            text_lines: Vec::new(),
            text_binary: false,
            note_for: None,
            note_edit: String::new(),
            focus_note: false,
            label_input: String::new(),
            focus_label: false,
            confirm_restore: None,
            confirm_gc: None,
            show_maint: false,
            maint_verify: None,
            maint_msg: String::new(),
            status_msg: String::new(),
            status_at: 0.0,
        };
        app.refresh();
        app
    }

    fn say(&mut self, s: impl Into<String>) {
        self.status_msg = s.into();
        self.status_at = now_secs();
    }

    // ── 数据 ────────────────────────────────────────────────────

    // ---------------------------------------------------------------- 数据刷新
    fn refresh(&mut self) {
        if let Some(r) = &self.repo {
            let mut h = r.history();
            h.reverse();
            self.history = h;
            self.head = r.head_id();
            self.labels = r.labels();
            let (st, bad) = r.status_detail().unwrap_or_default();
            self.status = st;
            self.unreadable = bad;
            self.work_sizes.clear();
            for (p, _) in &self.status {
                if let Ok(m) = std::fs::metadata(r.root.join(p)) {
                    self.work_sizes.insert(p.clone(), m.len());
                }
            }
            self.obj_stats = r.object_stats();
            self.snap_sizes.clear();
            for s in &self.history {
                let size: u64 = s.entries.values().map(|e| e.size).sum();
                self.snap_sizes.insert(s.id.clone(), size);
            }
        } else {
            self.history.clear();
            self.head = None;
            self.labels.clear();
            self.status.clear();
            self.unreadable.clear();
            self.work_sizes.clear();
            self.snap_sizes.clear();
            self.obj_stats = (0, 0);
        }
        self.fix_selection();
        // 在快照/工作区这种"文件列表"里刷新后，别让预览窗空着：
        // 没选中就自动落到第一个改动上，和双击进来的行为一致。
        if matches!(self.view, View::Snapshot(_) | View::Worktree) && self.sel_file.is_none() {
            self.pick_first_file();
        }
        self.sync_note();
        self.reload_preview(false);
    }

    fn fix_selection(&mut self) {
        let ids: Vec<String> = self.history.iter().map(|s| s.id.clone()).collect();
        let known = |id: &str| ids.iter().any(|x| x == id);
        let stale = self
            .sel_snap
            .as_deref()
            .map(|id| !known(id))
            .unwrap_or(true);
        if stale {
            self.sel_snap = self
                .head
                .clone()
                .filter(|id| known(id))
                .or_else(|| ids.first().cloned());
        }
        if let View::Snapshot(id) = self.view.clone() {
            if !known(&id) {
                self.view = View::Root;
            }
        }
        if let Some(p) = self.sel_file.clone() {
            if !self.file_rows().iter().any(|r| r.path == p) {
                self.sel_file = None;
            }
        }
    }

    fn selected_snapshot(&self) -> Option<Snapshot> {
        let id = self.sel_snap.as_deref()?;
        self.history.iter().find(|s| s.id == id).cloned()
    }

    /// 这张快照的基准：上一张。第一张就是空。
    fn base_of(&self, s: &Snapshot) -> Option<Snapshot> {
        let r = self.repo.as_ref()?;
        s.parent
            .as_ref()
            .and_then(|p| self.history.iter().find(|x| &x.id == p).cloned())
            .or_else(|| s.parent.as_ref().and_then(|p| r.read_snapshot(p).ok()))
    }

    fn snap_size(&self, s: &Snapshot) -> u64 {
        self.snap_sizes
            .get(&s.id)
            .copied()
            .unwrap_or_else(|| s.entries.values().map(|e| e.size).sum())
    }

    fn snap_rows(&self) -> Vec<SnapRow> {
        let q = self.query.trim().to_lowercase();
        let mut rows: Vec<SnapRow> = self
            .history
            .iter()
            .filter(|s| match &self.view {
                View::Label(l) => s.label.as_deref() == Some(l.as_str()),
                _ => true,
            })
            .filter(|s| {
                q.is_empty()
                    || s.id.to_lowercase().contains(&q)
                    || s.msg.to_lowercase().contains(&q)
                    || s.label
                        .as_deref()
                        .map(|l| l.to_lowercase().contains(&q))
                        .unwrap_or(false)
            })
            .map(|s| SnapRow {
                id: s.id.clone(),
                msg: s.msg.clone(),
                label: s.label.clone(),
                time: s.time,
                files: s.entries.len(),
                size: self.snap_size(s),
                auto: s.auto,
                head: self.head.as_deref() == Some(s.id.as_str()),
            })
            .collect();
        let asc = self.sort_asc;
        rows.sort_by(|a, b| {
            let ord = match self.sort_key {
                SortKey::Name => a.msg.to_lowercase().cmp(&b.msg.to_lowercase()),
                SortKey::Time => a.time.cmp(&b.time),
                SortKey::Files => a.files.cmp(&b.files),
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Label => a.label.cmp(&b.label),
                SortKey::Id => a.id.cmp(&b.id),
                SortKey::State => (a.head, a.auto).cmp(&(b.head, b.auto)),
                SortKey::Kind => a.id.cmp(&b.id),
            };
            let ord = if ord == std::cmp::Ordering::Equal {
                a.id.cmp(&b.id)
            } else {
                ord
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
        rows
    }

    fn file_rows(&self) -> Vec<FileRow> {
        let q = self.query.trim().to_lowercase();
        let mut rows: Vec<FileRow> = Vec::new();
        match &self.view {
            View::Snapshot(id) => {
                let Some(s) = self.history.iter().find(|x| &x.id == id) else {
                    return rows;
                };
                let base = self.base_of(s);
                for (p, e) in &s.entries {
                    let kind = match base.as_ref().and_then(|b| b.entries.get(p)) {
                        None => Some(Kind::Added),
                        Some(o) if o.hash != e.hash => Some(Kind::Modified),
                        _ => None,
                    };
                    rows.push(FileRow {
                        path: p.clone(),
                        kind,
                        size: e.size,
                        hash: Some(e.hash.clone()),
                    });
                }
                if let Some(b) = &base {
                    for (p, e) in &b.entries {
                        if !s.entries.contains_key(p) {
                            rows.push(FileRow {
                                path: p.clone(),
                                kind: Some(Kind::Deleted),
                                size: e.size,
                                hash: None,
                            });
                        }
                    }
                }
            }
            View::Worktree => {
                for (p, k) in &self.status {
                    rows.push(FileRow {
                        path: p.clone(),
                        kind: Some(*k),
                        size: self.work_sizes.get(p).copied().unwrap_or(0),
                        hash: None,
                    });
                }
            }
            _ => return rows,
        }
        rows.retain(|r| q.is_empty() || r.path.to_lowercase().contains(&q));
        let asc = self.file_sort_asc;
        rows.sort_by(|a, b| {
            let ord = match self.file_sort {
                SortKey::Kind => match (&a.kind, &b.kind) {
                    (Some(x), Some(y)) => (*x as u8).cmp(&(*y as u8)),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => std::cmp::Ordering::Equal,
                },
                SortKey::Size => a.size.cmp(&b.size),
                SortKey::Id => a.hash.cmp(&b.hash),
                _ => a.path.to_lowercase().cmp(&b.path.to_lowercase()),
            };
            let ord = if ord == std::cmp::Ordering::Equal {
                a.path.cmp(&b.path)
            } else {
                ord
            };
            if asc {
                ord
            } else {
                ord.reverse()
            }
        });
        rows
    }

    // ── 选择与位置 ─────────────────────────────────────────────

    fn sync_note(&mut self) {
        let cur = self
            .sel_snap
            .as_deref()
            .and_then(|id| self.history.iter().find(|s| s.id == id));
        let msg = cur.map(|s| s.msg.clone()).unwrap_or_default();
        let id = cur.map(|s| s.id.clone());
        if self.note_for != id {
            self.note_for = id;
            self.note_edit = msg;
        }
    }

    // ---------------------------------------------------------------- 导航（前进/后退/向上）
    fn navigate(&mut self, v: View) {
        if v == self.view {
            return;
        }
        self.back.push(self.view.clone());
        self.fwd.clear();
        self.set_view(v);
    }

    /// 换一个目录当仓库根：历史、选中、搜索词、导航栈全部重来。
    ///
    /// 资源管理器里"跳到别的文件夹"就是这个语义；这里把"文件夹"换成
    /// "一个 Facula 仓库的根"，其余行为保持一致（找不到 .facula 就停在
    /// 那个目录上，等用户点「初始化仓库」）。
    fn open_dir(&mut self, dir: PathBuf) {
        self.repo = Some(Repo::at(dir));
        self.view = View::Root;
        self.back.clear();
        self.fwd.clear();
        self.sel_snap = None;
        self.sel_file = None;
        self.query.clear();
        self.addr_edit = None;
        self.refresh();
        self.say("已切换项目");
    }

    fn set_view(&mut self, v: View) {
        if let View::Snapshot(id) = &v {
            self.sel_snap = Some(id.clone());
        }
        self.view = v;
        self.sel_file = None;
        self.diff_path = None;
        self.diff_lines.clear();
        self.text_lines.clear();
        self.tab = DetailTab::Info;
        if matches!(self.view, View::Snapshot(_) | View::Worktree) {
            self.pick_first_file();
        }
        self.sync_note();
    }

    fn pick_first_file(&mut self) {
        let rows = self.file_rows();
        // 先挑真改了的那一份：打开快照就想看到"改了什么"，
        // 第一条常常是没动过的文件，落在它上面只能看到"内容相同"。
        let pick = rows
            .iter()
            .find(|r| r.kind.is_some())
            .or_else(|| rows.first())
            .map(|r| r.path.clone());
        if let Some(first) = pick {
            self.sel_file = Some(first);
            self.load_file(false);
        }
    }

    fn go_back(&mut self) {
        if let Some(v) = self.back.pop() {
            self.fwd.push(self.view.clone());
            self.set_view(v);
        }
    }

    fn go_fwd(&mut self) {
        if let Some(v) = self.fwd.pop() {
            self.back.push(self.view.clone());
            self.set_view(v);
        }
    }

    fn go_up(&mut self) {
        match self.view.clone() {
            View::Snapshot(_) | View::Label(_) | View::Worktree | View::Objects => {
                self.navigate(View::Root)
            }
            View::Root => {}
        }
    }

    fn select_edge(&mut self, last: bool) {
        if self.view.is_snap_list() {
            let ids = self.nav_snaps.clone();
            if let Some(id) = if last { ids.last() } else { ids.first() } {
                self.act(Act::SelectSnap(id.clone()), None);
            }
        } else {
            let files = self.nav_files.clone();
            if let Some(p) = if last { files.last() } else { files.first() } {
                self.act(Act::SelectFile(p.clone()), None);
            }
        }
    }

    fn step_selection(&mut self, delta: isize) {
        if self.view.is_snap_list() {
            let ids = self.nav_snaps.clone();
            if ids.is_empty() {
                return;
            }
            let cur = self
                .sel_snap
                .as_deref()
                .and_then(|id| ids.iter().position(|x| x == id))
                .map(|i| i as isize)
                .unwrap_or(-1);
            let next = (cur + delta).clamp(0, ids.len() as isize - 1) as usize;
            let id = ids[next].clone();
            self.act(Act::SelectSnap(id), None);
        } else {
            let files = self.nav_files.clone();
            if files.is_empty() {
                return;
            }
            let cur = self
                .sel_file
                .as_deref()
                .and_then(|p| files.iter().position(|x| x == p))
                .map(|i| i as isize)
                .unwrap_or(-1);
            let next = (cur + delta).clamp(0, files.len() as isize - 1) as usize;
            let p = files[next].clone();
            self.act(Act::SelectFile(p), None);
        }
    }

    // ── 预览 ───────────────────────────────────────────────────

    // ---------------------------------------------------------------- 预览（差异与原文）
    fn reload_preview(&mut self, open_text: bool) {
        self.load_file(open_text);
    }

    fn load_file(&mut self, open_text: bool) {
        let Some(path) = self.sel_file.clone() else {
            self.diff_path = None;
            self.diff_lines.clear();
            self.text_lines.clear();
            return;
        };
        let res = match self.view.clone() {
            View::Snapshot(id) => self.diff_for_snapshot(&id, &path),
            View::Worktree => self.diff_for_worktree(&path),
            _ => None,
        };
        let Some((lines, add, del, text, binary)) = res else {
            return;
        };
        self.diff_path = Some(path);
        self.diff_lines = lines;
        self.diff_add = add;
        self.diff_del = del;
        self.text_lines = text;
        self.text_binary = binary;
        self.tab = if open_text {
            DetailTab::Text
        } else {
            DetailTab::Diff
        };
    }

    fn diff_for_snapshot(&self, id: &str, path: &str) -> Option<FilePreview> {
        let r = self.repo.as_ref()?;
        let s = self.history.iter().find(|x| x.id == id)?;
        let base = self.base_of(s);
        let old = base
            .as_ref()
            .and_then(|b| b.entries.get(path))
            .map(|e| e.hash.clone());
        let new = s.entries.get(path).map(|e| e.hash.clone());
        let lines = r.line_diff(old.as_deref(), new.as_deref());
        let (add, del) = count_lines(&lines);
        let data = new
            .as_deref()
            .and_then(|h| r.get_object(h).ok())
            .unwrap_or_default();
        let (text, binary) = text_of(&data);
        Some((lines, add, del, text, binary))
    }

    fn diff_for_worktree(&self, path: &str) -> Option<FilePreview> {
        let r = self.repo.as_ref()?;
        let bytes = std::fs::read(r.root.join(path)).unwrap_or_default();
        let old = r
            .head()
            .and_then(|h| h.entries.get(path).map(|e| e.hash.clone()));
        let lines = r.line_diff_bytes(old.as_deref(), &bytes);
        let (add, del) = count_lines(&lines);
        let (text, binary) = text_of(&bytes);
        Some((lines, add, del, text, binary))
    }

    // ── 动作 ───────────────────────────────────────────────────

    // ---------------------------------------------------------------- 动作分派
    fn act(&mut self, a: Act, ctx: Option<&egui::Context>) {
        match a {
            Act::Nav(v) => self.navigate(v),
            Act::Back => self.go_back(),
            Act::Fwd => self.go_fwd(),
            Act::Up => self.go_up(),
            Act::Refresh => {
                self.refresh();
                self.say("已刷新");
            }
            Act::Init => {
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.init()
                };
                match res {
                    Ok(_) => {
                        self.say("已建 .facula");
                        self.refresh();
                    }
                    Err(e) => self.say(e),
                }
            }
            Act::PickFolder => {
                if let Some(dir) = rfd::FileDialog::new()
                    .set_title("选择项目目录")
                    .pick_folder()
                {
                    self.open_dir(dir);
                }
            }
            Act::OpenDir(dir) => {
                if dir.is_dir() {
                    self.open_dir(dir);
                } else {
                    self.say(format!("目录不存在：{}", dir.display()));
                }
            }
            Act::SetMode(m) => {
                self.mode = m;
                self.say(match m {
                    ListMode::Details => "详细信息视图",
                    ListMode::Tiles => "大图标视图",
                });
            }
            Act::RevealRoot => {
                if let Some(r) = &self.repo {
                    reveal(&r.root);
                    self.say(format!("已打开 {}", r.root.display()));
                }
            }
            Act::RevealPath(p) => {
                reveal(&p);
                self.say(format!("已在资源管理器中定位 {}", p.display()));
            }
            Act::Save => {
                let msg = self.msg.trim().to_string();
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.save(&msg, false)
                };
                match res {
                    Ok(rep) => {
                        self.msg.clear();
                        self.sel_snap = Some(rep.snap.id.clone());
                        let mut s = format!(
                            "已保存 {}（{} 个文件）",
                            rep.snap.id,
                            rep.snap.entries.len()
                        );
                        if !rep.unreadable.is_empty() {
                            s.push_str(&format!(
                                "；{} 个文件读不了，没进快照",
                                rep.unreadable.len()
                            ));
                        }
                        self.say(s);
                        self.refresh();
                    }
                    Err(e) => self.say(e),
                }
            }
            Act::Undo => {
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.undo()
                };
                match res {
                    Ok(s) => self.say(s),
                    Err(e) => self.say(e),
                }
                self.refresh();
            }
            Act::SaveNote => {
                let (Some(id), Some(r)) = (self.sel_snap.clone(), self.repo.as_ref()) else {
                    return;
                };
                let text = self.note_edit.clone();
                match r.set_msg_at(&id, &text) {
                    Ok(_) => {
                        self.say("说明已改");
                        self.refresh();
                    }
                    Err(e) => self.say(e),
                }
            }
            Act::SelectSnap(id) => {
                self.sel_snap = Some(id);
                self.sel_file = None;
                self.diff_path = None;
                self.diff_lines.clear();
                self.text_lines.clear();
                self.tab = DetailTab::Info;
                self.sync_note();
            }
            Act::SelectFile(p) => {
                self.sel_file = Some(p);
                self.load_file(false);
            }
            Act::OpenSnap(id) => self.navigate(View::Snapshot(id)),
            Act::OpenFile(p) => {
                self.sel_file = Some(p);
                self.load_file(true);
            }
            Act::AskRestore(id) => self.confirm_restore = Some(id),
            Act::Restore(id) => {
                self.confirm_restore = None;
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.restore(&id)
                };
                match res {
                    Ok(rep) => {
                        let mut s = format!(
                            "已还原到 {id}，写了 {} 个文件；还原前状态存在 {}",
                            rep.written, rep.guard
                        );
                        if !rep.stuck.is_empty() {
                            s.push_str(&format!(
                                "；{} 个文件没删掉：{}",
                                rep.stuck.len(),
                                rep.stuck.join("、")
                            ));
                        }
                        self.say(s);
                    }
                    Err(e) => self.say(e),
                }
                self.refresh();
            }
            Act::Export(id) => {
                let Some(dir) = rfd::FileDialog::new()
                    .set_title("导出到哪个目录")
                    .pick_folder()
                else {
                    return;
                };
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.export(&id, &dir)
                };
                match res {
                    Ok(n) => self.say(format!("已导出 {n} 个文件到 {}", dir.display())),
                    Err(e) => self.say(e),
                }
            }
            Act::Copy(text) => {
                if let Some(ctx) = ctx {
                    ctx.copy_text(text.clone());
                    self.say(format!("已复制 {text}"));
                }
            }
            Act::SetTab(t) => self.tab = t,
            Act::ApplyLabel(name) => {
                let Some(id) = self.sel_snap.clone() else {
                    self.say("先选一张快照");
                    return;
                };
                let name = name.trim().to_string();
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.set_label_at(&id, &name)
                };
                match res {
                    Ok(_) => {
                        if name.is_empty() {
                            self.say(format!("已撕掉 {id} 的标签"));
                        } else {
                            self.label_input.clear();
                            self.say(format!("{id} 已标记为 [{name}]"));
                        }
                    }
                    Err(e) => self.say(e),
                }
                self.refresh();
            }
            Act::ClearLabel => {
                let Some(id) = self.sel_snap.clone() else {
                    return;
                };
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.set_label_at(&id, "")
                };
                match res {
                    Ok(_) => self.say(format!("已撕掉 {id} 的标签")),
                    Err(e) => self.say(e),
                }
                self.refresh();
            }
            Act::Verify => {
                self.maint_verify = Some(match &self.repo {
                    Some(r) if r.exists() => r.verify(),
                    _ => Vec::new(),
                });
                self.maint_msg = "体检完成".into();
            }
            Act::GcDry => {
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.gc(true)
                };
                match res {
                    Ok((n, b)) => {
                        self.confirm_gc = Some((n, b));
                        self.maint_msg = format!("可回收 {n} 个对象 / {}", human(b));
                        self.show_maint = false;
                    }
                    Err(e) => self.maint_msg = e,
                }
            }
            Act::GcReal => {
                let Some((_, _)) = self.confirm_gc.take() else {
                    return;
                };
                let res = {
                    let Some(r) = &self.repo else { return };
                    r.gc(false)
                };
                match res {
                    Ok((n, b)) => {
                        self.maint_msg = format!("已清理 {n} 个对象，腾出 {}", human(b));
                        self.say(format!("已清理 {n} 个对象 / {}", human(b)));
                    }
                    Err(e) => self.say(e),
                }
                self.refresh();
            }
            Act::ToggleMaint(on) => self.show_maint = on,
            Act::FocusNote => self.focus_note = true,
            Act::FocusLabel => self.focus_label = true,
        }
    }

    // ── 键盘 ───────────────────────────────────────────────────

    /// 标题栏跟着当前目录走，格式对齐资源管理器的「当前项 — 根目录 — 应用」。
    // ---------------------------------------------------------------- 窗口标题
    fn sync_title(&mut self, ctx: &egui::Context) {
        let root = self
            .repo
            .as_ref()
            .map(|r| {
                r.root
                    .file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_else(|| r.root.display().to_string())
            })
            .unwrap_or_default();
        let here = match &self.view {
            View::Root => "快照".to_string(),
            View::Label(l) => format!("标签 [{l}]"),
            View::Snapshot(id) => format!("快照 {id}"),
            View::Worktree => "工作区".to_string(),
            View::Objects => "对象库".to_string(),
        };
        let title = if root.is_empty() {
            "Facula 光斑 · 项目管理".to_string()
        } else {
            format!("{here} — {root} — Facula 光斑")
        };
        if title != self.win_title {
            self.win_title = title.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
        }
    }

    // ---------------------------------------------------------------- 键盘
    fn handle_keys(&mut self, ctx: &egui::Context) {
        if ctx.memory(|m| m.focused().is_some()) {
            return;
        }
        let (mut save, mut undo, mut find, mut refresh) = (false, false, false, false);
        let (mut back, mut fwd, mut up) = (false, false, false);
        let (mut down, mut enter) = (false, false);
        let (mut up_key, mut esc) = (false, false);
        let (mut home, mut end) = (false, false);
        let (mut edit_addr, mut copy_sel) = (false, false);
        ctx.input(|i| {
            let cmd = i.modifiers.command;
            let alt = i.modifiers.alt;
            if cmd && i.key_pressed(egui::Key::S) {
                save = true;
            }
            if cmd && i.key_pressed(egui::Key::Z) {
                undo = true;
            }
            if cmd && i.key_pressed(egui::Key::F) {
                find = true;
            }
            if cmd && i.key_pressed(egui::Key::L) {
                edit_addr = true;
            }
            if cmd && i.key_pressed(egui::Key::C) {
                copy_sel = true;
            }
            if i.key_pressed(egui::Key::F5) {
                refresh = true;
            }
            if alt && i.key_pressed(egui::Key::ArrowLeft) {
                back = true;
            }
            if alt && i.key_pressed(egui::Key::ArrowRight) {
                fwd = true;
            }
            if i.key_pressed(egui::Key::Backspace) {
                up = true;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                down = true;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                up_key = true;
            }
            if i.key_pressed(egui::Key::Enter) {
                enter = true;
            }
            if i.key_pressed(egui::Key::Escape) {
                esc = true;
            }
            if i.key_pressed(egui::Key::Home) {
                home = true;
            }
            if i.key_pressed(egui::Key::End) {
                end = true;
            }
        });
        if save {
            self.act(Act::Save, Some(ctx));
        }
        if undo {
            self.act(Act::Undo, Some(ctx));
        }
        if find {
            self.focus_search = true;
        }
        if edit_addr {
            self.addr_edit = Some(
                self.repo
                    .as_ref()
                    .map(|r| r.root.display().to_string())
                    .unwrap_or_default(),
            );
            self.addr_focus = true;
        }
        if copy_sel {
            // 资源管理器里 Ctrl+C 复制的是"这个文件"。快照没有文件系统路径，
            // 复制编号；文件复制相对路径。绝对路径在右键菜单里另给一条。
            let target = if self.view.is_snap_list() {
                self.sel_snap.clone()
            } else {
                self.sel_file.clone()
            };
            if let Some(t) = target {
                self.act(Act::Copy(t), Some(ctx));
            }
        }
        if refresh {
            self.act(Act::Refresh, Some(ctx));
        }
        if back {
            self.go_back();
        }
        if fwd {
            self.go_fwd();
        }
        if up {
            self.go_up();
        }
        if down {
            self.step_selection(1);
        }
        if up_key {
            self.step_selection(-1);
        }
        if home {
            self.select_edge(false);
        }
        if end {
            self.select_edge(true);
        }
        if enter {
            self.open_selection(ctx);
        }
        if esc {
            self.confirm_restore = None;
            self.confirm_gc = None;
            self.show_maint = false;
        }
    }

    fn open_selection(&mut self, ctx: &egui::Context) {
        if self.view.is_snap_list() {
            if let Some(id) = self.sel_snap.clone() {
                self.act(Act::OpenSnap(id), Some(ctx));
            }
        } else if let Some(p) = self.sel_file.clone() {
            self.act(Act::OpenFile(p), Some(ctx));
        }
    }

    // ── 顶部：命令栏 ───────────────────────────────────────────

    // ---------------------------------------------------------------- 命令栏
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let mut acts: Vec<Act> = Vec::new();
        let exists = self.repo.as_ref().map(|r| r.exists()).unwrap_or(false);
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            let msg = ui.add_sized(
                [236.0, 26.0],
                egui::TextEdit::singleline(&mut self.msg).hint_text("这次改了什么（可留空）"),
            );
            if msg.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                acts.push(Act::Save);
            }
            if ui
                .add_sized(
                    [88.0, 26.0],
                    egui::Button::new(RichText::new("保存快照").strong()),
                )
                .on_hover_text("把工作区现在的样子存一张（Ctrl+S）")
                .clicked()
            {
                acts.push(Act::Save);
            }
            ui.add_space(2.0);
            if ui
                .add_enabled(
                    !self.history.is_empty(),
                    egui::Button::new("撤销一步").min_size(Vec2::new(0.0, 26.0)),
                )
                .on_hover_text("回到上一张快照（Ctrl+Z）")
                .clicked()
            {
                acts.push(Act::Undo);
            }
            ui.separator();
            if ui
                .add_enabled(
                    self.sel_snap.is_some(),
                    egui::Button::new("还原到这一版…").min_size(Vec2::new(0.0, 26.0)),
                )
                .on_hover_text("把选中的快照贴回工作区，动磁盘前会再问一次")
                .clicked()
            {
                if let Some(id) = self.sel_snap.clone() {
                    acts.push(Act::AskRestore(id));
                }
            }
            if ui
                .add_enabled(
                    self.sel_snap.is_some(),
                    egui::Button::new("导出…").min_size(Vec2::new(0.0, 26.0)),
                )
                .on_hover_text("把选中的快照摊到一个空目录")
                .clicked()
            {
                if let Some(id) = self.sel_snap.clone() {
                    acts.push(Act::Export(id));
                }
            }
            ui.separator();
            if ui
                .add_sized([58.0, 26.0], egui::Button::new("刷新"))
                .on_hover_text("重新读历史与工作区（F5）")
                .clicked()
            {
                acts.push(Act::Refresh);
            }
            if !exists
                && ui
                    .add_sized([92.0, 26.0], egui::Button::new("初始化仓库"))
                    .on_hover_text("在这个目录建 .facula")
                    .clicked()
            {
                acts.push(Act::Init);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add_sized([60.0, 26.0], egui::Button::new("维护…"))
                    .on_hover_text("对象库体检与清理")
                    .clicked()
                {
                    acts.push(Act::ToggleMaint(true));
                }
                if ui
                    .add_sized([80.0, 26.0], egui::Button::new("打开项目…"))
                    .clicked()
                {
                    acts.push(Act::PickFolder);
                }
            });
        });
        for a in acts {
            self.act(a, Some(ui.ctx()));
        }
    }

    // ── 顶部：地址栏 ───────────────────────────────────────────

    // ---------------------------------------------------------------- 地址栏
    fn address_bar(&mut self, ui: &mut egui::Ui) {
        let mut acts: Vec<Act> = Vec::new();
        ui.horizontal(|ui| {
            let nav_btn = |ui: &mut egui::Ui, text: &str, on: bool| -> bool {
                ui.add_enabled(on, egui::Button::new(text).min_size(Vec2::new(26.0, 24.0)))
                    .clicked()
            };
            if nav_btn(ui, "←", !self.back.is_empty()) {
                acts.push(Act::Back);
            }
            if nav_btn(ui, "→", !self.fwd.is_empty()) {
                acts.push(Act::Fwd);
            }
            if nav_btn(ui, "↑", !matches!(self.view, View::Root)) {
                acts.push(Act::Up);
            }
            ui.separator();

            let root_name = self
                .repo
                .as_ref()
                .and_then(|r| {
                    r.root
                        .file_name()
                        .map(|x| x.to_string_lossy().to_string())
                        .or_else(|| Some(r.root.display().to_string()))
                })
                .unwrap_or_else(|| "未打开项目".to_string());
            let editing = self.addr_edit.is_some();
            if !editing {
                if ui
                    .add(egui::Button::new(RichText::new(root_name).color(TEXT)).frame(false))
                    .on_hover_text(
                        self.repo
                            .as_ref()
                            .map(|r| r.root.display().to_string())
                            .unwrap_or_default(),
                    )
                    .clicked()
                {
                    acts.push(Act::Nav(View::Root));
                }
                let crumb = |ui: &mut egui::Ui, text: String| -> bool {
                    ui.label(RichText::new("›").color(MUTED));
                    ui.add(egui::Button::new(RichText::new(text).color(TEXT)).frame(false))
                        .clicked()
                };
                match self.view.clone() {
                    View::Root => {
                        ui.label(RichText::new("›").color(MUTED));
                        ui.label(RichText::new("快照").color(MUTED));
                    }
                    View::Label(l) => {
                        if crumb(ui, "快照".into()) {
                            acts.push(Act::Nav(View::Root));
                        }
                        ui.label(RichText::new("›").color(MUTED));
                        ui.label(RichText::new(format!("标签 [{l}]")).color(MUTED));
                    }
                    View::Snapshot(id) => {
                        if crumb(ui, "快照".into()) {
                            acts.push(Act::Nav(View::Root));
                        }
                        ui.label(RichText::new("›").color(MUTED));
                        let short = self
                            .history
                            .iter()
                            .find(|s| s.id == id)
                            .map(|s| {
                                if s.msg.trim().is_empty() {
                                    s.id.clone()
                                } else {
                                    format!("{}  {}", s.id, s.msg)
                                }
                            })
                            .unwrap_or(id);
                        ui.label(RichText::new(short).color(TEXT));
                    }
                    View::Worktree => {
                        ui.label(RichText::new("›").color(MUTED));
                        ui.label(RichText::new("工作区（未保存的改动）").color(TEXT));
                    }
                    View::Objects => {
                        ui.label(RichText::new("›").color(MUTED));
                        ui.label(RichText::new("对象库").color(TEXT));
                    }
                }
                if ui
                    .small_button("路径")
                    .on_hover_text("手敲路径（Ctrl+L）")
                    .clicked()
                {
                    self.addr_edit = Some(
                        self.repo
                            .as_ref()
                            .map(|r| r.root.display().to_string())
                            .unwrap_or_default(),
                    );
                    self.addr_focus = true;
                }
            } else {
                // 资源管理器按 Ctrl+L 的样子：整条地址栏变成一个输入框，
                // 回车跳过去，Esc 退回来。路径按目录处理，不认通配符。
                let mut submit: Option<PathBuf> = None;
                let mut cancel = false;
                {
                    let buf = self.addr_edit.as_mut().expect("editing");
                    let w = (ui.available_width() - 320.0).max(220.0);
                    let resp = ui.add_sized(
                        [w, 24.0],
                        egui::TextEdit::singleline(buf)
                            .hint_text("输入目录路径，回车跳转（Esc 取消）"),
                    );
                    if std::mem::take(&mut self.addr_focus) {
                        resp.request_focus();
                    }
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        submit = Some(PathBuf::from(buf.trim()));
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                }
                if let Some(p) = submit {
                    self.addr_edit = None;
                    acts.push(Act::OpenDir(p));
                }
                if cancel {
                    self.addr_edit = None;
                }
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let resp = ui.add_sized(
                    [176.0, 24.0],
                    egui::TextEdit::singleline(&mut self.query).hint_text("搜索（Ctrl+F）"),
                );
                if self.focus_search {
                    resp.request_focus();
                    self.focus_search = false;
                }
                if !self.query.is_empty() && ui.small_button("✕").clicked() {
                    self.query.clear();
                }
                ui.label(RichText::new("搜索").size(11.0).color(MUTED));
            });
        });
        for a in acts {
            self.act(a, Some(ui.ctx()));
        }
    }

    // ── 左侧：导航窗格 ─────────────────────────────────────────

    // ---------------------------------------------------------------- 左侧导航窗格
    fn nav(&mut self, ui: &mut egui::Ui) {
        let mut acts: Vec<Act> = Vec::new();
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("导航").size(11.0).color(MUTED));
        });
        ui.add_space(2.0);

        let root_name = self
            .repo
            .as_ref()
            .and_then(|r| r.root.file_name().map(|x| x.to_string_lossy().to_string()))
            .unwrap_or_else(|| "未打开".into());
        if self
            .nav_row(
                ui,
                0.0,
                Icon::Folder,
                &root_name,
                None,
                matches!(self.view, View::Root),
            )
            .clicked()
        {
            acts.push(Act::Nav(View::Root));
        }
        if self
            .nav_row(
                ui,
                1.0,
                Icon::Doc,
                "工作区",
                Some(self.status.len()),
                matches!(self.view, View::Worktree),
            )
            .on_hover_text("工作区相对最新快照的未保存改动")
            .clicked()
        {
            acts.push(Act::Nav(View::Worktree));
        }
        if self
            .nav_row(
                ui,
                1.0,
                Icon::Folder,
                "快照历史",
                Some(self.history.len()),
                false,
            )
            .clicked()
        {
            acts.push(Act::Nav(View::Root));
        }
        if let Some(head) = self.head.clone() {
            if self
                .nav_row(
                    ui,
                    2.0,
                    Icon::Folder,
                    "当前版本",
                    None,
                    matches!(&self.view, View::Snapshot(id) if id == &head),
                )
                .clicked()
            {
                acts.push(Act::Nav(View::Snapshot(head)));
            }
        }
        if self
            .nav_row(
                ui,
                1.0,
                Icon::Disk,
                "对象库",
                Some(self.obj_stats.0),
                matches!(self.view, View::Objects),
            )
            .clicked()
        {
            acts.push(Act::Nav(View::Objects));
        }

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(RichText::new("标签").size(11.0).color(MUTED));
        });
        if self.labels.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(RichText::new("（还没有标签）").size(11.0).color(MUTED));
            });
        } else {
            for l in self.labels.clone() {
                let count = self
                    .history
                    .iter()
                    .filter(|s| s.label.as_deref() == Some(l.as_str()))
                    .count();
                if self
                    .nav_row(
                        ui,
                        1.0,
                        Icon::Tag,
                        &l,
                        Some(count),
                        self.view == View::Label(l.clone()),
                    )
                    .clicked()
                {
                    acts.push(Act::Nav(View::Label(l)));
                }
            }
        }

        ui.add_space(12.0);
        let size = human(self.obj_stats.1);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("对象库 {} 个 / {}", self.obj_stats.0, size))
                    .size(11.0)
                    .color(MUTED),
            );
        });
        for a in acts {
            self.act(a, Some(ui.ctx()));
        }
    }

    fn nav_row(
        &self,
        ui: &mut egui::Ui,
        depth: f32,
        icon: Icon,
        text: &str,
        count: Option<usize>,
        selected: bool,
    ) -> egui::Response {
        let w = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::click());
        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(3), SEL_BG);
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(3), HOVER_BG);
        }
        let mut row = row_ui(ui, rect);
        row.add_space(depth * 14.0 + 6.0);
        let (ir, _) = row.allocate_exact_size(Vec2::new(20.0, ROW_H), Sense::hover());
        draw_icon(ui.painter(), ir, icon);
        let text_w =
            (rect.width() - depth * 14.0 - 34.0 - if count.is_some() { 30.0 } else { 0.0 })
                .max(40.0);
        row.add_sized(
            Vec2::new(text_w, ROW_H),
            egui::Label::new(RichText::new(text).size(12.5).color(TEXT))
                .truncate()
                .selectable(false),
        );
        if let Some(c) = count {
            ui.painter().text(
                egui::pos2(rect.right() - 8.0, rect.center().y),
                Align2::RIGHT_CENTER,
                c.to_string(),
                FontId::proportional(11.0),
                MUTED,
            );
        }
        resp
    }

    // ── 中间：列表 ─────────────────────────────────────────────

    // ---------------------------------------------------------------- 详细信息列表
    fn list(&mut self, ui: &mut egui::Ui) {
        let mut acts: Vec<Act> = Vec::new();
        let exists = self.repo.as_ref().map(|r| r.exists()).unwrap_or(false);
        if !exists {
            self.empty_page(
                ui,
                "这个目录还不是 Facula 仓库",
                "点「初始化仓库」建一个 .facula，之后每次保存都拍一张快照。",
                Some(("初始化仓库", Act::Init)),
                &mut acts,
            );
            for a in acts {
                self.act(a, Some(ui.ctx()));
            }
            return;
        }

        if matches!(self.view, View::Objects) {
            self.objects_page(ui, &mut acts);
            for a in acts {
                self.act(a, Some(ui.ctx()));
            }
            return;
        }

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(GAP);
            let (title, hint) = match &self.view {
                View::Root => (
                    "快照".to_string(),
                    format!("{} 张 · 双击一张当文件夹打开", self.history.len()),
                ),
                View::Label(l) => (format!("标签 [{l}]"), "双击一张当文件夹打开".to_string()),
                View::Snapshot(id) => (
                    format!("快照 {id} 的文件"),
                    "双击文件看原文，单击看差异".to_string(),
                ),
                View::Worktree => (
                    "工作区改动".to_string(),
                    format!("相对最新快照 · {} 个文件", self.status.len()),
                ),
                View::Objects => (String::new(), String::new()),
            };
            ui.label(RichText::new(title).size(13.5).color(TEXT));
            ui.label(RichText::new(hint).size(11.0).color(MUTED));
            if !self.query.is_empty() {
                ui.label(
                    RichText::new(format!("筛选：{}", self.query))
                        .size(11.0)
                        .color(BLUE),
                );
            }
            // 「查看 / 排序」贴在标题行右端：这一行横向余量大，放在工具栏右侧
            // 会被输入框和几个按钮挤掉（窗口 1180 宽时只剩半个"排序"）。
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(GAP);
                let before = self.mode;
                ui.selectable_value(&mut self.mode, ListMode::Tiles, "图标")
                    .on_hover_text("大图标");
                ui.selectable_value(&mut self.mode, ListMode::Details, "列表")
                    .on_hover_text("详细信息（列表）");
                if self.mode != before {
                    acts.push(Act::SetMode(self.mode));
                }
                // 排序：列头能点，但网格模式没有列头，得有一个通用入口。
                ui.menu_button("排序", |ui| {
                    let snaps = self.view.is_snap_list();
                    let keys: &[(SortKey, &str)] = if snaps {
                        &[
                            (SortKey::Time, "时间"),
                            (SortKey::Name, "名称"),
                            (SortKey::Size, "大小"),
                            (SortKey::Files, "文件数"),
                            (SortKey::Label, "标签"),
                        ]
                    } else {
                        &[
                            (SortKey::Name, "名称"),
                            (SortKey::Kind, "状态"),
                            (SortKey::Size, "大小"),
                        ]
                    };
                    for (k, label) in keys {
                        let active = if snaps {
                            self.sort_key == *k
                        } else {
                            self.file_sort == *k
                        };
                        let mark = if active {
                            if if snaps { self.sort_asc } else { self.file_sort_asc } {
                                " ↑"
                            } else {
                                " ↓"
                            }
                        } else {
                            ""
                        };
                        if ui
                            .selectable_label(active, format!("{label}{mark}"))
                            .clicked()
                        {
                            // 点当前列 = 换方向，点别的列 = 换列并按升序重来。
                            if snaps {
                                if active {
                                    self.sort_asc = !self.sort_asc;
                                } else {
                                    self.sort_key = *k;
                                    self.sort_asc = true;
                                }
                            } else if active {
                                self.file_sort_asc = !self.file_sort_asc;
                            } else {
                                self.file_sort = *k;
                                self.file_sort_asc = true;
                            }
                        }
                    }
                });
            });
        });
        if !self.unreadable.is_empty() {
            ui.horizontal(|ui| {
                ui.add_space(GAP);
                ui.label(
                    RichText::new(format!(
                        "{} 个文件读不了，这次没参与比较：{}",
                        self.unreadable.len(),
                        self.unreadable.join("、")
                    ))
                    .size(11.0)
                    .color(RED),
                );
            });
        }
        ui.add_space(4.0);

        // 大图标视图：和资源管理器的"查看 → 大图标"对齐——一行几个方块，
        // 方块上图标占主要位置，名字和时间只作提示。
        if self.mode == ListMode::Tiles {
            self.tiles(ui, &mut acts);
            for a in acts {
                self.act(a, Some(ui.ctx()));
            }
            return;
        }

        if self.view.is_snap_list() {
            let rows = self.snap_rows();
            self.nav_snaps = rows.iter().map(|r| r.id.clone()).collect();
            self.nav_files.clear();
            // 搜索/标签筛选后，选中项必须还在眼前：选中的那张被筛掉了就落到第一行，
            // 一行都不剩就取消选中。否则下方属性区会显示一张列表里根本看不见的快照。
            let still_visible = self
                .sel_snap
                .as_deref()
                .is_some_and(|id| rows.iter().any(|r| r.id == id));
            if !still_visible {
                self.sel_snap = rows.first().map(|r| r.id.clone());
                self.sync_note();
            }
            if rows.is_empty() {
                if self.history.is_empty() {
                    self.empty_page(
                        ui,
                        "还没有快照",
                        "写好代码，点「保存快照」；之后每次改动都能回到任意一版。",
                        Some(("保存快照", Act::Save)),
                        &mut acts,
                    );
                } else if self.query.is_empty() {
                    let label = match &self.view {
                        View::Label(l) => l.clone(),
                        _ => String::new(),
                    };
                    self.empty_page(
                        ui,
                        &format!("标签 [{label}] 下还没有快照"),
                        "回到「快照」给它打标签，或者换一个标签看看。",
                        None,
                        &mut acts,
                    );
                } else {
                    self.empty_page(
                        ui,
                        &format!("没有匹配「{}」的快照", self.query),
                        "清掉搜索词，或者换一个标签看看。",
                        None,
                        &mut acts,
                    );
                }
            } else {
                let widths = snap_cols(ui.available_width() - 2.0);
                let cols = [
                    (SortKey::Name, "名称"),
                    (SortKey::State, "标记"),
                    (SortKey::Time, "时间"),
                    (SortKey::Files, "文件"),
                    (SortKey::Size, "大小"),
                    (SortKey::Label, "标签"),
                    (SortKey::Id, "编号"),
                ];
                egui::Frame::NONE.fill(HDR_BG).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let full = ui.available_width();
                        ui.set_min_width(full);
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(GAP);
                        for (i, (key, label)) in cols.iter().enumerate() {
                            let active = self.sort_key == *key;
                            if header_cell(ui, widths[i], label, active, self.sort_asc) {
                                if active {
                                    self.sort_asc = !self.sort_asc;
                                } else {
                                    self.sort_key = *key;
                                    self.sort_asc = true;
                                }
                            }
                        }
                    });
                });

                egui::ScrollArea::vertical()
                    .id_salt("snap_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, r) in rows.iter().enumerate() {
                            let selected = self.sel_snap.as_deref() == Some(r.id.as_str());
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), ROW_H),
                                Sense::click(),
                            );
                            let bg = if selected {
                                SEL_BG
                            } else if resp.hovered() {
                                HOVER_BG
                            } else if i % 2 == 1 {
                                ZEBRA_BG
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(rect, 0.0, bg);
                            }
                            let mut row = row_ui(ui, rect);
                            row.add_space(GAP);
                            let (ir, _) =
                                row.allocate_exact_size(Vec2::new(20.0, ROW_H), Sense::hover());
                            draw_icon(ui.painter(), ir, Icon::Folder);
                            let name = if r.msg.trim().is_empty() {
                                "（未命名快照）".to_string()
                            } else {
                                r.msg.clone()
                            };
                            cell(
                                &mut row,
                                widths[0] - 20.0,
                                RichText::new(name).size(12.5).color(TEXT),
                            );
                            let (state, col) = if r.head {
                                ("当前", BLUE)
                            } else if r.auto {
                                ("自动", AMBER)
                            } else {
                                ("历史", MUTED)
                            };
                            cell(
                                &mut row,
                                widths[1],
                                RichText::new(state).size(11.5).color(col),
                            );
                            cell(
                                &mut row,
                                widths[2],
                                RichText::new(fmt_time(r.time)).size(11.5).color(MUTED),
                            );
                            cell(
                                &mut row,
                                widths[3],
                                RichText::new(format!("{}", r.files))
                                    .size(11.5)
                                    .color(MUTED),
                            );
                            cell(
                                &mut row,
                                widths[4],
                                RichText::new(human(r.size)).size(11.5).color(MUTED),
                            );
                            let label = r
                                .label
                                .as_ref()
                                .map(|l| format!("[{l}]"))
                                .unwrap_or_default();
                            cell(
                                &mut row,
                                widths[5],
                                RichText::new(label).size(11.0).color(BLUE),
                            );
                            cell(
                                &mut row,
                                widths[6],
                                RichText::new(r.id.clone())
                                    .monospace()
                                    .size(11.0)
                                    .color(MUTED),
                            );

                            let id = r.id.clone();
                            let msg = r.msg.clone();
                            let tip = format!(
                                "{}\n{}\n{} · {} 个文件 · {}\n双击当文件夹打开",
                                if msg.trim().is_empty() {
                                    "（未命名快照）"
                                } else {
                                    &msg
                                },
                                id,
                                fmt_time(r.time),
                                r.files,
                                human(r.size)
                            );
                            if resp.clicked() {
                                acts.push(Act::SelectSnap(id.clone()));
                            }
                            if resp.double_clicked() {
                                acts.push(Act::OpenSnap(id.clone()));
                            }
                            resp.on_hover_text(tip).context_menu(|ui| {
                                if ui.button("打开（看这次的文件）").clicked() {
                                    acts.push(Act::OpenSnap(id.clone()));
                                }
                                if ui.button("还原到这一版…").clicked() {
                                    acts.push(Act::AskRestore(id.clone()));
                                }
                                if ui.button("导出到文件夹…").clicked() {
                                    acts.push(Act::Export(id.clone()));
                                }
                                ui.separator();
                                if ui.button("复制编号").clicked() {
                                    acts.push(Act::Copy(id.clone()));
                                }
                                if ui.button("改说明…").clicked() {
                                    acts.push(Act::SelectSnap(id.clone()));
                                    acts.push(Act::SetTab(DetailTab::Info));
                                    acts.push(Act::FocusNote);
                                }
                                if ui.button("打标签…").clicked() {
                                    acts.push(Act::SelectSnap(id.clone()));
                                    acts.push(Act::SetTab(DetailTab::Info));
                                    acts.push(Act::FocusLabel);
                                }
                            });
                        }
                        ui.add_space(6.0);
                    });
            }
        } else {
            let rows = self.file_rows();
            self.nav_files = rows.iter().map(|r| r.path.clone()).collect();
            self.nav_snaps.clear();
            if rows.is_empty() {
                let (msg, next) = if !self.query.trim().is_empty() {
                    (
                        format!("没有匹配「{}」的文件", self.query.trim()),
                        "清掉搜索框里的词就能看到这一版的全部文件。",
                    )
                } else if self.view == View::Worktree {
                    (
                        "工作区和最新快照一致".to_string(),
                        "没有未保存的改动；改完文件回到这里就能看见。",
                    )
                } else {
                    (
                        "这次保存里没有文件".to_string(),
                        "空快照也能当锚点，但一般说明保存时目录是空的。",
                    )
                };
                self.empty_page(ui, &msg, next, None, &mut acts);
            } else {
                let widths = file_cols(ui.available_width() - 2.0);
                let cols = [
                    (SortKey::Name, "名称"),
                    (SortKey::Kind, "状态"),
                    (SortKey::Size, "大小"),
                    (SortKey::Id, "哈希"),
                ];
                egui::Frame::NONE.fill(HDR_BG).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let full = ui.available_width();
                        ui.set_min_width(full);
                        ui.spacing_mut().item_spacing.x = 0.0;
                        ui.add_space(GAP);
                        for (i, (key, label)) in cols.iter().enumerate() {
                            let active = self.file_sort == *key;
                            if header_cell(ui, widths[i], label, active, self.file_sort_asc) {
                                if active {
                                    self.file_sort_asc = !self.file_sort_asc;
                                } else {
                                    self.file_sort = *key;
                                    self.file_sort_asc = true;
                                }
                            }
                        }
                    });
                });

                egui::ScrollArea::vertical()
                    .id_salt("file_list")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, r) in rows.iter().enumerate() {
                            let selected = self.sel_file.as_deref() == Some(r.path.as_str());
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), ROW_H),
                                Sense::click(),
                            );
                            let bg = if selected {
                                SEL_BG
                            } else if resp.hovered() {
                                HOVER_BG
                            } else if i % 2 == 1 {
                                ZEBRA_BG
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(rect, 0.0, bg);
                            }
                            let mut row = row_ui(ui, rect);
                            row.add_space(GAP);
                            let (ir, _) =
                                row.allocate_exact_size(Vec2::new(20.0, ROW_H), Sense::hover());
                            draw_icon(ui.painter(), ir, Icon::Doc);
                            cell(
                                &mut row,
                                widths[0] - 20.0,
                                RichText::new(r.path.clone()).size(12.5).color(TEXT),
                            );
                            let (txt, col) = match r.kind {
                                Some(Kind::Added) => ("新增", GREEN),
                                Some(Kind::Modified) => ("修改", BLUE),
                                Some(Kind::Deleted) => ("删除", RED),
                                None => ("未变", MUTED),
                            };
                            cell(
                                &mut row,
                                widths[1],
                                RichText::new(txt).size(11.5).color(col),
                            );
                            cell(
                                &mut row,
                                widths[2],
                                RichText::new(human(r.size)).size(11.5).color(MUTED),
                            );
                            let hash = r
                                .hash
                                .as_ref()
                                .map(|h| h.chars().take(12).collect::<String>())
                                .unwrap_or_default();
                            cell(
                                &mut row,
                                widths[3],
                                RichText::new(hash).monospace().size(11.0).color(MUTED),
                            );

                            let p = r.path.clone();
                            if resp.clicked() {
                                acts.push(Act::SelectFile(p.clone()));
                            }
                            if resp.double_clicked() {
                                acts.push(Act::OpenFile(p.clone()));
                            }
                            let abs = self
                                .repo
                                .as_ref()
                                .map(|r| r.root.join(&p))
                                .unwrap_or_else(|| PathBuf::from(&p));
                            let tip = format!(
                                "{}\n{} · {}\n{}",
                                abs.display(),
                                r.kind.map(|k| k.zh()).unwrap_or("未变"),
                                human(r.size),
                                r.kind.map(|k| k.tag()).unwrap_or(" ")
                            );
                            resp.on_hover_text(tip).context_menu(|ui| {
                                if ui.button("看差异").clicked() {
                                    acts.push(Act::SelectFile(p.clone()));
                                }
                                if ui.button("看原文").clicked() {
                                    acts.push(Act::OpenFile(p.clone()));
                                }
                                ui.separator();
                                if ui.button("复制相对路径").clicked() {
                                    acts.push(Act::Copy(p.clone()));
                                }
                                if ui.button("在资源管理器中显示").clicked() {
                                    acts.push(Act::RevealPath(abs.clone()));
                                }
                            });
                        }
                        ui.add_space(6.0);
                    });
            }
        }
        for a in acts {
            self.act(a, Some(ui.ctx()));
        }
    }

    /// 大图标视图：一行几个方块，双击打开，右键给同一套动作。
    ///
    /// 这里不追求"卡片里塞满信息"——那是详细信息视图的活。方块只回答两个问题：
    /// 这是什么（图标）、叫什么（名字）。时间和大小退化成一行小字，扫一眼就够。
    // ---------------------------------------------------------------- 大图标视图
    fn tiles(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        const CARD_W: f32 = 132.0;
        const CARD_H: f32 = 118.0;

        let snaps = self.view.is_snap_list();
        let mut any = false;
        egui::ScrollArea::vertical()
            .id_salt("tile_list")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add_space(GAP);
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    if snaps {
                        let rows = self.snap_rows();
                        self.nav_snaps = rows.iter().map(|r| r.id.clone()).collect();
                        self.nav_files.clear();
                        any = !rows.is_empty();
                        for r in rows {
                            let selected = self.sel_snap.as_deref() == Some(r.id.as_str());
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(CARD_W, CARD_H), Sense::click());
                            let bg = if selected {
                                SEL_BG
                            } else if resp.hovered() {
                                HOVER_BG
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(rect, 3.0, bg);
                            }
                            let icon_c = egui::pos2(rect.center().x, rect.top() + 38.0);
                            draw_icon_scaled(
                                ui.painter(),
                                Rect::from_center_size(icon_c, Vec2::new(34.0, 34.0)),
                                Icon::Folder,
                                2.3,
                            );
                            let msg = if r.msg.trim().is_empty() {
                                "（未命名）".to_string()
                            } else {
                                r.msg.trim().to_string()
                            };
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 76.0),
                                Align2::CENTER_CENTER,
                                clip_text(&msg, 11),
                                FontId::proportional(12.5),
                                TEXT,
                            );
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 95.0),
                                Align2::CENTER_CENTER,
                                format!("{} · {}", fmt_time(r.time), r.id),
                                FontId::proportional(10.5),
                                MUTED,
                            );
                            let id = r.id.clone();
                            let tip = format!(
                                "{}\n{}\n{} · {} 个文件 · {}\n双击当文件夹打开",
                                msg,
                                id,
                                fmt_time(r.time),
                                r.files,
                                human(r.size)
                            );
                            if resp.clicked() {
                                acts.push(Act::SelectSnap(id.clone()));
                            }
                            if resp.double_clicked() {
                                acts.push(Act::OpenSnap(id.clone()));
                            }
                            resp.on_hover_text(tip).context_menu(|ui| {
                                if ui.button("打开（看这次的文件）").clicked() {
                                    acts.push(Act::OpenSnap(id.clone()));
                                }
                                if ui.button("还原到这一版…").clicked() {
                                    acts.push(Act::AskRestore(id.clone()));
                                }
                                if ui.button("导出到文件夹…").clicked() {
                                    acts.push(Act::Export(id.clone()));
                                }
                                ui.separator();
                                if ui.button("复制编号").clicked() {
                                    acts.push(Act::Copy(id.clone()));
                                }
                            });
                        }
                    } else {
                        let rows = self.file_rows();
                        self.nav_files = rows.iter().map(|r| r.path.clone()).collect();
                        self.nav_snaps.clear();
                        any = !rows.is_empty();
                        for r in rows {
                            let selected = self.sel_file.as_deref() == Some(r.path.as_str());
                            let (rect, resp) =
                                ui.allocate_exact_size(Vec2::new(CARD_W, CARD_H), Sense::click());
                            let bg = if selected {
                                SEL_BG
                            } else if resp.hovered() {
                                HOVER_BG
                            } else {
                                Color32::TRANSPARENT
                            };
                            if bg != Color32::TRANSPARENT {
                                ui.painter().rect_filled(rect, 3.0, bg);
                            }
                            let icon_c = egui::pos2(rect.center().x, rect.top() + 38.0);
                            draw_icon_scaled(
                                ui.painter(),
                                Rect::from_center_size(icon_c, Vec2::new(34.0, 34.0)),
                                Icon::Doc,
                                2.3,
                            );
                            // 只显示文件名，路径放到提示里：方块里塞全路径会挤成一团。
                            let name = r
                                .path
                                .rsplit('/')
                                .next()
                                .unwrap_or(r.path.as_str())
                                .to_string();
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 76.0),
                                Align2::CENTER_CENTER,
                                clip_text(&name, 11),
                                FontId::proportional(12.5),
                                TEXT,
                            );
                            let (tag, col) = match r.kind {
                                Some(Kind::Added) => ("新增", GREEN),
                                Some(Kind::Modified) => ("修改", BLUE),
                                Some(Kind::Deleted) => ("删除", RED),
                                None => ("未变", MUTED),
                            };
                            ui.painter().text(
                                egui::pos2(rect.center().x, rect.top() + 95.0),
                                Align2::CENTER_CENTER,
                                format!("{tag} · {}", human(r.size)),
                                FontId::proportional(10.5),
                                col,
                            );
                            let p = r.path.clone();
                            let abs = self
                                .repo
                                .as_ref()
                                .map(|repo| repo.root.join(&p))
                                .unwrap_or_else(|| PathBuf::from(&p));
                            let tip = format!("{}\n{} · {}", abs.display(), tag, human(r.size));
                            if resp.clicked() {
                                acts.push(Act::SelectFile(p.clone()));
                            }
                            if resp.double_clicked() {
                                acts.push(Act::OpenFile(p.clone()));
                            }
                            resp.on_hover_text(tip).context_menu(|ui| {
                                if ui.button("看差异").clicked() {
                                    acts.push(Act::SelectFile(p.clone()));
                                }
                                if ui.button("看原文").clicked() {
                                    acts.push(Act::OpenFile(p.clone()));
                                }
                                ui.separator();
                                if ui.button("复制相对路径").clicked() {
                                    acts.push(Act::Copy(p.clone()));
                                }
                                if ui.button("在资源管理器中显示").clicked() {
                                    acts.push(Act::RevealPath(abs.clone()));
                                }
                            });
                        }
                    }
                    ui.add_space(6.0);
                });
            });
        if !any {
            let (title, next) = if snaps {
                if self.history.is_empty() {
                    (
                        "还没有快照",
                        "写好代码，点「保存快照」；之后每次改动都能回到任意一版。",
                    )
                } else if self.query.trim().is_empty() {
                    (
                        "这个标签下还没有快照",
                        "回到「快照」给它打标签，或者换一个标签看看。",
                    )
                } else {
                    ("没有匹配的快照", "清掉搜索框里的词再试。")
                }
            } else if self.view == View::Worktree {
                (
                    "工作区和最新快照一致",
                    "没有未保存的改动；改完文件回到这里就能看见。",
                )
            } else {
                (
                    "这次保存里没有文件",
                    "空快照也能当锚点，但一般说明保存时目录是空的。",
                )
            };
            self.empty_page(ui, title, next, None, acts);
        }
    }

    fn empty_page(
        &self,
        ui: &mut egui::Ui,
        title: &str,
        next: &str,
        action: Option<(&str, Act)>,
        acts: &mut Vec<Act>,
    ) {
        ui.add_space((ui.available_height() * 0.22).max(24.0));
        ui.vertical_centered(|ui| {
            ui.label(RichText::new(title).size(15.0).color(TEXT));
            ui.add_space(4.0);
            ui.label(RichText::new(next).size(12.0).color(MUTED));
            if let Some((label, act)) = action {
                ui.add_space(10.0);
                if ui.button(label).clicked() {
                    acts.push(act);
                }
            }
        });
    }

    // ── 中间：对象库页 ─────────────────────────────────────────

    // ---------------------------------------------------------------- 对象库与空状态
    fn objects_page(&self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.add_space(GAP);
            ui.label(RichText::new("对象库").size(13.5).color(TEXT));
            ui.label(
                RichText::new("内容寻址的文件仓库，同一份内容只存一次")
                    .size(11.0)
                    .color(MUTED),
            );
        });
        ui.add_space(6.0);
        egui::Grid::new("obj_grid")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label(RichText::new("对象").size(12.0).color(MUTED));
                ui.label(
                    RichText::new(format!(
                        "{} 个 / {}",
                        self.obj_stats.0,
                        human(self.obj_stats.1)
                    ))
                    .size(12.0)
                    .color(TEXT),
                );
                ui.end_row();
                ui.label(RichText::new("快照").size(12.0).color(MUTED));
                ui.label(
                    RichText::new(format!("{} 张", self.history.len()))
                        .size(12.0)
                        .color(TEXT),
                );
                ui.end_row();
                ui.label(RichText::new("工作区").size(12.0).color(MUTED));
                ui.label(
                    RichText::new(format!("{} 个未保存改动", self.status.len()))
                        .size(12.0)
                        .color(TEXT),
                );
                ui.end_row();
                if let Some(r) = &self.repo {
                    ui.label(RichText::new("位置").size(12.0).color(MUTED));
                    ui.label(
                        RichText::new(r.meta().display().to_string())
                            .monospace()
                            .size(11.5)
                            .color(MUTED),
                    );
                    ui.end_row();
                }
            });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.add_space(GAP);
            if ui.button("体检…").clicked() {
                acts.push(Act::ToggleMaint(true));
                acts.push(Act::Verify);
            }
            if ui.button("清理…").clicked() {
                acts.push(Act::ToggleMaint(true));
                acts.push(Act::GcDry);
            }
        });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.add_space(GAP);
            ui.label(
                RichText::new("体检只读；清理只删没有任何快照引用的对象，删前会再问一次。")
                    .size(11.0)
                    .color(MUTED),
            );
        });
    }

    // ── 下方：预览窗格 ─────────────────────────────────────────

    // ---------------------------------------------------------------- 详情与预览页
    fn detail(&mut self, ui: &mut egui::Ui) {
        let mut acts: Vec<Act> = Vec::new();
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let tabs = [
                (DetailTab::Diff, "差异"),
                (DetailTab::Info, "详细信息"),
                (DetailTab::Text, "原文"),
            ];
            for (t, name) in tabs {
                if ui.selectable_label(self.tab == t, name).clicked() {
                    acts.push(Act::SetTab(t));
                }
            }
            ui.separator();
            match self.tab {
                DetailTab::Diff | DetailTab::Text => {
                    if let Some(p) = &self.diff_path {
                        ui.label(RichText::new(p.clone()).monospace().size(11.5).color(TEXT));
                        if self.tab == DetailTab::Diff {
                            ui.label(
                                RichText::new(format!("+{} −{}", self.diff_add, self.diff_del))
                                    .size(11.0)
                                    .color(MUTED),
                            );
                        }
                        if self.text_binary {
                            ui.label(RichText::new("二进制").size(11.0).color(AMBER));
                        }
                    } else {
                        ui.label(RichText::new("没有选中文件").size(11.0).color(MUTED));
                    }
                }
                DetailTab::Info => {
                    ui.label(RichText::new("选中项的属性").size(11.0).color(MUTED));
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.sel_snap.is_some() {
                    if ui.button("导出…").clicked() {
                        if let Some(id) = self.sel_snap.clone() {
                            acts.push(Act::Export(id));
                        }
                    }
                    if ui.button("还原…").clicked() {
                        if let Some(id) = self.sel_snap.clone() {
                            acts.push(Act::AskRestore(id));
                        }
                    }
                }
            });
        });
        ui.separator();

        match self.tab {
            DetailTab::Diff => {
                egui::ScrollArea::both()
                    .id_salt("diff_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.diff_lines.is_empty() {
                            ui.label(
                                RichText::new("选一个文件，这里给出它相对基准的逐行差异。")
                                    .size(11.5)
                                    .color(MUTED),
                            );
                        }
                        for l in &self.diff_lines {
                            ui.label(
                                RichText::new(l.clone())
                                    .monospace()
                                    .size(12.0)
                                    .color(line_color(l)),
                            );
                        }
                    });
            }
            DetailTab::Text => {
                egui::ScrollArea::both()
                    .id_salt("text_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.text_lines.is_empty() {
                            ui.label(RichText::new("（空文件）").size(11.5).color(MUTED));
                        }
                        for (i, l) in self.text_lines.iter().enumerate() {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{:>4}", i + 1))
                                        .monospace()
                                        .size(11.0)
                                        .color(MUTED),
                                );
                                ui.label(
                                    RichText::new(l.clone()).monospace().size(12.0).color(TEXT),
                                );
                            });
                        }
                    });
            }
            DetailTab::Info => {
                egui::ScrollArea::vertical()
                    .id_salt("info_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        self.info_body(ui, &mut acts);
                    });
            }
        }
        for a in acts {
            self.act(a, Some(ui.ctx()));
        }
    }

    fn info_body(&mut self, ui: &mut egui::Ui, acts: &mut Vec<Act>) {
        if self.view == View::Objects {
            ui.label(RichText::new("对象库").size(13.0).color(TEXT));
            ui.label(
                RichText::new(format!(
                    "{} 个对象 / {}；体检与清理在「维护…」里，或点左侧对象库页上的按钮。",
                    self.obj_stats.0,
                    human(self.obj_stats.1)
                ))
                .size(11.5)
                .color(MUTED),
            );
            return;
        }
        if self.view == View::Worktree {
            let head = self.head.clone().unwrap_or_default();
            ui.label(RichText::new("工作区").size(13.0).color(TEXT));
            ui.label(
                RichText::new(format!(
                    "基准是最新快照 {head}；{} 个文件改动，{} 个读不了。",
                    self.status.len(),
                    self.unreadable.len()
                ))
                .size(11.5)
                .color(MUTED),
            );
            ui.add_space(6.0);
            if ui.button("保存这些改动").clicked() {
                acts.push(Act::Save);
            }
            return;
        }

        let Some(s) = self.selected_snapshot() else {
            ui.label(RichText::new("选一张快照看属性。").size(11.5).color(MUTED));
            return;
        };
        let size = self.snap_size(&s);
        egui::Grid::new("snap_info")
            .num_columns(2)
            .spacing([14.0, 5.0])
            .show(ui, |ui| {
                let field = |ui: &mut egui::Ui, k: &str, v: RichText| {
                    ui.label(RichText::new(k).size(11.5).color(MUTED));
                    ui.label(v);
                    ui.end_row();
                };
                field(
                    ui,
                    "编号",
                    RichText::new(s.id.clone())
                        .monospace()
                        .size(12.0)
                        .color(TEXT),
                );
                field(
                    ui,
                    "时间",
                    RichText::new(fmt_time(s.time)).size(12.0).color(TEXT),
                );
                field(
                    ui,
                    "文件",
                    RichText::new(format!("{} 个 · {}", s.entries.len(), human(size)))
                        .size(12.0)
                        .color(TEXT),
                );
                let state = if self.head.as_deref() == Some(s.id.as_str()) {
                    "当前版本"
                } else if s.auto {
                    "保护性快照（自动）"
                } else {
                    "历史"
                };
                field(
                    ui,
                    "状态",
                    RichText::new(state)
                        .size(12.0)
                        .color(if s.auto { AMBER } else { TEXT }),
                );
                field(
                    ui,
                    "上一张",
                    match &s.parent {
                        Some(p) => RichText::new(p.clone()).monospace().size(11.5).color(MUTED),
                        None => RichText::new("（第一张）").size(11.5).color(MUTED),
                    },
                );
                if let Some(l) = &s.label {
                    field(
                        ui,
                        "标签",
                        RichText::new(format!("[{l}]")).size(12.0).color(BLUE),
                    );
                }
            });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("说明").size(11.5).color(MUTED));
            let resp = ui.add_sized(
                [360.0, 24.0],
                egui::TextEdit::singleline(&mut self.note_edit).hint_text("给这张快照补一句"),
            );
            if self.focus_note {
                resp.request_focus();
                self.focus_note = false;
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                acts.push(Act::SaveNote);
            }
            if ui.button("保存说明").clicked() {
                acts.push(Act::SaveNote);
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("标签").size(11.5).color(MUTED));
            let resp = ui.add_sized(
                [160.0, 24.0],
                egui::TextEdit::singleline(&mut self.label_input).hint_text("如 good / 可用"),
            );
            if self.focus_label {
                resp.request_focus();
                self.focus_label = false;
            }
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let name = self.label_input.clone();
                acts.push(Act::ApplyLabel(name));
            }
            if ui.button("打标签").clicked() {
                let name = self.label_input.clone();
                acts.push(Act::ApplyLabel(name));
            }
            if s.label.is_some() && ui.button("撕标签").clicked() {
                acts.push(Act::ClearLabel);
            }
            if self.tab != DetailTab::Info {
                return;
            }
            ui.separator();
            if ui.button("复制编号").clicked() {
                acts.push(Act::Copy(s.id.clone()));
            }
            if ui.button("在资源管理器中显示仓库").clicked() {
                acts.push(Act::RevealRoot);
            }
        });
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            if ui
                .add(egui::Button::new(RichText::new("打开这次的文件").strong()))
                .clicked()
            {
                acts.push(Act::OpenSnap(s.id.clone()));
            }
            if ui.button("导出到文件夹…").clicked() {
                acts.push(Act::Export(s.id.clone()));
            }
            if ui.button("还原到这一版…").clicked() {
                acts.push(Act::AskRestore(s.id.clone()));
            }
        });
    }

    // ── 底部：状态栏 ───────────────────────────────────────────

    // ---------------------------------------------------------------- 状态栏
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let (count, sel) = if self.view.is_snap_list() {
                (
                    format!("{} 项（快照）", self.nav_snaps.len()),
                    self.sel_snap
                        .as_deref()
                        .map(|id| format!("已选中 1 项 · {id}"))
                        .unwrap_or_else(|| "未选中".to_string()),
                )
            } else if matches!(self.view, View::Objects) {
                (
                    format!("对象库 {} 个", self.obj_stats.0),
                    String::new(),
                )
            } else {
                (
                    format!("{} 项（文件）", self.nav_files.len()),
                    self.sel_file
                        .clone()
                        .map(|p| format!("已选中 1 项 · {p}"))
                        .unwrap_or_else(|| "未选中".to_string()),
                )
            };
            ui.label(RichText::new(count).size(11.0).color(MUTED));
            if !sel.is_empty() {
                ui.separator();
                ui.label(RichText::new(sel).size(11.0).color(TEXT));
            }
            ui.separator();
            if !self.status_msg.is_empty() && now_secs() - self.status_at < 8.0 {
                ui.label(RichText::new(self.status_msg.clone()).size(11.0).color(GREEN));
            } else {
                ui.label(
                    RichText::new(
                        "双击打开 · 右键更多 · Ctrl+S 保存 · Ctrl+Z 撤销 · Ctrl+L 路径 · Backspace 向上 · F5 刷新",
                    )
                    .size(11.0)
                    .color(MUTED),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(
                    RichText::new(format!(
                        "对象库 {} 个 / {}",
                        self.obj_stats.0,
                        human(self.obj_stats.1)
                    ))
                    .size(11.0)
                    .color(MUTED),
                );
                if let Some(r) = &self.repo {
                    ui.separator();
                    ui.label(
                        RichText::new(r.root.display().to_string())
                            .size(11.0)
                            .color(MUTED),
                    );
                }
            });
        });
    }

    // ── 弹窗 ───────────────────────────────────────────────────

    // ---------------------------------------------------------------- 对话框
    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(id) = self.confirm_restore.clone() {
            let mut go = false;
            let mut close = false;
            egui::Window::new("还原到这一版")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(
                        RichText::new(format!("把工作区贴回 {id}？"))
                            .size(13.0)
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(
                            "还原前会先把当前工作区另存一张保护性快照，改动不会丢；目标里没有、而上一版有的文件会被删掉。",
                        )
                        .size(11.5)
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.add(egui::Button::new(RichText::new("还原").strong())).clicked() {
                            go = true;
                        }
                        if ui.button("取消").clicked() {
                            close = true;
                        }
                    });
                });
            if go {
                self.act(Act::Restore(id), Some(ctx));
            } else if close {
                self.confirm_restore = None;
            }
        }

        if let Some((n, b)) = self.confirm_gc {
            let mut go = false;
            let mut close = false;
            egui::Window::new("清理对象库")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_max_width(420.0);
                    ui.label(
                        RichText::new(format!("删掉 {} 个没有任何快照引用的对象？", n))
                            .size(13.0)
                            .color(TEXT),
                    );
                    ui.label(
                        RichText::new(format!(
                            "能腾出 {}。只删对象，不动工作区，也不改历史。",
                            human(b)
                        ))
                        .size(11.5)
                        .color(MUTED),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::Button::new(RichText::new("清理").strong()))
                            .clicked()
                        {
                            go = true;
                        }
                        if ui.button("取消").clicked() {
                            close = true;
                        }
                    });
                });
            if go {
                self.act(Act::GcReal, Some(ctx));
            } else if close {
                self.confirm_gc = None;
            }
        }

        if self.show_maint {
            let mut open = true;
            egui::Window::new("维护与体检")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(460.0)
                .show(ctx, |ui| {
                    egui::Grid::new("maint_grid")
                        .num_columns(2)
                        .spacing([14.0, 5.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("对象").size(11.5).color(MUTED));
                            ui.label(
                                RichText::new(format!(
                                    "{} 个 / {}",
                                    self.obj_stats.0,
                                    human(self.obj_stats.1)
                                ))
                                .size(12.0)
                                .color(TEXT),
                            );
                            ui.end_row();
                            ui.label(RichText::new("快照").size(11.5).color(MUTED));
                            ui.label(
                                RichText::new(format!("{} 张", self.history.len()))
                                    .size(12.0)
                                    .color(TEXT),
                            );
                            ui.end_row();
                        });
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("体检").clicked() {
                            self.maint_verify = Some(match &self.repo {
                                Some(r) if r.exists() => r.verify(),
                                _ => Vec::new(),
                            });
                        }
                        if ui.button("计算可回收").clicked() {
                            if let Some(r) = &self.repo {
                                match r.gc(true) {
                                    Ok((n, b)) => {
                                        self.maint_msg =
                                            format!("可回收 {n} 个对象 / {}", human(b));
                                        self.confirm_gc = Some((n, b));
                                        self.show_maint = false;
                                    }
                                    Err(e) => self.maint_msg = e,
                                }
                            }
                        }
                    });
                    if let Some(bad) = &self.maint_verify {
                        ui.add_space(6.0);
                        if bad.is_empty() {
                            ui.label(
                                RichText::new("对象齐全，内容哈希与大小都对得上。")
                                    .size(11.5)
                                    .color(GREEN),
                            );
                        } else {
                            ui.label(
                                RichText::new(format!("查出 {} 处问题：", bad.len()))
                                    .size(11.5)
                                    .color(RED),
                            );
                            for b in bad.iter().take(12) {
                                ui.label(RichText::new(b.clone()).size(11.0).color(RED));
                            }
                        }
                    }
                    if !self.maint_msg.is_empty() {
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(self.maint_msg.clone())
                                .size(11.5)
                                .color(MUTED),
                        );
                    }
                });
            if !open {
                self.show_maint = false;
            }
        }
    }
}

// ── 控件与绘制小工具 ───────────────────────────────────────────

#[derive(Clone, Copy)]
enum Icon {
    Folder,
    Doc,
    Disk,
    Tag,
}

// ---------------------------------------------------------------- 列表绘制辅助
fn row_ui(ui: &mut egui::Ui, rect: Rect) -> egui::Ui {
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.spacing_mut().item_spacing.x = 0.0;
    row.set_clip_rect(rect.intersect(ui.clip_rect()));
    row
}

fn cell(row: &mut egui::Ui, w: f32, text: RichText) {
    // 先把整格占住，再在格里写字：`allocate_ui_with_layout` 只按内容回退光标，
    // 列宽会被压成文字宽，几列挤成一条。
    let (rect, _) = row.allocate_exact_size(Vec2::new(w, ROW_H), Sense::hover());
    let inner = Rect::from_min_max(
        egui::pos2(rect.left() + 6.0, rect.top()),
        egui::pos2(rect.right() - 4.0, rect.bottom()),
    );
    let mut c = row.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    c.set_clip_rect(rect);
    c.add(egui::Label::new(text).truncate().selectable(false));
}

fn header_cell(ui: &mut egui::Ui, w: f32, text: &str, active: bool, asc: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, HDR_H), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 0.0, HOVER_BG);
    }
    let pos = egui::pos2(rect.left() + 6.0, rect.center().y);
    ui.painter().text(
        pos,
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.0),
        if active { BLUE } else { MUTED },
    );
    if active {
        // 箭头紧跟在表头文字后面，而不是钉在列尾——列很宽时钉在列尾会看不出是谁在排。
        let galley = ui.painter().layout_no_wrap(
            text.to_owned(),
            FontId::proportional(12.0),
            if active { BLUE } else { MUTED },
        );
        ui.painter().text(
            egui::pos2(pos.x + galley.size().x + 5.0, rect.center().y + 1.0),
            Align2::LEFT_CENTER,
            if asc { "▲" } else { "▼" },
            FontId::proportional(8.0),
            BLUE,
        );
    }
    resp.clicked()
}

fn snap_cols(w: f32) -> [f32; 7] {
    let fixed = 58.0 + 152.0 + 58.0 + 80.0 + 94.0 + 152.0;
    let name = (w - fixed - GAP * 2.0).max(170.0);
    [name, 58.0, 152.0, 58.0, 80.0, 94.0, 152.0]
}

fn file_cols(w: f32) -> [f32; 4] {
    let fixed = 58.0 + 84.0 + 128.0;
    let name = (w - fixed - GAP * 2.0).max(200.0);
    [name, 58.0, 84.0, 128.0]
}

/// 卡片里放不下的名字按字数截断，尾部补省略号。
///
/// 不做真正的排版测量：方块宽度固定，中文按"一个字约 12 px"估，
/// 超了截断比让 egui 折行更接近资源管理器的单行文件名观感。
fn clip_text(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn draw_icon(p: &egui::Painter, cell_rect: Rect, icon: Icon) {
    draw_icon_scaled(p, cell_rect, icon, 1.0);
}

/// 同一套矢量图标按倍数放大：列表里 1.0（约 14 px），大图标视图里 2.3（约 33 px）。
///
/// 不做位图缩放：图标本来就是几条矩形和线，按倍数算尺寸比放大一张 14 px 的
/// 贴图干净得多，也不用在资源里再准备一套大图。
fn draw_icon_scaled(p: &egui::Painter, cell_rect: Rect, icon: Icon, scale: f32) {
    let k = scale;
    let c = cell_rect.center();
    match icon {
        Icon::Folder => {
            let r =
                Rect::from_center_size(c + Vec2::new(0.0, 1.0 * k), Vec2::new(14.0 * k, 11.0 * k));
            let tab = Rect::from_min_size(
                egui::pos2(r.left(), r.top() - 2.0 * k),
                Vec2::new(6.0 * k, 3.0 * k),
            );
            let rad = CornerRadius::same((1.0 * k) as u8);
            p.rect_filled(tab, rad, Color32::from_rgb(0xE0, 0xAC, 0x36));
            p.rect_filled(r, rad, Color32::from_rgb(0xF5, 0xC8, 0x55));
            p.rect_stroke(
                r,
                rad,
                Stroke::new(1.0 * k, Color32::from_rgb(0xC2, 0x93, 0x27)),
                StrokeKind::Inside,
            );
        }
        Icon::Doc => {
            let r = Rect::from_center_size(c, Vec2::new(11.0 * k, 13.0 * k));
            let rad = CornerRadius::same((1.0 * k) as u8);
            p.rect_filled(r, rad, WHITE);
            p.rect_stroke(
                r,
                rad,
                Stroke::new(1.0 * k, Color32::from_rgb(0x8A, 0x8F, 0x98)),
                StrokeKind::Inside,
            );
            for i in 0..3 {
                let y = r.top() + 3.5 * k + i as f32 * 3.0 * k;
                p.hline(
                    (r.left() + 2.5 * k)..=(r.right() - 2.5 * k),
                    y,
                    Stroke::new(1.0 * k, Color32::from_rgb(0xB4, 0xB9, 0xC1)),
                );
            }
        }
        Icon::Disk => {
            let r = Rect::from_center_size(c, Vec2::new(13.0 * k, 12.0 * k));
            let rad = CornerRadius::same((2.0 * k) as u8);
            p.rect_filled(r, rad, Color32::from_rgb(0xDA, 0xE2, 0xEC));
            p.rect_stroke(
                r,
                rad,
                Stroke::new(1.0 * k, Color32::from_rgb(0x8A, 0x9A, 0xB0)),
                StrokeKind::Inside,
            );
            p.hline(
                (r.left() + 3.0 * k)..=(r.right() - 3.0 * k),
                r.top() + 3.5 * k,
                Stroke::new(1.0 * k, Color32::from_rgb(0x8A, 0x9A, 0xB0)),
            );
        }
        Icon::Tag => {
            let r = Rect::from_center_size(c, Vec2::new(12.0 * k, 10.0 * k));
            let rad = CornerRadius::same((2.0 * k) as u8);
            p.rect_filled(r, rad, Color32::from_rgb(0xE3, 0xEC, 0xF9));
            p.rect_stroke(
                r,
                rad,
                Stroke::new(1.0 * k, Color32::from_rgb(0x6E, 0x9A, 0xCE)),
                StrokeKind::Inside,
            );
            p.circle_filled(
                r.left_top() + Vec2::new(3.0 * k, 3.0 * k),
                1.3 * k,
                Color32::from_rgb(0x6E, 0x9A, 0xCE),
            );
        }
    }
}

fn line_color(l: &str) -> Color32 {
    if l.starts_with("+ ") {
        GREEN
    } else if l.starts_with("- ") {
        RED
    } else if l.starts_with("（") {
        AMBER
    } else {
        MUTED
    }
}

fn count_lines(lines: &[String]) -> (usize, usize) {
    let mut add = 0;
    let mut del = 0;
    for l in lines {
        if l.starts_with("+ ") {
            add += 1;
        } else if l.starts_with("- ") {
            del += 1;
        }
    }
    (add, del)
}

fn text_of(data: &[u8]) -> (Vec<String>, bool) {
    if data.contains(&0) {
        return (vec!["（二进制文件，不显示原文）".to_string()], true);
    }
    let s = String::from_utf8_lossy(data);
    (s.lines().map(|l| l.to_string()).collect(), false)
}

fn reveal(p: &Path) {
    #[cfg(windows)]
    {
        let arg = format!("/select,{}", p.display());
        let _ = std::process::Command::new("explorer").arg(arg).spawn();
    }
    #[cfg(not(windows))]
    {
        let dir = if p.is_dir() {
            p.to_path_buf()
        } else {
            p.parent().map(|x| x.to_path_buf()).unwrap_or_default()
        };
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

// ---------------------------------------------------------------- 样式与字体
fn install_style(ctx: &egui::Context) {
    let mut v = egui::Visuals::light();
    v.panel_fill = PANEL_BG;
    v.window_fill = WHITE;
    v.extreme_bg_color = WHITE;
    v.faint_bg_color = ZEBRA_BG;
    v.window_stroke = Stroke::new(1.0, BORDER);
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.noninteractive.bg_fill = PANEL_BG;
    v.widgets.inactive.bg_fill = Color32::from_rgb(0xFA, 0xFB, 0xFC);
    v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0xF0, 0xF2, 0xF5);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    v.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0xE6, 0xF0, 0xFB);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x9C, 0xC8, 0xEE));
    v.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.active.weak_bg_fill = Color32::from_rgb(0xCC, 0xE4, 0xF7);
    v.widgets.active.fg_stroke = Stroke::new(1.0, TEXT);
    v.selection.bg_fill = SEL_BG;
    v.selection.stroke = Stroke::new(1.0, BLUE);
    v.hyperlink_color = BLUE;
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.set_visuals_of(egui::Theme::Light, v);

    let mut style = (*ctx.style_of(egui::Theme::Light)).clone();
    style.spacing.item_spacing = Vec2::new(6.0, 4.0);
    style.spacing.button_padding = Vec2::new(8.0, 3.0);
    style.spacing.interact_size = Vec2::new(24.0, 24.0);
    style.spacing.scroll.bar_width = 10.0;
    style.spacing.scroll.floating = false;
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(11.0));
    style
        .text_styles
        .insert(egui::TextStyle::Monospace, FontId::monospace(12.0));
    ctx.set_style_of(egui::Theme::Light, style);
}

fn install_cjk(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    for path in [
        "C:/Windows/Fonts/simhei.ttf",
        "C:/Windows/Fonts/msyh.ttc",
        "C:/Windows/Fonts/simsun.ttc",
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("cjk".to_owned(), egui::FontData::from_owned(bytes).into());
            // 排在默认字体后面：拉丁字母仍用 egui 自带字体，中文落到黑体上
            for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts
                    .families
                    .entry(fam)
                    .or_default()
                    .push("cjk".to_owned());
            }
            break;
        }
    }
    ctx.set_fonts(fonts);
}

impl eframe::App for App {
    // ---------------------------------------------------------------- 主绘制循环
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 任务栏图标：首帧窗口可能还没完全建好，设不上就下一帧再试（设上后只剩一次原子读）。
        crate::taskbar::tick();
        let ctx = ui.ctx().clone();
        self.sync_title(&ctx);
        self.handle_keys(&ctx);

        egui::Panel::top("facula_toolbar")
            .frame(
                egui::Frame::NONE
                    .fill(TOOLBAR_BG)
                    .inner_margin(egui::Margin::symmetric(6, 5)),
            )
            .show(ui, |ui| self.toolbar(ui));

        egui::Panel::top("facula_address")
            .frame(
                egui::Frame::NONE
                    .fill(PANEL_BG)
                    .inner_margin(egui::Margin::symmetric(6, 4)),
            )
            .show(ui, |ui| self.address_bar(ui));

        egui::Panel::bottom("facula_status")
            .exact_size(24.0)
            .frame(
                egui::Frame::NONE
                    .fill(TOOLBAR_BG)
                    .inner_margin(egui::Margin::symmetric(6, 2)),
            )
            .show(ui, |ui| self.status_bar(ui));

        egui::Panel::bottom("facula_detail")
            .resizable(true)
            .default_size(250.0)
            .min_size(110.0)
            .frame(
                egui::Frame::NONE
                    .fill(WHITE)
                    .inner_margin(egui::Margin::symmetric(6, 4)),
            )
            .show(ui, |ui| self.detail(ui));

        egui::Panel::left("facula_nav")
            .resizable(true)
            .default_size(216.0)
            .min_size(150.0)
            .frame(
                egui::Frame::NONE
                    .fill(PANEL_BG)
                    .inner_margin(egui::Margin::symmetric(4, 2)),
            )
            .show(ui, |ui| self.nav(ui));

        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(WHITE))
            .show(ui, |ui| self.list(ui));

        self.dialogs(&ctx);

        if now_secs() - self.status_at < 8.5 {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }
}

/// 窗口图标像素：`dev/tools/make_facula_icon.py` 生成的 128×128 裸 RGBA。
///
/// 直接 include 而不是运行期解码 PNG——这个 crate 没有图像解码依赖，
/// 而图标只有一个尺寸，编译进去正好。
fn app_icon() -> egui::IconData {
    const RGBA: &[u8] = include_bytes!("../../../assets/facula-128.rgba");
    egui::IconData {
        rgba: RGBA.to_vec(),
        width: 128,
        height: 128,
    }
}

/// 启动图形界面。`dir` 为空时用当前目录。
pub fn run(dir: Option<PathBuf>) -> Result<(), String> {
    // 进程级应用标识要在建窗之前定：晚了 Windows 已经按"谁拉起的"分好组。
    crate::taskbar::set_app_id("Penumbra.Facula");
    let title = "Facula 光斑 · 项目管理";
    crate::taskbar::request(title);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1180.0, 740.0])
            .with_min_inner_size([960.0, 560.0])
            .with_title(title)
            .with_icon(app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "Facula 光斑",
        opts,
        Box::new(move |cc| Ok(Box::new(App::new(cc, dir)))),
    )
    .map_err(|e| format!("界面启动失败：{e}"))
}

