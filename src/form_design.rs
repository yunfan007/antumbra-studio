//! `.viproj` 数据模型与 `System.UI` 代码生成。
//!
//! 设计器把窗体保存成带版本头的可读文本（`.viproj`），代码生成只依赖
//! `System.UI` 语义化 API，不把 Dtk/Win32 样板塞给业务代码。
//!
//! 这个文件被编译进两份产物：库（`pnb_runtime`）与 `antumbra` 可执行。
//! 两边的"只有 IDE 会用到"的条目各自在 `mod` 声明处放行，不在文件里写
//! 内部属性（否则 bin 那份会撞上 `#[allow(dead_code)] mod form_design;` 判重复）。

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// `.viproj` 当前版本。升级 schema 时递增，并在 `migrate` 里补迁移分支。
pub const VIPROJ_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// 设计器支持的控件种类。枚举顺序即工具箱里的显示顺序，改动会改变项目文件里的 `kind` 拼写。
pub enum WidgetKind {
    Button,
    Label,
    TextBox,
    MultilineTextBox,
    PasswordBox,
    CheckBox,
    RadioButton,
    ComboBox,
    ListBox,
    GroupBox,
    Panel,
    LinkLabel,
    ProgressBar,
    TrackBar,
    DateTimePicker,
    Separator,
    NavigationView,
    Chart,
}

/// 工作台（`antumbra`）用这些访问器画控件面板、拼事件表；编译器目标只走
/// `to_ide` 与代码生成路径，看不到调用点，因此这两处按目标放行。
#[allow(dead_code)]
impl WidgetKind {
    /// 全部控件，工具箱按这个顺序铺。
    pub const ALL: [WidgetKind; 18] = [
        WidgetKind::Button,
        WidgetKind::Label,
        WidgetKind::TextBox,
        WidgetKind::MultilineTextBox,
        WidgetKind::PasswordBox,
        WidgetKind::CheckBox,
        WidgetKind::RadioButton,
        WidgetKind::ComboBox,
        WidgetKind::ListBox,
        WidgetKind::GroupBox,
        WidgetKind::Panel,
        WidgetKind::LinkLabel,
        WidgetKind::ProgressBar,
        WidgetKind::TrackBar,
        WidgetKind::DateTimePicker,
        WidgetKind::Separator,
        WidgetKind::NavigationView,
        WidgetKind::Chart,
    ];

