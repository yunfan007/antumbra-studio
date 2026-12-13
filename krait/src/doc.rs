//! 文档生成（规范 16.2 `kc doc`）。
//!
//! 从源码抽 API 面：模块、space、kind/interface 的成员、顶层函数与常量，
//! 每个声明带上签名与紧邻其上的 `///` 文档注释。输出一份 Markdown。
//!
//! 为什么按行扫而不是走 AST：AST 不保留注释（`///` 在词法层只留位置），
//! 而文档的价值一半在注释。行扫描只认"行首形态"，与解析器口径一致
//! （花括号块、缩进块都按层数记），不重新实现文法。

use std::fmt::Write as _;

struct Section {
    title: String,
    lead: Vec<String>,
    members: Vec<String>,
}

/// 从源码生成文档（`kc doc`）。按 space/kind 分层出小节，成员列表带签名。
///
/// 直接读源码而不是读字节码：文档要能写“为什么”，而字节码里只剩“是什么”。
pub fn render(origin: &str, file: &str, src: &str) -> String {
    let mut module = String::new();
    let mut sections: Vec<Section> = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut top = Section {
        title: "顶层".to_string(),
        lead: Vec::new(),
        members: Vec::new(),
    };
    let mut pending: Vec<String> = Vec::new();
    let mut open_section: Option<usize> = None;
    // 函数体里也有花括号与分号，按行扫的话 `return x * 2;` 会被当成字段/声明。
    // 记一个"还在体里"的深度，体里的行只数括号、不产出文档。
    let mut body_depth: i32 = 0;

    for raw in src.lines() {
        let t = raw.trim();
        if body_depth > 0 {
            body_depth += t.matches('{').count() as i32 - t.matches('}').count() as i32;
            if body_depth < 0 {
                body_depth = 0;
            }
            continue;
        }
        if t.is_empty() {
            pending.clear();
            continue;
        }
        if let Some(rest) = t.strip_prefix("///") {
            pending.push(rest.trim().to_string());
            continue;
        }
        if t.starts_with('#') || t.starts_with("//") || t.starts_with("/*") {
            continue;
        }
        if t == "}" {
            pending.clear();
            if stack.pop().is_some() {
                open_section = stack.last().copied();
                if open_section.is_none() && stack.is_empty() {
                    // 回到顶层
                }
            }
            continue;
        }
        if let Some(rest) = t.strip_prefix("module ") {
            module = rest.trim_end_matches(';').trim().to_string();
            continue;
        }
        let opens = t.ends_with('{') || (t.ends_with(':') && looks_header(t));
        // 容器声明
        if let Some((kw, title)) = container_of(t) {
            let idx = sections.len();
            sections.push(Section {
                title,
                lead: std::mem::take(&mut pending),
                members: Vec::new(),
            });
            let _ = kw;
            if opens {
                stack.push(idx);
                open_section = Some(idx);
            }
            continue;
        }
        let head = t.trim_end_matches('{').trim();
        let is_decl = head.starts_with("def ")
            || head.starts_with("async def ")
            || head.starts_with("pub def ")
            || head.starts_with("pub async def ")
            || head.starts_with("const ")
            || head.starts_with("type ")
            || head.starts_with("deinit")
            || head.starts_with("extern ")
            || head.starts_with("@test")
            || looks_like_field(head, open_section.is_some(), opens);
        if !is_decl {
            pending.clear();
            continue;
        }
        let mut body = String::new();
        if !pending.is_empty() {
            let _ = writeln!(body, "{}\n", pending.join(" "));
        }
        let _ = write!(body, "```krait\n{}\n```\n", head);
        pending.clear();
        // 函数体的开头：这一行之后就只在体里数括号了
        if is_function_decl(head) {
            let opens = t.matches('{').count() as i32 - t.matches('}').count() as i32;
            if opens > 0 {
                body_depth = opens;
            }
        }
        match open_section {
            Some(i) => sections[i].members.push(body),
            None => top.members.push(body),
        }
    }

    let mut s = String::new();
    let name = if module.is_empty() { file.to_string() } else { module };
    let _ = writeln!(s, "# {name} 的 API\n");
    let _ = writeln!(s, "> 由 `kc doc` 从 `{origin}` 生成，改代码不要改这份文档。\n");
    if !top.members.is_empty() {
        let _ = writeln!(s, "## 模块级\n");
        for m in &top.members {
            s.push_str(m);
            s.push('\n');
        }
    }
    for sec in &sections {
        let _ = writeln!(s, "## {}\n", sec.title);
        for l in &sec.lead {
            let _ = writeln!(s, "{l}");
        }
        if !sec.lead.is_empty() {
            s.push('\n');
        }
        for m in &sec.members {
            s.push_str(m);
            s.push('\n');
        }
    }
    s
}

/// `def f(...) {` 这类要开函数体的行。函数体里的语句不进文档，见 render 里的 body_depth。
fn is_function_decl(head: &str) -> bool {
    let h = head.trim_start_matches("pub ").trim_start_matches("async ");
    h.starts_with("def ") || h.starts_with("deinit") || h.starts_with("init ")
}

