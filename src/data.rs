//! 运行时数据层：JSON 读取、正则匹配、路径运算。
//!
//! 这些都是纯计算，不需要 Win32；放在 Rust 侧是为了避免在语言层重复实现
//! 字符扫描和回溯引擎，同时让 BCL 只暴露语义 API。

/// JSON 值。数字统一按 f64 存，整数输出时不带小数点。
#[derive(Debug, Clone)]
pub enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct JP<'a> {
    s: &'a [u8],
    i: usize,
    depth: usize,
}

const MAX_JSON_DEPTH: usize = 128;

impl<'a> JP<'a> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\r' | b'\n') {
            self.i += 1;
        }
    }

    fn value(&mut self) -> Result<Json, String> {
        if self.depth >= MAX_JSON_DEPTH {
            return Err(format!("JSON 嵌套超过 {MAX_JSON_DEPTH} 层，拒绝继续解析"));
        }
        self.depth += 1;
        let result = self.value_inner();
        self.depth -= 1;
        result
    }

    fn value_inner(&mut self) -> Result<Json, String> {
        self.ws();
        match self.s.get(self.i) {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => {
                self.expect("true")?;
                Ok(Json::Bool(true))
            }
            Some(b'f') => {
                self.expect("false")?;
                Ok(Json::Bool(false))
            }
            Some(b'n') => {
                self.expect("null")?;
                Ok(Json::Null)
            }
            Some(_) => self.number(),
            None => Err("JSON 提前结束".into()),
        }
    }

    fn expect(&mut self, lit: &str) -> Result<(), String> {
        if self.s[self.i..].starts_with(lit.as_bytes()) {
            self.i += lit.len();
            Ok(())
        } else {
            Err(format!("期望 `{lit}`"))
        }
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1; // "
        let mut out = String::new();
        let mut raw = Vec::new();
        while let Some(&b) = self.s.get(self.i) {
            self.i += 1;
            match b {
                b'"' => {
                    out.push_str(
                        std::str::from_utf8(&raw)
                            .map_err(|_| "JSON 字符串不是合法 UTF-8")?,
                    );
                    return Ok(out);
                }
                b'\\' => {
                    if !raw.is_empty() {
                        out.push_str(
                            std::str::from_utf8(&raw)
                                .map_err(|_| "JSON 字符串不是合法 UTF-8")?,
                        );
                        raw.clear();
                    }
                    let e = *self.s.get(self.i).ok_or("字符串转义不完整")?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&hi) {
                                // `\uD83D\uDE00` 这类代理对必须合成一个码点，
                                // 不能把两个代理当成两个字符。
                                if self.s.get(self.i) != Some(&b'\\')
                                    || self.s.get(self.i + 1) != Some(&b'u')
                                {
                                    return Err("高代理项后缺少低代理项".into());
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return Err("代理对中的低代理项不合法".into());
                                }
                                0x10000
                                    + (((hi - 0xD800) as u32) << 10)
                                    + ((lo - 0xDC00) as u32)
                            } else if (0xDC00..=0xDFFF).contains(&hi) {
                                return Err("孤立的低代理项".into());
                            } else {
                                hi as u32
                            };
                            out.push(
                                char::from_u32(code)
                                    .ok_or_else(|| format!("\\u{code:04X} 不是合法码点"))?,
                            );
                        }
                        other => return Err(format!("未知转义 \\{other}")),
                    }
                }
                b if b < 0x20 => return Err("字符串里出现未转义的控制字符".into()),
                _ => raw.push(b),
            }
        }
        Err("字符串没有闭合".into())
    }

    fn hex4(&mut self) -> Result<u16, String> {
        let hex = self
            .s
            .get(self.i..self.i + 4)
            .ok_or("\\u 转义长度不足")?;
        let code = u16::from_str_radix(
            std::str::from_utf8(hex).map_err(|_| "\\u 转义不是 ASCII")?,
            16,
        )
        .map_err(|_| "\\u 转义不是合法十六进制")?;
        self.i += 4;
        Ok(code)
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.i;
        while let Some(&b) = self.s.get(self.i) {
            if matches!(b, b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') {
                self.i += 1;
            } else {
                break;
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i]).map_err(|_| "数字不是 ASCII")?;
        let b = text.as_bytes();
        let mut i = 0usize;
        if b.get(i) == Some(&b'-') {
            i += 1;
        }
        if i >= b.len() {
            return Err(format!("不是合法数字：{text}"));
        }
        if b[i] == b'0' {
            i += 1;
            if b.get(i).is_some_and(u8::is_ascii_digit) {
                return Err(format!("JSON 数字不能有前导零：{text}"));
            }
        } else if (b'1'..=b'9').contains(&b[i]) {
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
        } else {
            return Err(format!("不是合法数字：{text}"));
        }
        if b.get(i) == Some(&b'.') {
            i += 1;
            let digits = i;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            if i == digits {
                return Err(format!("小数点后缺少数字：{text}"));
            }
        }
        if matches!(b.get(i), Some(b'e' | b'E')) {
            i += 1;
            if matches!(b.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let digits = i;
            while b.get(i).is_some_and(u8::is_ascii_digit) {
                i += 1;
            }
            if i == digits {
                return Err(format!("指数缺少数字：{text}"));
            }
        }
        if i != b.len() {
            return Err(format!("不是合法数字：{text}"));
        }
        text.parse::<f64>()
            .map(Json::Num)
            .map_err(|_| format!("不是合法数字：{text}"))
    }

    fn array(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(Json::Arr(items));
        }
        loop {
            items.push(self.value()?);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err("数组里期望逗号或 ]".into()),
            }
        }
    }

    fn object(&mut self) -> Result<Json, String> {
        self.i += 1;
        let mut items: Vec<(String, Json)> = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(Json::Obj(items));
        }
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'"') {
                return Err("对象的键必须是字符串".into());
            }
            let k = self.string()?;
            self.ws();
            if self.s.get(self.i) != Some(&b':') {
                return Err("对象里期望冒号".into());
            }
            self.i += 1;
            let v = self.value()?;
            items.push((k, v));
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Json::Obj(items));
                }
                _ => return Err("对象里期望逗号或 }".into()),
            }
        }
    }
}

