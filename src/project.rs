//! Penumbra 项目文件（`.pnbproj`）。
//!
//! 项目文件是 TOML 子集：分节 + `key = "value"` / 字符串数组 / 布尔 / 整数。
//! 它只描述“怎么组织与构建”，不复制源码内容；`.pnb` 仍是代码文件。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::form_design;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildConfiguration {
    pub name: String,
    pub output: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectConfig {
    pub file: PathBuf,
    pub root: PathBuf,
    pub name: String,
    pub entry: String,
    pub default_config: String,
    pub sources: Vec<String>,
    pub exclude: Vec<String>,
    pub bcl: String,
    pub proj: String,
    pub output: String,
    pub wbl: String,
    pub compiler: String,
    pub modules: Vec<String>,
    pub run_function: String,
    pub emit_exe: bool,
    /// `vm`（默认，.pnbx 字节码）或 `native`（x64 汇编 + C ABI）。
    pub backend: String,
    /// 是否允许 `[Unsafe(CPP)]` 内联 C++；默认关闭，必须在项目属性中显式勾选。
    pub allow_unsafe: bool,
    /// `exe`（可执行程序）或 `lib`（类库，产物为 `.pnbdll`）。
    pub kind: String,
    /// 类库引用：相对项目目录的 `.pnbdll` 路径，按书写顺序加载。
    pub references: Vec<String>,
    pub configurations: Vec<BuildConfiguration>,
}

#[allow(dead_code)]
impl ProjectConfig {
    pub fn defaults(file: PathBuf) -> Self {
        let root = file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Self {
            file,
            root,
            name: "Penumbra Project".into(),
            entry: "src/Main.pnb".into(),
            default_config: "Debug".into(),
            sources: vec!["src".into(), "app".into()],
            exclude: vec!["target".into(), "build".into(), ".git".into()],
            bcl: String::new(),
            proj: "proj".into(),
            output: "build".into(),
            wbl: "pnb-layer.toml".into(),
            compiler: String::new(),
            modules: Vec::new(),
            run_function: String::new(),
            emit_exe: true,
            backend: "vm".into(),
            allow_unsafe: false,
            kind: KIND_EXE.into(),
            references: Vec::new(),
            configurations: vec![
                BuildConfiguration {
                    name: "Debug".into(),
                    output: "build/debug".into(),
                },
                BuildConfiguration {
                    name: "Release".into(),
                    output: "build/release".into(),
                },
            ],
        }
    }

    pub fn entry_path(&self) -> PathBuf {
        resolve(&self.root, &self.entry)
    }

    pub fn module_paths(&self) -> Vec<PathBuf> {
        self.modules
            .iter()
            .map(|m| resolve(&self.root, m))
            .collect()
    }

