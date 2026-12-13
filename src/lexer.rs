//! 词法分析。.pnb 与 .pnbi 共用同一套词法器：关键字按标识符文本在语法层识别，
//! 因此两门语言（本语言与投影文件语言）的保留字天然隔离（规范 8.5）。

#[derive(Clone, Debug, PartialEq)]
/// 记号的种类。字符串一律在词法阶段解码成 `String`/`Vec<u16>`，语法层不再处理转义。
pub enum Tok {
    Ident(String),
    Int(i64),
    /// 落在 `i64::MAX` 之上、`u64` 之内的字面量。位模式与 `Int(v as i64)`
    /// 相同，但要单独记着“它本来就是无符号的”，否则 `let u: uint = 0xFFFF…`
    /// 会被范围检查当成负数拒掉。
    UInt(u64),
    Float(f64),
    Str(String),
    /// 宽字符串字面量 L"..."，按 UTF-16 码元序列保存（规范 4.5）。
    WStr(Vec<u16>),
    /// 插值字符串 `$"…{expr}…"`：字面段与表达式源文本交替出现。
    InterpStr(Vec<InterpSeg>),
    /// `[Unsafe(CPP)] { ... }` 的原始 C++ 源文本；只在允许不安全代码后才进入语义分析。
    CppBlock(String),
    Sym(&'static str),
    Eof,
}

#[derive(Clone, Debug, PartialEq)]
/// 插值字符串的一段：字面段（已解码为 UTF-16）或待求值的表达式源码片段。
pub enum InterpSeg {
    /// 已解码的 UTF-16 字面段。
    Lit(Vec<u16>),
    /// `{…}` 内的表达式源文本，交给解析器递归解析。
    Expr(String),
}

#[derive(Clone, Debug)]
/// 带位置的记号。行号用于诊断；列号不存（诊断只报到行，够用且省内存）。
pub struct Token {
    pub tok: Tok,
    pub line: u32,
    /// 1 基列号。诊断目前只落行号（`diag` 结构没有列），列号留给
    /// IDE 的高亮定位与后续带列诊断使用。
    #[allow(dead_code)]
    pub col: u32,
}

impl Token {
    /// 是标识符就取出文本。
    pub fn ident(&self) -> Option<&str> {
        match &self.tok {
            Tok::Ident(s) => Some(s.as_str()),
            _ => None,
        }
    }
    /// 是不是指定名字的标识符（关键字判断也走这里：关键字按标识符文本在语法层识别）。
    pub fn is_ident(&self, s: &str) -> bool {
        matches!(&self.tok, Tok::Ident(x) if x == s)
    }
    /// 是不是指定符号（`{`、`->` 这类）。
    pub fn is_sym(&self, s: &str) -> bool {
        matches!(&self.tok, Tok::Sym(x) if *x == s)
    }
    /// 给诊断用的人话描述：`标识符 `foo`` / `符号 `{`` / `行尾`。
    pub fn describe(&self) -> String {
        match &self.tok {
            Tok::Ident(s) => format!("标识符 `{}`", s),
            Tok::Int(i) => format!("整数 `{}`", i),
            Tok::UInt(i) => format!("整数 `{}`", i),
            Tok::Float(f) => format!("浮点 `{}`", f),
            Tok::Str(_) => "字符串".into(),
            Tok::WStr(_) => "宽字符串".into(),
            Tok::InterpStr(_) => "插值字符串".into(),
            Tok::CppBlock(_) => "内联 C++ 块".into(),
            Tok::Sym(s) => format!("`{}`", s),
            Tok::Eof => "文件结尾".into(),
        }
    }
}

/// 词法错误：位置 + 说明。遇到第一个非法字符就停，不猜后面。
#[derive(Debug, Clone)]
pub struct LexError {
    pub line: u32,
    pub msg: String,
}

/// 把源码切成记号表。
///
/// 进去前先剥 BOM、把 CRLF 归一成 LF（行号才与编辑器一致）；
/// 插值字符串与 `.pnbi` 的字面段在这里就解码完，后面各层只面对值。
pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut line = 1u32;
    let mut col = 1u32;
    let mut out: Vec<Token> = Vec::new();

