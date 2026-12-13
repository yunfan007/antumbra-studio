//! 词法层（规范 2 章、3 章）。
//!
//! 职责：字节流到 token 流，带行列号，处理注释、字符串插值、语句自动结束，
//! 以及两种块模式（花括号 / 缩进）的识别与互斥检查。
//!
//! 关于缩进块的处理方式：规范 3.2 说缩进不参与语义，3.6 说不解析 Python 的缩进块；
//! 但用户口径要求"两种模式，一个文件只用一种，混用报 K-S001"，且"两种写法编出的
//! UMBX 必须同构"。这里的做法是：缩进块在**词法层**被改写成花括号 —— 生成合成
//! `{` `}`，行号沿用原行号。这样语法层只有一种块，同构由构造保证，不需要两套解析器。

use crate::diag::{Diag, Sev};

/// 词法单元种类。运算符与关键字用字符串承载，避免为每个符号加一个变体。
#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Kw(&'static str),
    Ident(String),
    Int(String),
    /// 2.3：`c'x'` 字符字面量，存 Unicode 标量值
    Char(u32),
    Float(String),
    Dec(String),
    Str {
        text: String,
        interp: bool,
    },
    /// 2.3：`b"..."` 字节串字面量。内容已经是解过转义的原始字节，
    /// 进常量池时按"一字节一字符"的可逆映射存（见 codegen::kbytes）。
    Bytes(Vec<u8>),
    Op(&'static str),
    Newline,
    Eof,
}

impl Tok {
    /// 是不是运算符（按最长匹配查表用）。
    pub fn is_op(&self, s: &str) -> bool {
        matches!(self, Tok::Op(o) if *o == s)
    }
    /// 是不是关键字。
    pub fn is_kw(&self, s: &str) -> bool {
        matches!(self, Tok::Kw(k) if *k == s)
    }
}

/// 一个词法单元：种类 + 原文 + 位置。原文保留，注释与格式重排都要用。
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Tok,
    pub line: u32,
    pub col: u32,
}

/// 词法结果：词表 + 诊断 + 是否用了缩进块。
///
/// `indent_style` 决定后续是走花括号还是缩进语法；一个文件只允许一种。
pub struct LexOut {
    pub toks: Vec<Token>,
    pub diags: Vec<Diag>,
    /// 花括号块 / 缩进块；混用记 K-S001 后按花括号处理。
    pub indent_mode: bool,
}

const KEYWORDS: &[&str] = &[
    // 声明
    "space",
    "kind",
    "interface",
    "enum",
    "abstract",
    "static",
    "def",
    "async",
    "const",
    "type",
    "extern",
    "delegate",
    // 线性移交：`move x` 之后 x 不再可用（检查在 sema，运行期零成本）
    "move",
    "pub",
    // 类型
    "int",
    "int8",
    "int16",
    "int32",
    "uint",
    "uint8",
    "uint16",
    "uint32",
    "float",
    "float32",
    "decimal",
    "bool",
    "char",
    "str",
    "bytes",
    "void",
    "Var",
    "Handle",
    "own",
    "borrow",
    // 语句
    "if",
    "else",
    "while",
    "for",
    "in",
    "return",
    "break",
    "continue",
    "new",
    "self",
    "super",
    "deinit",
    "throw",
    "try",
    "catch",
    "finally",
    // 并发
    "await",
    "spawn",
    "group",
    "cancel",
    "timeout",
    // 常量
    "true",
    "false",
    "null",
];

/// 块头关键字：出现在行首、且以 `:` 或 `{` 结尾的那些。
const BLOCK_HEAD: &[&str] = &[
    "def",
    "if",
    "elif",
    "else",
    "while",
    "for",
    "space",
    "kind",
    "interface",
    "try",
    "catch",
    "finally",
    "with",
    "group",
    "match",
    "extern",
    "abstract",
    "static",
];

fn kw(s: &str) -> Option<&'static str> {
    KEYWORDS.iter().copied().find(|k| *k == s)
}

