//! `[Unsafe(CPP)]` 内联 C++ 的前端。
//!
//! 这里不做完整 C++ 解析，而是把“可在 Penumbra 字节码里表达”的 C++ 子集
//! 降成 Penumbra AST，再交给正常的 `sema` / `codegen`。之所以不直接生成
//! 字节码，是为了让语义检查（类型、控制流、返回值）仍然只走 Penumbra 自己的
//! 规则，unsafe 块不会绕过语言规则。
//!
//! 支持的子集（“标量 C++”）：
//! - 类型：`void` / `bool` / `char` / `short` / `int` / `long` / `float` / `double`，
//!   含 `unsigned` / `signed` 前缀与 `const` 限定；
//! - 表达式：`+ - * / %`、位运算 `& | ^ ~ << >>`、比较、`&& || !`、三元 `?:`、
//!   括号、函数调用、`(T)e` 与 `static_cast<T>(e)` 显式转换、`sizeof(T)`、
//!   整数/浮点/字符/字符串字面量、`true` / `false`；
//! - 语句：`if` / `else if` / `while` / `do … while` / `for`、
//!   `switch`（整数 `case` + `default`，带 fallthrough）、`break` / `continue` /
//!   `return`、声明（含 `int a = 1, b = 2;` 逗号多声明）、赋值与复合赋值、`++` / `--`；
//! - 预处理：只接受对象式常量宏 `#define NAME <字面量>`，`#pragma` 忽略，
//!   `#include` 与函数式宏明确拒绝。
//!
//! 明确拒绝（并给出可执行的替代建议）：指针与引用、类/结构体/联合/枚举定义、
//! 模板、命名空间、类型别名、函数重载、默认参数、可变参数、异常、`new`/`delete`、
//! 标准库调用。原因是 Penumbra 侧没有地址运算符与隐式转换，硬降级会得到
//! “看着像 C++、语义却不同”的代码。

use crate::ast::*;
use crate::ty::{Prim, Ty};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq)]
enum CTok {
    Ident(String),
    Int(i64),
    Float(f64),
    Str(String),
    Punct(String),
    Eof,
}

#[derive(Clone, Debug)]
struct CToken {
    tok: CTok,
    line: u32,
}

/// C++ 类型关键字。`const` / `static` 这类限定词也在其中，解析后按需丢弃。
const TYPE_WORDS: [&str; 17] = [
    "const",
    "constexpr",
    "static",
    "inline",
    "extern",
    "volatile",
    "register",
    "unsigned",
    "signed",
    "long",
    "short",
    "int",
    "bool",
    "void",
    "float",
    "double",
    "char",
];

fn is_type_word(w: &str) -> bool {
    TYPE_WORDS.contains(&w)
}

/// 去掉整数/浮点字面量的后缀（`u`、`L`、`f`、`ul`、`ll` …）。
///
/// 十六进制里 `F` 是数字不是后缀；浮点里 `f`/`l` 是后缀；整数里只有 `u`/`l` 合法。
fn strip_number_suffix(s: &str) -> &str {
    let is_hex = s.starts_with("0x") || s.starts_with("0X");
    let is_bin = s.starts_with("0b") || s.starts_with("0B");
    let is_float = s.contains('.') || s.contains('e') || s.contains('E');
    let suffix: &[char] = if is_hex || is_bin {
        &['u', 'U', 'l', 'L']
    } else if is_float {
        &['f', 'F', 'l', 'L']
    } else {
        &['u', 'U', 'l', 'L']
    };
    let mut end = s.len();
    while end > 0 {
        let c = s.as_bytes()[end - 1] as char;
        if suffix.contains(&c) {
            end -= 1;
        } else {
            break;
        }
    }
    &s[..end]
}

fn parse_number(text: &str, line: u32) -> Result<CTok, String> {
    let s = strip_number_suffix(text);
    if s.is_empty() {
        return Err(format!("第 {line} 行：非法数字字面量 `{text}`"));
    }
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        let v = i64::from_str_radix(hex, 16)
            .map_err(|_| format!("第 {line} 行：非法十六进制字面量 `{text}`"))?;
        return Ok(CTok::Int(v));
    }
    if let Some(bin) = s.strip_prefix("0b").or_else(|| s.strip_prefix("0B")) {
        let v = i64::from_str_radix(bin, 2)
            .map_err(|_| format!("第 {line} 行：非法二进制字面量 `{text}`"))?;
        return Ok(CTok::Int(v));
    }
    if s.contains('.') || s.contains('e') || s.contains('E') {
        let v: f64 = s
            .parse()
            .map_err(|_| format!("第 {line} 行：非法浮点数 `{text}`"))?;
        return Ok(CTok::Float(v));
    }
    let v: i64 = s
        .parse()
        .map_err(|_| format!("第 {line} 行：非法整数 `{text}`"))?;
    Ok(CTok::Int(v))
}

