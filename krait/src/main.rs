//! kc / krait 命令行入口（规范 16.2）。
//!
//! M0 阶段只提供 check 与 tokens 两条：词法与语法跑通、诊断码与错误恢复可用。
//! build / run / test / fmt / doc 在 M1 之后依次接上，全部是真实实现；任何失败都按失败退出，不做假成功。

use krait::{
    ast, bcl, cabi_gen, cbyte, codegen, diag, doc, fmt, index, lex, molt_core, parse, pkg, sema,
    umbx, vm,
};

use std::path::{Path, PathBuf};

fn main() {
    // 递归下降与语义检查都是递归的：默认 1 MB 的主线程栈，几十层嵌套的表达式
    // 就能把它打穿（Windows 上表现为 0xC00000FD 直接段错误，连诊断都打不出来）。
    // 整条命令放到一个 64 MB 栈的线程里跑，超深的输入交给 13.5 的嵌套上限报码。
    let worker = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(real_main)
        .expect("起不了编译线程");
    let _ = worker.join();
}

fn real_main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        usage();
        return;
    }
    match args[0].as_str() {
        "--version" | "-V" => println!("kc 0.1.0（Krait v0.1 草案）"),
        "check" => {
            let code = cmd_check(&args[1..], false);
            std::process::exit(code);
        }
        "tokens" => {
            let code = cmd_check(&args[1..], true);
            std::process::exit(code);
        }
        "build" => {
            let code = cmd_build(&args[1..]);
            std::process::exit(code);
        }
        "run" => {
            let code = cmd_run(&args[1..]);
            std::process::exit(code);
        }
        "cabi" => {
            let code = cmd_cabi(&args[1..]);
            std::process::exit(code);
        }
        "disasm" => {
            let code = cmd_disasm(&args[1..]);
            std::process::exit(code);
        }
        "bcl" => {
            // 12.3：清单文件 bcl.yaml 由这份表生成，别两处手写
            let want_yaml = args.iter().any(|a| a == "--yaml");
            let check = args.iter().any(|a| a == "--check");
            let text = bcl::to_yaml();
            let total = bcl::TABLE.len() + bcl::EXTRA.len() + bcl::EXTRA2.len();
            if check {
                let path = std::path::Path::new("bcl.yaml");
                match std::fs::read_to_string(path) {
                    Ok(on_disk) if on_disk.replace("\r\n", "\n") == text => {
                        println!("bcl.yaml 与实现一致（{total} 条，全部 impl）");
                        std::process::exit(0);
                    }
                    Ok(_) => {
                        eprintln!(
                            "bcl.yaml 与 src/bcl/mod.rs 不一致：跑 `kc bcl --yaml > bcl.yaml`"
                        );
                        std::process::exit(1);
                    }
                    Err(e) => {
                        eprintln!("读不到 bcl.yaml：{e}");
                        std::process::exit(1);
                    }
                }
            }
            if want_yaml {
                print!("{text}");
            } else {
                // 三张表都列出来，别只列 12.4 那 40 条，让人以为 BCL 就这么点
                for e in bcl::TABLE.iter().chain(bcl::EXTRA.iter()).chain(bcl::EXTRA2.iter()) {
                    println!("{}: {}", e.name, e.state.text());
                }
                println!("—— 共 {total} 条，全部 impl");
            }
            std::process::exit(0);
        }
        "test" => {
            let code = cmd_test(&args[1..]);
            std::process::exit(code);
        }
        "fmt" => {
            let code = fmt::cmd(&args[1..]);
            std::process::exit(code);
        }
        "doc" => {
            let code = doc::cmd(&args[1..]);
            std::process::exit(code);
        }
        "pkg" => {
            let code = pkg::cmd(&args[1..]);
            std::process::exit(code);
        }
        "index" => {
            let code = index::cmd(&args[1..]);
            std::process::exit(code);
        }
        "cbyte" => {
            let code = cbyte::cmd(&args[1..]);
            std::process::exit(code);
        }
        other => {
            eprintln!("未知子命令 {other}");
            usage();
            std::process::exit(2);
        }
    }
}