/// 宽度缩写：报 K-S011。
fn abbrev(s: &str) -> bool {
    matches!(
        s,
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64"
    )
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 把一个字符的 UTF-8 字节压进字面量缓冲区。
fn push_char(out: &mut Vec<u8>, c: char) {
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
}

/// 词法器状态：源码、当前位置、已产出的词、缩进栈。
pub struct Lexer<'a> {
    file: String,
    src: &'a [u8],
    text: &'a str,
    pos: usize,
    line: u32,
    col: u32,
    diags: Vec<Diag>,
    /// 表达式位置的括号深度：`(` `[` 与"表达式花括号"会让换行失效（3.3）。
    expr_depth: u32,
    /// 上一行是否以缩进块头（`:` 结尾）收尾，供缩进改写使用。
    line_indents: Vec<u32>,
    tabs_seen: bool,
    spaces_seen: bool,
    brace_headers: u32,
}

impl<'a> Lexer<'a> {
    /// 建一个词法器。`file` 只用于诊断里的文件名。
    pub fn new(file: &str, src: &'a str) -> Lexer<'a> {
        let mut line_indents = Vec::new();
        for l in src.split('\n') {
            let n = l.chars().take_while(|c| *c == ' ' || *c == '\t').count();
            line_indents.push(leading_width(l));
            let _ = n;
        }
        Lexer {
            file: file.to_string(),
            src: src.as_bytes(),
            text: src,
            pos: 0,
            line: 1,
            col: 1,
            diags: Vec::new(),
            expr_depth: 0,
            line_indents,
            tabs_seen: false,
            spaces_seen: false,
            brace_headers: 0,
        }
    }

    fn err(&mut self, code: &'static str, msg: impl Into<String>) {
        self.diags
            .push(Diag::new(&self.file, self.line, self.col, code, msg));
    }

    fn peek(&self) -> u8 {
        *self.src.get(self.pos).unwrap_or(&0)
    }
    fn peek_at(&self, n: usize) -> u8 {
        *self.src.get(self.pos + n).unwrap_or(&0)
    }
    fn bump(&mut self) -> u8 {
        let b = self.peek();
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
            self.col = 1;
        } else if b & 0xC0 != 0x80 {
            // UTF-8 续字节不推进列号，列号按字符算。
            self.col += 1;
        }
        b
    }

    /// 跑到结尾，返回词表与诊断。遇到不认识的字符记一条诊断后跳过一字节，不中断。
    pub fn run(mut self) -> LexOut {
        let mut toks: Vec<Token> = Vec::new();
        if self.src.starts_with(&[0xEF, 0xBB, 0xBF]) {
            // 规范 2.1：不带 BOM。带 BOM 按不合法源文件处理，但仍继续解析。
            // K-S101 的通用"改法"是查括号，对 BOM 没用，所以把真正该做的事写进正文。
            self.err(
                "K-S101",
                "源文件带了 UTF-8 BOM，规范要求不带：用编辑器另存为「UTF-8 无 BOM」再编",
            );
            self.pos = 3;
        }
        loop {
            // 跳过行内空白
            while matches!(self.peek(), b' ' | b'\t' | b'\r') {
                if self.peek() == b'\t' {
                    self.tabs_seen = true;
                }
                if self.peek() == b' ' {
                    self.spaces_seen = true;
                }
                self.bump();
            }
            let b = self.peek();
            if b == 0 {
                toks.push(Token {
                    kind: Tok::Eof,
                    line: self.line,
                    col: self.col,
                });
                break;
            }
            if b == b'\n' {
                let (l, c) = (self.line, self.col);
                self.bump();
                toks.push(Token {
                    kind: Tok::Newline,
                    line: l,
                    col: c,
                });
                continue;
            }
            if b == b'/' && self.peek_at(1) == b'/' {
                self.line_comment(&mut toks);
                continue;
            }
            if b == b'/' && self.peek_at(1) == b'*' {
                self.block_comment();
                continue;
            }
            // 字符串：可带 r / b / $ 前缀
            if let Some(()) = self.try_string(&mut toks) {
                continue;
            }
            if b.is_ascii_digit() {
                self.number(&mut toks);
                continue;
            }
            // 2.3：`c'x'` 是字符字面量（单个 Unicode 标量）。单引号本身仍是字符串，
            // 所以字符字面量只能靠这个前缀区分，和 b"" / r"" 是同一套前缀习惯。
            if b == b'c' && self.peek_at(1) == b'\'' {
                let (l, c) = (self.line, self.col);
                let before = toks.len();
                self.bump();
                self.string(&mut toks, false, false, false);
                if let Some(t) = toks.get_mut(before) {
                    if let Tok::Str { text, .. } = &t.kind {
                        let mut it = text.chars();
                        match (it.next(), it.next()) {
                            (Some(ch), None) => {
                                t.kind = Tok::Char(ch as u32);
                                t.line = l;
                                t.col = c;
                            }
                            _ => {
                                self.diags.push(Diag::new(
                                    &self.file,
                                    l,
                                    c,
                                    "K-S101",
                                    "字符字面量必须正好一个字符，要字符串就写单引号或双引号",
                                ));
                            }
                        }
                    }
                }
                continue;
            }
            if b.is_ascii_alphabetic() || b == b'_' {
                self.ident(&mut toks);
                continue;
            }
            if b == b'"' || b == b'\'' {
                self.string(&mut toks, false, false, false);
                continue;
            }
            self.op(&mut toks);
        }

        // 块模式判定：同一文件里两种块头都出现，就是混用。
        // 缩进块头 = 行首是块关键字且整行以 `:` 收尾。
        let indent_headers = count_indent_headers(&toks);
        let mixed = indent_headers > 0 && self.brace_headers > 0;
        let indent_mode = indent_headers > 0 && self.brace_headers == 0;
        if mixed {
            self.diags.push(Diag::new(
                &self.file,
                1,
                1,
                "K-S001",
                "这个文件里既有以 `:` 结尾的缩进块头，也有 `{` 开头的花括号块",
            ));
        }
        if self.tabs_seen && self.spaces_seen {
            self.diags.push(Diag::new(
                &self.file,
                1,
                1,
                "K-S040",
                "同一文件里同时出现制表符与空格缩进",
            ));
        }

        let toks = mark_newlines(toks);
        let mut toks = toks;
        if indent_mode {
            let (t, mut d) =
                rewrite_indent(&self.file, std::mem::take(&mut toks), &self.line_indents);
            toks = t;
            self.diags.append(&mut d);
        }

        LexOut {
            toks,
            diags: self.diags,
            indent_mode,
        }
    }