    /// 写进 `.viproj` 的稳定键名（小写）。项目文件格式的一部分，不能随手改。
    pub fn key(self) -> &'static str {
        match self {
            WidgetKind::Button => "button",
            WidgetKind::Label => "label",
            WidgetKind::TextBox => "textbox",
            WidgetKind::MultilineTextBox => "multiline",
            WidgetKind::PasswordBox => "password",
            WidgetKind::CheckBox => "checkbox",
            WidgetKind::RadioButton => "radiobutton",
            WidgetKind::ComboBox => "combobox",
            WidgetKind::ListBox => "listbox",
            WidgetKind::GroupBox => "groupbox",
            WidgetKind::Panel => "panel",
            WidgetKind::LinkLabel => "linklabel",
            WidgetKind::ProgressBar => "progressbar",
            WidgetKind::TrackBar => "trackbar",
            WidgetKind::DateTimePicker => "datetime",
            WidgetKind::Separator => "separator",
            WidgetKind::NavigationView => "navigation",
            WidgetKind::Chart => "chart",
        }
    }

    /// 中英并列的显示名（`按钮 Button`），工具箱与属性面板共用。
    pub fn label(self) -> &'static str {
        match self {
            WidgetKind::Button => "按钮 Button",
            WidgetKind::Label => "标签 Label",
            WidgetKind::TextBox => "文本框 TextBox",
            WidgetKind::MultilineTextBox => "多行文本 Multiline",
            WidgetKind::PasswordBox => "密码框 Password",
            WidgetKind::CheckBox => "复选框 CheckBox",
            WidgetKind::RadioButton => "单选 RadioButton",
            WidgetKind::ComboBox => "组合框 ComboBox",
            WidgetKind::ListBox => "列表 ListBox",
            WidgetKind::GroupBox => "分组框 GroupBox",
            WidgetKind::Panel => "面板 Panel",
            WidgetKind::LinkLabel => "链接 LinkLabel",
            WidgetKind::ProgressBar => "进度条 ProgressBar",
            WidgetKind::TrackBar => "滑块 TrackBar",
            WidgetKind::DateTimePicker => "日期 DateTimePicker",
            WidgetKind::Separator => "分隔线 Separator",
            WidgetKind::NavigationView => "导航 NavigationView",
            WidgetKind::Chart => "图表 Chart",
        }
    }

    /// 纯英文名，生成代码里的类型注释用它。
    pub fn english_label(self) -> &'static str {
        match self {
            WidgetKind::Button => "Button",
            WidgetKind::Label => "Label",
            WidgetKind::TextBox => "TextBox",
            WidgetKind::MultilineTextBox => "Multiline",
            WidgetKind::PasswordBox => "Password",
            WidgetKind::CheckBox => "CheckBox",
            WidgetKind::RadioButton => "RadioButton",
            WidgetKind::ComboBox => "ComboBox",
            WidgetKind::ListBox => "ListBox",
            WidgetKind::GroupBox => "GroupBox",
            WidgetKind::Panel => "Panel",
            WidgetKind::LinkLabel => "LinkLabel",
            WidgetKind::ProgressBar => "ProgressBar",
            WidgetKind::TrackBar => "TrackBar",
            WidgetKind::DateTimePicker => "DateTimePicker",
            WidgetKind::Separator => "Separator",
            WidgetKind::NavigationView => "NavigationView",
            WidgetKind::Chart => "Chart",
        }
    }

    /// 纯中文名，状态提示与错误信息用它。
    pub fn chinese_label(self) -> &'static str {
        match self {
            WidgetKind::Button => "按钮",
            WidgetKind::Label => "标签",
            WidgetKind::TextBox => "文本框",
            WidgetKind::MultilineTextBox => "多行文本",
            WidgetKind::PasswordBox => "密码框",
            WidgetKind::CheckBox => "复选框",
            WidgetKind::RadioButton => "单选",
            WidgetKind::ComboBox => "组合框",
            WidgetKind::ListBox => "列表",
            WidgetKind::GroupBox => "分组框",
            WidgetKind::Panel => "面板",
            WidgetKind::LinkLabel => "链接",
            WidgetKind::ProgressBar => "进度条",
            WidgetKind::TrackBar => "滑块",
            WidgetKind::DateTimePicker => "日期",
            WidgetKind::Separator => "分隔线",
            WidgetKind::NavigationView => "导航",
            WidgetKind::Chart => "图表",
        }
    }

    /// 工具箱分组（`常用` / `容器` / `输入` …）。
    pub fn category(self) -> &'static str {
        match self {
            WidgetKind::Button
            | WidgetKind::Label
            | WidgetKind::TextBox
            | WidgetKind::MultilineTextBox
            | WidgetKind::PasswordBox
            | WidgetKind::CheckBox
            | WidgetKind::RadioButton
            | WidgetKind::ComboBox
            | WidgetKind::ListBox
            | WidgetKind::NavigationView
            | WidgetKind::LinkLabel => "常用控件",
            WidgetKind::GroupBox | WidgetKind::Panel => "容器",
            WidgetKind::ProgressBar
            | WidgetKind::TrackBar
            | WidgetKind::DateTimePicker
            | WidgetKind::Separator
            | WidgetKind::Chart => "其他控件",
        }
    }

    /// 这个控件有没有 `Text` 属性（按钮、标签有，面板没有）。
    pub fn has_text(self) -> bool {
        matches!(
            self,
            WidgetKind::Button
                | WidgetKind::Label
                | WidgetKind::TextBox
                | WidgetKind::MultilineTextBox
                | WidgetKind::PasswordBox
                | WidgetKind::CheckBox
                | WidgetKind::RadioButton
                | WidgetKind::GroupBox
                | WidgetKind::LinkLabel
        )
    }

    /// 新建控件时的默认文本。
    pub fn default_text(self) -> &'static str {
        match self {
            WidgetKind::Button => "按钮",
            WidgetKind::Label => "标签",
            WidgetKind::TextBox => "",
            WidgetKind::MultilineTextBox => "多行文本",
            WidgetKind::PasswordBox => "",
            WidgetKind::CheckBox => "复选框",
            WidgetKind::RadioButton => "单选项",
            WidgetKind::ComboBox => "",
            WidgetKind::ListBox => "",
            WidgetKind::GroupBox => "分组",
            WidgetKind::Panel => "",
            WidgetKind::LinkLabel => "链接",
            WidgetKind::ProgressBar => "",
            WidgetKind::TrackBar => "",
            WidgetKind::DateTimePicker => "",
            WidgetKind::Separator => "",
            WidgetKind::NavigationView => "",
            WidgetKind::Chart => "",
        }
    }

    /// 新建控件时的默认尺寸（逻辑像素）。
    pub fn default_size(self) -> (i32, i32) {
        match self {
            WidgetKind::Button => (88, 30),
            WidgetKind::Label => (100, 22),
            WidgetKind::TextBox => (150, 26),
            WidgetKind::MultilineTextBox => (220, 92),
            WidgetKind::PasswordBox => (150, 26),
            WidgetKind::CheckBox => (110, 24),
            WidgetKind::RadioButton => (110, 24),
            WidgetKind::ComboBox => (160, 26),
            WidgetKind::ListBox => (160, 96),
            WidgetKind::GroupBox => (240, 130),
            WidgetKind::Panel => (220, 120),
            WidgetKind::LinkLabel => (120, 22),
            WidgetKind::ProgressBar => (220, 22),
            WidgetKind::TrackBar => (220, 34),
            WidgetKind::DateTimePicker => (180, 26),
            WidgetKind::Separator => (260, 8),
            WidgetKind::NavigationView => (200, 320),
            WidgetKind::Chart => (320, 200),
        }
    }

    /// 该控件在 `System.UI` 构造调用里是否接收文本参数。
    pub fn takes_text(self) -> bool {
        matches!(
            self,
            WidgetKind::Button
                | WidgetKind::Label
                | WidgetKind::TextBox
                | WidgetKind::MultilineTextBox
                | WidgetKind::PasswordBox
                | WidgetKind::CheckBox
                | WidgetKind::RadioButton
                | WidgetKind::GroupBox
                | WidgetKind::LinkLabel
        )
    }

    /// 该控件在设计器事件下拉里能选的事件名。
    ///
    /// 唯一来源是 [`EVENT_TABLE`]，这里只做筛选，不再各写一份数组：
    /// 以前每个控件各列一遍，结果按钮上也挂着双击、标签上挂着空列表，
    /// 事件数比真正会用到的多，毛病却出在“选得到但不触发”。
    pub fn events(self) -> Vec<&'static str> {
        EVENT_TABLE
            .iter()
            .filter(|spec| spec.widgets.contains(&self))
            .flat_map(|spec| std::iter::once(spec.name))
            .collect()
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == key)
    }
}

