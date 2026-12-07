//! 命令总线（A5）。
//!
//! 菜单、工具栏、快捷键、命令面板都只说一件事：发出 `Command`。
//! 具体动作在 `IdeApp::exec` 里落一次，别的地方不再各自调用 `self.xxx()`，
//! 这样“这个功能有没有快捷键 / 在不在面板里 / 是否可用”只需要看 `CATALOG`。

use super::*;

/// Facula 的可执行文件名：与本 exe 放在同一目录。
const FACULA_EXE: &str = "facula.exe";

/// 从 IDE 里拉 GUI 程序，别顺带弹一个黑框控制台。
#[cfg(windows)]
fn hide_console(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_cmd: &mut std::process::Command) {}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Command {
    NewFile,
    OpenFile,
    OpenProject,
    OpenFolder,
    Save,
    SaveAs,
    SaveAll,
    CloseDoc,
    CloseProject,
    Rename,
    GotoDefinition,
    FormatDocument,
    Check,
    Build,
    Run,
    DebugContinue,
    ToggleBreakpoint,
    Find,
    Replace,
    GoToLine,
    QuickOpen,
    GlobalSearch,
    ToggleTheme,
    ToggleOutput,
    ToggleInspector,
    NewForm,
    GenerateFormCode,
    Settings,
    Facula,
    Shortcuts,
    About,
}

pub(crate) struct Spec {
    pub cmd: Command,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub group: &'static str,
}

/// 唯一真源：新增功能先在这里登记，再在 `exec` 里落地。
pub(crate) const CATALOG: &[Spec] = &[
    Spec { cmd: Command::NewFile, label: "新建文件", shortcut: "Ctrl+N", group: "文件" },
    Spec { cmd: Command::OpenFile, label: "打开文件", shortcut: "Ctrl+O", group: "文件" },
    Spec { cmd: Command::OpenProject, label: "打开项目", shortcut: "Ctrl+Shift+O", group: "文件" },
    Spec { cmd: Command::OpenFolder, label: "打开文件夹", shortcut: "", group: "文件" },
    Spec { cmd: Command::Save, label: "保存", shortcut: "Ctrl+S", group: "文件" },
    Spec { cmd: Command::SaveAs, label: "另存为", shortcut: "Ctrl+Shift+S", group: "文件" },
    Spec { cmd: Command::SaveAll, label: "全部保存", shortcut: "", group: "文件" },
    Spec { cmd: Command::CloseDoc, label: "关闭文档", shortcut: "Ctrl+W", group: "文件" },
    Spec { cmd: Command::CloseProject, label: "关闭工程", shortcut: "", group: "文件" },
    Spec { cmd: Command::Rename, label: "重命名符号", shortcut: "F2", group: "编辑" },
    Spec { cmd: Command::GotoDefinition, label: "转到定义", shortcut: "F12", group: "编辑" },
    Spec { cmd: Command::FormatDocument, label: "格式化文档", shortcut: "Ctrl+Shift+I", group: "编辑" },
    Spec { cmd: Command::Check, label: "检查", shortcut: "Ctrl+K", group: "构建" },
    Spec { cmd: Command::Build, label: "构建", shortcut: "Ctrl+B", group: "构建" },
    Spec { cmd: Command::Run, label: "运行", shortcut: "F5", group: "构建" },
    Spec { cmd: Command::DebugContinue, label: "继续执行", shortcut: "F5（调试中）", group: "调试" },
    Spec { cmd: Command::ToggleBreakpoint, label: "切换断点", shortcut: "F9", group: "调试" },
    Spec { cmd: Command::Find, label: "查找", shortcut: "Ctrl+F", group: "编辑" },
    Spec { cmd: Command::Replace, label: "替换", shortcut: "Ctrl+H", group: "编辑" },
    Spec { cmd: Command::GoToLine, label: "转到行", shortcut: "Ctrl+G", group: "编辑" },
    Spec { cmd: Command::QuickOpen, label: "快速打开", shortcut: "Ctrl+P", group: "导航" },
    Spec { cmd: Command::GlobalSearch, label: "全局搜索", shortcut: "Ctrl+Shift+F", group: "导航" },
    Spec { cmd: Command::ToggleTheme, label: "切换深浅色", shortcut: "Ctrl+Shift+T", group: "视图" },
    Spec { cmd: Command::ToggleOutput, label: "输出面板", shortcut: "", group: "视图" },
    Spec { cmd: Command::ToggleInspector, label: "属性面板", shortcut: "", group: "视图" },
    Spec { cmd: Command::NewForm, label: "新建窗体", shortcut: "", group: "设计器" },
    Spec { cmd: Command::GenerateFormCode, label: "生成窗体代码", shortcut: "", group: "设计器" },
    Spec { cmd: Command::Settings, label: "项目属性", shortcut: "", group: "工具" },
    Spec { cmd: Command::Facula, label: "项目管理（Facula）", shortcut: "", group: "工具" },
    Spec { cmd: Command::Shortcuts, label: "快捷键一览", shortcut: "", group: "帮助" },
    Spec { cmd: Command::About, label: "关于", shortcut: "", group: "帮助" },
];

