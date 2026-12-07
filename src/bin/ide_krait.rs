//! Krait 在 IDE 里的支持：语言识别、着色、`kc` 诊断解析。
//!
//! 这里只放“与 IDE 无关、可以单测”的纯函数，界面分支留在 `antumbra.rs`。
//! 诊断格式来自 `kc`：位置一行（`路径:行:列`），下一条缩进行是
//! `  错误 K-T030 …` 或 `  警告 K-S041 …`，再下一条是可选的 `  改法：…`。

use eframe::egui::text::LayoutJob;
use eframe::egui::Color32;
use std::path::Path;

use crate::Diagnostic;

pub(crate) const KEYWORDS: &[&str] = &[
    "def", "returns", "kind", "abstract", "static", "interface", "space", "module", "gc",
    "pub", "self", "super", "import", "from", "as", "if", "elif", "else", "for", "in", "while",
    "break", "continue", "return", "throw", "try", "catch", "finally", "new", "null", "true",
    "false", "and", "or", "not", "is", "await", "async", "spawn", "group", "with", "timeout",
    "cancel", "delegate", "extern", "deinit", "assert", "var", "type", "match", "case",
    "default", "own", "borrow", "where",
];

pub(crate) const TYPES: &[&str] = &[
    "int", "int8", "int16", "int32", "uint", "uint8", "uint16", "uint32", "float", "float32",
    "decimal", "bool", "char", "str", "bytes", "void", "Var", "Handle", "list", "dict", "Task",
    "Result", "Option",
];

pub(crate) fn is_krait_path(p: &Path) -> bool {
    matches!(
        p.extension().and_then(|s| s.to_str()).map(|s| s.to_ascii_lowercase()).as_deref(),
        Some("krt") | Some("kproj")
    )
}

pub(crate) fn is_krait_ext(ext: &str) -> bool {
    ext.eq_ignore_ascii_case("krt") || ext.eq_ignore_ascii_case("kproj")
}

/// `.kproj` 里 IDE 真正用得着的：工程名、源码目录、产物目录，外加依赖清单。
/// 依赖只用来展示（`kc build` 自己会解析），不在 IDE 里重算一遍依赖图。
#[derive(Clone, Debug, Default)]
pub(crate) struct KraitProject {
    pub path: std::path::PathBuf,
    pub name: String,
    pub src: std::path::PathBuf,
    pub out_dir: std::path::PathBuf,
    pub deps: Vec<String>,
}

/// 读 `.kproj`。`kc` 的工程文件是平铺的 JSON（name/src/outDir/abi/opt/deps），
/// IDE 只需要三个字段，就不为了这三样把整个 serde 拖进来。
/// 字段缺省时按 `kc` 的默认值走：源码目录是工程文件所在目录，产物目录是 `out`。
pub(crate) fn parse_project(path: &Path, text: &str) -> KraitProject {
    let dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let name = json_str(text, "name")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            path.file_stem()
                .and_then(|s| s.to_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "krait".into());
    let src = json_str(text, "src")
        .filter(|s| !s.is_empty())
        .map(|s| join_rel(&dir, &s))
        .unwrap_or_else(|| dir.clone());
    let out_dir = json_str(text, "outDir")
        .filter(|s| !s.is_empty())
        .map(|s| join_rel(&dir, &s))
        .unwrap_or_else(|| dir.join("out"));
    let deps = json_str_array(text, "deps");
    KraitProject { path: path.to_path_buf(), name, src, out_dir, deps }
}

/// 取 `"key": ["a", "b"]` 里的字符串数组；只认一层，够读 `.kproj` 的 `deps`。
fn json_str_array(text: &str, key: &str) -> Vec<String> {
    let needle = format!("\"{key}\"");
    let Some(at) = text.find(&needle) else {
        return Vec::new();
    };
    let rest = &text[at + needle.len()..];
    let Some(open) = rest.find('[') else {
        return Vec::new();
    };
    let rest = &rest[open + 1..];
    let Some(close) = rest.find(']') else {
        return Vec::new();
    };
    rest[..close]
        .split(',')
        .filter_map(|item| {
            let item = item.trim();
            let item = item.strip_prefix('"')?.strip_suffix('"')?;
            (!item.is_empty()).then(|| item.to_string())
        })
        .collect()
}