pub fn parse_json(text: &str) -> Result<Json, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut p = JP {
        s: text.as_bytes(),
        i: 0,
        depth: 0,
    };
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err("JSON 结束后还有多余内容".into());
    }
    Ok(v)
}

/// 路径语法：`a.b[2].c`，也接受 `$` 开头表示根。
fn navigate<'a>(root: &'a Json, path: &str) -> Result<&'a Json, String> {
    let mut cur = root;
    let mut rest = path.trim();
    if let Some(r) = rest.strip_prefix('$') {
        rest = r;
    }
    if rest.is_empty() {
        return Ok(cur);
    }
    let mut seg = String::new();
    let mut i = 0;
    let bytes: Vec<char> = rest.chars().collect();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == '.' || ch == '/' {
            if !seg.is_empty() {
                cur = step_key(cur, &seg)?;
                seg.clear();
            }
            i += 1;
        } else if ch == '[' {
            if !seg.is_empty() {
                cur = step_key(cur, &seg)?;
                seg.clear();
            }
            let mut idx = String::new();
            i += 1;
            while i < bytes.len() && bytes[i] != ']' {
                idx.push(bytes[i]);
                i += 1;
            }
            if i >= bytes.len() {
                return Err("路径里的 [ 没有闭合".into());
            }
            i += 1;
            let n: usize = idx.trim().parse().map_err(|_| "下标必须是整数")?;
            cur = step_index(cur, n)?;
        } else {
            seg.push(ch);
            i += 1;
        }
    }
    if !seg.is_empty() {
        cur = step_key(cur, &seg)?;
    }
    Ok(cur)
}

fn step_key<'a>(v: &'a Json, key: &str) -> Result<&'a Json, String> {
    match v {
        Json::Obj(items) => items
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
            .ok_or_else(|| format!("JSON 里没有键 `{key}`")),
        // 文档约定数组路径可以直接写 `items/0/id`；也保留 `[0]` 形式。
        Json::Arr(items) => key
            .parse::<usize>()
            .map_err(|_| format!("数组下标 `{key}` 不是整数"))
            .and_then(|n| {
                items
                    .get(n)
                    .ok_or_else(|| format!("JSON 数组下标 {n} 越界（长度 {}）", items.len()))
            }),
        _ => Err(format!("`{key}` 不是对象或数组")),
    }
}