impl IdeApp {
    /// 起一个独立进程，仅此而已：Facula 有自己的地址空间、自己的界面和自己的仓库格式，
    /// IDE 不引用它的代码，也不读它的文件。
    pub(crate) fn launch_facula(&mut self) {
        let exe = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join(FACULA_EXE)));
        let Some(exe) = exe.filter(|p| p.is_file()) else {
            self.status = format!("没找到 {FACULA_EXE}：先在 apps/facula 里 cargo build");
            return;
        };
        let mut cmd = std::process::Command::new(&exe);
        hide_console(&mut cmd);
        if self.root.is_dir() {
            cmd.current_dir(&self.root);
        }
        match cmd.spawn() {
            Ok(_) => self.status = format!("已启动 Facula（{}）", self.root.display()),
            Err(e) => self.status = format!("启动 Facula 失败：{e}"),
        }
    }

    /// 命令落地。除了“打开某个对话框”这类纯界面状态，所有动作都走这里。
    pub(crate) fn exec(&mut self, ctx: &egui::Context, cmd: Command) {
        match cmd {
            Command::NewFile => self.new_file(),
            Command::OpenFile => self.open_file_dialog(),
            Command::OpenProject => self.open_project_dialog(),
            Command::OpenFolder => self.open_folder_dialog(),
            Command::Save => {
                self.save_active();
            }
            Command::SaveAs => {
                self.save_as_doc(self.active);
            }
            Command::SaveAll => {
                self.save_all();
            }
            Command::CloseDoc => self.request_close_doc(self.active),
            Command::CloseProject => {
                if self.save_all() {
                    self.close_project();
                }
            }
            Command::Rename => self.open_rename(),
            Command::GotoDefinition => self.goto_definition(),
            Command::FormatDocument => self.format_document(),
            Command::Check => self.start_job(JobKind::Check),
            Command::Build => self.start_job(JobKind::Build),
            Command::Run => self.start_job(JobKind::Run),
            Command::DebugContinue => {
                if self.debug_session.as_ref().is_some_and(|s| s.stopped) {
                    self.debug_send("continue");
                } else {
                    self.start_job(JobKind::Run);
                }
            }
            Command::ToggleBreakpoint => {
                self.toggle_breakpoint();
            }
            Command::Find => {
                self.find_open = true;
                self.focus_find = true;
            }
            Command::Replace => {
                // 替换栏挂在查找栏上：只开 replace 不开 find，面板根本不会画出来。
                self.find_open = true;
                self.replace_open = true;
                self.focus_replace = true;
            }
            Command::GoToLine => {
                self.show_goto = true;
                self.focus_goto = true;
            }
            Command::QuickOpen => {
                self.show_quick_open = true;
                self.focus_quick = true;
            }
            Command::GlobalSearch => {
                self.show_global_search = true;
                self.focus_global = true;
            }
            Command::ToggleTheme => {
                let next = if self.theme.is_dark() {
                    ThemeMode::Light
                } else {
                    ThemeMode::Dark
                };
                self.set_theme(ctx, next);
            }
            Command::ToggleOutput => self.show_output = !self.show_output,
            Command::ToggleInspector => self.show_inspector = !self.show_inspector,
            Command::NewForm => self.new_form(),
            Command::GenerateFormCode => self.generate_designer_code(self.active, true),
            Command::Settings => self.open_settings(),
            Command::Facula => self.launch_facula(),
            Command::Shortcuts => self.show_shortcuts = true,
            Command::About => self.show_about = true,
        }
    }

    /// Ctrl+Shift+P 命令面板：按标题过滤 `CATALOG`，回车执行第一条。
    pub(crate) fn command_palette(&mut self, ctx: &egui::Context) {
        if !self.palette_open {
            return;
        }
        let mut close = false;
        let mut run: Option<Command> = None;
        egui::Window::new("命令")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 72.0))
            .show(ctx, |ui| {
                ui.set_width(460.0);
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.palette_query)
                        .hint_text("输入命令，回车执行")
                        .desired_width(f32::INFINITY),
                );
                if self.focus_palette {
                    edit.request_focus();
                    self.focus_palette = false;
                }
                let q = self.palette_query.to_lowercase();
                let mut shown = 0usize;
                let mut first: Option<Command> = None;
                for spec in CATALOG {
                    let hay = format!("{} {} {}", spec.label, spec.shortcut, spec.group);
                    if !q.is_empty() && !hay.to_lowercase().contains(&q) {
                        continue;
                    }
                    shown += 1;
                    if first.is_none() {
                        first = Some(spec.cmd);
                    }
                    let text = if spec.shortcut.is_empty() {
                        format!("{}  ·  {}", spec.label, spec.group)
                    } else {
                        format!("{}  ·  {}  ·  {}", spec.label, spec.group, spec.shortcut)
                    };
                    if ui.selectable_label(false, text).clicked() {
                        run = Some(spec.cmd);
                    }
                }
                if shown == 0 {
                    ui.label(RichText::new("没有匹配的命令").color(pal().muted));
                }
                let enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                let esc = ui.input(|i| i.key_pressed(egui::Key::Escape));
                if esc {
                    close = true;
                }
                if enter {
                    run = first;
                }
            });
        if let Some(cmd) = run {
            self.exec(ctx, cmd);
            close = true;
        }
        if close {
            self.palette_open = false;
            self.palette_query.clear();
        }
    }
}