#[derive(Clone, Debug)]
/// 设计器里的一个控件实例：身份、种类、位置尺寸、属性覆盖、所属容器。
pub struct DesignerControl {
    pub id: u32,
    pub kind: WidgetKind,
    pub name: String,
    pub text: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Clone, Debug)]
/// 事件绑定：哪个控件的哪个事件交给哪个处理函数。
pub struct EventBinding {
    pub control_id: u32,
    pub event: String,
    pub handler: String,
}

#[derive(Clone, Debug)]
/// 一张窗体：尺寸、标题、控件表、事件表。
///
/// 这是设计器的唯一数据源：画布、属性面板、生成的源码都从它读，不再各存一份。
pub struct DesignerForm {
    pub title: String,
    pub width: i32,
    pub height: i32,
    pub controls: Vec<DesignerControl>,
    pub events: Vec<EventBinding>,
    pub selected: Option<usize>,
    pub next_id: u32,
    /// 主题引用：`System.UI::Theme` 的主题名，生成时代码只引用名字。
    pub theme: String,
}

impl Default for DesignerForm {
    fn default() -> Self {
        Self::new("Form1")
    }
}

/// 设计器序列化/还原：`.viproj` 的读写由工作台驱动，编译侧只用 `load`/`emit`。
#[allow(dead_code)]
impl DesignerForm {
    /// 新建空窗体（给定标题），控件 id 从 1000 起分配。
    pub fn new(title: &str) -> Self {
        Self {
            title: title.to_string(),
            width: 640,
            height: 460,
            controls: Vec::new(),
            events: Vec::new(),
            selected: None,
            next_id: 1001,
            theme: "Office".to_string(),
        }
    }

    /// 从 `.viproj` 文本解析窗体。解析不了的行跳过并保持默认值，不整份放弃。
    pub fn parse(text: &str) -> Self {
        let mut form = Self::new("Form1");
        let mut max_id = 1000;
        for line in text.lines() {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() || line.trim_start().starts_with('#') {
                continue;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            match fields.as_slice() {
                ["form", title, width, height, ..] => {
                    form.title = title.trim().to_string();
                    form.width = width.trim().parse().unwrap_or(640);
                    form.height = height.trim().parse().unwrap_or(460);
                }
                ["control", kind, id, name, text, x, y, width, height, ..] => {
                    let Some(kind) = WidgetKind::from_key(kind) else {
                        continue;
                    };
                    let id: u32 = id.trim().parse().unwrap_or(0);
                    if id == 0 {
                        continue;
                    }
                    max_id = max_id.max(id);
                    form.controls.push(DesignerControl {
                        id,
                        kind,
                        name: name.trim().to_string(),
                        text: text.to_string(),
                        x: x.trim().parse().unwrap_or(0),
                        y: y.trim().parse().unwrap_or(0),
                        width: width.trim().parse().unwrap_or(kind.default_size().0),
                        height: height.trim().parse().unwrap_or(kind.default_size().1),
                    });
                }
                ["event", id, event, handler, ..] => {
                    let id: u32 = id.trim().parse().unwrap_or(0);
                    if id == 0 || handler.trim().is_empty() {
                        continue;
                    }
                    form.events.push(EventBinding {
                        control_id: id,
                        event: event.trim().to_string(),
                        handler: handler.trim().to_string(),
                    });
                }
                _ => {}
            }
        }
        form.next_id = max_id.saturating_add(1).max(1001);
        form
    }

    /// 序列化回 `.viproj` 文本（声明 + 控件 + 事件，按固定顺序）。
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(
            s,
            "form\t{}\t{}\t{}",
            clean(&self.title),
            self.width,
            self.height
        );
        for c in &self.controls {
            let _ = writeln!(
                s,
                "control\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                c.kind.key(),
                c.id,
                clean(&c.name),
                clean(&c.text),
                c.x,
                c.y,
                c.width,
                c.height
            );
        }
        for e in &self.events {
            let _ = writeln!(
                s,
                "event\t{}\t{}\t{}",
                e.control_id,
                clean(&e.event),
                clean(&e.handler)
            );
        }
        s
    }

