//! 诊断基础设施：四域码（UM/PB/XL/GF/WB）与可定位输出（规范第 11 章、附录 F.7）。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Diag {
    pub code: &'static str,
    pub level: Level,
    pub file: String,
    pub line: u32,
    pub msg: String,
    pub remedy: Option<String>,
    /// 路径、上下文等附注，渲染在诊断之后。
    pub notes: Vec<String>,
}

impl Diag {
    pub fn error(code: &'static str, file: &str, line: u32, msg: impl Into<String>) -> Diag {
        Diag {
            code,
            level: Level::Error,
            file: file.to_string(),
            line,
            msg: msg.into(),
            remedy: None,
            notes: Vec::new(),
        }
    }

    pub fn warning(code: &'static str, file: &str, line: u32, msg: impl Into<String>) -> Diag {
        Diag {
            code,
            level: Level::Warning,
            file: file.to_string(),
            line,
            msg: msg.into(),
            remedy: None,
            notes: Vec::new(),
        }
    }

    pub fn remedy(mut self, r: impl Into<String>) -> Diag {
        self.remedy = Some(r.into());
        self
    }

    pub fn note(mut self, n: impl Into<String>) -> Diag {
        self.notes.push(n.into());
        self
    }

    pub fn render(&self) -> String {
        let level = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        let mut s = format!(
            "{}:{}: {}[{}]: {}",
            self.file, self.line, level, self.code, self.msg
        );
        for n in &self.notes {
            s.push_str("\n   = ");
            s.push_str(n);
        }
        if let Some(r) = &self.remedy {
            s.push_str("\n   = 建议: ");
            s.push_str(r);
        }
        s
    }
}

#[derive(Default, Debug)]
pub struct DiagBag {
    pub items: Vec<Diag>,
}

impl DiagBag {
    pub fn new() -> DiagBag {
        DiagBag { items: Vec::new() }
    }

    pub fn push(&mut self, d: Diag) {
        self.items.push(d);
    }

    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.level == Level::Error)
    }

    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.level == Level::Error)
            .count()
    }

    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.level == Level::Warning)
            .count()
    }

    pub fn extend(&mut self, other: DiagBag) {
        self.items.extend(other.items);
    }

    pub fn render(&self) -> String {
        self.items
            .iter()
            .map(|d| d.render())
            .collect::<Vec<_>>()
            .join("\n")
    }
}
