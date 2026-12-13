//! pnbc —— Penumbra 的参考前端与字节码运行器。
//!
//! 子命令与规范的项目结构对应：
//! * `check`  词法/语法/语义/链接期诊断，不产出机器码；
//! * `build`  生成 `build/*.pnbo`（每模块字节码）与 `build/*.pnbx`（链接后整图）；
//!   加 `--backend native` 时生成 `.asm` / `.h` / `.abi.json`（标量 C ABI 子集）；
//! * `link`   只做链接期判定并打印整图统计（SCC、边数、cycle(accepted)）；
//! * `run`    编译 → 链接 → 在字节码运行器里执行（可 `--image` 直接跑整图）；
//! * `pack`   把 `.pnbx` 附加到当前 `pnb` 可执行文件尾部，生成自包含单文件程序；
//! * `dis`    反汇编字节码，便于核对代码生成。
//!
//! 说明：本实现覆盖规范的语义主干。尚未接线的规范字段会在实际使用处给出
//! 明确诊断，而不是靠 `allow(dead_code)` 静默略过。

mod abi;
mod cabi;
mod ast;mod builtin;
mod builtin_types;
mod bytecode;
mod codegen;
mod cpp;
mod data;
mod diag;
mod diag_catalog;
mod dll_import;
// `pnb` 只用 form_design 的解析与校验，事件表/处理器签名留给 IDE —— 放行。
#[allow(dead_code)]
mod form_design;
mod format;
mod lsp;
mod ico;
mod icon;
mod lexer;
mod library;
mod lifetime;
mod link;
mod native;
mod native_asm;
mod native_crypto;
mod native_app;
mod native_jobs;
mod native_zip;
mod obfuscate;
mod reflect;
mod parser;
mod pkg;
mod pnbi;
mod project;
mod sema;
mod toolchain;
mod ty;
mod vm;

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

struct Opt {
    files: Vec<String>,
    proj_dir: Option<String>,
    out: Option<String>,
    func: Option<String>,
    image: Option<String>,
    wbl: Option<String>,
    bcl: Option<String>,
    exe: Option<String>,
    /// `--icon app.ico`：写进产物的 PE 资源段（`build --exe` 与 `pack` 共用）。
    icon: Option<String>,
    project: Option<String>,
    config: Option<String>,
    backend: Option<String>,
    allow_unsafe: bool,
    breaks: Vec<String>,
    /// 输出 `var` 推导提示（IDE 始终打开；CLI 默认关闭）。
    warn_var: bool,
    /// `--optimize none|speed|size`：来自项目属性，也允许命令行覆盖。
    optimize: String,
    /// `--warn default|all|off`：警告级别。`off` 只压警告，错误照报。
    warn_level: String,
    /// `toolchain --probe`：真实调用 cl.exe 编译并运行一个最小 C++ 程序。
    probe: bool,
    /// 项目声明的类库绝对路径，由 `apply_project` 填充。
    references: Vec<String>,
    /// 工程 `[references] dlls` 里登记的 DLL 声明文件（只用于提示，不参与链接）。
    dll_refs: Vec<String>,
    /// 当前项目是类库：构建产物写 `.pnbdll`。
    lib_build: bool,
    /// `fix-let --check` / `fix-types --check`：只统计，不写文件。
    fix_check: bool,
    /// `fix-types --force`：跳过"已迁移过"的幂等护栏，强制再改一遍。
    fix_force: bool,
    /// `run --stats`：额外打运行期统计（步数、字符串、任务、堆槽）。默认只打程序自己的输出。
    stats: bool,
    /// `run … -- <参数>`：原样传给程序自己的 argv（`System.Cli` 读它）。
    prog_args: Vec<String>,
    /// `clean --dry-run`：只列出会删什么，真不删。
    dry_run: bool,
    /// `obfuscate --level light|medium|heavy`：混淆档位，默认 light。
    level: Option<String>,
    /// `reflect --json`：元数据清单输出成 JSON（给工具读）。
    json: bool,
}

/// 断点定位：`5`（当前模块）或 `模块:5`（多文件工程指定模块）。
/// 只记行号会让所有文件里第 5 行同时命中，多文件调试全靠运气。
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct BreakSpec {
    module: Option<String>,
    line: u32,
}

impl BreakSpec {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        match s.rsplit_once(':') {
            Some((module, line)) => {
                let line = line.parse::<u32>().ok()?;
                Some(Self {
                    module: if module.is_empty() {
                        None
                    } else {
                        Some(module.to_string())
                    },
                    line,
                })
            }
            None => Some(Self {
                module: None,
                line: s.parse::<u32>().ok()?,
            }),
        }
    }

    fn matches(&self, module: &str, line: u32) -> bool {
        self.line == line
            && self
                .module
                .as_deref()
                .map(|m| m == module)
                .unwrap_or(true)
    }

    fn label(&self) -> String {
        match &self.module {
            Some(module) => format!("{module}:{}", self.line),
            None => self.line.to_string(),
        }
    }
}

/// `pnb pkg`（A6）：`.pnbpack` 的打包、安装、列举、卸载。
/// 根目录沿用 `--proj <dir>`，没给就用当前目录，安装进 `<root>/.pnb/packs/<名字>/`。
fn cmd_pkg(o: &Opt) {
    let root = o
        .proj_dir
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let action = o.files.first().map(|s| s.as_str()).unwrap_or("list");
    match action {
        "list" | "ls" => {
            let packs = pkg::list(&root);
            if packs.is_empty() {
                println!("{} 下没有安装包（.pnb/packs)", root.display());
            }
            for (name, version, count, desc) in packs {
                if desc.is_empty() {
                    println!("{name} {version}（{count} 个文件）");
                } else {
                    println!("{name} {version}（{count} 个文件）— {desc}");
                }
            }
        }
        "install" | "add" => {
            let Some(file) = o.files.get(1) else {
                eprintln!("用法：pnb pkg install <x.pnbpack> [--proj <项目目录>]");
                std::process::exit(2);
            };
            match pkg::install(Path::new(file), &root) {
                Ok((name, version, count)) => {
                    println!(
                        "已安装 {name} {version}：{count} 个文件 → {}",
                        root.join(".pnb").join("packs").join(&name).display()
                    );
                    let proj = pkg::pack_proj_dirs(&root);
                    if !proj.is_empty() {
                        println!(
                            "投影目录：{}",
                            proj.iter()
                                .map(|p| p.display().to_string())
                                .collect::<Vec<_>>()
                                .join("; ")
                        );
                    }
                }
                Err(e) => {
                    eprintln!("安装失败：{e}");
                    std::process::exit(1);
                }
            }
        }
        "remove" | "rm" | "uninstall" => {
            let Some(name) = o.files.get(1) else {
                eprintln!("用法：pnb pkg remove <包名> [--proj <项目目录>]");
                std::process::exit(2);
            };
            match pkg::remove(name, &root) {
                Ok(()) => println!("已卸载 {name}"),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        "build" | "pack" => {
            let dir = o
                .files
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            match pkg::pack_dir(&dir) {
                Ok(bytes) => {
                    let out = o
                        .out
                        .clone()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| dir.join("pack.pnbpack"));
                    if let Some(parent) = out.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    if let Err(e) = std::fs::write(&out, &bytes) {
                        eprintln!("写入 {} 失败：{e}", out.display());
                        std::process::exit(1);
                    }
                    println!("写入 {}（{} 字节）", out.display(), bytes.len());
                }
                Err(e) => {
                    eprintln!("打包失败：{e}");
                    std::process::exit(1);
                }
            }
        }
        other => {
            eprintln!("未知的 pkg 动作 `{other}`（可用 list / install / remove / build）");
            std::process::exit(2);
        }
    }
}
/// `pnb obfuscate`：读一枚现成的 `.pnbx`，按档位抹符号/编码字符串，写回另一枚。
/// 不碰源码、不重编译——混淆只对二进制有意义，源码本来就是公开的。
fn cmd_obfuscate(o: &Opt) {
    let src = match o.image.clone() {
        Some(p) => p,
        None => {
            eprintln!("obfuscate 需要 --image <build/x.pnbx>");
            std::process::exit(2);
        }
    };
    let level = match o.level.as_deref() {
        None => obfuscate::Level::Light,
        Some(s) => match obfuscate::Level::parse(s) {
            Some(l) => l,
            None => {
                eprintln!("--level 只认 light / medium / heavy，收到 `{s}`");
                std::process::exit(2);
            }
        },
    };
    let bytes = match std::fs::read(&src) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("读 {src} 失败：{e}");
            std::process::exit(1);
        }
    };
    let mut image = match format::read_pnbx(&bytes) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("{src} 不是可用的整图：{e}");
            std::process::exit(1);
        }
    };
    let rep = obfuscate::obfuscate(&mut image, level);
    let out = o
        .out
        .clone()
        .unwrap_or_else(|| src.replace(".pnbx", ".obf.pnbx"));
    let written = format::write_pnbx_keyed(&image, rep.key);
    if let Err(e) = std::fs::write(&out, &written) {
        eprintln!("写 {out} 失败：{e}");
        std::process::exit(1);
    }
    println!(
        "写入 {out}（{} 档：函数 {}、模块 {}、类型 {}、字段 {}、字符串 {}，{} 字节）",
        level.name(),
        rep.funcs,
        rep.modules,
        rep.types,
        rep.fields,
        rep.strings,
        written.len()
    );
    if level == obfuscate::Level::Heavy && rep.key == 0 {
        eprintln!("内部错误：重档没给出密钥");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------- 命令行解析
fn parse_args(args: Vec<String>) -> (String, Opt) {
    let mut cmd = "check".to_string();
    let mut o = Opt {
        files: Vec::new(),
        proj_dir: None,
        out: None,
        func: None,
        image: None,
        wbl: None,
        bcl: None,
        exe: None,
        icon: None,
        project: None,
        config: None,
        backend: None,
        allow_unsafe: false,
        breaks: Vec::new(),
        warn_var: false,
        optimize: "speed".into(),
        warn_level: "default".into(),
        probe: false,
        references: Vec::new(),
        dll_refs: Vec::new(),
        lib_build: false,
        fix_check: false,
        fix_force: false,
        stats: false,
        prog_args: Vec::new(),
        dry_run: false,
        level: None,
        json: false,
    };
    let mut i = 0;
    // 子命令只在第一个位置参数上生效：`pnb new lib Foo` 里的 `lib` 是模板名，
    // 不是 `pnb lib info` 的子命令；否则会被错误地当成类库检查。
    let mut positional = false;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "check" | "build" | "run" | "debug" | "dis" | "link" | "types" | "pack" | "pkg"
            | "gc.audit" | "new" | "lib" | "viproj" | "abi" | "cabi" | "toolchain" | "fix-let"
            | "fix-types" | "explain" | "clean" | "test" | "fmt" | "doc" | "lsp" | "obfuscate"
            | "reflect"
                if !positional =>
            {
                cmd = a.clone();
                positional = true;
            }
            "--level" => {
                i += 1;
                o.level = args.get(i).cloned();
            }
            "--json" => {
                o.json = true;
            }
            "--dry-run" => {
                o.dry_run = true;
            }
            "--check" => {
                o.fix_check = true;
            }
            "--force" => {
                o.fix_force = true;
            }
            "--break" | "-b" => {
                i += 1;
                if let Some(spec) = args.get(i) {
                    if BreakSpec::parse(spec).is_some() {
                        o.breaks.push(spec.clone());
                    }
                }
            }
            "--probe" => {
                o.probe = true;
            }
            "--proj" => {
                i += 1;
                o.proj_dir = args.get(i).cloned();
            }
            "-o" | "--out" => {
                i += 1;
                o.out = args.get(i).cloned();
            }
            "--fn" => {
                i += 1;
                o.func = args.get(i).cloned();
            }
            "--image" => {
                i += 1;
                o.image = args.get(i).cloned();
            }
            "--wbl" => {
                i += 1;
                o.wbl = args.get(i).cloned();
            }
            "--bcl" => {
                i += 1;
                o.bcl = args.get(i).cloned();
            }
            "--exe" => {
                i += 1;
                o.exe = args.get(i).cloned();
            }
            "--icon" => {
                i += 1;
                o.icon = args.get(i).cloned();
            }
            "--project" => {
                i += 1;
                o.project = args.get(i).cloned();
            }
            "--config" => {
                i += 1;
                o.config = args.get(i).cloned();
            }
            "--backend" => {
                i += 1;
                o.backend = args.get(i).cloned();
            }
            "--allow-unsafe" => {
                o.allow_unsafe = true;
            }
            "--warn-var" => {
                o.warn_var = true;
            }
            // 项目属性里的优化级别与警告级别：IDE 会原样传下来。
            "--optimize" => {
                i += 1;
                let v = args.get(i).map(String::as_str).unwrap_or("<缺失>");
                match v {
                    "none" | "speed" | "size" => o.optimize = v.to_string(),
                    _ => {
                        eprintln!("--optimize 只接受 none / speed / size，实际 `{v}`");
                        std::process::exit(2);
                    }
                }
            }
            "--warn" => {
                i += 1;
                let v = args.get(i).map(String::as_str).unwrap_or("<缺失>");
                match v {
                    "default" | "all" | "off" => o.warn_level = v.to_string(),
                    _ => {
                        eprintln!("--warn 只接受 default / all / off，实际 `{v}`");
                        std::process::exit(2);
                    }
                }
            }
            "--stats" => {
                o.stats = true;
            }
            "--help" | "-h" => {
                usage();
                std::process::exit(0);
            }
            // `--` 之后一律是给程序自己的参数，不再当 pnb 的选项解析。
            "--" => {
                o.prog_args = args[i + 1..].to_vec();
                break;
            }
            s if s.starts_with('-') => {
                eprintln!("未知参数 {s}");
                std::process::exit(2);
            }
            s => o.files.push(s.to_string()),
        }
        i += 1;
    }
    (cmd, o)
}

/// 从缺失的 `.pnbdll` 路径向上找同名 `.pnbproj`，用于依赖解析时自动先建类库。
// ---------------------------------------------------------------- 工程引用与输出目录
fn reference_project_file(lib: &Path) -> Option<PathBuf> {
    let stem = lib.file_stem()?.to_str()?.to_string();
    for dir in lib.ancestors().skip(1).take(5) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("pnbproj") {
                continue;
            }
            if path.file_stem().and_then(|s| s.to_str()) == Some(stem.as_str()) {
                return Some(path);
            }
        }
    }
    None
}