fn step_index(v: &Json, n: usize) -> Result<&Json, String> {
    match v {
        Json::Arr(items) => items
            .get(n)
            .ok_or_else(|| format!("下标 {n} 越界（长度 {}）", items.len())),
        _ => Err("不能用下标取非数组值".into()),
    }
}

fn json_text(v: &Json) -> String {
    match v {
        Json::Null => "null".into(),
        Json::Bool(b) => b.to_string(),
        Json::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 9e15 {
                format!("{}", *n as i64)
            } else {
                format!("{n}")
            }
        }
        Json::Str(s) => s.clone(),
        Json::Arr(_) | Json::Obj(_) => render(v),
    }
}

pub fn render(v: &Json) -> String {
    match v {
        Json::Str(s) => {
            let mut out = String::from("\"");
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
            out
        }
        Json::Null => "null".into(),
        Json::Bool(b) => b.to_string(),
        Json::Num(n) => json_text(&Json::Num(*n)),
        Json::Arr(items) => format!(
            "[{}]",
            items.iter().map(render).collect::<Vec<_>>().join(",")
        ),
        Json::Obj(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(|(k, v)| format!("{}:{}", render(&Json::Str(k.clone())), render(v)))
                .collect::<Vec<_>>()
                .join(",")
        ),
    }
}

pub fn json_get(text: &str, path: &str) -> Result<String, String> {
    let root = parse_json(text)?;
    let v = navigate(&root, path)?;
    Ok(json_text(v))
}

pub fn json_count(text: &str, path: &str) -> Result<usize, String> {
    let root = parse_json(text)?;
    let v = navigate(&root, path)?;
    match v {
        Json::Arr(items) => Ok(items.len()),
        Json::Obj(items) => Ok(items.len()),
        Json::Str(s) => Ok(s.chars().count()),
        _ => Err("只有数组、对象、字符串能取长度".into()),
    }
}

pub fn json_valid(text: &str) -> bool {
    parse_json(text).is_ok()
}

/// 把一个普通字符串写成 JSON 字符串字面量**内容**（不含两侧引号）。
/// 调用方负责加引号：`System.Serialization::Member` 就按这个约定拼成员。
pub fn json_escape(s: &str) -> String {
    let quoted = render(&Json::Str(s.to_string()));
    quoted
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(&quoted)
        .to_string()
}

// ---------------- 正则 ----------------
//
// 支持的子集：字面量、`.`、`*`、`+`、`?`、`[abc]`、`[a-z]`、`[^...]`、`\d`、`\w`、
// `\s`、`^`、`$`。够覆盖日志过滤、参数校验这类实际用途；不追求完整 PCRE。

#[derive(Clone, Debug)]
enum Node {
    Char(char),
    Any,
    Class { neg: bool, items: Vec<(char, char)> },
    Group(Box<Node>),
    Star(Box<Node>),
    Plus(Box<Node>),
    Opt(Box<Node>),
    Start,
    End,
}