fn usage() {
    println!(
        "kc 0.1.0 — Krait 编译器\n\
         用法：\n\
         \x20 kc check <文件|目录|.kproj>   只做词法、语法与语义检查（不产出）\n\
         \x20 kc tokens <文件>              打印 token 流\n\
         \x20 kc build <文件|.kproj> [-o 输出]  编译成 UMBX（.kproj 整工程合成一份）\n\
         \x20 kc run <文件|.kproj> [-- 参数...]  编译并执行（-- 之后原样作为程序参数）\n\
         \x20 kc run <文件> --break N       在第 N 行停下（打印函数、局部、external_in、对象 id）\n\
         \x20 kc run <文件> --step N        单步 N 条指令（沿途打印位置，停下时给同样的面板）\n\
         \x20 kc run <文件> --debug         交互式调试（入口/断点停下，stdin 收 c/n/s/f/b/d/p/watch/q）\n\
         \x20 kc run <文件> --async-threads N  spawn 的任务交给 N 个 worker 真并发（默认 1）\n\
         \x20 kc index <目录> [--check]     建/校验 .krait-index.json（16.1 的索引）\n\
         \x20 kc test [目标…] [--filter 名字]  跑 @test 用例（16.3）\n\
         \x20 kc fmt <文件|目录> [--check]   按 2.6 排版（--check 只报不改）\n\
         \x20 kc doc <文件|目录|.kproj> [-o 输出.md]  导出文档注释与签名（16.3）\n\
         \x20 kc pkg <lock|verify> [目录]     工程清单与锁定（16.2）\n\
         \x20 kc bcl                          列出 BCL 自带函数\n\
         \x20 kc cbyte pack <清单.json> <目标文件> -o 包.cbyt | kc cbyte check <包.cbyt>\n\
         \x20 kc disasm <文件.umbx>          反汇编\n\
         \x20 kc cabi <文件|.kproj> [-o 目录]  把程序包成 C ABI 的 DLL（执行仍在 VM）\n\
         \x20 kc --version"
    );
}

/// 16.2：工程级检查。诊断各自带自己的文件名，所以汇总行按工程报一次。
fn check_project_cli(kproj: &str) -> i32 {
    let path = Path::new(kproj);
    let files = from_proj(path);
    if files.is_empty() {
        eprintln!("{kproj}: 工程里没有源文件（看 src / sources 键）");
        return 2;
    }
    let mut parsed: Vec<(String, String, ast::Module)> = Vec::new();
    let mut report = diag::Report { diags: Vec::new() };
    for f in &files {
        let (label, src) = match read_source(f) {
            Ok(v) => v,
            Err(code) => return code,
        };
        let lexed = lex::lex(&label, &src);
        let mut p = parse::Parser::new(&label, &src, lexed.toks.clone());
        let m = p.parse_module();
        report.diags.extend(lexed.diags);
        report.diags.extend(p.diags);
        parsed.push((label, src, m));
    }
    let mut total = report.errors();
    if total > 0 {
        report.print(kproj);
    }
    let (_w, sd) = sema::check_project(&parsed);
    let report = diag::Report { diags: sd };
    total += report.errors();
    if !report.diags.is_empty() {
        report.print(kproj);
    }
    println!(
        "工程 {}：{} 个源文件，{} 个错误",
        kproj,
        files.len(),
        total
    );
    // 20.1：依赖链也在检查范围内——`krait.toml` 里写的包，源文件逐个过一遍语义。
    let root = path.parent().unwrap_or(Path::new("."));
    let (_direct, deps) = match dep_graph(root) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    for d in &deps {
        let dfiles = package_sources(&d.dir);
        if dfiles.is_empty() {
            eprintln!("K-P002 依赖 {} 没有源文件（{}）", d.name, d.dir.display());
            return 1;
        }
        let mut dparsed: Vec<(String, String, ast::Module)> = Vec::new();
        let mut dreport = diag::Report { diags: Vec::new() };
        for f in &dfiles {
            let src = match std::fs::read_to_string(f) {
                Ok(s) => s.replace("\r\n", "\n"),
                Err(e) => {
                    eprintln!("{}: 读不出来：{e}", f.display());
                    return 2;
                }
            };
            let label = f.display().to_string();
            let lexed = lex::lex(&label, &src);
            let mut p = parse::Parser::new(&label, &src, lexed.toks.clone());
            let m = p.parse_module();
            dreport.diags.extend(lexed.diags);
            dreport.diags.extend(p.diags);
            dparsed.push((label, src, m));
        }
        let dlabel = format!("依赖 {} {}", d.name, d.version);
        let mut dtotal = dreport.errors();
        if dtotal > 0 {
            dreport.print(&dlabel);
        }
        let (_w, sd) = sema::check_project(&dparsed);
        let sd = diag::Report { diags: sd };
        dtotal += sd.errors();
        if !sd.diags.is_empty() {
            sd.print(&dlabel);
        }
        println!("{dlabel}：{} 个源文件，{} 个错误", dfiles.len(), dtotal);
        total += dtotal;
    }
    if total > 0 {
        1
    } else {
        0
    }
}

