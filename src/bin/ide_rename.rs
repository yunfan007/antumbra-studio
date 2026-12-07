//! 工程级重命名：整词匹配、跳过注释与字符串，先预览再落盘。
//!
//! 只做文本层的“同一个词换名”，不做语义解析：两门语言的词法都简单到
//! 可以用一个状态机判定“这里是不是代码”，所以它比正则替换可靠，也不
//! 依赖编译器 AST（AST 只覆盖当前文件，跨工程改名需要遍历全工程）。
//!
//! 规则与 VS 的“重命名符号”对齐：
//! - 只替换完整的标识符，`foo` 不会命中 `foobar` 或 `x.foo_bar`；
//! - 注释（`//`、`/* */`）与字符串（`"..."`）内的同名词不动；
//! - 新名字必须是合法标识符，且不能与旧名字相同；
//! - 一次改多个文件，任一个写失败会报告是哪个文件。

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// 一处命中：文件、1 起的行列、以及该行原文（预览用）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
    pub text: String,
}

/// 一次重命名的结果。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub files: usize,
    pub hits: usize,
}

pub fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

pub fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

/// 合法标识符：首字符非数字，允许 Unicode 字母（两门语言都按字符判定）。
pub fn valid_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if is_ident_start(first) => {}
        _ => return false,
    }
    chars.all(is_ident_continue)
}

/// 只认源码扩展名，`.pnbproj` 之类的工程文件不参与改名。
pub fn is_source_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("pnb") | Some("krt")
    )
}

/// 扫描一段源码，返回所有整词匹配的字节区间。
pub fn scan(text: &str, word: &str) -> Vec<(usize, usize)> {
    if word.is_empty() || !valid_ident(word) {
        return Vec::new();
    }
    let mut s = Scanner {
        text,
        bytes: text.as_bytes(),
        word,
        out: Vec::new(),
    };
    s.code(0, false);
    s.out
}

struct Scanner<'a> {
    text: &'a str,
    bytes: &'a [u8],
    word: &'a str,
    out: Vec<(usize, usize)>,
}

impl<'a> Scanner<'a> {
    fn ch(&self, i: usize) -> char {
        self.text[i..].chars().next().unwrap_or('\0')
    }

    /// 代码区扫描。`stop_brace` 是模板字符串的 `${...}`：遇到配对的 `}` 就返回它的位置。
    fn code(&mut self, mut i: usize, stop_brace: bool) -> usize {
        while i < self.bytes.len() {
            let current = self.ch(i);
            // 行注释：吃到行尾（`\n` 留给下一轮处理）
            if current == '/' && self.bytes.get(i + 1) == Some(&b'/') {
                i += 2;
                while i < self.bytes.len() && self.bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            // 块注释：两门语言都支持嵌套的 `/* /* */ */`，按深度配对。
            if current == '/' && self.bytes.get(i + 1) == Some(&b'*') {
                i += 2;
                let mut depth = 1usize;
                while i < self.bytes.len() && depth > 0 {
                    if self.bytes[i] == b'/' && self.bytes.get(i + 1) == Some(&b'*') {
                        depth += 1;
                        i += 2;
                    } else if self.bytes[i] == b'*' && self.bytes.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += self.ch(i).len_utf8();
                    }
                }
                continue;
            }
            // 普通字符串：支持 `\` 转义；行尾未闭合就停在行尾，别把半个文件吃掉。
            if current == '"' {
                i = self.string(i);
                continue;
            }
            // Krait 的插值串 `$"…{expr}…"`：字面部分跳过，`{…}` 里是代码，递归进去扫。
            // 不认这一段的话，改名会把 `$"{total}"` 留在原地，改完就编译不过。
            if current == '$' && self.bytes.get(i + 1) == Some(&b'"') {
                i = self.interpolated(i);
                continue;
            }
            // Penumbra 的反引号模板：字面部分跳过，`${...}` 里是代码，递归进去扫。
            if current == '`' {
                i = self.template(i);
                continue;
            }
            if stop_brace && current == '}' {
                return i;
            }
            if is_ident_start(current) {
                let start = i;
                i += current.len_utf8();
                while i < self.bytes.len() {
                    let ch = self.ch(i);
                    if !is_ident_continue(ch) {
                        break;
                    }
                    i += ch.len_utf8();
                }
                if &self.text[start..i] == self.word {
                    self.out.push((start, i));
                }
                continue;
            }
            i += current.len_utf8();
        }
        i
    }