    fn line_comment(&mut self, _toks: &mut Vec<Token>) {
        // 5.6：`///` 是文档注释，和 `//` 一样在词法层吞掉——语义层要核对
        // `@param/@returns/@throws`（K-T071），`kc doc` 要抽摘要，两边都直接读源码行，
        // 不需要把注释变成 token（早先留了一个 Op("///")，结果语法层把它当语句，见 K-S101）。
        while self.peek() != 0 && self.peek() != b'\n' {
            self.bump();
        }
    }

    fn block_comment(&mut self) {
        let (l, c) = (self.line, self.col);
        self.bump();
        self.bump();
        let mut depth = 1;
        while self.peek() != 0 {
            if self.peek() == b'/' && self.peek_at(1) == b'*' {
                depth += 1;
                if depth == 2 {
                    self.diags.push(Diag::new(
                        &self.file,
                        self.line,
                        self.col,
                        "K-S030",
                        "块注释里又开了一层 /*",
                    ));
                }
                self.bump();
                self.bump();
                continue;
            }
            if self.peek() == b'*' && self.peek_at(1) == b'/' {
                depth -= 1;
                self.bump();
                self.bump();
                if depth == 0 {
                    break;
                }
                continue;
            }
            self.bump();
        }
        if depth != 0 {
            self.diags
                .push(Diag::new(&self.file, l, c, "K-S101", "块注释没有闭合"));
        }
    }

    fn try_string(&mut self, toks: &mut Vec<Token>) -> Option<()> {
        let mut i = 0;
        let mut raw = false;
        let mut bytes = false;
        let mut interp = false;
        loop {
            match self.peek_at(i) {
                b'r' | b'R' if !raw => {
                    raw = true;
                    i += 1;
                }
                b'b' | b'B' if !bytes => {
                    bytes = true;
                    i += 1;
                }
                b'$' if !interp => {
                    interp = true;
                    i += 1;
                }
                b'"' | b'\'' => break,
                _ => return None,
            }
        }
        // 前缀必须紧邻引号，否则是普通标识符。
        for _ in 0..i {
            self.bump();
        }
        if bytes && interp {
            // 字节串没有"插值"的语义：`$b"..."` 里 `{expr}` 求出来是 str，
            // 拼进字节串要么隐式转码要么报错，两条路都别扭。直接禁。
            self.diags.push(Diag::new(
                &self.file,
                self.line,
                self.col,
                "K-S101",
                "字节串字面量不能插值：`$b\"...\"` 不成立，先拼好字符串再转字节",
            ));
        }
        self.string(toks, interp && !raw && !bytes, raw, bytes);
        Some(())
    }