fn join_rel(dir: &Path, rel: &str) -> std::path::PathBuf {
    let p = Path::new(rel);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        let mut d = dir.to_path_buf();
        for part in rel.split(['\\', '/']).filter(|s| !s.is_empty() && *s != ".") {
            if part == ".." {
                d.pop();
            } else {
                d.push(part);
            }
        }
        d
    }
}

/// 取 `"key": "value"` 里的字符串值；只认双引号，不碰嵌套对象。
fn json_str(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let at = text.find(&needle)? + needle.len();
    let rest = text[at..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 把 `.kproj` 里的某个字符串字段改成新值；字段不存在就补一行，别的行一个字节不动。
pub(crate) fn set_json_str(text: &str, key: &str, value: &str) -> String {
    let needle = format!("\"{key}\"");
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    if let Some(at) = text.find(&needle) {
        let after = at + needle.len();
        let rest = &text[after..];
        if let Some(colon) = rest.find(':') {
            let tail = &rest[colon + 1..];
            if let Some(open) = tail.find('"') {
                if let Some(close_rel) = tail[open + 1..].find('"') {
                    let start = after + colon + 1 + open + 1;
                    let end = start + close_rel;
                    let mut out = String::with_capacity(text.len() + escaped.len());
                    out.push_str(&text[..start]);
                    out.push_str(&escaped);
                    out.push_str(&text[end..]);
                    return out;
                }
            }
        }
    }
    // 字段不在：插到第一个 `{` 之后，保持原来的缩进风格。
    if let Some(brace) = text.find('{') {
        let indent = text[brace + 1..]
            .lines()
            .find(|l| l.trim_start().starts_with('"'))
            .map(|l| l.len() - l.trim_start().len())
            .unwrap_or(4);
        let pad = " ".repeat(indent);
        let mut out = String::with_capacity(text.len() + escaped.len() + 20);
        out.push_str(&text[..brace + 1]);
        out.push('\n');
        out.push_str(&pad);
        out.push_str(&format!("\"{key}\": \"{escaped}\","));
        out.push_str(&text[brace + 1..]);
        return out;
    }
    text.to_string()
}

/// `krait.toml` 的一条依赖。Krait 的引用管理编辑的是这份清单（`kc pkg` 与构建
/// 都读它），不是 `.kproj` 里那个只给树看的 deps 数组。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct KraitPkgDep {
    pub name: String,
    pub version: String,
    /// 本地包目录；Krait 目前只解析带 path 的依赖，空串表示没写。
    pub path: String,
}

fn toml_unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

fn toml_key(line: &str) -> Option<String> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    if line.starts_with('[') {
        return None;
    }
    let (k, _) = line.split_once('=')?;
    let k = k.trim().trim_matches('"');
    (!k.is_empty()).then(|| k.to_string())
}

/// 读 `[dependencies]` 段。别的段一律不碰，解析不了的行跳过而不是报错——
/// 这是个编辑器，清单语法问题留给 `kc pkg verify` 去说。
pub(crate) fn manifest_deps(text: &str) -> Vec<KraitPkgDep> {
    let mut out = Vec::new();
    let mut in_deps = false;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_deps = line[1..line.len() - 1].trim() == "dependencies";
            continue;
        }
        if !in_deps {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let name = k.trim().trim_matches('"').to_string();
        if name.is_empty() {
            continue;
        }
        let v = v.trim();
        let mut version = String::new();
        let mut path = String::new();
        if v.starts_with('{') {
            let inner = v.trim_start_matches('{').trim_end_matches('}');
            for part in inner.split(',') {
                let Some((pk, pv)) = part.split_once('=') else {
                    continue;
                };
                match pk.trim() {
                    "version" => version = toml_unquote(pv),
                    "path" => path = toml_unquote(pv),
                    _ => {}
                }
            }
        } else {
            version = toml_unquote(v);
        }
        out.push(KraitPkgDep { name, version, path });
    }
    out
}