fn cmd_check(args: &[String], dump_tokens: bool) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("缺少目标路径");
        return 2;
    };
    // 16.2：`kc check <kproj>` 把工程当同一个模块检查（跨文件引用能解析），
    // 目录仍然是逐文件独立检查——一个目录里可能是彼此无关的几个小程序。
    if Path::new(target)
        .extension()
        .map(|e| e == "kproj")
        .unwrap_or(false)
    {
        return check_project_cli(target);
    }
    let files = collect(target);
    if files.is_empty() {
        eprintln!("{target} 下没有 .krt 文件");
        return 2;
    }
    let mut total_err = 0;
    let mut total_warn = 0;
    // 性能诊断（KRAIT_TIME=1）：把词法/语法/语义三段各自耗时打到 stderr。
    // 平时零开销，也不改 stdout，所以不会影响任何按输出比对的用例。
    let timing = std::env::var_os("KRAIT_TIME").is_some();
    let (mut t_lex, mut t_parse, mut t_sema) = (
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
    );
    for f in &files {
        // 规范 2.1：行尾统一按 LF 处理；`.py` 在这里先过迁移层
        let (label, src) = match read_source(f) {
            Ok(v) => v,
            Err(_) => {
                total_err += 1;
                continue;
            }
        };
        let t0 = std::time::Instant::now();
        let lexed = lex::lex(&label, &src);
        t_lex += t0.elapsed();
        // 令牌表直接交给语法分析器，不再整表复制一遍（10 万行时这一份复制就是上百毫秒）
        let lex::LexOut {
            toks,
            diags: lex_diags,
            indent_mode: _,
        } = lexed;
        if dump_tokens {
            for t in &toks {
                println!("{}:{} {:?}", t.line, t.col, t.kind);
            }
        }
        let t1 = std::time::Instant::now();
        let mut p = parse::Parser::new(&label, &src, toks);
        let m = p.parse_module();
        t_parse += t1.elapsed();
        let mut sema_diags = Vec::new();
        if p.diags.iter().all(|d| d.sev != diag::Sev::Error)
            && !lex_diags.iter().any(|d| d.sev == diag::Sev::Error)
        {
            let t2 = std::time::Instant::now();
            let (_w, d) = sema::check(&label, &src, &m);
            t_sema += t2.elapsed();
            sema_diags = d;
        }
        let mut report = diag::Report { diags: Vec::new() };
        report.diags.extend(lex_diags);
        report.diags.extend(p.diags);
        report.diags.extend(sema_diags);
        total_err += report.errors();
        total_warn += report.warns();
        if !dump_tokens {
            if report.diags.is_empty() {
                println!("{label}：通过（{} 项顶层声明）", m.items.len());
            } else {
                report.print(&label);
            }
        }
    }
    println!(
        "合计 {} 个文件，{} 个错误，{} 个提示",
        files.len(),
        total_err,
        total_warn
    );
    if timing {
        eprintln!(
            "[krait-time] 词法 {} ms / 语法 {} ms / 语义 {} ms",
            t_lex.as_millis(),
            t_parse.as_millis(),
            t_sema.as_millis()
        );
    }
    if total_err > 0 {
        1
    } else {
        0
    }
}