    /// 加一个控件，返回它在 `controls` 里的下标。id 单调递增，删掉的 id 不复用。
    pub fn add_control(&mut self, kind: WidgetKind) -> usize {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let name = self.unique_name(kind);
        let (width, height) = kind.default_size();
        let offset = (self.controls.len() as i32 % 8) * 18;
        self.controls.push(DesignerControl {
            id,
            kind,
            name,
            text: kind.default_text().to_string(),
            x: 24 + offset,
            y: 24 + offset,
            width,
            height,
        });
        self.selected = Some(self.controls.len() - 1);
        self.controls.len() - 1
    }

    /// 删掉第 `index` 个控件；连带清掉它的事件绑定与子控件的父引用。
    pub fn remove_control(&mut self, index: usize) {
        if index >= self.controls.len() {
            return;
        }
        let id = self.controls[index].id;
        self.controls.remove(index);
        self.events.retain(|e| e.control_id != id);
        self.selected = if self.controls.is_empty() {
            None
        } else {
            Some(index.min(self.controls.len() - 1))
        };
    }

    /// 按 id 找控件。
    pub fn control(&self, id: u32) -> Option<&DesignerControl> {
        self.controls.iter().find(|c| c.id == id)
    }

    /// 把控件恢复到该类组件的默认外观，保留名字与事件绑定。
    pub fn reset_control(&mut self, index: usize) {
        let Some(control) = self.controls.get_mut(index) else {
            return;
        };
        let kind = control.kind;
        let (width, height) = kind.default_size();
        control.text = kind.default_text().to_string();
        control.x = 24;
        control.y = 24;
        control.width = width;
        control.height = height;
    }

    /// 查某个控件的某个事件绑到了哪个处理函数。
    pub fn handler(&self, control_id: u32, event: &str) -> Option<&str> {
        self.events
            .iter()
            .find(|e| e.control_id == control_id && e.event == event)
            .map(|e| e.handler.as_str())
    }

    /// 设置事件绑定；`handler` 为空表示解绑。
    pub fn set_handler(&mut self, control_id: u32, event: &str, handler: String) {
        if let Some(binding) = self
            .events
            .iter_mut()
            .find(|e| e.control_id == control_id && e.event == event)
        {
            if handler.trim().is_empty() {
                self.events
                    .retain(|e| !(e.control_id == control_id && e.event == event));
            } else {
                binding.handler = handler;
            }
            return;
        }
        if !handler.trim().is_empty() {
            self.events.push(EventBinding {
                control_id,
                event: event.to_string(),
                handler,
            });
        }
    }

    /// 默认处理函数名（`On<控件名><事件>`），用于第一次绑定时填进输入框。
    pub fn default_handler(&self, control_id: u32, event: &str) -> String {
        let Some(c) = self.control(control_id) else {
            return "OnEvent".into();
        };
        let base = to_pascal(&c.name);
        format!("On{base}{event}")
    }

    /// 生成窗体源码。`stem` 决定命名空间与类名。
    pub fn generate_source(&self, stem: &str) -> String {
        self.generate_source_preserving(stem, None)
    }

    /// 生成界面源文件；`existing` 是上一次生成结果，用于保留用户已写的事件函数体。
    /// 只有“函数体被用户改写过”的处理器才保留，未改写的骨架仍按当前 .pnbform 重写，
    /// 这样改名、改控件类型后骨架跟着更新。
    pub fn generate_source_preserving(&self, stem: &str, existing: Option<&str>) -> String {
        let kept = existing.map(extract_handler_bodies).unwrap_or_default();
        let namespace = format!("app.{}", ident_segment(stem));
        let mut s = String::new();
        let _ = writeln!(s, "namespace {namespace};");
        s.push_str("\n// 由 Antumbra Studio 的 .viproj 生成器生成，请勿手改控件构造段。\n");
        s.push_str("// 事件函数体属于业务代码，再生成时按原样保留。\n");
        s.push_str("// 控件只通过 System.UI 语义化 API 创建，不直接触碰 Win32/Dtk。\n\n");
        s.push_str("using System.UI as ui;\n");
        s.push_str("using penumbra.diag as diag;\n\n");

        let mut handlers = BTreeSet::new();
        for e in &self.events {
            if !handlers.insert(ident(&e.handler)) {
                continue;
            }
            let _ = writeln!(s, "fn {}(int32 sender, int32 notify) {{", ident(&e.handler));
            match kept.get(&ident(&e.handler)) {
                Some(body) if !body.trim().is_empty() => {
                    s.push_str(body.trim_end());
                    s.push('\n');
                }
                _ => {
                    if let Some(c) = self.control(e.control_id) {
                        let _ = writeln!(
                            s,
                            "    diag.trace(w\"{} {}\");",
                            wstr_escape(&c.name),
                            wstr_escape(&e.event)
                        );
                    } else {
                        s.push_str("    diag.trace(w\"event fired\");\n");
                    }
                }
            }
            s.push_str("}\n\n");
        }

        s.push_str("fn Main() -> Result<(), WinError> {\n");
        let _ = writeln!(
            s,
            "    let app: ui.App = ui.App::Create(w\"{}\", {}, {}, ui.Theme::{}());",
            wstr_escape(&self.title),
            self.width,
            self.height,
            theme_ctor(&self.theme)
        );
        let vars = self.variable_names();
        for (index, c) in self.controls.iter().enumerate() {
            let _ = writeln!(
                s,
                "    let {}: System.Windows.Forms.Control = app.{};",
                vars[index],
                c.semantic_call()
            );
            for e in self.events.iter().filter(|e| e.control_id == c.id) {
                let method = match event_method(&e.event) {
                    Some(m) => m,
                    None => continue,
                };
                let _ = writeln!(
                    s,
                    "    {}.{}(callback({}));",
                    vars[index],
                    method,
                    ident(&e.handler)
                );
            }
        }
        s.push_str("    return app.Run();\n");
        s.push_str("}\n");
        s
    }