/// 把已引用的 `.pnbdll` 复制到本次构建输出目录，保证“编译成功”与“目录里能拿到依赖”一致。
fn copy_references_to_output(o: &Opt) -> Result<(), String> {
    let Some(out) = o.out.as_deref() else {
        return Ok(());
    };
    let out_dir = Path::new(out)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    for reference in &o.references {
        let src = Path::new(reference);
        let Some(name) = src.file_name() else {
            continue;
        };
        let dst = out_dir.join(name);
        if dst == src {
            continue;
        }
        std::fs::copy(src, &dst)
            .map_err(|e| format!("复制依赖 {} 到 {} 失败：{e}", src.display(), dst.display()))?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 工程构建
fn apply_project(o: &mut Opt, cmd: &str, path: &str) -> Result<(), String> {
    let cfg = project::load(Path::new(path))?;
    std::env::set_current_dir(&cfg.root)
        .map_err(|e| format!("切换到项目目录 {} 失败：{e}", cfg.root.display()))?;

    if o.files.is_empty() {
        // 类库没有 `Main`，入口字段只是“第一个源文件”。
        let entry = cfg.entry_path();
        if !entry.is_file() {
            return Err(format!("项目入口不存在：{}", entry.display()));
        }
        o.files.push(cfg.entry.clone());
        o.files.extend(cfg.modules.iter().cloned());
    }
    for r in cfg.reference_paths() {
        if !r.is_file() {
            if let Some(project_file) = reference_project_file(&r) {
                let exe = std::env::current_exe().map_err(|e| format!("定位编译器失败：{e}"))?;
                let status = std::process::Command::new(exe)
                    .arg("build")
                    .arg("--project")
                    .arg(&project_file)
                    .status()
                    .map_err(|e| format!("构建被引用的类库失败：{e}"))?;
                if !status.success() {
                    return Err(format!("被引用的类库构建失败：{}", project_file.display()));
                }
            }
        }
        if !r.is_file() {
            return Err(format!(
                "项目引用的类库不存在：{}（先构建被引用的类库项目，或在项目属性里修正引用）",
                r.display()
            ));
        }
        o.references.push(r.display().to_string());
    }
    if o.proj_dir.is_none() && cfg.proj_dir().is_dir() {
        o.proj_dir = Some(cfg.proj.clone());
    }
    // `[references] dlls`：登记的 DLL 声明文件。只喂给 W-802 判断“这个库有没有走过向导”，
    // 不塞进 references —— 那里放的是 `.pnbdll` 二进制类库，混在一起会在读元数据时炸。
    for d in &cfg.dlls {
        let p = cfg.root.join(d);
        o.dll_refs.push(p.display().to_string());
    }
    // BCL 默认已编进 pnb 本体；paths.bcl 只在显式填写时作为外置覆盖层。
    if o.bcl.is_none() && !cfg.bcl.trim().is_empty() && cfg.bcl_dir().is_dir() {
        o.bcl = Some(cfg.bcl.clone());
    }
    if o.wbl.is_none() && cfg.wbl_path().is_file() {
        o.wbl = Some(cfg.wbl.clone());
    }
    if o.func.is_none() && !cfg.run_function.trim().is_empty() {
        o.func = Some(cfg.run_function.clone());
    }
    if let Some(backend) = o.backend.clone() {
        if !backend.eq_ignore_ascii_case("vm") && !backend.eq_ignore_ascii_case("native") {
            return Err(format!("未知后端 `{backend}`；可用：vm、native"));
        }
    }
    if o.backend.is_none() {
        o.backend = Some(cfg.backend.clone());
    }
    if cfg.allow_unsafe {
        o.allow_unsafe = true;
    }
    // 项目属性里的优化级别与警告级别跟着工程走；命令行给了就以命令行为准。
    if o.optimize == "speed" && !cfg.optimize.is_empty() {
        o.optimize = cfg.optimize.clone();
    }
    if o.warn_level == "default" && !cfg.warnings.is_empty() {
        o.warn_level = cfg.warnings.clone();
    }
    if let Some(config) = o.config.clone() {
        if !cfg
            .config_names()
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&config))
        {
            return Err(format!(
                "项目没有名为 `{config}` 的配置；可用：{}",
                cfg.config_names().join(", ")
            ));
        }
    }
    if cmd == "build" && o.out.is_none() {
        o.lib_build = cfg.is_lib();
        let config = o
            .config
            .clone()
            .unwrap_or_else(|| cfg.default_config.clone());
        if !cfg
            .config_names()
            .iter()
            .any(|c| c.eq_ignore_ascii_case(&config))
        {
            return Err(format!(
                "项目没有名为 `{config}` 的配置；可用：{}",
                cfg.config_names().join(", ")
            ));
        }
        let stem = Path::new(&cfg.entry)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("program");
        let backend = o.backend.clone().unwrap_or_else(|| cfg.backend.clone());
        let out = if cfg.is_lib() {
            // 类库产物是 `.pnbdll`：元数据 + 中间码，供其他项目 references 引用。
            cfg.output_dir(&config)
                .join(format!("{}.pnbdll", sanitize_output_name(&cfg.name)))
        } else {
            cfg.output_for_backend(&config, stem, &backend)
        };
        if let Some(parent) = out.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("创建输出目录 {} 失败：{e}", parent.display()))?;
        }
        o.out = Some(out.display().to_string());
        if o.exe.is_none()
            && cfg.emit_exe
            && !cfg.is_lib()
            && !backend.eq_ignore_ascii_case("native")
        {
            o.exe = Some(cfg.exe_for_config(&config, stem).display().to_string());
        }
    }
    Ok(())
}

fn sanitize_output_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-' || *c == '.')
        .collect();
    if out.is_empty() {
        out = "lib".into();
    }
    out
}

/// `pnb clean [源文件|项目|目录] [--dry-run]`：删本工具自己产出的 `build` 目录。
///
/// 只认名字为 `build` 的目录——`target` 是 cargo 的、源码目录是人的，都不归这里管。
/// 没有参数时按当前目录算。删除失败只报一行，不中断（一个占用的文件不该让整条命令失败）。
// ---------------------------------------------------------------- clean
fn cmd_clean(o: &Opt) {
    /// 三重护栏：目录名必须是 build、必须有上级、不是盘符根。
    /// 写成自由函数而不是闭包，是为了不长期持有 `targets` 的可变借用。
    fn push_build(targets: &mut Vec<PathBuf>, dir: PathBuf) {
        let is_build = dir
            .file_name()
            .map(|n| n.eq_ignore_ascii_case("build"))
            .unwrap_or(false);
        if is_build && dir.parent().is_some() {
            targets.push(dir);
        }
    }

    let mut targets: Vec<PathBuf> = Vec::new();
    if let Some(p) = &o.project {
        if let Some(dir) = Path::new(p).parent() {
            push_build(&mut targets, dir.join("build"));
        }
    }
    for a in &o.files {
        let p = Path::new(a);
        let dir = if p.is_dir() {
            p.to_path_buf()
        } else {
            p.parent().map(|x| x.to_path_buf()).unwrap_or_default()
        };
        if !dir.as_os_str().is_empty() {
            push_build(&mut targets, dir.join("build"));
        }
    }
    if targets.is_empty() {
        push_build(&mut targets, Path::new(".").join("build"));
    }
    targets.dedup();

    let mut gone = 0usize;
    for t in &targets {
        if !t.exists() {
            if o.dry_run {
                println!("不存在 {}", t.display());
            }
            continue;
        }
        if o.dry_run {
            println!("将删除 {}", t.display());
            continue;
        }
        match std::fs::remove_dir_all(t) {
            Ok(()) => {
                gone += 1;
                println!("已删除 {}", t.display());
            }
            Err(e) => eprintln!("删除失败 {}：{e}", t.display()),
        }
    }
    if o.dry_run {
        println!("clean --dry-run：{} 个候选目录，未改动磁盘", targets.len());
    } else {
        println!(
            "clean：删除 {gone} 个目录，{} 个本来就不存在",
            targets.len() - gone
        );
    }
}

/// `pnb test <目录|文件…>`：把 `*.test.pnb` 逐个编译并运行，按子进程退出码判定通过。
///
/// 每个用例单独起一个进程：模块表、全局状态、静态数据都不互相污染，
/// 一个用例死循环或崩了也不会把整批拖死。代价是每个用例多一次启动开销（约百毫秒）。
// ---------------------------------------------------------------- test
fn cmd_test(o: &Opt) {
    let mut cases: Vec<String> = Vec::new();
    for a in &o.files {
        let p = Path::new(a);
        if p.is_dir() {
            let mut found: Vec<PathBuf> = Vec::new();
            collect_pnb(p, &mut found);
            found.sort();
            for f in found {
                if f.to_string_lossy().to_ascii_lowercase().ends_with(".test.pnb") {
                    cases.push(f.display().to_string());
                }
            }
        } else {
            cases.push(a.clone());
        }
    }
    cases.dedup();
    if cases.is_empty() {
        eprintln!("用法：pnb test <目录|文件…> —— 目录里按 `*.test.pnb` 收集用例");
        std::process::exit(2);
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("pnb"));
    let mut pass = 0usize;
    let mut fail = 0usize;
    for c in &cases {
        match std::process::Command::new(&exe).arg("run").arg(c).output() {
            Ok(r) if r.status.success() => {
                pass += 1;
                println!("通过 {c}");
            }
            Ok(r) => {
                fail += 1;
                println!("失败 {c}（退出码 {:?}）", r.status.code());
                for line in String::from_utf8_lossy(&r.stderr).lines().take(6) {
                    println!("    {line}");
                }
            }
            Err(e) => {
                fail += 1;
                println!("失败 {c}（无法启动：{e}）");
            }
        }
    }
    println!("test：通过 {pass} 失败 {fail}（共 {} 个用例）", cases.len());
    if fail > 0 {
        std::process::exit(1);
    }
}

