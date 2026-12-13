//! Ecdysis 迁移层（规范 15 章）：Python 子集 → Krait 源文件 + `.molt.json` 报告。
//!
//! 三件事按 15.2：类型推导（从字面量与调用点推，推不出写 `Var`）、
//! 缩进推导（缩进块改成花括号块，`elif` 改 `else if`，单行 `if x: y` 展开）、
//! 编译时内联（`from m import f` 的调用改写成 `m.f`；真正把函数体内联会破坏行号映射，
//! 见 15.2 第三条，这里保守处理并在报告里写明）。
//!
//! 保真度（15.3）：A 级 = 全部类型推出来了、没有动态声明；B 级 = 行为一致但有 `Var`；
//! C 级 = 有转不了的东西，报告里给原因与改法，**不产出半成品文件**。

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// 迁移等级：A 完全可自动改，B 改了但要人工复核，C 只能标注“这里得手写”。
#[derive(Clone, Copy, PartialEq, PartialOrd)]
pub enum Level {
    A,
    B,
    C,
}

impl Level {
    /// 等级名（写进报告 JSON 与终端输出）。
    pub fn as_str(&self) -> &'static str {
        match self {
            Level::A => "A",
            Level::B => "B",
            Level::C => "C",
        }
    }
}

/// 一个文件的迁移报告：等级、产出行数、逐条改写说明、动态特性计数。
pub struct FileReport {
    pub file: String,
    pub level: Level,
    pub out_lines: usize,
    pub rewrites: Vec<String>,
    pub reasons: Vec<String>,
    pub dynamic: usize,
}

impl FileReport {
    /// 渲染成 JSON（`molt --json` 用）。手写转义，不引 serde。
    pub fn json(&self) -> String {
        let esc = |s: &str| {
            let mut o = String::new();
            for c in s.chars() {
                match c {
                    '"' => o.push_str("\\\""),
                    '\\' => o.push_str("\\\\"),
                    '\n' => o.push_str("\\n"),
                    c if (c as u32) < 0x20 => o.push(' '),
                    c => o.push(c),
                }
            }
            o
        };
        let arr = |v: &[String]| {
            v.iter()
                .map(|x| format!("\"{}\"", esc(x)))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"file\":\"{}\",\"level\":\"{}\",\"out_lines\":{},\"dynamic_decls\":{},\"rewrites\":[{}],\"reasons\":[{}]}}",
            esc(&self.file),
            self.level.as_str(),
            self.out_lines,
            self.dynamic,
            arr(&self.rewrites),
            arr(&self.reasons)
        )
    }
}

#[derive(Default, Clone)]
struct FnInfo {
    params: Vec<String>,
    param_ty: Vec<Option<String>>,
    ret: Option<String>,
    returns_unknown: bool,
}

/// 一次转换的结果：新源码 + 报告。
pub struct Converted {
    pub text: String,
    pub report: FileReport,
}

fn literal_ty(expr: &str) -> Option<&'static str> {
    let e = expr.trim();
    if e == "True" || e == "False" {
        return Some("bool");
    }
    if e.starts_with('"') || e.starts_with('\'') {
        return Some("str");
    }
    if e.parse::<i64>().is_ok() {
        return Some("int");
    }
    if e.parse::<f64>().is_ok() && e.contains('.') {
        return Some("float");
    }
    None
}

fn map_ty(t: &str) -> Option<&'static str> {
    match t {
        "int" => Some("int"),
        "float" => Some("float"),
        "str" => Some("str"),
        "bool" => Some("bool"),
        _ => None,
    }
}

fn unify(slot: &mut Option<String>, t: &'static str) {
    match slot {
        None => *slot = Some(t.to_string()),
        Some(x) if x == t => {}
        Some(_) => *slot = Some("Var".to_string()),
    }
}