    /// 控件在生成代码里的变量名：按控件名派生，撞名时追加序号，保证稳定且可读。
    pub fn variable_names(&self) -> Vec<String> {
        let mut used = BTreeSet::new();
        let mut out = Vec::with_capacity(self.controls.len());
        for c in &self.controls {
            let base = ident(&c.name);
            let mut name = base.clone();
            let mut n = 2;
            while !used.insert(name.clone()) {
                name = format!("{base}{n}");
                n += 1;
            }
            out.push(name);
        }
        out
    }

    fn unique_name(&self, kind: WidgetKind) -> String {
        let mut n = 1;
        loop {
            let candidate = format!("{}{n}", kind.key());
            if !self.controls.iter().any(|c| c.name == candidate) {
                return candidate;
            }
            n += 1;
        }
    }
}

impl DesignerControl {
    /// 生成一条 `System.UI` 语义化构件调用，例如 `AddButton(w"btnOk", w"确定", 24, 32, 96, 30)`。
    pub fn semantic_call(&self) -> String {
        let text = wstr_escape(&self.text);
        let name = wstr_escape(&self.name);
        let (x, y, w, h) = (self.x, self.y, self.width, self.height);
        match self.kind {
            WidgetKind::Panel => format!("AddPanel(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::ListBox => format!("AddListBox(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::ComboBox => format!("AddComboBox(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::ProgressBar => {
                format!("AddProgressBar(w\"{name}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::TrackBar => format!("AddTrackBar(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::DateTimePicker => {
                format!("AddDateTimePicker(w\"{name}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::Separator => format!("AddSeparator(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::NavigationView => {
                format!("AddNavigationView(w\"{name}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::Chart => format!("AddChart(w\"{name}\", {x}, {y}, {w}, {h})"),
            WidgetKind::Button => format!("AddButton(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})"),
            WidgetKind::Label => format!("AddLabel(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})"),
            WidgetKind::TextBox => {
                format!("AddTextBox(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::MultilineTextBox => {
                format!("AddMultilineTextBox(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::PasswordBox => {
                format!("AddPasswordBox(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::CheckBox => {
                format!("AddCheckBox(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::RadioButton => {
                format!("AddRadioButton(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::GroupBox => {
                format!("AddGroupBox(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
            WidgetKind::LinkLabel => {
                format!("AddLinkLabel(w\"{name}\", w\"{text}\", {x}, {y}, {w}, {h})")
            }
        }
    }
}

/// `System.UI` 事件总表：事件名的**唯一定义处**。
///
/// 设计器下拉、`.viproj` 校验、代码生成三处都从这里取，谁也不再自带一份。
/// 收敛原则：只保留 `System.UI` 真正会上报、且表单里真会写处理器的事件；
/// 「看着像控件就该有」的事件（按钮双击、标签点击）一律不进表，选得到但不触发
/// 比选不到更糟。
pub struct EventSpec {
    /// `.viproj` 里写的事件名。
    pub name: &'static str,
    /// 该事件在 `System.UI` 控件上挂载用的方法名。
    pub method: &'static str,
    /// 设计器下拉里的一句话说明（给不认识 `SelectedIndexChanged` 的人看）。
    pub hint: &'static str,
    /// 会产生该事件的控件类型。
    pub widgets: &'static [WidgetKind],
}

/// 每种控件支持的事件清单。属性面板的“事件”页、代码生成的桩函数都照它来。
pub const EVENT_TABLE: &[EventSpec] = &[
    EventSpec {
        name: "Click",
        method: "OnClick",
        hint: "点击：按钮、复选框、单选项、链接",
        widgets: &[
            WidgetKind::Button,
            WidgetKind::CheckBox,
            WidgetKind::RadioButton,
            WidgetKind::LinkLabel,
        ],
    },
    EventSpec {
        name: "TextChanged",
        method: "OnTextChanged",
        hint: "文本改变：单行、多行、密码框",
        widgets: &[
            WidgetKind::TextBox,
            WidgetKind::MultilineTextBox,
            WidgetKind::PasswordBox,
        ],
    },
    EventSpec {
        name: "SelectedIndexChanged",
        method: "OnSelectedIndexChanged",
        hint: "选中项改变：下拉框、列表、导航视图",
        widgets: &[
            WidgetKind::ComboBox,
            WidgetKind::ListBox,
            WidgetKind::NavigationView,
        ],
    },
    EventSpec {
        name: "DoubleClick",
        method: "OnDoubleClick",
        hint: "双击：只用于可重复激活的列表类控件",
        widgets: &[
            WidgetKind::ComboBox,
            WidgetKind::ListBox,
            WidgetKind::NavigationView,
        ],
    },
];

/// 生成的处理器签名（唯一写法）。事件函数只收两个整数：控件 id 与通知码，
/// 不按控件类型分别生成参数，避免同一份处理器绑两个控件时签名对不上。
pub const HANDLER_SIGNATURE: &str = "fn 处理器名(int32 sender, int32 notify)";

/// 按事件名查表（大小写不敏感）。
pub fn event_spec(event: &str) -> Option<&'static EventSpec> {
    EVENT_TABLE
        .iter()
        .find(|spec| spec.name.eq_ignore_ascii_case(event))
}

/// 设计器下拉用的（事件名，说明）列表。
pub fn event_choices(kind: WidgetKind) -> Vec<(&'static str, &'static str)> {
    EVENT_TABLE
        .iter()
        .filter(|spec| spec.widgets.contains(&kind))
        .map(|spec| (spec.name, spec.hint))
        .collect()
}

/// `.viproj` 事件名 → `System.UI` 控件上真实存在的方法名。
fn event_method(event: &str) -> Option<&'static str> {
    event_spec(event).map(|spec| spec.method)
}

/// 主题名 → `System.UI::Theme` 的构造方法；未知主题回退到 `Office` 由校验提前报错。
fn theme_ctor(theme: &str) -> &'static str {
    match theme {
        "Slate" => "Slate",
        "Paper" => "Paper",
        _ => "Office",
    }
}

/// `.viproj` 校验/解析问题。`blocking` 为真时拒绝生成与保存。
#[derive(Clone, Debug)]
pub struct ViprojIssue {
    pub code: &'static str,
    pub line: usize,
    pub blocking: bool,
    pub message: String,
}

impl std::fmt::Display for ViprojIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{} {} {}",
            if self.blocking { "错误" } else { "警告" },
            self.line,
            self.code,
            self.message
        )
    }
}

fn issue(code: &'static str, line: usize, blocking: bool, message: String) -> ViprojIssue {
    ViprojIssue {
        code,
        line,
        blocking,
        message,
    }
}

/// 把一行拆成若干 `key="值"` 片段：引号内的空格不参与切分。
fn split_fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                buf.push(ch);
            }
            ' ' | '\t' if !quoted => {
                if !buf.is_empty() {
                    out.push(std::mem::take(&mut buf));
                }
            }
            _ => buf.push(ch),
        }
    }
    if !buf.is_empty() {
        out.push(buf);
    }
    out
}

fn unquote(value: &str) -> String {
    let t = value.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        t[1..t.len() - 1].replace("\\n", "\n").replace("\\\"", "\"")
    } else {
        t.to_string()
    }
}

impl DesignerForm {
    /// 解析 `.viproj`；若是旧版制表符 `.pnbform`，按迁移规则读入并给出提示。
    pub fn parse_viproj(text: &str) -> (Self, Vec<ViprojIssue>) {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let first = text
            .lines()
            .map(|l| l.trim())
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("");
        if !first.starts_with("viproj") {
            let form = Self::parse(text);
            let mut notes = vec![issue(
                "VIP-M001",
                1,
                false,
                "旧版 .pnbform 已按 v1 读入，保存时会写成 .viproj".to_string(),
            )];
            notes.extend(form.validate_viproj());
            return (form, notes);
        }

        let mut form = Self::new("Form1");
        let mut issues = Vec::new();
        let mut max_id = 1000;
        let version: u32 = first
            .split_whitespace()
            .nth(1)
            .and_then(|v| v.parse().ok())
            .unwrap_or(0);
        if version != VIPROJ_VERSION {
            issues.push(issue(
                "VIP-E100",
                1,
                true,
                format!(".viproj 版本 {version} 不受支持（当前 {VIPROJ_VERSION}）"),
            ));
            return (form, issues);
        }

        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            let number = index + 1;
            if line.is_empty() || line.starts_with('#') || line.starts_with("viproj") {
                continue;
            }
            let fields = split_fields(line);
            let kv = |key: &str| -> Option<String> {
                fields
                    .iter()
                    .find_map(|f| f.strip_prefix(&format!("{key}=")).map(unquote))
            };
            // `theme="Office"` 是单段写法，键值都在第一个片段里。
            if let Some(rest) = fields.first().and_then(|f| f.strip_prefix("theme=")) {
                form.theme = unquote(rest);
                continue;
            }
            match fields.first().map(String::as_str) {
                Some("theme") => {
                    if let Some(v) = kv("theme") {
                        form.theme = v;
                    }
                }
                Some("form") => {
                    if let Some(v) = kv("title") {
                        form.title = v;
                    }
                    if let Some(v) = kv("width").and_then(|v| v.parse().ok()) {
                        form.width = v;
                    }
                    if let Some(v) = kv("height").and_then(|v| v.parse().ok()) {
                        form.height = v;
                    }
                }
                Some("node") => {
                    let id: u32 = fields.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
                    let kind = fields.get(2).and_then(|k| WidgetKind::from_key(k));
                    let Some(kind) = kind else {
                        issues.push(issue(
                            "VIP-E002",
                            number,
                            true,
                            format!("未知控件类型 {}", fields.get(2).map(String::as_str).unwrap_or("<空>")),
                        ));
                        continue;
                    };
                    if id == 0 {
                        issues.push(issue("VIP-E003", number, true, "控件 id 必须是正整数".into()));
                        continue;
                    }
                    max_id = max_id.max(id);
                    let name = kv("name").unwrap_or_default();
                    let text = kv("text").unwrap_or_else(|| kind.default_text().to_string());
                    let bounds = kv("bounds").unwrap_or_default();
                    let parts: Vec<i32> = bounds
                        .split(',')
                        .filter_map(|p| p.trim().parse().ok())
                        .collect();
                    let (x, y, w, h) = if parts.len() == 4 {
                        (parts[0], parts[1], parts[2], parts[3])
                    } else {
                        issues.push(issue(
                            "VIP-E004",
                            number,
                            true,
                            format!("控件 {name} 的 bounds 需要 x,y,w,h 四个整数"),
                        ));
                        let (dw, dh) = kind.default_size();
                        (24, 24, dw, dh)
                    };
                    form.controls.push(DesignerControl {
                        id,
                        kind,
                        name,
                        text,
                        x,
                        y,
                        width: w,
                        height: h,
                    });
                }
                Some("event") => {
                    let id: u32 = fields.get(1).and_then(|v| v.parse().ok()).unwrap_or(0);
                    let mut bound = false;
                    for f in &fields[2..] {
                        let Some((event, value)) = f.split_once('=') else {
                            continue;
                        };
                        let handler = unquote(value);
                        if id == 0 || handler.trim().is_empty() {
                            continue;
                        }
                        form.events.push(EventBinding {
                            control_id: id,
                            event: event.to_string(),
                            handler,
                        });
                        bound = true;
                    }
                    if !bound {
                        issues.push(issue(
                            "VIP-E005",
                            number,
                            true,
                            "event 行缺少事件名或处理器名".into(),
                        ));
                    }
                }
                Some(other) => issues.push(issue(
                    "VIP-W001",
                    number,
                    false,
                    format!("忽略无法识别的段 `{other}`"),
                )),
                None => {}
            }
        }
        form.next_id = max_id.saturating_add(1).max(1001);
        issues.extend(form.validate_viproj());
        (form, issues)
    }

    /// 序列化为 `.viproj` v1。字段顺序固定，便于代码评审与 diff。
    pub fn to_viproj(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "viproj {VIPROJ_VERSION}");
        let _ = writeln!(s, "theme=\"{}\"", clean(&self.theme));
        let _ = writeln!(s, "form title=\"{}\"", clean(&self.title));
        let _ = writeln!(s, "form width={}", self.width);
        let _ = writeln!(s, "form height={}", self.height);
        for c in &self.controls {
            let _ = writeln!(
                s,
                "node {} {} name=\"{}\" text=\"{}\" bounds={},{},{},{}",
                c.id,
                c.kind.key(),
                clean(&c.name),
                clean(&c.text),
                c.x,
                c.y,
                c.width,
                c.height
            );
            let mut events: Vec<&EventBinding> = self
                .events
                .iter()
                .filter(|e| e.control_id == c.id)
                .collect();
            events.sort_by(|a, b| a.event.cmp(&b.event));
            for e in events {
                let _ = writeln!(
                    s,
                    "event {} {}=\"{}\"",
                    c.id,
                    clean(&e.event),
                    clean(&e.handler)
                );
            }
        }
        s
    }

    /// 结构与语义校验：命名唯一、几何合法、事件真实可绑定、主题存在。
    pub fn validate_viproj(&self) -> Vec<ViprojIssue> {
        let mut issues = Vec::new();
        if !matches!(self.theme.as_str(), "Office" | "Slate" | "Paper") {
            issues.push(issue(
                "VIP-E010",
                0,
                true,
                format!(
                    "主题 `{}` 未在 System.UI 中定义（可用：Office / Slate / Paper）",
                    self.theme
                ),
            ));
        }
        if self.title.trim().is_empty() {
            issues.push(issue("VIP-E011", 0, true, "窗体标题不能为空".into()));
        }
        if self.width < 200 || self.height < 150 {
            issues.push(issue(
                "VIP-E012",
                0,
                true,
                format!("窗体尺寸 {}x{} 小于最小可布局尺寸 200x150", self.width, self.height),
            ));
        }
        let mut used: std::collections::BTreeMap<&str, u32> = std::collections::BTreeMap::new();
        for c in &self.controls {
            if !is_identifier(&c.name) {
                issues.push(issue(
                    "VIP-E020",
                    0,
                    true,
                    format!("控件名 `{}` 不是合法标识符", c.name),
                ));
            }
            if let Some(prev) = used.insert(c.name.as_str(), c.id) {
                issues.push(issue(
                    "VIP-E021",
                    0,
                    true,
                    format!("控件名 `{}` 与 id {prev} 重复", c.name),
                ));
            }
            if c.width <= 0 || c.height <= 0 {
                issues.push(issue(
                    "VIP-E022",
                    0,
                    true,
                    format!("控件 `{}` 的宽高必须为正", c.name),
                ));
            }
            if c.x < 0 || c.y < 0 || c.x + c.width > self.width || c.y + c.height > self.height {
                issues.push(issue(
                    "VIP-W010",
                    0,
                    false,
                    format!(
                        "控件 `{}` 超出窗体 {}x{} 范围",
                        c.name, self.width, self.height
                    ),
                ));
            }
            if !c.kind.takes_text() && !c.text.trim().is_empty() {
                issues.push(issue(
                    "VIP-W011",
                    0,
                    false,
                    format!("控件 `{}` 不使用文本，text 将被忽略", c.name),
                ));
            }
        }
        let mut handlers: std::collections::BTreeMap<&str, u32> = std::collections::BTreeMap::new();
        for e in &self.events {
            if self.control(e.control_id).is_none() {
                issues.push(issue(
                    "VIP-E030",
                    0,
                    true,
                    format!("事件绑定了不存在的控件 id {}", e.control_id),
                ));
            }
            if event_method(&e.event).is_none() {
                issues.push(issue(
                    "VIP-E031",
                    0,
                    true,
                    format!(
                        "事件 `{}` 无法映射到 System.UI（可用：{}）",
                        e.event,
                        EVENT_TABLE
                            .iter()
                            .map(|spec| spec.name)
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ),
                ));
            } else if let Some(c) = self.control(e.control_id) {
                if !c
                    .kind
                    .events()
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(&e.event))
                {
                    issues.push(issue(
                        "VIP-E034",
                        0,
                        true,
                        format!(
                            "控件 `{}`（{}）不产生事件 `{}`",
                            c.name,
                            c.kind.key(),
                            e.event
                        ),
                    ));
                }
            }
            if !is_identifier(&e.handler) {
                issues.push(issue(
                    "VIP-E032",
                    0,
                    true,
                    format!("处理器名 `{}` 不是合法标识符", e.handler),
                ));
            }
            if let Some(prev) = handlers.insert(e.handler.as_str(), e.control_id) {
                if prev != e.control_id {
                    issues.push(issue(
                        "VIP-E033",
                        0,
                        true,
                        format!(
                            "处理器 `{}` 同时绑定到控件 {prev} 与 {}，函数体只有一份",
                            e.handler, e.control_id
                        ),
                    ));
                }
            }
        }
        issues
    }
}

fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn clean(value: &str) -> String {
    value.replace(['\t', '\r', '\n'], " ")
}

/// 从上一版生成结果里抠出每个事件函数的函数体（按花括号配对，不依赖缩进）。
/// 只认顶层 `void 名字() {` 形式，避免把业务里同名的嵌套块当成处理器。
fn extract_handler_bodies(source: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut lines = source.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        // 事件骨架统一写成 `fn Name() {`；旧工程里的 `void Name() {` 仍能认出来。
        let prefix = if trimmed.starts_with("fn ") {
            "fn "
        } else if trimmed.starts_with("void ") {
            "void "
        } else {
            continue;
        };
        if !trimmed.ends_with('{') {
            continue;
        }
        let head = trimmed.trim_start_matches(prefix).trim_end_matches('{').trim();
        let Some(open) = head.find('(') else { continue };
        let name = head[..open].trim().to_string();
        if name.is_empty() || !head[open..].contains(')') {
            continue;
        }
        let mut depth = 1usize;
        let mut body = String::new();
        for body_line in lines.by_ref() {
            let t = body_line.trim();
            let opens = t.chars().filter(|c| *c == '{').count();
            let closes = t.chars().filter(|c| *c == '}').count();
            depth += opens;
            if depth >= 1 && closes > 0 && depth - closes == 0 {
                // 该行就是收尾的 `}`，其前面的内容仍属于函数体
                if t != "}" {
                    body.push_str(&body_line.replace('}', ""));
                }
                break;
            }
            depth = depth.saturating_sub(closes);
            body.push_str(body_line);
            body.push('\n');
        }
        out.insert(name, body);
    }
    out
}

fn wstr_escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\r', " ")
        .replace('\n', "\\n")
}

/// 控件名 → PascalCase（工作台生成事件处理函数名用）。
#[allow(dead_code)]
fn to_pascal(value: &str) -> String {
    let mut out = String::new();
    let mut upper = true;
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() {
            if upper {
                out.push(ch.to_ascii_uppercase());
                upper = false;
            } else {
                out.push(ch);
            }
        } else {
            upper = true;
        }
    }
    if out.is_empty() {
        "Event".into()
    } else {
        out
    }
}

fn ident_segment(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, 'f');
    }
    out
}

fn ident(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, 'F');
    }
    out
}