    fn string(&self, mut i: usize) -> usize {
        i += 1;
        while i < self.bytes.len() {
            let ch = self.ch(i);
            if ch == '\\' {
                if i + 1 >= self.bytes.len() {
                    return self.bytes.len();
                }
                i += 1 + self.text[i + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                continue;
            }
            if ch == '"' {
                return i + 1;
            }
            if ch == '\n' {
                return i;
            }
            i += ch.len_utf8();
        }
        i
    }

    /// Krait 的插值串：`$"字面 {代码} 字面"`。`{{` / `}}` 是字面花括号，
    /// 其余 `{…}` 里按代码扫，这样 `$"{total}"` 里的 `total` 也会被认成命中。
    fn interpolated(&mut self, mut i: usize) -> usize {
        i += 2;
        while i < self.bytes.len() {
            let ch = self.ch(i);
            if ch == '\\' {
                if i + 1 >= self.bytes.len() {
                    return self.bytes.len();
                }
                i += 1 + self.text[i + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                continue;
            }
            if ch == '"' {
                return i + 1;
            }
            if ch == '\n' {
                return i;
            }
            if ch == '{' {
                if self.bytes.get(i + 1) == Some(&b'{') {
                    i += 2;
                    continue;
                }
                let close = self.code(i + 1, true);
                i = if close < self.bytes.len() { close + 1 } else { close };
                continue;
            }
            i += ch.len_utf8();
        }
        i
    }

    fn template(&mut self, mut i: usize) -> usize {
        i += 1;
        while i < self.bytes.len() {
            let ch = self.ch(i);
            if ch == '\\' {
                if i + 1 >= self.bytes.len() {
                    return self.bytes.len();
                }
                i += 1 + self.text[i + 1..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                continue;
            }
            if ch == '`' {
                return i + 1;
            }
            if ch == '$' && self.bytes.get(i + 1) == Some(&b'{') {
                let close = self.code(i + 2, true);
                i = if close < self.bytes.len() { close + 1 } else { close };
                continue;
            }
            i += ch.len_utf8();
        }
        i
    }
}

/// 命中处所在的 1 起行列与该行原文。
pub fn line_col_of(text: &str, byte: usize) -> (usize, usize) {
    let mut line = 1usize;
    let mut col = 1usize;
    for (idx, c) in text.char_indices() {
        if idx >= byte {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// 光标处的标识符（F2 的默认旧名）。`char_index` 是 TextEdit 的字符下标。
pub fn word_at(text: &str, char_index: usize) -> Option<String> {
    let byte = text
        .char_indices()
        .nth(char_index)
        .map(|(i, _)| i)
        .unwrap_or(text.len());
    let mut start = byte;
    for (idx, c) in text[..byte].char_indices().rev() {
        if !is_ident_continue(c) {
            break;
        }
        start = idx;
    }
    let mut end = byte;
    for (idx, c) in text[byte..].char_indices() {
        if !is_ident_continue(c) {
            break;
        }
        end = byte + idx + c.len_utf8();
    }
    if start == end {
        return None;
    }
    let word = &text[start..end];
    if valid_ident(word) {
        Some(word.to_string())
    } else {
        None
    }
}

/// 预览：扫描这些文件，返回所有命中（按文件、位置排序）。
pub fn plan(paths: &[PathBuf], word: &str) -> io::Result<Vec<Hit>> {
    let mut out = Vec::new();
    if word.is_empty() {
        return Ok(out);
    }
    for path in paths {
        if !is_source_path(path) {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for (start, _) in scan(&text, word) {
            let (line, col) = line_col_of(&text, start);
            let text_line = text
                .lines()
                .nth(line.saturating_sub(1))
                .unwrap_or("")
                .trim()
                .to_string();
            out.push(Hit {
                path: path.clone(),
                line,
                col,
                text: text_line,
            });
        }
    }
    Ok(out)
}

/// 声明关键字：命中处前面是这些词，才算“定义”而不是“使用”。
const DECL_KEYWORDS: &[&str] = &[
    "fn", "def", "kind", "struct", "class", "enum", "interface", "union", "space", "module",
    "namespace", "type", "const", "let", "var", "event", "delegate",
];

/// 找定义（F12）：只看声明位置，返回第一个命中的文件与行。
/// 允许点号路径（`space app.main`），此时按整段的头一个词判断关键字。
pub fn definitions(paths: &[PathBuf], word: &str) -> io::Result<Vec<Hit>> {
    let mut out = Vec::new();
    if word.is_empty() || !valid_ident(word) {
        return Ok(out);
    }
    for path in paths {
        if !is_source_path(path) {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        for (start, _) in scan(&text, word) {
            // 往前跨过 `a.b.` 这种前缀，再取一个词看是不是声明关键字。
            let before = text[..start].trim_end();
            let mut rest = before.strip_suffix('.').unwrap_or(before);
            let mut dotted = before.ends_with('.');
            let mut keyword = "";
            for _ in 0..8 {
                let (pre, word) = last_word(rest);
                if word.is_empty() {
                    break;
                }
                if dotted {
                    dotted = false;
                    rest = pre;
                    continue;
                }
                keyword = word;
                break;
            }
            if !DECL_KEYWORDS.contains(&keyword) {
                continue;
            }
            let (line, col) = line_col_of(&text, start);
            let text_line = text
                .lines()
                .nth(line.saturating_sub(1))
                .unwrap_or("")
                .trim()
                .to_string();
            out.push(Hit {
                path: path.clone(),
                line,
                col,
                text: text_line,
            });
        }
    }
    Ok(out)
}

/// 把一段文本拆成（前缀，最后一个词）。
fn last_word(s: &str) -> (&str, &str) {
    let trimmed = s.trim_end();
    let mut start = trimmed.len();
    for (idx, c) in trimmed.char_indices().rev() {
        if is_ident_continue(c) {
            start = idx;
        } else {
            break;
        }
    }
    (&trimmed[..start], &trimmed[start..])
}

/// 把一段文本里的整词替换掉（注释与字符串保持原样）。
pub fn replace_in_text(text: &str, word: &str, new: &str) -> Option<String> {
    let hits = scan(text, word);
    if hits.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(text.len() + hits.len() * new.len());
    let mut last = 0usize;
    for (start, end) in hits {
        out.push_str(&text[last..start]);
        out.push_str(new);
        last = end;
    }
    out.push_str(&text[last..]);
    Some(out)
}

/// 落盘：所有文件改写，返回改了哪些文件（用于同步已打开的缓冲区）。
pub fn apply(paths: &[PathBuf], word: &str, new: &str) -> io::Result<(Report, Vec<PathBuf>)> {
    if !valid_ident(new) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("“{new}”不是合法标识符"),
        ));
    }
    if word == new {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "新名字与旧名字相同".to_string(),
        ));
    }
    let mut report = Report::default();
    let mut changed = Vec::new();
    for path in paths {
        if !is_source_path(path) {
            continue;
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Some(updated) = replace_in_text(&text, word, new) else {
            continue;
        };
        let count = scan(&text, word).len();
        // 重命名一次要改好几个文件，写到一半崩掉会留下“有的改了、有的没改”，
        // 每个文件都原子写，至少单文件不会半截。
        crate::ide_fs::write_atomic(path, &updated).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("写不了 {}：{e}", path.display()),
            )
        })?;
        report.files += 1;
        report.hits += count;
        changed.push(path.clone());
    }
    Ok((report, changed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_word_only() {
        let text = "let foo = 1; let foobar = 2; let x_foo = 3; foo();";
        assert_eq!(scan(text, "foo").len(), 2);
    }

    #[test]
    fn skips_template_literal_but_not_interpolation() {
        let text = "let s = `foo ${foo} foo`;\nfoo();";
        let hits = scan(text, "foo");
        assert_eq!(hits.len(), 2, "模板字面量跳过，${{}} 里和语句里的要算");
        assert!(hits.iter().all(|(s, _)| *s > 12));
    }

    #[test]
    fn krait_interpolation_counts_as_code() {
        let text = "print($\"total={total}, name={name}\");\ntotal = 1;";
        assert_eq!(scan(text, "total").len(), 2, "插值里的 total 和语句里的都要算");
        assert_eq!(
            replace_in_text(text, "total", "sum").unwrap(),
            "print($\"total={sum}, name={name}\");\nsum = 1;",
            "字面量保持原样，只有代码处改名"
        );
        // `{{` 是字面花括号，不是代码入口
        assert!(scan("print($\"{{total}}\")", "total").is_empty());
        // 未闭合也要能收尾，不能把后面的代码吞掉
        assert_eq!(scan("print($\"{total);\ntotal();", "total").len(), 2);
    }

    #[test]
    fn skips_comments_and_strings() {
        let text = "foo // foo\n/* foo /* foo */ foo */ \"foo\" foo";
        let hits = scan(text, "foo");
        assert_eq!(hits.len(), 2, "只有注释与字符串之外的两处");
    }

    #[test]
    fn escaped_quote_keeps_string_open() {
        let text = "\"a\\\"foo\" foo";
        assert_eq!(scan(text, "foo").len(), 1);
    }

    #[test]
    fn replace_keeps_skipped_regions() {
        let text = "foo bar // foo\nprint(\"foo\");";
        let out = replace_in_text(text, "foo", "baz").unwrap();
        assert_eq!(out, "baz bar // foo\nprint(\"foo\");");
    }

    #[test]
    fn word_at_cursor_handles_unicode() {
        let text = "令 变量 = 值";
        // 光标落在“变量”中间（字符下标 3，即“量”之后）
        assert_eq!(word_at(text, 3).as_deref(), Some("变量"));
    }

    #[test]
    fn rejects_bad_names() {
        assert!(!valid_ident("1a"));
        assert!(!valid_ident(""));
        assert!(valid_ident("名字_2"));
    }

    #[test]
    fn apply_reports_files_and_syncs() {
        let dir = std::env::temp_dir().join(format!("pnb-rename-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let penumbra_file = dir.join("source.pnb");
        let krait_file = dir.join("helper.krt");
        fs::write(&penumbra_file, "fn foo() end\nfoo()").unwrap();
        fs::write(&krait_file, "// foo\nlet x = foo").unwrap();
        let (report, changed) = apply(
            &[penumbra_file.clone(), krait_file.clone()],
            "foo",
            "bar",
        )
        .unwrap();
        assert_eq!(report.files, 2);
        assert_eq!(report.hits, 3);
        assert_eq!(changed.len(), 2);
        assert_eq!(fs::read_to_string(&penumbra_file).unwrap(), "fn bar() end\nbar()");
        assert_eq!(fs::read_to_string(&krait_file).unwrap(), "// foo\nlet x = bar");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn definitions_only_point_at_declarations() {
        let dir = std::env::temp_dir().join(format!("pnb-def-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let declaration_file = dir.join("decl.pnb");
        let caller_file = dir.join("caller.pnb");
        fs::write(
            &declaration_file,
            "namespace demo.core;\nfn Clamp(x: int32) -> int32 { x }\nlet y = Clamp(1);\n// fn Clamp 注释里的不算\n",
        )
        .unwrap();
        fs::write(&caller_file, "fn Use() -> int32 { Clamp(2) }\n").unwrap();
        let hits = definitions(
            &[declaration_file.clone(), caller_file.clone()],
            "Clamp",
        )
        .unwrap();
        assert_eq!(hits.len(), 1, "只有一条声明，使用处不算");
        assert_eq!(hits[0].path, declaration_file);
        assert_eq!(hits[0].line, 2);

        // Krait 的点号命名：`kind`/`space` 后面的整段都要认出声明
        let krait_file = dir.join("counter.krt");
        fs::write(
            &krait_file,
            "module app.main;\nkind Counter {\n    def bump(int by) returns void { }\n}\nstatic def main() returns void { bump(1); }\n",
        )
        .unwrap();
        let hit = definitions(std::slice::from_ref(&krait_file), "bump").unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0].line, 3);
        assert!(!definitions(&[krait_file], "main").unwrap().is_empty());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn plan_reports_line_and_col() {
        let dir = std::env::temp_dir().join(format!("pnb-plan-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let source_file = dir.join("notes.pnb");
        fs::write(&source_file, "let one = 1;\nlet two = one;\n").unwrap();
        let hits = plan(std::slice::from_ref(&source_file), "one").unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].line, hits[0].col), (1, 5));
        assert_eq!((hits[1].line, hits[1].col), (2, 11));
        fs::remove_dir_all(&dir).ok();
    }
}