/// 读一份源文件，并把 `.py` 接到同一条编译链上。
///
/// 存量 Python 不改一行也能进 VM：`.py` 先过 Ecdysis 迁移层（`molt_core`），
/// 产出的 Krait 源文本再照常词法/语法/语义/代码生成——于是「跑存量 Python」
/// 与「跑 Krait」只差一个扩展名，VM 侧看到的永远是 UMBX。
/// 迁移分级 A/B/C 打在 stderr（C 级代表仍有动态特性被降级），不污染 stdout。
fn read_source(f: &Path) -> Result<(String, String), i32> {
    let raw = match std::fs::read_to_string(f) {
        Ok(s) => s.replace("\r\n", "\n"),
        Err(e) => {
            eprintln!("{}: 读不出来：{e}", f.display());
            return Err(2);
        }
    };
    let is_py = f
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("py"))
        .unwrap_or(false);
    let label = f.display().to_string();
    if !is_py {
        return Ok((label, raw));
    }
    let conv = molt_core::convert(&label, &raw);
    let lv = conv.report.level.as_str();
    eprintln!(
        "{label}: Ecdysis {lv} 级迁移，{} 行 → {} 行（改写 {} 处，动态降级 {} 处）",
        raw.lines().count(),
        conv.report.out_lines,
        conv.report.rewrites.len(),
        conv.report.dynamic
    );
    for r in conv.report.reasons.iter().take(3) {
        eprintln!("  注意：{r}");
    }
    Ok((format!("{label}（迁移后）"), conv.text))
}

/// 词法 → 语法 → 语义 → 代码生成，任何一层有错就返回诊断。
fn compile_file(f: &Path) -> Result<umbx::Module, i32> {
    let (label, src) = read_source(f)?;
    let label = label.as_str();
    let src = src.as_str();
    let lexed = lex::lex(&label, &src);
    let mut p = parse::Parser::new(&label, &src, lexed.toks.clone());
    let m = p.parse_module();
    let mut report = diag::Report { diags: Vec::new() };
    report.diags.extend(lexed.diags);
    report.diags.extend(p.diags);
    if report.errors() > 0 {
        report.print(&label);
        return Err(1);
    }
    let (_w, sd) = sema::check(&label, &src, &m);
    let report = diag::Report { diags: sd };
    if report.errors() > 0 {
        report.print(&label);
        return Err(1);
    }
    match codegen::compile(&label, &m) {
        Ok(module) => Ok(module),
        Err(fails) => {
            for x in fails {
                eprintln!(
                    "{label}:{}:{} K-E001 无法生成代码：{}",
                    x.line, x.col, x.msg
                );
            }
            Err(1)
        }
    }
}

/// 16.2：工程 → 单个模块。所有源文件先各自词法/语法，再一起做语义（跨文件引用要
/// 看到彼此的声明），最后把声明拼成一个 Module 交给代码生成。
fn compile_project(kproj: &Path) -> Result<umbx::Module, i32> {
    let files = from_proj(kproj);
    if files.is_empty() {
        eprintln!(
            "{}: 工程里没有源文件（看 src / sources 键）",
            kproj.display()
        );
        return Err(2);
    }
    compile_sources(&files, &kproj.display().to_string())
}

/// 一组同模块源文件 → 一个 UMBX 模块。build 的根工程与每个依赖包都走这一条。
fn compile_sources(files: &[PathBuf], label: &str) -> Result<umbx::Module, i32> {
    compile_sources_ast(files, label).map(|(_ast, module)| module)
}

/// 同一条编译路径，另外把合并后的 AST 带出来——`kc cabi` 要靠它收集导出签名。
fn compile_sources_ast(
    files: &[PathBuf],
    label: &str,
) -> Result<(ast::Module, umbx::Module), i32> {
    let mut parsed: Vec<(String, String, ast::Module)> = Vec::new();
    let mut report = diag::Report { diags: Vec::new() };
    for f in files {
        let (flabel, src) = match read_source(f) {
            Ok(v) => v,
            Err(code) => return Err(code),
        };
        let lexed = lex::lex(&flabel, &src);
        let mut p = parse::Parser::new(&flabel, &src, lexed.toks.clone());
        let m = p.parse_module();
        report.diags.extend(lexed.diags);
        report.diags.extend(p.diags);
        parsed.push((flabel, src, m));
    }
    if report.errors() > 0 {
        report.print(label);
        return Err(1);
    }
    let (_w, sd) = sema::check_project(&parsed);
    let report = diag::Report { diags: sd };
    if report.errors() > 0 {
        report.print(label);
        return Err(1);
    }
    let merged = merge_modules(&parsed);
    match codegen::compile(label, &merged) {
        Ok(module) => Ok((merged, module)),
        Err(fails) => {
            for x in fails {
                eprintln!("{label}:{}:{} K-E001 无法生成代码：{}", x.line, x.col, x.msg);
            }
            Err(1)
        }
    }
}