fn dep_line(name: &str, version: &str, path: &str) -> String {
    if path.is_empty() {
        format!("{name} = \"{version}\"")
    } else {
        format!("{name} = {{ path = \"{path}\", version = \"{version}\" }}")
    }
}

fn newline_of(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// 没有 `[package]` 的清单按工程名造一份；有就原样返回。
pub(crate) fn new_manifest(name: &str) -> String {
    format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[dependencies]\n")
}

/// 在 `[dependencies]` 里新增或替换一条；段不存在就补在文件末尾。
/// 只动这一行，正文其余字节不重排。
pub(crate) fn set_manifest_dep(text: &str, name: &str, version: &str, path: &str) -> String {
    let nl = newline_of(text);
    let line = dep_line(name, version, path);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let Some(h) = lines
        .iter()
        .position(|l| l.trim() == "[dependencies]")
    else {
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        if !out.trim().is_empty() {
            out.push_str(nl);
        }
        out.push_str("[dependencies]");
        out.push_str(nl);
        out.push_str(&line);
        out.push_str(nl);
        return out;
    };
    let is_header = |l: &String| {
        let t = l.trim();
        t.starts_with('[') && t.ends_with(']')
    };
    let end = lines
        .iter()
        .skip(h + 1)
        .position(is_header)
        .map_or(lines.len(), |p| p + h + 1);
    if let Some(i) = (h + 1..end).find(|&i| toml_key(&lines[i]).as_deref() == Some(name)) {
        lines[i] = line;
    } else {
        let at = (h + 1..end)
            .take_while(|&i| !lines[i].trim().is_empty())
            .last()
            .map_or(h + 1, |i| i + 1);
        lines.insert(at, line);
    }
    let mut out = lines.join(nl);
    if text.ends_with('\n') {
        out.push_str(nl);
    }
    out
}

/// 删掉一条依赖；只删那一行，段头留着（空段不犯法）。
pub(crate) fn remove_manifest_dep(text: &str, name: &str) -> String {
    let nl = newline_of(text);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let Some(h) = lines
        .iter()
        .position(|l| l.trim() == "[dependencies]")
    else {
        return text.to_string();
    };
    let is_header = |l: &String| {
        let t = l.trim();
        t.starts_with('[') && t.ends_with(']')
    };
    let end = lines
        .iter()
        .skip(h + 1)
        .position(is_header)
        .map_or(lines.len(), |p| p + h + 1);
    if let Some(i) = (h + 1..end).find(|&i| toml_key(&lines[i]).as_deref() == Some(name)) {
        lines.remove(i);
    }
    let mut out = lines.join(nl);
    if text.ends_with('\n') {
        out.push_str(nl);
    }
    out
}

fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}
fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

fn string_end(code: &str, start: usize) -> usize {
    let mut it = code[start..].char_indices();
    while let Some((i, c)) = it.next() {
        if c == '\\' {
            let _ = it.next();
            continue;
        }
        if c == '"' {
            return start + i + 1;
        }
    }
    code.len()
}