/// 源码格式化：只做**不改变语义**的那几件事。
///
/// 刻意不做括号重排、不做对齐：Penumbra 是块语言，缩进纯属观感，
/// 但一旦重排缩进就要正确处理字符串、多行字符串、注释里的花括号，
/// 出错代价是改坏用户的代码。收益不抵风险。
/// 这里只做：行尾空白、行首 tab 展开、连续空行压到一行、文件末尾恰好一个换行。
fn fmt_source_text(src: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    let mut in_block_comment = false;
    for raw in src.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        // 行尾空白一律去掉；行内空白（对齐用）保留。
        let line = raw.trim_end();
        let trimmed = line.trim_start();
        // 块注释/* */内部原样保留：里面的对齐常是表格。
        let starts_block = trimmed.starts_with("/*");
        let ends_block = trimmed.contains("*/");
        let blank = trimmed.is_empty();
        if blank {
            blank_run += 1;
            // 文件开头的空行直接丢，中间的最多留一行。
            if blank_run <= 1 && !out.is_empty() {
                out.push(String::new());
            }
            continue;
        }
        blank_run = 0;
        if in_block_comment {
            out.push(line.to_string());
            if ends_block {
                in_block_comment = false;
            }
            continue;
        }
        if starts_block {
            in_block_comment = !ends_block;
            // 块注释首行也不动缩进（可能是表格的一行）。
            out.push(line.to_string());
            continue;
        }
        // 行首缩进只把 tab 换成 4 空格，空格数不动；
        // 全角空格与不换行空格只可能来自输入法误打，在缩进位置一律折成半角（A1）。
        let indent_len = line.len() - trimmed.len();
        let indent_src = &line[..indent_len];
        let mut indent = String::new();
        for ch in indent_src.chars() {
            match ch {
                '\t' => indent.push_str("    "),
                '\u{3000}' | '\u{00a0}' => indent.push(' '),
                _ => indent.push(ch),
            }
        }
        out.push(format!("{indent}{trimmed}"));
    }
    // 去掉尾部多余空行，末尾补且只补一个换行。
    while out.last().map(|s| s.is_empty()).unwrap_or(false) {
        out.pop();
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

/// 从源码里抽文档注释 + 紧随其后的声明，拼成 Markdown。
///
/// 只认 `///` 与 `//` 两种行注释、以及紧跟其后的 `fn` / `async fn` / `class` /
/// `struct` / `interface` / `enum` 声明。不做语法树解析：这是给"写的人顺手看一眼"
/// 用的，不是 API 权威。
fn doc_entries(src: &str) -> Vec<(String, String, Vec<String>)> {
    let mut out = Vec::new();
    let mut comments: Vec<String> = Vec::new();
    let mut namespace = String::new();
    for raw in src.lines() {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("namespace ") {
            namespace = rest.trim_end_matches(';').trim().to_string();
            comments.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("///") {
            comments.push(rest.trim().to_string());
            continue;
        }
        if let Some(rest) = line.strip_prefix("//") {
            // 普通行注释也算：项目里绝大多数说明都是 `//`。
            comments.push(rest.trim().to_string());
            continue;
        }
        if line.is_empty() {
            // 空行会切断"注释属于哪个声明"的关系。
            comments.clear();
            continue;
        }
        let keywords = ["async fn ", "fn ", "class ", "struct ", "interface ", "enum "];
        let is_decl = keywords.iter().any(|k| line.starts_with(k))
            || (line.ends_with('{') && line.contains('(') && !line.starts_with("//"));
        if is_decl {
            let sig = line.trim_end_matches('{').trim().to_string();
            if !comments.is_empty() {
                out.push((namespace.clone(), sig, comments.clone()));
            }
            comments.clear();
            continue;
        }
        // 其它语句：注释不再挂到下一个声明上（否则会错挂）。
        comments.clear();
    }
    out
}

// ---------------------------------------------------------------- fmt
fn cmd_fmt(o: &Opt) {
    let mut files: Vec<PathBuf> = Vec::new();
    for a in &o.files {
        let p = Path::new(a);
        if p.is_dir() {
            let mut found = Vec::new();
            collect_pnb(p, &mut found);
            found.sort();
            files.extend(found);
        } else {
            files.push(p.to_path_buf());
        }
    }
    if files.is_empty() {
        eprintln!("用法：pnb fmt <文件|目录…> [--check]");
        std::process::exit(2);
    }
    let mut changed = 0usize;
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            eprintln!("读不了 {}", f.display());
            continue;
        };
        let fixed = fmt_source_text(&src);
        if fixed == src {
            continue;
        }
        changed += 1;
        if o.fix_check {
            println!("需要格式化：{}", f.display());
        } else {
            if let Err(e) = std::fs::write(f, &fixed) {
                eprintln!("写不了 {}：{e}", f.display());
                continue;
            }
            println!("已格式化 {}", f.display());
        }
    }
    println!(
        "fmt：{} 个文件，{} 个{}",
        files.len(),
        changed,
        if o.fix_check { "待格式化" } else { "已改动" }
    );
    if o.fix_check && changed > 0 {
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------- doc
fn cmd_doc(o: &Opt) {
    let mut files: Vec<PathBuf> = Vec::new();
    for a in &o.files {
        let p = Path::new(a);
        if p.is_dir() {
            let mut found = Vec::new();
            collect_pnb(p, &mut found);
            found.sort();
            files.extend(found);
        } else {
            files.push(p.to_path_buf());
        }
    }
    if files.is_empty() {
        eprintln!("用法：pnb doc <文件|目录…> [-o docs/api.md]");
        std::process::exit(2);
    }
    let mut md = String::new();
    md.push_str("# API（由 `pnb doc` 从源码注释生成）\n\n");
    md.push_str("> 只收 `//` / `///` 注释紧邻的声明；空行会切断归属。改注释后重跑即可。\n\n");
    let mut total = 0usize;
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let entries = doc_entries(&src);
        if entries.is_empty() {
            continue;
        }
        let name = f.file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
        md.push_str(&format!("## {name}\n\n"));
        for (ns, sig, docs) in entries {
            total += 1;
            let head = if ns.is_empty() { sig } else { format!("{ns} :: {sig}") };
            md.push_str(&format!("### `{head}`\n\n"));
            for d in docs {
                md.push_str(&format!("{d}\n\n"));
            }
        }
    }
    let dest = o
        .out
        .clone()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/api.md"));
    if let Some(dir) = dest.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    match std::fs::write(&dest, md) {
        Ok(()) => println!("doc：{total} 条，写入 {}", dest.display()),
        Err(e) => {
            eprintln!("写不了 {}：{e}", dest.display());
            std::process::exit(1);
        }
    }
}

/// `pnb new console|lib|sln <名字> -o <目录>`：与 IDE 新建项目对话框共用同一套模板。
// ---------------------------------------------------------------- new
fn cmd_new(o: &Opt) {
    if o.files.is_empty() {
        eprintln!("用法：pnb new console|lib|gui|sln|slngui <名字> [-o <目录>]");
        std::process::exit(2);
    }
    let template = o.files.first().cloned().unwrap_or_else(|| "console".into());
    // 名字必填：以前缺名字会悄悄建一个 PenumbraApp，用户以为建成了自己的项目。
    let Some(name) = o.files.get(1).cloned() else {
        eprintln!("new 缺项目名。");
        eprintln!("  用法：pnb new {template} <名字> [-o <目录>]");
        eprintln!("  例：  pnb new {template} MyApp");
        std::process::exit(2);
    };
    let file_name = sanitize_output_name(&name);
    let dir = o.out.clone().unwrap_or_else(|| file_name.clone());
    let t = template.to_ascii_lowercase();
    let result = match t.as_str() {
        "console" | "lib" | "gui" => {
            let path = Path::new(&dir).join(format!("{file_name}.pnbproj"));
            project::ProjectConfig::create_kind(&path, &name, &t, None).map(|cfg| {
                format!(
                    "已创建 {} 项目：{}\n  项目文件 {}\n  入口源码 {}",
                    match cfg.kind.as_str() {
                        "lib" => "类库",
                        _ if t == "gui" => "图形界面",
                        _ => "控制台",
                    },
                    cfg.name,
                    path.display(),
                    cfg.entry_path().display()
                )
            })
        }
        "sln" | "solution" => {
            let path = Path::new(&dir).join(format!("{file_name}.pnbsln"));
            project::Solution::create(&path, &name).map(|sln| {
                format!(
                    "已创建解决方案：{}\n  解决方案文件 {}\n  项目 {}",
                    sln.name,
                    path.display(),
                    sln.projects.join(", ")
                )
            })
        }
        "slngui" | "sln-gui" | "sln_gui" => {
            let path = Path::new(&dir).join(format!("{file_name}.pnbsln"));
            project::Solution::create_gui(&path, &name).map(|sln| {
                format!(
                    "已创建图形界面解决方案：{}\n  解决方案文件 {}\n  项目 {}",
                    sln.name,
                    path.display(),
                    sln.projects.join(", ")
                )
            })
        }
        _ => Err(format!(
            "未知模板 `{template}`；可用：console、lib、gui、sln、slngui"
        )),
    };
    match result {
        Ok(msg) => println!("{msg}"),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// `pnb toolchain [--probe]`：定位本机 MSVC，并可用最小 C++ 程序验证 cl/link/CRT。
// ---------------------------------------------------------------- toolchain
fn cmd_toolchain(o: &Opt) {
    match toolchain::discover() {
        Ok(tc) => {
            println!("Visual Studio：{}", tc.vs_install.display());
            println!("MSVC：{}", tc.msvc_version);
            println!("cl：{}", tc.cl.display());
            println!("link：{}", tc.link.display());
            println!("lib：{}", tc.lib.display());
            println!("ml64：{}", tc.ml64.display());
            println!("INCLUDE：{} 项", tc.include_dirs.len());
            println!("LIB：{} 项", tc.lib_dirs.len());
            if o.probe {
                match tc.probe(Path::new("build/toolchain_probe")) {
                    Ok(text) => println!("探针：{text}"),
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                }
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// `pnb viproj check <x.viproj>` / `pnb viproj gen <x.viproj>`：
/// 校验设计文件，并按 `System.UI` 语义化 API 生成（或再生成）界面源码。
// ---------------------------------------------------------------- viproj
fn cmd_viproj(o: &Opt) {
    let args: Vec<&String> = o.files.iter().collect();
    let Some(action) = args.first() else {
        eprintln!("用法：pnb viproj check|gen <x.viproj>");
        std::process::exit(2);
    };
    let Some(path) = args.get(1) else {
        eprintln!("用法：pnb viproj {action} <x.viproj>");
        std::process::exit(2);
    };
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("无法读取 {path}：{e}");
            std::process::exit(2);
        }
    };
    let (form, issues) = form_design::DesignerForm::parse_viproj(&text);
    let blocking: Vec<&form_design::ViprojIssue> = issues.iter().filter(|i| i.blocking).collect();
    match action.as_str() {
        "check" => {
            for issue in &issues {
                println!("{path}: {issue}");
            }
            if blocking.is_empty() {
                println!(
                    "设计文件通过：{} 个控件、{} 个事件绑定、主题 {}",
                    form.controls.len(),
                    form.events.len(),
                    form.theme
                );
            } else {
                eprintln!("设计文件有 {} 个错误", blocking.len());
                std::process::exit(1);
            }
        }
        "gen" => {
            if !blocking.is_empty() {
                for issue in &issues {
                    eprintln!("{path}: {issue}");
                }
                std::process::exit(1);
            }
            let target = Path::new(path);
            let stem = target
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "MainWindow".into());
            let out = o.out.clone().unwrap_or_else(|| {
                target
                    .with_file_name(format!("{stem}.generated.pnb"))
                    .display()
                    .to_string()
            });
            let existing = std::fs::read_to_string(&out).ok();
            let source = form.generate_source_preserving(&stem, existing.as_deref());
            match std::fs::write(&out, source) {
                Ok(()) => println!("已生成 {out}（{} 个控件）", form.controls.len()),
                Err(e) => {
                    eprintln!("写入 {out} 失败：{e}");
                    std::process::exit(1);
                }
            }
        }
        "migrate" => {
            let out = o.out.clone().unwrap_or_else(|| {
                Path::new(path)
                    .with_extension("viproj")
                    .display()
                    .to_string()
            });
            if let Err(e) = std::fs::write(&out, form.to_viproj()) {
                eprintln!("写入 {out} 失败：{e}");
                std::process::exit(1);
            }
            for issue in &issues {
                println!("{path}: {issue}");
            }
            println!(
                "已迁移 {path} → {out}（{} 个控件，主题 {}）",
                form.controls.len(),
                form.theme
            );
        }
        other => {
            eprintln!("未知动作 `{other}`；可用：check、gen、migrate");
            std::process::exit(2);
        }
    }
}

/// `pnb lib info <x.pnbdll>`：打印类库公开类型/函数，等价于 IDE 引用面板的详情。
// ---------------------------------------------------------------- lib
fn cmd_lib(o: &Opt) {
    let args: Vec<&String> = o.files.iter().filter(|s| s.as_str() != "info").collect();
    let Some(path) = args.first() else {
        eprintln!("用法：pnb lib info <x.pnbdll>");
        std::process::exit(2);
    };
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("无法读取 {path}：{e}");
            std::process::exit(2);
        }
    };
    match library::read_lib(&bytes, path) {
        Ok(lib) => print!("{}", library::summary(&lib)),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

/// `pnb explain [码...]`：把诊断码翻成人话。
///
/// 不带码时列全部；带了就逐条展开"含义 + 两条改法"。码写错时给最接近的一个，
/// 因为用户最常犯的错是抄错一位数字。
// ---------------------------------------------------------------- explain
fn cmd_explain(o: &Opt) {
    if o.files.is_empty() {
        println!("共 {} 个诊断码。`pnb explain <码>` 看含义与改法。", diag_catalog::all().len());
        for e in diag_catalog::all() {
            println!("  {:<8} {}", e.code, e.title);
        }
        std::process::exit(0);
    }
    let mut bad = false;
    for raw in &o.files {
        let code = raw.trim().to_ascii_uppercase();
        match diag_catalog::lookup(&code) {
            Some(e) => {
                println!("{}  {}", e.code, e.title);
                println!("  含义：{}", e.detail);
                println!("  改法一：{}", e.fixes[0]);
                println!("  改法二：{}", e.fixes[1]);
                println!();
            }
            None => {
                eprintln!("没有诊断码 `{raw}`。");
                let mut best: Option<(usize, &'static str)> = None;
                for e in diag_catalog::all() {
                    let d = edit_distance(&code, e.code);
                    if best.map(|(bd, _)| d < bd).unwrap_or(true) {
                        best = Some((d, e.code));
                    }
                }
                if let Some((d, near)) = best {
                    if d <= 3 {
                        eprintln!("  是不是想写 `{near}`？试试 `pnb explain {near}`");
                    }
                }
                eprintln!("  全部码：pnb explain");
                bad = true;
            }
        }
    }
    std::process::exit(if bad { 2 } else { 0 });
}

fn usage() {
    println!(
        "pnbc —— Penumbra 参考工具链（字节码后端）\n\
         \n用法:\n  \
         pnb new console|lib|gui|sln|slngui <名字> [-o <目录>]\n  \
         pnb lib info <x.pnbdll>\n  \
         pnb check <file.pnb...> [--proj <dir>] [--allow-unsafe] [--warn-var] [--stats]\n  \
         pnb check --project <x.pnbproj> [--config Debug] [--stats]（--stats 列出句柄提升明细）\n  \
         pnb build <file.pnb...> [--proj <dir>] [-o out.pnbx] [--exe app.exe] [--icon app.ico] [--allow-unsafe]\n  \
         pnb build <file.pnb...> --backend native [-o out.asm]\n  \
         pnb build --project <x.pnbproj> [--config Release] [--backend vm|native]\n  \
         pnb build|run --project <x.pnbproj> [--optimize none|speed|size] [--warn default|all|off]\n  \
         pnb pack  --image build/x.pnbx [-o app.exe] [--icon app.ico]（-o 写 .dll 则产出可 LoadLibrary 的自包含运行库）\n  \
         pnb obfuscate --image build/x.pnbx [-o x.obf.pnbx] [--level light|medium|heavy]（提高逆向成本，语义不变）\n  \
         pnb link  <file.pnb...> [--proj <dir>] [--wbl pnb-layer.toml]\n  \
         pnb run   <file.pnb...> [--proj <dir>] [--fn <name>] [--stats]\n  \
         pnb run   --project <x.pnbproj> [--config Debug] [--allow-unsafe] [--stats]\n  \
         pnb run   --image build/x.pnbx [--fn <name>] [--stats]\n  \
         pnb debug --image build/x.pnbx [--fn <name>] [--break <line|module:line>...]\n  \
         pnb debug <file.pnb...> [--proj <dir>] [--break <line|module:line>...]\n  \
         pnb dis   <file.pnb...> [--proj <dir>] [--fn <name>]\n  \
         pnb dis   --image build/x.pnbx [--fn <name>]\n  \
         pnb types <file.pnb...> [--proj <dir>]\n  \
         pnb types --image build/x.pnbx\n  \
         pnb abi   [-o <目录>]（生成 C/C++ 调用包：头文件、运行库、示例）\n  \
         pnb cabi  <file.pnb...> [--proj <dir>] [-o <目录>]\n  \
         pnb cabi  --project <x.pnbproj> [-o <目录>]\n  \
                   把 VM 程序包成 C ABI 动态库：<名>.dll + <名>.h + pnb_runtime.dll；\n  \
                   导出整数/浮点/bool/WStr/String 签名的顶层函数，C 侧直接按名字调用\n  \
         pnb dll import <x.dll> [--alias 别名] [--proj <工程文件>] [-o <目录>]\n  \
                   读 DLL 导出表，写 deps/<别名>.pnb（地址别名 + 导出清单）并登记进工程\n  \
         pnb toolchain [--probe]（定位 MSVC，--probe 真实编译并运行最小 C++ 程序）\n  \
         pnb test  <目录|文件…>（把 `*.test.pnb` 逐个编译运行，退出码 0 即通过）\n  \
         pnb clean [<文件|项目|目录>] [--dry-run]（删各自的 build 目录，不碰 target 与源码）\n  \
         pnb fmt   <文件|目录…> [--check]（只做不改变语义的整理：行尾空白、tab→4空格、空行压缩；--check 只报不改，有差异退出码 1）\n  \
         pnb doc   <文件|目录…> [-o docs/api.md]（从 // 注释与紧随的声明生成 Markdown）\n  \
         pnb lsp   （stdio 语言服务：语法诊断、同文件定义跳转、悬停、文档符号）\n  \
         pnb pkg   list|install|remove [--proj <项目目录>]（装包到 <项目>\\.pnb\\packs\\<名字>\\）\n  \
         pnb explain [码...]（诊断码是什么意思、怎么改；不带参数列全部）\n"
    );
}

const PACK_MAGIC: &[u8; 8] = b"PNBEXE01";
const PACK_TRAILER: u64 = 16;

/// 已知子命令表：拼错时用来给"是不是想写 X"。
const COMMANDS: &[&str] = &[
    "new", "check", "build", "run", "debug", "dis", "link", "types", "pack", "pkg", "lib",
    "viproj", "abi", "cabi", "toolchain", "fix-let", "fix-types", "gc.audit", "explain", "clean",
    "test", "fmt", "doc", "lsp", "obfuscate", "reflect",
];

/// 编辑距离，只用来做"猜你想要的子命令"。
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            cur[j] = (prev[j] + 1).min(cur[j - 1] + 1).min(prev[j - 1] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// 返回最接近的命令（距离 ≤ 2，或前缀匹配），没有就 None。
fn closest_command(word: &str) -> Option<&'static str> {
    let mut best: Option<(usize, &'static str)> = None;
    for c in COMMANDS {
        if c.starts_with(word) || word.starts_with(*c) {
            return Some(c);
        }
        let d = edit_distance(word, c);
        if d <= 2 && best.map(|(bd, _)| d < bd).unwrap_or(true) {
            best = Some((d, c));
        }
    }
    best.map(|(_, c)| c)
}

/// 取可执行文件尾部附加的 `.pnbx` 区间：`(offset, len)`。
/// 布局是 `[VM 本体][pnbx 字节][8 字节 magic][8 字节 len]`；PE 加载器会忽略
/// 证书表之后的 overlay，所以宿主仍是一个正常 exe。
// ---------------------------------------------------------------- 内嵌资源与打包
fn embedded_range(path: &Path) -> Option<(u64, u64)> {
    let total = std::fs::metadata(path).ok()?.len();
    if total < PACK_TRAILER {
        return None;
    }
    let mut file = File::open(path).ok()?;
    file.seek(SeekFrom::End(-(PACK_TRAILER as i64))).ok()?;
    let mut tail = [0u8; 16];
    file.read_exact(&mut tail).ok()?;
    if &tail[..8] != PACK_MAGIC {
        return None;
    }
    let length = u64::from_le_bytes(tail[8..16].try_into().ok()?);
    if length == 0 || length + PACK_TRAILER > total {
        return None;
    }
    Some((total - PACK_TRAILER - length, length))
}

fn read_embedded_image() -> Option<Vec<u8>> {
    let exe = std::env::current_exe().ok()?;
    // 读取逻辑只有一份：句柄式 C ABI 的 pnb_vm_load_self 走同一函数。
    pnb_runtime::read_packed_image(&exe)
}

fn run_packed_image(bytes: &[u8], func: Option<&str>) {
    let img = format::read_pnbx(bytes).unwrap_or_else(|e| {
        eprintln!("附加中间码解析失败：{e}");
        std::process::exit(2);
    });
    let entry = choose_entry(&img, func);
    // 自包含程序是给最终用户运行的：只输出程序自身写到控制台的内容，
    // 不打印编译器调试用的入口/步数/结果摘要。
    match vm::run_image(&img, entry) {
        Ok(report) => {
            for l in &report.stdout {
                println!("{l}");
            }
            if report.result_text.starts_with("Err") {
                std::process::exit(2);
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(3);
        }
    }
}

/// 把整图附加到当前 `pnb` 可执行文件的尾部，产出单文件程序。
/// 若当前可执行文件自身已经带有旧整图，先截掉旧 overlay 再附加，避免层层套娃。
///
/// `icon` 必须在附加 overlay **之前**写进资源段：`UpdateResource` 是按 PE 结构
/// 重写文件的，尾部那段不归它管的字节会被直接丢掉——先上图标再附加，图标与
/// 字节码才都在；反过来做，程序能启动但找不到自己的整图（退出码 2）。
fn pack_image(image: &[u8], out: &str, icon: Option<&[u8]>) -> Result<usize, String> {
    let parsed = format::read_pnbx(image).map_err(|e| format!("整图解析失败：{e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前 pnb：{e}"))?;
    let mut base = std::fs::read(&exe).map_err(|e| format!("无法读取当前 pnb：{e}"))?;
    if let Some((start, _)) = embedded_range(&exe) {
        base.truncate(start as usize);
    }
    // 先落盘未附加的基座，让资源更新有一个真实文件可改。
    std::fs::write(out, &base).map_err(|e| format!("写入 {out} 失败：{e}"))?;
    if let Some(bytes) = icon {
        let n = icon::apply(Path::new(out), bytes)?;
        println!("图标：写入 {out}（{n} 张）");
        base = std::fs::read(out).map_err(|e| format!("重新读取 {out} 失败：{e}"))?;
    }
    base.extend_from_slice(image);
    base.extend_from_slice(PACK_MAGIC);
    base.extend_from_slice(&(image.len() as u64).to_le_bytes());
    std::fs::write(out, &base).map_err(|e| format!("写入 {out} 失败：{e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&exe) {
            let mode = meta.permissions().mode();
            let _ = std::fs::set_permissions(out, std::fs::Permissions::from_mode(mode));
        }
    }
    println!(
        "打包 {out}：VM {} 字节 + 中间码 {} 字节（{} 函数、{} 类型）",
        base.len() - image.len() - PACK_TRAILER as usize,
        image.len(),
        parsed.funcs.len(),
        parsed.types.len()
    );
    Ok(base.len())
}

/// 挑出要写进程序的图标字节。
///
/// 优先级：显式 `--icon` → 项目目录里的 `<stem>.ico` / `app.ico` → `None`。
/// 最后一档是“保留基座自带图标”：单文件程序是把 `pnb.exe` 整个复制出来的，
/// 而 `pnb.exe` 的资源段里已经有语言图标，没必要时每次再重写一遍 100 KB 资源。
///
/// 显式给了却读不出来是错误（用户点名要换，不能装作换过）；
/// 自动发现的读不出来只是提示（程序照常可用，只是长得普通）。
// ---------------------------------------------------------------- 图标与运行库
fn resolve_icon(
    explicit: Option<&str>,
    project: Option<&str>,
    stem: &str,
) -> Result<Option<Vec<u8>>, String> {
    if let Some(ico) = explicit {
        let bytes = std::fs::read(ico).map_err(|e| format!("读取图标 {ico} 失败：{e}"))?;
        return Ok(Some(bytes));
    }
    let dir = project.map(Path::new);
    let Some(found) = dir.and_then(|d| icon::discover(Some(d), stem)) else {
        return Ok(None);
    };
    match std::fs::read(&found) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) => {
            eprintln!("图标 {} 读不出来（{e}），沿用基座图标", found.display());
            Ok(None)
        }
    }
}

/// `pnb pack -o app.dll`：把运行库复制一份、在尾部附加整图，得到一个/// 用 `pnb_vm_load_self()` 自查自带中间码的普通 DLL。宿主只 LoadLibrary + GetProcAddress，
/// 不需要知道任何镜像路径，也不需要额外的 .pnbx 文件。
fn pack_runtime_dll(image: &[u8], out: &str) -> Result<usize, String> {
    let parsed = format::read_pnbx(image).map_err(|e| format!("整图解析失败：{e}"))?;
    let exe = std::env::current_exe().map_err(|e| format!("无法定位当前 pnb：{e}"))?;
    let runtime = exe
        .parent()
        .map(|dir| dir.join("pnb_runtime.dll"))
        .ok_or_else(|| "pnb.exe 没有父目录".to_string())?;
    if !runtime.is_file() {
        return Err(format!(
            "找不到运行库 {}；先 `cargo build --lib` 或 `cargo build --release --lib`",
            runtime.display()
        ));
    }
    let mut base = std::fs::read(&runtime).map_err(|e| format!("无法读取运行库：{e}"))?;
    // 运行库本身如果已经被追加过一次，先截回原始 DLL，避免叠三层。
    if let Some((start, _)) = embedded_range(&runtime) {
        base.truncate(start as usize);
    }
    base.extend_from_slice(image);
    base.extend_from_slice(PACK_MAGIC);
    base.extend_from_slice(&(image.len() as u64).to_le_bytes());
    std::fs::write(out, &base).map_err(|e| format!("写入 {out} 失败：{e}"))?;
    println!(
        "打包 {out}：运行库 {} 字节 + 中间码 {} 字节（{} 函数、{} 类型）",
        base.len() - image.len() - PACK_TRAILER as usize,
        image.len(),
        parsed.funcs.len(),
        parsed.types.len()
    );
    println!("宿主用法：LoadLibrary(\"{out}\") → pnb_vm_load_self() → pnb_vm_call(...)");
    Ok(base.len())
}

fn load_projs(dir: &str) -> Vec<pnbi::PnbFile> {
    let mut projs = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            eprintln!("无法读取投影目录 {dir}");
            std::process::exit(2);
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().map(|x| x == "pnbi").unwrap_or(false))
        .collect();
    paths.sort();
    for p in paths {
        let src = std::fs::read_to_string(&p).unwrap_or_default();
        projs.push(pnbi::parse_pnbi(&p.display().to_string(), &src));
    }
    projs
}

/// 从 `deps/<别名>.pnb` 的正文里取出 `type X = dll "名字";` 的库名。
///
/// 只认第一处声明：一个声明文件只对应一个库，后面的 `dll` 字样是导出名里
/// 可能出现的巧合，按行首 `type ... = dll "` 这种形状匹配才稳。
fn dll_name_in_decl(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim_start();
        if !t.starts_with("type ") {
            continue;
        }
        let Some(at) = t.find("= dll \"") else { continue };
        let rest = &t[at + "= dll \"".len()..];
        let end = rest.find('"')?;
        let name = rest[..end].trim();
        if !name.is_empty() {
            return Some(name.to_string());
        }
    }
    None
}

/// 按 "声明同目录 → 上一层 → 工程根 → System32 → PATH" 找 DLL。
///
/// 声明文件里存的是库名而不是路径，是为了让整个工程可以整体搬走；
/// 代价就是编译时得再找一次，这里就是这个"再找一次"。
fn locate_dll(name: &str, decl: &Path, project_dir: &Path) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = decl.parent() {
        dirs.push(d.to_path_buf());
        if let Some(up) = d.parent() {
            dirs.push(up.to_path_buf());
        }
    }
    dirs.push(project_dir.to_path_buf());
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    dirs.push(PathBuf::from(format!("{sys}\\System32")));
    if let Ok(path) = std::env::var("PATH") {
        for seg in path.split(';') {
            let seg = seg.trim();
            if !seg.is_empty() {
                dirs.push(PathBuf::from(seg));
            }
        }
    }
    for d in dirs {
        let cand = d.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn main() {
    // Rust 默认主线程栈只有 1 MiB；深层表达式在语义检查/代码生成阶段是递归遍历，
    // 100 项左右的二元表达式就可能栈溢出。编译工作放到 32 MiB 栈的线程里，
    // 让正常的长表达式和较深的括号/类型嵌套有足够余量。
    let child = std::thread::Builder::new()
        .name("pnb-main".into())
        .stack_size(32 * 1024 * 1024)
        .spawn(real_main)
        .expect("无法创建编译线程");
    if child.join().is_err() {
        // 子线程已经打印了 panic 信息；这里统一给一个非零退出码。
        std::process::exit(3);
    }
}

/// `pnb dll import`：把一枚 DLL 的导出表变成可引用的 `.pnb` 声明。
///
/// 换成 IDE 里的“添加 DLL 库”向导，走的就是这条命令：读导出、写 `deps/<别名>.pnb`、
/// 登记进工程 `[references] libs`。生成物只钉地址与名字，类型转换要求仍由人写——
/// 二进制里本来就没有签名信息，替它编一个反而会把错误藏起来。
fn cmd_dll(args: &[String]) -> i32 {
    let Some(verb) = args.first().map(|s| s.as_str()) else {
        eprintln!("用法：pnb dll import <x.dll> [--alias 别名] [--proj <工程文件>] [-o <目录>]");
        return 2;
    };
    if verb != "import" {
        eprintln!("pnb dll 只有 import 一条：pnb dll import <x.dll> [--alias 别名]");
        return 2;
    }
    let mut dll: Option<String> = None;
    let mut alias: Option<String> = None;
    let mut proj: Option<String> = None;
    let mut out_dir: Option<String> = None;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--alias" => {
                i += 1;
                alias = args.get(i).cloned();
                if alias.is_none() {
                    eprintln!("--alias 后面要跟一个别名");
                    return 2;
                }
            }
            "--proj" => {
                i += 1;
                proj = args.get(i).cloned();
                if proj.is_none() {
                    eprintln!("--proj 后面要跟工程文件");
                    return 2;
                }
            }
            "-o" | "--out" => {
                i += 1;
                out_dir = args.get(i).cloned();
                if out_dir.is_none() {
                    eprintln!("-o 后面要跟目录");
                    return 2;
                }
            }
            a if !a.starts_with('-') => dll = Some(a.to_string()),
            other => {
                eprintln!("未知参数 `{other}`");
                return 2;
            }
        }
        i += 1;
    }
    let Some(dll_arg) = dll else {
        eprintln!("缺 DLL：pnb dll import user32.dll");
        return 2;
    };

    // 只写文件名时按系统目录找：`pnb dll import user32.dll` 比写全路径顺手得多。
    let mut path = PathBuf::from(&dll_arg);
    if !path.exists() {
        let cand = PathBuf::from(&dll_arg);
        let with_ext = if cand.extension().is_none() {
            cand.with_extension("dll")
        } else {
            cand.clone()
        };
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let alt = Path::new(&sys).join("System32").join(&with_ext);
        if alt.exists() {
            path = alt;
        } else if with_ext.exists() {
            path = with_ext;
        } else {
            eprintln!("找不到 {dll_arg}（当前目录与 System32 都没有）");
            return 2;
        }
    }

    let exports = match dll_import::read_exports(&path) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 1;
        }
    };
    if exports.is_empty() {
        eprintln!("{}: 导出表是空的", path.display());
        return 1;
    }
    let dll_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| dll_arg.clone());
    let alias = alias.unwrap_or_else(|| dll_import::alias_of(&path));
    let dir = match (&out_dir, &proj) {
        (Some(d), _) => PathBuf::from(d),
        (None, Some(p)) => Path::new(p)
            .parent()
            .unwrap_or(Path::new("."))
            .join("deps"),
        _ => PathBuf::from("deps"),
    };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        eprintln!("建不了目录 {}：{e}", dir.display());
        return 1;
    }
    let decl = dir.join(format!("{alias}.pnb"));
    let text = dll_import::write_decl(&alias, &dll_name, &exports);
    if let Err(e) = std::fs::write(&decl, text) {
        eprintln!("写不了 {}：{e}", decl.display());
        return 1;
    }

    println!(
        "{}：导出 {} 个符号 → {}（别名 {alias}）",
        dll_name,
        exports.len(),
        decl.display()
    );
    let head: Vec<&str> = exports.iter().take(6).map(|e| e.name.as_str()).collect();
    println!("  例如：{}", head.join(", "));

    if let Some(p) = &proj {
        match dll_import::register(Path::new(p), &decl) {
            Ok(true) => println!("  已登记进 {p} 的 [references] libs"),
            Ok(false) => println!("  {p} 里已经登记过，没动"),
            Err(e) => {
                eprintln!("  登记失败：{e}");
                return 1;
            }
        }
    } else {
        println!("  提示：加 --proj <工程文件> 可自动登记进工程，之后不用手写引用路径");
    }
    0
}