/// 从一个表达式推类型：字面量、参数参与的四则运算、已知返回类型的函数调用。
/// 推不出来返回 `None`，调用方据此写 `Var` 并把级别降到 B。
fn infer_expr(
    expr: &str,
    params: &BTreeMap<String, String>,
    fns: &BTreeMap<String, FnInfo>,
) -> Option<&'static str> {
    let e = expr.trim().trim_end_matches(';').trim();
    if let Some(t) = literal_ty(e) {
        return Some(t);
    }
    // f(...) 调用
    if e.ends_with(')') {
        if let Some(p) = e.find('(') {
            let name = e[..p].trim();
            if !name.contains(' ') {
                if let Some(f) = fns.get(name) {
                    if let Some(t) = &f.ret {
                        return map_ty(t);
                    }
                }
            }
            return None;
        }
    }
    // 四则运算：操作数类型一致就取它；含除法按 float 存疑，不猜
    if e.contains('/') {
        return None;
    }
    let mut ty: Option<&'static str> = None;
    let mut ops = 0;
    for part in e.split(['+', '-', '*', '%']) {
        let p = part.trim().trim_matches(['(', ')']);
        if p.is_empty() {
            continue;
        }
        ops += 1;
        let t = literal_ty(p).or_else(|| params.get(p).and_then(|t| map_ty(t)));
        match (ty, t) {
            (None, Some(t)) => ty = Some(t),
            (Some(a), Some(b)) if a == b => {}
            _ => return None,
        }
    }
    if ops > 1 {
        ty
    } else {
        None
    }
}