/// 把各文件的顶层声明按顺序拼起来。模块名与回收策略取第一份——
/// 不一致的情形已经在 sema::check_project 里报过 K-M002 / K-M030，这里不用再管。
fn merge_modules(parsed: &[(String, String, ast::Module)]) -> ast::Module {
    let first = &parsed[0].2;
    let mut items = Vec::new();
    for (_f, _s, m) in parsed {
        items.extend(m.items.iter().cloned());
    }
    ast::Module {
        name: first.name.clone(),
        gc: first.gc,
        items,
    }
}

/// 20.1 链接层：一个包的直接依赖（名字、版本、目录）与整张依赖图。
/// 只认 path 依赖（`pkg::resolve` 的既有口径），环与重复名字在图上直接挡掉。
struct PkgDep {
    name: String,
    version: String,
    dir: PathBuf,
}

type DepEdge = (String, String);

fn dep_graph(root: &Path) -> Result<(Vec<DepEdge>, Vec<PkgDep>), String> {
    let mut direct = Vec::new();
    let mut all = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut stack = Vec::new();
    collect_deps(root, &mut direct, &mut all, &mut seen, &mut stack, 0)?;
    Ok((direct, all))
}

fn collect_deps(
    root: &Path,
    direct: &mut Vec<(String, String)>,
    all: &mut Vec<PkgDep>,
    seen: &mut std::collections::BTreeSet<String>,
    stack: &mut Vec<PathBuf>,
    depth: u32,
) -> Result<(), String> {
    if !root.join("krait.toml").exists() {
        return Ok(());
    }
    // 13.5 的口径：依赖图也给个深度上限，免得清单互相指形成死循环。
    if depth > 16 {
        return Err(format!(
            "K-P002 依赖层数超过 16（{}），清单里有环",
            root.display()
        ));
    }
    let canon = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if stack.contains(&canon) {
        return Err(format!("K-P002 依赖成环：{} 又指回自己", root.display()));
    }
    stack.push(canon);
    let (_m, entries) = pkg::resolve(root).map_err(|e| format!("{} {}", e.code, e.msg))?;
    for e in entries {
        if depth == 0 {
            direct.push((e.name.clone(), e.version.clone()));
        }
        if !seen.insert(e.name.clone()) {
            continue;
        }
        let dir = root.join(&e.path);
        all.push(PkgDep {
            name: e.name.clone(),
            version: e.version.clone(),
            dir: dir.clone(),
        });
        collect_deps(&dir, direct, all, seen, stack, depth + 1)?;
    }
    stack.pop();
    Ok(())
}

/// 依赖包的源文件：先看 `src/`，没有就把整包（跳过 target/.git）扫一遍。
fn package_sources(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let src = dir.join("src");
    if src.is_dir() {
        walk(&src, &mut out);
    } else {
        walk(dir, &mut out);
    }
    out.sort();
    out
}

fn cmd_build(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("缺少目标文件");
        return 2;
    };
    let src = Path::new(target);
    let out = args
        .iter()
        .position(|a| a == "-o")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| src.with_extension("umbx"));
    // 16.2：`kc build <kproj>` —— 整个工程合成一份 UMBX（跨文件同名 space 合并，
    // 引用别的文件里的名字不再报「未定义的名字」）
    if src.extension().map(|e| e == "kproj").unwrap_or(false) {
        // `-o` 指向已存在的目录时，按工程名起文件名，省得每次手写全路径
        let out = if out.is_dir() {
            out.join(
                src.file_stem()
                    .unwrap_or_else(|| std::ffi::OsStr::new("project")),
            )
            .with_extension("umbx")
        } else {
            out
        };
        return build_project(src, &out);
    }
    build_one(src, &out)
}