    pub fn output_dir(&self, config: &str) -> PathBuf {
        self.configurations
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(config))
            .map(|c| resolve(&self.root, &c.output))
            .unwrap_or_else(|| resolve(&self.root, &self.output))
    }

    pub fn bcl_dir(&self) -> PathBuf {
        resolve(&self.root, &self.bcl)
    }

    pub fn proj_dir(&self) -> PathBuf {
        resolve(&self.root, &self.proj)
    }

    pub fn wbl_path(&self) -> PathBuf {
        resolve(&self.root, &self.wbl)
    }

    pub fn compiler_path(&self) -> Option<PathBuf> {
        if self.compiler.trim().is_empty() {
            None
        } else {
            Some(resolve(&self.root, &self.compiler))
        }
    }

    pub fn config_names(&self) -> Vec<String> {
        self.configurations.iter().map(|c| c.name.clone()).collect()
    }

    pub fn output_for_config(&self, config: &str, entry_stem: &str) -> PathBuf {
        self.output_dir(config).join(format!("{entry_stem}.pnbx"))
    }

    /// 按后端返回构建主产物：VM 是 `.pnbx`，原生是 `.asm`。
    /// 原生同时会在同目录生成 `.h` 与 `.abi.json`。
    pub fn output_for_backend(&self, config: &str, entry_stem: &str, backend: &str) -> PathBuf {
        let ext = if backend.eq_ignore_ascii_case("native") {
            "asm"
        } else {
            "pnbx"
        };
        self.output_dir(config).join(format!("{entry_stem}.{ext}"))
    }

    pub fn exe_for_config(&self, config: &str, entry_stem: &str) -> PathBuf {
        self.output_dir(config).join(format!("{entry_stem}.exe"))
    }

    pub fn to_text(&self) -> String {
        let mut s = String::new();
        s.push_str("# Penumbra project file\n");
        s.push_str("# 由 Penumbra Studio 维护；路径均相对本文件所在目录。\n\n");
        s.push_str("[project]\n");
        s.push_str(&format!("name = {}\n", quote(&self.name)));
        s.push_str(&format!("entry = {}\n", quote(&self.entry)));
        s.push_str(&format!(
            "default_config = {}\n",
            quote(&self.default_config)
        ));
        s.push_str(&format!("emit_exe = {}\n\n", self.emit_exe));
        s.push_str(&format!("backend = {}\n\n", quote(&self.backend)));
        s.push_str(&format!("allow_unsafe = {}\n\n", self.allow_unsafe));
        s.push_str(&format!("kind = {}\n\n", quote(&self.kind)));
        s.push_str("[references]\n");
        s.push_str(&format!("libs = {}\n\n", array(&self.references)));
        s.push_str("[paths]\n");
        s.push_str(&format!("sources = {}\n", array(&self.sources)));
        s.push_str(&format!("exclude = {}\n", array(&self.exclude)));
        s.push_str(&format!("bcl = {}\n", quote(&self.bcl)));
        s.push_str(&format!("proj = {}\n", quote(&self.proj)));
        s.push_str(&format!("output = {}\n", quote(&self.output)));
        s.push_str(&format!("wbl = {}\n\n", quote(&self.wbl)));
        s.push_str("[compiler]\n");
        s.push_str(&format!("path = {}\n\n", quote(&self.compiler)));
        s.push_str("[modules]\n");
        s.push_str(&format!("files = {}\n\n", array(&self.modules)));
        s.push_str("[run]\n");
        s.push_str(&format!("function = {}\n\n", quote(&self.run_function)));
        for c in &self.configurations {
            s.push_str(&format!("[configurations.{}]\n", c.name));
            s.push_str(&format!("output = {}\n\n", quote(&c.output)));
        }
        s
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建项目目录失败：{e}"))?;
        }
        fs::write(&self.file, self.to_text())
            .map_err(|e| format!("写入项目文件 {} 失败：{e}", self.file.display()))
    }

    /// 在指定目录创建一个最小可运行项目：`.pnbproj` + 入口源文件。
    pub fn create(path: &Path, name: &str) -> Result<Self, String> {
        ProjectConfig::create_kind(path, name, KIND_EXE, None)
    }
}

pub const KIND_EXE: &str = "exe";
pub const KIND_LIB: &str = "lib";

#[derive(Clone, Debug)]
pub struct Solution {
    pub file: PathBuf,
    pub name: String,
    pub projects: Vec<String>,
}

impl Solution {
    pub fn to_text(&self) -> String {
        let mut s = String::from("# Penumbra solution file\n\n");
        s.push_str("[solution]\n");
        s.push_str(&format!("name = {}\n", quote(&self.name)));
        s.push_str(&format!("projects = {}\n", array(&self.projects)));
        s
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.file.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建解决方案目录失败：{e}"))?;
        }
        fs::write(&self.file, self.to_text())
            .map_err(|e| format!("写入解决方案 {} 失败：{e}", self.file.display()))
    }

    /// 解决方案模板：一个可执行项目 + 一个类库项目，引用关系已接好。
    pub fn create(path: &Path, name: &str) -> Result<Self, String> {
        if path.exists() {
            return Err(format!(
                "解决方案文件已存在：{}；换一个名字，或先备份/删除现有项目",
                path.display()
            ));
        }
        let root = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = if name.trim().is_empty() {
            "PenumbraSolution".to_string()
        } else {
            name.trim().to_string()
        };
        let lib_dir = root.join("Lib");
        ProjectConfig::create_kind(
            &lib_dir.join("Lib.pnbproj"),
            "Lib",
            KIND_LIB,
            Some(&name),
        )?;
        let app_dir = root.join("App");
        let mut app = ProjectConfig::create_kind(
            &app_dir.join("App.pnbproj"),
            "App",
            KIND_EXE,
            Some(&name),
        )?;
        app.references = vec!["../Lib/build/debug/Lib.pnbdll".into()];
        write_solution_consumer(&app, false)?;
        app.save()?;
        let sln = Solution {
            file: path.to_path_buf(),
            name,
            projects: vec!["App/App.pnbproj".into(), "Lib/Lib.pnbproj".into()],
        };
        sln.save()?;
        Ok(sln)
    }

    /// 解决方案级图形界面模板：`Lib` 类库 + 引用它的 `App` 图形界面项目（含 `.viproj`）。
    pub fn create_gui(path: &Path, name: &str) -> Result<Self, String> {
        if path.exists() {
            return Err(format!(
                "解决方案文件已存在：{}；换一个名字，或先备份/删除现有项目",
                path.display()
            ));
        }
        let root = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let name = if name.trim().is_empty() {
            "PenumbraSolution".to_string()
        } else {
            name.trim().to_string()
        };
        let lib_dir = root.join("Lib");
        ProjectConfig::create_kind(
            &lib_dir.join("Lib.pnbproj"),
            "Lib",
            KIND_LIB,
            Some(&name),
        )?;
        let app_dir = root.join("App");
        let mut app = ProjectConfig::create_kind(
            &app_dir.join("App.pnbproj"),
            "App",
            "gui",
            Some(&name),
        )?;
        app.references = vec!["../Lib/build/debug/Lib.pnbdll".into()];
        write_solution_consumer(&app, true)?;
        app.save()?;
        let sln = Solution {
            file: path.to_path_buf(),
            name,
            projects: vec!["App/App.pnbproj".into(), "Lib/Lib.pnbproj".into()],
        };
        sln.save()?;
        Ok(sln)
    }
}