    fn string(&mut self, toks: &mut Vec<Token>, interp: bool, raw: bool, bytes: bool) {
        let quote = self.peek();
        let (l, c) = (self.line, self.col);
        self.bump();
        let triple = self.peek() == quote && self.peek_at(1) == quote;
        if triple {
            self.bump();
            self.bump();
        }
        // 2.3：字面量先攒字节，收尾时按 str / bytes 决定去处。
        // 攒字节而不是攒 String 是为了让 `b"\xff\xfe"` 这种任意字节串也成立。
        let mut out: Vec<u8> = Vec::new();
        // 插值里的表达式可以带引号：`$"x {m.get("k")}"`，花括号内不认字符串结束
        let mut depth = 0i32;
        loop {
            let b = self.peek();
            if interp && depth > 0 && b == b'{' {
                depth += 1;
                out.push(b'{');
                self.bump();
                continue;
            }
            if interp && depth > 0 && b == b'}' {
                depth -= 1;
                out.push(b'}');
                self.bump();
                continue;
            }
            if b == 0 {
                self.diags
                    .push(Diag::new(&self.file, l, c, "K-S101", "字符串没有闭合"));
                break;
            }
            if !triple && b == b'\n' {
                self.diags.push(Diag::new(
                    &self.file,
                    l,
                    c,
                    "K-S101",
                    "单行字符串里出现了换行",
                ));
                break;
            }
            if b == quote && !(interp && depth > 0) {
                if triple {
                    if self.peek_at(1) == quote && self.peek_at(2) == quote {
                        self.bump();
                        self.bump();
                        self.bump();
                        break;
                    }
                    out.push(self.bump());
                    continue;
                }
                self.bump();
                break;
            }
            if b == b'\\' && !raw {
                self.bump();
                let e = self.bump();
                // \xNN：写一个字节。字节串靠它表达任意二进制，普通字符串靠它
                // 写非 ASCII 的 UTF-8 字节（拼不成字符就报 K-S101）。
                if e == b'x' {
                    let h1 = hex_val(self.peek());
                    let h2 = hex_val(self.peek_at(1));
                    match (h1, h2) {
                        (Some(hi), Some(lo)) => {
                            self.bump();
                            self.bump();
                            out.push(hi * 16 + lo);
                        }
                        _ => {
                            self.diags.push(Diag::new(
                                &self.file,
                                l,
                                c,
                                "K-S101",
                                "\\x 后面要跟两个十六进制数字",
                            ));
                        }
                    }
                    continue;
                }
                let ch = match e {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'\\' => '\\',
                    b'"' => '"',
                    b'\'' => '\'',
                    b'0' => '\0',
                    other => {
                        // 不认识就报：静默留下那个字符的话，`"C:\temp"` 里的 \t 变成制表符、
                        // `"a\q"` 里的 \q 变成 q，两种都不会有任何提示，最难查。
                        self.diags.push(Diag::new(
                            &self.file,
                            l,
                            c,
                            "K-S101",
                            format!(
                                "不认识的转义 \\{}：转义表是 \\n \\t \\r \\\\ \\\" \\' \\0 与 \\xNN",
                                (other as char).escape_default()
                            ),
                        ));
                        other as char
                    }
                };
                push_char(&mut out, ch);
                continue;
            }
            if interp && b == b'{' && self.peek_at(1) != b'{' {
                depth += 1;
                out.push(b'{');
                self.bump();
                continue;
            }
            if interp && b == b'{' && self.peek_at(1) == b'{' {
                self.bump();
                self.bump();
                // 原样保留两个花括号，由语法层决定它是字面量还是插值
                out.extend_from_slice(b"{{");
                continue;
            }
            if interp && b == b'}' && self.peek_at(1) == b'}' {
                self.bump();
                self.bump();
                out.extend_from_slice(b"}}");
                continue;
            }
            let start = self.pos;
            self.bump();
            // 原样搬运一个 UTF-8 字符
            while self.pos < self.src.len() && self.src[self.pos] & 0xC0 == 0x80 {
                self.pos += 1;
            }
            out.extend_from_slice(&self.src[start..self.pos]);
        }
        if bytes {
            // 字节串进常量池要靠"一个字节一个字符"的可逆映射，
            // 常量池才不用为二进制另开一张表（见 codegen 的 kbytes）。
            toks.push(Token {
                kind: Tok::Bytes(out),
                line: l,
                col: c,
            });
            return;
        }
        match String::from_utf8(out) {
            Ok(text) => toks.push(Token {
                kind: Tok::Str { text, interp },
                line: l,
                col: c,
            }),
            Err(e) => {
                self.diags.push(Diag::new(
                    &self.file,
                    l,
                    c,
                    "K-S101",
                    "字符串里的 \\x 字节拼不成合法 UTF-8；要任意字节请写字节串 b\"...\"",
                ));
                toks.push(Token {
                    kind: Tok::Str {
                        text: String::from_utf8_lossy(e.as_bytes()).into_owned(),
                        interp,
                    },
                    line: l,
                    col: c,
                });
            }
        }
    }