/// 词法分析。返回 token 流与 `#define` 收集到的对象式常量宏。
fn lex_cpp(src: &str, base_line: u32) -> Result<(Vec<CToken>, HashMap<String, CTok>), String> {
    let chars: Vec<char> = src.chars().collect();
    let mut i = 0usize;
    let mut line = base_line;
    let mut out = Vec::new();
    let mut macros: HashMap<String, CTok> = HashMap::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }
        if c == '#' {
            let dline = line;
            let mut text = String::new();
            while i < chars.len() && chars[i] != '\n' {
                text.push(chars[i]);
                i += 1;
            }
            let body = text[1..].trim_start();
            let (head, rest) = match body.find(char::is_whitespace) {
                Some(p) => (&body[..p], body[p..].trim_start()),
                None => (body, ""),
            };
            match head {
                "define" => {
                    let mut parts = rest.splitn(2, char::is_whitespace);
                    let name = parts.next().unwrap_or("").trim().to_string();
                    let value = parts.next().unwrap_or("").trim().to_string();
                    if name.is_empty() {
                        return Err(format!("第 {dline} 行：`#define` 缺少宏名"));
                    }
                    if name.contains('(') {
                        return Err(format!(
                            "第 {dline} 行：内联 C++ 不支持函数式宏 `{name}`；请改写成普通函数"
                        ));
                    }
                    if value.is_empty() {
                        return Err(format!("第 {dline} 行：`#define {name}` 缺少常量值"));
                    }
                    let tok = macro_value(&value, dline)?;
                    macros.insert(name, tok);
                }
                "pragma" => {}
                "include" => {
                    return Err(format!(
                        "第 {dline} 行：内联 C++ 不引入头文件（`#include`）；需要的系统能力请用 `.pnbi` 投影声明"
                    ))
                }
                other => {
                    return Err(format!(
                        "第 {dline} 行：内联 C++ 不支持预处理指令 `#{other}`；只接受 `#define NAME 常量`"
                    ))
                }
            }
            continue;
        }
        if c == '"' || c == '\'' {
            let quote = c;
            i += 1;
            let mut value = String::new();
            while i < chars.len() && chars[i] != quote {
                if chars[i] == '\\' {
                    i += 1;
                    if i >= chars.len() {
                        break;
                    }
                    let esc = match chars[i] {
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '0' => '\0',
                        '\\' => '\\',
                        '\'' => '\'',
                        '"' => '"',
                        other => other,
                    };
                    value.push(esc);
                    i += 1;
                    continue;
                }
                if chars[i] == '\n' {
                    return Err(format!("第 {line} 行：字符串/字符字面量不能跨行"));
                }
                value.push(chars[i]);
                i += 1;
            }
            if i >= chars.len() || chars[i] != quote {
                return Err(format!("第 {line} 行：字符串/字符字面量没有闭合"));
            }
            i += 1;
            if quote == '\'' {
                if value.chars().count() != 1 {
                    return Err(format!("第 {line} 行：字符字面量必须恰好一个字符"));
                }
                out.push(CToken {
                    tok: CTok::Int(value.chars().next().unwrap() as i64),
                    line,
                });
            } else {
                out.push(CToken {
                    tok: CTok::Str(value),
                    line,
                });
            }
            continue;
        }
        if c.is_ascii_alphabetic() || c == '_' {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                s.push(chars[i]);
                i += 1;
            }
            out.push(CToken {
                tok: CTok::Ident(s),
                line,
            });
            continue;
        }
        if c.is_ascii_digit() {
            let mut s = String::new();
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '.') {
                // 指数部分允许符号：`1e-9`。
                if (chars[i] == 'e' || chars[i] == 'E')
                    && i + 1 < chars.len()
                    && (chars[i + 1] == '+' || chars[i + 1] == '-')
                {
                    s.push(chars[i]);
                    i += 1;
                    s.push(chars[i]);
                    i += 1;
                    continue;
                }
                s.push(chars[i]);
                i += 1;
            }
            let tok = parse_number(&s, line)?;
            out.push(CToken { tok, line });
            continue;
        }
        let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
        if ["==", "!=", "<=", ">=", "&&", "||", "+=", "-=", "*=", "/=", "++", "--", "<<", ">>"]
            .contains(&two.as_str())
        {
            out.push(CToken {
                tok: CTok::Punct(two),
                line,
            });
            i += 2;
            continue;
        }
        if "{}()[];,+-*/%<>=!&|^~?:.".contains(c) {
            out.push(CToken {
                tok: CTok::Punct(c.to_string()),
                line,
            });
            i += 1;
            continue;
        }
        return Err(format!("第 {line} 行：内联 C++ 出现无法识别字符 `{c}`"));
    }
    out.push(CToken {
        tok: CTok::Eof,
        line,
    });
    Ok((out, macros))
}

fn macro_value(value: &str, line: u32) -> Result<CTok, String> {
    if value.starts_with('"') && value.ends_with('"') && value.len() >= 2 {
        return Ok(CTok::Str(value[1..value.len() - 1].to_string()));
    }
    if value.starts_with('\'') && value.ends_with('\'') && value.len() >= 3 {
        let inner: Vec<char> = value[1..value.len() - 1].chars().collect();
        if inner.len() == 1 {
            return Ok(CTok::Int(inner[0] as i64));
        }
    }
    if value == "true" || value == "false" {
        return Ok(CTok::Ident(value.to_string()));
    }
    if value
        .chars()
        .next()
        .map(|c| c.is_ascii_digit() || c == '-' || c == '+')
        .unwrap_or(false)
    {
        let neg = value.starts_with('-');
        let body = value.trim_start_matches(['-', '+']);
        let tok = parse_number(body, line)?;
        return Ok(match (neg, tok) {
            (true, CTok::Int(v)) => CTok::Int(-v),
            (true, CTok::Float(v)) => CTok::Float(-v),
            (_, other) => other,
        });
    }
    Err(format!(
        "第 {line} 行：`#define` 只支持字面量常量（整数/浮点/字符/字符串/true/false），得到 `{value}`"
    ))
}

struct CppParser {
    toks: Vec<CToken>,
    pos: usize,
    macros: HashMap<String, CTok>,
    /// `switch` 降级时给“被检值”生成的临时变量序号。
    sw_seq: u32,
}