/// 工程产出：整工程编译一次，写一份 UMBX；`krait.toml` 的依赖链一并接上——
/// 每个依赖包各编译一份 UMBX 放到产出目录，根模块头里写直接依赖。
fn build_project(kproj: &Path, out: &Path) -> i32 {
    let root = kproj.parent().unwrap_or(Path::new("."));
    let (direct, deps) = match dep_graph(root) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    match compile_project(kproj) {
        Ok(mut m) => {
            // 20.1：模块头写出依赖链（名字 + 版本），下游据此知道要跟哪些模块一起发。
            m.deps = direct;
            let bytes = umbx::encode(&m);
            if let Err(e) = std::fs::write(out, &bytes) {
                eprintln!("写不出 {}：{e}", out.display());
                return 2;
            }
            println!(
                "{} → {}（{} 条指令，{} 个函数，{} 字节，{} 个依赖）",
                kproj.display(),
                out.display(),
                m.code.len(),
                m.funcs.len(),
                bytes.len(),
                m.deps.len()
            );
            // 20.1：依赖包逐个产出，放在根产出旁边。整图一遍编译，缺源/编译失败都按失败退出。
            let outdir = out.parent().unwrap_or(Path::new("."));
            for d in &deps {
                let files = package_sources(&d.dir);
                if files.is_empty() {
                    eprintln!("K-P002 依赖 {} 没有源文件（{}）", d.name, d.dir.display());
                    return 1;
                }
                let label = format!("{} {}", d.name, d.version);
                let dm = match compile_sources(&files, &label) {
                    Ok(x) => x,
                    Err(c) => return c,
                };
                let dout = outdir.join(&d.name).with_extension("umbx");
                let dbytes = umbx::encode(&dm);
                if let Err(e) = std::fs::write(&dout, &dbytes) {
                    eprintln!("写不出 {}：{e}", dout.display());
                    return 2;
                }
                println!(
                    "  依赖 {} {} → {}（{} 条指令，{} 字节）",
                    d.name,
                    d.version,
                    dout.display(),
                    dm.code.len(),
                    dbytes.len()
                );
            }
            0
        }
        Err(c) => c,
    }
}

/// 单文件产出：编译 + 写 UMBX + 一行摘要。返回退出码。
fn build_one(src: &Path, out: &Path) -> i32 {
    match compile_file(src) {
        Ok(m) => {
            let bytes = umbx::encode(&m);
            if let Err(e) = std::fs::write(out, &bytes) {
                eprintln!("写不出 {}：{e}", out.display());
                return 2;
            }
            println!(
                "{} → {}（{} 条指令，{} 个函数，{} 字节）",
                src.display(),
                out.display(),
                m.code.len(),
                m.funcs.len(),
                bytes.len()
            );
            0
        }
        Err(c) => c,
    }
}