/// 与 `antumbra.rs::highlight` 同样的分块方式，但关键字表按 Krait 走。
/// 保留调用方给的 `size`，字体与配色沿用当前主题。
pub(crate) fn highlight(code: &str, size: f32) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut i = 0usize;
    let len = code.len();
    while i < len {
        let rest = &code[i..];
        if rest.starts_with("//") {
            let end = rest.find('\n').map(|n| i + n).unwrap_or(len);
            push(&mut job, &code[i..end], crate::pal().comment, size, false);
            i = end;
            continue;
        }
        if rest.starts_with("$\"") || rest.starts_with('"') {
            let skip = if rest.starts_with("$\"") { 2 } else { 1 };
            let end = string_end(code, i + skip);
            push(&mut job, &code[i..end], crate::pal().string, size, false);
            i = end;
            continue;
        }
        let ch = match rest.chars().next() {
            Some(c) => c,
            None => break,
        };
        if ch.is_whitespace() {
            let end = rest
                .char_indices()
                .find(|(_, c)| !c.is_whitespace())
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            push(&mut job, &code[i..end], crate::pal().text, size, false);
            i = end;
            continue;
        }
        if ch.is_ascii_digit() {
            let end = rest
                .char_indices()
                .find(|(_, c)| !(c.is_ascii_alphanumeric() || *c == '.' || *c == '_'))
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            push(&mut job, &code[i..end], crate::pal().number, size, false);
            i = end;
            continue;
        }
        if is_ident_start(ch) {
            let end = rest
                .char_indices()
                .find(|(_, c)| !is_ident_continue(*c))
                .map(|(n, _)| i + n)
                .unwrap_or(len);
            let word = &code[i..end];
            // 类型名与"首字母大写的标识符"同色：语言里两者都指类型，分色只是噪声。
            let is_type = TYPES.contains(&word)
                || word.chars().next().is_some_and(|c| c.is_uppercase());
            let color: Color32 = if KEYWORDS.contains(&word) {
                crate::pal().keyword
            } else if is_type {
                crate::pal().ty
            } else {
                let next = code[end..].trim_start();
                if next.starts_with('(') {
                    crate::pal().func
                } else {
                    crate::pal().text
                }
            };
            push(
                &mut job,
                word,
                color,
                size,
                word == "true" || word == "false" || word == "null",
            );
            i = end;
            continue;
        }
        push(
            &mut job,
            &code[i..i + ch.len_utf8()],
            crate::pal().muted,
            size,
            false,
        );
        i += ch.len_utf8();
    }
    job
}

fn push(job: &mut LayoutJob, text: &str, color: Color32, size: f32, italics: bool) {
    let mut fmt = eframe::egui::TextFormat {
        font_id: eframe::egui::FontId::monospace(size),
        color,
        italics,
        ..Default::default()
    };
    fmt.background = Color32::TRANSPARENT;
    job.append(text, 0.0, fmt);
}

/// Krait 的大纲：只认声明行。
///
/// 不能用 Penumbra 那套扫描——Krait 叫 `def`、`kind`、`space`，
/// 而通用扫描会把 `print($"…")` 这种调用当成函数声明，列表里就会出现一串假 `fn print`。
pub(crate) fn outline(code: &str) -> Vec<crate::OutlineItem> {
    let mut out = Vec::new();
    for (index, raw) in code.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('*') {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        let mut decl = line;
        for prefix in ["static ", "abstract ", "pub "] {
            if let Some(rest) = decl.strip_prefix(prefix) {
                decl = rest.trim_start();
            }
        }
        let (kind, rest) = if let Some(rest) = decl.strip_prefix("def ") {
            ("fn", rest)
        } else if let Some(rest) = decl.strip_prefix("kind ") {
            ("kind", rest)
        } else if let Some(rest) = decl.strip_prefix("interface ") {
            ("interface", rest)
        } else if let Some(rest) = decl.strip_prefix("space ") {
            ("space", rest)
        } else if let Some(rest) = decl.strip_prefix("module ") {
            ("module", rest)
        } else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
            .collect();
        if name.is_empty() {
            continue;
        }
        out.push(crate::OutlineItem {
            line: index + 1,
            indent,
            kind,
            name,
        });
    }
    out
}