    fn number(&mut self, toks: &mut Vec<Token>) {
        let (l, c) = (self.line, self.col);
        let start = self.pos;
        let radix_prefixed = self.peek() == b'0'
            && matches!(self.peek_at(1), b'x' | b'X' | b'b' | b'B' | b'o' | b'O');
        if radix_prefixed {
            self.bump();
            self.bump();
            while self.peek().is_ascii_alphanumeric() || self.peek() == b'_' {
                self.bump();
            }
            let raw = String::from_utf8_lossy(&self.src[start..self.pos]).to_string();
            toks.push(Token {
                kind: Tok::Int(raw),
                line: l,
                col: c,
            });
            return;
        }
        while self.peek().is_ascii_digit() || self.peek() == b'_' {
            self.bump();
        }
        let mut is_float = false;
        if self.peek() == b'.' && self.peek_at(1).is_ascii_digit() {
            is_float = true;
            self.bump();
            while self.peek().is_ascii_digit() || self.peek() == b'_' {
                self.bump();
            }
        } else if self.peek() == b'.' && self.peek_at(1) != b'.' {
            // 1. 不合法（2.3）：点后面必须跟数字。
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S101",
                "浮点字面量的小数点后面必须有数字，写 1.0 而不是 1.",
            ));
        }
        if matches!(self.peek(), b'e' | b'E') {
            is_float = true;
            self.bump();
            if matches!(self.peek(), b'+' | b'-') {
                self.bump();
            }
            while self.peek().is_ascii_digit() || self.peek() == b'_' {
                self.bump();
            }
        }
        let raw = String::from_utf8_lossy(&self.src[start..self.pos]).to_string();
        if self.peek() == b'd' && is_float {
            self.bump();
            toks.push(Token {
                kind: Tok::Dec(raw),
                line: l,
                col: c,
            });
            return;
        }
        toks.push(Token {
            kind: if is_float {
                Tok::Float(raw)
            } else {
                Tok::Int(raw)
            },
            line: l,
            col: c,
        });
    }

    /// 标识符是否处在类型位置：后面（跳过空白与换行）紧跟另一个名字，或泛型/可空/切片修饰。
    /// `int8 i8 = ...` 里 `i8` 后面是 `=`，不是类型位置；`f32 x` 里 `f32` 后面是标识符，是。
    fn at_type_position(&self) -> bool {
        let mut i = self.pos;
        while i < self.src.len() && (self.src[i] as char).is_whitespace() {
            i += 1;
        }
        match self.src.get(i) {
            Some(b) => (*b as char).is_alphanumeric() || matches!(*b, b'_' | b'<' | b'[' | b'?'),
            None => false,
        }
    }

    fn ident(&mut self, toks: &mut Vec<Token>) {
        let (l, c) = (self.line, self.col);
        let start = self.pos;
        while self.peek().is_ascii_alphanumeric() || self.peek() == b'_' {
            self.bump();
        }
        let s = String::from_utf8_lossy(&self.src[start..self.pos]).to_string();
        // 4.2：`i32`/`f64` 这类缩写只在类型位置拒收。判据是"后面还跟着名字或类型修饰"，
        // 否则它就是一个普通标识符——`int i64 = 1` 和 `f32(1.5)` 不该被当成类型名骂一顿。
        if abbrev(&s) && self.at_type_position() {
            let long = match s.as_str() {
                "i8" => "int8",
                "i16" => "int16",
                "i32" => "int32",
                "i64" => "int",
                "u8" => "uint8",
                "u16" => "uint16",
                "u32" => "uint32",
                "u64" => "uint",
                "f32" => "float32",
                _ => "float",
            };
            let mut d = Diag::new(
                &self.file,
                l,
                c,
                "K-S011",
                format!("`{s}` 不是本语言的类型名"),
            );
            // 码表的通用文案一律建议 int32，对 `f32 x` 是说错话：按实际缩写给长名。
            d.fix = Some((
                format!("改成 `{long}`"),
                "类型位置写长名，变量名不受限".into(),
            ));
            self.diags.push(d);
            toks.push(Token {
                kind: Tok::Ident(long.to_string()),
                line: l,
                col: c,
            });
            return;
        }
        match kw(&s) {
            Some(k) => toks.push(Token {
                kind: Tok::Kw(k),
                line: l,
                col: c,
            }),
            None => toks.push(Token {
                kind: Tok::Ident(s),
                line: l,
                col: c,
            }),
        }
    }

    fn op(&mut self, toks: &mut Vec<Token>) {
        const OPS: &[&str] = &[
            "??=", "<<=", ">>=", "...", "?.", "??", "**", "++", "--", "+=", "-=", "*=", "/=", "%=",
            "==", "!=", "<=", ">=", "<<", ">>", "&&", "||", "->", ":=", "..", "=", "+", "-", "*",
            "/", "%", "<", ">", "!", "~", "&", "|", "^", "?", "(", ")", "[", "]", "{", "}", ",",
            ".", ":", ";", "@",
        ];
        let (l, c) = (self.line, self.col);
        if !self.text.is_char_boundary(self.pos) {
            // 兜底：位置落在多字节字符中间时按字节推到边界，绝不让切片 panic
            self.pos += 1;
            return;
        }
        let rest = &self.text[self.pos..];
        for o in OPS {
            if rest.starts_with(o) {
                for _ in 0..o.len() {
                    self.bump();
                }
                // 括号深度：`{` 只有在表达式位置才让换行失效。
                match *o {
                    "(" | "[" => self.expr_depth += 1,
                    ")" | "]" => self.expr_depth = self.expr_depth.saturating_sub(1),
                    "{" => {
                        if expr_position(toks) {
                            self.expr_depth += 1;
                        } else {
                            self.brace_headers += 1;
                        }
                    }
                    "}" => self.expr_depth = self.expr_depth.saturating_sub(1),
                    _ => {}
                }
                toks.push(Token {
                    kind: Tok::Op(o),
                    line: l,
                    col: c,
                });
                return;
            }
        }
        // 未识别的字符：报一次，跳过**一个完整字符**（按字节跳会掉进多字节字符中间，
        // 下一轮切片的 `&self.text[pos..]` 直接 panic —— 中文注释就是这么炸的）。
        let ch = self.text[self.pos..].chars().next().unwrap_or('\u{fffd}');
        if ch.is_ascii() {
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S101",
                format!("`{}` 不是本语言的符号", ch.escape_default()),
            ));
            self.pos += ch.len_utf8();
            self.col += 1;
        } else {
            // 非 ASCII：多半是一行中文注释写成了 `#`。报一条，吞掉整行，
            // 别把每个汉字都单独报一遍。
            self.diags.push(Diag::new(
                &self.file,
                l,
                c,
                "K-S101",
                format!(
                    "`{ch}` 不是本语言的符号：标识符与关键字只收 ASCII；注释用 `//`、文档注释用 `///`"
                ),
            ));
            while self.peek() != 0 && self.peek() != b'\n' {
                self.bump();
            }
        }
    }
}