fn real_main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // 单文件程序模式：VM 尾部带着 `.pnbx`，无参数启动就直接执行附加中间码。
    // 带 `--fn` 时只允许“程序名 + --fn <函数>”，其余参数仍走正常 CLI。
    if let Some(bytes) = read_embedded_image() {
        if args.len() == 2 && args[0] == "--fn" {
            run_packed_image(&bytes, Some(&args[1]));
            return;
        }
        // 自包含 exe 的其余参数属于被运行的程序，不应交给编译器 CLI 解析。
        run_packed_image(&bytes, None);
        return;
    }

    // `pnb dll import <x.dll> [--alias 别名] [--proj <工程文件>] [-o <目录>]`
    // 参数形状与其余子命令不同（两级动词），所以在通用参数解析之前就分出去。
    if args.first().map(|s| s.as_str()) == Some("dll") {
        std::process::exit(cmd_dll(&args[1..]));
    }

    let (cmd, mut o) = parse_args(args);
    // `--` 之后的参数是给程序自己的：先落到 native 的全局里，
    // `System.Cli.ArgCount/Arg` 立刻就能读到，与直接跑 exe 走同一条路。
    if !o.prog_args.is_empty() {
        native::set_prog_args(o.prog_args.clone());
    }
    // `explain` 不需要源文件，直接出码表。
    if cmd == "explain" {
        cmd_explain(&o);
    }
    // `pnb help` / `pnb ?` 是常识写法。以前会被当成文件名报 PN-F001，
    // 看起来像"文档坏了"，其实是没认这个子命令。
    if cmd == "check" && o.project.is_none() {
        let first = o.files.first().cloned().unwrap_or_default();
        let only = first.to_ascii_lowercase();
        if matches!(only.as_str(), "help" | "h" | "?" | "/?" | "-help") {
            usage();
            std::process::exit(0);
        }
        // 裸词（没有扩展名、没有路径分隔符）且文件不存在：几乎一定是子命令拼错，
        // 而不是真想 check 一个恰好叫这名字的文件。
        let looks_like_word =
            !only.contains('\\') && !only.contains('/') && !only.contains('.');
        if looks_like_word && !Path::new(&first).exists() {
            eprintln!("未知子命令 `{first}`。");
            if let Some(near) = closest_command(&only) {
                eprintln!("  是不是想写 `pnb {near}`？");
            }
            eprintln!("  全部命令：pnb --help");
            std::process::exit(2);
        }
    }
    // `fix-let` / `fix-types` 接受目录参数：递归收集 `.pnb`，方便一次迁完一整棵树。
    if cmd == "fix-let" || cmd == "fix-types" {
        let mut files = Vec::new();
        for a in &o.files {
            let p = Path::new(a);
            if p.is_dir() {
                let mut found: Vec<PathBuf> = Vec::new();
                collect_pnb(p, &mut found);
                found.sort();
                files.extend(found.into_iter().map(|x| x.display().to_string()));
            } else {
                files.push(a.clone());
            }
        }
        files.dedup();
        o.files = files;
    }
    if cmd == "new" {
        cmd_new(&o);
        return;
    }
    // `clean` 在编译之前就返回：构建产物全删了再报"编译失败"毫无意义。
    if cmd == "clean" {
        cmd_clean(&o);
        return;
    }
    // `test` 也是前置分流：它要把每个用例当独立工程编译运行，不能混进本进程的整图。
    if cmd == "test" {
        cmd_test(&o);
        return;
    }
    // `fmt` / `doc` 是纯文本处理，不需要编译，前置返回省掉整轮编译。
    if cmd == "fmt" {
        cmd_fmt(&o);
        return;
    }
    if cmd == "doc" {
        cmd_doc(&o);
        return;
    }
    // `lsp` 占住 stdin/stdout 当语言服务器，必须在任何编译逻辑之前分流。
    if cmd == "lsp" {
        std::process::exit(lsp::serve());
    }
    if cmd == "fix-types" {
        let (changed, skipped) = cmd_fix_types(&o.files, o.fix_check, o.fix_force);
        for s in &skipped {
            println!("  需人工：{s}");
        }
        if o.fix_check {
            if changed == 0 {
                println!("fix-types --check：剩余旧类型名 0 处");
                std::process::exit(0);
            }
            println!("fix-types --check：仍有 {changed} 处旧类型名");
            std::process::exit(1);
        }
        println!("fix-types：改写 {changed} 处，需人工 {} 处", skipped.len());
        std::process::exit(if skipped.is_empty() { 0 } else { 1 });
    }
    if cmd == "pkg" {
        cmd_pkg(&o);
        return;
    }
    if cmd == "lib" {
        cmd_lib(&o);
        return;
    }
    if cmd == "viproj" {
        cmd_viproj(&o);
        return;
    }
    if cmd == "abi" {
        let out = o.out.clone().unwrap_or_else(|| "build/abi".to_string());
        match abi::write_bundle(Path::new(&out)) {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
            }
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }
    if cmd == "toolchain" {
        cmd_toolchain(&o);
        return;
    }
    // `obfuscate` 只吃现成的 `.pnbx`，不编译源码，所以也在编译前分流。
    if cmd == "obfuscate" {
        cmd_obfuscate(&o);
        return;
    }
    if let Some(p) = o.project.clone() {
        if let Err(e) = apply_project(&mut o, &cmd, &p) {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
    if cmd == "build" {
        if let Err(e) = copy_references_to_output(&o) {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
    if cmd == "pack" {
        let image = match o.image.as_deref() {
            Some(p) => p.to_string(),
            None => {
                eprintln!("pack 需要 --image <x.pnbx>");
                std::process::exit(2);
            }
        };
        let out = o.out.clone().unwrap_or_else(|| "build/app.exe".to_string());
        let bytes = std::fs::read(&image).unwrap_or_else(|e| {
            eprintln!("无法读取整图 {image}: {e}");
            std::process::exit(2);
        });
        // `-o app.dll` 产出可直接被原生宿主 LoadLibrary 的自包含运行库；
        // 其余扩展名仍是“自带整图、双击就跑”的 EXE 包装。
        let is_dll = out.to_ascii_lowercase().ends_with(".dll");
        let stem = Path::new(&out)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "app".to_string());
        let result = if is_dll {
            pack_runtime_dll(&bytes, &out)
        } else {
            // `pack` 只拿到整图、没有源码路径，所以自动发现图标时只看 `--proj`
            // 指定的目录；没指定就保留基座图标，别去猜“整图旁边那个 .ico 是谁的”。
            let icon_bytes = match resolve_icon(o.icon.as_deref(), o.proj_dir.as_deref(), &stem) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(2);
                }
            };
            pack_image(&bytes, &out, icon_bytes.as_deref())
        };
        if let Err(e) = result {
            eprintln!("{e}");
            std::process::exit(2);
        }
        return;
    }
    if (cmd == "run" || cmd == "debug" || cmd == "dis" || cmd == "types")
        && o.image.is_some()
        && o.files.is_empty()
    {
        let path = o.image.clone().unwrap();
        let bytes = std::fs::read(&path).unwrap_or_else(|e| {
            eprintln!("无法读取整图 {path}: {e}");
            std::process::exit(2);
        });
        // `.pnbo` 是单模块字节码：`dis --image x.pnbo` 直接按模块反汇编，
        // 便于构建中间产物核对，不必先链接成整图。
        if cmd == "dis" && path.to_ascii_lowercase().ends_with(".pnbo") {
            let m = format::read_pnbo(&bytes).unwrap_or_else(|e| {
                eprintln!("模块产物解析失败：{e}");
                std::process::exit(2);
            });
            println!(
                "; 模块 {}：{} 个函数，宽串常量 {}，UTF-8 常量 {}",
                m.module,
                m.funcs.len(),
                m.wstrs.len(),
                m.strs.len()
            );
            let mut shown = 0;
            for (idx, name, locals, code) in &m.funcs {
                if let Some(want) = &o.func {
                    if !name.eq_ignore_ascii_case(want) {
                        continue;
                    }
                }
                println!("; fn#{idx}");
                println!("{}", bytecode::disassemble(name, *locals, code));
                shown += 1;
            }
            if shown == 0 {
                println!("没有匹配 `{}` 的函数", o.func.clone().unwrap_or_default());
            }
            return;
        }
        let img = format::read_pnbx(&bytes).unwrap_or_else(|e| {
            eprintln!("整图解析失败：{e}");
            std::process::exit(2);
        });
        if cmd == "types" {
            for (i, t) in img.types.iter().enumerate() {
                println!(
                    "t{i:<3} {:<28} size={:<4} fields={} cycle={} linear={} verdict={:02X}",
                    t.name, t.size, t.fields, t.may_cycle, t.linear, t.flags
                );
            }
            return;
        }
        if cmd == "dis" {
            let mut shown = 0;
            for f in &img.funcs {
                if let Some(want) = &o.func {
                    if !f.name.eq_ignore_ascii_case(want) {
                        continue;
                    }
                }
                println!("{}", bytecode::disassemble(&f.name, f.locals, &f.code));
                shown += 1;
            }
            if shown == 0 {
                println!("没有匹配 `{}` 的函数", o.func.clone().unwrap_or_default());
            }
            return;
        }
        let entry = choose_entry(&img, o.func.as_deref());
        if cmd == "debug" {
            run_debug_image(&img, entry, &o.breaks);
        } else {
            run_image(&img, entry);
        }
        return;
    }
    if o.files.is_empty() {
        usage();
        std::process::exit(2);
    }
    // --bcl：把基础类库目录下的 .pnb 全部追加为普通源文件（入口仍是第一个用户文件）。
    if let Some(dir) = &o.bcl {
        let mut paths: Vec<PathBuf> = match std::fs::read_dir(dir) {
            Ok(e) => e
                .filter_map(|x| x.ok().map(|y| y.path()))
                .filter(|p| p.extension().map(|x| x == "pnb").unwrap_or(false))
                .collect(),
            Err(e) => {
                eprintln!("无法读取 BCL 目录 {dir}: {e}");
                std::process::exit(2);
            }
        };
        paths.sort();
        for p in paths {
            let s = p.display().to_string();
            if !o.files.iter().any(|f| f == &s) {
                o.files.push(s);
            }
        }
    }

    // 内置投影：外置 `--proj` 目录优先；缺失的模块由二进制里的副本补齐。
    let mut projs = match &o.proj_dir {
        Some(d) => load_projs(d),
        None => Vec::new(),
    };
    let mut bag = diag::DiagBag::new();
    for p in &projs {
        for d in &p.diags {
            bag.push(d.clone());
        }
    }
    let builtin_projs = builtin::parse_projs(&projs);
    for p in &builtin_projs {
        for d in &p.diags {
            bag.push(d.clone());
        }
    }
    projs.extend(builtin_projs);
    let wbl_src = match &o.wbl {
        Some(p) => std::fs::read_to_string(p).unwrap_or_default(),
        None => std::fs::read_to_string("pnb-layer.toml").unwrap_or_default(),
    };
    let wbl = sema::parse_wbl(&wbl_src);
    let mut programs = Vec::new();
    for f in &o.files {
        match std::fs::read_to_string(f) {
            Ok(src) => match parser::parse_program(f, &src) {
                Ok(pr) => programs.push(pr),
                Err(ds) => bag.extend(diag::DiagBag { items: ds }),
            },
            Err(e) => {
                // 读文件失败不是"编译错误"，再往下走会打印链接期统计，读起来像编译器查过一遍，
                // 其实一行都没读进去。这里直接给可执行的三句话并退出。
                let p = Path::new(f);
                if p.is_dir() {
                    eprintln!("`{f}` 是一个目录，check 只接 .pnb 文件。");
                    eprintln!("  看整个工程：pnb check --project <x.pnbproj>");
                    eprintln!("  看目录下所有源文件：pnb check <目录>\\*.pnb 之类由你的 shell 展开");
                } else if !p.exists() {
                    eprintln!("找不到 `{f}`。");
                    eprintln!("  确认路径拼写，或用 pnb new console <名字> 建一个能跑的项目");
                } else {
                    eprintln!("读不了 `{f}`：{e}");
                    eprintln!("  确认文件没被别的程序占用，且是 UTF-8 文本");
                }
                std::process::exit(2);
            }
        }
    }
    // `type M = lib "../x.pnb"`：把库源码读进来一起编译。
    // 路径相对**声明所在的源文件**，所以同一份别名挪到哪里都指向同一个文件。
    // 允许同级或一层 `..`（parser 已挡掉更深的写法）。
    let mut extra: Vec<(String, String, String)> = Vec::new(); // (alias, 文件, 来源位置)
    for p in &programs {
        for item in &p.items {
            if let ast::Item::TypeAlias(a) = item {
                if a.target != ast::AliasTarget::Lib {
                    continue;
                }
                let base = Path::new(&p.file)
                    .parent()
                    .map(|x| x.to_path_buf())
                    .unwrap_or_else(|| PathBuf::from("."));
                let target = base.join(&a.path);
                if !target.exists() {
                    bag.push(
                        diag::Diag::error(
                            "PN-R106",
                            &p.file,
                            a.line,
                            format!("库文件 `{}` 不存在", target.display()),
                        )
                        .remedy("确认路径是相对声明所在源文件的；也允许一层 `..`"),
                    );
                    continue;
                }
                extra.push((a.name.clone(), target.display().to_string(), format!("{}:{}", p.file, a.line)));
            }
        }
    }
    for (alias, path, from) in extra {
        let src = match std::fs::read_to_string(&path) {
            Ok(s) => s,
            Err(e) => {
                bag.push(diag::Diag::error(
                    "PN-R106",
                    &from,
                    1,
                    format!("读不了库文件 `{path}`：{e}"),
                ));
                continue;
            }
        };
        match parser::parse_program(&path, &src) {
            Ok(mut pr) => {
                pr.from_lib_alias = Some(alias);
                programs.push(pr);
            }
            Err(ds) => bag.extend(diag::DiagBag { items: ds }),
        }
    }
    let user_modules: Vec<String> = programs.iter().map(|p| p.module.clone()).collect();
    // PN-W802：工程模式下，DLL 别名没有对应的 `deps/<别名>.pnb` 登记。
    // 判定只用“名字对得上”这一条：`pnb dll import` 与 IDE 向导生成的文件就叫
    // `<别名>.pnb`，登记进工程或写成源码库别名后它必然出现在源文件/引用里。
    // 只在 `--project` 下报，免得单文件编译被这声提示反复打扰。
    if let Some(pj) = o.project.clone() {
        let mut known: Vec<String> = Vec::new();
        for f in o.files.iter().chain(o.references.iter()).chain(o.dll_refs.iter()) {
            if let Some(stem) = Path::new(f).file_stem() {
                known.push(stem.to_string_lossy().to_ascii_lowercase());
            }
        }
        let mut warned: Vec<String> = Vec::new();
        for p in &programs {
            for item in &p.items {
                if let ast::Item::TypeAlias(a) = item {
                    if a.target != ast::AliasTarget::Dll {
                        continue;
                    }
                    let key = a.name.to_ascii_lowercase();
                    if known.contains(&key) || warned.contains(&key) {
                        continue;
                    }
                    warned.push(key);
                    bag.push(
                        diag::Diag::warning(
                            "PN-W802",
                            &p.file,
                            a.line,
                            format!(
                                "DLL 别名 `{}` 没有对应的 deps/{}.pnb 登记",
                                a.name, a.name
                            ),
                        )
                        .remedy(format!(
                            "跑 `pnb dll import {} -o deps --proj {}`，或在 IDE 大纲里添加这个库",
                            a.path, pj
                        )),
                    );
                }
            }
        }

        // PN-W801 / PN-W803：登记进来的 `deps/*.pnb` 与磁盘上的 DLL 对账。
        //
        // 声明文件里存的是库名（`kernel32.dll`），不是绝对路径，所以按
        // "声明同目录 → 上一层 → 工程根 → System32 → PATH" 的顺序找：
        //   · 一个都找不到        → W801：登记还在，库没了（换机器/清理目录后最常见）
        //   · 找到但不是系统库、且 DLL 比声明新 → W803：导出表可能变过，声明该重生成
        // 系统目录里的 DLL 不做"新旧"判断：Windows 每次更新都会把它们改新，
        // 那样每次编译都刷一排警告，等于把真信号淹掉。
        let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        for f in o.dll_refs.clone() {
            let decl = PathBuf::from(&f);
            let Ok(text) = std::fs::read_to_string(&decl) else {
                continue;
            };
            let Some(dll_name) = dll_name_in_decl(&text) else {
                continue;
            };
            match locate_dll(&dll_name, &decl, Path::new(&pj)) {
                None => {
                    bag.push(
                        diag::Diag::warning(
                            "PN-W801",
                            &f,
                            1,
                            format!("登记的声明指向 `{dll_name}`，但磁盘上找不到这个 DLL"),
                        )
                        .remedy("确认库还在（声明同目录 / 工程根 / System32 / PATH），或重跑 `pnb dll import`"),
                    );
                }
                Some(found) => {
                    let is_system = found
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .starts_with(&system_root.to_ascii_lowercase());
                    if is_system {
                        continue;
                    }
                    let decl_t = std::fs::metadata(&decl).and_then(|m| m.modified()).ok();
                    let dll_t = std::fs::metadata(&found).and_then(|m| m.modified()).ok();
                    if let (Some(d), Some(l)) = (decl_t, dll_t) {
                        if l > d {
                            bag.push(
                                diag::Diag::warning(
                                    "PN-W803",
                                    &f,
                                    1,
                                    format!("`{}` 比声明文件新：导出表可能已经变了", found.display()),
                                )
                                .remedy("重跑 `pnb dll import` 覆盖 deps 里的声明，至少对一遍导出名有没有增删"),
                            );
                        }
                    }
                }
            }
        }
    }
    // 内置 BCL 总是可用；用户源文件或显式 `--bcl` 覆盖层里的同名模块优先。
    // 警告级别：`off` 时连 var 提示都不产生；`all` 时额外把 IDE 侧的提示也打开。
    if o.warn_var || o.warn_level == "all" {
        for p in &programs {
            for line in &p.var_lines {
                bag.push(
                    diag::Diag::warning(
                        "ST-W010",
                        &p.file,
                        *line,
                        "var 推导：这里没有写出类型，读代码的人要靠右值猜",
                    )
                    .remedy("写显式类型（int32、WStr、List<int32> 等）；var 只在类型注释里使用"),
                );
            }
        }
    }
    let (builtin_bcl, bcl_diags) = builtin::parse_bcl(&programs);
    programs.extend(builtin_bcl);
    bag.extend(diag::DiagBag { items: bcl_diags });
    // 项目引用的类库：先读元数据与中间码，构建时接入整图。
    let mut libs = Vec::new();
    for r in &o.references {
        let bytes = match std::fs::read(r) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("无法读取类库 {r}：{e}");
                std::process::exit(2);
            }
        };
        match library::read_lib(&bytes, r) {
            Ok(lib) => libs.push(lib),
            Err(e) => {
                eprintln!("类库 {r} 无效：{e}");
                std::process::exit(2);
            }
        }
    }
    let mut world = sema::analyze(&mut programs, &projs, &wbl, o.allow_unsafe, libs);
    // `fix-let` 只借用推导结果改源码文本，不进入链接与代码生成，也不因前端诊断中止。
    if cmd == "fix-let" {
        let (fixed, manual) = cmd_fix_let(&world, o.fix_check);
        for m in &manual {
            println!("  需人工：{m}");
        }
        if o.fix_check {
            if fixed == 0 {
                println!("fix-let --check：无类型 `let` 0 处");
                std::process::exit(0);
            }
            println!("fix-let --check：仍有 {fixed} 处无类型 `let`");
            std::process::exit(1);
        }
        println!("fix-let：补类型 {fixed} 处，需人工 {} 处", manual.len());
        std::process::exit(if manual.is_empty() { 0 } else { 1 });
    }
    let stats = link::link_diags(&mut world, &programs, &[]);
    bag.extend(diag::DiagBag {
        items: world.diags.items.clone(),
    });
    // 警告级别 off：只留下错误，警告不进输出也不计入计数。
    if o.warn_level == "off" {
        bag.items.retain(|d| d.severity_is_error());
    }
    if !bag.items.is_empty() {
        println!("{}", bag.render());
    }
    if bag.has_errors() {
        println!(
            "编译中止：{} 个错误，{} 个警告（链接期检查了 {} 个模块、{} 条强持有边）",
            bag.error_count(),
            bag.warning_count(),
            stats.modules,
            stats.edges
        );
        std::process::exit(1);
    }

    let backend = o.backend.clone().unwrap_or_else(|| "vm".into());
    if !backend.eq_ignore_ascii_case("vm") && !backend.eq_ignore_ascii_case("native") {
        eprintln!("未知后端 `{backend}`；可用：vm、native");
        std::process::exit(2);
    }
    if cmd == "build" && backend.eq_ignore_ascii_case("native") {
        let Some(entry_program) = programs.first() else {
            eprintln!("原生后端没有入口模块");
            std::process::exit(1);
        };
        let out = o
            .out
            .clone()
            .unwrap_or_else(|| "build/program.asm".to_string());
        let asm_path = if Path::new(&out).extension().and_then(|s| s.to_str()) == Some("asm") {
            PathBuf::from(&out)
        } else {
            PathBuf::from(&out).with_extension("asm")
        };
        let header_path = asm_path.with_extension("h");
        let manifest_path = asm_path.with_extension("abi.json");
        if let Some(parent) = asm_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match native_asm::generate(&world, entry_program) {
            Ok(native) => {
                for note in &native.notes {
                    println!("原生提示：{note}");
                }
                if programs.len() > 1 {
                    println!(
                        "原生提示：只编译入口模块 `{}`，其余模块未进入 .asm",
                        entry_program.module
                    );
                }
                if std::fs::write(&asm_path, native.asm.as_bytes()).is_err()
                    || std::fs::write(&header_path, native.header.as_bytes()).is_err()
                    || std::fs::write(&manifest_path, native.manifest.as_bytes()).is_err()
                {
                    eprintln!("写入原生后端产物失败");
                    std::process::exit(1);
                }
                println!("写入 {}", asm_path.display());
                println!("写入 {}", header_path.display());
                println!("写入 {}", manifest_path.display());
                if let Some(rt) = &native.runtime_c {
                    let rt_path = asm_path.with_extension("rt.c");
                    if std::fs::write(&rt_path, rt.as_bytes()).is_ok() {
                        println!(
                            "写入 {}（字符串/集合运行时，需与 .obj 一起编译）",
                            rt_path.display()
                        );
                    }
                }
                if let Some(com) = &native.com_c {
                    let com_path = asm_path.with_extension("com.c");
                    if std::fs::write(&com_path, com.as_bytes()).is_ok() {
                        println!(
                            "写入 {}（COM 投影运行时，需与 .obj 一起编译）",
                            com_path.display()
                        );
                    }
                }
                println!(
                    "原生后端：导出 {} 个 C ABI 符号，跳过 {} 个非标量函数；调用约定 Microsoft x64（{}）",
                    native.exported, native.skipped, native_asm::ABI_NAME
                );
                if let Some(exe) = &o.exe {
                    println!(
                        "原生提示：未生成 `{exe}`；请用 C++ 宿主链接 .obj（入口与运行库由宿主提供）"
                    );
                }
                // 自动汇编：找得到 MSVC 就交给 ml64 生成 .obj；找不到或失败只提示，不否定已写出的 .asm/.h。
                match toolchain::discover().and_then(|tc| tc.assemble_asm(&asm_path)) {
                    Ok(obj) => println!("汇编 {}", obj.display()),
                    Err(e) => println!(
                        "原生提示：未自动汇编（{e}）；可手工执行 ml64 /c /nologo /Fo x.obj x.asm"
                    ),
                }
            }
            Err(e) => {
                eprintln!("原生后端失败：{e}");
                std::process::exit(1);
            }
        }
        return;
    }

    // 用户模块（不含投影模块）的代码生成
    let mod_idxs: Vec<usize> = programs
        .iter()
        .filter_map(|p| world.module_by_name.get(&p.module).copied())
        .collect();
    let mut codes = Vec::new();
    for (p, mi) in programs.iter().zip(mod_idxs.iter()) {
        codes.push(codegen::gen_module(&world, *mi, p));
    }
    fail_on_internal_faults(&codes);
    if std::env::var("PNB_DEBUG_CODES").is_ok() {
        for c in &codes {
            println!("code {} -> {} funcs", c.module, c.funcs.len());
            for f in &c.funcs {
                println!("  #{} {}", f.index, f.name);
            }
        }
    }
    let entry = entry_of(&world, &programs);
    let img = format::assemble(&world, codes, entry);
    if std::env::var("PNB_DEBUG_CODES").is_ok() {
        for (i, f) in img.funcs.iter().enumerate().take(8) {
            println!("img #{i} {} ({} instr)", f.name, f.code.len());
        }
    }

    match cmd.as_str() {
        // 元数据清单：给 IDE、文档生成和外部脚本看"这个程序承诺了什么形状"。
        // 与运行期反射读的是同一份语义，但这里读的是编译期符号表。
        "reflect" => {
            if o.json {
                print!("{}", reflect::dump_json(&world));
            } else {
                print!("{}", reflect::dump(&world));
            }
        }
        "check" => {
            if std::env::var("PNB_DEBUG_MODULES").is_ok() {
                for (i, m) in world.modules.iter().enumerate() {
                    println!("mod #{i} {}", m.name);
                }
                for (i, f) in world.fns.iter().enumerate().take(8) {
                    println!("fn #{i} {}::{}", f.module, f.short);
                }
            }
            println!(
                "检查通过：0 个错误，{} 个警告；模块 {} 个，类型 {} 个，函数 {} 个，投影函数 {} 个",
                bag.warning_count(),
                stats.modules,
                world.types.len(),
                world.fns.len(),
                world.proj_fns.len()
            );
            // 句柄提升是静态分析的结论，默认不刷屏；带 `--stats` 时逐条列出，
            // 让“哪些 `handle<T>` 局部被当成拥有型”有据可查。
            if o.stats {
                for p in &world.handle_promotions {
                    println!(
                        "句柄提升 {}:{} {}::{}（{}）",
                        p.file, p.line, p.fn_name, p.var, p.reason
                    );
                }
                println!("句柄提升共 {} 处", world.handle_promotions.len());
            }
        }
        // VM 程序的 C ABI：导出函数直接可按名字调用，执行仍在 VM 里。
        "cabi" => {
            let stem = o
                .project
                .as_deref()
                .and_then(|p| Path::new(p).file_stem().map(|s| s.to_string_lossy().to_string()))
                .or_else(|| {
                    o.files.first().and_then(|p| {
                        Path::new(p).file_stem().map(|s| s.to_string_lossy().to_string())
                    })
                })
                .unwrap_or_else(|| "penumbra".to_string());
            let out_dir = PathBuf::from(o.out.clone().unwrap_or_else(|| format!("build/{stem}")));
            let user_modules: Vec<String> = programs.iter().map(|p| p.module.clone()).collect();
            let image_bytes = format::write_pnbx(&img);
            match cabi::build(&world, &img, &image_bytes, &out_dir, &stem, &user_modules) {
                Ok((dll, header, count)) => {
                    println!(
                        "C ABI 写出 {}：{} 个导出函数；声明见 {}",
                        dll.display(),
                        count,
                        header.display()
                    );
                }
                Err(e) => {
                    eprintln!("C ABI 失败：{e}");
                    std::process::exit(1);
                }
            }
        }
        "link" => {
            println!(
                "链接完成：模块 {} 个，强持有边 {} 条，cycle(accepted) {} 处；入口 fn#{} ({})",
                stats.modules,
                stats.edges,
                stats.cycles,
                img.entry,
                img.funcs
                    .get(img.entry as usize)
                    .map(|f| f.name.clone())
                    .unwrap_or_default()
            );
        }
        "build" => {
            let out = o
                .out
                .clone()
                .unwrap_or_else(|| "build/program.pnbx".to_string());
            if o.lib_build {
                let name = Path::new(&out)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("lib")
                    .to_string();
                let bytes = library::write_lib(&name, &world, &img, &user_modules);
                if std::fs::write(&out, &bytes).is_err() {
                    eprintln!("写入 {out} 失败");
                    std::process::exit(1);
                }
                println!(
                    "写入 {out}（类库 {}：{} 函数、{} 类型、{} 字节）",
                    name,
                    img.funcs.len(),
                    img.types.len(),
                    bytes.len()
                );
                return;
            }
            let out_dir = Path::new(&out)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("build"));
            let _ = std::fs::create_dir_all(&out_dir);
            // 每模块 .pnbo：从整图里切出该模块的函数
            for m in &world.modules {
                if !programs.iter().any(|p| p.module == m.name) {
                    continue;
                }
                let mut mc = codegen::ModuleCode {
                    module: m.name.clone(),
                    funcs: Vec::new(),
                    wstrs: img.wstrs.clone(),
                    strs: img.strs.clone(),
                    faults: Vec::new(),
                };
                for f in &img.funcs {
                    if f.module == m.name {
                        mc.funcs.push(codegen::FuncCode {
                            index: f.index,
                            name: f.name.clone(),
                            module: f.module.clone(),
                            locals: f.locals,
                            ret: f.ret.clone(),
                            code: f.code.clone(),
                        });
                    }
                }
                let bytes = format::write_pnbo(&mc);
                let path = out_dir.join(format!("{}.pnbo", m.name.replace('.', "_")));
                if std::fs::write(&path, bytes).is_err() {
                    eprintln!("写入 {} 失败", path.display());
                } else {
                    println!("写入 {}", path.display());
                }
            }
            let bytes = format::write_pnbx(&img);
            if std::fs::write(&out, &bytes).is_err() {
                eprintln!("写入 {out} 失败");
                std::process::exit(1);
            }
            println!(
                "写入 {out}（{} 函数、{} 类型、{} 投影，{} 字节）",
                img.funcs.len(),
                img.types.len(),
                img.projs.len(),
                bytes.len()
            );
            if let Some(exe) = o.exe.clone() {
                let stem = o
                    .files
                    .first()
                    .and_then(|f| Path::new(f).file_stem())
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_else(|| "app".to_string());
                let icon_bytes = match resolve_icon(o.icon.as_deref(), o.proj_dir.as_deref(), &stem)
                {
                    Ok(b) => b,
                    Err(e) => {
                        eprintln!("{e}");
                        std::process::exit(1);
                    }
                };
                if let Err(e) = pack_image(&bytes, &exe, icon_bytes.as_deref()) {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        // A3：VERDICT 站点审计。把“谁被标成成环、整图里到底有没有 escrow 分配点、
        // 站点号都落在哪”摊开成一张表，避免规范说成环、实现没登记这种静默偏差。
        "gc.audit" => {
            let mut site_of_type: Vec<Vec<u32>> = vec![Vec::new(); img.types.len()];
            let mut plain_of_type: Vec<usize> = vec![0; img.types.len()];
            let mut bad_site = 0usize;
            let mut total_sites = 0usize;
            for f in &img.funcs {
                for ins in &f.code {
                    match ins {
                        bytecode::Instr::NewStruct { ty, .. }
                        | bytecode::Instr::NewEnum { ty, .. } => {
                            if let Some(c) = plain_of_type.get_mut(*ty as usize) {
                                *c += 1;
                            }
                            continue;
                        }
                        _ => {}
                    }
                    let (ty, site) = match ins {
                        bytecode::Instr::NewEscrow { ty, site, .. } => (*ty, *site),
                        bytecode::Instr::NewEscrowEnum { ty, site, .. } => (*ty, *site),
                        _ => continue,
                    };
                    total_sites += 1;
                    match site_of_type.get_mut(ty as usize) {
                        Some(v) => v.push(site),
                        None => {
                            bad_site += 1;
                            eprintln!("MM-E001 {}：escrow 分配点指向不存在的类型 t{ty}", f.name);
                        }
                    }
                }
            }
            println!(
                "{:<32} {:<22} {:<7} {:>6}  站点",
                "类型", "资质", "结构", "escrow"
            );
            let mut cycles = 0usize;
            let mut opaques = 0usize;
            let mut warn = 0usize;
            for (i, t) in img.types.iter().enumerate() {
                let mut names: Vec<&str> = Vec::new();
                if t.flags & bytecode::VF_LINEAR != 0 {
                    names.push("LINEAR");
                }
                if t.flags & bytecode::VF_ACYC != 0 {
                    names.push("ACYC");
                }
                if t.flags & bytecode::VF_CYCLE != 0 {
                    names.push("CYCLE");
                }
                if t.flags & bytecode::VF_EXTERNAL != 0 {
                    names.push("EXTERNAL");
                }
                if t.flags & bytecode::VF_OPAQUE != 0 {
                    names.push("OPAQUE");
                }
                if t.flags & bytecode::VF_CYCLE != 0 {
                    cycles += 1;
                }
                if t.flags & bytecode::VF_OPAQUE != 0 {
                    opaques += 1;
                }
                let mut sites = site_of_type[i].clone();
                sites.sort_unstable();
                sites.dedup();
                if t.flags & bytecode::VF_CYCLE != 0 && sites.is_empty() && plain_of_type[i] > 0 {
                    warn += 1;
                    eprintln!(
                        "MM-W001 类型 {}：资质含 CYCLE 且有 {} 个普通分配点，却没有 escrow 站点（规范 5.5 与实现不一致）",
                        t.name, plain_of_type[i]
                    );
                }
                let shown = if sites.is_empty() {
                    "-".to_string()
                } else {
                    sites
                        .iter()
                        .take(8)
                        .map(|s| format!("s{s}"))
                        .collect::<Vec<_>>()
                        .join(",")
                };
                println!(
                    "{:<32} {:<22} {:<7} {:>6}  {}",
                    t.name,
                    names.join("|"),
                    if t.is_enum { "enum" } else { "struct" },
                    sites.len(),
                    shown
                );
            }
            println!(
                "汇总：类型 {} 个（CYCLE {}、OPAQUE {}），escrow 分配点 {} 处，MM-W001 {} 条，MM-E001 {} 条",
                img.types.len(),
                cycles,
                opaques,
                total_sites,
                warn,
                bad_site
            );
            if bad_site > 0 {
                std::process::exit(1);
            }
        }
        "types" => {
            for (i, t) in img.types.iter().enumerate() {
                println!(
                    "t{i:<3} {:<28} size={:<4} fields={} cycle={} linear={} verdict={:02X}",
                    t.name, t.size, t.fields, t.may_cycle, t.linear, t.flags
                );
            }
        }
        "dis" => {
            let mut shown = 0;
            for f in &img.funcs {
                if let Some(want) = &o.func {
                    if !f.name.eq_ignore_ascii_case(want) {
                        continue;
                    }
                }
                println!("{}", bytecode::disassemble(&f.name, f.locals, &f.code));
                shown += 1;
            }
            if shown == 0 {
                println!("没有匹配 `{}` 的函数", o.func.clone().unwrap_or_default());
            }
        }
        "run" => {
            let e = choose_entry(&img, o.func.as_deref());
            run_image_with(&img, e, o.stats);
        }
        "debug" => {
            let e = choose_entry(&img, o.func.as_deref());
            run_debug_image(&img, e, &o.breaks);
        }
        _ => {}
    }
}

/// 代码生成期撞到的"编译器自身不变量被破坏"：集中成 `PN-E900` 报出来。
/// 这类故障以前直接 `panic!`，用户只看到"编译器崩了"，也拿不到出错位置。
const INTERNAL_FAULT_CODE: &str = "PN-E900";

fn internal_fault_message(codes: &[codegen::ModuleCode]) -> Option<String> {
    for c in codes {
        if let Some(f) = c.faults.first() {
            return Some(format!(
                "error[{INTERNAL_FAULT_CODE}] 编译器内部不一致：模块 `{}` → {f}",
                c.module
            ));
        }
    }
    None
}

/// 命令行路径上的同一件事：报诊断并退出，不把半成品字节码交给 VM。
fn fail_on_internal_faults(codes: &[codegen::ModuleCode]) {
    if let Some(m) = internal_fault_message(codes) {
        eprintln!("{m}");
        eprintln!("这是编译器的 bug，不是你的代码错。请附最小复现代码提 issue。");
        std::process::exit(1);
    }
}

fn entry_of(w: &sema::World, programs: &[ast::Program]) -> u32 {
    let first = programs
        .first()
        .map(|p| p.module.clone())
        .unwrap_or_default();
    if let Some(i) = w
        .fns
        .iter()
        .position(|f| f.module == first && f.short.eq_ignore_ascii_case("main"))
    {
        return i as u32;
    }
    if let Some(i) = w
        .fns
        .iter()
        .position(|f| f.short.eq_ignore_ascii_case("main"))
    {
        return i as u32;
    }
    0
}

fn choose_entry(img: &vm::Image, want: Option<&str>) -> u32 {
    if let Some(name) = want {
        if let Some(i) = img.funcs.iter().position(|f| f.name == name) {
            return i as u32;
        }
        if let Some(i) = img
            .funcs
            .iter()
            .position(|f| f.name.eq_ignore_ascii_case(name))
        {
            return i as u32;
        }
        // 指名要跑的函数不存在时不能悄悄退回入口：脚本里会以为跑的就是目标函数。
        // 给出候选（前缀匹配）后以用法错误退出，让调用方立刻发现。
        eprintln!("整图里没有函数 `{name}`。");
        let lower = name.to_ascii_lowercase();
        let mut near: Vec<&str> = img
            .funcs
            .iter()
            .map(|f| f.name.as_str())
            .filter(|n| n.to_ascii_lowercase().contains(&lower) || lower.contains(&n.to_ascii_lowercase()))
            .take(5)
            .collect();
        if near.is_empty() {
            near = img
                .funcs
                .iter()
                .map(|f| f.name.as_str())
                .filter(|n| !n.contains('.'))
                .take(5)
                .collect();
        }
        if near.is_empty() {
            eprintln!("  这个图里没有可选函数，用 `pnb dis --image <x.pnbx>` 看函数表。");
        } else {
            eprintln!("  相近的函数：{}", near.join("、"));
        }
        eprintln!("  去掉 --fn 就跑默认入口 fn#{}。", img.entry);
        std::process::exit(2);
    }
    img.entry
}

/// `pnb fix-let`：按 sema 的推导结果，把无类型 `let x = e;` 就地补成 `let x: T = e;`。
/// 只改源码文本，不改语义；找不到落脚位置（已带类型、一行多条、非 let 语句）的进人工清单。
fn cmd_fix_let(world: &sema::World, check_only: bool) -> (usize, Vec<String>) {
    use std::collections::BTreeMap;
    let mut by_file: BTreeMap<&str, BTreeMap<u32, (String, String)>> = BTreeMap::new();
    for (file, line, name, ty) in &world.let_infer {
        by_file
            .entry(file.as_str())
            .or_default()
            .insert(*line, (name.clone(), ty.clone()));
    }
    let mut fixed = 0usize;
    let mut manual = Vec::new();
    for (file, lines) in by_file {
        // 内置 BCL 的“文件”是 `<builtin>`，没有可改的源码。
        if file.starts_with('<') || !Path::new(file).is_file() {
            continue;
        }
        let src = match std::fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                manual.push(format!("{file}: 读不回来（{e}）"));
                continue;
            }
        };
        let mut out = String::with_capacity(src.len() + 64);
        let mut changed = 0usize;
        for (idx, piece) in src.split_inclusive('\n').enumerate() {
            let lineno = (idx + 1) as u32;
            match lines.get(&lineno) {
                // `for i in a..b` 的计数器是解析器脱糖出来的隐式 let，源码里没有 `let` 拼写。
                Some(_) if !piece.contains("let") => {}
                Some((name, ty)) => match insert_let_type(piece, name, ty) {
                    Some(new_piece) => {
                        out.push_str(&new_piece);
                        changed += 1;
                        continue;
                    }
                    None => manual.push(format!(
                        "{file}:{lineno}: `let {name}` 找不到落脚位置（已带类型或一行多条）"
                    )),
                },
                None => {}
            }
            out.push_str(piece);
        }
        if changed > 0 {
            fixed += changed;
            if !check_only {
                if let Err(e) = std::fs::write(file, &out) {
                    manual.push(format!("{file}: 写回失败（{e}）"));
                }
            }
        }
    }
    (fixed, manual)
}