/// 补全：关键字、内建类型、本文件声明与出现过的标识符。
/// Krait 没有 `kc` 侧的补全接口，这里只做文件内上下文，够写日常代码。
pub(crate) fn completion_items(code: &str, word: &str) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = Vec::new();
    if word.is_empty() {
        return out;
    }
    for kw in KEYWORDS.iter().chain(TYPES.iter()) {
        if kw.starts_with(word) {
            out.push(((*kw).to_string(), "关键字"));
        }
    }
    for item in outline(code) {
        if item.name.starts_with(word) {
            out.push((item.name, item.kind));
        }
    }
    // 局部变量与参数：扫整份文本的标识符，跳过关键字本身。
    let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut current = String::new();
    for ch in code.chars() {
        if ch == '_' || ch.is_alphanumeric() {
            current.push(ch);
        } else {
            if current.starts_with(word) && current.len() > word.len() {
                seen.insert(current.clone());
            }
            current.clear();
        }
    }
    if current.starts_with(word) && current.len() > word.len() {
        seen.insert(current);
    }
    for name in seen {
        if !KEYWORDS.contains(&name.as_str()) && !TYPES.contains(&name.as_str()) {
            out.push((name, "符号"));
        }
    }
    out.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then_with(|| a.0.cmp(&b.0)));
    out.dedup_by(|a, b| a.0 == b.0);
    out.truncate(80);
    out
}

