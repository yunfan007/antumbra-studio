//! BCL 正则（`Regex.match`、`Regex.replace`）。
//!
//! 语法子集：字面量、`.`、字符类 `[...]`（含 `^` 取反与 `a-z` 区间）、
//! 预定义类 `\d \w \s`（大写为取反）、锚点 `^ $`、量词 `* + ? {m} {m,} {m,n}`、
//! 分组 `( )`（可捕获，`(?: )` 不捕获）、或 `|`、转义 `\.` 等。
//! 匹配是回溯式的最左贪婪匹配，不做 DFA 化 —— 够用且行为可预期。

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Lit(char),
    Any,
    Class { neg: bool, items: Vec<ClassItem> },
    Start,
    End,
    Star(Box<Node>),
    Plus(Box<Node>),
    Opt(Box<Node>),
    Repeat(Box<Node>, usize, Option<usize>),
    Group(Box<Node>, Option<usize>),
    Concat(Vec<Node>),
    Alt(Vec<Node>),
}

#[derive(Clone, Debug)]
enum ClassItem {
    Ch(char),
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

type Caps = Vec<Option<(usize, usize)>>;

pub struct Regex {
    root: Node,
    pub groups: usize,
    src: String,
}

impl Regex {
    pub fn new(pat: &str) -> Result<Regex, String> {
        let chars: Vec<char> = pat.chars().collect();
        let mut p = Parser { s: chars, i: 0, groups: 0 };
        let root = p.parse_alt()?;
        if p.i < p.s.len() {
            return Err(format!("正则在第 {} 个字符处没解析完: {}", p.i, pat));
        }
        Ok(Regex { root, groups: p.groups, src: pat.to_string() })
    }

    pub fn source(&self) -> &str {
        &self.src
    }

    /// 最左匹配，返回 (start, end, 各分组 span)。
    pub fn find_at(&self, s: &[char], from: usize) -> Option<(usize, usize, Caps)> {
        for start in from..=s.len() {
            let caps: Caps = vec![None; self.groups + 1];
            if let Some((end, mut c)) = match_node(&self.root, s, start, &caps).into_iter().next() {
                c[0] = Some((start, end));
                return Some((start, end, c));
            }
        }
        None
    }

    pub fn is_match(&self, text: &str) -> bool {
        let s: Vec<char> = text.chars().collect();
        self.find_at(&s, 0).is_some()
    }

    /// 全部替换；`rep` 里 `$0`..`$9` 取分组。
    pub fn replace_all(&self, text: &str, rep: &str) -> String {
        let s: Vec<char> = text.chars().collect();
        let mut out = String::new();
        let mut pos = 0usize;
        while pos <= s.len() {
            match self.find_at(&s, pos) {
                None => {
                    out.extend(&s[pos..]);
                    break;
                }
                Some((a, b, caps)) => {
                    out.extend(&s[pos..a]);
                    let mut it = rep.chars().peekable();
                    while let Some(c) = it.next() {
                        if c == '$' {
                            match it.peek().and_then(|d| d.to_digit(10)) {
                                Some(d) => {
                                    it.next();
                                    if let Some(Some((gs, ge))) = caps.get(d as usize) {
                                        out.extend(&s[*gs..*ge]);
                                    }
                                }
                                None => out.push('$'),
                            }
                        } else {
                            out.push(c);
                        }
                    }
                    if b == a {
                        if a < s.len() {
                            out.push(s[a]);
                        }
                        pos = a + 1;
                    } else {
                        pos = b;
                    }
                }
            }
        }
        out
    }
}

struct Parser {
    s: Vec<char>,
    i: usize,
    groups: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn parse_alt(&mut self) -> Result<Node, String> {
        let mut branches = vec![self.parse_concat()?];
        while self.eat('|') {
            branches.push(self.parse_concat()?);
        }
        if branches.len() == 1 {
            Ok(branches.pop().unwrap())
        } else {
            Ok(Node::Alt(branches))
        }
    }