fn expr_position(toks: &[Token]) -> bool {
    match toks.last().map(|t| &t.kind) {
        None => true,
        Some(Tok::Op(o)) => matches!(
            *o,
            "=" | ":=" | "(" | "[" | "," | ":" | "return" | "??" | "+" | "-" | "*" | "/" | "|"
        ),
        Some(Tok::Kw(k)) => matches!(*k, "return" | "in" | "throw"),
        _ => false,
    }
}

fn leading_width(line: &str) -> u32 {
    let mut w = 0;
    for ch in line.chars() {
        match ch {
            ' ' => w += 1,
            '\t' => w += 4,
            _ => break,
        }
    }
    w
}

/// 标记逻辑换行：括号内、行尾运算符、下一行以 . ) ] 开头，都不算语句结束（3.3）。
fn mark_newlines(mut toks: Vec<Token>) -> Vec<Token> {
    let n = toks.len();
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let t = toks[i].kind.clone();
        if t != Tok::Newline {
            out.push(Token {
                kind: t,
                line: toks[i].line,
                col: toks[i].col,
            });
            continue;
        }
        // 前一个非换行记号
        let prev = out.iter().rev().find(|t: &&Token| t.kind != Tok::Newline);
        let next = toks[i + 1..].iter().find(|t| t.kind != Tok::Newline);
        let prev_says_continue = match prev.map(|t| &t.kind) {
            // 只有"行尾是运算符或逗号"才算续行；分号、右括号、冒号都是结束。
            Some(Tok::Op(o)) => matches!(
                *o,
                "+" | "-"
                    | "*"
                    | "/"
                    | "%"
                    | "**"
                    | "=="
                    | "!="
                    | "<"
                    | "<="
                    | ">"
                    | ">="
                    | "<<"
                    | ">>"
                    | "&&"
                    | "||"
                    | "|"
                    | "^"
                    | "&"
                    | "??"
                    | "="
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "??="
                    | ","
                    | "."
                    | "?."
            ),
            Some(Tok::Kw(k)) => matches!(*k, "in"),
            _ => false,
        };
        let next_says_continue = match next.map(|t| &t.kind) {
            Some(Tok::Op(o)) => matches!(*o, "." | ")" | "]" | "?.") || *o == "&&" || *o == "||",
            _ => false,
        };
        if prev_says_continue || next_says_continue {
            continue; // 丢掉这个换行，语句继续
        }
        out.push(Token {
            kind: Tok::Newline,
            line: toks[i].line,
            col: toks[i].col,
        });
    }
    let _ = &mut toks;
    out
}

