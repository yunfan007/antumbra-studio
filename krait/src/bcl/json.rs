//! BCL 的 JSON（`Json.parse`、`Json.stringify`）。
//!
//! 中间表示 `J` 与运行时的 `V` 分开，避免 BCL 层反过来依赖虚拟机。

#[derive(Clone, Debug, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    pub fn to_json(&self) -> String {
        let mut s = String::new();
        write_j(self, &mut s);
        s
    }
}

/// `Json.pretty`：两空格缩进、冒号后一个空格。给人看/写进配置文件用。
pub fn pretty(j: &J) -> String {
    let mut s = String::new();
    write_pretty(j, 0, &mut s);
    s
}

fn write_pretty(v: &J, depth: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    match v {
        J::Arr(items) if !items.is_empty() => {
            out.push_str("[\n");
            for (i, it) in items.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                write_pretty(it, depth + 1, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push(']');
        }
        J::Obj(ps) if !ps.is_empty() => {
            out.push_str("{\n");
            for (i, (k, val)) in ps.iter().enumerate() {
                out.push_str(&pad(depth + 1));
                write_str(k, out);
                out.push_str(": ");
                write_pretty(val, depth + 1, out);
                if i + 1 < ps.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&pad(depth));
            out.push('}');
        }
        // 空容器和标量沿用紧凑写法：`[]` `{}` `1` `"x"` 不该被拆成三行
        other => write_j(other, out),
    }
}

fn write_j(v: &J, out: &mut String) {
    match v {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Int(i) => out.push_str(&i.to_string()),
        J::Float(f) => {
            if f.fract() == 0.0 && f.is_finite() {
                out.push_str(&format!("{f:.1}"));
            } else {
                out.push_str(&f.to_string());
            }
        }
        J::Str(s) => write_str(s, out),
        J::Arr(items) => {
            out.push('[');
            for (i, it) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_j(it, out);
            }
            out.push(']');
        }
        J::Obj(items) => {
            out.push('{');
            for (i, (k, val)) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(k, out);
                out.push(':');
                write_j(val, out);
            }
            out.push('}');
        }
    }
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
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
}

pub fn parse(text: &str) -> Result<J, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut p = P { s: chars, i: 0 };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i < p.s.len() {
        return Err(format!("JSON 在第 {} 个字符处多出内容", p.i));
    }
    Ok(v)
}

struct P {
    s: Vec<char>,
    i: usize,
}

impl P {
    fn ws(&mut self) {
        while matches!(self.s.get(self.i), Some(' ') | Some('\t') | Some('\n') | Some('\r')) {
            self.i += 1;
        }
    }

    fn eat(&mut self, c: char) -> bool {
        if self.s.get(self.i) == Some(&c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn lit(&mut self, w: &str) -> bool {
        let cs: Vec<char> = w.chars().collect();
        if self.s.len() >= self.i + cs.len() && self.s[self.i..self.i + cs.len()] == cs[..] {
            self.i += cs.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self) -> Result<J, String> {
        self.ws();
        match self.s.get(self.i) {
            None => Err("JSON 意外结束".into()),
            Some('n') => {
                if self.lit("null") {
                    Ok(J::Null)
                } else {
                    Err("JSON 的 null 拼错".into())
                }
            }
            Some('t') => {
                if self.lit("true") {
                    Ok(J::Bool(true))
                } else {
                    Err("JSON 的 true 拼错".into())
                }
            }
            Some('f') => {
                if self.lit("false") {
                    Ok(J::Bool(false))
                } else {
                    Err("JSON 的 false 拼错".into())
                }
            }
            Some('"') => Ok(J::Str(self.string()?)),
            Some('[') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.eat(']') {
                    return Ok(J::Arr(items));
                }
                loop {
                    items.push(self.value()?);
                    self.ws();
                    if self.eat(',') {
                        continue;
                    }
                    if self.eat(']') {
                        break;
                    }
                    return Err("JSON 数组缺少 `,` 或 `]`".into());
                }
                Ok(J::Arr(items))
            }
            Some('{') => {
                self.i += 1;
                let mut items = Vec::new();
                self.ws();
                if self.eat('}') {
                    return Ok(J::Obj(items));
                }
                loop {
                    self.ws();
                    let k = self.string()?;
                    self.ws();
                    if !self.eat(':') {
                        return Err("JSON 对象缺少 `:`".into());
                    }
                    let v = self.value()?;
                    items.push((k, v));
                    self.ws();
                    if self.eat(',') {
                        continue;
                    }
                    if self.eat('}') {
                        break;
                    }
                    return Err("JSON 对象缺少 `,` 或 `}`".into());
                }
                Ok(J::Obj(items))
            }
            Some(_) => self.number(),
        }
    }

    fn string(&mut self) -> Result<String, String> {
        if !self.eat('"') {
            return Err("JSON 字符串应以 `\"` 开头".into());
        }
        let mut out = String::new();
        loop {
            let c = *self.s.get(self.i).ok_or_else(|| "JSON 字符串没闭合".to_string())?;
            self.i += 1;
            match c {
                '"' => break,
                '\\' => {
                    let e = *self.s.get(self.i).ok_or_else(|| "转义结尾".to_string())?;
                    self.i += 1;
                    match e {
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        '/' => out.push('/'),
                        'b' => out.push('\u{0008}'),
                        'f' => out.push('\u{000c}'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        'u' => {
                            let mut code = 0u32;
                            for _ in 0..4 {
                                let h = *self.s.get(self.i).ok_or_else(|| "\\u 缺位".to_string())?;
                                self.i += 1;
                                code = code * 16 + h.to_digit(16).ok_or_else(|| "\\u 不是十六进制".to_string())?;
                            }
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        other => return Err(format!("不认识的转义 \\{other}")),
                    }
                }
                c => out.push(c),
            }
        }
        Ok(out)
    }

    fn number(&mut self) -> Result<J, String> {
        let start = self.i;
        if matches!(self.s.get(self.i), Some('-')) {
            self.i += 1;
        }
        let mut is_float = false;
        while let Some(c) = self.s.get(self.i) {
            if c.is_ascii_digit() {
                self.i += 1;
            } else if *c == '.' || *c == 'e' || *c == 'E' || *c == '+' || *c == '-' {
                is_float = true;
                self.i += 1;
            } else {
                break;
            }
        }
        let txt: String = self.s[start..self.i].iter().collect();
        if txt.is_empty() {
            return Err("JSON 里出现不是值的东西".into());
        }
        if is_float {
            txt.parse::<f64>().map(J::Float).map_err(|e| format!("JSON 数字 {txt} 解析失败: {e}"))
        } else {
            txt.parse::<i64>().map(J::Int).map_err(|e| format!("JSON 数字 {txt} 解析失败: {e}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let src = r#"{"a":1,"b":[true,null,"x\ny"],"c":{"d":-2.5}}"#;
        let v = parse(src).unwrap();
        let back = v.to_json();
        assert_eq!(parse(&back).unwrap(), v);
        assert!(back.contains("\"x\\ny\""));
    }

    #[test]
    fn errors() {
        assert!(parse("{").is_err());
        assert!(parse("[1,]").is_err());
        assert!(parse("nul").is_err());
    }
}
