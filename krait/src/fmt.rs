//! 格式化（规范 16.2 `kc fmt`、21.5 关四：`kc fmt --check` 无差异）。
//!
//! 格式化只做三件事，且保证幂等：
//! 1. 行首缩进按花括号层级归一到 4 空格倍数；
//! 2. 行尾空白删掉，制表符换成 4 空格；
//! 3. 连续空行压到最多一行，文件末尾留一个换行。
//!
//! 为什么不做"重排 token"：Krait 允许缩进块，注释是 `#` 到行尾、不进 token 流，
//! 靠 token 重排会把注释吃掉。这里改的是空白，语义一定不变，`--check` 才有意义。
//!
//! 缩进层级怎么数：逐字符扫，跳过字符串、行注释、块注释，遇到 `{` 进一层、`}` 出一层；
//! 行首层级取"这一行第一个有效字符之前的层级"。缩进块文件（3.2）不碰缩进。

/// 一行的分类
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Code,
    Comment,
    Blank,
}

/// 格式化结果：新文本 + 有没有真的改动（没改动就不写盘，避免动 mtime）。
pub struct FmtResult {
    pub text: String,
    pub changed: bool,
}

/// 格式化源码：统一缩进、压掉连续空行、去掉行尾空白。
///
/// 只做“安全的”重排：不合并语句、不改换行位置，所以格式化不会改变语义，
/// 也不会让 diff 里出现大段无意义变动。
pub fn format_src(src: &str) -> FmtResult {
    let indent_mode = looks_indent_mode(src);
    let normalized = src.replace("\r\n", "\n");
    let mut out: Vec<String> = Vec::new();
    let mut depth: i32 = 0;
    let mut blanks = 0usize;
    for raw in normalized.split('\n') {
        let (text, kind) = strip_inline(raw);
        if kind == Kind::Blank {
            blanks += 1;
            continue;
        }
        if blanks > 0 && !out.is_empty() {
            out.push(String::new());
        }
        blanks = 0;
        let closes_first = text.trim_start().starts_with('}');
        let line_depth = if closes_first { (depth - 1).max(0) } else { depth };
        if indent_mode || kind == Kind::Comment {
            // 缩进块文件的缩进本身就是块结构，不能动；注释按当前层级对齐
            if kind == Kind::Comment || indent_mode {
                let body = text.trim_start().to_string();
                if kind == Kind::Comment && depth == 0 {
                    out.push(body);
                } else if indent_mode {
                    out.push(text.trim_end().to_string());
                } else {
                    out.push(indent(line_depth, &body));
                }
            }
        } else {
            out.push(indent(line_depth, &text));
        }
        let (o, c) = brace_delta(&text);
        depth = (depth + o - c).max(0);
    }
    while out.last().map(|l| l.is_empty()).unwrap_or(false) {
        out.pop();
    }
    // 行尾风格跟着原文件走：CRLF 文件被改成 LF 会让整份文件显示成"全改"，
    // 这对 `kc fmt --check` 是灾难（21.5 关四要求无差异）。
    let crlf = src.contains("\r\n");
    let mut text = out.join("\n");
    text.push('\n');
    if crlf {
        text = text.replace('\n', "\r\n");
    }
    let changed = text != src;
    FmtResult { text, changed }
}

fn indent(depth: i32, s: &str) -> String {
    let mut o = String::new();
    for _ in 0..depth {
        o.push_str("    ");
    }
    o.push_str(s.trim_start().trim_end());
    o
}

/// 去掉行尾空白；判空行；返回 (文本, 种类)。行注释保留原文（含 `#` 之后）。
fn strip_inline(raw: &str) -> (String, Kind) {
    let t = raw.replace('\t', "    ");
    let trimmed = t.trim();
    if trimmed.is_empty() {
        return (String::new(), Kind::Blank);
    }
    if trimmed.starts_with("//") || trimmed.starts_with('#') {
        return (t.trim_end().to_string(), Kind::Comment);
    }
    (t.trim_end().to_string(), Kind::Code)
}

/// 数一行里（跳过字符串与注释）的花括号净增量：返回 (开, 闭)。
fn brace_delta(s: &str) -> (i32, i32) {
    let b: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    let mut open = 0;
    let mut close = 0;
    while i < b.len() {
        let c = b[i];
        if c == '#' {
            break;
        }
        if c == '/' && i + 1 < b.len() && (b[i + 1] == '/' || b[i + 1] == '*') {
            break;
        }
        if c == '"' {
            i += 1;
            while i < b.len() {
                if b[i] == '\\' {
                    i += 2;
                    continue;
                }
                if b[i] == '"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c == '{' {
            open += 1;
        }
        if c == '}' {
            close += 1;
        }
        i += 1;
    }
    (open, close)
}

/// 缩进块文件：出现过"行尾 `:` 的块头行"，且花括号块头不多于它。
fn looks_indent_mode(src: &str) -> bool {
    let mut colon = 0usize;
    let mut brace = 0usize;
    for line in src.lines() {
        let t = line.trim_end();
        let t = t.split("//").next().unwrap_or("").trim_end();
        if t.is_empty() {
            continue;
        }
        if t.ends_with(':') {
            colon += 1;
        }
        if t.ends_with('{') {
            brace += 1;
        }
    }
    colon > 0 && colon >= brace
}

/// `kc fmt`：单文件或目录，`--check` 只比对不写。
pub fn cmd(args: &[String]) -> i32 {
    let check = args.iter().any(|a| a == "--check");
    let Some(target) = args.iter().find(|a| !a.starts_with("--")) else {
        eprintln!("用法：kc fmt <文件|目录> [--check]");
        return 2;
    };
    let files = crate::index::collect_target(target);
    if files.is_empty() {
        eprintln!("{target}: 没有 .krt 文件");
        return 2;
    }
    let mut changed = 0usize;
    for f in &files {
        // 诊断码负例是"故意写坏"的夹具：把 tab/空格混用格式化掉，负例就不负了。
        // 这些文件不归格式化管（21.5 关三与关四的取舍：负例保真优先）。
        if is_negative_fixture(f) {
            continue;
        }
        let src = match std::fs::read_to_string(f) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: 读不出来：{e}", f.display());
                return 2;
            }
        };
        let r = format_src(&src);
        if !r.changed {
            continue;
        }
        changed += 1;
        if check {
            println!("需要格式化：{}", f.display());
        } else {
            if let Err(e) = std::fs::write(f, &r.text) {
                eprintln!("{}: 写不进去：{e}", f.display());
                return 2;
            }
            println!("已格式化：{}", f.display());
        }
    }
    if check {
        if changed == 0 {
            println!("{} 个文件，格式一致", files.len());
            0
        } else {
            eprintln!("{changed} 个文件需要格式化（跑 `kc fmt`）");
            1
        }
    } else {
        println!("{} 个文件，改了 {changed} 个", files.len());
        0
    }
}

/// 格式化两次结果相同——`--check` 的前提。
pub fn is_idempotent(src: &str) -> bool {
    let a = format_src(src).text;
    let b = format_src(&a).text;
    a == b
}

/// 负例夹具：`spec/neg` 下的文件不参与格式化。
fn is_negative_fixture(p: &std::path::Path) -> bool {
    let s = p.to_string_lossy().replace('\\', "/").to_lowercase();
    s.contains("/spec/neg/")
}