    fn parse_concat(&mut self) -> Result<Node, String> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.parse_atom()?;
            items.push(self.parse_quant(atom)?);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().unwrap(),
            _ => Node::Concat(items),
        })
    }

    fn parse_quant(&mut self, atom: Node) -> Result<Node, String> {
        Ok(match self.peek() {
            Some('*') => {
                self.i += 1;
                Node::Star(Box::new(atom))
            }
            Some('+') => {
                self.i += 1;
                Node::Plus(Box::new(atom))
            }
            Some('?') => {
                self.i += 1;
                Node::Opt(Box::new(atom))
            }
            Some('{') => {
                self.i += 1;
                let min = self.parse_num()?;
                let max = if self.eat(',') {
                    if self.peek() == Some('}') {
                        None
                    } else {
                        Some(self.parse_num()?)
                    }
                } else {
                    Some(min)
                };
                if !self.eat('}') {
                    return Err("量词 `{` 没闭合".into());
                }
                Node::Repeat(Box::new(atom), min, max)
            }
            _ => atom,
        })
    }

    fn parse_num(&mut self) -> Result<usize, String> {
        let mut n = 0usize;
        let mut any = false;
        while let Some(c) = self.peek() {
            if let Some(d) = c.to_digit(10) {
                n = n * 10 + d as usize;
                any = true;
                self.i += 1;
            } else {
                break;
            }
        }
        if any {
            Ok(n)
        } else {
            Err("量词里缺数字".into())
        }
    }

    fn parse_atom(&mut self) -> Result<Node, String> {
        let c = self.peek().ok_or_else(|| "正则意外结束".to_string())?;
        match c {
            '.' => {
                self.i += 1;
                Ok(Node::Any)
            }
            '^' => {
                self.i += 1;
                Ok(Node::Start)
            }
            '$' => {
                self.i += 1;
                Ok(Node::End)
            }
            '(' => {
                self.i += 1;
                let mut idx = None;
                if self.peek() == Some('?') && self.s.get(self.i + 1) == Some(&':') {
                    self.i += 2;
                } else {
                    self.groups += 1;
                    idx = Some(self.groups);
                }
                let inner = self.parse_alt()?;
                if !self.eat(')') {
                    return Err("分组没闭合".into());
                }
                Ok(Node::Group(Box::new(inner), idx))
            }
            '[' => {
                self.i += 1;
                let mut neg = false;
                if self.peek() == Some('^') {
                    neg = true;
                    self.i += 1;
                }
                let mut items = Vec::new();
                let mut first = true;
                loop {
                    let ch = self.peek().ok_or_else(|| "字符类没闭合".to_string())?;
                    if ch == ']' && !first {
                        self.i += 1;
                        break;
                    }
                    first = false;
                    self.i += 1;
                    if ch == '\\' {
                        let e = self.peek().ok_or_else(|| "转义结尾".to_string())?;
                        self.i += 1;
                        items.push(match e {
                            'd' => ClassItem::Digit(true),
                            'D' => ClassItem::Digit(false),
                            'w' => ClassItem::Word(true),
                            'W' => ClassItem::Word(false),
                            's' => ClassItem::Space(true),
                            'S' => ClassItem::Space(false),
                            'n' => ClassItem::Ch('\n'),
                            't' => ClassItem::Ch('\t'),
                            other => ClassItem::Ch(other),
                        });
                        continue;
                    }
                    if self.peek() == Some('-')
                        && self.s.get(self.i + 1).map(|x| *x != ']').unwrap_or(false)
                    {
                        self.i += 1;
                        let hi = self.peek().ok_or_else(|| "区间没结束".to_string())?;
                        self.i += 1;
                        items.push(ClassItem::Range(ch, hi));
                    } else {
                        items.push(ClassItem::Ch(ch));
                    }
                }
                Ok(Node::Class { neg, items })
            }
            '\\' => {
                self.i += 1;
                let e = self.peek().ok_or_else(|| "转义结尾".to_string())?;
                self.i += 1;
                Ok(match e {
                    'd' => Node::Class { neg: false, items: vec![ClassItem::Digit(true)] },
                    'D' => Node::Class { neg: false, items: vec![ClassItem::Digit(false)] },
                    'w' => Node::Class { neg: false, items: vec![ClassItem::Word(true)] },
                    'W' => Node::Class { neg: false, items: vec![ClassItem::Word(false)] },
                    's' => Node::Class { neg: false, items: vec![ClassItem::Space(true)] },
                    'S' => Node::Class { neg: false, items: vec![ClassItem::Space(false)] },
                    'n' => Node::Lit('\n'),
                    't' => Node::Lit('\t'),
                    other => Node::Lit(other),
                })
            }
            _ => {
                self.i += 1;
                Ok(Node::Lit(c))
            }
        }
    }
}

fn class_hit(item: &ClassItem, c: char) -> bool {
    match item {
        ClassItem::Ch(x) => *x == c,
        ClassItem::Range(a, b) => *a <= c && c <= *b,
        ClassItem::Digit(pos) => c.is_ascii_digit() == *pos,
        ClassItem::Word(pos) => (c.is_alphanumeric() || c == '_') == *pos,
        ClassItem::Space(pos) => c.is_whitespace() == *pos,
    }
}