/// 在 `let <name>` 的名字后插入 `: <ty>`；已是带类型写法或该行不是本条 `let` 时返回 None。
fn insert_let_type(line: &str, name: &str, ty: &str) -> Option<String> {
    let start = line.find("let")?;
    // 排除 `palette` 这类标识符内部的子串。
    if start > 0 {
        let prev = line[..start].chars().next_back()?;
        if prev.is_alphanumeric() || prev == '_' {
            return None;
        }
    }
    let after = &line[start + 3..];
    if !after.starts_with(|c: char| c.is_whitespace()) {
        return None;
    }
    let ws = after.len() - after.trim_start().len();
    let pos = start + 3 + ws;
    let rest = &line[pos..];
    if !rest.starts_with(name) {
        return None;
    }
    let tail = &rest[name.len()..];
    if tail.starts_with(|c: char| c.is_alphanumeric() || c == '_') {
        return None;
    }
    if tail.trim_start().starts_with(':') {
        return None;
    }
    let mut s = String::with_capacity(line.len() + ty.len() + 2);
    s.push_str(&line[..pos + name.len()]);
    s.push_str(": ");
    s.push_str(ty);
    s.push_str(&line[pos + name.len()..]);
    Some(s)
}

/// 递归收集目录下的 `.pnb` 源文件（`fix-let` 用）。
fn collect_pnb(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_pnb(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("pnb") {
            out.push(p);
        }
    }
}