    macro_rules! bump {
        () => {{
            if chars[i] == '\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
            i += 1;
        }};
    }

    while i < chars.len() {
        let c = chars[i];
        // 空白：半角/全角空格、Tab、CR、以及文件头的 BOM 都直接跳过（A1）。
        // 中文输入法下极易打出全角空格（U+3000），它不是语法的一部分，
        // 把它当非法字符报错只会让人反复找不到"看不见的错"；NBSP（网页复制）
        // 同理。真正需要提醒的场合交给 IDE 的「全角空格」小标，不分级到错误。
        if c == '\n' || c.is_whitespace() || c == '\u{feff}' {
            bump!();
            continue;
        }
        // 注释
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                bump!();
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            bump!();
            bump!();
            loop {
                if i + 1 >= chars.len() {
                    return Err(LexError {
                        line,
                        msg: "块注释未闭合".into(),
                    });
                }
                if chars[i] == '*' && chars[i + 1] == '/' {
                    bump!();
                    bump!();
                    break;
                }
                bump!();
            }
            continue;
        }
        // `[Unsafe(CPP)] { ... }` 必须整块吞入，不能把 C++ 的括号/分号按 Penumbra 语法切碎。
        if c == '[' {
            if let Some(open) = unsafe_cpp_open_brace(&chars, i) {
                let start_line = line;
                let start_col = col;
                let Some((inner, close)) = scan_cpp_block(&chars, open) else {
                    return Err(LexError {
                        line: start_line,
                        msg: "内联 C++ 块未闭合".into(),
                    });
                };
                while i <= close {
                    bump!();
                }
                out.push(Token {
                    tok: Tok::CppBlock(inner),
                    line: start_line,
                    col: start_col,
                });
                continue;
            }
        }
        // 17.8：C# 形 `$"…{expr}…"` 硬错，只保留反引号模板串 `` `…${expr}…` ``。
        if c == '$' && i + 1 < chars.len() && chars[i + 1] == '"' {
            return Err(LexError {
                line,
                msg: "美元插值 `$\"…\"` 已取消；请写反引号模板串 `…${expr}…`"
                    .to_string(),
            });
        }
        // 反引号模板串 `` `…${expr}…` ``（JS 形）。
        if c == '`' {
            let start_line = line;
            let start_col = col;
            let (segs, ni, nline, ncol) = lex_interp(&chars, i, line, col, '`', false)?;
            i = ni;
            line = nline;
            col = ncol;
            out.push(Token {
                tok: Tok::InterpStr(segs),
                line: start_line,
                col: start_col,
            });
            continue;
        }
        // 宽字符串前缀统一为 `w"…"`（取 wide 的首字母）；C++ 的 `L"…"` 已废弃。
        if (c == 'L' || c == 'l')
            && i + 1 < chars.len()
            && chars[i + 1] == '"'
        {
            return Err(LexError {
                line,
                msg: "宽字符串前缀 `L\"…\"` 已废弃；统一写成 `w\"…\"`".into(),
            });
        }
        if (c == 'w' || c == 'W')
            && i + 1 < chars.len()
            && chars[i + 1] == '"'
        {
            let start_line = line;
            let start_col = col;
            bump!();
            let (text, ni, nline, ncol) = lex_string_body2(&chars, i, line, col)?;
            i = ni;
            line = nline;
            col = ncol;
            out.push(Token {
                tok: Tok::WStr(normalize_utf16(&text)),
                line: start_line,
                col: start_col,
            });
            continue;
        }
        // 字符串
        if c == '"' {
            let start_line = line;
            let (text, ni, nline, ncol) = lex_string_body2(&chars, i, line, col)?;
            i = ni;
            line = nline;
            col = ncol;
            out.push(Token {
                tok: Tok::Str(text),
                line: start_line,
                col,
            });
            continue;
        }
        // 标识符
        if c.is_alphabetic() || c == '_' {
            let sl = line;
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                bump!();
            }
            out.push(Token {
                tok: Tok::Ident(s),
                line: sl,
                col,
            });
            continue;
        }
        // 数字
        if c.is_ascii_digit() {
            let (tok, ni, nline, ncol) = lex_number(&chars, i, line, col)?;
            i = ni;
            line = nline;
            col = ncol;
            out.push(tok);
            continue;
        }
        // 符号
        let sl = line;
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        let three: String = chars[i..(i + 3).min(chars.len())].iter().collect();
        if three == "..=" {
            for _ in 0..3 {
                bump!();
            }
            out.push(Token {
                tok: Tok::Sym("..="),
                line: sl,
                col,
            });
            continue;
        }
        if three == "..." {
            for _ in 0..3 {
                bump!();
            }
            out.push(Token {
                tok: Tok::Sym("..."),
                line: sl,
                col,
            });
            continue;
        }
        let sym2: Option<&'static str> = match two.as_str() {
            "->" => Some("->"),
            "=>" => Some("=>"),
            "::" => Some("::"),
            "==" => Some("=="),
            "!=" => Some("!="),
            "<=" => Some("<="),
            ">=" => Some(">="),
            "&&" => Some("&&"),
            "||" => Some("||"),
            "++" => Some("++"),
            "--" => Some("--"),
            "+=" => Some("+="),
            "-=" => Some("-="),
            "*=" => Some("*="),
            "/=" => Some("/="),
            "%=" => Some("%="),
            ".." => Some(".."),
            _ => None,
        };
        if let Some(s) = sym2 {
            bump!();
            bump!();
            out.push(Token {
                tok: Tok::Sym(s),
                line: sl,
                col,
            });
            continue;
        }
        let sym1: Option<&'static str> = match c {
            '+' => Some("+"),
            '-' => Some("-"),
            '*' => Some("*"),
            '/' => Some("/"),
            '%' => Some("%"),
            '=' => Some("="),
            '<' => Some("<"),
            '>' => Some(">"),
            '!' => Some("!"),
            '&' => Some("&"),
            '.' => Some("."),
            ',' => Some(","),
            ':' => Some(":"),
            ';' => Some(";"),
            '?' => Some("?"),
            '(' => Some("("),
            ')' => Some(")"),
            '{' => Some("{"),
            '}' => Some("}"),
            '[' => Some("["),
            ']' => Some("]"),
            _ => None,
        };
        if let Some(s) = sym1 {
            bump!();
            out.push(Token {
                tok: Tok::Sym(s),
                line: sl,
                col,
            });
            continue;
        }
        return Err(LexError {
            line,
            msg: format!("无法识别的字符 `{}`", c),
        });
    }
    out.push(Token {
        tok: Tok::Eof,
        line,
        col,
    });
    Ok(out)
}

