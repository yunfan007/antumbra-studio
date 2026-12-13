//! 最小 LSP 服务（stdio）。`pnb lsp` 起它，编辑器当语言服务器用。
//!
//! 只做"基础"：语法级诊断、同文件定义跳转、悬停。**不做**类型检查诊断——
//! 那要跑整条 sema，一次 didChange 就几十毫秒，编辑时反而卡。
//!
//! 为什么手写 JSON：项目只有一个压缩依赖（miniz_oxide），为 LSP 拉 serde 不划算。
//! 这里只需要 object/array/string/number/bool/null 的解析与序列化，够用且无版本风险。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};

#[derive(Debug, Clone, PartialEq)]
/// 一个极简 JSON 值。LSP 报文只用到这几种形状，没必要为它引一个完整 JSON 库。
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn get(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            J::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_num(&self) -> Option<f64> {
        match self {
            J::Num(n) => Some(*n),
            _ => None,
        }
    }
    fn as_arr(&self) -> Option<&Vec<J>> {
        match self {
            J::Arr(a) => Some(a),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------- 解析

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> P<'a> {
    fn new(s: &'a str) -> Self {
        P { b: s.as_bytes(), i: 0 }
    }
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn eat(&mut self, c: u8) -> bool {
        self.ws();
        if self.i < self.b.len() && self.b[self.i] == c {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn value(&mut self) -> Option<J> {
        self.ws();
        if self.i >= self.b.len() {
            return None;
        }
        match self.b[self.i] {
            b'{' => {
                self.i += 1;
                let mut kv = Vec::new();
                if self.eat(b'}') {
                    return Some(J::Obj(kv));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    if !self.eat(b':') {
                        return None;
                    }
                    let v = self.value()?;
                    kv.push((k, v));
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b'}') {
                        return Some(J::Obj(kv));
                    }
                    return None;
                }
            }
            b'[' => {
                self.i += 1;
                let mut arr = Vec::new();
                if self.eat(b']') {
                    return Some(J::Arr(arr));
                }
                loop {
                    let v = self.value()?;
                    arr.push(v);
                    if self.eat(b',') {
                        continue;
                    }
                    if self.eat(b']') {
                        return Some(J::Arr(arr));
                    }
                    return None;
                }
            }
            b'"' => self.string().map(J::Str),
            b't' => {
                if self.b[self.i..].starts_with(b"true") {
                    self.i += 4;
                    Some(J::Bool(true))
                } else {
                    None
                }
            }
            b'f' => {
                if self.b[self.i..].starts_with(b"false") {
                    self.i += 5;
                    Some(J::Bool(false))
                } else {
                    None
                }
            }
            b'n' => {
                if self.b[self.i..].starts_with(b"null") {
                    self.i += 4;
                    Some(J::Null)
                } else {
                    None
                }
            }
            _ => {
                let start = self.i;
                while self.i < self.b.len()
                    && matches!(self.b[self.i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    self.i += 1;
                }
                let s = std::str::from_utf8(&self.b[start..self.i]).ok()?;
                s.parse::<f64>().ok().map(J::Num)
            }
        }
    }
    fn string(&mut self) -> Option<String> {
        self.ws();
        if self.i >= self.b.len() || self.b[self.i] != b'"' {
            return None;
        }
        self.i += 1;
        let mut out = String::new();
        while self.i < self.b.len() {
            let c = self.b[self.i];
            self.i += 1;
            match c {
                b'"' => return Some(out),
                b'\\' => {
                    if self.i >= self.b.len() {
                        return None;
                    }
                    let e = self.b[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            if self.i + 4 > self.b.len() {
                                return None;
                            }
                            let hex = std::str::from_utf8(&self.b[self.i..self.i + 4]).ok()?;
                            let mut cp = u32::from_str_radix(hex, 16).ok()?;
                            self.i += 4;
                            // 代理对：高位后面必须跟 \u 低位。
                            if (0xD800..0xDC00).contains(&cp) {
                                if self.i + 6 <= self.b.len()
                                    && self.b[self.i] == b'\\'
                                    && self.b[self.i + 1] == b'u'
                                {
                                    let lo_hex =
                                        std::str::from_utf8(&self.b[self.i + 2..self.i + 6]).ok()?;
                                    let lo = u32::from_str_radix(lo_hex, 16).ok()?;
                                    if (0xDC00..0xE000).contains(&lo) {
                                        cp = 0x10000 + ((cp - 0xD800) << 10) + (lo - 0xDC00);
                                        self.i += 6;
                                    }
                                }
                            }
                            out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
                        }
                        _ => return None,
                    }
                }
                _ => {
                    // 逐字节拼 UTF-8：源串本身合法，直接推字符更稳。
                    let start = self.i - 1;
                    let len = utf8_len(c);
                    let end = (start + len).min(self.b.len());
                    if let Ok(s) = std::str::from_utf8(&self.b[start..end]) {
                        out.push_str(s);
                    }
                    self.i = end;
                }
            }
        }
        None
    }
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// 解析 JSON 文本（`serde_json` 语义的子集）。
pub fn parse_json(s: &str) -> Option<J> {
    let mut p = P::new(s);
    let v = p.value()?;
    p.ws();
    // 尾部还有东西就是坏消息：这里原来是两个分支都返回 Some(v)，
    // 等于把"多余的尾巴"当空气，`{...}garbage` 会被当成合法 JSON-RPC 报文。
    if p.i == p.b.len() {
        Some(v)
    } else {
        None
    }
}

// ---------------------------------------------------------------- 序列化

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

/// 序列化回文本。
pub fn dump(v: &J) -> String {
    match v {
        J::Null => "null".into(),
        J::Bool(b) => b.to_string(),
        J::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                format!("{}", *n as i64)
            } else {
                format!("{n}")
            }
        }
        J::Str(s) => format!("\"{}\"", esc(s)),
        J::Arr(a) => format!(
            "[{}]",
            a.iter().map(dump).collect::<Vec<_>>().join(",")
        ),
        J::Obj(kv) => format!(
            "{{{}}}",
            kv.iter()
                .map(|(k, v)| format!("\"{}\":{}", esc(k), dump(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

// ---------------------------------------------------------------- 诊断

/// 语法级诊断：`(行, 列, 严重度, 消息)`。列固定 0——LSP 里 0 就是行首。
fn syntax_diags(src: &str) -> Vec<(u32, String)> {
    match crate::lexer::lex(src) {
        Err(e) => vec![(e.line, format!("[PN-L001] {}", e.msg))],
        Ok(_) => match crate::parser::parse_program("<lsp>", src) {
            Ok(_) => Vec::new(),
            Err(ds) => ds
                .into_iter()
                .map(|d| (d.line, format!("[{}] {}", d.code, d.msg)))
                .collect(),
        },
    }
}

// ---------------------------------------------------------------- 主循环

struct Doc {
    text: String,
}

fn read_message<R: BufRead>(r: &mut R) -> Option<String> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let t = line.trim_end();
        if t.is_empty() {
            break;
        }
        if let Some(rest) = t.strip_prefix("Content-Length:") {
            len = rest.trim().parse::<usize>().ok();
        }
    }
    let n = len?;
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).to_string())
}

fn send(out: &mut impl Write, body: &J) {
    let s = dump(body);
    let _ = write!(out, "Content-Length: {}\r\n\r\n{}", s.as_bytes().len(), s);
    let _ = out.flush();
}

fn uri_of(req: &J) -> Option<String> {
    req.get("params")?
        .get("textDocument")?
        .get("uri")?
        .as_str()
        .map(|s| s.to_string())
}

fn pos_of(req: &J) -> (u32, u32) {
    let p = req.get("params").and_then(|p| p.get("position"));
    let line = p.and_then(|p| p.get("line")).and_then(|n| n.as_num()).unwrap_or(0.0);
    let ch = p
        .and_then(|p| p.get("character"))
        .and_then(|n| n.as_num())
        .unwrap_or(0.0);
    (line as u32, ch as u32)
}

/// 光标处的标识符：所在行按非标识符字符切分后取命中的那一段。
fn word_at(text: &str, line: u32, ch: u32) -> Option<(String, usize, usize)> {
    let l = text.lines().nth(line as usize)?;
    let chars: Vec<char> = l.chars().collect();
    let mut i = (ch as usize).min(chars.len());
    // 光标常停在词尾，先往左收一格。
    if i > 0 && (i == chars.len() || !is_ident(chars[i])) {
        i -= 1;
    }
    let ident = |c: char| c.is_alphanumeric() || c == '_';
    if chars.get(i).copied().map(ident) != Some(true) {
        return None;
    }
    let mut s = i;
    while s > 0 && ident(chars[s - 1]) {
        s -= 1;
    }
    let mut e = i;
    while e < chars.len() && ident(chars[e]) {
        e += 1;
    }
    Some((chars[s..e].iter().collect(), s, e))
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 进 LSP 主循环：从 stdin 读 `Content-Length` 报文，处理后写回 stdout。
///
/// 阻塞式单线程：一次一个请求。编辑器侧本来就是串行发请求，
/// 多线程只会带来“诊断和编辑竞争”的复杂度。
pub fn serve() -> i32 {
    let stdin = std::io::stdin();
    let mut r = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut docs: HashMap<String, Doc> = HashMap::new();
    let mut diag_ver: HashMap<String, i64> = HashMap::new();

    while let Some(raw) = read_message(&mut r) {
        let Some(req) = parse_json(&raw) else {
            eprintln!("[pnb-lsp] 不认识的 JSON，已忽略");
            continue;
        };
        let method = req.get("method").and_then(|m| m.as_str()).unwrap_or("");
        let id = req.get("id").cloned();
        let reply = |out: &mut std::io::StdoutLock, result: J| {
            if let Some(id) = id.clone() {
                send(out, &J::Obj(vec![("jsonrpc".into(), J::Str("2.0".into())), ("id".into(), id), ("result".into(), result)]));
            }
        };
        match method {
            "initialize" => {
                reply(
                    &mut out,
                    J::Obj(vec![
                        (
                            "capabilities".into(),
                            J::Obj(vec![
                                ("textDocumentSync".into(), J::Num(1.0)),
                                ("definitionProvider".into(), J::Bool(true)),
                                ("hoverProvider".into(), J::Bool(true)),
                                (
                                    "documentSymbolProvider".into(),
                                    J::Bool(true),
                                ),
                            ]),
                        ),
                        (
                            "serverInfo".into(),
                            J::Obj(vec![
                                ("name".into(), J::Str("pnb-lsp".into())),
                                (
                                    "version".into(),
                                    J::Str(env!("CARGO_PKG_VERSION").into()),
                                ),
                            ]),
                        ),
                    ]),
                );
            }
            "initialized" => {}
            "shutdown" => reply(&mut out, J::Null),
            "exit" => return 0,
            "textDocument/didOpen" | "textDocument/didChange" => {
                let Some(uri) = uri_of(&req) else { continue };
                // 同步方式声明为 Full(1)：didChange 里直接取整份文本。
                let text = req
                    .get("params")
                    .and_then(|p| {
                        p.get("contentChanges")
                            .and_then(|c| c.as_arr())
                            .and_then(|a| a.last())
                            .and_then(|c| c.get("text"))
                            .and_then(|t| t.as_str())
                            .map(|s| s.to_string())
                            .or_else(|| {
                                p.get("textDocument")
                                    .and_then(|d| d.get("text"))
                                    .and_then(|t| t.as_str())
                                    .map(|s| s.to_string())
                            })
                    })
                    .unwrap_or_default();
                docs.insert(uri.clone(), Doc { text: text.clone() });
                let items: Vec<J> = syntax_diags(&text)
                    .into_iter()
                    .map(|(line, msg)| {
                        J::Obj(vec![
                            (
                                "range".into(),
                                J::Obj(vec![
                                    (
                                        "start".into(),
                                        J::Obj(vec![
                                            ("line".into(), J::Num(line.saturating_sub(1) as f64)),
                                            ("character".into(), J::Num(0.0)),
                                        ]),
                                    ),
                                    (
                                        "end".into(),
                                        J::Obj(vec![
                                            ("line".into(), J::Num(line.saturating_sub(1) as f64)),
                                            ("character".into(), J::Num(999.0)),
                                        ]),
                                    ),
                                ]),
                            ),
                            ("severity".into(), J::Num(1.0)),
                            ("source".into(), J::Str("pnb".into())),
                            ("message".into(), J::Str(msg)),
                        ])
                    })
                    .collect();
                let ver = diag_ver.entry(uri.clone()).or_insert(0);
                *ver += 1;
                send(
                    &mut out,
                    &J::Obj(vec![
                        ("jsonrpc".into(), J::Str("2.0".into())),
                        ("method".into(), J::Str("textDocument/publishDiagnostics".into())),
                        (
                            "params".into(),
                            J::Obj(vec![
                                ("uri".into(), J::Str(uri)),
                                ("version".into(), J::Num(*ver as f64)),
                                ("diagnostics".into(), J::Arr(items)),
                            ]),
                        ),
                    ]),
                );
            }
            "textDocument/definition" => {
                let Some(uri) = uri_of(&req) else { continue };
                let (line, ch) = pos_of(&req);
                let Some(doc) = docs.get(&uri) else {
                    reply(&mut out, J::Null);
                    continue;
                };
                let Some((word, _, _)) = word_at(&doc.text, line, ch) else {
                    reply(&mut out, J::Null);
                    continue;
                };
                // 同文件里找 `<word>(` 的定义行；找不到就回 null（不猜）。
                let mut found = None;
                for (i, l) in doc.text.lines().enumerate() {
                    let t = l.trim_start();
                    let is_decl = t.starts_with(&format!("fn {word}("))
                        || t.starts_with(&format!("async fn {word}("))
                        || t.starts_with(&format!("class {word}"))
                        || t.starts_with(&format!("struct {word}"))
                        || t.starts_with(&format!("interface {word}"))
                        || t.starts_with(&format!("enum {word}"));
                    if is_decl {
                        found = Some(i as u32);
                        break;
                    }
                }
                match found {
                    Some(l) => {
                        let target = J::Obj(vec![
                            ("uri".into(), J::Str(uri)),
                            (
                                "range".into(),
                                J::Obj(vec![
                                    (
                                        "start".into(),
                                        J::Obj(vec![
                                            ("line".into(), J::Num(l as f64)),
                                            ("character".into(), J::Num(0.0)),
                                        ]),
                                    ),
                                    (
                                        "end".into(),
                                        J::Obj(vec![
                                            ("line".into(), J::Num(l as f64)),
                                            ("character".into(), J::Num(999.0)),
                                        ]),
                                    ),
                                ]),
                            ),
                        ]);
                        reply(&mut out, J::Arr(vec![target]));
                    }
                    None => reply(&mut out, J::Null),
                }
            }
            "textDocument/hover" => {
                let Some(uri) = uri_of(&req) else { continue };
                let (line, ch) = pos_of(&req);
                let Some(doc) = docs.get(&uri) else {
                    reply(&mut out, J::Null);
                    continue;
                };
                let Some((word, _, _)) = word_at(&doc.text, line, ch) else {
                    reply(&mut out, J::Null);
                    continue;
                };
                let line_text = doc
                    .text
                    .lines()
                    .nth(line as usize)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let md = format!("`{word}`\n\n所在行：`{line_text}`");
                reply(
                    &mut out,
                    J::Obj(vec![(
                        "contents".into(),
                        J::Obj(vec![
                            ("kind".into(), J::Str("markdown".into())),
                            ("value".into(), J::Str(md)),
                        ]),
                    )]),
                );
            }
            "textDocument/documentSymbol" => {
                let Some(uri) = uri_of(&req) else { continue };
                let Some(doc) = docs.get(&uri) else {
                    reply(&mut out, J::Arr(Vec::new()));
                    continue;
                };
                let mut syms = Vec::new();
                for (i, l) in doc.text.lines().enumerate() {
                    let t = l.trim_start();
                    let kind = if t.starts_with("class ") {
                        Some(5.0)
                    } else if t.starts_with("struct ") || t.starts_with("interface ") {
                        Some(23.0)
                    } else if t.starts_with("enum ") {
                        Some(10.0)
                    } else if t.contains("fn ") && t.contains('(') {
                        Some(12.0)
                    } else {
                        None
                    };
                    let Some(k) = kind else { continue };
                    let name: String = t
                        .trim_start_matches("async ")
                        .split(|c: char| c == '(' || c == ' ' || c == '{')
                        .filter(|s| !s.is_empty() && *s != "fn")
                        .next()
                        .unwrap_or("?")
                        .to_string();
                    syms.push(J::Obj(vec![
                        ("name".into(), J::Str(name)),
                        ("kind".into(), J::Num(k)),
                        (
                            "range".into(),
                            J::Obj(vec![
                                (
                                    "start".into(),
                                    J::Obj(vec![
                                        ("line".into(), J::Num(i as f64)),
                                        ("character".into(), J::Num(0.0)),
                                    ]),
                                ),
                                (
                                    "end".into(),
                                    J::Obj(vec![
                                        ("line".into(), J::Num(i as f64)),
                                        ("character".into(), J::Num(999.0)),
                                    ]),
                                ),
                            ]),
                        ),
                    ]));
                }
                reply(&mut out, J::Arr(syms));
            }
            _ => {
                // 未实现的方法按 LSP 约定必须回错误，不然客户端会一直等。
                if let Some(id) = id {
                    send(
                        &mut out,
                        &J::Obj(vec![
                            ("jsonrpc".into(), J::Str("2.0".into())),
                            ("id".into(), id),
                            (
                                "error".into(),
                                J::Obj(vec![
                                    ("code".into(), J::Num(-32601.0)),
                                    (
                                        "message".into(),
                                        J::Str(format!("未实现：{method}")),
                                    ),
                                ]),
                            ),
                        ]),
                    );
                }
            }
        }
    }
    0
}