/// 公测版类型名映射（规范 17.11）：六十四位不写后缀，其余写位数。
/// 左列都是要清掉的旧拼写；右列是唯一合法写法。迁移工具按这张表逐 token 改写。
///
/// 与 `ty::RENAMED_TYPES`（诊断建议表）是同一套名字，只有三行是迁移专用的：
/// `int` / `uint` / `float` 在旧规范里指三十二位，新规范里是六十四位，
/// 所以迁移时必须把旧义的它们写成 `int32` / `uint32` / `float32`。
/// 诊断建议不能包含这三行，否则新写的 `int` 会被建议成 `int32`。
const TYPE_RENAMES: &[(&str, &str)] = &[
    ("int", "int32"),
    ("uint", "uint32"),
    ("int64", "int"),
    ("uint64", "uint"),
    ("float64", "float"),
    ("long", "int"),
    ("ulong", "uint"),
    ("short", "int16"),
    ("ushort", "uint16"),
    ("byte", "uint8"),
    ("sbyte", "int8"),
    ("float", "float32"),
    ("double", "float"),
    ("nint", "intptr"),
    ("nuint", "uintptr"),
    ("i8", "int8"),
    ("i16", "int16"),
    ("i32", "int32"),
    ("i64", "int"),
    ("u8", "uint8"),
    ("u16", "uint16"),
    ("u32", "uint32"),
    ("u64", "uint"),
    ("f32", "float32"),
    ("f64", "float"),
];

