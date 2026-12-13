//! 16.1 的工程索引：打开工程即建索引。
//!
//! 索引只从语法树取符号（模块 / space / kind / interface / 函数 / 常量 / 类型别名 /
//! extern 符号 / sizeof 断言），不从源码文本里猜。写出的 `.krait-index.json` 就是
//! Antumbra Studio 补全与跳转的数据源，`kc index --check` 用它做回归。
use crate::ast::{Item, Member};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// `kc index` 子命令：为一个目录建符号索引（名字 → 文件/行/种类），供编辑器跳转。
pub fn cmd(args: &[String]) -> i32 {
    let root = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .cloned()
        .unwrap_or_else(|| String::from("."));
    let check = args.iter().any(|a| a == "--check");
    match build(&PathBuf::from(&root)) {
        Ok(json) => {
            let out = Path::new(&root).join(".krait-index.json");
            if check {
                match std::fs::read_to_string(&out) {
                    Ok(on_disk) if on_disk.replace("\r\n", "\n") == json => {
                        println!("索引与源码一致：{out:?}");
                        0
                    }
                    _ => {
                        eprintln!("索引已过期：跑 `kc index {root}` 重新生成");
                        1
                    }
                }
            } else {
                if let Err(e) = std::fs::write(&out, json.as_bytes()) {
                    eprintln!("写不了索引 {out:?}：{e}");
                    return 1;
                }
                println!("索引已写出：{out:?}");
                0
            }
        }
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// 建索引：扫目标下的 `.krt`，逐文件解析，按源文件名排序输出稳定 JSON。
pub fn build(root: &Path) -> Result<String, String> {
    let mut files: Vec<PathBuf> = Vec::new();
    collect(root, &mut files);
    files.sort();
    if files.is_empty() {
        return Err(format!("{} 下没有 .krt 文件", root.display()));
    }
    let mut body = String::new();
    for f in &files {
        let src = std::fs::read_to_string(f).map_err(|e| format!("读不出来 {}：{e}", f.display()))?;
        let src = src.replace("\r\n", "\n");
        let label = f.display().to_string();
        let lexed = crate::lex::lex(&label, &src);
        let mut p = crate::parse::Parser::new(&label, &src, lexed.toks.clone());
        let m = p.parse_module();
        if p.diags.iter().any(|d| d.sev == crate::diag::Sev::Error) {
            return Err(format!("{label} 语法有错，索引不建"));
        }
        let mut items = String::new();
        let mut n = 0usize;
        walk(&m.items, "", &mut items, &mut n);
        if !body.is_empty() {
            body.push_str(",\n");
        }
        let _ = write!(
            body,
            "    {{\"path\": {}, \"module\": {}, \"items\": [\n{}\n    ]}}",
            jstr(&label),
            jstr(&m.name),
            items
        );
    }
    Ok(format!(
        "{{\n  \"version\": 1,\n  \"lang\": \"krait\",\n  \"root\": {},\n  \"files\": [\n{}\n  ]\n}}\n",
        jstr(&root.display().to_string()),
        body
    ))
}

pub(crate) fn collect(p: &Path, out: &mut Vec<PathBuf>) {
    if p.is_file() {
        if p.extension().map(|e| e == "krt").unwrap_or(false) {
            out.push(p.to_path_buf());
        }
        return;
    }
    let Ok(rd) = std::fs::read_dir(p) else { return };
    for e in rd.flatten() {
        let path = e.path();
        if path.is_dir() {
            // 明显不是源码的目录跳过
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if name == "target" || name == ".git" {
                continue;
            }
            collect(&path, out);
        } else if path.extension().map(|e| e == "krt").unwrap_or(false) {
            out.push(path);
        }
    }
}

fn walk(items: &[Item], ns: &str, out: &mut String, n: &mut usize) {
    for it in items {
        match it {
            Item::Space { name, items, line, .. } => {
                emit(out, n, "space", name, *line, ns);
                let inner = format!("{ns}{name}.");
                walk(items, &inner, out, n);
            }
            Item::Enum { name, line, .. } => {
                emit(out, n, "enum", name, *line, ns);
            }
            // DLL 别名不是可调符号，索引里记一条 `dll_alias` 供 IDE 提示用。
            Item::DllAlias { name, path, line } => {
                emit(out, n, "dll_alias", &format!("{name} = {path}"), *line, ns);
            }
            Item::Kind { name, is_static, members, line, .. } => {
                let kind = if *is_static { "static_kind" } else { "kind" };
                emit(out, n, kind, name, *line, ns);
                let inner = format!("{ns}{name}.");
                for m in members {
                    match m {
                        Member::Field { name: fname, ty, line, .. } => {
                            emit_ty(out, n, "field", fname, *line, ns, &ty.name);
                        }
                        Member::Method(f) | Member::Ctor(f) | Member::Deinit(f) => {
                            emit_fn(out, n, f, &inner);
                        }
                    }
                }
            }
            Item::Interface { name, members, line, .. } => {
                emit(out, n, "interface", name, *line, ns);
                let inner = format!("{ns}{name}.");
                for m in members {
                    if let Member::Method(f) = m {
                        emit_fn(out, n, f, &inner);
                    }
                }
            }
            Item::Func(f) => emit_fn(out, n, f, ns),
            Item::Const { name, line, .. } => emit(out, n, "const", name, *line, ns),
            Item::Global { name, line, .. } => emit(out, n, "global", name, *line, ns),
            Item::TypeAlias { name, line, .. } => emit(out, n, "type", name, *line, ns),
            Item::Extern { space, funcs, line, .. } => {
                emit(out, n, "extern_space", space, *line, ns);
                for f in funcs {
                    emit(out, n, "extern", &format!("{space}.{}", f.name), f.line, ns);
                }
            }
            Item::SizeAssert { name, size, line } => {
                emit(
                    out,
                    n,
                    "size_assert",
                    &format!("{name}={size}"),
                    *line,
                    ns,
                );
            }
        }
    }
}

fn emit_fn(out: &mut String, n: &mut usize, f: &crate::ast::Func, ns: &str) {
    let sig: Vec<String> = f.params.iter().map(|p| p.ty.name.clone()).collect();
    let ret = f.ret.as_ref().map(|t| t.name.clone()).unwrap_or_else(|| "void".into());
    let kind = if f.attrs.iter().any(|a| a == "test") {
        "test"
    } else {
        "func"
    };
    emit(
        out,
        n,
        kind,
        &format!("{}({}) -> {ret}", f.name, sig.join(", ")),
        f.line,
        ns,
    );
}

fn emit(out: &mut String, n: &mut usize, kind: &str, name: &str, line: u32, ns: &str) {
    if *n > 0 {
        out.push_str(",\n");
    }
    let _ = write!(
        out,
        "      {{\"kind\": {}, \"name\": {}, \"space\": {}, \"line\": {line}}}",
        jstr(kind),
        jstr(name),
        jstr(ns)
    );
    *n += 1;
}

fn emit_ty(out: &mut String, n: &mut usize, kind: &str, name: &str, line: u32, ns: &str, ty: &str) {
    emit(out, n, kind, &format!("{name}: {ty}"), line, ns);
}

fn jstr(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}



/// 命令行里 `doc` / `fmt` 的入口：文件就一个，目录递归收 `.krt`。
pub fn collect_target(target: &str) -> Vec<PathBuf> {
    let p = Path::new(target);
    if p.is_file() {
        return vec![p.to_path_buf()];
    }
    let mut out = Vec::new();
    collect(p, &mut out);
    out.sort();
    out
}