impl CppParser {
    fn peek(&self) -> &CTok {
        &self.toks[self.pos.min(self.toks.len() - 1)].tok
    }
    fn peek_at(&self, n: usize) -> &CTok {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)].tok
    }
    fn line(&self) -> u32 {
        self.toks[self.pos.min(self.toks.len() - 1)].line
    }
    fn bump(&mut self) -> CTok {
        let t = self.toks[self.pos.min(self.toks.len() - 1)].tok.clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, String> {
        Err(format!("第 {} 行：{}", self.line(), msg.into()))
    }
    fn err_at<T>(&self, line: u32, msg: impl Into<String>) -> Result<T, String> {
        Err(format!("第 {line} 行：{}", msg.into()))
    }
    fn eat(&mut self, p: &str) -> bool {
        if matches!(self.peek(), CTok::Punct(s) if s == p) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn is_punct(&self, p: &str) -> bool {
        matches!(self.peek(), CTok::Punct(s) if s == p)
    }
    fn is_word(&self, w: &str) -> bool {
        matches!(self.peek(), CTok::Ident(s) if s == w)
    }
    fn expect(&mut self, p: &str) -> Result<(), String> {
        if self.eat(p) {
            Ok(())
        } else {
            self.err(format!("期望 `{p}`，实际是 {:?}", self.peek()))
        }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.peek().clone() {
            CTok::Ident(s) => {
                self.bump();
                Ok(s)
            }
            other => self.err(format!("期望标识符，实际是 {other:?}")),
        }
    }

    fn functions(&mut self) -> Result<Vec<FnDecl>, String> {
        let mut out: Vec<FnDecl> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        while !matches!(self.peek(), CTok::Eof) {
            if self.eat(";") {
                continue;
            }
            if let CTok::Ident(w) = self.peek().clone() {
                if let Some(msg) = unsupported_top_level(&w) {
                    return self.err(msg);
                }
            }
            let line = self.line();
            if let Some(f) = self.function()? {
                if !seen.insert(f.name.clone()) {
                    return self.err_at(
                        line,
                        format!("内联 C++ 不支持函数重载：`{}` 已经定义过", f.name),
                    );
                }
                out.push(f);
            }
        }
        Ok(out)
    }

    /// 解析一个函数；原型声明（以 `;` 结尾）被忽略，返回 `None`。
    fn function(&mut self) -> Result<Option<FnDecl>, String> {
        let line = self.line();
        let ret = self.parse_type()?;
        let name = self.ident()?;
        if self.is_punct("*") || self.is_punct("&") {
            return self.err("内联 C++ 不支持指针/引用返回类型；需要地址请用 `.pnbi` 投影的 `ptr<T>`");
        }
        if self.is_punct("<") {
            return self.err("内联 C++ 不支持函数模板；需要泛型请用 Penumbra 的泛型函数");
        }
        self.expect("(")?;
        let mut params = Vec::new();
        if !self.eat(")") {
            if self.is_word("void") && matches!(self.peek_at(1), CTok::Punct(p) if p == ")") {
                self.bump();
                self.bump();
            } else {
                loop {
                    if self.is_punct(".") {
                        return self.err("内联 C++ 不支持可变参数 `...`");
                    }
                    let mut is_const = false;
                    while self.is_word("const") {
                        self.bump();
                        is_const = true;
                    }
                    let ty = self.parse_type()?;
                    if self.is_punct("*") || self.is_punct("&") {
                        return self.err(
                            "内联 C++ 不支持指针/引用参数；需要地址请用 `.pnbi` 投影的 `ptr<T>` 形参",
                        );
                    }
                    let pname = self.ident()?;
                    if self.is_punct("[") {
                        return self.err("内联 C++ 不支持数组参数；请传长度 + 逐元素访问的投影函数");
                    }
                    if self.is_punct("=") {
                        return self.err("内联 C++ 不支持默认实参");
                    }
                    let _ = is_const; // 值传递下 `const` 不改变语义
                    params.push(Param {
                        name: pname,
                        ty,
                        mode: PassMode::Value,
                        line: self.line(),
                    });
                    if self.eat(")") {
                        break;
                    }
                    self.expect(",")?;
                }
            }
        }
        if self.is_word("const") {
            return self.err("内联 C++ 块里没有成员函数，不支持 `const` 后缀");
        }
        if self.is_punct("-") && matches!(self.peek_at(1), CTok::Punct(p) if p == ">") {
            return self.err("内联 C++ 不支持尾置返回类型 `-> T`；请把返回类型写在函数名前面");
        }
        if self.eat(";") {
            return Ok(None);
        }
        if self.is_word("try") {
            return self.err("内联 C++ 不支持函数 try 块");
        }
        self.expect("{")?;
        let body = self.block()?;
        Ok(Some(FnDecl {
            is_async: false,
            name,
            type_params: Vec::new(),
            params,
            ret,
            body,
            line,
            owner: None,
            unsafe_cpp: true,
            attrs: FnAttrs::default(),
        }))
    }

    /// 解析类型，同时返回是否带 `const` 限定（声明时用来决定 `let` 可变性）。
    fn parse_type_full(&mut self) -> Result<(Ty, bool), String> {
        let mut words = Vec::new();
        let mut is_const = false;
        while let CTok::Ident(w) = self.peek() {
            if is_type_word(w) {
                if w == "const" {
                    is_const = true;
                }
                words.push(self.bump());
            } else {
                break;
            }
        }
        let Some(CTok::Ident(base)) = words.last() else {
            return self.err(format!(
                "缺少 C++ 类型名，实际是 {:?}；内联 C++ 支持 void/bool/char/short/int/long/float/double",
                self.peek()
            ));
        };
        if self.is_punct("*") || self.is_punct("&") {
            return self.err("内联 C++ 暂不支持指针/引用类型；地址只能用 `.pnbi` 投影的 `ptr<T>`");
        }
        let mut is_unsigned = false;
        let mut is_signed = false;
        let mut is_short = false;
        let mut is_long = 0;
        for w in &words[..words.len().saturating_sub(1)] {
            if let CTok::Ident(s) = w {
                match s.as_str() {
                    "unsigned" => is_unsigned = true,
                    "signed" => is_signed = true,
                    "short" => is_short = true,
                    "long" => is_long += 1,
                    _ => {}
                }
            }
        }
        let signed_any = is_signed && !is_unsigned;
        let _ = signed_any; // 只有 `unsigned` 会改变宽度/符号，`signed` 是默认值
        let p = match base.as_str() {
            "void" => {
                if is_unsigned || is_long > 0 || is_short {
                    return self.err("`void` 不能带符号/长度修饰");
                }
                return Ok((Ty::Unit, is_const));
            }
            "bool" => Prim::Bool,
            "char" => {
                if is_unsigned {
                    Prim::U8
                } else {
                    Prim::I8
                }
            }
            "int" => {
                if is_short {
                    if is_unsigned {
                        Prim::U16
                    } else {
                        Prim::I16
                    }
                } else if is_long > 1 {
                    if is_unsigned {
                        Prim::U64
                    } else {
                        Prim::I64
                    }
                } else if is_long == 1 {
                    // C++ 的 `long` 在 Win64 是 32 位；`long long` 才是 64 位。
                    if is_unsigned {
                        Prim::U32
                    } else {
                        Prim::I32
                    }
                } else if is_unsigned {
                    Prim::U32
                } else {
                    Prim::I32
                }
            }
            "short" => {
                if is_unsigned {
                    Prim::U16
                } else {
                    Prim::I16
                }
            }
            "long" => {
                // 基础名自己是 `long`，所以 `long` = 1 个 long，`long long` = 2 个。
                if is_long + 1 > 1 {
                    if is_unsigned {
                        Prim::U64
                    } else {
                        Prim::I64
                    }
                } else {
                    // 与 Win64 一致：`long` 是 32 位。
                    if is_unsigned {
                        Prim::U32
                    } else {
                        Prim::I32
                    }
                }
            }
            "float" => Prim::F32,
            "double" => {
                let _ = is_signed;
                Prim::F64
            }
            // `unsigned` / `signed` 单独出现等价于 `unsigned int` / `int`。
            "unsigned" => Prim::U32,
            "signed" => Prim::I32,
            other => {
                return self.err(format!(
                    "内联 C++ 类型 `{other}` 暂不支持；可用：void、bool、char、short、int、long、long long、float、double"
                ))
            }
        };
        Ok((Ty::Prim(p), is_const))
    }

    fn parse_type(&mut self) -> Result<Ty, String> {
        Ok(self.parse_type_full()?.0)
    }

    fn block(&mut self) -> Result<Block, String> {
        let line = self.line();
        let mut stmts = Vec::new();
        while !self.eat("}") {
            if matches!(self.peek(), CTok::Eof) {
                return self.err("内联 C++ 块缺少 `}`");
            }
            if self.eat(";") {
                continue;
            }
            stmts.extend(self.stmt_seq()?);
        }
        Ok(Block {
            stmts,
            tail: None,
            line,
        })
    }

    /// 解析一条语句，返回 0..n 条 Penumbra 语句（逗号声明会返回多条）。
    fn stmt_seq(&mut self) -> Result<Vec<Stmt>, String> {
        let line = self.line();
        if self.eat("{") {
            let b = self.block()?;
            return Ok(vec![Stmt::Expr(Expr::new(ExprKind::Block(b), line))]);
        }
        if let CTok::Ident(w) = self.peek().clone() {
            match w.as_str() {
                "return" => {
                    self.bump();
                    let value = if self.eat(";") {
                        None
                    } else {
                        let e = self.expr()?;
                        self.expect(";")?;
                        Some(e)
                    };
                    return Ok(vec![Stmt::Return(value, line)]);
                }
                "break" => {
                    self.bump();
                    self.expect(";")?;
                    return Ok(vec![Stmt::Break(line)]);
                }
                "continue" => {
                    self.bump();
                    self.expect(";")?;
                    return Ok(vec![Stmt::Continue(line)]);
                }
                "if" => return Ok(vec![self.if_stmt()?]),
                "while" => return Ok(vec![self.while_stmt()?]),
                "do" => return Ok(vec![self.do_stmt()?]),
                "for" => return Ok(vec![self.for_stmt()?]),
                "switch" => return Ok(vec![self.switch_stmt()?]),
                "else" => return self.err("`else` 没有配对的 `if`"),
                other => {
                    if let Some(msg) = unsupported_stmt(other) {
                        return self.err(msg);
                    }
                }
            }
            if self.starts_type_decl() {
                return self.let_stmts();
            }
            // 前缀自增/自减只能作为语句使用（表达式里没有“赋值表达式”的 AST）。
            if self.is_punct("++") || self.is_punct("--") {
                let op = if self.is_punct("++") { "+" } else { "-" };
                self.bump();
                let target = self.expr()?;
                self.expect(";")?;
                return Ok(vec![Stmt::AssignOp {
                    target,
                    op,
                    value: Expr::new(ExprKind::Int(1), line),
                    line,
                }]);
            }
        }
        let target = self.expr()?;
        if self.eat("=") {
            let value = self.expr()?;
            self.expect(";")?;
            return Ok(vec![Stmt::Assign {
                target,
                value,
                line,
            }]);
        }
        for op in ["+=", "-=", "*=", "/="] {
            if self.eat(op) {
                let value = self.expr()?;
                self.expect(";")?;
                return Ok(vec![Stmt::AssignOp {
                    target,
                    op: &op[..1],
                    value,
                    line,
                }]);
            }
        }
        if self.eat("++") {
            self.expect(";")?;
            return Ok(vec![Stmt::AssignOp {
                target,
                op: "+",
                value: Expr::new(ExprKind::Int(1), line),
                line,
            }]);
        }
        if self.eat("--") {
            self.expect(";")?;
            return Ok(vec![Stmt::AssignOp {
                target,
                op: "-",
                value: Expr::new(ExprKind::Int(1), line),
                line,
            }]);
        }
        self.expect(";")?;
        Ok(vec![Stmt::Expr(target)])
    }

    fn starts_type_decl(&self) -> bool {
        let mut p = self.pos;
        let mut saw_type = false;
        while let Some(t) = self.toks.get(p) {
            if let CTok::Ident(w) = &t.tok {
                if is_type_word(w) {
                    saw_type = true;
                    p += 1;
                    continue;
                }
            }
            break;
        }
        saw_type && matches!(self.toks.get(p).map(|t| &t.tok), Some(CTok::Ident(_)))
    }

    fn let_stmts(&mut self) -> Result<Vec<Stmt>, String> {
        let line = self.line();
        let (ty, is_const) = self.parse_type_full()?;
        if matches!(ty, Ty::Unit) {
            return self.err("不能声明 `void` 变量");
        }
        let mut out = Vec::new();
        loop {
            let name = self.ident()?;
            if self.is_punct("[") {
                return self.err("内联 C++ 不支持数组；请用 `List<T>` 或逐元素循环");
            }
            let value = if self.eat("=") {
                Some(self.expr()?)
            } else {
                None
            };
            out.push(Stmt::Let {
                name,
                mutable: !is_const,
                ty: Some(ty.clone()),
                value,
                line,
                slot: 0,
            });
            if !self.eat(",") {
                break;
            }
        }
        self.expect(";")?;
        Ok(out)
    }

    fn body_block(&mut self) -> Result<Block, String> {
        let line = self.line();
        if self.eat("{") {
            return self.block();
        }
        let stmts = self.stmt_seq()?;
        Ok(Block {
            stmts,
            tail: None,
            line,
        })
    }

    fn if_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        self.bump();
        self.expect("(")?;
        let cond = self.expr()?;
        self.expect(")")?;
        let then_blk = self.body_block()?;
        let else_blk = if self.eat_word("else") {
            if self.eat("{") {
                Some(Box::new(Expr::new(
                    ExprKind::Block(self.block()?),
                    line,
                )))
            } else if matches!(self.peek(), CTok::Ident(w) if w == "if") {
                Some(Box::new(self.if_expr()?))
            } else {
                Some(Box::new(Expr::new(
                    ExprKind::Block(self.body_block()?),
                    line,
                )))
            }
        } else {
            None
        };
        Ok(Stmt::Expr(Expr::new(
            ExprKind::If {
                cond: Box::new(cond),
                then_blk,
                else_blk,
            },
            line,
        )))
    }

    fn if_expr(&mut self) -> Result<Expr, String> {
        let line = self.line();
        self.bump(); // if
        self.expect("(")?;
        let cond = self.expr()?;
        self.expect(")")?;
        let then_blk = self.body_block()?;
        let else_blk = if self.eat_word("else") {
            if self.eat("{") {
                Some(Box::new(Expr::new(
                    ExprKind::Block(self.block()?),
                    line,
                )))
            } else if matches!(self.peek(), CTok::Ident(w) if w == "if") {
                Some(Box::new(self.if_expr()?))
            } else {
                Some(Box::new(Expr::new(
                    ExprKind::Block(self.body_block()?),
                    line,
                )))
            }
        } else {
            None
        };
        Ok(Expr::new(
            ExprKind::If {
                cond: Box::new(cond),
                then_blk,
                else_blk,
            },
            line,
        ))
    }

    fn eat_word(&mut self, w: &str) -> bool {
        if self.is_word(w) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn while_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        self.bump();
        self.expect("(")?;
        let cond = self.expr()?;
        self.expect(")")?;
        let body = self.body_block()?;
        Ok(Stmt::While { cond, body, line })
    }

    fn do_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        self.bump();
        let body = self.body_block()?;
        if !self.eat_word("while") {
            return self.err("`do` 之后需要 `while (cond);`");
        }
        self.expect("(")?;
        let cond = self.expr()?;
        self.expect(")")?;
        self.expect(";")?;
        Ok(Stmt::DoWhile { body, cond, line })
    }

    fn for_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        self.bump();
        self.expect("(")?;
        let init = if self.eat(";") {
            None
        } else if self.starts_type_decl() {
            let decls = self.let_stmts()?;
            if decls.len() != 1 {
                return self.err_at(line, "`for` 的 init 里只能声明一个变量");
            }
            Some(Box::new(decls.into_iter().next().unwrap()))
        } else {
            let e = self.expr()?;
            let s = self.expr_assign_from(e, line)?;
            self.expect(";")?;
            Some(Box::new(s))
        };
        let cond = if self.eat(";") {
            None
        } else {
            let e = self.expr()?;
            self.expect(";")?;
            Some(e)
        };
        let step = if self.eat(")") {
            None
        } else {
            let e = self.expr()?;
            let s = self.expr_assign_from(e, line)?;
            self.expect(")")?;
            Some(Box::new(s))
        };
        let body = self.body_block()?;
        Ok(Stmt::For {
            init,
            cond,
            step,
            body,
            line,
        })
    }

    /// `for` 的 init/step 只允许 `x = e`、`x += e`、`x++` 这三类副作用。
    fn expr_assign_from(&mut self, target: Expr, line: u32) -> Result<Stmt, String> {
        if self.eat("=") {
            let value = self.expr()?;
            return Ok(Stmt::Assign {
                target,
                value,
                line,
            });
        }
        for op in ["+=", "-=", "*=", "/="] {
            if self.eat(op) {
                let value = self.expr()?;
                return Ok(Stmt::AssignOp {
                    target,
                    op: &op[..1],
                    value,
                    line,
                });
            }
        }
        if self.eat("++") {
            return Ok(Stmt::AssignOp {
                target,
                op: "+",
                value: Expr::new(ExprKind::Int(1), line),
                line,
            });
        }
        if self.eat("--") {
            return Ok(Stmt::AssignOp {
                target,
                op: "-",
                value: Expr::new(ExprKind::Int(1), line),
                line,
            });
        }
        self.err("for 的 init/step 必须是赋值、复合赋值或自增自减")
    }

    /// `switch` 降级：C++ 的 fallthrough 用“把后续用例语句接在本用例之后”表达，
    /// 分发本身降成一串 `if (scrut == case) … else …`。被检值先存进临时变量，
    /// 保证只求值一次。`case` 体末尾的 `break` 直接丢弃（流程本来就到末尾）。
    fn switch_stmt(&mut self) -> Result<Stmt, String> {
        let line = self.line();
        self.bump(); // switch
        self.expect("(")?;
        let scrut = self.expr()?;
        self.expect(")")?;
        self.expect("{")?;
        let mut labels: Vec<(Option<i64>, Vec<Stmt>, bool, u32)> = Vec::new();
        let mut cur: Option<(Option<i64>, Vec<Stmt>, bool, u32)> = None;
        loop {
            if self.eat("}") {
                break;
            }
            if matches!(self.peek(), CTok::Eof) {
                return self.err("`switch` 缺少 `}`");
            }
            if self.is_word("case") {
                let cline = self.line();
                self.bump();
                let v = self.case_value()?;
                self.expect(":")?;
                if let Some(c) = cur.take() {
                    labels.push(c);
                }
                cur = Some((Some(v), Vec::new(), false, cline));
                continue;
            }
            if self.is_word("default") {
                let cline = self.line();
                self.bump();
                self.expect(":")?;
                if let Some(c) = cur.take() {
                    labels.push(c);
                }
                cur = Some((None, Vec::new(), false, cline));
                continue;
            }
            if cur.is_none() {
                return self.err("`switch` 里 `case` / `default` 之前不能有语句");
            }
            let ss = self.stmt_seq()?;
            cur.as_mut().unwrap().1.extend(ss);
        }
        if let Some(c) = cur.take() {
            labels.push(c);
        }
        if labels.is_empty() {
            return self.err("`switch` 至少需要一个 `case` 或 `default`");
        }
        for (_, body, stops, lline) in labels.iter_mut() {
            if matches!(body.last(), Some(Stmt::Break(_))) {
                body.pop();
                *stops = true;
            }
            if body.iter().any(stmt_has_break) {
                return self.err_at(
                    *lline,
                    "`switch` 只支持用例末尾的 `break`；中途跳出请改写成 `if` / `else`",
                );
            }
        }
        let n = labels.len();
        // C++ 的 fallthrough：没有以 `break` 收尾的用例会继续执行下一个用例的语句。
        let flows: Vec<Block> = (0..n)
            .map(|i| {
                let mut stmts = Vec::new();
                let mut j = i;
                loop {
                    stmts.extend(labels[j].1.clone());
                    if j + 1 >= n || labels[j].2 {
                        break;
                    }
                    j += 1;
                }
                Block {
                    stmts,
                    tail: None,
                    line,
                }
            })
            .collect();
        let default_idx = labels.iter().position(|(l, _, _, _)| l.is_none());
        let tmp = format!("__sw{}", self.sw_seq);
        self.sw_seq += 1;
        let mut acc: Option<Box<Expr>> = default_idx
            .map(|i| Box::new(Expr::new(ExprKind::Block(flows[i].clone()), line)));
        for i in (0..n).rev() {
            if let Some(v) = labels[i].0 {
                let cond = Expr::new(
                    ExprKind::Binary {
                        op: "==",
                        lhs: Box::new(Expr::new(ExprKind::Path(vec![tmp.clone()]), line)),
                        rhs: Box::new(Expr::new(ExprKind::Int(v), line)),
                    },
                    line,
                );
                acc = Some(Box::new(Expr::new(
                    ExprKind::If {
                        cond: Box::new(cond),
                        then_blk: flows[i].clone(),
                        else_blk: acc,
                    },
                    line,
                )));
            }
        }
        let tail = acc.unwrap_or_else(|| Box::new(Expr::new(ExprKind::Unit, line)));
        let block = Block {
            stmts: vec![Stmt::Let {
                name: tmp,
                mutable: false,
                ty: None,
                value: Some(scrut),
                line,
                slot: 0,
            }],
            tail: Some(tail),
            line,
        };
        Ok(Stmt::Expr(Expr::new(ExprKind::Block(block), line)))
    }

    fn case_value(&mut self) -> Result<i64, String> {
        if self.eat("-") {
            let v = self.case_value()?;
            return Ok(-v);
        }
        match self.peek().clone() {
            CTok::Int(v) => {
                self.bump();
                Ok(v)
            }
            CTok::Ident(name) => match self.macros.get(&name) {
                Some(CTok::Int(v)) => {
                    let v = *v;
                    self.bump();
                    Ok(v)
                }
                _ => self.err(format!(
                    "`case {name}` 不是整数常量；`case` 只接受整数字面量或 `#define` 整数常量"
                )),
            },
            other => self.err(format!("`case` 标签必须是整数常量，实际是 {other:?}")),
        }
    }

    fn expr(&mut self) -> Result<Expr, String> {
        let line = self.line();
        let cond = self.logical_or()?;
        if self.eat("?") {
            let then_e = self.expr()?;
            self.expect(":")?;
            let else_e = self.expr()?;
            let then_blk = Block {
                stmts: Vec::new(),
                tail: Some(Box::new(then_e)),
                line,
            };
            return Ok(Expr::new(
                ExprKind::If {
                    cond: Box::new(cond),
                    then_blk,
                    else_blk: Some(Box::new(else_e)),
                },
                line,
            ));
        }
        Ok(cond)
    }

    fn logical_or(&mut self) -> Result<Expr, String> {
        let mut e = self.logical_and()?;
        while self.eat("||") {
            let line = self.line();
            let rhs = self.logical_and()?;
            e = Expr::new(
                ExprKind::Binary {
                    op: "||",
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn logical_and(&mut self) -> Result<Expr, String> {
        let mut e = self.equality()?;
        while self.eat("&&") {
            let line = self.line();
            let rhs = self.equality()?;
            e = Expr::new(
                ExprKind::Binary {
                    op: "&&",
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn equality(&mut self) -> Result<Expr, String> {
        let mut e = self.comparison()?;
        loop {
            let op = if self.eat("==") {
                "=="
            } else if self.eat("!=") {
                "!="
            } else {
                break;
            };
            let line = self.line();
            let rhs = self.comparison()?;
            e = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn comparison(&mut self) -> Result<Expr, String> {
        let mut e = self.bit_or()?;
        loop {
            let op = if self.eat("<=") {
                "<="
            } else if self.eat(">=") {
                ">="
            } else if self.eat("<") {
                "<"
            } else if self.eat(">") {
                ">"
            } else {
                break;
            };
            let line = self.line();
            let rhs = self.bit_or()?;
            e = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn bit_or(&mut self) -> Result<Expr, String> {
        let mut e = self.bit_xor()?;
        while self.eat("|") {
            let line = self.line();
            let rhs = self.bit_xor()?;
            e = Expr::new(
                ExprKind::Binary {
                    op: "|",
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn bit_xor(&mut self) -> Result<Expr, String> {
        let mut e = self.bit_and()?;
        while self.eat("^") {
            let line = self.line();
            let rhs = self.bit_and()?;
            e = Expr::new(
                ExprKind::Binary {
                    op: "^",
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn bit_and(&mut self) -> Result<Expr, String> {
        let mut e = self.shift()?;
        while self.eat("&") {
            let line = self.line();
            let rhs = self.shift()?;
            e = Expr::new(
                ExprKind::Binary {
                    op: "&",
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn shift(&mut self) -> Result<Expr, String> {
        let mut e = self.additive()?;
        loop {
            let op = if self.eat("<<") {
                "<<"
            } else if self.eat(">>") {
                ">>"
            } else {
                break;
            };
            let line = self.line();
            let rhs = self.additive()?;
            e = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn additive(&mut self) -> Result<Expr, String> {
        let mut e = self.multiplicative()?;
        loop {
            let op = if self.eat("+") {
                "+"
            } else if self.eat("-") {
                "-"
            } else {
                break;
            };
            let line = self.line();
            let rhs = self.multiplicative()?;
            e = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn multiplicative(&mut self) -> Result<Expr, String> {
        let mut e = self.unary()?;
        loop {
            let op = if self.eat("*") {
                "*"
            } else if self.eat("/") {
                "/"
            } else if self.eat("%") {
                "%"
            } else {
                break;
            };
            let line = self.line();
            let rhs = self.unary()?;
            e = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(e),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(e)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        let line = self.line();
        if self.eat("!") {
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: "!",
                    expr: Box::new(e),
                },
                line,
            ));
        }
        if self.is_punct("&") {
            return self.err("内联 C++ 不支持取地址 `&`：Penumbra 没有地址运算符，指针只能来自 `.pnbi` 投影");
        }
        if self.is_punct("*") {
            return self.err("内联 C++ 不支持解引用 `*`：Penumbra 没有指针表达式，请用投影函数");
        }
        if self.eat("~") {
            // `~x` 在补码整数上等价于 `x ^ -1`。
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Binary {
                    op: "^",
                    lhs: Box::new(e),
                    rhs: Box::new(Expr::new(ExprKind::Int(-1), line)),
                },
                line,
            ));
        }
        if self.is_punct("++") || self.is_punct("--") {
            return self.err("内联 C++ 的 `++` / `--` 只支持语句形式（`++i;`）和声明/语句后缀形式");
        }
        if self.eat("-") {
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: "-",
                    expr: Box::new(e),
                },
                line,
            ));
        }
        if self.eat("+") {
            return self.unary();
        }
        // `(int)x` 强制转换：`(` 内全是类型词且紧跟 `)`。
        if self.is_punct("(") && self.is_type_ahead(1) {
            self.bump();
            let ty = self.parse_type()?;
            self.expect(")")?;
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Cast {
                    expr: Box::new(e),
                    ty,
                },
                line,
            ));
        }
        self.primary()
    }

    /// `pos + n` 起是否是 `类型词… )`。
    fn is_type_ahead(&self, n: usize) -> bool {
        let mut p = self.pos + n;
        let mut saw = false;
        while let Some(t) = self.toks.get(p) {
            if let CTok::Ident(w) = &t.tok {
                if is_type_word(w) {
                    saw = true;
                    p += 1;
                    continue;
                }
            }
            break;
        }
        saw && matches!(self.toks.get(p).map(|t| &t.tok), Some(CTok::Punct(s)) if s == ")")
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let line = self.line();
        match self.peek().clone() {
            CTok::Int(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(v), line))
            }
            CTok::Float(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Float(v), line))
            }
            CTok::Str(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(v), line))
            }
            CTok::Ident(name) => {
                match name.as_str() {
                    "true" => {
                        self.bump();
                        return Ok(Expr::new(ExprKind::Bool(true), line));
                    }
                    "false" => {
                        self.bump();
                        return Ok(Expr::new(ExprKind::Bool(false), line));
                    }
                    "sizeof" => return self.sizeof_expr(),
                    "static_cast" => return self.static_cast(),
                    "reinterpret_cast" | "const_cast" | "dynamic_cast" => {
                        return self.err(format!(
                            "内联 C++ 不支持 `{name}`；标量之间请用 `static_cast<T>(e)` 或 Penumbra 的 `as`"
                        ))
                    }
                    "nullptr" | "NULL" => {
                        return self.err("内联 C++ 不支持 `nullptr` / `NULL`：Penumbra 的空句柄写 `null`")
                    }
                    _ => {}
                }
                self.bump();
                // `#define` 常量宏：直接内联成字面量。
                if !self.is_punct("(") {
                    if let Some(tok) = self.macros.get(&name).cloned() {
                        return Ok(match tok {
                            CTok::Int(v) => Expr::new(ExprKind::Int(v), line),
                            CTok::Float(v) => Expr::new(ExprKind::Float(v), line),
                            CTok::Str(s) => Expr::new(ExprKind::Str(s), line),
                            CTok::Ident(w) if w == "true" => Expr::new(ExprKind::Bool(true), line),
                            CTok::Ident(w) if w == "false" => Expr::new(ExprKind::Bool(false), line),
                            other => {
                                return self
                                    .err(format!("宏 `{name}` 的值 {other:?} 不能当字面量用"))
                            }
                        });
                    }
                }
                if self.is_punct("::") {
                    return self.err(format!(
                        "内联 C++ 不支持限定名 `{name}::…`；需要外部函数请用 `.pnbi` 投影"
                    ));
                }
                if self.is_punct("<") {
                    return self.err(format!(
                        "内联 C++ 不支持模板实例化 `{name}<…>`；泛型请用 Penumbra 的泛型函数"
                    ));
                }
                if self.eat("(") {
                    let mut args = Vec::new();
                    if !self.eat(")") {
                        loop {
                            args.push(self.expr()?);
                            if self.eat(")") {
                                break;
                            }
                            self.expect(",")?;
                        }
                    }
                    return Ok(Expr::new(
                        ExprKind::Call {
                            callee: Box::new(Expr::new(ExprKind::Path(vec![name]), line)),
                            args,
                            method: false,
                        },
                        line,
                    ));
                }
                Ok(Expr::new(ExprKind::Path(vec![name]), line))
            }
            CTok::Punct(p) if p == "(" => {
                self.bump();
                let e = self.expr()?;
                self.expect(")")?;
                Ok(e)
            }
            CTok::Punct(p) if p == "[" => self.err("内联 C++ 不支持数组/下标表达式"),
            other => self.err(format!("内联 C++ 表达式无法识别：{other:?}")),
        }
    }

    fn static_cast(&mut self) -> Result<Expr, String> {
        let line = self.line();
        self.bump(); // static_cast
        self.expect("<")?;
        let ty = self.parse_type()?;
        self.expect(">")?;
        self.expect("(")?;
        let e = self.expr()?;
        self.expect(")")?;
        Ok(Expr::new(
            ExprKind::Cast {
                expr: Box::new(e),
                ty,
            },
            line,
        ))
    }

    fn sizeof_expr(&mut self) -> Result<Expr, String> {
        let line = self.line();
        self.bump(); // sizeof
        self.expect("(")?;
        if let CTok::Ident(w) = self.peek().clone() {
            if is_type_word(&w) && self.is_type_ahead(0) {
                // 当前位置就是类型起点，`is_type_ahead(0)` 要求后面紧跟 `)`。
                let ty = self.parse_type()?;
                self.expect(")")?;
                let size = prim_size(&ty).ok_or_else(|| {
                    format!(
                        "第 {} 行：`sizeof` 只支持标量类型，得到 {}",
                        line,
                        ty.display()
                    )
                })?;
                return Ok(Expr::new(ExprKind::Int(size), line));
            }
        }
        self.err("`sizeof` 只支持 `sizeof(标量类型)`；`sizeof(表达式)` 与结构体大小不支持")
    }
}

/// 用例体里是否还有 `break`（循环里的 `break` 属于循环本身，不算）。
fn stmt_has_break(s: &Stmt) -> bool {
    match s {
        Stmt::Break(_) => true,
        Stmt::Expr(e) => expr_has_break(e),
        Stmt::While { .. } | Stmt::For { .. } | Stmt::DoWhile { .. } | Stmt::Loop { .. } => false,
        _ => false,
    }
}

fn block_has_break(b: &Block) -> bool {
    b.stmts.iter().any(stmt_has_break)
        || b.tail
            .as_deref()
            .map(expr_has_break)
            .unwrap_or(false)
}

fn expr_has_break(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::If {
            then_blk,
            else_blk,
            ..
        } => {
            block_has_break(then_blk)
                || else_blk
                    .as_deref()
                    .map(expr_has_break)
                    .unwrap_or(false)
        }
        ExprKind::Block(b) | ExprKind::Guard(b) => block_has_break(b),
        ExprKind::Match { arms, .. } => arms.iter().any(|a| expr_has_break(&a.body)),
        ExprKind::Try(x) | ExprKind::Move(x) | ExprKind::Await(x) => expr_has_break(x),
        ExprKind::Unary { expr, .. } => expr_has_break(expr),
        ExprKind::Binary { lhs, rhs, .. } => expr_has_break(lhs) || expr_has_break(rhs),
        ExprKind::Field(x, _) => expr_has_break(x),
        ExprKind::Call { callee, args, .. } => {
            expr_has_break(callee) || args.iter().any(expr_has_break)
        }
        ExprKind::Cast { expr, .. } => expr_has_break(expr),
        ExprKind::StructLit { fields, .. } => fields.iter().any(|(_, v)| expr_has_break(v)),
        ExprKind::Interp(parts) => parts
            .iter()
            .any(|p| matches!(p, InterpPart::Expr(x) if expr_has_break(x))),
        _ => false,
    }
}

fn prim_size(ty: &Ty) -> Option<i64> {
    let p = match ty {
        Ty::Prim(p) => p,
        _ => return None,
    };
    Some(match p {
        Prim::Bool | Prim::I8 | Prim::U8 => 1,
        Prim::I16 | Prim::U16 => 2,
        Prim::I32 | Prim::U32 | Prim::F32 => 4,
        Prim::I64 | Prim::U64 | Prim::F64 | Prim::IntPtr | Prim::UIntPtr => 8,
    })
}

fn unsupported_top_level(w: &str) -> Option<&'static str> {
    Some(match w {
        "class" | "struct" | "union" => {
            "内联 C++ 不支持类/结构体/联合定义；需要数据结构请用 Penumbra 的 `struct`，C++ 块只放标量计算"
        }
        "namespace" => "内联 C++ 块不支持嵌套 namespace；块内函数自动归属当前模块",
        "template" => "内联 C++ 不支持模板；需要泛型请用 Penumbra 的泛型函数",
        "using" | "typedef" => "内联 C++ 不支持类型别名（`using` / `typedef`）",
        "enum" => "内联 C++ 不支持枚举定义；请用 Penumbra 的 `enum`",
        "static_assert" => "内联 C++ 不支持 `static_assert`",
        "operator" => "内联 C++ 不支持运算符重载；请写成普通函数",
        "extern" => {
            "内联 C++ 不支持 `extern \"C\"` 声明；外部函数请用 `.pnbi` 投影声明"
        }
        "asm" => "内联 C++ 不支持内联汇编",
        _ => return None,
    })
}

fn unsupported_stmt(w: &str) -> Option<&'static str> {
    Some(match w {
        "class" | "struct" | "union" => {
            "内联 C++ 不支持在函数体内定义类/结构体；请用 Penumbra 的 `struct`"
        }
        "enum" => "内联 C++ 不支持枚举定义；请用 Penumbra 的 `enum`",
        "new" => "内联 C++ 不支持 `new`；请用 Penumbra 的对象构造或 `List::New()`",
        "delete" => "内联 C++ 不支持 `delete`；Penumbra 的对象由所有权规则释放",
        "throw" => "内联 C++ 不支持异常；请用 `Result<T, WinError>` 或 `Fault`",
        "try" => "内联 C++ 不支持 `try` / `catch`；请用 `Result<T, WinError>`",
        "goto" => "内联 C++ 不支持 `goto`；请用结构化控制流",
        "template" => "内联 C++ 不支持模板；请用 Penumbra 的泛型函数",
        "using" | "typedef" => "内联 C++ 不支持类型别名",
        "operator" => "内联 C++ 不支持运算符重载",
        _ => return None,
    })
}

pub fn parse_inline_cpp(src: &str, line: u32) -> Result<Vec<FnDecl>, String> {
    let (toks, macros) = lex_cpp(src, line)?;
    let mut p = CppParser {
        toks,
        pos: 0,
        macros,
        sw_seq: 0,
    };
    p.functions()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(body: &str) -> Result<Vec<FnDecl>, String> {
        parse_inline_cpp(body, 1)
    }

    #[test]
    fn parses_scalar_arithmetic_and_bitwise() {
        let fns = parse("int f(int a, unsigned b) { return (a & b) | (a ^ 1) << 2 >> 1; }").unwrap();
        assert_eq!(fns.len(), 1);
        assert_eq!(fns[0].name, "f");
        assert_eq!(fns[0].params.len(), 2);
    }

    #[test]
    fn ternary_becomes_if_expression() {
        let fns = parse("int f(int a) { return a > 0 ? a : -a; }").unwrap();
        let body = &fns[0].body;
        match body.stmts.last() {
            Some(Stmt::Return(Some(e), _)) => {
                assert!(matches!(e.kind, ExprKind::If { .. }), "got {:?}", e.kind)
            }
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn do_while_switch_and_comma_decls() {
        let src = r#"
int f(int n) {
    int a = 0, b = 1;
    do {
        a += b;
        b += 1;
    } while (b <= n);
    switch (n) {
    case 1:
        a += 10;
        break;
    case 2:
    case 3:
        a += 20;
        break;
    default:
        a += 1;
    }
    return a;
}
"#;
        let fns = parse(src).unwrap();
        let stmts = &fns[0].body.stmts;
        // 逗号声明展开成两条 let。
        assert_eq!(stmts.iter().filter(|s| matches!(s, Stmt::Let { .. })).count(), 2);
        assert!(stmts.iter().any(|s| matches!(s, Stmt::DoWhile { .. })));
        assert!(stmts.iter().any(|s| matches!(
            s,
            Stmt::Expr(Expr {
                kind: ExprKind::Block(_),
                ..
            })
        )));
    }

    #[test]
    fn cast_sizeof_and_macro() {
        let src = r#"
#define LIMIT 7
int f(double d) {
    return (int)d + static_cast<int>(sizeof(long long)) + LIMIT;
}
"#;
        let fns = parse(src).unwrap();
        let body = &fns[0].body;
        let Some(Stmt::Return(Some(e), _)) = body.stmts.last() else {
            panic!("no return")
        };
        let _ = e;
    }

    #[test]
    fn rejects_include_and_pointers() {
        let e = parse("#include <windows.h>\nint f() { return 0; }").unwrap_err();
        assert!(e.contains("不引入头文件"), "{e}");
        let e = parse("int f(int *p) { return 0; }").unwrap_err();
        assert!(e.contains("指针/引用"), "{e}");
        let e = parse("class C { };").unwrap_err();
        assert!(e.contains("类/结构体"), "{e}");
    }

    #[test]
    fn rejects_switch_break_in_the_middle() {
        let src = r#"
int f(int n) {
    switch (n) {
    case 1:
        if (n > 0) { break; }
        return 1;
    }
    return 0;
}
"#;
        let e = parse(src).unwrap_err();
        assert!(e.contains("用例末尾"), "{e}");
    }
}