fn normalize_utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// 扫描 `$"…"` 与反引号模板串 `` `…` ``，返回字面段与表达式段。
///
/// `$"…"` 用 `{…}` 作占位符（C# 习惯），反引号用 `${…}`（JS 习惯）；
/// 两种写法都允许 `{{` / `}}` 表示字面花括号。表达式段内的嵌套花括号与字符串字面量
/// 会被配对跳过，因此 `$"x {f(\"}\")} y"` 不会提前结束。
fn lex_interp(
    chars: &[char],
    mut i: usize,
    line: u32,
    mut col: u32,
    quote: char,
    dollar_brace: bool,
) -> Result<(Vec<InterpSeg>, usize, u32, u32), LexError> {
    let start_line = line;
    if dollar_brace {
        debug_assert!(chars[i] == '$');
        i += 1;
        col += 1;
    }
    debug_assert!(chars[i] == quote);
    i += 1;
    col += 1;
    let mut segs = Vec::new();
    let mut lit = String::new();
    loop {
        if i >= chars.len() {
            return Err(LexError {
                line: start_line,
                msg: "插值字符串未闭合".into(),
            });
        }
        let c = chars[i];
        if c == quote {
            i += 1;
            col += 1;
            if !lit.is_empty() {
                segs.push(InterpSeg::Lit(normalize_utf16(&lit)));
            }
            return Ok((segs, i, line, col));
        }
        if c == '\n' {
            return Err(LexError {
                line: start_line,
                msg: "插值字符串中出现换行（模板串要换行请写 `\\n`）".into(),
            });
        }
        // 反引号模板串的占位符是 `${`，单独的 `$` 是普通字符。
        let bt_start = !dollar_brace
            && c == '$'
            && i + 1 < chars.len()
            && chars[i + 1] == '{';
        if c == '{' && dollar_brace {
            if i + 1 < chars.len() && chars[i + 1] == '{' {
                lit.push('{');
                i += 2;
                col += 2;
                continue;
            }
        } else if bt_start {
            // 落到下面的表达式扫描。
        } else if c == '{' || c == '}' {
            // 非占位符的花括号按字面处理，避免模板串里的 JSON/代码片段被误判。
            if c == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
                lit.push('}');
                i += 2;
                col += 2;
                continue;
            }
            lit.push(c);
            i += 1;
            col += 1;
            continue;
        } else {
            if c == '\\' {
                i += 1;
                col += 1;
                if i >= chars.len() {
                    return Err(LexError {
                        line: start_line,
                        msg: "插值字符串未闭合".into(),
                    });
                }
                match chars[i] {
                    'n' => lit.push('\n'),
                    't' => lit.push('\t'),
                    'r' => lit.push('\r'),
                    '0' => lit.push('\0'),
                    '\\' => lit.push('\\'),
                    '`' => lit.push('`'),
                    '$' => lit.push('$'),
                    o if o == quote => lit.push(quote),
                    other => {
                        lit.push('\\');
                        lit.push(other);
                    }
                }
                i += 1;
                col += 1;
                continue;
            }
            lit.push(c);
            i += 1;
            col += 1;
            continue;
        }
        // 到这里一定是占位符开头：`{`（dollar 形）或 `${`（反引号形）。
        if !lit.is_empty() {
            segs.push(InterpSeg::Lit(normalize_utf16(&lit)));
            lit.clear();
        }
        i += if dollar_brace { 1 } else { 2 };
        col += if dollar_brace { 1 } else { 2 };
        let mut raw = String::new();
        let mut depth = 1usize;
        while i < chars.len() {
            let e = chars[i];
            if e == '\n' {
                return Err(LexError {
                    line: start_line,
                    msg: "插值表达式不能跨行".into(),
                });
            }
            if e == '"' || e == '\'' {
                let q = e;
                raw.push(e);
                i += 1;
                col += 1;
                while i < chars.len() && chars[i] != q {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        raw.push(chars[i]);
                        raw.push(chars[i + 1]);
                        i += 2;
                        col += 2;
                        continue;
                    }
                    raw.push(chars[i]);
                    i += 1;
                    col += 1;
                }
                if i < chars.len() {
                    raw.push(q);
                    i += 1;
                    col += 1;
                }
                continue;
            }
            if e == '{' {
                depth += 1;
            } else if e == '}' {
                depth -= 1;
                if depth == 0 {
                    i += 1;
                    col += 1;
                    break;
                }
            }
            raw.push(e);
            i += 1;
            col += 1;
        }
        if depth != 0 {
            return Err(LexError {
                line: start_line,
                msg: "插值表达式缺少 `}`".into(),
            });
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(LexError {
                line: start_line,
                msg: "插值占位符为空".into(),
            });
        }
        segs.push(InterpSeg::Expr(trimmed.to_string()));
    }
}