fn cmd_run(args: &[String]) -> i32 {
    let Some(i) = args.iter().position(|a| !a.starts_with('-')) else {
        eprintln!("缺少目标文件");
        return 2;
    };
    // 16.2：`kc run <kproj> [-- 程序参数…]` —— 整工程合成一份 UMBX，入口仍是 `def main`
    let target = PathBuf::from(&args[i]);
    let is_proj = target
        .extension()
        .map(|e| e == "kproj")
        .unwrap_or(false);
    if is_proj {
        let files = from_proj(&target);
        let has_main = files.iter().any(|f| {
            std::fs::read_to_string(f)
                .map(|s| s.contains("def main"))
                .unwrap_or(false)
        });
        if !has_main {
            eprintln!("{}: 工程里没有带 `def main` 的源文件", target.display());
            return 2;
        }
        // 20.1：run 也要先把依赖图解析一遍——清单坏了就在跑之前报，不带着坏依赖跑
        let root = target.parent().unwrap_or(Path::new("."));
        if let Err(e) = dep_graph(root) {
            eprintln!("{e}");
            return 1;
        }
    }
    let src = target.as_path();
    // 10.4 的验收入口：`--gc-trace` 把裁决/扫描日志打到 stderr
    let trace = args.iter().any(|a| a == "--gc-trace");
    // 回收策略不是语言的一部分：命令行同样不提供开关
    if args.iter().any(|a| a == "--gc-override") {
        eprintln!("--gc-override 已取消：回收策略由编译器按语言选定，源码与命令行都不能指定");
        return 2;
    }
    // 9.5：`--async-threads N` 起 N 个 worker；默认 1 保持原来的单线程语义。
    if let Some(j) = args.iter().position(|a| a == "--async-threads") {
        let n = args
            .get(j + 1)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(2);
        vm::set_async_threads(n);
    }
    // 16.1：`--break N` 在第 N 行停下（打印命中的函数与局部槽数）
    let bp: Option<u32> = args
        .iter()
        .position(|a| a == "--break")
        .and_then(|j| args.get(j + 1))
        .and_then(|s| s.parse().ok());
    // 16.1：`--step N` 单步 N 条（沿途打印位置，停下时给查看面板）
    let step: Option<u32> = args
        .iter()
        .position(|a| a == "--step")
        .and_then(|j| args.get(j + 1))
        .and_then(|s| s.parse().ok());
    // 16.2：`--debug` 进交互式调试，等 stdin 命令；断点可以给多个 `--break N`
    let repl = args.iter().any(|a| a == "--debug");
    let mut breaks: Vec<u32> = Vec::new();
    for (k, a) in args.iter().enumerate() {
        if a == "--break" {
            if let Some(n) = args.get(k + 1).and_then(|s| s.parse::<u32>().ok()) {
                breaks.push(n);
            }
        }
    }
    // 16.2：`--` 之后原样作为程序参数，不再当 kc 的开关解析
    let rest: Vec<String> = if let Some(k) = args.iter().position(|a| a == "--") {
        args[k + 1..].to_vec()
    } else {
        // 先 enumerate 再过滤：否则过滤掉 `--break` 之后 k 会错位，调试参数漏进程序 argv
        args[i + 1..]
            .iter()
            .enumerate()
            .filter(|(k, a)| {
                if *a == "--gc-trace"
                    || *a == "--gc-stats"
                    || *a == "--debug"
                    || *a == "--break"
                    || *a == "--step"
                {
                    return false;
                }
                if *a == "--async-threads" {
                    return false;
                }
                // `--break` / `--step` / `--async-threads` 后面那个数字是参数，不是程序参数
                let abs = i + 1 + k;
                let prev = args.get(abs.wrapping_sub(1)).map(|p| p.as_str());
                !(prev == Some("--break")
                    || prev == Some("--step")
                    || prev == Some("--async-threads"))
            })
            .map(|(_, a)| a.clone())
            .collect()
    };
    // 10.4：`--gc-stats` 打印堆快照（与 Penumbra 的 run 摘要同口径）
    let want_stats = args.iter().any(|a| a == "--gc-stats");
    let compiled = if is_proj {
        compile_project(&target)
    } else {
        compile_file(src)
    };
    match compiled {
        Ok(m) => {
            let r = if repl {
                vm::run_debug_repl(&m, &rest, &breaks).map(|(o, l)| (o, l, false, None))
            } else if want_stats {
                vm::run_stats(&m, &rest).map(|o| (o.out, o.log, o.stopped, Some(o.heap_text)))
            } else if trace {
                // 10.4 的验收入口：裁决/扫描日志走 stderr，stdout 只留程序输出
                vm::run_traced(&m, &rest, true).map(|(o, l)| (o, l, false, None))
            } else {
                vm::run_debug_full(&m, &rest, bp, step).map(|(o, l, s)| (o, l, s, None))
            };
            match r {
                Ok((out, log, stopped, heap_text)) => {
                    print!("{out}");
                    if stopped {
                        println!("（已停下，未继续执行）");
                    }
                    if trace && !log.is_empty() {
                        eprintln!("{log}");
                    }
                    if let Some(t) = heap_text {
                        eprintln!("{t}");
                    }
                    0
                }
                Err(e) => {
                    eprintln!("运行错误：{e}");
                    1
                }
            }
        }
        Err(c) => c,
    }
}

/// 16.3：`kc test [目标…] [--filter 名字]`，目标可以是 `*.test.krt` 或目录。
fn cmd_test(args: &[String]) -> i32 {
    let filter = args
        .iter()
        .position(|a| a == "--filter")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_default();
    // 回收策略不是语言的一部分：测试模式同样没有开关
    if args.iter().any(|a| a == "--gc-override") {
        eprintln!("--gc-override 已取消：回收策略由编译器按语言选定，测试也不许改");
        return 2;
    }
    let gc_override: Option<krait::gc::Policy> = None;
    let targets: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            if a.starts_with('-') {
                return false;
            }
            !matches!(
                args.get(i.wrapping_sub(1)).map(|p| p.as_str()),
                Some("--filter")
            )
        })
        .map(|(_, a)| a.clone())
        .collect();
    if targets.is_empty() {
        eprintln!("kc test 需要至少一个目标（*.test.krt 或目录）");
        return 2;
    }
    let mut pass = 0;
    let mut fail = 0;
    let mut files = 0;
    for t in &targets {
        let paths: Vec<PathBuf> = collect(t)
            .into_iter()
            .filter(|p| p.to_string_lossy().ends_with(".test.krt"))
            .collect();
        if paths.is_empty() {
            eprintln!("{t}: 没找到 *.test.krt");
            fail += 1;
            continue;
        }
        for p in paths {
            files += 1;
            let name = p.display().to_string();
            match compile_file(&p) {
                Ok(m) => {
                    if m.tests.is_empty() {
                        eprintln!("{name}: 没有 @test 函数");
                        fail += 1;
                        continue;
                    }

                    let (results, out) = vm::run_tests_with(&m, &filter, gc_override);
                    print!("{out}");
                    for r in results {
                        match r.err {
                            None => {
                                println!("  [ok] {}", r.name);
                                pass += 1;
                            }
                            Some(e) => {
                                println!("  [fail] {}：{e}", r.name);
                                fail += 1;
                            }
                        }
                    }
                }
                Err(c) => {
                    fail += 1;
                    if c == 0 {
                        return 1;
                    }
                }
            }
        }
    }
    println!("\n{files} 个测试文件：{pass} 通过，{fail} 失败");
    if fail == 0 {
        0
    } else {
        1
    }
}