impl ProjectConfig {
    pub fn is_lib(&self) -> bool {
        self.kind.eq_ignore_ascii_case(KIND_LIB)
    }

    pub fn reference_paths(&self) -> Vec<PathBuf> {
        self.references
            .iter()
            .map(|r| resolve(&self.root, r))
            .collect()
    }
}

fn sanitize_module(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            out.push(ch);
        }
    }
    if out.is_empty() {
        "App".into()
    } else {
        out
    }
}

/// 解决方案模板的 App 入口：真实调用 Lib 的公开函数，避免“引用了但没用”。
fn write_solution_consumer(app: &ProjectConfig, gui: bool) -> Result<(), String> {
    let body = if gui {
        "fn Main() -> Result<(), WinError> {\n    con.WriteLineInt(lib.Add(40, 2));\n    return win.Main();\n}\n"
    } else {
        "fn Main() -> Result<(), WinError> {\n    con.WriteLineInt(lib.Add(40, 2));\n    return Ok(());\n}\n"
    };
    let header = if gui {
        "namespace app;\n\nusing app.mainwindow as win;\nusing Lib as lib;\nusing System.Console as con;\n\n"
    } else {
        "namespace app;\n\nusing Lib as lib;\nusing System.Console as con;\n\n"
    };
    std::fs::write(app.entry_path(), format!("{header}{body}"))
        .map_err(|e| format!("写入解决方案入口失败：{e}"))
}

pub fn console_template(name: &str) -> String {
    let ns = sanitize_module(name).to_lowercase();
    format!(
        "namespace {ns};\n\nusing System.Console as con;\n\nfn Main() -> Result<(), WinError> {{\n    let who: WStr = w\"Penumbra\";\n    con.WriteLine(`你好，${{who}}！`);\n    return Ok(());\n}}\n"
    )
}

pub fn library_template(name: &str) -> String {
    let ns = sanitize_module(name);
    format!(
        "namespace {ns};\n\n\
         // 类库模板：构建后产出 build/debug/{ns}.pnbdll，供其他项目 references 引用。\n\
         [local] struct Point {{\n    x: int32,\n    y: int32,\n}}\n\n\
         fn Add(left: int32, right: int32) -> int32 {{\n    left + right\n}}\n\n\
         fn Origin() -> Point {{\n    Point {{ x = 0, y = 0 }}\n}}\n\n\
         fn Ping() -> Result<(), WinError> {{\n    Ok(())\n}}\n"
    )
}

/// 图形界面模板的 `.viproj` 与入口源码：从设计文件生成 System.UI 代码与可运行窗体。
pub fn gui_template_assets(name: &str) -> (String, String, String) {
    let ns = sanitize_module(name).to_lowercase();
    let mut form = form_design::DesignerForm::new("Penumbra WinForm");
    form.width = 640;
    form.height = 420;
    form.theme = "Office".into();
    let label = form.add_control(form_design::WidgetKind::Label);
    form.controls[label].name = "lblHint".into();
    form.controls[label].text = "点下面的按钮试试".into();
    form.controls[label].x = 24;
    form.controls[label].y = 24;
    form.controls[label].width = 240;
    let button = form.add_control(form_design::WidgetKind::Button);
    form.controls[button].name = "btnGreet".into();
    form.controls[button].text = "打招呼".into();
    form.controls[button].x = 24;
    form.controls[button].y = 60;
    form.controls[button].width = 96;
    form.controls[button].height = 30;
    let id = form.controls[button].id;
    form.set_handler(id, "Click", "OnGreet".into());
    let viproj = form.to_viproj();
    let generated = form.generate_source("MainWindow");
    let entry = format!(
        "namespace {ns};\n\n\
         using app.mainwindow as win;\n\n\
         // 入口只负责拉起 MainWindow；界面结构与事件都在 src/MainWindow.viproj 里维护。\n\
         fn Main() -> Result<(), WinError> {{\n    return win.Main();\n}}\n"
    );
    (viproj, generated, entry)
}