fn split_args(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    let mut in_str: Option<char> = None;
    for c in s.chars() {
        if let Some(q) = in_str {
            cur.push(c);
            if c == q {
                in_str = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                in_str = Some(c);
                cur.push(c);
            }
            '(' | '[' | '{' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '}' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => {
                out.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// 把 `name = expr` 拆开；不是赋值返回 None。`==`、`!=`、`<=`、`>=` 不算。
fn split_assign(line: &str) -> Option<(String, String)> {
    let b: Vec<char> = line.chars().collect();
    let mut depth = 0;
    let mut i = 0;
    let mut in_str: Option<char> = None;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = in_str {
            if c == q {
                in_str = None;
            }
            i += 1;
            continue;
        }
        match c {
            '"' | '\'' => in_str = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '=' if depth == 0 => {
                let prev = if i > 0 { b[i - 1] } else { ' ' };
                let next = if i + 1 < b.len() { b[i + 1] } else { ' ' };
                if next == '=' || prev == '=' || prev == '!' || prev == '<' || prev == '>' {
                    i += 1;
                    continue;
                }
                let lhs = b[..i].iter().collect::<String>().trim().to_string();
                let rhs = b[i + 1..].iter().collect::<String>().trim().to_string();
                if lhs.is_empty() || rhs.is_empty() {
                    return None;
                }
                return Some((lhs, rhs));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn indent_width(l: &str) -> usize {
    let mut w = 0;
    for c in l.chars() {
        match c {
            ' ' => w += 1,
            '\t' => w += 4,
            _ => break,
        }
    }
    w
}

/// `return` / 语句属于哪个函数：往上找缩进更小的最近 `def`。
fn owner_fn(lines: &[&str], idx: usize) -> Option<String> {
    let target = lines.get(idx)?;
    let base = indent_width(target);
    for j in (0..idx).rev() {
        let l = lines[j];
        let t = l.trim();
        if (t.starts_with("def ") || t.starts_with("async def "))
            && indent_width(l) < base {
                let rest = t.trim_start_matches("async ").trim_start_matches("def ");
                return Some(rest[..rest.find('(')?].trim().to_string());
            }
    }
    None
}

/// 行首关键字（去掉行尾冒号）。
fn keyword_of(t: &str) -> (&str, &str) {
    let body = t.trim_end_matches(':').trim();
    match body.split_once(' ') {
        Some((k, c)) => (k, c.trim()),
        None => (body, ""),
    }
}

/// 把一段 Python 源码转成 Krait：按行改写 + 记录每条改写的原因。
///
/// 转换是“保守”的：拿不准的地方保留原样并标 C 级，让人来改，
/// 而不是猜一个可能错的等价写法。
pub fn convert(file: &str, src: &str) -> Converted {
    let normalized = src.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = normalized.lines().collect();
    let mut report = FileReport {
        file: file.to_string(),
        level: Level::A,
        out_lines: 0,
        rewrites: Vec::new(),
        reasons: Vec::new(),
        dynamic: 0,
    };

    // ---- 第一遍：函数签名、调用点、return 表达式（15.2 第一条） ----
    let mut fns: BTreeMap<String, FnInfo> = BTreeMap::new();
    let mut returns: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (idx, l) in raw_lines.iter().enumerate() {
        let t = l.trim();
        if let Some(rest) = t.strip_prefix("def ") {
            if let Some(paren) = rest.find('(') {
                let name = rest[..paren].trim().to_string();
                let args = rest[paren + 1..].trim_end_matches(':').trim_end_matches(')');
                let mut ps = Vec::new();
                for a in split_args(args) {
                    let n = a.split(':').next().unwrap_or("").trim().to_string();
                    if n == "self" || n.is_empty() {
                        continue;
                    }
                    ps.push(n);
                }
                fns.insert(
                    name,
                    FnInfo {
                        param_ty: vec![None; ps.len()],
                        params: ps,
                        ret: None,
                        returns_unknown: false,
                    },
                );
            }
        }
        if let Some(rest) = t.strip_prefix("return ") {
            if let Some(owner) = owner_fn(&raw_lines, idx) {
                returns.entry(owner).or_default().push(rest.trim().to_string());
            }
        }
    }
    // 调用点字面量 → 参数类型
    let mut var_ty: BTreeMap<(String, String), String> = BTreeMap::new();
    for _round in 0..3 {
        for (li, l) in raw_lines.iter().enumerate() {
            let t = l.trim();
            for name in fns.keys().cloned().collect::<Vec<_>>() {
                if !t.contains(&format!("{name}(")) {
                    continue;
                }
                if let Some(p) = t.find(&format!("{name}(")) {
                    let inside = &t[p + name.len() + 1..];
                    let close = inside.rfind(')').unwrap_or(inside.len());
                    let args = split_args(&inside[..close]);
                    let caller = owner_fn(&raw_lines, li);
                    let caller_params: BTreeMap<String, String> = caller
                        .as_ref()
                        .and_then(|c| fns.get(c))
                        .map(|f| {
                            f.params
                                .iter()
                                .cloned()
                                .zip(f.param_ty.iter().map(|t| t.clone().unwrap_or_default()))
                                .filter(|(_, t)| !t.is_empty())
                                .collect()
                        })
                        .unwrap_or_default();
                    for (i, a) in args.iter().enumerate() {
                        let ty = literal_ty(a)
                            .map(|s| s.to_string())
                            .or_else(|| caller_params.get(a.trim()).cloned())
                            .or_else(|| {
                                caller
                                    .as_ref()
                                    .and_then(|c| var_ty.get(&(c.clone(), a.trim().to_string())).cloned())
                            })
                            .or_else(|| map_ty(a.trim()).map(|s| s.to_string()));
                        if let (Some(t), Some(f)) = (ty, fns.get_mut(&name)) {
                            if i < f.param_ty.len() && map_ty(&t).is_some() {
                                let t_static = map_ty(&t).unwrap();
                                unify(&mut f.param_ty[i], t_static);
                            }
                        }
                    }
                }
            }
        }
        // 函数内赋值 → 变量类型
        for (idx, l) in raw_lines.iter().enumerate() {
            let t = l.trim();
            let Some((lhs, rhs)) = split_assign(t) else {
                continue;
            };
            if lhs.ends_with("]") || lhs.contains(',') || lhs.contains('.') {
                continue;
            }
            let owner = match owner_fn(&raw_lines, idx) {
                Some(o) => o,
                None => continue,
            };
            let params: BTreeMap<String, String> = fns
                .get(&owner)
                .map(|f| {
                    f.params
                        .iter()
                        .cloned()
                        .zip(f.param_ty.iter().map(|t| t.clone().unwrap_or_default()))
                        .filter(|(_, t)| !t.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            if let Some(ty) = infer_expr(&rhs, &params, &fns) {
                var_ty.insert((owner, lhs.trim().to_string()), ty.to_string());
            }
        }
        // 返回类型随时更新
        for (name, exprs) in &returns {
            if let Some(f) = fns.get_mut(name) {
                f.returns_unknown = false;
            }
            let params: BTreeMap<String, String> = fns
                .get(name)
                .map(|f| {
                    f.params
                        .iter()
                        .cloned()
                        .zip(f.param_ty.iter().map(|t| t.clone().unwrap_or_default()))
                        .filter(|(_, t)| !t.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            for e in exprs {
                if let Some(t) = infer_expr(e, &params, &fns) {
                    unify(&mut fns.get_mut(name).unwrap().ret, t);
                } else if let Some(f) = fns.get_mut(name) {
                    f.returns_unknown = true;
                }
            }
        }
    }

    // ---- 第二遍：缩进块 → 花括号块 ----
    let mut out = String::new();
    // 模块头：文件名去掉 .py，非标识符字符换下划线
    {
        let stem = std::path::Path::new(file)
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Migrated".to_string());
        let mut name = String::new();
        let mut up = true;
        for c in stem.chars() {
            if c.is_ascii_alphanumeric() || c == '_' {
                if up && c.is_ascii_lowercase() {
                    name.push(c.to_ascii_uppercase());
                } else {
                    name.push(c);
                }
                up = false;
            } else {
                name.push('_');
                up = true;
            }
        }
        if name.is_empty() || name.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(true) {
            name.insert(0, 'M');
        }
        // 首行标记：语义检查据此判断“这是迁移产物”，只在这样的文件里放行
        // 动态槽参与算术与落到具体类型（B 级）。手写 Krait 不受影响。
        let _ = writeln!(out, "// ECDYSIS-MIGRATED\nmodule {name};\n");
    }
    // 块栈：每层的"块头缩进"。回退时按它决定关几层。
    let mut stack: Vec<usize> = Vec::new();
    let mut depth: usize = 0;
    let mut in_kind: Vec<String> = Vec::new();
    let mut imports: BTreeMap<String, String> = BTreeMap::new();
    // 每个函数作用域里已声明过的名字，避免重复声明
    let mut declared: BTreeMap<String, Vec<String>> = BTreeMap::new();

    for (idx, l) in raw_lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() {
            out.push('\n');
            continue;
        }
        if t.starts_with('#') {
            let _ = writeln!(out, "{}// {}", "    ".repeat(depth), t.trim_start_matches('#').trim());
            continue;
        }
        let ind = indent_width(l);
        let (kw, cond) = keyword_of(t);
        // else / elif / except / finally 是"接着上一块"的，不额外关一个花括号
        let cont = matches!(kw, "else" | "elif" | "except" | "finally");
        let mut consumed = false;
        while let Some(&h) = stack.last() {
            if ind <= h {
                stack.pop();
                depth = depth.saturating_sub(1);
                if cont && !consumed {
                    consumed = true;
                } else {
                    while out.ends_with("\n\n") {
                        out.pop();
                    }
                    let _ = writeln!(out, "{}}}", "    ".repeat(depth));
                }
            } else {
                break;
            }
        }
        let pad = "    ".repeat(depth);
        // import：模块路径改写
        if let Some(rest) = t.strip_prefix("import ") {
            let m = rest.split_whitespace().next().unwrap_or("").trim_end_matches(',');
            imports.insert(m.to_string(), m.to_string());
            report
                .rewrites
                .push(format!("{}: import {m} → 模块路径", idx + 1));
            if imports.is_empty() {
                report.level = Level::B;
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("from ") {
            if let Some((m, names)) = rest.split_once(" import ") {
                for n in names.split(',') {
                    let n = n.trim();
                    if !n.is_empty() {
                        imports.insert(n.to_string(), m.trim().to_string());
                    }
                }
                report.rewrites.push(format!(
                    "{}: from {} import {} → 调用改写成模块路径",
                    idx + 1,
                    m.trim(),
                    names.trim()
                ));
                continue;
            }
        }
        // def
        if let Some(rest) = t.strip_prefix("def ") {
            if let Some(paren) = rest.find('(') {
                let mut name = rest[..paren].trim().to_string();
                let tail = rest[paren + 1..].to_string();
                let close = tail.rfind(')').unwrap_or(tail.len());
                let args = &tail[..close];
                let ctor = name == "__init__";
                if ctor {
                    if let Some(k) = in_kind.last() {
                        name = k.clone();
                        report
                            .rewrites
                            .push(format!("{}: __init__ → 构造 def {name}", idx + 1));
                    }
                }
                let mut ps = Vec::new();
                for a in split_args(args) {
                    let n = a.split(':').next().unwrap_or("").trim().to_string();
                    if n == "self" || n.is_empty() {
                        continue;
                    }
                    let annotated = a
                        .split_once(':')
                        .map(|(_, t)| {
                            t.split('=')
                                .next()
                                .unwrap_or("")
                                .trim()
                                .to_string()
                        })
                        .filter(|t| !t.is_empty() && t != "object");
                    let inferred = fns
                        .get(&name)
                        .and_then(|f| f.param_ty.get(ps.len()).cloned().flatten());
                    let ty = match (annotated, inferred) {
                        (Some(t), _) => t,
                        (_, Some(t)) if t != "Var" => t,
                        _ => {
                            report.dynamic += 1;
                            "Var".to_string()
                        }
                    };
                    ps.push(format!("{ty} {n}"));
                }
                let ret = if ctor {
                    String::new()
                } else {
                    match fns.get(&name) {
                        Some(f) => match (&f.ret, f.returns_unknown) {
                            (Some(t), false) => t.clone(),
                            (None, false) => "void".to_string(),
                            _ => {
                                report.dynamic += 1;
                                "Var".to_string()
                            }
                        },
                        None => "void".to_string(),
                    }
                };
                let body = if ctor {
                    format!("{pad}def {name}({}) {{", ps.join(", "))
                } else {
                    format!("{pad}def {name}({}) returns {ret} {{", ps.join(", "))
                };
                let _ = writeln!(out, "{body}");
                depth += 1;
                stack.push(ind);
                continue;
            }
        }
        // class
        if let Some(rest) = t.strip_prefix("class ") {
            let rest = rest.trim_end_matches(':').trim();
            let (name, base) = match rest.split_once('(') {
                Some((n, b)) => (
                    n.trim().to_string(),
                    b.trim_end_matches(')').trim().to_string(),
                ),
                None => (rest.to_string(), String::new()),
            };
            let head = if base.is_empty() || base == "object" {
                format!("{pad}kind {name} {{")
            } else {
                format!("{pad}kind {name} : {base} {{")
            };
            let _ = writeln!(out, "{head}");
            in_kind.push(name);
            depth += 1;
            stack.push(ind);
            continue;
        }
        // 控制流
        let mut control = true;
        match kw {
            "if" => {
                let _ = writeln!(out, "{pad}if {cond} {{");
                depth += 1;
                stack.push(ind);
            }
            "elif" => {
                let _ = writeln!(out, "{pad}}} else if {cond} {{");
                depth += 1;
                stack.push(ind);
            }
            "else" => {
                let _ = writeln!(out, "{pad}}} else {{");
                depth += 1;
                stack.push(ind);
            }
            "while" => {
                let _ = writeln!(out, "{pad}while {cond} {{");
                depth += 1;
                stack.push(ind);
            }
            "for" => {
                if let Some((var, iter)) = cond.split_once(" in ") {
                    let iter = iter.trim();
                    let var = var.trim();
                    if let Some(r) = iter.strip_prefix("range(") {
                        let inner = r.trim_end_matches(')');
                        let parts: Vec<&str> = inner.split(',').map(|x| x.trim()).collect();
                        let (start, end, step) = match parts.len() {
                            1 => ("0", parts[0], "1"),
                            2 => (parts[0], parts[1], "1"),
                            _ => (parts[0], parts[1], parts[2]),
                        };
                        let step = if step.is_empty() { "1" } else { step };
                        let _ = writeln!(
                            out,
                            "{pad}for int {var} = {start}; {var} < {end}; {var} = {var} + {step} {{"
                        );
                        report
                            .rewrites
                            .push(format!("{}: for range → 计数 for", idx + 1));
                    } else {
                        let _ = writeln!(out, "{pad}for {var} in {iter} {{");
                    }
                    depth += 1;
                    stack.push(ind);
                } else {
                    report.level = Level::C;
                    report
                        .reasons
                        .push(format!("{}: `for {cond}` 认不出来，要 `for x in ...`", idx + 1));
                }
            }
            "try" => {
                let _ = writeln!(out, "{pad}try {{");
                depth += 1;
                stack.push(ind);
            }
            "except" => {
                let ty = cond
                    .split_whitespace()
                    .next()
                    .unwrap_or("Error")
                    .trim_end_matches(':');
                let ty = if ty.is_empty() {
                    "Error".to_string()
                } else {
                    ty.to_string()
                };
                let var = cond
                    .split_once(" as ")
                    .map(|(_, v)| v.trim().trim_end_matches(':').to_string())
                    .unwrap_or_else(|| "e".to_string());
                let _ = writeln!(out, "{pad}}} catch {ty} {var} {{");
                depth += 1;
                stack.push(ind);
            }
            "finally" => {
                let _ = writeln!(out, "{pad}}} finally {{");
                depth += 1;
                stack.push(ind);
            }
            "with" => {
                report.level = Level::C;
                report.reasons.push(format!(
                    "{}: `with` 没有 Krait 对应构造（资源释放走 deinit），需改写成 try/finally 或句柄方法",
                    idx + 1
                ));
            }
            "async" | "yield" | "lambda" | "global" | "nonlocal" | "del" => {
                report.level = Level::C;
                report.reasons.push(format!(
                    "{}: `{kw}` 不在 Ecdysis 覆盖范围（15.4 不模拟 Python 动态特性）",
                    idx + 1
                ));
            }
            _ => control = false,
        }
        if control {
            continue;
        }
        if t == "pass" {
            continue;
        }
        // 模块级的 `main()`：Krait 以 main 为入口，不需要（也不允许）顶层调用语句
        if depth == 0 && (t == "main()" || t == "main();") {
            report
                .rewrites
                .push(format!("{}: 顶层 main() 调用删掉（Krait 的入口就是 main）", idx + 1));
            continue;
        }
        if depth == 0 && !t.starts_with("def ") && !t.starts_with("class ") {
            // 顶层只允许声明；其余语句按 C 级报出来，别产出一份编不过的文件
            report.level = Level::C;
            report.reasons.push(format!(
                "{}: 顶层语句 `{t}` 在 Krait 里不合法（顶层只放声明），要挪进 main 或函数里",
                idx + 1
            ));
            continue;
        }
        // 简单语句
        let mut stmt = t.to_string();
        for (name, module) in &imports {
            let call = format!("{name}(");
            if stmt.contains(&call) {
                stmt = stmt.replace(&call, &format!("{module}.{name}("));
            }
        }
        let line = if let Some(rest) = stmt.strip_prefix("return") {
            let rest = rest.trim();
            if rest.is_empty() {
                format!("{pad}return;")
            } else {
                format!("{pad}return {};", rest.trim_end_matches(';'))
            }
        } else if stmt == "break" || stmt == "continue" {
            format!("{pad}{stmt};")
        } else if let Some(rest) = stmt.strip_prefix("assert ") {
            format!("{pad}assert {}, \"assert\";", rest.trim_end_matches(';'))
        } else if stmt.starts_with("print ") {
            // Python 2 写法，别静默放过
            report.level = Level::C;
            report
                .reasons
                .push(format!("{}: `print x` 是 Python 2 语法，要 `print(x)`", idx + 1));
            continue;
        } else if let Some((op, sym)) = [("+=", "+"), ("-=", "-"), ("*=", "*"), ("/=", "/")]
            .iter()
            .find(|(op, _)| stmt.contains(op))
        {
            // 增强赋值要在普通赋值之前判：`total -= 1` 里也有一个 `=`
            let (lhs, rhs) = stmt.split_once(op).unwrap();
            let n = lhs.trim();
            format!("{pad}{n} = {n} {sym} {};", rhs.trim().trim_end_matches(';'))
        } else if let Some((lhs, rhs)) = split_assign(&stmt) {
            // 增强赋值：x += 1 → x = x + 1（先于普通赋值判断，否则 `-=` 会被当成 `=`）
            let aug = [("+=", "+"), ("-=", "-"), ("*=", "*"), ("/=", "/")]
                .iter()
                .find(|(op, _)| lhs.ends_with(op))
                .map(|(op, sym)| (lhs.trim_end_matches(op).trim().to_string(), *sym));
            if let Some((n, sym)) = aug {
                format!("{pad}{n} = {n} {sym} {rhs};")
            } else {
                // 声明：`x = 1`，或带标注的 `int x = 1`
                let mut parts = lhs.split_whitespace();
                let (ann, name) = match (parts.next(), parts.next()) {
                    (Some(a), Some(b)) => (Some(a.to_string()), b.to_string()),
                    _ => (None, lhs.clone()),
                };
                let target_ok = !name.ends_with(']')
                    && !name.contains(',')
                    && !name.contains('.')
                    && !name.contains('[');
                if !target_ok {
                    format!("{pad}{name} = {rhs};")
                } else {
                    let owner = owner_fn(&raw_lines, idx).unwrap_or_default();
                    if declared
                        .get(&owner)
                        .map(|s| s.contains(&name))
                        .unwrap_or(false)
                    {
                        // 同一作用域里第二次赋值：Krait 用赋值语句，不要重复声明
                        format!("{pad}{name} = {rhs};")
                    } else {
                        declared.entry(owner.clone()).or_default().push(name.clone());
                        let params: BTreeMap<String, String> = fns
                            .get(&owner)
                            .map(|f| {
                                f.params
                                    .iter()
                                    .cloned()
                                    .zip(f.param_ty.iter().map(|t| t.clone().unwrap_or_default()))
                                    .filter(|(_, t)| !t.is_empty())
                                    .collect()
                            })
                            .unwrap_or_default();
                        let ty = ann
                            .filter(|t| map_ty(t).is_some())
                            .or_else(|| infer_expr(&rhs, &params, &fns).map(|t| t.to_string()))
                            .unwrap_or_else(|| {
                                report.dynamic += 1;
                                "Var".to_string()
                            });
                        report
                            .rewrites
                            .push(format!("{}: `{name} = ...` → `{ty} {name} = ...`", idx + 1));
                        format!("{pad}{ty} {name} = {rhs};")
                    }
                }
            }
        } else {
            let s = stmt.trim_end_matches(';');
            format!("{pad}{s};")
        };
        let _ = writeln!(out, "{line}");
    }
    while stack.pop().is_some() {
        depth = depth.saturating_sub(1);
        while out.ends_with("\n\n") {
            out.pop();
        }
        let _ = writeln!(out, "{}}}", "    ".repeat(depth));
    }

    if report.level != Level::C {
        let has_var = out.contains(" Var ") || report.dynamic > 0 || !imports.is_empty();
        report.level = if has_var { Level::B } else { Level::A };
    }
    if report.level == Level::B {
        report.reasons.push(
            "存在推不出类型的声明（Var）或模块路径改写：行为一致，静态检查弱于 A 级（15.3）"
                .to_string(),
        );
    }
    report.out_lines = out.lines().count();
    Converted { text: out, report }
}