pub struct Regex {
    nodes: Vec<Node>,
    anchored_start: bool,
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pattern.chars().collect();
        let mut p = RP {
            c: chars,
            i: 0,
            depth: 0,
        };
        let nodes = p.seq()?;
        let count = node_count(&nodes);
        if count > MAX_REGEX_NODES {
            return Err(format!(
                "正则节点数 {count} 超过上限 {MAX_REGEX_NODES}，拒绝继续解析"
            ));
        }
        // 解析阶段只允许 `^ $` 出现在首尾；中间位置按字面量处理。
        let anchored_start = matches!(nodes.first(), Some(Node::Start));
        Ok(Regex {
            nodes,
            anchored_start,
        })
    }

    pub fn is_match(&self, text: &str) -> bool {
        let chars: Vec<char> = text.chars().collect();
        if self.anchored_start {
            return self.match_seq(&chars, 0, 0);
        }
        for start in 0..=chars.len() {
            if self.match_seq(&chars, start, 0) {
                return true;
            }
        }
        false
    }

    fn match_seq(&self, text: &[char], at: usize, ni: usize) -> bool {
        if ni == self.nodes.len() {
            return true;
        }
        match &self.nodes[ni] {
            Node::Start => {
                if at == 0 {
                    self.match_seq(text, at, ni + 1)
                } else {
                    false
                }
            }
            Node::End => {
                if at == text.len() {
                    self.match_seq(text, at, ni + 1)
                } else {
                    false
                }
            }
            Node::Star(inner) => {
                let mut k = at;
                loop {
                    if self.match_seq(text, k, ni + 1) {
                        return true;
                    }
                    if k < text.len() && self.match_one(text[k], inner) {
                        k += 1;
                    } else {
                        return false;
                    }
                }
            }
            Node::Plus(inner) => {
                let mut k = at;
                if k >= text.len() || !self.match_one(text[k], inner) {
                    return false;
                }
                k += 1;
                loop {
                    if self.match_seq(text, k, ni + 1) {
                        return true;
                    }
                    if k < text.len() && self.match_one(text[k], inner) {
                        k += 1;
                    } else {
                        return false;
                    }
                }
            }
            Node::Opt(inner) => {
                if at < text.len() && self.match_one(text[at], inner)
                    && self.match_seq(text, at + 1, ni + 1) {
                        return true;
                    }
                self.match_seq(text, at, ni + 1)
            }
            node => {
                if at < text.len() && self.match_one(text[at], node) {
                    self.match_seq(text, at + 1, ni + 1)
                } else {
                    false
                }
            }
        }
    }

    fn match_one(&self, ch: char, node: &Node) -> bool {
        match node {
            Node::Char(c) => *c == ch,
            Node::Any => ch != '\n',
            Node::Class { neg, items } => {
                let hit = items.iter().any(|(a, b)| ch >= *a && ch <= *b);
                if *neg {
                    !hit
                } else {
                    hit
                }
            }
            Node::Group(inner) => match &**inner {
                Node::Char(_) | Node::Any | Node::Class { .. } | Node::Group(_) => {
                    self.match_one(ch, inner)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// 返回第一个匹配片段（含偏移）。
    pub fn first_match(&self, text: &str) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let starts: Vec<usize> = if self.anchored_start {
            vec![0]
        } else {
            (0..=chars.len()).collect()
        };
        for start in starts {
            let mut best = None;
            for end in start..=chars.len() {
                if self.match_span(&chars, start, end) {
                    best = Some(end);
                }
            }
            if let Some(end) = best {
                return Some((start, end));
            }
        }
        None
    }

    fn match_span(&self, text: &[char], at: usize, end: usize) -> bool {
        self.match_seq_end(text, at, 0, end)
    }

    fn match_seq_end(&self, text: &[char], at: usize, ni: usize, end: usize) -> bool {
        if ni == self.nodes.len() {
            return at == end;
        }
        match &self.nodes[ni] {
            Node::Start => at == 0 && self.match_seq_end(text, at, ni + 1, end),
            Node::End => at == end && self.match_seq_end(text, at, ni + 1, end),
            Node::Star(inner) => {
                let mut k = at;
                loop {
                    if self.match_seq_end(text, k, ni + 1, end) {
                        return true;
                    }
                    if k < end && self.match_one(text[k], inner) {
                        k += 1;
                    } else {
                        return false;
                    }
                }
            }
            Node::Plus(inner) => {
                let mut k = at;
                if k >= end || !self.match_one(text[k], inner) {
                    return false;
                }
                k += 1;
                loop {
                    if self.match_seq_end(text, k, ni + 1, end) {
                        return true;
                    }
                    if k < end && self.match_one(text[k], inner) {
                        k += 1;
                    } else {
                        return false;
                    }
                }
            }
            Node::Opt(inner) => {
                if at < end && self.match_one(text[at], inner)
                    && self.match_seq_end(text, at + 1, ni + 1, end) {
                        return true;
                    }
                self.match_seq_end(text, at, ni + 1, end)
            }
            node => {
                if at < end && self.match_one(text[at], node) {
                    self.match_seq_end(text, at + 1, ni + 1, end)
                } else {
                    false
                }
            }
        }
    }

    pub fn replace_all(&self, text: &str, with: &str) -> String {
        let chars: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut i = 0usize;
        while i <= chars.len() {
            let mut best = None;
            for end in i..=chars.len() {
                if self.match_span(&chars, i, end) {
                    best = Some(end);
                }
            }
            if let Some(end) = best.filter(|e| *e > i) {
                out.push_str(with);
                i = end;
            } else {
                if i < chars.len() {
                    out.push(chars[i]);
                }
                i += 1;
            }
        }
        out
    }
}

struct RP {
    c: Vec<char>,
    i: usize,
    depth: usize,
}

const MAX_REGEX_DEPTH: usize = 128;
const MAX_REGEX_NODES: usize = 1024;

fn node_count(nodes: &[Node]) -> usize {
    nodes.iter().map(node_count_one).sum()
}

fn node_count_one(node: &Node) -> usize {
    1 + match node {
        Node::Group(inner) | Node::Star(inner) | Node::Plus(inner) | Node::Opt(inner) => {
            node_count_one(inner)
        }
        _ => 0,
    }
}

impl RP {
    fn seq(&mut self) -> Result<Vec<Node>, String> {
        if self.depth >= MAX_REGEX_DEPTH {
            return Err(format!("正则嵌套超过 {MAX_REGEX_DEPTH} 层，拒绝继续解析"));
        }
        self.depth += 1;
        let result = self.seq_inner();
        self.depth -= 1;
        result
    }

    fn seq_inner(&mut self) -> Result<Vec<Node>, String> {
        let mut out = Vec::new();
        while self.i < self.c.len() {
            let ch = self.c[self.i];
            if ch == ')' {
                break;
            }
            let atom = match ch {
                '^' => {
                    self.i += 1;
                    Node::Start
                }
                '$' => {
                    self.i += 1;
                    Node::End
                }
                '(' => {
                    self.i += 1;
                    let inner = self.seq()?;
                    if self.i >= self.c.len() || self.c[self.i] != ')' {
                        return Err("正则缺少右括号".into());
                    }
                    self.i += 1;
                    Node::Group(Box::new(inner.into_iter().next().unwrap_or(Node::Any)))
                }
                '[' => self.class()?,
                '.' => {
                    self.i += 1;
                    Node::Any
                }
                '\\' => {
                    self.i += 1;
                    let e = *self.c.get(self.i).ok_or("正则尾部有孤立反斜杠")?;
                    self.i += 1;
                    match e {
                        'd' => Node::Class {
                            neg: false,
                            items: vec![('0', '9')],
                        },
                        'w' => Node::Class {
                            neg: false,
                            items: vec![('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')],
                        },
                        's' => Node::Class {
                            neg: false,
                            items: vec![(' ', ' '), ('\t', '\t'), ('\n', '\n')],
                        },
                        other => Node::Char(other),
                    }
                }
                '*' => return Err("* 前面没有可重复的元素".into()),
                '+' => return Err("+ 前面没有可重复的元素".into()),
                '?' => return Err("? 前面没有可重复的元素".into()),
                c => {
                    self.i += 1;
                    Node::Char(c)
                }
            };
            let quant = match self.c.get(self.i) {
                Some('*') => {
                    self.i += 1;
                    Some(0u8)
                }
                Some('+') => {
                    self.i += 1;
                    Some(1u8)
                }
                Some('?') => {
                    self.i += 1;
                    Some(2u8)
                }
                _ => None,
            };
            out.push(match quant {
                Some(0) => Node::Star(Box::new(atom)),
                Some(1) => Node::Plus(Box::new(atom)),
                Some(2) => Node::Opt(Box::new(atom)),
                _ => atom,
            });
        }
        Ok(out)
    }

    fn class(&mut self) -> Result<Node, String> {
        self.i += 1;
        let mut neg = false;
        if self.c.get(self.i) == Some(&'^') {
            neg = true;
            self.i += 1;
        }
        let mut items = Vec::new();
        while self.i < self.c.len() && self.c[self.i] != ']' {
            let a = self.c[self.i];
            if a == '\\' {
                self.i += 1;
                let e = *self.c.get(self.i).ok_or("字符类尾部有孤立反斜杠")?;
                self.i += 1;
                match e {
                    'd' => items.push(('0', '9')),
                    'w' => items.extend([('a', 'z'), ('A', 'Z'), ('0', '9'), ('_', '_')]),
                    's' => items.extend([(' ', ' '), ('\t', '\t'), ('\n', '\n')]),
                    other => items.push((other, other)),
                }
                continue;
            }
            self.i += 1;
            if self.c.get(self.i) == Some(&'-')
                && self.c.get(self.i + 1).map(|c| *c != ']').unwrap_or(false)
            {
                let b = self.c[self.i + 1];
                self.i += 2;
                items.push((a, b));
            } else {
                items.push((a, a));
            }
        }
        if self.i >= self.c.len() || self.c[self.i] != ']' {
            return Err("字符类缺少 ]".into());
        }
        self.i += 1;
        Ok(Node::Class { neg, items })
    }
}

pub fn regex_is_match(pattern: &str, text: &str) -> Result<bool, String> {
    Ok(Regex::new(pattern)?.is_match(text))
}

pub fn regex_replace(pattern: &str, text: &str, with: &str) -> Result<String, String> {
    Ok(Regex::new(pattern)?.replace_all(text, with))
}

pub fn regex_first(pattern: &str, text: &str) -> Result<Option<String>, String> {
    let re = Regex::new(pattern)?;
    Ok(re
        .first_match(text)
        .map(|(s, e)| text.chars().skip(s).take(e - s).collect()))
}

// ---------------- 路径 ----------------

/// 统一成反斜杠，便于比较；`\\?\` 前缀保留。
fn norm(p: &str) -> String {
    p.replace('/', "\\")
}

pub fn path_dirname(p: &str) -> String {
    let n = norm(p);
    if n.is_empty() {
        return String::new();
    }
    // 与 .NET Path.GetDirectoryName 对齐：
    // - 没有目录部分时返回空串（不再是 "."）
    // - 根 `\`、`C:\`、UNC 共享根 `\\server\share` 返回空串
    // - 以分隔符结尾时，去掉一个尾分隔符后整体就是目录；`a\b\` -> `a\b`
    if n.ends_with('\\') {
        let without = n.trim_end_matches('\\').to_string();
        if without.is_empty() || without == "\\" {
            return String::new();
        }
        if is_drive_root(&without) {
            return String::new();
        }
        // `\\server\share\` 的目录是共享根；只去掉一个尾分隔符。
        if is_unc_share_root(&without) {
            return without;
        }
        return without;
    }
    if is_drive_root(&n) || n == "\\" {
        return String::new();
    }
    if is_unc_share_root(&n) {
        return String::new();
    }
    match n.rfind('\\') {
        Some(0) => "\\".into(),
        Some(i) => {
            let head = &n[..i];
            if head.ends_with(':') {
                format!("{head}\\")
            } else {
                head.to_string()
            }
        }
        None => {
            if n.len() == 2 && n.ends_with(':') && n.as_bytes()[0].is_ascii_alphabetic() {
                n.to_string()
            } else {
                String::new()
            }
        }
    }
}

fn is_drive_root(s: &str) -> bool {
    s.len() == 2 && s.ends_with(':') && s.as_bytes()[0].is_ascii_alphabetic()
}

fn is_unc_share_root(s: &str) -> bool {
    s.starts_with("\\\\") && s[2..].split('\\').count() == 2
}

pub fn path_basename(p: &str) -> String {
    let n = norm(p);
    // 与 .NET Path.GetFileName 一致：以分隔符结尾的路径没有文件名。
    if n.ends_with('\\') {
        return String::new();
    }
    n.rsplit('\\').next().unwrap_or("").to_string()
}

pub fn path_ext(p: &str) -> String {
    let base = path_basename(p);
    match base.rfind('.') {
        Some(i) if i > 0 => base[i..].to_string(),
        _ => String::new(),
    }
}

pub fn path_stem(p: &str) -> String {
    let base = path_basename(p);
    match base.rfind('.') {
        Some(i) if i > 0 => base[..i].to_string(),
        _ => base,
    }
}

pub fn path_change_ext(p: &str, ext: &str) -> String {
    let n = norm(p);
    let base = path_basename(&n);
    let keep = match base.rfind('.') {
        Some(i) if i > 0 => &n[..n.len() - (base.len() - i)],
        _ => &n,
    };
    let ext = ext.trim_start_matches('.');
    if ext.is_empty() {
        keep.to_string()
    } else {
        format!("{keep}.{ext}")
    }
}

pub fn path_combine(a: &str, b: &str) -> String {
    if b.is_empty() {
        return a.to_string();
    }
    let b_n = norm(b);
    if b_n.len() >= 2
        && b_n.as_bytes()[0].is_ascii_alphabetic()
        && b_n.as_bytes()[1] == b':'
    {
        return b_n;
    }
    if b_n.starts_with('\\') {
        return b_n;
    }
    let a_n = norm(a);
    if a_n.is_empty() {
        return b_n;
    }
    format!("{}\\{}", a_n.trim_end_matches('\\'), b_n.trim_start_matches('\\'))
}

/// Windows 路径是否是绝对路径：以 `\` 开头（含 UNC），或 `X:` 盘符开头。
pub fn path_is_absolute(p: &str) -> bool {
    let b = p.as_bytes();
    if b.first() == Some(&b'\\') {
        return true;
    }
    b.len() >= 3
        && b[1] == b':'
        && b[0].is_ascii_alphabetic()
        && matches!(b[2], b'\\' | b'/')
}

/// 当前 UTC 时间，格式 `YYYY-MM-DD HH:MM:SS`。不引入时区库，
/// 需要本地时间时由调用方自行换算偏移。
pub fn utc_now_text() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_reads_utf8_and_surrogate_pairs() {
        let doc = parse_json(r#"{"name":"中国","emoji":"\uD83D\uDE00"}"#).unwrap();
        assert_eq!(json_text(navigate(&doc, "name").unwrap()), "中国");
        let emoji = json_text(navigate(&doc, "emoji").unwrap());
        assert_eq!(emoji, "😀");
    }

    #[test]
    fn json_rejects_nonstandard_numbers_and_controls() {
        for bad in ["+1", "01", "-", "1.", "1e", "[1,]", "\"a\nb\""] {
            assert!(parse_json(bad).is_err(), "应当拒绝 {bad}");
        }
        for good in ["0", "-0", "1.5", "1e3", "1E-2", "12345678901234567890"] {
            assert!(parse_json(good).is_ok(), "应当接受 {good}");
        }
    }

    #[test]
    fn json_escape_roundtrips_quotes_and_newlines() {
        let raw = "a\"b\\c\n中";
        let escaped = json_escape(raw);
        let parsed = parse_json(&format!("\"{escaped}\"")).unwrap();
        assert_eq!(json_text(&parsed), raw);
    }

    #[test]
    fn rejects_deep_json_and_regex_without_stack_overflow() {
        assert!(parse_json("\u{feff}{}").is_ok());
        let deep = format!("{}0{}", "[".repeat(2000), "]".repeat(2000));
        assert!(parse_json(&deep).is_err());
        let nested = format!("{}a{}", "(".repeat(2000), ")".repeat(2000));
        assert!(Regex::new(&nested).is_err());
        let long = "a".repeat(2048);
        assert!(Regex::new(&long).is_err());
    }

    #[test]
    fn path_helpers_cover_empty_and_drive_cases() {        assert_eq!(path_basename(r"C:\data\report.csv"), "report.csv");
        assert_eq!(path_ext(r"C:\data\report.csv"), ".csv");
        assert_eq!(path_stem(r"C:\data\report.csv"), "report");
        assert_eq!(path_combine(r"C:\data", r"out\log.txt"), r"C:\data\out\log.txt");
        assert_eq!(path_combine("", "x.txt"), "x.txt");
        assert_eq!(path_dirname("report.csv"), "");
        assert_eq!(path_dirname("\\"), "");
        assert_eq!(path_dirname("C:\\"), "");
        assert_eq!(path_dirname("a/b/"), "a\\b");
        assert_eq!(path_basename("a/b/"), "");
        assert_eq!(path_ext("a/b/"), "");
        assert_eq!(path_combine("a", "/b"), "\\b");
    }
}