impl ProjectConfig {
    /// 按模板创建项目：`console`、`lib` 或 `gui`（图形界面，带 .viproj 与生成代码）。
    pub fn create_kind(
        path: &Path,
        name: &str,
        kind: &str,
        _solution: Option<&str>,
    ) -> Result<Self, String> {
        if path.exists() {
            return Err(format!(
                "项目文件已存在：{}；换一个名字，或先备份/删除现有项目",
                path.display()
            ));
        }
        let gui = kind.eq_ignore_ascii_case("gui");
        let mut cfg = ProjectConfig::defaults(path.to_path_buf());
        cfg.name = if name.trim().is_empty() {
            "Penumbra Project".into()
        } else {
            name.trim().to_string()
        };
        cfg.kind = if kind.eq_ignore_ascii_case(KIND_LIB) {
            KIND_LIB.into()
        } else {
            KIND_EXE.into()
        };
        let file_stem = sanitize_module(&cfg.name);
        cfg.entry = if gui {
            "src/Program.pnb".to_string()
        } else {
            format!("src/{file_stem}.pnb")
        };
        let entry = cfg.entry_path();
        if let Some(parent) = entry.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建源码目录失败：{e}"))?;
        }
        if !entry.exists() {
            let text = if gui {
                gui_template_assets(&cfg.name).2
            } else if cfg.is_lib() {
                library_template(&cfg.name)
            } else {
                console_template(&cfg.name)
            };
            fs::write(&entry, text).map_err(|e| format!("写入源文件失败：{e}"))?;
        }
        if gui {
            let (viproj, generated, _) = gui_template_assets(&cfg.name);
            let dir = entry.parent().map(Path::to_path_buf).unwrap_or_default();
            fs::write(dir.join("MainWindow.viproj"), viproj)
                .map_err(|e| format!("写入 .viproj 失败：{e}"))?;
            fs::write(dir.join("MainWindow.generated.pnb"), generated)
                .map_err(|e| format!("写入生成源码失败：{e}"))?;
            cfg.modules.push("src/MainWindow.generated.pnb".into());
        }
        if cfg.is_lib() {
            // 类库没有进程入口，构建产物是 .pnbdll。
            cfg.emit_exe = false;
        }
        cfg.save()?;
        Ok(cfg)
    }
}

pub fn resolve(root: &Path, value: &str) -> PathBuf {
    let p = PathBuf::from(value);
    if p.is_absolute() {
        p
    } else {
        root.join(p)
    }
}

pub fn load(path: &Path) -> Result<ProjectConfig, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let text = fs::read_to_string(&abs)
        .map_err(|e| format!("读取项目文件 {} 失败：{e}", abs.display()))?;
    parse(&abs, &text)
}

/// 在目录里找第一个 `.pnbproj`（按名排序取最小，保证打开项目时可复现）。
/// 工作台用它定位项目根；CLI 侧走 `--project` 显式路径，因此这里在 `pnb` 目标
/// 里没有调用点——保留是因为它与 IDE 共用同一份实现。
#[allow(dead_code)]
pub fn find_in_dir(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|x| x.to_str()) == Some("pnbproj"))
        .collect();
    found.sort();
    found.into_iter().next()
}

