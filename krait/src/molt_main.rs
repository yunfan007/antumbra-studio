//! `molt` —— Ecdysis 迁移层命令行（规范 15.1）。
//!
//! ```text
//! molt check   src\            # 只报告，不改文件
//! molt convert src\ out\ --level auto
//! molt diff    src\ out\       # 逐文件列出改了什么
//! ```
//!
//! 报告固定写在输出目录的 `.molt.json`，一行一个文件：保真度级别、改写点、放弃原因。

mod molt_core;

use molt_core::{convert, Level};
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        std::process::exit(2);
    }
    let code = match args[0].as_str() {
        "check" => cmd_check(&args[1..]),
        "convert" => cmd_convert(&args[1..]),
        "diff" => cmd_diff(&args[1..]),
        "-h" | "--help" => {
            usage();
            0
        }
        other => {
            eprintln!("未知子命令 {other}");
            usage();
            2
        }
    };
    std::process::exit(code);
}

fn usage() {
    println!(
        "molt 0.1.0 — Python 到 Krait 的迁移层（Ecdysis）\n\
         用法：\n\
         \x20 molt check   <目录|文件>\n\
         \x20 molt convert <目录|文件> <输出目录> [--level a|b|auto]\n\
         \x20 molt diff    <源目录|文件> <输出目录>"
    );
}

fn py_files(target: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if target.is_file() {
        out.push(target.to_path_buf());
        return out;
    }
    let mut stack = vec![target.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                let skip = p
                    .file_name()
                    .map(|n| n == ".git" || n == "__pycache__" || n == "target")
                    .unwrap_or(false);
                if !skip {
                    stack.push(p);
                }
            } else if p.extension().map(|x| x == "py").unwrap_or(false) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn cmd_check(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("用法：molt check <目录|文件>");
        return 2;
    };
    let files = py_files(Path::new(target));
    if files.is_empty() {
        eprintln!("{target}: 没有 .py 文件");
        return 2;
    }
    let (mut a, mut b, mut c) = (0usize, 0usize, 0usize);
    println!("文件\t级别\t输出行\t动态声明\t放弃原因");
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let r = convert(&f.display().to_string(), &src);
        match r.report.level {
            Level::A => a += 1,
            Level::B => b += 1,
            Level::C => c += 1,
        }
        println!(
            "{}\t{}\t{}\t{}\t{}",
            f.display(),
            r.report.level.as_str(),
            r.report.out_lines,
            r.report.dynamic,
            r.report.reasons.first().cloned().unwrap_or_default()
        );
    }
    let total = files.len();
    println!(
        "\n{total} 个文件：A {a}（{:.0}%），B {b}（{:.0}%），C {c}",
        a as f64 * 100.0 / total as f64,
        b as f64 * 100.0 / total as f64
    );
    0
}

fn cmd_convert(args: &[String]) -> i32 {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        eprintln!("用法：molt convert <目录|文件> <输出目录> [--level a|b|auto]");
        return 2;
    }
    let level = args
        .iter()
        .position(|a| a == "--level")
        .and_then(|i| args.get(i + 1))
        .cloned()
        .unwrap_or_else(|| "auto".to_string());
    let src_root = Path::new(pos[0].as_str());
    let out_root = Path::new(pos[1].as_str());
    let files = py_files(src_root);
    if files.is_empty() {
        eprintln!("{}: 没有 .py 文件", src_root.display());
        return 2;
    }
    let mut reports = Vec::new();
    let (mut a, mut b, mut c) = (0usize, 0usize, 0usize);
    for f in &files {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let r = convert(&f.display().to_string(), &src);
        let rel = f.strip_prefix(src_root).unwrap_or(f);
        let out = out_root.join(rel).with_extension("krt");
        let accept = match (r.report.level, level.as_str()) {
            (Level::A, _) => true,
            (Level::B, "a") => false,
            (Level::B, _) => true,
            (Level::C, _) => false,
        };
        match r.report.level {
            Level::A => a += 1,
            Level::B => b += 1,
            Level::C => c += 1,
        }
        if accept {
            if let Some(dir) = out.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            match std::fs::write(&out, &r.text) {
                Ok(()) => println!("写出 {}（{} 级）", out.display(), r.report.level.as_str()),
                Err(e) => eprintln!("写不进去 {}：{e}", out.display()),
            }
        } else {
            println!(
                "跳过 {}（{} 级，--level {level}）",
                f.display(),
                r.report.level.as_str()
            );
        }
        reports.push(r.report);
    }
    let _ = std::fs::create_dir_all(out_root);
    let mut json = String::from("[\n");
    for (i, r) in reports.iter().enumerate() {
        json.push_str("  ");
        json.push_str(&r.json());
        if i + 1 != reports.len() {
            json.push(',');
        }
        json.push('\n');
    }
    json.push_str("]\n");
    let rp = out_root.join(".molt.json");
    if let Err(e) = std::fs::write(&rp, &json) {
        eprintln!("写不进去 {}：{e}", rp.display());
        return 2;
    }
    let total = reports.len();
    println!(
        "\n{total} 个文件：A {a}（{:.0}%），B {b}（{:.0}%），C {c}；报告 {}",
        a as f64 * 100.0 / total as f64,
        b as f64 * 100.0 / total as f64,
        rp.display()
    );
    0
}

fn cmd_diff(args: &[String]) -> i32 {
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if pos.len() < 2 {
        eprintln!("用法：molt diff <源目录|文件> <输出目录>");
        return 2;
    }
    let src_root = Path::new(pos[0].as_str());
    let out_root = Path::new(pos[1].as_str());
    let files = py_files(src_root);
    let mut n = 0usize;
    for f in &files {
        let rel = f.strip_prefix(src_root).unwrap_or(f);
        let out = out_root.join(rel).with_extension("krt");
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let py_lines = src.lines().count();
        match std::fs::read_to_string(&out) {
            Ok(krt) => {
                let r = convert(&f.display().to_string(), &src);
                println!(
                    "{}\n  级别 {}，Python {py_lines} 行 → Krait {} 行",
                    f.display(),
                    r.report.level.as_str(),
                    krt.lines().count()
                );
                for w in r.report.rewrites.iter().take(6) {
                    println!("    · {w}");
                }
                if r.report.rewrites.len() > 6 {
                    println!("    · …另 {} 处", r.report.rewrites.len() - 6);
                }
                n += 1;
            }
            Err(_) => {
                println!("{}: 输出里没有对应文件（C 级或未转换）", f.display());
            }
        }
    }
    println!("\n对比 {n} 个文件");
    0
}