fn lex_string_body2(
    chars: &[char],
    mut i: usize,
    line: u32,
    mut col: u32,
) -> Result<(String, usize, u32, u32), LexError> {
    let start_line = line;
    debug_assert!(chars[i] == '"');
    col += 1;
    i += 1;
    let mut s = String::new();
    loop {
        if i >= chars.len() {
            return Err(LexError {
                line: start_line,
                msg: "字符串未闭合".into(),
            });
        }
        let c = chars[i];
        if c == '"' {
            i += 1;
            col += 1;
            return Ok((s, i, line, col));
        }
        if c == '\n' {
            return Err(LexError {
                line: start_line,
                msg: "字符串中出现换行".into(),
            });
        }
        if c == '\\' {
            i += 1;
            col += 1;
            if i >= chars.len() {
                return Err(LexError {
                    line: start_line,
                    msg: "字符串未闭合".into(),
                });
            }
            let e = chars[i];
            match e {
                'n' => s.push('\n'),
                't' => s.push('\t'),
                'r' => s.push('\r'),
                '0' => s.push('\0'),
                '\\' => s.push('\\'),
                '"' => s.push('"'),
                'x' => {
                    i += 1;
                    col += 1;
                    let mut hex = String::new();
                    while i < chars.len() && chars[i].is_ascii_hexdigit() && hex.len() < 2 {
                        hex.push(chars[i]);
                        i += 1;
                        col += 1;
                    }
                    let v = u32::from_str_radix(&hex, 16).map_err(|_| LexError {
                        line: start_line,
                        msg: "\\x 转义需要两位十六进制".into(),
                    })?;
                    if let Some(ch) = char::from_u32(v) {
                        s.push(ch);
                    }
                }
                'u' => {
                    i += 1;
                    col += 1;
                    if i < chars.len() && chars[i] == '{' {
                        i += 1;
                        col += 1;
                        let mut hex = String::new();
                        while i < chars.len() && chars[i] != '}' {
                            hex.push(chars[i]);
                            i += 1;
                            col += 1;
                        }
                        if i >= chars.len() {
                            return Err(LexError {
                                line: start_line,
                                msg: "\\u{...} 未闭合".into(),
                            });
                        }
                        i += 1;
                        col += 1;
                        let v = u32::from_str_radix(&hex, 16).map_err(|_| LexError {
                            line: start_line,
                            msg: "\\u{...} 需要十六进制".into(),
                        })?;
                        if let Some(ch) = char::from_u32(v) {
                            s.push(ch);
                        }
                    }
                }
                _ => s.push(e),
            }
            i += 1;
            col += 1;
            continue;
        }
        s.push(c);
        i += 1;
        col += 1;
    }
}