/// `pnb fix-types`：按 `TYPE_RENAMES` 就地改写类型名。只认完整 token，
/// 注释与字符串原样保留；返回 (改写处数, 需人工清单)。
/// `--check` 只统计"改名后仍在的旧拼写"：`int` / `uint` / `float` 已是正式名，不算残留。
fn cmd_fix_types(files: &[String], check_only: bool, force: bool) -> (usize, Vec<String>) {
    let mut changed = 0usize;
    let mut skipped = Vec::new();
    for f in files {
        // 负例是"故意写旧名"的夹具，迁移工具一律不碰。
        if Path::new(f)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.starts_with("legacy_"))
        {
            continue;
        }
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        // 防二次改写：表里有 int→int32 / int64→int 这种"新旧同名"的方向，
        // 同一个文件跑第二遍会把第一遍产出的 int 再压回 int32。
        // 判据：全文已没有任何宽度缩写时，只可能是迁移后的文件，拒绝自动改写。
        if !check_only && !force && !has_width_abbrev(&src) {
            let (_, n) = rewrite_type_tokens(&src, check_only);
            if n > 0 {
                skipped.push(format!(
                    "{f}: 已迁移过（剩余可改 {n} 处属幂等风险），改用 --force 才重跑"
                ));
            }
            continue;
        }
        let (out, n) = rewrite_type_tokens(&src, check_only);
        if n == 0 {
            continue;
        }
        changed += n;
        if !check_only {
            if let Err(e) = std::fs::write(f, &out) {
                skipped.push(format!("{f}: 写回失败（{e}）"));
            }
        }
    }
    (changed, skipped)
}

/// 源码里是否还有宽度缩写（`i8` 至 `f64`）。这类 token 只可能来自未迁移的旧写法。
fn has_width_abbrev(src: &str) -> bool {
    const ABBREV: &[&str] = &[
        "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "f32", "f64",
    ];
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut prev_ident = false;
    while i < bytes.len() {
        let c = bytes[i] as char;
        if c.is_ascii_alphanumeric() || c == '_' {
            let start = i;
            while i < bytes.len() {
                let d = bytes[i] as char;
                if d.is_ascii_alphanumeric() || d == '_' {
                    i += 1;
                } else {
                    break;
                }
            }
            if !prev_ident {
                let w = &src[start..i];
                if ABBREV.contains(&w) {
                    return true;
                }
            }
            prev_ident = true;
            continue;
        }
        prev_ident = false;
        i += 1;
    }
    false
}

/// 迁移完成后仍属旧拼写的类型名。`int` / `uint` / `float` 是 17.11 的正式名，不在此列。
fn is_legacy_type_name(w: &str) -> bool {
    matches!(
        w,
        "int64"
            | "uint64"
            | "float64"
            | "long"
            | "ulong"
            | "short"
            | "ushort"
            | "byte"
            | "sbyte"
            | "double"
            | "nint"
            | "nuint"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "f32"
            | "f64"
    )
}

/// 逐字符扫描：跳过 `//`、`/* */`、双引号串与反引号模板串，其余按标识符整词替换。
/// `legacy_only` 为真时只统计/替换 `is_legacy_type_name` 命中的 token。
/// `[Unsafe(CPP)] { ... }` 里是 C++ 源码，类型名必须原样保留，迁移工具整块跳过。
fn skip_cpp_block(src: &str) -> Option<usize> {
    if !src.starts_with('[') {
        return None;
    }
    let close = src.find(']')?;
    let head = src[..close].to_ascii_uppercase();
    if !head.contains("CPP") {
        return None;
    }
    let mut i = close;
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i] != b'{' {
        i += 1;
    }
    if i == bytes.len() {
        return Some(src.len());
    }
    let mut depth = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Some(bytes.len())
}