/// `space Foo {` / `kind Foo : Bar {` / `interface Baz {`
fn container_of(t: &str) -> Option<(&'static str, String)> {
    // extern "c" space Kernel32 { —— 外部符号表也是文档的一部分
    if t.starts_with("extern ") {
        if let Some(i) = t.find(" space ") {
            let name = ident_of(&t[i + 7..]);
            if !name.is_empty() {
                return Some(("extern", format!("extern space {name}")));
            }
        }
    }
    for (kw, name_kw) in [
        ("space ", "space"),
        ("abstract kind ", "kind"),
        ("static kind ", "kind"),
        ("kind ", "kind"),
        ("interface ", "interface"),
    ] {
        if let Some(rest) = t.strip_prefix(kw) {
            let name = ident_of(rest);
            if name.is_empty() {
                continue;
            }
            let suffix = if kw.contains("interface") { "interface" } else { name_kw };
            return Some((suffix, format!("{suffix} {name}")));
        }
    }
    None
}

fn looks_header(t: &str) -> bool {
    const HEADS: &[&str] = &[
        "def", "if", "elif", "else", "while", "for", "space", "kind", "interface", "try", "catch",
        "finally", "with", "group", "match", "extern", "abstract", "static",
    ];
    t.split_whitespace()
        .next()
        .map(|w| HEADS.contains(&w))
        .unwrap_or(false)
}

/// `kind Foo : Base {` → `Foo`
fn ident_of(rest: &str) -> String {
    let mut out = String::new();
    for c in rest.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            out.push(c);
        } else {
            break;
        }
    }
    out
}

/// 字段行：`pub int count = 0;` 这种"类型 + 名字"，又不是调用或赋值。
fn looks_like_field(t: &str, in_type: bool, opens: bool) -> bool {
    if !in_type || opens {
        return false;
    }
    let t = t.trim_start_matches("pub ").trim();
    let mut it = t.split_whitespace();
    let (Some(ty), Some(name)) = (it.next(), it.next()) else {
        return false;
    };
    let ty_ok = ty.chars().next().map(|c| c.is_alphabetic()).unwrap_or(false)
        && !t.contains('(')
        && (t.ends_with(';') || t.contains(" = "));
    let name_ok = name
        .chars()
        .next()
        .map(|c| c.is_ascii_alphabetic())
        .unwrap_or(false);
    ty_ok && name_ok
}

/// 按 `## ` 小节归并：同名小节的正文按出现顺序接在一起，标题只留一次。
fn merge_sections(text: &str) -> String {
    let mut head = String::new();
    let mut order: Vec<String> = Vec::new();
    let mut bodies: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut cur: Option<String> = None;
    let mut buf = String::new();
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("## ") {
            if let Some(prev) = cur.take() {
                bodies.entry(prev).or_default().push_str(&buf);
                buf.clear();
            }
            let title = title.to_string();
            if !bodies.contains_key(&title) {
                order.push(title.clone());
                bodies.insert(title.clone(), String::new());
            }
            cur = Some(title);
            continue;
        }
        match &cur {
            Some(_) => {
                buf.push_str(line);
                buf.push('\n');
            }
            None => {
                head.push_str(line);
                head.push('\n');
            }
        }
    }
    if let Some(prev) = cur.take() {
        bodies.entry(prev).or_default().push_str(&buf);
    }
    let mut out = head;
    for title in order {
        out.push_str(&format!("## {title}\n"));
        let body = bodies.remove(&title).unwrap_or_default();
        // 小节的空行交给原样正文，这里不再补
        out.push_str(body.trim_start_matches('\n'));
    }
    // 归并后夹在中间的连续空行会越积越多，收成一条
    while out.contains("\n\n\n") {
        out = out.replace("\n\n\n", "\n\n");
    }
    out
}

/// `kc doc` 子命令：把文件或目录渲染成 Markdown 写到 stdout 或指定目录。
pub fn cmd(args: &[String]) -> i32 {
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        eprintln!("用法：kc doc <文件|目录|.kproj> [-o 输出.md]");
        return 2;
    };
    let out = args
        .iter()
        .position(|a| a == "-o")
        .and_then(|i| args.get(i + 1))
        .map(|s| s.to_string())
        .unwrap_or_else(|| "docs/API.md".to_string());
    let files = crate::index::collect_target(target);
    if files.is_empty() {
        eprintln!("{target}: 没有 .krt 文件");
        return 2;
    }
    let mut merged = String::new();
    for (i, f) in files.iter().enumerate() {
        let Ok(src) = std::fs::read_to_string(f) else {
            continue;
        };
        let one = render(target, &f.display().to_string(), &src);
        if i == 0 {
            merged.push_str(&one);
        } else {
            let body = match one.find("\n## ") {
                Some(j) => &one[j + 1..],
                None => "",
            };
            merged.push_str(body);
        }
    }
    // 一个工程的几个文件常常写在同一个 space 里：同名小节要并成一段，
    // 不然文档里会出现五个 `## space A.B`，每个下面一行签名。
    let merged = merge_sections(&merged);
    let path = std::path::Path::new(&out);
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    match std::fs::write(path, &merged) {
        Ok(()) => {
            println!(
                "已生成 {out}（{} 个源文件，{} 字节）",
                files.len(),
                merged.len()
            );
            0
        }
        Err(e) => {
            eprintln!("写不进去 {out}：{e}");
            2
        }
    }
}