/// 缩进块改写成花括号块：合成 `{` `}`，行号沿用原行。
fn rewrite_indent(file: &str, toks: Vec<Token>, indents: &[u32]) -> (Vec<Token>, Vec<Diag>) {
    let mut diags = Vec::new();
    let mut out: Vec<Token> = Vec::new();
    let mut stack: Vec<u32> = vec![0];
    let mut pending_open = false; // 上一行是块头，等待下一行的缩进决定
    let mut prev_indent = 0u32;
    let mut i = 0;
    while i < toks.len() {
        // 收集一行
        let start = i;
        while i < toks.len() && toks[i].kind != Tok::Newline && toks[i].kind != Tok::Eof {
            i += 1;
        }
        let line_toks: Vec<Token> = toks[start..i].to_vec();
        let has_nl = i < toks.len() && toks[i].kind == Tok::Newline;
        if has_nl {
            i += 1;
        }
        let is_eof = i >= toks.len() || (line_toks.is_empty() && !has_nl);
        if line_toks.is_empty() {
            if has_nl {
                out.push(Token {
                    kind: Tok::Newline,
                    line: toks[start].line,
                    col: 1,
                });
            }
            if is_eof {
                break;
            }
            continue;
        }
        let line_no = line_toks[0].line;
        let indent = indents
            .get((line_no - 1) as usize)
            .copied()
            .unwrap_or(prev_indent);

        // 收尾：缩进变浅
        while indent < *stack.last().unwrap() {
            stack.pop();
            out.push(Token {
                kind: Tok::Op("}"),
                line: line_no,
                col: 1,
            });
            pending_open = false;
        }
        if indent > *stack.last().unwrap() {
            if pending_open {
                // 块头的 `{` 已经在上一行末尾落地，这里只记缩进层级。
                stack.push(indent);
                pending_open = false;
            } else {
                diags.push(Diag::new(
                    file,
                    line_no,
                    1,
                    "K-S042",
                    format!(
                        "这一行缩进 {indent}，上一行没有开新块（期望 {}）",
                        stack.last().unwrap()
                    ),
                ));
            }
        } else if pending_open {
            // 块头后面没有更深的一行：空块。
            out.push(Token {
                kind: Tok::Op("{"),
                line: line_no,
                col: 1,
            });
            out.push(Token {
                kind: Tok::Op("}"),
                line: line_no,
                col: 1,
            });
            diags.push(Diag::new(
                file,
                line_no.saturating_sub(1),
                1,
                "K-S041",
                "块头后面没有语句，是个空块",
            ));
        }

        // 块头的 `:` 换成 `{`
        let mut lt = line_toks;
        let mut header = false;
        if lt.len() >= 2 && lt.last().unwrap().kind == Tok::Op(":") {
            header = true;
            lt.pop();
        }
        let first_kw = lt.iter().find_map(|t| match &t.kind {
            Tok::Kw(k) => Some(*k),
            _ => None,
        });
        if header && !first_kw.map(|k| BLOCK_HEAD.contains(&k)).unwrap_or(false) {
            diags.push(Diag::new(
                file,
                line_no,
                1,
                "K-S101",
                "这一行以 `:` 结尾，但开头不是块头关键字",
            ));
        }
        if header {
            prev_indent = indent;
        }
        out.extend(lt);
        if header {
            // 块头本体先落地，`{` 跟在后面：else { ... } 而不是 { else ... }
            out.push(Token {
                kind: Tok::Op("{"),
                line: line_no,
                col: 1,
            });
            pending_open = true;
        }
        if has_nl {
            out.push(Token {
                kind: Tok::Newline,
                line: line_no,
                col: 1,
            });
        }
        if is_eof {
            break;
        }
    }
    while stack.len() > 1 {
        stack.pop();
        out.push(Token {
            kind: Tok::Op("}"),
            line: 0,
            col: 1,
        });
    }
    out.push(Token {
        kind: Tok::Eof,
        line: 0,
        col: 1,
    });
    let _ = Sev::Warn;
    (out, diags)
}