/// 整数字面量统一走 64 位无符号解析：`uint` 的上半段
/// （0x8000_0000_0000_0000 以上）是合法值，只有超过 `u64::MAX`
/// 才算词法错误。落在 `i64` 范围内的仍记 `Int`，保持既有折叠路径不变。
fn int_token(s: &str, radix: u32) -> Result<Tok, ()> {
    if s.is_empty() {
        return Err(());
    }
    let v = u64::from_str_radix(s, radix).map_err(|_| ())?;
    Ok(if v <= i64::MAX as u64 {
        Tok::Int(v as i64)
    } else {
        Tok::UInt(v)
    })
}

fn lex_number(
    chars: &[char],
    mut i: usize,
    line: u32,
    mut col: u32,
) -> Result<(Token, usize, u32, u32), LexError> {
    let sl = line;
    let start = i;
    let mut is_float = false;
    if chars[i] == '0' && i + 1 < chars.len() && (chars[i + 1] == 'x' || chars[i + 1] == 'X') {
        i += 2;
        col += 2;
        let mut s = String::new();
        while i < chars.len() && (chars[i].is_ascii_hexdigit() || chars[i] == '_') {
            if chars[i] != '_' {
                s.push(chars[i]);
            }
            i += 1;
            col += 1;
        }
        let v = int_token(&s, 16).map_err(|_| LexError {
            line: sl,
            msg: format!("非法十六进制字面量 `{}`", s),
        })?;
        return Ok((
            Token {
                tok: v,
                line: sl,
                col,
            },
            i,
            line,
            col,
        ));
    }
    if chars[i] == '0' && i + 1 < chars.len() && (chars[i + 1] == 'b' || chars[i + 1] == 'B') {
        i += 2;
        col += 2;
        let mut s = String::new();
        while i < chars.len() && (chars[i] == '0' || chars[i] == '1' || chars[i] == '_') {
            if chars[i] != '_' {
                s.push(chars[i]);
            }
            i += 1;
            col += 1;
        }
        let v = int_token(&s, 2).map_err(|_| LexError {
            line: sl,
            msg: format!("非法二进制字面量 `{}`", s),
        })?;
        return Ok((
            Token {
                tok: v,
                line: sl,
                col,
            },
            i,
            line,
            col,
        ));
    }
    let mut s = String::new();
    while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
        if chars[i] != '_' {
            s.push(chars[i]);
        }
        i += 1;
        col += 1;
    }
    if i < chars.len() && chars[i] == '.' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit() {
        is_float = true;
        s.push('.');
        i += 1;
        col += 1;
        while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '_') {
            if chars[i] != '_' {
                s.push(chars[i]);
            }
            i += 1;
            col += 1;
        }
    }
    if i < chars.len() && (chars[i] == 'e' || chars[i] == 'E') {
        is_float = true;
        s.push('e');
        i += 1;
        col += 1;
        if i < chars.len() && (chars[i] == '+' || chars[i] == '-') {
            s.push(chars[i]);
            i += 1;
            col += 1;
        }
        while i < chars.len() && chars[i].is_ascii_digit() {
            s.push(chars[i]);
            i += 1;
            col += 1;
        }
    }
    let _ = start;
    if is_float {
        let v: f64 = s.parse().map_err(|_| LexError {
            line: sl,
            msg: format!("非法浮点字面量 `{}`", s),
        })?;
        Ok((
            Token {
                tok: Tok::Float(v),
                line: sl,
                col,
            },
            i,
            line,
            col,
        ))
    } else {
        let v: u64 = s.parse().map_err(|_| LexError {
            line: sl,
            msg: format!("非法整数字面量 `{}`", s),
        })?;
        Ok((
            Token {
                tok: if v <= i64::MAX as u64 {
                    Tok::Int(v as i64)
                } else {
                    Tok::UInt(v)
                },
                line: sl,
                col,
            },
            i,
            line,
            col,
        ))
    }
}