fn rewrite_type_tokens(src: &str, legacy_only: bool) -> (String, usize) {
    let mut out = String::with_capacity(src.len() + 32);
    let mut rest = src;
    let mut count = 0usize;
    while let Some(c) = rest.chars().next() {
        if let Some(end) = skip_cpp_block(rest) {
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        // 行注释
        if rest.starts_with("//") {
            let end = rest.find('\n').unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        // 块注释
        if rest.starts_with("/*") {
            let end = rest[2..].find("*/").map(|k| k + 4).unwrap_or(rest.len());
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        // 字符串与模板串
        if c == '"' || c == '`' {
            let mut end = rest.len();
            let mut it = rest.char_indices().skip(1);
            while let Some((idx, ch)) = it.next() {
                if ch == '\\' {
                    it.next();
                    continue;
                }
                if ch == c {
                    end = idx + 1;
                    break;
                }
            }
            out.push_str(&rest[..end]);
            rest = &rest[end..];
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let end = rest
                .char_indices()
                .find(|(_, ch)| !(ch.is_ascii_alphanumeric() || *ch == '_'))
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
            let word = &rest[..end];
            let lookup = TYPE_RENAMES.iter().find(|(old, _)| *old == word);
            match lookup {
                Some((_, new)) if !legacy_only || is_legacy_type_name(word) => {
                    out.push_str(new);
                    count += 1;
                }
                _ => out.push_str(word),
            }
            rest = &rest[end..];
            continue;
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    (out, count)
}

fn run_image(img: &vm::Image, entry: u32) {
    run_image_with(img, entry, false)
}

/// 跑一张图。`stats=false` 时只输出程序自己写出来的东西：
/// 运行器的横幅、入口编号、`drop enum t1` 这类内部日志、步数与堆统计都属于实现细节，
/// 混在程序输出里会让人分不清哪行是自己的 `diag.trace`。要看就加 `--stats`。
fn run_image_with(img: &vm::Image, entry: u32, stats: bool) {
    match vm::run_image(img, entry) {
        Ok(report) => {
            if stats {
                println!("--- Penumbra 运行器 ---");
                println!(
                    "入口 fn#{entry} ({})",
                    img.funcs
                        .get(entry as usize)
                        .map(|f| f.name.clone())
                        .unwrap_or_default()
                );
            }
            for l in &report.stdout {
                println!("{l}");
            }
            if stats {
                for l in &report.log {
                    println!("  [vm] {l}");
                }
                println!("步数 {}", report.steps);
                println!(
                    "字符串 拷贝 {} / 原地 {}",
                    report.str_copies, report.str_inplace
                );
                println!("任务 派生 {} / 切换 {}", report.tasks, report.task_switches);
                println!(
                    "堆槽 峰值 {} / 存活 {}；CORONA 回收 {} 簇 {} 对象",
                    report.heap_peak, report.heap_live, report.corona_clusters, report.corona_members
                );
                println!(
                    "字符串标记清扫 {} 轮 / 结束时存活 {}",
                    report.str_sweeps, report.str_live
                );
            }
            // 结果行始终保留：`Main` 返回什么、以什么码退出，是命令行用户唯一需要知道的运行期事实。
            println!("结果 {}", report.result_text);
            if report.result_text.starts_with("Err") {
                std::process::exit(2);
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(3);
        }
    }
}

fn debug_field(text: &str) -> String {
    text.replace(['\t', '\n', '\r'], " ")
}

#[derive(Clone, Copy)]
enum EvalNum {
    Int(i64),
    Float(f64),
    /// 对象槽位：只作为 `.field` 的接收者；参与算术会报错。
    Obj(usize),
}

impl EvalNum {
    fn as_int(self) -> Result<i64, String> {
        match self {
            EvalNum::Int(v) => Ok(v),
            EvalNum::Float(v) if v.fract() == 0.0 => Ok(v as i64),
            EvalNum::Float(_) => Err("表达式不是整数；位运算与条件要求整数".into()),
            EvalNum::Obj(_) => Err("对象不能参与算术；请先取标量字段，如 `$0.x`".into()),
        }
    }
    fn as_f64(self) -> f64 {
        match self {
            EvalNum::Int(v) => v as f64,
            EvalNum::Float(v) => v,
            EvalNum::Obj(_) => f64::NAN,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum EvalTok {
    Num(i64),
    Slot(usize),
    Field(String),
    Op(&'static str),
    LParen,
    RParen,
}

fn eval_tokens(text: &str) -> Result<Vec<EvalTok>, String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let n = text[start..i]
                .parse::<i64>()
                .map_err(|_| format!("整数 `{}` 超出范围", &text[start..i]))?;
            out.push(EvalTok::Num(n));
            continue;
        }
        if c == b'$' || c == b'#' {
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if start == i {
                return Err("`$`/`#` 后需要槽号".into());
            }
            let n = text[start..i]
                .parse::<usize>()
                .map_err(|_| format!("槽号 `{}` 无效", &text[start..i]))?;
            out.push(EvalTok::Slot(n));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            return Err(format!(
                "`{}` 不是槽号；当前调试器按槽位求值，请写 `$<slot>`",
                &text[start..i]
            ));
        }
        if c == b'.' {
            i += 1;
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if start == i {
                return Err("`.` 后需要字段名".into());
            }
            out.push(EvalTok::Field(text[start..i].to_string()));
            continue;
        }
        if c == b'(' {
            out.push(EvalTok::LParen);
            i += 1;
            continue;
        }
        if c == b')' {
            out.push(EvalTok::RParen);
            i += 1;
            continue;
        }
        let two = if i + 1 < bytes.len() {
            Some(&text[i..i + 2])
        } else {
            None
        };
        let op = match two {
            Some("==") => Some("=="),
            Some("!=") => Some("!="),
            Some("<=") => Some("<="),
            Some(">=") => Some(">="),
            Some("&&") => Some("&&"),
            Some("||") => Some("||"),
            _ => None,
        };
        if let Some(op) = op {
            out.push(EvalTok::Op(op));
            i += 2;
            continue;
        }
        let op = match c {
            b'+' => "+",
            b'-' => "-",
            b'*' => "*",
            b'/' => "/",
            b'%' => "%",
            b'<' => "<",
            b'>' => ">",
            b'!' => "!",
            b'~' => "~",
            _ => {
                return Err(format!(
                    "无法识别的字符 `{}`",
                    text[i..].chars().next().unwrap_or('?')
                ))
            }
        };
        out.push(EvalTok::Op(op));
        i += 1;
    }
    Ok(out)
}

struct ExprParser<'a> {
    toks: &'a [EvalTok],
    pos: usize,
    frame: &'a vm::DebugFrameInfo,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&'a EvalTok> {
        self.toks.get(self.pos)
    }
    fn eat_op(&mut self, op: &str) -> bool {
        if let Some(EvalTok::Op(cur)) = self.peek() {
            if *cur == op {
                self.pos += 1;
                return true;
            }
        }
        false
    }
    fn parse(&mut self) -> Result<EvalNum, String> {
        let v = self.parse_or()?;
        if self.pos != self.toks.len() {
            return Err("表达式末尾有多余记号".into());
        }
        Ok(v)
    }
    fn parse_or(&mut self) -> Result<EvalNum, String> {
        let mut lhs = self.parse_and()?;
        while self.eat_op("||") {
            let rhs = self.parse_and()?;
            lhs = EvalNum::Int(if lhs.as_int()? != 0 || rhs.as_int()? != 0 {
                1
            } else {
                0
            });
        }
        Ok(lhs)
    }
    fn parse_and(&mut self) -> Result<EvalNum, String> {
        let mut lhs = self.parse_cmp()?;
        while self.eat_op("&&") {
            let rhs = self.parse_cmp()?;
            lhs = EvalNum::Int(if lhs.as_int()? != 0 && rhs.as_int()? != 0 {
                1
            } else {
                0
            });
        }
        Ok(lhs)
    }
    fn parse_cmp(&mut self) -> Result<EvalNum, String> {
        let mut lhs = self.parse_add()?;
        while let Some(EvalTok::Op(op)) = self.peek().cloned() {
            if !["==", "!=", "<", "<=", ">", ">="].contains(&op) {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_add()?;
            let (a, b) = match (lhs, rhs) {
                (EvalNum::Float(a), b) => (a, b.as_f64()),
                (a, EvalNum::Float(b)) => (a.as_f64(), b),
                (a, b) => (a.as_int()? as f64, b.as_int()? as f64),
            };
            let yes = match op {
                "==" => a == b,
                "!=" => a != b,
                "<" => a < b,
                "<=" => a <= b,
                ">" => a > b,
                ">=" => a >= b,
                _ => return Err(format!("未知比较运算符 `{op}`")),
            };
            lhs = EvalNum::Int(if yes { 1 } else { 0 });
        }
        Ok(lhs)
    }
    fn parse_add(&mut self) -> Result<EvalNum, String> {
        let mut lhs = self.parse_mul()?;
        loop {
            if self.eat_op("+") {
                let rhs = self.parse_mul()?;
                lhs = match (lhs, rhs) {
                    (EvalNum::Float(a), b) => EvalNum::Float(a + b.as_f64()),
                    (a, EvalNum::Float(b)) => EvalNum::Float(a.as_f64() + b),
                    (a, b) => EvalNum::Int(a.as_int()? + b.as_int()?),
                };
            } else if self.eat_op("-") {
                let rhs = self.parse_mul()?;
                lhs = match (lhs, rhs) {
                    (EvalNum::Float(a), b) => EvalNum::Float(a - b.as_f64()),
                    (a, EvalNum::Float(b)) => EvalNum::Float(a.as_f64() - b),
                    (a, b) => EvalNum::Int(a.as_int()? - b.as_int()?),
                };
            } else {
                break;
            }
        }
        Ok(lhs)
    }
    fn parse_mul(&mut self) -> Result<EvalNum, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            let op = if self.eat_op("*") {
                "*"
            } else if self.eat_op("/") {
                "/"
            } else if self.eat_op("%") {
                "%"
            } else {
                break;
            };
            let rhs = self.parse_unary()?;
            lhs = match op {
                "*" => match (lhs, rhs) {
                    (EvalNum::Float(a), b) => EvalNum::Float(a * b.as_f64()),
                    (a, EvalNum::Float(b)) => EvalNum::Float(a.as_f64() * b),
                    (a, b) => EvalNum::Int(a.as_int()? * b.as_int()?),
                },
                "/" => {
                    if rhs.as_f64() == 0.0 {
                        return Err("除数为零".into());
                    }
                    match (lhs, rhs) {
                        (EvalNum::Float(a), b) => EvalNum::Float(a / b.as_f64()),
                        (a, EvalNum::Float(b)) => EvalNum::Float(a.as_f64() / b),
                        (a, b) => EvalNum::Int(a.as_int()? / b.as_int()?),
                    }
                }
                "%" => {
                    let d = rhs.as_int()?;
                    if d == 0 {
                        return Err("取模除数为零".into());
                    }
                    EvalNum::Int(lhs.as_int()? % d)
                }
                _ => return Err(format!("未知算术运算符 `{op}`")),
            };
        }
        Ok(lhs)
    }
    fn parse_unary(&mut self) -> Result<EvalNum, String> {
        if self.eat_op("-") {
            return Ok(match self.parse_unary()? {
                EvalNum::Int(v) => EvalNum::Int(-v),
                EvalNum::Float(v) => EvalNum::Float(-v),
                EvalNum::Obj(_) => return Err("对象不能取负".into()),
            });
        }
        if self.eat_op("!") {
            return Ok(EvalNum::Int(if self.parse_unary()?.as_int()? == 0 {
                1
            } else {
                0
            }));
        }
        if self.eat_op("~") {
            return Ok(EvalNum::Int(!self.parse_unary()?.as_int()?));
        }
        self.parse_postfix()
    }
    fn parse_postfix(&mut self) -> Result<EvalNum, String> {
        let mut value = self.parse_primary()?;
        while let Some(EvalTok::Field(name)) = self.peek().cloned() {
            self.pos += 1;
            let slot = match value {
                EvalNum::Obj(slot) => slot,
                _ => return Err(format!("`{name}` 的接收者不是对象槽位")),
            };
            let field = self
                .frame
                .objects
                .iter()
                .find(|(s, _)| *s == slot)
                .and_then(|(_, fields)| fields.iter().find(|(n, _)| *n == name))
                .map(|(_, v)| *v);
            value = match field {
                Some(vm::Val::I(v)) => EvalNum::Int(v),
                Some(vm::Val::F(v)) => EvalNum::Float(v),
                Some(vm::Val::Unit) => EvalNum::Int(0),
                Some(vm::Val::O(_)) => {
                    return Err(format!("字段 `{name}` 是对象；当前只展开一层标量字段"))
                }
                Some(vm::Val::Task(_)) => EvalNum::Int(0),
                None => {
                    let available = self
                        .frame
                        .objects
                        .iter()
                        .find(|(s, _)| *s == slot)
                        .map(|(_, fields)| {
                            fields
                                .iter()
                                .map(|(n, _)| n.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    if available.is_empty() {
                        return Err(format!("slot {slot} 没有可展开的具名字段"));
                    }
                    return Err(format!("slot {slot} 没有字段 `{name}`；可用: {available}"));
                }
            };
        }
        Ok(value)
    }
    fn parse_primary(&mut self) -> Result<EvalNum, String> {
        match self.peek().cloned() {
            Some(EvalTok::Num(n)) => {
                self.pos += 1;
                Ok(EvalNum::Int(n))
            }
            Some(EvalTok::Slot(slot)) => {
                self.pos += 1;
                match self.frame.values.iter().find(|(s, _)| *s == slot) {
                    Some((_, vm::Val::I(v))) => Ok(EvalNum::Int(*v)),
                    Some((_, vm::Val::F(v))) => Ok(EvalNum::Float(*v)),
                    Some((_, vm::Val::Unit)) => Ok(EvalNum::Int(0)),
                    Some((_, vm::Val::O(_))) => Ok(EvalNum::Obj(slot)),
                    Some((_, vm::Val::Task(_))) => Ok(EvalNum::Int(0)),
                    None => Err(format!("当前帧没有 slot {slot}")),
                }
            }
            Some(EvalTok::LParen) => {
                self.pos += 1;
                let v = self.parse_or()?;
                match self.peek() {
                    Some(EvalTok::RParen) => {
                        self.pos += 1;
                        Ok(v)
                    }
                    _ => Err("缺少右括号".into()),
                }
            }
            _ => Err("表达式不完整".into()),
        }
    }
}

fn eval_debug_expr(snapshot: &vm::DebugSnapshot, text: &str) -> Result<String, String> {
    let Some(frame) = snapshot.current() else {
        return Err("当前没有活动帧".into());
    };
    let toks = eval_tokens(text)?;
    if toks.is_empty() {
        return Err("表达式为空".into());
    }
    let mut p = ExprParser {
        toks: &toks,
        pos: 0,
        frame,
    };
    match p.parse()? {
        EvalNum::Int(v) => Ok(v.to_string()),
        EvalNum::Float(v) => Ok(format!("{v:?}")),
        EvalNum::Obj(slot) => frame
            .locals
            .iter()
            .find(|(s, _)| *s == slot)
            .map(|(_, text)| text.clone())
            .ok_or_else(|| format!("slot {slot} 没有可展示的值")),
    }
}

struct CliDebugger {
    breaks: std::collections::BTreeSet<BreakSpec>,
    conds: std::collections::BTreeMap<BreakSpec, BreakCond>,
    watches: std::collections::BTreeSet<usize>,
    watch_exprs: std::collections::BTreeSet<String>,
    step: Option<StepMode>,
    first: bool,
}

struct BreakCond {
    slot: usize,
    op: String,
    rhs: i64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepMode {
    Into,
    Over(usize),
    Out(usize),
}

impl CliDebugger {
    fn print_snapshot(&self, snapshot: &vm::DebugSnapshot) {
        let Some(cur) = snapshot.current() else {
            return;
        };
        println!(
            "@@STOP\t{}\t{}",
            cur.line,
            debug_field(&format!("{}::{}", cur.module, cur.name))
        );
        for (i, frame) in snapshot.frames.iter().enumerate() {
            println!(
                "@@FRAME\t{i}\t{}\t{}\t{}",
                frame.line,
                debug_field(&format!("{}::{}", frame.module, frame.name)),
                frame.func
            );
            if i + 1 == snapshot.frames.len() {
                for (slot, value) in frame.locals.iter().take(96) {
                    println!("@@LOCAL\t{i}\t{slot}\t{}", debug_field(value));
                }
            }
        }
        for slot in &self.watches {
            if let Some((_, value)) = cur.locals.iter().find(|(s, _)| s == slot) {
                println!("@@WATCH\t{slot}\t{}", debug_field(value));
            }
        }
        for expr in &self.watch_exprs {
            match eval_debug_expr(snapshot, expr) {
                Ok(value) => println!(
                    "@@WATCH_EXPR\t{}\t{}",
                    debug_field(expr),
                    debug_field(&value)
                ),
                Err(err) => println!(
                    "@@WATCH_EXPR_ERR\t{}\t{}",
                    debug_field(expr),
                    debug_field(&err)
                ),
            }
        }
        println!(
            "@@HINT\t(c)ontinue (n)ext (s)tep (f)inish p <expr> watch <expr|slot> break <line|module:line> [if <slot> <op> <int>] delete <line|module:line> clear info"
        );
    }

    fn print_slot(&self, snapshot: &vm::DebugSnapshot, slot: usize) {
        let Some(cur) = snapshot.current() else {
            return;
        };
        match cur.locals.iter().find(|(s, _)| *s == slot) {
            Some((_, value)) => println!(
                "@@LOCAL\t{}\t{slot}\t{}",
                snapshot.frames.len() - 1,
                debug_field(value)
            ),
            None => println!("@@ERROR\t当前帧没有 slot {slot}"),
        }
    }

    fn stop(&mut self, snapshot: &vm::DebugSnapshot) -> vm::DebugAction {
        self.print_snapshot(snapshot);
        loop {
            let mut command = String::new();
            match std::io::stdin().read_line(&mut command) {
                Ok(0) => return vm::DebugAction::Abort,
                Ok(_) => {}
                Err(err) => {
                    println!("@@ERROR\tstdin: {}", debug_field(&err.to_string()));
                    return vm::DebugAction::Abort;
                }
            }
            let mut parts = command.split_whitespace();
            let Some(head) = parts.next() else { continue };
            match head.to_ascii_lowercase().as_str() {
                "c" | "continue" | "cont" => return vm::DebugAction::Continue,
                "n" | "next" => {
                    self.step = Some(StepMode::Over(snapshot.frames.len()));
                    return vm::DebugAction::Continue;
                }
                "s" | "step" => {
                    self.step = Some(StepMode::Into);
                    return vm::DebugAction::Continue;
                }
                "f" | "finish" | "out" => {
                    self.step = Some(StepMode::Out(snapshot.frames.len()));
                    return vm::DebugAction::Continue;
                }
                "q" | "quit" | "exit" => return vm::DebugAction::Abort,
                "break" | "b" => {
                    let rest: Vec<&str> = parts.collect();
                    if rest.len() >= 5 && rest[1].eq_ignore_ascii_case("if") {
                        let spec = BreakSpec::parse(rest[0]);
                        let slot = rest[2].parse::<usize>().ok();
                        let op = rest[3].to_string();
                        let rhs = rest[4].parse::<i64>().ok();
                        if let (Some(spec), Some(slot), Some(rhs)) = (spec, slot, rhs) {
                            if ["==", "!=", "<", "<=", ">", ">="].contains(&op.as_str()) {
                                let label = spec.label();
                                self.breaks.insert(spec.clone());
                                self.conds.insert(
                                    spec,
                                    BreakCond {
                                        slot,
                                        op: op.clone(),
                                        rhs,
                                    },
                                );
                                println!("@@OK\tbreak {label} if slot {slot} {op} {rhs}");
                            } else {
                                println!("@@ERROR\t条件运算符只支持 == != < <= > >=");
                            }
                        } else {
                            println!("@@ERROR\t用法：break <line|module:line> if <slot> <op> <int>");
                        }
                    } else if let Some(spec) = rest.first().and_then(|s| BreakSpec::parse(s)) {
                        let label = spec.label();
                        self.breaks.insert(spec.clone());
                        self.conds.remove(&spec);
                        println!("@@OK\tbreak {label}");
                    } else {
                        println!("@@ERROR\tbreak 需要行号（可用 module:line）");
                    }
                }
                "until" | "u" => {
                    if let Some(spec) = parts.next().and_then(BreakSpec::parse) {
                        let label = spec.label();
                        self.breaks.insert(spec);
                        println!("@@OK\tuntil {label}");
                    } else {
                        println!("@@ERROR\tuntil 需要行号（可用 module:line）");
                    }
                }
                "delete" | "del" | "d" => {
                    if let Some(spec) = parts.next().and_then(BreakSpec::parse) {
                        let label = spec.label();
                        self.breaks.remove(&spec);
                        self.conds.remove(&spec);
                        println!("@@OK\tdelete {label}");
                    } else {
                        println!("@@ERROR\tdelete 需要行号（可用 module:line）");
                    }
                }
                "clear" => {
                    self.breaks.clear();
                    self.conds.clear();
                    println!("@@OK\tclear");
                }
                "info" | "i" => {
                    let lines = self
                        .breaks
                        .iter()
                        .map(|spec| spec.label())
                        .collect::<Vec<_>>()
                        .join(",");
                    println!(
                        "@@INFO\tbreaks={lines}\twatches={}\texprs={}",
                        self.watches.len(),
                        self.watch_exprs.len()
                    );
                }
                "watch" | "w" => {
                    let rest: Vec<&str> = parts.collect();
                    let text = rest.join(" ");
                    if text.trim().is_empty() {
                        println!("@@ERROR\twatch 需要槽号或表达式");
                    } else if let Ok(slot) = text.trim().parse::<usize>() {
                        self.watches.insert(slot);
                        self.print_slot(snapshot, slot);
                    } else {
                        match eval_debug_expr(snapshot, &text) {
                            Ok(value) => {
                                self.watch_exprs.insert(text.clone());
                                println!(
                                    "@@WATCH_EXPR\t{}\t{}",
                                    debug_field(&text),
                                    debug_field(&value)
                                );
                            }
                            Err(err) => println!("@@ERROR\t{}", debug_field(&err)),
                        }
                    }
                }
                "unwatch" => {
                    let rest: Vec<&str> = parts.collect();
                    let text = rest.join(" ");
                    if let Ok(slot) = text.trim().parse::<usize>() {
                        self.watches.remove(&slot);
                        println!("@@OK\tunwatch {slot}");
                    } else if self.watch_exprs.remove(text.trim()) {
                        println!("@@OK\tunwatch {}", debug_field(text.trim()));
                    } else {
                        println!("@@ERROR\tunwatch 需要槽号或已登记的表达式");
                    }
                }
                "p" | "print" => {
                    let rest: Vec<&str> = parts.collect();
                    let text = rest.join(" ");
                    if text.trim().is_empty() {
                        println!("@@ERROR\tp 需要表达式；可用 `$<slot>`、算术与比较");
                    } else if let Ok(slot) = text.trim().parse::<usize>() {
                        self.print_slot(snapshot, slot);
                    } else {
                        match eval_debug_expr(snapshot, &text) {
                            Ok(value) => {
                                println!("@@EVAL\t{}\t{}", debug_field(&text), debug_field(&value))
                            }
                            Err(err) => println!("@@ERROR\t{}", debug_field(&err)),
                        }
                    }
                }
                "where" | "stack" | "bt" => self.print_snapshot(snapshot),
                "locals" | "l" => self.print_snapshot(snapshot),
                "help" | "h" | "?" => self.print_snapshot(snapshot),
                other => println!("@@ERROR\t未知命令 {other}"),
            }
        }
    }
}

impl vm::Debugger for CliDebugger {
    fn breakpoint_hit(&mut self, line: u32, module: &str) -> bool {
        self.first
            || self.step.is_some()
            || self.breaks.iter().any(|spec| spec.matches(module, line))
    }

    fn on_line(&mut self, snapshot: &vm::DebugSnapshot) -> vm::DebugAction {
        let depth = snapshot.frames.len();
        let Some(frame) = snapshot.current() else {
            return vm::DebugAction::Continue;
        };
        let line = frame.line;
        let module = frame.module.as_str();
        let break_hit = self
            .breaks
            .iter()
            .any(|spec| spec.matches(module, line) && cond_holds(&self.conds, snapshot, spec));
        let stop = self.first
            || break_hit
            || match self.step {
                Some(StepMode::Into) => true,
                Some(StepMode::Over(target)) => depth <= target,
                Some(StepMode::Out(target)) => depth < target,
                None => false,
            };
        if !stop {
            return vm::DebugAction::Continue;
        }
        self.first = false;
        self.step = None;
        self.stop(snapshot)
    }
}

fn cond_holds(
    conds: &std::collections::BTreeMap<BreakSpec, BreakCond>,
    snapshot: &vm::DebugSnapshot,
    spec: &BreakSpec,
) -> bool {
    let Some(cond) = conds.get(spec) else {
        return true;
    };
    let Some(cur) = snapshot.current() else {
        return false;
    };
    let Some((_, value)) = cur.locals.iter().find(|(s, _)| *s == cond.slot) else {
        return false;
    };
    let Ok(v) = value.trim().parse::<i64>() else {
        return false;
    };
    match cond.op.as_str() {
        "==" => v == cond.rhs,
        "!=" => v != cond.rhs,
        "<" => v < cond.rhs,
        "<=" => v <= cond.rhs,
        ">" => v > cond.rhs,
        ">=" => v >= cond.rhs,
        _ => false,
    }
}

fn run_debug_image(img: &vm::Image, entry: u32, breaks: &[String]) {
    let debugger = CliDebugger {
        breaks: breaks.iter().filter_map(|s| BreakSpec::parse(s)).collect(),
        conds: std::collections::BTreeMap::new(),
        watches: std::collections::BTreeSet::new(),
        watch_exprs: std::collections::BTreeSet::new(),
        step: None,
        first: true,
    };
    let result = vm::run_image_with_debug(img, entry, Box::new(debugger));
    match result {
        Ok(report) => {
            for line in &report.log {
                println!("@@LOG\t{}", debug_field(line));
            }
            for line in &report.stdout {
                println!("@@OUT\t{}", debug_field(line));
            }
            println!(
                "@@END\t{}\t{}",
                report.steps,
                debug_field(&report.result_text)
            );
        }
        // 运行期故障（`?` 上抛后无人接、guard 抓到 SEH、下标越界……）走独立事件，
        // 客户端可以据此区分“程序正常结束”和“异常终止”，并直接定位到出错帧。
        Err(err) => {
            println!("@@FAULT\t{}", debug_field(&err));
            let _ = std::io::Write::flush(&mut std::io::stdout());
        }
    }
}


