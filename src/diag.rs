//! 诊断基础设施：四域码（UM/PB/XL/GF/WB）与可定位输出（规范第 11 章、附录 F.7）。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// 诊断级别。错误会中止编译，警告只提示。
pub enum Level {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
/// 一条诊断：码 + 级别 + 位置 + 说明（可选补救建议与附注）。
///
/// 码是稳定接口（`PN-L001` 这类）：文案可以改，码不能随便改——
/// 文档链接、IDE 跳转、用户脚本都按码索引。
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
    /// 造一条错误。`line` 是 1 基行号。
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

    /// 造一条警告。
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

    /// 是不是错误（而不是警告）。`--warn off` 用它筛掉警告。
    pub fn severity_is_error(&self) -> bool {
        matches!(self.level, Level::Error)
    }

    /// 附上“怎么办”的一句话，渲染成 `= 建议: …`。
    pub fn remedy(mut self, r: impl Into<String>) -> Diag {        self.remedy = Some(r.into());
        self
    }

    /// 追加一条附注（`= 注: …`）：给出来源、历史原因之类的补充。
    pub fn note(mut self, n: impl Into<String>) -> Diag {
        self.notes.push(n.into());
        self
    }

    /// 渲染成 CLI 看到的那一行（含建议与附注）。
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
/// 诊断集合。编译各阶段都往里 push，最后统一渲染与计数。
pub struct DiagBag {
    pub items: Vec<Diag>,
}

impl DiagBag {
    /// 空集合。
    pub fn new() -> DiagBag {
        DiagBag { items: Vec::new() }
    }

    /// 收一条诊断。
    pub fn push(&mut self, d: Diag) {
        self.items.push(d);
    }

    /// 有没有错误。决定这次编译算不算失败。
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|d| d.level == Level::Error)
    }

    /// 错误条数。
    pub fn error_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.level == Level::Error)
            .count()
    }

    /// 警告条数。
    pub fn warning_count(&self) -> usize {
        self.items
            .iter()
            .filter(|d| d.level == Level::Warning)
            .count()
    }

    /// 并入另一批诊断（阶段之间传递结果用）。
    pub fn extend(&mut self, other: DiagBag) {
        self.items.extend(other.items);
    }

    /// 全部渲染，一行一条。
    pub fn render(&self) -> String {
        self.items
            .iter()
            .map(|d| d.render())
            .collect::<Vec<_>>()
            .join("\n")
    }
}