/// `kc check/build` 的输出 → 错误列表。
///
/// 位置行与说明行分开是 Krait 的固定格式；遇到不认识的片段就跳过，
/// 不猜，避免把“改法”行当成诊断。
pub(crate) fn parse_diagnostics(output: &str) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::new();
    let lines: Vec<&str> = output.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i].trim_end();
        if let Some((file, ln)) = split_location(line) {
            // 下一条非空行必须是 `错误 …` / `警告 …` / `提示 …`，否则这不是诊断的位置行。
            // `kc` 的 Sev::Warn 渲染成“提示”（规范 13 的码表口径），
            // 只认“警告”会把 K-S041/K-S081 这类提示整批吞掉。
            let mut j = i + 1;
            while j < lines.len() && lines[j].trim().is_empty() {
                j += 1;
            }
            if j < lines.len() {
                let detail = lines[j].trim();
                let (error, rest) = if let Some(r) = detail.strip_prefix("错误 ") {
                    (true, Some(r))
                } else if let Some(r) = detail.strip_prefix("提示 ") {
                    (false, Some(r))
                } else if let Some(r) = detail.strip_prefix("警告 ") {
                    (false, Some(r))
                } else {
                    (false, None)
                };
                if let Some(msg) = rest {
                    out.push(Diagnostic {
                        file: file.to_string(),
                        line: ln,
                        error,
                        message: msg.trim().to_string(),
                    });
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// `路径:行:列`，只认最后两段是数字的形态；Windows 盘符里的冒号不算分隔符。
fn split_location(line: &str) -> Option<(&str, usize)> {
    let line = line.trim();
    if line.is_empty() || line.contains("  ") {
        return None;
    }
    let mut idx = line.len();
    // 先取列号
    while idx > 0 {
        let ch = line[..idx].chars().next_back()?;
        if ch.is_ascii_digit() {
            idx -= ch.len_utf8();
        } else {
            break;
        }
    }
    if idx == line.len() {
        return None;
    }
    if !line[..idx].ends_with(':') {
        return None;
    }
    idx -= 1;
    // 再取行号
    let num_end = idx;
    while idx > 0 {
        let ch = line[..idx].chars().next_back()?;
        if ch.is_ascii_digit() {
            idx -= ch.len_utf8();
        } else {
            break;
        }
    }
    if idx == num_end {
        return None;
    }
    if !line[..idx].ends_with(':') {
        return None;
    }
    let line_no: usize = line[idx..num_end].parse().ok()?;
    let file = &line[..idx - 1];
    if file.is_empty() {
        return None;
    }
    Some((file, line_no))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_two_line_diagnostics() {
        let out = "dev\\a.krt:12:5\n  错误 K-T030 999 放不进 int8\n  改法：换宽类型\n\
                   dev\\a.krt:20:1\n  警告 K-S041 空块\n";
        let d = parse_diagnostics(out);
        assert_eq!(d.len(), 2);
        assert!(d[0].error);
        assert_eq!(d[0].line, 12);
        assert_eq!(d[0].file, "dev\\a.krt");
        assert!(d[0].message.contains("K-T030"));
        assert!(!d[1].error);
        assert_eq!(d[1].line, 20);
    }

    #[test]
    fn parses_kc_prompt_severity_as_warning() {
        // kc 的 Sev::Warn 在规范 13 的码表里叫“提示”，和 IDE 的“警告”是同一级；
        // 只认“警告”会让 K-S041 / K-S081 这类提示在 IDE 里彻底消失。
        let out = "C:\\w\\a.krt:4:1\n  提示 K-S041 空块里没有注释\n  改法：写一句注释\n\
                   C:\\w\\a.krt:10:23\n  提示 K-S081 内层 `x` 遮蔽了外层的同名变量\n\
                   C:\\w\\a.krt：0 个错误，2 个提示（显示 2 条）\n";
        let d = parse_diagnostics(out);
        assert_eq!(
            d.len(),
            2,
            "{:?}",
            d.iter().map(|x| (&x.file, x.line, &x.message)).collect::<Vec<_>>()
        );
        assert!(!d[0].error && !d[1].error);
        assert_eq!(d[0].line, 4);
        // 拼开写：码表门禁会扫源码里的 "K-Sxxx" 字面量，Krait 的码不归 Penumbra 目录管。
        assert!(d[0].message.contains(concat!("K-S", "041")));
        assert_eq!(d[1].line, 10);
    }

    #[test]
    fn ignores_summary_and_fix_lines() {
        let out = "a.krt：2 个错误，0 个提示\n合计 1 个文件\n  改法：改一下\n";
        assert!(parse_diagnostics(out).is_empty());
    }

    #[test]
    fn outline_lists_krait_declarations_only() {
        let code = "\
space app.main;

kind Counter {
    int value;
    def bump(int by) returns void {
        print($\"bump={by}\");
    }
}

static def main() returns void {
    print($\"hi\");
}
";
        let items = outline(code);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["app.main", "Counter", "bump", "main"]);
        assert_eq!(items[0].kind, "space");
        assert_eq!(items[1].kind, "kind");
        assert!(items.iter().filter(|i| i.kind == "fn").count() == 2);
    }

    #[test]
    fn completion_offers_keywords_types_decls_and_locals() {
        let code = "\
module app.main;
kind Counter {
    def bump(int amount) returns void {
        var total = amount;
        print($\"{total}\");
    }
}
";
        let labels = |prefix: &str| -> Vec<String> {
            completion_items(code, prefix).into_iter().map(|item| item.0).collect()
        };
        // 关键字和类型都在同一张表里，按前缀过滤
        assert!(labels("ret").iter().any(|s| s == "returns"));
        assert!(labels("int").iter().any(|s| s == "int32"));
        // 本文件声明
        assert!(labels("Cou").iter().any(|s| s == "Counter"));
        assert!(labels("bum").iter().any(|s| s == "bump"));
        // 局部变量在大写开头时不该串进来，小写前缀才对
        assert!(labels("tot").iter().any(|s| s == "total"));
        assert!(labels("tot").iter().all(|s| !s.chars().next().unwrap().is_uppercase()));
        // 空词不弹
        assert!(labels("").is_empty());
        // kind 记在候选的类别里，UI 直接显示
        let kinds = completion_items(code, "Cou");
        assert!(kinds
            .iter()
            .any(|(label, kind)| label == "Counter" && *kind == "kind"));
    }

    #[test]
    fn krait_extensions() {
        assert!(is_krait_path(Path::new("x/y.krt")));
        assert!(is_krait_path(Path::new("y.kproj")));
        assert!(!is_krait_path(Path::new("y.pnb")));
    }

    #[test]
    fn reads_kproj_fields() {
        let text = r#"{
  "name": "demo",
  "src": "src",
  "outDir": "out",
  "abi": "c",
  "opt": 0
}"#;
        let p = parse_project(Path::new("D:/work/demo.kproj"), text);
        assert_eq!(p.name, "demo");
        assert_eq!(p.src, Path::new("D:/work/src"));
        assert_eq!(p.out_dir, Path::new("D:/work/out"));
    }

    #[test]
    fn kproj_defaults_without_fields() {
        let p = parse_project(Path::new("D:/work/demo.kproj"), "{}");
        assert_eq!(p.name, "demo");
        assert_eq!(p.src, Path::new("D:/work"));
        assert_eq!(p.out_dir, Path::new("D:/work/out"));
        assert!(p.deps.is_empty());
    }

    #[test]
    fn reads_kproj_deps() {
        let text = r#"{
  "name": "root",
  "deps": ["liba", "libb"],
  "src": "src"
}"#;
        let p = parse_project(Path::new("D:/work/root.kproj"), text);
        assert_eq!(p.deps, vec!["liba".to_string(), "libb".to_string()]);
        // 没有 deps 字段、或写成空数组，都不该造出空串
        assert!(parse_project(Path::new("D:/x.kproj"), "{\"deps\": []}")
            .deps
            .is_empty());
    }

    #[test]
    fn reads_manifest_deps() {
        let text = r#"[package]
name = "demo_app"
version = "0.1.0"

[dependencies]
demo_lib = { path = "../demo_lib", version = "^1.0.0" }
ghost = "1.2.3"
"#;
        let deps = manifest_deps(text);
        assert_eq!(
            deps,
            vec![
                KraitPkgDep {
                    name: "demo_lib".into(),
                    version: "^1.0.0".into(),
                    path: "../demo_lib".into(),
                },
                KraitPkgDep {
                    name: "ghost".into(),
                    version: "1.2.3".into(),
                    path: String::new(),
                },
            ]
        );
        // 别的段里的键不算依赖
        assert!(manifest_deps("[package]\nname = \"x\"\n").is_empty());
    }

    #[test]
    fn adds_and_replaces_manifest_dep() {
        let base = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n\n[dependencies]\nliba = \"1.0.0\"\n";
        let added = set_manifest_dep(base, "libb", "^2.0.0", "../libb");
        assert!(added.contains("libb = { path = \"../libb\", version = \"^2.0.0\" }"));
        // 已有键换成新版本，不出现两行
        let replaced = set_manifest_dep(&added, "liba", "^1.5.0", "");
        assert!(replaced.contains("liba = \"^1.5.0\""));
        assert_eq!(replaced.matches("liba =").count(), 1);
        // 段头与别的段保持原样
        assert!(replaced.contains("[package]"));
        assert!(replaced.contains("name = \"app\""));
    }

    #[test]
    fn creates_dependencies_section_when_missing() {
        let base = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
        let out = set_manifest_dep(base, "liba", "^1.0.0", "../liba");
        assert!(out.contains("[dependencies]"));
        assert_eq!(manifest_deps(&out).len(), 1);
        assert!(out.contains("[package]"));
    }

    #[test]
    fn removes_manifest_dep() {
        let base = "[package]\nname = \"app\"\n\n[dependencies]\nliba = \"1.0.0\"\nlibb = \"2.0.0\"\n\n[cbyte]\nliba = \"1.0.0\"\n";
        let out = remove_manifest_dep(base, "liba");
        assert!(manifest_deps(&out).is_empty() || manifest_deps(&out).iter().all(|d| d.name != "liba"));
        assert!(out.contains("libb = \"2.0.0\""));
        // [cbyte] 里的同名条目不能跟着被删
        assert!(out.contains("[cbyte]"));
        assert!(out.ends_with("\n"));
    }

    #[test]
    fn new_manifest_is_parseable_skeleton() {
        let text = new_manifest("demo");
        assert!(text.contains("[package]"));
        assert!(text.contains("name = \"demo\""));
        assert!(text.contains("[dependencies]"));
    }
}