/// 匹配 `[Unsafe(CPP)]` 头，返回其后的 `{` 下标。
fn unsafe_cpp_open_brace(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    let skip_ws = |mut p: usize| {
        while p < chars.len() && chars[p].is_whitespace() {
            p += 1;
        }
        p
    };
    let eat = |p: usize, word: &str| -> Option<usize> {
        let n = word.chars().count();
        if p + n <= chars.len()
            && chars[p..p + n]
                .iter()
                .collect::<String>()
                .eq_ignore_ascii_case(word)
        {
            Some(p + n)
        } else {
            None
        }
    };
    if chars.get(i) != Some(&'[') { return None; }
    i = skip_ws(i + 1);
    i = eat(i, "Unsafe")?;
    i = skip_ws(i);
    if chars.get(i) != Some(&'(') { return None; }
    i = skip_ws(i + 1);
    i = eat(i, "CPP")?;
    i = skip_ws(i);
    if chars.get(i) != Some(&')') { return None; }
    i = skip_ws(i + 1);
    if chars.get(i) != Some(&']') { return None; }
    i = skip_ws(i + 1);
    if chars.get(i) == Some(&'{') { Some(i) } else { None }
}

/// 从 `{` 开始读取到匹配的 `}`，保留原样 C++ 源；忽略字符串与注释中的括号。
fn scan_cpp_block(chars: &[char], open: usize) -> Option<(String, usize)> {
    let mut i = open + 1;
    let mut depth = 1usize;
    let mut out = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '"' || c == '\'' {
            let quote = c;
            out.push(c);
            i += 1;
            while i < chars.len() {
                let d = chars[i];
                out.push(d);
                if d == '\\' && i + 1 < chars.len() {
                    out.push(chars[i + 1]);
                    i += 2;
                    continue;
                }
                i += 1;
                if d == quote { break; }
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            out.push('/');
            out.push('*');
            i += 2;
            while i + 1 < chars.len() {
                if chars[i] == '*' && chars[i + 1] == '/' {
                    out.push('*');
                    out.push('/');
                    i += 2;
                    break;
                }
                out.push(chars[i]);
                i += 1;
            }
            continue;
        }
        if c == '{' {
            depth += 1;
            out.push(c);
            i += 1;
            continue;
        }
        if c == '}' {
            depth -= 1;
            if depth == 0 {
                return Some((out, i));
            }
            out.push(c);
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    None
}