/// 统计"行首块关键字 + 行尾冒号"的行数（缩进块头）。
fn count_indent_headers(toks: &[Token]) -> u32 {
    let mut n = 0;
    let mut line_first: Option<&Tok> = None;
    let mut prev: Option<&Tok> = None;
    for t in toks {
        match &t.kind {
            Tok::Newline | Tok::Eof => {
                if let (Some(first), Some(p)) = (line_first, prev) {
                    let head_ok = match first {
                        Tok::Kw(k) => BLOCK_HEAD.contains(k),
                        Tok::Ident(s) => s == "else" || s == "elif",
                        _ => false,
                    };
                    if head_ok && p.is_op(":") {
                        n += 1;
                    }
                }
                line_first = None;
                prev = Some(&t.kind);
            }
            _ => {
                if line_first.is_none() {
                    line_first = Some(&t.kind);
                }
                prev = Some(&t.kind);
            }
        }
    }
    n
}

/// 一次性完成词法分析（`Lexer::new` + `run` 的便捷入口）。
pub fn lex(file: &str, src: &str) -> LexOut {
    Lexer::new(file, src).run()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<Tok> {
        lex("t.krt", src).toks.into_iter().map(|t| t.kind).collect()
    }

    #[test]
    fn 行尾运算符算续行() {
        let k = kinds("int x = 1 +\n2;\n");
        let newlines = k.iter().filter(|t| **t == Tok::Newline).count();
        assert_eq!(newlines, 1, "第一行不该结束语句");
    }

    #[test]
    fn 分号结尾不算续行() {
        let k = kinds("f();\ng();\n");
        let newlines = k.iter().filter(|t| **t == Tok::Newline).count();
        assert_eq!(newlines, 2);
    }

    #[test]
    fn 缩进块归一化成花括号() {
        let out = lex("t.krt", "def f() returns int:\n    return 1;\n");
        assert!(out.indent_mode);
        let opens = out.toks.iter().filter(|t| t.kind.is_op("{")).count();
        let closes = out.toks.iter().filter(|t| t.kind.is_op("}")).count();
        assert_eq!(opens, 1);
        assert_eq!(closes, 1);
    }

    #[test]
    fn 两种块混用报码() {
        let out = lex(
            "t.krt",
            "def f() returns int:\n    return 1;\ndef g() returns int {\n    return 2;\n}\n",
        );
        assert!(out.diags.iter().any(|d| d.code == "K-S001"));
    }

    #[test]
    fn 字符串前缀与插值() {
        let k = kinds("str s = $\"a{b}\";\n");
        assert!(k.iter().any(|t| matches!(t, Tok::Str { interp: true, .. })));
    }

    #[test]
    fn 宽度缩写报码() {
        let out = lex("t.krt", "i32 n = 0;\n");
        assert!(out.diags.iter().any(|d| d.code == "K-S011"));
    }
}