/// 回溯式匹配：返回该节点从 `pos` 出发所有可能的 (结束位置, 捕获)，贪婪者在前。
fn match_node(n: &Node, s: &[char], pos: usize, caps: &Caps) -> Vec<(usize, Caps)> {
    match n {
        Node::Empty => vec![(pos, caps.clone())],
        Node::Lit(c) => {
            if s.get(pos) == Some(c) {
                vec![(pos + 1, caps.clone())]
            } else {
                Vec::new()
            }
        }
        Node::Any => {
            if pos < s.len() && s[pos] != '\n' {
                vec![(pos + 1, caps.clone())]
            } else {
                Vec::new()
            }
        }
        Node::Class { neg, items } => match s.get(pos) {
            Some(c) => {
                let hit = items.iter().any(|it| class_hit(it, *c));
                if hit != *neg {
                    vec![(pos + 1, caps.clone())]
                } else {
                    Vec::new()
                }
            }
            None => Vec::new(),
        },
        Node::Start => {
            if pos == 0 {
                vec![(pos, caps.clone())]
            } else {
                Vec::new()
            }
        }
        Node::End => {
            if pos == s.len() {
                vec![(pos, caps.clone())]
            } else {
                Vec::new()
            }
        }
        Node::Star(inner) => {
            let mut levels: Vec<(usize, Caps)> = vec![(pos, caps.clone())];
            let mut cur = pos;
            loop {
                let last = levels.last().unwrap().clone();
                let nxt: Vec<(usize, Caps)> = match_node(inner, s, cur, &last.1)
                    .into_iter()
                    .filter(|(e, _)| *e > cur)
                    .collect();
                match nxt.into_iter().next() {
                    Some((e, c)) => {
                        levels.push((e, c));
                        cur = e;
                    }
                    None => break,
                }
            }
            levels.reverse();
            levels
        }
        Node::Plus(inner) => {
            let mut out = Vec::new();
            for (e, c) in match_node(inner, s, pos, caps) {
                if e == pos {
                    continue;
                }
                let star = Node::Star(inner.clone());
                out.extend(match_node(&star, s, e, &c));
            }
            out
        }
        Node::Opt(inner) => {
            let mut out = match_node(inner, s, pos, caps);
            out.push((pos, caps.clone()));
            out
        }
        Node::Repeat(inner, min, max) => {
            let mut levels: Vec<(usize, Caps)> = vec![(pos, caps.clone())];
            let mut count = 0usize;
            while max.map(|m| count < m).unwrap_or(true) {
                let cur = levels.last().unwrap().clone();
                let nxt: Vec<(usize, Caps)> = match_node(inner, s, cur.0, &cur.1)
                    .into_iter()
                    .filter(|(e, _)| *e > cur.0)
                    .collect();
                match nxt.into_iter().next() {
                    Some((e, c)) => {
                        levels.push((e, c));
                        count += 1;
                    }
                    None => break,
                }
            }
            let mut out: Vec<(usize, Caps)> = levels.into_iter().skip(*min).collect();
            out.reverse();
            out
        }
        Node::Group(inner, idx) => match_node(inner, s, pos, caps)
            .into_iter()
            .map(|(e, mut c)| {
                if let Some(i) = idx {
                    c[*i] = Some((pos, e));
                }
                (e, c)
            })
            .collect(),
        Node::Concat(items) => {
            let mut states: Vec<(usize, Caps)> = vec![(pos, caps.clone())];
            for it in items {
                let mut next = Vec::new();
                for (p, c) in states {
                    next.extend(match_node(it, s, p, &c));
                }
                if next.is_empty() {
                    return Vec::new();
                }
                states = next;
            }
            states
        }
        Node::Alt(branches) => {
            let mut out = Vec::new();
            for b in branches {
                out.extend(match_node(b, s, pos, caps));
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_and_classes() {
        let r = Regex::new("abc").unwrap();
        assert!(r.is_match("xxabcxx"));
        assert!(!r.is_match("abx"));
        let r = Regex::new(r"^\d{3}-\d{4}$").unwrap();
        assert!(r.is_match("555-1234"));
        assert!(!r.is_match("55-1234"));
        let r = Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").unwrap();
        assert!(r.is_match("hello_1"));
        assert!(!r.is_match("1abc"));
    }

    #[test]
    fn quantifiers_groups_alt() {
        let r = Regex::new(r"(cat|dog)+s?").unwrap();
        assert!(r.is_match("catdogs"));
        assert!(r.is_match("dogcat"));
        assert!(!r.is_match("cow"));
        let r = Regex::new(r"a[^ ]*z").unwrap();
        assert_eq!(r.replace_all("a1z a2z", "<$0>"), "<a1z> <a2z>");
        let r = Regex::new(r"a.*z").unwrap();
        assert_eq!(r.replace_all("a1z a2z", "<$0>"), "<a1z a2z>");
    }

    #[test]
    fn replace_with_groups() {
        let r = Regex::new(r"(\w+)@(\w+)").unwrap();
        assert_eq!(r.replace_all("bob@host", "$2:$1"), "host:bob");
    }
}