fn parse(path: &Path, src: &str) -> Result<ProjectConfig, String> {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut cfg = ProjectConfig::defaults(path.to_path_buf());
    let mut section = String::new();
    let mut had_configs = false;
    let mut saw_emit_exe = false;
    let mut diags = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (idx, raw) in src.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let stripped = strip_comment(raw);
        let line = stripped.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            if let Some(name) = section.strip_prefix("configurations.") {
                let name = name.trim().to_string();
                if !name.is_empty() {
                    if !had_configs {
                        cfg.configurations.clear();
                    }
                    had_configs = true;
                    if !cfg.configurations.iter().any(|c| c.name == name) {
                        cfg.configurations.push(BuildConfiguration {
                            name: name.clone(),
                            output: format!("build/{}", name.to_lowercase()),
                        });
                    }
                }
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            diags.push(format!("第 {line_no} 行不是 key = value：{line}"));
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = value.trim();
        if !seen.insert((section.clone(), key.clone())) {
            diags.push(format!(
                "第 {line_no} 行：配置项 [{section}] {key} 重复"
            ));
            continue;
        }
        match (section.as_str(), key.as_str()) {
            ("project", "name") => cfg.name = string_value(value, &mut diags, line_no),
            ("project", "entry") => cfg.entry = string_value(value, &mut diags, line_no),
            ("project", "default_config") => {
                cfg.default_config = string_value(value, &mut diags, line_no)
            }
            ("project", "emit_exe") => {
                saw_emit_exe = true;
                cfg.emit_exe = bool_value(value, &mut diags, line_no);
            }
            ("project", "backend") => cfg.backend = string_value(value, &mut diags, line_no),
            ("project", "allow_unsafe") => {
                cfg.allow_unsafe = bool_value(value, &mut diags, line_no)
            }
            ("project", "kind") => {
                let k = string_value(value, &mut diags, line_no).to_ascii_lowercase();
                if k != KIND_EXE && k != KIND_LIB {
                    diags.push(format!("第 {line_no} 行：kind 只能是 exe 或 lib，实际 {k}"));
                } else {
                    cfg.kind = k;
                }
            }
            ("references", "libs") => cfg.references = array_value(value, &mut diags, line_no),
            ("paths", "sources") => cfg.sources = array_value(value, &mut diags, line_no),
            ("paths", "exclude") => cfg.exclude = array_value(value, &mut diags, line_no),
            ("paths", "bcl") => cfg.bcl = string_value(value, &mut diags, line_no),
            ("paths", "proj") => cfg.proj = string_value(value, &mut diags, line_no),
            ("paths", "output") => cfg.output = string_value(value, &mut diags, line_no),
            ("paths", "wbl") => cfg.wbl = string_value(value, &mut diags, line_no),
            ("compiler", "path") => cfg.compiler = string_value(value, &mut diags, line_no),
            ("modules", "files") => cfg.modules = array_value(value, &mut diags, line_no),
            ("run", "function") => cfg.run_function = string_value(value, &mut diags, line_no),
            (s, "output") if s.starts_with("configurations.") => {
                let name = s.trim_start_matches("configurations.").to_string();
                if let Some(c) = cfg.configurations.iter_mut().find(|c| c.name == name) {
                    c.output = string_value(value, &mut diags, line_no);
                }
            }
            _ => diags.push(format!("第 {line_no} 行：未知配置项 [{section}] {key}")),
        }
    }
    if !had_configs {
        // 老项目文件或手写文件只写了 [paths] output 时，仍提供 Debug/Release 选择。
        cfg.configurations = vec![
            BuildConfiguration {
                name: "Debug".into(),
                output: cfg.output.clone(),
            },
            BuildConfiguration {
                name: "Release".into(),
                output: cfg.output.clone(),
            },
        ];
    }
    if !saw_emit_exe {
        cfg.emit_exe = true;
    }
    if !cfg
        .configurations
        .iter()
        .any(|c| c.name.eq_ignore_ascii_case(&cfg.default_config))
    {
        diags.push(format!(
            "default_config `{}` 不是已定义的配置",
            cfg.default_config
        ));
    }
    if cfg.output.trim().is_empty() {
        diags.push("paths.output 不能为空".into());
    }
    if !cfg.sources.is_empty() {
        let base = path.parent().unwrap_or_else(|| Path::new("."));
        if !cfg.sources.iter().any(|s| base.join(s).is_dir()) {
            diags.push(format!(
                "paths.sources 中没有任何存在的目录：{}",
                cfg.sources.join(", ")
            ));
        }
    }
    for c in &cfg.configurations {
        if c.output.trim().is_empty() {
            diags.push(format!("配置 `{}` 的 output 不能为空", c.name));
        }
    }
    if cfg.name.trim().is_empty() {
        cfg.name = "Penumbra Project".into();
    }
    if cfg.entry.trim().is_empty() {
        cfg.entry = "src/Main.pnb".into();
    }
    if diags.is_empty() {
        Ok(cfg)
    } else {
        Err(format!(
            "项目文件 {} 有 {} 处问题：\n{}",
            path.display(),
            diags.len(),
            diags.join("\n")
        ))
    }
}