fn cmd_disasm(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("缺少 .umbx 文件");
        return 2;
    };
    let bytes = match std::fs::read(target) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{target}: 读不出来：{e}");
            return 2;
        }
    };
    match umbx::decode(&bytes) {
        Ok(m) => {
            print!("{}", umbx::disasm(&m));
            0
        }
        Err(e) => {
            eprintln!("{target}: {e}");
            1
        }
    }
}

fn collect(target: &str) -> Vec<PathBuf> {
    let p = Path::new(target);
    if p.is_file() {
        if p.extension().map(|e| e == "kproj").unwrap_or(false) {
            return from_proj(p);
        }
        return vec![p.to_path_buf()];
    }
    let mut out = Vec::new();
    walk(p, &mut out);
    out.sort();
    out
}

fn from_proj(p: &Path) -> Vec<PathBuf> {
    let text = std::fs::read_to_string(p).unwrap_or_default();
    // .kproj 是 JSON，M0 只需要 src 或 sources 两个键，手写取值即可。
    let dir = p.parent().unwrap_or(Path::new("."));
    let key = if text.contains("\"sources\"") {
        "\"sources\""
    } else {
        "\"src\""
    };
    let mut out = Vec::new();
    if let Some(i) = text.find(key) {
        let rest = &text[i + key.len()..];
        if let Some(q1) = rest.find('"') {
            let rest = &rest[q1 + 1..];
            if let Some(q2) = rest.find('"') {
                let rel = &rest[..q2];
                let mut v = Vec::new();
                walk(&dir.join(rel), &mut v);
                out.extend(v);
            }
        }
    }
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let path = e.path();
        if path.is_dir() {
            if path
                .file_name()
                .map(|n| n == "target" || n == ".git")
                .unwrap_or(false)
            {
                continue;
            }
            walk(&path, out);
        } else if path
            .extension()
            .map(|x| x == "krt" || x == "py")
            .unwrap_or(false)
        {
            out.push(path);
        }
    }
}




/// `kc cabi`：整图 + 薄 C 转发层 → 普通 DLL。执行仍在 VM，C 侧不用知道这点。
fn cmd_cabi(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("缺少目标（.krt、.kproj 或目录）");
        return 2;
    };
    let path = Path::new(target);
    let files = if path.is_dir() {
        index::collect_target(target)
    } else if path.extension().map(|e| e == "kproj").unwrap_or(false) {
        from_proj(path)
    } else {
        vec![path.to_path_buf()]
    };
    if files.is_empty() {
        eprintln!("{target}: 没有源文件");
        return 2;
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "program".to_string());
    let out_dir = args
        .iter()
        .position(|a| a == "-o")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            path.parent()
                .unwrap_or(Path::new("."))
                .join("build")
                .join(&stem)
        });
    let (tree, module) = match compile_sources_ast(&files, target) {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let mut exports = Vec::new();
    let mut notes = Vec::new();
    cabi_gen::collect(&tree.items, &mut exports, &mut notes);
    for note in &notes {
        println!("C ABI 提示：{note}");
    }
    let image = umbx::encode(&module);
    match cabi_gen::build(&exports, &image, &out_dir, &stem) {
        Ok((dll, header, count)) => {
            println!(
                "C ABI 写出 {}：{} 个导出函数；声明见 {}",
                dll.display(),
                count,
                header.display()
            );
            0
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}