fn strip_comment(s: &str) -> String {
    let mut out = String::new();
    let mut in_str = false;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            out.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' && in_str {
            out.push(ch);
            esc = true;
            continue;
        }
        if ch == '"' {
            in_str = !in_str;
            out.push(ch);
            continue;
        }
        if ch == '#' && !in_str {
            break;
        }
        out.push(ch);
    }
    out
}

fn string_value(v: &str, diags: &mut Vec<String>, line: u32) -> String {
    let t = v.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        unescape(&t[1..t.len() - 1])
    } else {
        diags.push(format!("第 {line} 行：期望字符串，实际 {t}"));
        t.to_string()
    }
}

fn bool_value(v: &str, diags: &mut Vec<String>, line: u32) -> bool {
    match v.trim() {
        "true" => true,
        "false" => false,
        _ => {
            diags.push(format!("第 {line} 行：期望 true/false，实际 {v}"));
            false
        }
    }
}

fn array_value(v: &str, diags: &mut Vec<String>, line: u32) -> Vec<String> {
    let t = v.trim();
    if !(t.starts_with('[') && t.ends_with(']')) {
        diags.push(format!("第 {line} 行：期望字符串数组，实际 {t}"));
        return Vec::new();
    }
    let inner = &t[1..t.len() - 1];
    split_array(inner)
        .into_iter()
        .filter_map(|s| {
            let s = s.trim();
            if s.starts_with('"') && s.ends_with('"') && s.len() >= 2 {
                Some(unescape(&s[1..s.len() - 1]))
            } else {
                diags.push(format!("第 {line} 行：数组元素必须是字符串，实际 {s}"));
                None
            }
        })
        .collect()
}

fn split_array(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut esc = false;
    for ch in s.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        if ch == '\\' && in_str {
            cur.push(ch);
            esc = true;
            continue;
        }
        if ch == '"' {
            in_str = !in_str;
            cur.push(ch);
            continue;
        }
        if ch == ',' && !in_str {
            out.push(cur.clone());
            cur.clear();
        } else {
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn array(items: &[String]) -> String {
    format!(
        "[{}]",
        items
            .iter()
            .map(|s| quote(s))
            .collect::<Vec<_>>()
            .join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_roundtrip() {
        let dir = std::env::temp_dir().join(format!("pnbproj_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        let path = dir.join("Demo.pnbproj");
        let mut cfg = ProjectConfig::defaults(path.clone());
        cfg.name = "Demo".into();
        cfg.entry = "src/Main.pnb".into();
        cfg.modules = vec!["src/Util.pnb".into()];
        cfg.allow_unsafe = true;
        cfg.configurations = vec![BuildConfiguration {
            name: "Debug".into(),
            output: "build/debug".into(),
        }];
        cfg.save().unwrap();
        let loaded = load(&path).unwrap();
        assert_eq!(loaded.name, "Demo");
        assert_eq!(loaded.entry, "src/Main.pnb");
        assert_eq!(loaded.modules, vec!["src/Util.pnb"]);
        assert!(loaded.allow_unsafe);
        assert_eq!(loaded.configurations.len(), 1);
        assert!(loaded
            .output_dir("Debug")
            .ends_with(Path::new("build/debug")));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_rejects_duplicates_bad_arrays_and_unknown_config() {
        let p = Path::new("bad.pnbproj");
        let src = "\u{feff}[project]\nname = \"x\"\nname = \"y\"\nentry = \"src/a.pnb\"\n\
                   [paths]\nsources = [1]\n\n\
                   [project]\ndefault_config = \"Nope\"\n";
        let err = parse(p, src).unwrap_err();
        assert!(err.contains("重复"), "{err}");
        assert!(err.contains("数组元素必须是字符串"), "{err}");
        assert!(err.contains("不是已定义的配置"), "{err}");
    }

    #[test]
    fn create_refuses_to_overwrite_existing_project() {
        let dir = std::env::temp_dir().join(format!("pnbproj_collision_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Keep.pnbproj");
        ProjectConfig::create(&path, "Keep").unwrap();
        let again = ProjectConfig::create(&path, "Keep");
        assert!(again.is_err(), "重复创建不能静默覆盖");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_requires_existing_entry_on_create() {        let dir = std::env::temp_dir().join(format!("pnbproj_create_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("New.pnbproj");
        let cfg = ProjectConfig::create(&path, "New").unwrap();
        assert!(cfg.entry_path().is_file());
        assert!(path.is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
