//! 递归下降语法分析器（.pnb）。

use crate::ast::*;
use crate::diag::Diag;
use crate::lexer::{lex, Tok, Token};
use crate::ty::{Prim, Ty};

/// 语法错误：位置 + 说明，可能带一个诊断码（`take_code` 会把它拆出来）。
pub struct PErr {
    pub line: u32,
    pub msg: String,
}

/// 是否是绝对路径（`C:\…`、`\\server\…`、`/mnt/…`）。
/// 路径别名里这一族一律拒绝：写死盘符的工程换台机器就打不开。
fn is_abs_path(p: &str) -> bool {
    let b = p.as_bytes();
    if p.starts_with('/') || p.starts_with("\\\\") {
        return true;
    }
    // 盘符形式：字母 + 冒号 + 反斜杠或斜杠
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// 诊断码不占 `PErr` 字段（二十一处构造点不值得逐个改），改用不可打印前缀携带，
/// 出口统一由 `take_code` 剥离。
const CODE_MARK: char = '\u{1}';

/// 造一条带诊断码的语法错误。
pub fn tagged_err(line: u32, code: &str, msg: String) -> PErr {
    PErr {
        line,
        msg: format!("{CODE_MARK}{code}{CODE_MARK}{msg}"),
    }
}

/// 从错误文本里拆出诊断码。文本里没有码标记时给通用码，保证上层永远拿得到码。
pub fn take_code(msg: &str) -> (&'static str, String) {
    if let Some(rest) = msg.strip_prefix(CODE_MARK) {
        if let Some(end) = rest.find(CODE_MARK) {
            let code = &rest[..end];
            let body = rest[end + 1..].to_string();
            return match code {
                "PN-T101" => ("PN-T101", body),
                "PN-H001" => ("PN-H001", body),
                "PN-S606" => ("PN-S606", body),
                "PN-S607" => ("PN-S607", body),
                "PN-R104" => ("PN-R104", body),
                "PN-R105" => ("PN-R105", body),
                _ => ("PN-S001", body),
            };
        }
    }
    ("PN-S001", msg.to_string())
}

type PResult<T> = Result<T, PErr>;

/// 解析一份源码：`namespace` → `import` → 顶层项。
///
/// 错误处理是“尽量往下走”：一条错了记录下来继续解析，最后一次性返回全部诊断，
/// 这样编辑器里能同时看到多处语法问题，而不是改一处编译一次。
pub fn parse_program(file: &str, src: &str) -> Result<Program, Vec<Diag>> {
    // Windows 编辑器常把 UTF-8 BOM 写在文件开头；它不属于语言记号。
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let toks = match lex(src) {
        Ok(t) => t,
        Err(e) => {
            return Err(vec![Diag::error(
                "PN-L001",
                file,
                e.line,
                format!("词法错误：{}", e.msg),
            )])
        }
    };
    let mut p = Parser {
        toks,
        pos: 0,
        file: file.to_string(),
        pending: Vec::new(),
        var_lines: Vec::new(),
        fn_attrs: FnAttrs::default(),
        depth: 0,
        type_depth: 0,
        pat_depth: 0,
    };
    match p.program() {
        Ok(prog) => Ok(prog),
        Err(e) => {
            let (code, msg) = take_code(&e.msg);
            Err(vec![Diag::error(code, file, e.line, msg)])
        }
    }
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
    file: String,
    pending: Vec<Item>,
    /// `var` / `auto` 推导声明的行号，供 IDE 与 `--warn-var` 报告。
    var_lines: Vec<u32>,
    /// 已解析但尚未落到声明上的函数属性（由 `fn_decl` / `fn_cs_decl` 取走）。
    fn_attrs: FnAttrs,
    /// 表达式/语句块的递归深度；防止恶意或超深源码把进程栈打爆。
    depth: usize,
    /// 泛型类型参数的递归深度（与表达式深度分开计数）。
    type_depth: usize,
    /// switch 模式里嵌套变体模式的递归深度。
    pat_depth: usize,
}

/// 源码嵌套上限。超过后给出正常诊断，而不是 Rust 栈溢出。
// 编译入口在 32 MiB 栈的线程里运行（见 main.rs）；这里仍保留上限，
// 避免恶意/生成代码把栈耗光。测试线程与 IDE 线程栈只有 2 MiB，
// 递归下降在 debug 构建下一层约 30 KB，取 32 层才能在小栈线程里安全。
const MAX_NEST: usize = 32;

impl Parser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
    }
    fn peek_at(&self, n: usize) -> &Token {
        &self.toks[(self.pos + n).min(self.toks.len() - 1)]
    }
    fn line(&self) -> u32 {
        self.peek().line
    }
    fn bump(&mut self) -> Token {
        let t = self.toks[self.pos.min(self.toks.len() - 1)].clone();
        if self.pos < self.toks.len() - 1 {
            self.pos += 1;
        }
        t
    }
    fn err<T>(&self, msg: impl Into<String>) -> PResult<T> {
        Err(PErr {
            line: self.line(),
            msg: msg.into(),
        })
    }
    fn eat_sym(&mut self, s: &str) -> bool {
        if self.peek().is_sym(s) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_sym(&mut self, s: &str) -> PResult<()> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            self.err(format!("期望 `{}`，实际是 {}", s, self.peek().describe()))
        }
    }
    fn eat_word(&mut self, w: &str) -> bool {
        if self.peek().is_ident(w) {
            self.bump();
            true
        } else {
            false
        }
    }
    fn expect_word(&mut self, w: &str) -> PResult<()> {
        if self.eat_word(w) {
            Ok(())
        } else {
            self.err(format!("期望 `{}`，实际是 {}", w, self.peek().describe()))
        }
    }
    fn ident(&mut self) -> PResult<String> {
        match &self.peek().tok {
            Tok::Ident(s) => {
                let s = s.clone();
                self.bump();
                Ok(s)
            }
            _ => self.err(format!("期望标识符，实际是 {}", self.peek().describe())),
        }
    }

    fn program(&mut self) -> PResult<Program> {
        // 文件头统一 `namespace a.b;`；`module` 已废弃。
        if self.peek().is_ident("module") {
            return Err(PErr {
                line: self.line(),
                msg: "`module` 已废弃；文件头统一写 `namespace a.b;`".into(),
            });
        }
        let module = if self.eat_word("namespace") {
            let m = self.module_path()?;
            self.expect_sym(";")?;
            m
        } else {
            return self.err("程序开头必须有 `namespace <路径>;` 声明");
        };
        let mut imports = Vec::new();
        // 导入统一 `using a.b [as x];`；`import` 已废弃。
        while self.peek().is_ident("using") || self.peek().is_ident("import") {
            if self.peek().is_ident("import") {
                return Err(PErr {
                    line: self.line(),
                    msg: "`import` 已废弃；导入统一写 `using a.b [as x];`".into(),
                });
            }
            let line = self.line();
            self.bump();
            let path = self.module_path()?;
            let alias = if self.eat_word("as") {
                self.ident()?
            } else {
                path.rsplit('.').next().unwrap_or(&path).to_string()
            };
            self.expect_sym(";")?;
            imports.push(Import { path, alias, line });
        }
        let mut items = Vec::new();
        while !matches!(self.peek().tok, Tok::Eof) || !self.pending.is_empty() {
            items.push(self.item()?);
        }
        Ok(Program {
            file: self.file.clone(),
            module,
            imports,
            items,
            var_lines: std::mem::take(&mut self.var_lines),
            from_lib_alias: None,
        })
    }

    fn module_path(&mut self) -> PResult<String> {
        let mut s = self.ident()?;
        while self.peek().is_sym(".") {
            self.bump();
            s.push('.');
            s.push_str(&self.ident()?);
        }
        Ok(s)
    }

    fn skip_modifiers(&mut self) {
        // C# 的访问/存储修饰符在这里只是装饰：本语言没有可见性语义。
        while matches!(
            &self.peek().tok,
            Tok::Ident(w) if matches!(w.as_str(), "public" | "private" | "protected" | "internal" | "static" | "readonly")
        ) {
            self.bump();
        }
    }

    fn item(&mut self) -> PResult<Item> {
        if !self.pending.is_empty() {
            return Ok(self.pending.remove(0));
        }
        self.skip_modifiers();
        if let Tok::CppBlock(src) = &self.peek().tok {
            let src = src.clone();
            let line = self.line();
            self.bump();
            let fns = crate::cpp::parse_inline_cpp(&src, line).map_err(|msg| PErr { line, msg })?;
            self.pending = fns.into_iter().map(Item::Fn).collect();
            if self.pending.is_empty() {
                return self.err("内联 C++ 块没有可编译的函数");
            }
            return Ok(self.pending.remove(0));
        }
        if self.peek().is_sym("[")
            && matches!(&self.peek_at(1).tok, Tok::Ident(w) if w.eq_ignore_ascii_case("DLL") || w.eq_ignore_ascii_case("DllImport"))
        {
            return Ok(Item::Extern(self.dll_import_decl()?));
        }
        if self.peek().is_sym("[") && self.at_fn_attr() {
            self.fn_attrs = self.parse_fn_attrs()?;
            if self.at_fn_kw() {
                return Ok(Item::Fn(self.fn_decl(None)?));
            }
            if self.looks_like_type_first_fn() {
                return Ok(Item::Fn(self.fn_cs_decl(None)?));
            }
            return self.err("函数属性之后必须紧跟函数声明");
        }
        if self.peek().is_sym("[")
            || self.peek().is_ident("struct")
            || self.peek().is_ident("class")
            || self.peek().is_ident("exclusive")
            || self.peek().is_ident("safe")
            || self.peek().is_ident("local")
            || self.peek().is_ident("cycle")
        {
            return Ok(Item::Struct(self.struct_decl()?));
        }
        if self.peek().is_ident("enum") {
            return Ok(Item::Enum(self.enum_decl()?));
        }
        if self.at_fn_kw() {
            return Ok(Item::Fn(self.fn_decl(None)?));
        }
        if self.peek().is_ident("layer") {
            return Ok(Item::Layer(self.layer_decl()?));
        }
        // `type User32 = dll "user32.dll";`：路径别名。
        if self.peek().is_ident("type") {
            return self.type_alias_decl();
        }
        // `import GetSystemMetrics from User32 (int32 index) -> int32 { index: int32; }`
        if self.peek().is_ident("import") {
            return self.import_from_decl();
        }
        if self.peek().is_ident("const") {
            return Ok(Item::Const(self.const_decl()?));
        }
        if self.peek().is_ident("impl") {
            return Ok(Item::Impl(self.impl_decl()?));
        }
        // C# 形式：返回类型写在名字前（`Result<(), WinError> Main() { … }`）。
        if self.looks_like_type_first_fn() {
            let f = self.fn_cs_decl(None)?;
            return Ok(Item::Fn(f));
        }
        self.err(format!("无法识别的项声明：{}", self.peek().describe()))
    }

    fn looks_like_type_first_fn(&mut self) -> bool {
        let save = self.pos;
        let ok = if self.type_().is_ok() {
            match &self.peek().tok {
                Tok::Ident(_) => {
                    self.bump();
                    self.peek().is_sym("(")
                }
                _ => false,
            }
        } else {
            false
        };
        self.pos = save;
        ok
    }

    fn attrs(&mut self) -> PResult<TypeAttrs> {
        let mut a = TypeAttrs::default();
        loop {
            if self.eat_sym("[") {
                // C# 属性式标注：`[exclusive]`、`[cycle(accepted, "…")]`。
                let name = self.ident()?.to_ascii_lowercase();
                match name.as_str() {
                    "exclusive" => a.exclusive = true,
                    "safe" => a.safe = true,
                    "local" => a.local = true,
                    // 暴露给外部域的类型：对称持有检查（XL-E004）的触发点。
                    // 取代旧写法 `Root::pin(x)` 的逐值令牌。
                    "exposed" => a.exposed = true,
                    "cycle" => {
                        self.expect_sym("(")?;
                        let (external, reason) = self.cycle_attr("cycle(accepted|external, reason)")?;
                        a.cycle_accepted = Some(reason);
                        a.external_cycle = external;
                    }
                    other => {
                        return self.err(format!(
                            "未知属性 `{other}`（可用 exclusive / safe / local / exposed / cycle）"
                        ))
                    }
                }
                self.expect_sym("]")?;
                continue;
            }
            if self.eat_word("exclusive") {
                a.exclusive = true;
            } else if self.eat_word("safe") {
                a.safe = true;
            } else if self.eat_word("local") {
                a.local = true;
            } else if self.peek().is_ident("cycle") {
                self.bump();
                self.expect_sym("(")?;
                let (external, reason) = self.cycle_attr("cycle(accepted|external, reason)")?;
                a.cycle_accepted = Some(reason);
                a.external_cycle = external;
            } else {
                break;
            }
        }
        Ok(a)
    }

    /// `cycle(accepted, "…")` 或 `cycle(external, "…")` 的公共部分。
    /// `external` 表示回指来自另一个域（COM 对端、登记表等），运行期把它
    /// 登记为显式外部根边，而不是继续尝试猜测跨域环是否无人持有。
    fn cycle_attr(&mut self, what: &str) -> PResult<(bool, String)> {
        let mode = self.ident()?.to_ascii_lowercase();
        let external = match mode.as_str() {
            "accepted" => false,
            "external" => true,
            _ => return self.err(format!("{what} 的第一项必须是 accepted 或 external")),
        };
        self.expect_sym(",")?;
        let reason = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err(format!("{what} 的 reason 必须是字符串")),
        };
        self.expect_sym(")")?;
        Ok((external, reason))
    }

    fn dll_import_decl(&mut self) -> PResult<DllImportDecl> {
        let line = self.line();
        self.expect_sym("[")?;
        let attr = self.ident()?;
        if attr.eq_ignore_ascii_case("DllImport") {
            return self.err(
                "`[DllImport(...)]` 已取消；DLL 导入固定写成 `[DLL=\"路径\"]签名{类型转换要求}`",
            );
        }
        if !attr.eq_ignore_ascii_case("DLL") {
            return self.err(format!("期望 `[DLL=\"…\"]`，实际属性是 `{attr}`"));
        }
        self.expect_sym("=")?;
        let dll = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("DLL 属性的值必须是字符串路径"),
        };
        self.expect_sym("]")?;
        self.skip_modifiers();
        let ret = self.type_()?;
        let name = self.ident()?;
        let mut params = Vec::new();
        self.expect_sym("(")?;
        if !self.peek().is_sym(")") {
            loop {
                let pline = self.line();
                let pty = self.type_()?;
                let pname = self.ident()?;
                params.push(Param {
                    name: pname,
                    ty: pty,
                    // DLL 参数按地址递交，不转移句柄/字符串所有权。
                    mode: PassMode::Ptr,
                    line: pline,
                });
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        // 类型转换要求块：`参数名: ABI 类型;`，可加 `return: ABI 类型;`
        // 与 `entry: "导出名";`（语言内函数名与导出名不同时用）。
        self.expect_sym("{")?;
        let mut conv = Vec::new();
        let mut ret_conv = None;
        let mut entry = None;
        while !self.peek().is_sym("}") {
            let cline = self.line();
            let key = self.ident()?;
            if key == "entry" {
                self.expect_sym(":")?;
                match self.peek().tok.clone() {
                    Tok::Str(s) => {
                        self.bump();
                        entry = Some(s);
                    }
                    _ => return self.err("entry 的值必须是字符串"),
                }
                self.expect_sym(";")?;
                continue;
            }
            self.expect_sym(":")?;
            let abi = self.ident()?.to_ascii_lowercase();
            self.expect_sym(";")?;
            if key == "return" {
                ret_conv = Some(abi);
            } else {
                conv.push((key, abi, cline));
            }
        }
        self.expect_sym("}")?;
        Ok(DllImportDecl {
            name: name.clone(),
            entry: entry.unwrap_or(name),
            dll,
            cc: "stdcall".into(),
            params,
            ret,
            conv,
            ret_conv,
            line,
        })
    }

    /// `type User32 = dll "user32.dll";` / `type M = lib "../m.pnb";`
    ///
    /// 别名只是把地址换成名字：不加载、不校验存在性。
    /// 加载点在 `import … from 别名` 与工程登记的 libs 上。
    fn type_alias_decl(&mut self) -> PResult<Item> {
        let line = self.line();
        self.bump(); // type
        let name = self.ident()?;
        self.expect_sym("=")?;
        let kind = self.ident()?.to_ascii_lowercase();
        let target = match kind.as_str() {
            "dll" => AliasTarget::Dll,
            "lib" => AliasTarget::Lib,
            _ => {
                return self.err(format!(
                    "`type` 右侧只能是 `dll \"路径\"` 或 `lib \"路径\"`，实际是 `{kind}`"
                ))
            }
        };
        let path = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("dll / lib 之后必须是字符串路径"),
        };
        // 绝对路径写死在源码里，换台机器就跑不起来；两个方向一律拒绝。
        if is_abs_path(&path) {
            let what = if target == AliasTarget::Dll { "DLL" } else { "库" };
            return Err(tagged_err(
                line,
                "PN-R104",
                format!("{what}地址不能写绝对路径 `{path}`；写模块名或相对路径"),
            ));
        }
        // 库文件只允许同级或最多一层 `..`：再深就是把整个目录树钉进工程。
        if target == AliasTarget::Lib {
            let ups = path
                .replace('\\', "/")
                .split('/')
                .filter(|s| *s == "..")
                .count();
            if ups > 1 {
                return Err(tagged_err(
                    line,
                    "PN-R105",
                    format!("库路径 `{path}` 向上跳了 {ups} 层；最多允许一层 `..`"),
                ));
            }
        }
        self.expect_sym(";")?;
        Ok(Item::TypeAlias(TypeAliasDecl {
            name,
            target,
            path,
            line,
        }))
    }

    /// `import 函数名 from 别名 (类型 名, …) -> 返回类型 { 转换要求 }`
    ///
    /// 参数与返回值写成语言类型，块里写它们各自落到哪种 ABI 类型。
    /// 这里产出的仍是 `DllImportDecl`，后面走与 `[DLL="…"]` 完全相同的检查。
    fn import_from_decl(&mut self) -> PResult<Item> {
        let line = self.line();
        self.bump(); // import
        let name = self.ident()?;
        // `import XXX`（不带 from）属于 Krait 的存量库导入，不在这里处理。
        if !self.peek().is_ident("from") {
            return self.err(
                "`import` 在这里的写法是 `import 函数名 from 别名 (类型 名) -> 返回类型 { 转换要求 }`",
            );
        }
        self.bump(); // from
        let alias = self.ident()?;
        let mut params = Vec::new();
        self.expect_sym("(")?;
        if !self.peek().is_sym(")") {
            loop {
                let pline = self.line();
                let pty = self.type_()?;
                let pname = self.ident()?;
                params.push(Param {
                    name: pname,
                    ty: pty,
                    mode: PassMode::Ptr,
                    line: pline,
                });
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        self.expect_sym("->")?;
        let ret = self.type_()?;
        self.expect_sym("{")?;
        let mut conv = Vec::new();
        let mut ret_conv = None;
        let mut entry = None;
        while !self.peek().is_sym("}") {
            let cline = self.line();
            let key = self.ident()?;
            if key == "entry" {
                self.expect_sym(":")?;
                match self.peek().tok.clone() {
                    Tok::Str(s) => {
                        self.bump();
                        entry = Some(s);
                    }
                    _ => return self.err("entry 的值必须是字符串"),
                }
                self.expect_sym(";")?;
                continue;
            }
            self.expect_sym(":")?;
            let abi = self.ident()?.to_ascii_lowercase();
            self.expect_sym(";")?;
            if key == "return" {
                ret_conv = Some(abi);
            } else {
                conv.push((key, abi, cline));
            }
        }
        self.expect_sym("}")?;
        Ok(Item::Extern(DllImportDecl {
            name: name.clone(),
            entry: entry.unwrap_or(name),
            // `dll` 字段这里先放别名，注册时再换成真实地址。
            dll: alias,
            cc: "stdcall".into(),
            params,
            ret,
            conv,
            ret_conv,
            line,
        }))
    }

    fn struct_decl(&mut self) -> PResult<StructDecl> {
        let line = self.line();
        let attrs = self.attrs()?;
        // C# 允许特性写在修饰符前，两种顺序都接受。
        self.skip_modifiers();
        // `struct` 与 `class` 的语义差异留给后续章节；当前两者都生成本语言聚合类型。
        if !self.eat_word("struct") && !self.eat_word("class") {
            return self.err("期望 `struct` 或 `class`");
        }
        let name = self.ident()?;
        let type_params = self.type_param_list()?;
        self.expect_sym("{")?;
        let mut fields = Vec::new();
        let mut deinit = None;
        loop {
            if self.eat_sym("}") {
                break;
            }
            if self.peek().is_ident("deinit") {
                self.bump();
                deinit = Some(self.block()?);
                continue;
            }
            // C# 的访问/存储修饰符只是书写标记，字段上同样接受并忽略。
            self.skip_modifiers();
            let fl = self.line();
            // 类型前置写法（`uint count;`）是 C# 顺序，17.8 起硬错：字段一律 `name: T;`。
            let save = self.pos;
            let mut typed_first = None;
            if let Ok(ty) = self.type_() {
                if let Tok::Ident(fname) = self.peek().tok.clone() {
                    if self.peek_at(1).is_sym(";") || self.peek_at(1).is_sym(",") {
                        self.bump();
                        typed_first = Some((fname, ty));
                    }
                }
            }
            if let Some((fname, ty)) = typed_first {
                return Err(tagged_err(
                    self.line(),
                    "PN-S001",
                    format!(
                        "字段声明要写 `{fname}: {ty_display}`，不写 `{ty_display} {fname};`（17.8 零兼容清单）",
                        fname = fname,
                        ty_display = crate::ty::Ty::display(&ty)
                    ),
                ));
            }
            self.pos = save;
            let fname = self.ident()?;
            self.expect_sym(":")?;
            let ty = self.type_()?;
            if self.eat_sym(":") {
                // 位域只能出现在 extern struct（规范 4.2），本语言侧拒绝。
                let _w = match self.peek().tok {
                    Tok::Int(v) => v,
                    _ => return self.err("位域宽度必须是整数字面量"),
                };
                self.bump();
                return self.err("位域不允许出现在本语言 struct 中（只能出现在 extern struct）");
            }
            self.eat_sym(",");
            self.eat_sym(";");
            fields.push(FieldDecl {
                name: fname,
                ty,
                line: fl,
            });
        }
        Ok(StructDecl {
            name,
            type_params,
            attrs,
            fields,
            deinit,
            line,
        })
    }

    fn enum_decl(&mut self) -> PResult<EnumDecl> {
        let line = self.line();
        self.expect_word("enum")?;
        let name = self.ident()?;
        self.expect_sym("{")?;
        let mut variants = Vec::new();
        while !self.eat_sym("}") {
            let vl = self.line();
            let vname = self.ident()?;
            let mut fields = Vec::new();
            if self.eat_sym("(") {
                if !self.peek().is_sym(")") {
                    loop {
                        // 类型前置 `Seh(uint code)`；旧式 `Seh(code: uint)` 也接受。
                        let save = self.pos;
                        let mut typed_first = None;
                        if let Ok(ty) = self.type_() {
                            if let Tok::Ident(fname) = self.peek().tok.clone() {
                                if self.peek_at(1).is_sym(",") || self.peek_at(1).is_sym(")") {
                                    self.bump();
                                    typed_first = Some((fname, ty));
                                }
                            }
                        }
                        if let Some(pair) = typed_first {
                            fields.push(pair);
                        } else {
                            self.pos = save;
                            let fname = self.ident()?;
                            self.expect_sym(":")?;
                            let ty = self.type_()?;
                            fields.push((fname, ty));
                        }
                        if !self.more_items(")") {
                            break;
                        }
                    }
                }
                self.expect_sym(")")?;
            }
            self.eat_sym(";");
            self.eat_sym(",");
            variants.push(VariantDecl {
                name: vname,
                fields,
                line: vl,
            });
        }
        Ok(EnumDecl {
            name,
            variants,
            line,
        })
    }

    /// 当前 `[` 是否是函数级属性（而非 `[DLL=…]` / 类型属性）。
    fn at_fn_attr(&self) -> bool {
        if !self.peek().is_sym("[") {
            return false;
        }
        match &self.peek_at(1).tok {
            Tok::Ident(w) => matches!(
                w.to_ascii_lowercase().as_str(),
                "obsolete" | "deprecated" | "pure" | "notnull"
            ),
            _ => false,
        }
    }

    /// 解析一个或多个函数属性，返回合并后的属性集合。
    fn parse_fn_attrs(&mut self) -> PResult<FnAttrs> {
        let mut attrs = FnAttrs::default();
        while self.at_fn_attr() {
            let line = self.line();
            self.bump(); // `[`
            let name = self.ident()?.to_ascii_lowercase();
            let mut message = String::new();
            if self.eat_sym("(") {
                if let Tok::Str(s) = &self.peek().tok {
                    message = s.clone();
                    self.bump();
                }
                self.expect_sym(")")?;
            }
            self.expect_sym("]")?;
            if message.is_empty() {
                message = "未提供迁移说明".to_string();
            }
            match name.as_str() {
                "obsolete" => attrs.obsolete = Some(message),
                "deprecated" => attrs.deprecated = Some(message),
                "pure" => attrs.pure = true,
                "notnull" => attrs.not_null = true,
                _ => return Err(PErr { line, msg: format!("未知的函数属性 `{name}`") }),
            }
        }
        Ok(attrs)
    }

    /// 当前位置是否是一个函数声明的开头（`fn` 或 `async fn`）。
    fn at_fn_kw(&self) -> bool {
        self.peek().is_ident("fn")
            || (self.peek().is_ident("async") && self.peek_at(1).is_ident("fn"))
    }

    fn fn_decl(&mut self, owner: Option<String>) -> PResult<FnDecl> {        let line = self.line();
        let is_async = self.eat_word("async");
        self.expect_word("fn")?;
        let name = self.ident()?;
        let type_params = self.type_param_list()?;
        let params = self.params()?;
        let ret = if self.eat_sym("->") {
            self.type_()?
        } else {
            Ty::Unit
        };
        let body = self.block()?;
        Ok(FnDecl {
            name,
            type_params,
            is_async,
            params,
            ret,
            body,
            line,
            owner,
            unsafe_cpp: false,
            attrs: std::mem::take(&mut self.fn_attrs),
        })
    }

    /// C# 形式：`Result<(), WinError> Main(...) { … }`。
    fn fn_cs_decl(&mut self, owner: Option<String>) -> PResult<FnDecl> {
        let line = self.line();
        let ret = self.type_()?;
        let name = self.ident()?;
        let type_params = self.type_param_list()?;
        let params = self.params()?;
        let body = self.block()?;
        Ok(FnDecl {
            is_async: false,
            name,
            type_params,
            params,
            ret,
            body,
            line,
            owner,
            unsafe_cpp: false,
            attrs: std::mem::take(&mut self.fn_attrs),
        })
    }

    /// `<T, U>` 形式类型形参表；没有则返回空表（普通声明）。
    fn type_param_list(&mut self) -> PResult<Vec<String>> {
        let mut ps = Vec::new();
        if !self.eat_sym("<") {
            return Ok(ps);
        }
        loop {
            ps.push(self.ident()?);
            if self.eat_sym(",") {
                continue;
            }
            break;
        }
        self.expect_sym(">")?;
        Ok(ps)
    }

    fn params(&mut self) -> PResult<Vec<Param>> {
        self.expect_sym("(")?;
        let mut params = Vec::new();
        if !self.peek().is_sym(")") {
            loop {
                params.push(self.param()?);
                if !self.more_items(")") {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        Ok(params)
    }

    fn param(&mut self) -> PResult<Param> {
        let pl = self.line();
        if self.peek().is_sym("&") {
            return Err(PErr {
                line: pl,
                msg: "借用参数 `&` / `&mut` 不存在；按地址传参交给 .pnbi 投影签名".into(),
            });
        }
        let mode = if self.eat_word("move") {
            PassMode::Move
        } else {
            PassMode::Value
        };
        // 类型前置：`handle<Window> h`；旧式 `h: handle<Window>` 也接受。
        let save = self.pos;
        if let Ok(ty) = self.type_() {
            if let Tok::Ident(pname) = self.peek().tok.clone() {
                if self.peek_at(1).is_sym(",") || self.peek_at(1).is_sym(")") {
                    self.bump();
                    return Ok(Param {
                        name: pname,
                        ty,
                        mode,
                        line: pl,
                    });
                }
            }
        }
        self.pos = save;
        let pname = self.ident()?;
        self.expect_sym(":")?;
        let ty = self.type_()?;
        Ok(Param {
            name: pname,
            ty,
            mode,
            line: pl,
        })
    }

    fn impl_decl(&mut self) -> PResult<ImplDecl> {
        let line = self.line();
        self.expect_word("impl")?;
        let ty_name = self.ident()?;
        self.expect_sym("{")?;
        let mut fns = Vec::new();
        while !self.eat_sym("}") {
            self.skip_modifiers();
            if self.at_fn_kw() {
                fns.push(self.fn_decl(Some(ty_name.clone()))?);
            } else {
                fns.push(self.fn_cs_decl(Some(ty_name.clone()))?);
            }
        }
        Ok(ImplDecl { ty_name, fns, line })
    }

    fn layer_decl(&mut self) -> PResult<LayerDecl> {
        let line = self.line();
        self.expect_word("layer")?;
        let name = self.ident()?;
        self.expect_sym("{")?;
        let mut items = Vec::new();
        while !self.eat_sym("}") {
            items.push(self.item()?);
        }
        Ok(LayerDecl { name, items, line })
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        let line = self.line();
        self.expect_word("const")?;
        // 类型前置：`const u32 Mask = 0x…;`；旧式 `const Mask: u32 = …;` 也接受。
        let save = self.pos;
        if let Ok(ty) = self.type_() {
            if let Tok::Ident(name) = self.peek().tok.clone() {
                if self.peek_at(1).is_sym("=") {
                    self.bump();
                    self.expect_sym("=")?;
                    let value = self.expr()?;
                    self.expect_sym(";")?;
                    return Ok(ConstDecl {
                        name,
                        ty,
                        value,
                        line,
                    });
                }
            }
        }
        self.pos = save;
        let name = self.ident()?;
        self.expect_sym(":")?;
        let ty = self.type_()?;
        self.expect_sym("=")?;
        let value = self.expr()?;
        self.expect_sym(";")?;
        Ok(ConstDecl {
            name,
            ty,
            value,
            line,
        })
    }

    /// 解析一个类型引用（`int32`、`List<T>`、`ptr mut<T>`……）。
    ///
    /// 嵌套深度超过 `MAX_NEST` 就报错：类型表达式同样是用户输入，不能让它把栈打穿。
    pub fn type_(&mut self) -> PResult<Ty> {
        self.type_depth += 1;
        if self.type_depth > MAX_NEST {
            self.type_depth -= 1;
            return self.err(format!("类型嵌套超过 {MAX_NEST} 层，拒绝继续解析"));
        }
        let result = self.type_inner();
        self.type_depth -= 1;
        result
    }

    fn type_inner(&mut self) -> PResult<Ty> {
        if self.peek().is_sym("&") {
            return Err(PErr {
                line: self.line(),
                msg: "借用类型 `&` / `&mut` / `&weak` 不存在；语言没有借用机制，也没有指针类型".into(),
            });
        }
        if self.peek().is_sym("(") {
            self.bump();
            self.expect_sym(")")?;
            return Ok(Ty::Unit);
        }
        // C# 的 `void` 就是本语言的 unit。
        if self.peek().is_ident("void") {
            self.bump();
            return Ok(Ty::Unit);
        }
        let mut name = self.ident()?;
        // `weak<T>`：弱引用。语义在 `sema`/`link` 里早就有了（`Ty::Weak`、不产生强边、
        // 用前必须 `upgrade()`），但类型名字面量一直没在这里映射过去——于是写成
        // `weak<Node>` 会掉进普通泛型分支，最后报“无法解析类型 weak”。这里补上：
        // 唯一拼写是 `weak<T>`；旧的大写 `Weak<T>` 给一句定向提示，而不是让它
        // 悄悄解析成一个不存在的类型名。
        if name == "weak" {
            if !self.eat_sym("<") {
                return Err(tagged_err(
                    self.line(),
                    "PN-T101".into(),
                    "`weak` 必须写出目标类型：`weak<T>`（弱引用不计数，用前 `upgrade()`）".into(),
                ));
            }
            let inner = self.type_()?;
            self.expect_sym(">")?;
            return Ok(Ty::Weak(Box::new(inner)));
        }
        if name == "Weak" || name == "Cycle" || name == "Safe" {
            return Err(tagged_err(
                self.line(),
                "PN-T101".into(),
                format!(
                    "`{name}<T>` 已退出语法；弱引用写 `weak<T>`，环用 `[cycle(accepted, \"理由\")]` 标注，\
                     独占归属写 `[exclusive]`"
                ),
            ));
        }
        // `Ptr<T>` / `Ptr<T, mut>`（旧写法 `ptr<T>` 等价）。这是唯一的不安全指针类型：
        // 只在 `Unsafe { … }` 里能读写，出了这块报 PN-P401。
        if name == "ptr" || name == "Ptr" {
            if !self.eat_sym("<") {
                return Err(tagged_err(
                    self.line(),
                    "PN-P401".into(),
                    "`Ptr` 必须带元素类型：写 `Ptr<T>`（可变写 `Ptr<T, mut>`）".into(),
                ));
            }
            let inner = self.type_()?;
            let mut mutable = false;
            if self.eat_sym(",") {
                let opt = self.ident()?;
                match opt.as_str() {
                    "mut" => mutable = true,
                    other => {
                        return Err(tagged_err(
                            self.line(),
                            "PN-P401".into(),
                            format!("`Ptr` 的第二个参数只有 `mut`，不认识 `{other}`"),
                        ))
                    }
                }
            }
            self.expect_sym(">")?;
            return Ok(Ty::Ptr(Box::new(inner), mutable));
        }
        // C# 命名空间限定类型：`math.Point`；C++ 风格 `math::Point` 也接受。
        while self.peek().is_sym(".") || self.peek().is_sym("::") {
            if !matches!(&self.peek_at(1).tok, Tok::Ident(_)) {
                break;
            }
            let sep = if self.peek().is_sym("::") { "::" } else { "." };
            self.bump();
            name = format!("{}{}{}", name, sep, self.ident()?);
        }
        if name == "string" {
            return Ok(Ty::named("String"));
        }
        if let Some(p) = Prim::parse(&name) {
            return Ok(Ty::Prim(p));
        }
        if let Some(new_name) = Prim::suggestion(&name) {
            return Err(tagged_err(
                self.line(),
                "PN-T101",
                format!("未知类型 `{name}`；你是不是想写 {new_name}？"),
            ));
        }
        let mut args = Vec::new();
        if self.eat_sym("<") {
            if !self.peek().is_sym(">") {
                loop {
                    args.push(self.type_()?);
                    if !self.more_items(">") {
                        break;
                    }
                }
            }
            self.expect_sym(">")?;
        }
        // 生命周期角色不再由程序员手写（规范 5.2）：来源与去向决定角色，编译器推断。
        if matches!(name.as_str(), "Retained" | "Pinned" | "Root") {
            return Err(tagged_err(
                self.line(),
                "PN-H001",
                format!(
                    "`{name}` 不再写进源码：生命周期角色由编译器按值的来源与去向推断，统一写 handle<T>"
                ),
            ));
        }
        Ok(Ty::Named(name, args))
    }

    fn block(&mut self) -> PResult<Block> {
        self.depth += 1;
        if self.depth > MAX_NEST {
            self.depth -= 1;
            return self.err(format!("语句嵌套超过 {MAX_NEST} 层，拒绝继续解析"));
        }
        let r = self.block_inner();
        self.depth -= 1;
        r
    }

    fn block_inner(&mut self) -> PResult<Block> {
        let line = self.line();
        self.expect_sym("{")?;
        let mut stmts = Vec::new();
        let mut tail = None;
        loop {
            if self.eat_sym("}") {
                break;
            }
            if matches!(self.peek().tok, Tok::Eof) {
                return self.err("块未闭合");
            }
            if self.peek().is_ident("let") {
                stmts.push(self.let_stmt()?);
                continue;
            }
            if self.peek().is_ident("var") || self.peek().is_ident("auto") {
                stmts.push(self.var_stmt()?);
                continue;
            }
            // 裸写 `mut x = 1;`：`mut` 已被取消，不能当类型名溜进 typed_let_stmt。
            if self.peek().is_ident("mut") {
                return self.err(
                    "`mut` 已取消：绑定默认就能重新赋值（17.2），写 `let x: 类型 = …;` 或省略类型的 `var x = …;`",
                );
            }
            if self.peek().is_ident("return") {                let l = self.line();
                self.bump();
                let v = if self.peek().is_sym(";") || self.peek().is_sym("}") {
                    None
                } else {
                    Some(self.expr()?)
                };
                self.expect_sym(";")?;
                stmts.push(Stmt::Return(v, l));
                continue;
            }
            // `cancel 任务;`：取消请求。必须在 typed_let_stmt 之前认，否则会被
            // 当成"类型名 cancel + 变量名"的声明（`cancel t;` 恰好是那个形状）。
            if self.peek().is_ident("cancel") && !self.peek_at(1).is_sym("(") {
                let l = self.line();
                self.bump();
                let e = self.expr()?;
                self.expect_sym(";")?;
                stmts.push(Stmt::Expr(Expr::new(ExprKind::Cancel(Box::new(e)), l)));
                continue;
            }
            if self.looks_like_typed_local() {
                stmts.push(self.typed_let_stmt()?);
                continue;
            }
            if self.peek().is_ident("using") {
                stmts.push(self.using_stmt()?);
                continue;
            }
            if self.peek().is_ident("for") {
                stmts.push(self.for_stmt()?);
                continue;
            }
            if self.peek().is_ident("unless") {
                stmts.push(self.unless_stmt()?);
                continue;
            }
            if self.peek().is_ident("until") {
                stmts.push(self.until_stmt()?);
                continue;
            }
            if self.peek().is_ident("do") {
                stmts.push(self.do_while_stmt()?);
                continue;
            }
            if self.peek().is_ident("while") {
                stmts.push(self.while_stmt()?);
                continue;
            }
            if self.peek().is_ident("try") {
                stmts.push(self.try_stmt()?);
                continue;
            }
            if self.peek().is_ident("loop") {
                let l = self.line();
                self.bump();
                let body = self.block()?;
                stmts.push(Stmt::Loop { body, line: l });
                continue;
            }
            // `Unsafe { … }`：允许 `Ptr<T>` 解引用与算术的区段。
            // 后面的 `{` 是必须的，`Unsafe` 也可能是别的名字（`Unsafe.Foo`），所以要看下一个 token。
            if self.peek().is_ident("Unsafe") && self.peek_at(1).is_sym("{") {
                let l = self.line();
                self.bump();
                let body = self.block()?;
                stmts.push(Stmt::Unsafe { body, line: l });
                continue;
            }
            if self.peek().is_ident("break") {
                let l = self.line();
                self.bump();
                self.expect_sym(";")?;
                stmts.push(Stmt::Break(l));
                continue;
            }
            if self.peek().is_ident("continue") {
                let l = self.line();
                self.bump();
                self.expect_sym(";")?;
                stmts.push(Stmt::Continue(l));
                continue;
            }
            // 表达式或赋值
            let e = self.expr()?;
            if self.peek().is_sym("=") {
                let l = self.line();
                self.bump();
                let v = self.expr()?;
                self.expect_sym(";")?;
                stmts.push(Stmt::Assign {
                    target: e,
                    value: v,
                    line: l,
                });
                continue;
            }
            if let Some(op) = Self::compound_op(self.peek()) {
                let l = self.line();
                self.bump();
                let v = self.expr()?;
                self.expect_sym(";")?;
                stmts.push(Stmt::AssignOp {
                    target: e,
                    op,
                    value: v,
                    line: l,
                });
                continue;
            }
            if self.peek().is_sym("++") || self.peek().is_sym("--") {
                let l = self.line();
                let inc = self.peek().is_sym("++");
                self.bump();
                self.expect_sym(";")?;
                let one = Expr::new(ExprKind::Int(1), l);
                stmts.push(Stmt::AssignOp {
                    target: e,
                    op: if inc { "+" } else { "-" },
                    value: one,
                    line: l,
                });
                continue;
            }
            if self.peek().is_sym(";") {
                self.bump();
                stmts.push(Stmt::Expr(e));
                continue;
            }
            if self.peek().is_sym("}") {
                tail = Some(Box::new(e));
                self.bump();
                break;
            }
            // if/match/block/guard/while 自带块尾，分号可省略。
            if matches!(
                e.kind,
                ExprKind::If { .. }
                    | ExprKind::Match { .. }
                    | ExprKind::Block(_)
                    | ExprKind::Guard(_)
            ) {
                stmts.push(Stmt::Expr(e));
                continue;
            }
            return self.err(format!(
                "语句后期望 `;` 或 `}}`，实际是 {}",
                self.peek().describe()
            ));
        }
        Ok(Block { stmts, tail, line })
    }

    fn let_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("let")?;
        if self.peek().is_ident("mut") {
            return Err(PErr {
                line,
                msg: "`mut` 已取消：局部绑定默认就能重新赋值（17.2），写 `let x: 类型 = …;` 或省略类型的 `var x = …;`"
                    .into(),
            });
        }
        // 取消 `mut`：局部绑定与 C# 的 `var` 一样默认可重新赋值。
        let mutable = true;
        let name = self.ident()?;
        let ty = if self.eat_sym(":") {
            Some(self.type_()?)
        } else {
            // 规范 17.2：let 必须带类型；错误信息固定给两条出路。
            return Err(PErr {
                line,
                msg: format!(
                    "`let` 必须写出类型：`let {name}: int32 = 1;`。两条出路——补上类型，或改用 `var {name} = 1;`（var 由右值推导，会给 ST-W010 提示）"
                ),
            });
        };
        let value = if self.eat_sym("=") {
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_sym(";")?;
        Ok(Stmt::Let {
            name,
            mutable,
            ty,
            value,
            line,
            slot: 0,
        })
    }

    /// `var x = …;`：允许的 C# 风格推导局部声明；使用位置由 IDE/`--warn-var` 提示。
    /// `auto` 仍是旧拼写，直接报错。
    fn var_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        let word = self.peek().ident().unwrap_or("var").to_string();
        if word != "var" {
            return Err(PErr {
                line,
                msg: "`auto` 已取消；推导局部写 `var name = …`，要写类型就写 `let name: 类型 = …`"
                    .into(),
            });
        }
        self.bump();
        let name = self.ident()?;
        if self.eat_sym(":") {
            return Err(PErr {
                line,
                msg: format!(
                    "`var` 不接受类型标注：推导写法只写 `var {name} = …;`；要写类型就改用 `let {name}: 类型 = …;`"
                ),
            });
        }
        let value = if self.eat_sym("=") {
            Some(self.expr()?)
        } else {
            return Err(PErr {
                line,
                msg: "`var` 声明需要初始化表达式，例如 `var x = 1;`".into(),
            });
        };
        self.expect_sym(";")?;
        self.var_lines.push(line);
        Ok(Stmt::Let {
            name,
            mutable: true,
            ty: None,
            value,
            line,
            slot: 0,
        })
    }

    /// `Type name = …;`，C# 的显式局部声明。
    fn typed_let_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        let ty = self.type_()?;
        let name = self.ident()?;
        let value = if self.eat_sym("=") {
            Some(self.expr()?)
        } else {
            None
        };
        self.expect_sym(";")?;
        Ok(Stmt::Let {
            name,
            mutable: true,
            ty: Some(ty),
            value,
            line,
            slot: 0,
        })
    }

    fn looks_like_typed_local(&mut self) -> bool {
        let save = self.pos;
        let ok = if self.type_().is_ok() {
            match &self.peek().tok {
                Tok::Ident(_) => self.peek_at(1).is_sym("=") || self.peek_at(1).is_sym(";"),
                _ => false,
            }
        } else {
            false
        };
        self.pos = save;
        ok
    }

    /// `try { … } catch (e) { … } finally { … }`；catch 与 finally 至少有一个。
    fn try_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("try")?;
        let body = self.block()?;
        let mut catch_name = None;
        let mut catch_block = None;
        let mut finally = None;
        if self.eat_word("catch") {
            if self.eat_sym("(") {
                catch_name = Some(self.ident()?);
                self.expect_sym(")")?;
            } else if let Tok::Ident(_) = &self.peek().tok {
                catch_name = Some(self.ident()?);
            }
            catch_block = Some(self.block()?);
        }
        if self.eat_word("finally") {
            finally = Some(self.block()?);
        }
        if catch_block.is_none() && finally.is_none() {
            return self.err("try 之后需要 catch 或 finally");
        }
        Ok(Stmt::Try {
            body,
            catch_name,
            catch_block,
            finally,
            line,
            catch_slot: 0,
        })
    }

    /// `unless (cond) { … } else { … }`：条件不成立时执行，等价于 `if (!cond)`。
    ///
    /// C#/JS/Python 都没有这个关键字，它是 Penumbra 自己的否定分支写法；
    /// 解析阶段直接降级成 `If`，所以类型检查与代码生成完全复用既有路径。
    fn unless_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("unless")?;
        let raw = if self.eat_sym("(") {
            let e = self.expr()?;
            self.expect_sym(")")?;
            e
        } else {
            self.expr()?
        };
        let cond = Expr::new(
            ExprKind::Unary {
                op: "!",
                expr: Box::new(raw),
            },
            line,
        );
        let then_blk = self.block()?;
        let else_blk = if self.eat_word("else") {
            match self.peek().tok.clone() {
                Tok::Ident(w) if w == "if" => Some(Box::new(self.primary()?)),
                _ => {
                    let b = self.block()?;
                    Some(Box::new(Expr::new(ExprKind::Block(b), line)))
                }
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

    /// `until (cond) { … }`：条件成立前一直重复，等价于 `while (!cond)`。
    fn until_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("until")?;
        let raw = if self.eat_sym("(") {
            let e = self.expr()?;
            self.expect_sym(")")?;
            e
        } else {
            self.expr()?
        };
        let cond = Expr::new(
            ExprKind::Unary {
                op: "!",
                expr: Box::new(raw),
            },
            line,
        );
        let body = self.block()?;
        Ok(Stmt::While { cond, body, line })
    }

    fn while_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("while")?;
        // C# 写法带括号；旧写法不带也接受。
        let cond = if self.eat_sym("(") {
            let e = self.expr()?;
            self.expect_sym(")")?;
            e
        } else {
            self.expr()?
        };
        let body = self.block()?;
        Ok(Stmt::While { cond, body, line })
    }

    /// `for (init; cond; step) { … }`；三个子句都可为空。
    /// 也接受语言自己的区间形式 `for i in a..b [step k] { … }`（见 `for_in_stmt`）。
    fn for_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("for")?;
        if matches!(&self.peek().tok, Tok::Ident(_)) && self.peek_at(1).is_ident("in") {
            return self.for_in_stmt(line);
        }
        self.expect_sym("(")?;
        let init = if self.eat_sym(";") {
            None
        } else {
            let s = self.inline_decl_or_assign()?;
            self.expect_sym(";")?;
            Some(Box::new(s))
        };
        let cond = if self.eat_sym(";") {
            None
        } else {
            let e = self.expr()?;
            self.expect_sym(";")?;
            Some(e)
        };
        let step = if self.peek().is_sym(")") {
            None
        } else {
            let s = self.inline_decl_or_assign()?;
            Some(Box::new(s))
        };
        self.expect_sym(")")?;
        let body = self.block()?;
        Ok(Stmt::For {
            init,
            cond,
            step,
            body,
            line,
        })
    }

    /// `for i in a..b { … }` / `for i in a..=b step 2 { … }`
    ///
    /// 这是 Penumbra 自己的区间循环：Python 的 `for … in` 只有一个序列，
    /// C#/JS 的 `for` 只有三段式，三家都没有 `..` 半开区间与 `step` 步进关键字。
    /// 解析阶段直接降级成三段式 `For`，语义检查与代码生成看到的仍是老结构。
    fn for_in_stmt(&mut self, line: u32) -> PResult<Stmt> {
        let name = self.ident()?;
        self.expect_word("in")?;
        let start = self.expr()?;
        let inclusive = if self.eat_sym("..=") {
            true
        } else if self.eat_sym("..") {
            false
        } else {
            return self.err("区间循环缺少 `..` 或 `..=`");
        };
        let end = self.expr()?;
        let step = if self.eat_word("step") {
            Some(self.expr()?)
        } else {
            None
        };
        let body = self.block()?;
        let ident = |l: u32| Expr::new(ExprKind::Path(vec![name.clone()]), l);
        // 步进为负字面量（`step -1`）时区间倒着走，条件与步进方向一起翻。
        // `step 0` 是死循环，字面 0 直接拒绝；变量为 0 时由程序员负责。
        if let Some(Expr {
            kind: ExprKind::Int(0),
            ..
        }) = &step
        {
            return Err(PErr {
                line,
                msg: "`step 0` 会让区间循环永不推进；请写非零步长".into(),
            });
        }
        let (step_op, descending, step_value) = match step {
            Some(Expr {
                kind: ExprKind::Unary { op: "-", expr },
                ..
            }) => match expr.kind {
                ExprKind::Int(v) => ("-", true, Expr::new(ExprKind::Int(v), line)),
                _ => ("-", true, *expr),
            },
            Some(e) => ("+", false, e),
            None => ("+", false, Expr::new(ExprKind::Int(1), line)),
        };
        let cond_op = match (descending, inclusive) {
            (false, false) => "<",
            (false, true) => "<=",
            (true, false) => ">",
            (true, true) => ">=",
        };
        let cond = Expr::new(
            ExprKind::Binary {
                op: cond_op,
                lhs: Box::new(ident(line)),
                rhs: Box::new(end),
            },
            line,
        );
        let init = Stmt::For {
            init: Some(Box::new(Stmt::Let {
                name: name.clone(),
                mutable: true,
                ty: None,
                value: Some(start),
                line,
                slot: 0,
            })),
            cond: Some(cond),
            step: Some(Box::new(Stmt::AssignOp {
                target: ident(line),
                op: step_op,
                value: step_value,
                line,
            })),
            body,
            line,
        };
        Ok(init)
    }


    fn inline_decl_or_assign(&mut self) -> PResult<Stmt> {
        let line = self.line();
        if self.peek().is_ident("let") {
            self.bump();
            let name = self.ident()?;
            let ty = if self.eat_sym(":") {
                Some(self.type_()?)
            } else {
                None
            };
            self.expect_sym("=")?;
            let value = Some(self.expr()?);
            return Ok(Stmt::Let {
                name,
                mutable: true,
                ty,
                value,
                line,
                slot: 0,
            });
        }
        if self.peek().is_ident("var") || self.peek().is_ident("auto") {
            self.var_lines.push(line);
            self.bump();
            let name = self.ident()?;
            let ty = if self.eat_sym(":") {
                Some(self.type_()?)
            } else {
                None
            };
            self.expect_sym("=")?;
            let value = Some(self.expr()?);
            return Ok(Stmt::Let {
                name,
                mutable: true,
                ty,
                value,
                line,
                slot: 0,
            });
        }
        if self.looks_like_typed_local_for_clause() {
            let ty = self.type_()?;
            let name = self.ident()?;
            let value = if self.eat_sym("=") {
                Some(self.expr()?)
            } else {
                None
            };
            return Ok(Stmt::Let {
                name,
                mutable: true,
                ty: Some(ty),
                value,
                line,
                slot: 0,
            });
        }
        let e = self.expr()?;
        if self.eat_sym("=") {
            let v = self.expr()?;
            Ok(Stmt::Assign {
                target: e,
                value: v,
                line,
            })
        } else if let Some(op) = Self::compound_op(self.peek()) {
            self.bump();
            let v = self.expr()?;
            Ok(Stmt::AssignOp {
                target: e,
                op,
                value: v,
                line,
            })
        } else if self.peek().is_sym("++") || self.peek().is_sym("--") {
            let inc = self.peek().is_sym("++");
            self.bump();
            let one = Expr::new(ExprKind::Int(1), line);
            Ok(Stmt::AssignOp {
                target: e,
                op: if inc { "+" } else { "-" },
                value: one,
                line,
            })
        } else {
            Ok(Stmt::Expr(e))
        }
    }

    /// 与 `looks_like_typed_local` 类似，但子句以 `;` 或 `)` 结束。
    fn looks_like_typed_local_for_clause(&mut self) -> bool {
        let save = self.pos;
        let ok = if self.type_().is_ok() {
            match &self.peek().tok {
                Tok::Ident(_) => {
                    self.peek_at(1).is_sym("=")
                        || self.peek_at(1).is_sym(";")
                        || self.peek_at(1).is_sym(")")
                }
                _ => false,
            }
        } else {
            false
        };
        self.pos = save;
        ok
    }

    /// `do { … } while (cond);`
    fn do_while_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("do")?;
        let body = self.block()?;
        self.expect_word("while")?;
        let cond = if self.eat_sym("(") {
            let e = self.expr()?;
            self.expect_sym(")")?;
            e
        } else {
            self.expr()?
        };
        self.expect_sym(";")?;
        Ok(Stmt::DoWhile { body, cond, line })
    }

    /// `using var h = …;` 与 `using (var h = …) { … }`。
    /// 资源在作用域出口关闭，和 C# using 一致，也正好复用线性句柄的关闭点插桩。
    fn using_stmt(&mut self) -> PResult<Stmt> {
        let line = self.line();
        self.expect_word("using")?;
        if self.eat_sym("(") {
            let decl = self.inline_decl_or_assign()?;
            self.expect_sym(")")?;
            let mut body = self.block()?;
            body.stmts.insert(0, decl);
            let e = Expr::new(ExprKind::Block(body), line);
            return Ok(Stmt::Expr(e));
        }
        let decl = self.inline_decl_or_assign()?;
        if !matches!(decl, Stmt::Let { .. }) {
            return self.err("using 之后需要变量声明");
        }
        self.expect_sym(";")?;
        Ok(decl)
    }

    fn expr(&mut self) -> PResult<Expr> {
        self.depth += 1;
        if self.depth > MAX_NEST {
            self.depth -= 1;
            return self.err(format!("表达式嵌套超过 {MAX_NEST} 层，拒绝继续解析"));
        }
        let r = self.expr_inner();
        self.depth -= 1;
        r
    }

    fn expr_inner(&mut self) -> PResult<Expr> {
        let cond = self.binary(0)?;
        // C# 三元运算符 `cond ? a : b`，复用 If 表达式；`expr?` 仍是错误传播。
        if self.peek().is_sym("?") && self.looks_like_ternary() {
            let line = self.line();
            self.bump();
            let then_e = self.expr()?;
            self.expect_sym(":")?;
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

    /// 判断当前位置的 `?` 是三元运算符而不是 `expr?`：向后找同层的 `:`。
    fn looks_like_ternary(&self) -> bool {
        let mut depth: i32 = 0;
        let mut i = self.pos + 1;
        while i < self.toks.len() {
            let t = &self.toks[i];
            match &t.tok {
                Tok::Sym(s) => match *s {
                    "(" | "[" | "{" => depth += 1,
                    ")" | "]" | "}" => {
                        if depth == 0 {
                            return false;
                        }
                        depth -= 1;
                    }
                    ":" if depth == 0 => return true,
                    ";" | "," if depth == 0 => return false,
                    _ => {}
                },
                Tok::Eof => return false,
                Tok::Ident(w) if depth == 0 && (w == "case" || w == "default") => {
                    // switch 分支体末尾的 `?` 后面会紧跟下一个 `case`，
                    // 不能把它误判成三元运算符的 `?`。
                    return false;
                }
                _ => {}
            }
            i += 1;
        }
        false
    }

    fn compound_op(tok: &Token) -> Option<&'static str> {
        let s = match &tok.tok {
            Tok::Sym(s) => *s,
            _ => return None,
        };
        Some(match s {
            "+=" => "+",
            "-=" => "-",
            "*=" => "*",
            "/=" => "/",
            "%=" => "%",
            _ => return None,
        })
    }

    fn bin_op(tok: &Token) -> Option<(&'static str, u8)> {
        let s = match &tok.tok {
            Tok::Sym(s) => *s,
            _ => return None,
        };
        let (op, prec) = match s {
            "||" => ("||", 1),
            "&&" => ("&&", 2),
            "==" => ("==", 3),
            "!=" => ("!=", 3),
            "<" => ("<", 4),
            "<=" => ("<=", 4),
            ">" => (">", 4),
            ">=" => (">=", 4),
            "+" => ("+", 5),
            "-" => ("-", 5),
            "*" => ("*", 6),
            "/" => ("/", 6),
            "%" => ("%", 6),
            _ => return None,
        };
        Some((op, prec))
    }

    fn binary(&mut self, min_prec: u8) -> PResult<Expr> {
        let mut lhs = self.unary()?;
        let mut ops = 0usize;
        while let Some((op, prec)) = Self::bin_op(self.peek()) {
            if prec < min_prec {
                break;
            }
            ops += 1;
            if ops > 2048 {
                return self.err("单个表达式中的二元运算符超过 2048 个，拒绝继续解析".to_string());
            }
            let line = self.line();
            self.bump();
            let rhs = self.binary(prec + 1)?;
            lhs = Expr::new(
                ExprKind::Binary {
                    op,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                },
                line,
            );
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> PResult<Expr> {
        if self.peek().is_sym("*") {
            return Err(tagged_err(
                self.line(),
                "PN-S606",
                "`*` 解引用不存在。取元素写 `h[i]`，取视图写 `h.as_slice()`；\
                裸指针只在 `unsafe` 块里用 `Ptr<T>` 的 `.read()` / `.write()`，出了 `unsafe` 就报 P-401。"
                    .into(),
            ));
        }
        if self.peek().is_sym("-") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: "-",
                    expr: Box::new(e),
                },
                line,
            ));
        }
        if self.peek().is_sym("!") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr::new(
                ExprKind::Unary {
                    op: "!",
                    expr: Box::new(e),
                },
                line,
            ));
        }
        if self.peek().is_sym("&") {
            return Err(tagged_err(
                self.line(),
                "PN-S607",
                "取地址 `&` / `&mut` 不存在。要地址写 `Ptr.of(x)`（只在 `unsafe` 块里合法）；\
                投影签名里的 `ptr<T>` 是 C ABI 的形参位置，不是语言运算符。"
                    .into(),
            ));
        }
        if self.peek().is_ident("await") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            // `await t within 100`：超时等待。`within` 不是关键字，按词形认。
            if self.peek().is_ident("within") {
                self.bump();
                let ms = self.unary()?;
                return Ok(Expr::new(
                    ExprKind::AwaitWithin {
                        task: Box::new(e),
                        ms: Box::new(ms),
                    },
                    line,
                ));
            }
            return Ok(Expr::new(ExprKind::Await(Box::new(e)), line));
        }
        // `cancel t`：语句位置的取消请求（表达式位置也能写，类型 Unit）。
        if self.peek().is_ident("cancel") && !self.peek_at(1).is_sym("(") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr::new(ExprKind::Cancel(Box::new(e)), line));
        }
        if self.peek().is_ident("move") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr::new(ExprKind::Move(Box::new(e)), line));
        }
        // `Clone x` / `Clone(x)`：引用类型复制一份。值类型写这个会报 PN-C801。
        if self.peek().is_ident("Clone") {
            let line = self.line();
            self.bump();
            let e = self.unary()?;
            return Ok(Expr::new(ExprKind::Clone(Box::new(e)), line));
        }
        self.postfix()
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let mut e = self.primary()?;
        loop {
            if self.eat_sym(".") {
                let line = self.line();
                let name = self.ident()?;
                let field = Expr::new(ExprKind::Field(Box::new(e), name), line);
                if self.peek().is_sym("(") {
                    let args = self.args()?;
                    e = Expr::new(
                        ExprKind::Call {
                            callee: Box::new(field),
                            args,
                            method: true,
                        },
                        line,
                    );
                } else {
                    e = field;
                }
                continue;
            }
            if self.peek().is_sym("?") && !self.looks_like_ternary() {
                let line = self.line();
                self.bump();
                e = Expr::new(ExprKind::Try(Box::new(e)), line);
                continue;
            }
            if self.peek().is_ident("as") {
                let line = self.line();
                self.bump();
                let ty = self.type_()?;
                e = Expr::new(
                    ExprKind::Cast {
                        expr: Box::new(e),
                        ty,
                    },
                    line,
                );
                continue;
            }
            break;
        }
        Ok(e)
    }

    /// 消费一个逗号；仅当后面既不是收尾符号也不是列表终点时，才继续下一项。
    fn more_items(&mut self, close: &str) -> bool {
        if !self.eat_sym(",") {
            return false;
        }
        if self.peek().is_sym(close) {
            return false;
        }
        true
    }

    fn args(&mut self) -> PResult<Vec<Expr>> {
        self.expect_sym("(")?;
        let mut args = Vec::new();
        if !self.peek().is_sym(")") {
            loop {
                args.push(self.expr()?);
                if !self.more_items(")") {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        Ok(args)
    }

    fn path(&mut self) -> PResult<Vec<String>> {
        let mut segs = vec![self.ident()?];
        while self.peek().is_sym("::") {
            self.bump();
            segs.push(self.ident()?);
        }
        Ok(segs)
    }

    /// 类型路径：`Penumbra.AppState` 或 `user.MSG`，`.` 与 `::` 都接受。
    fn type_path(&mut self) -> PResult<Vec<String>> {
        let mut segs = vec![self.ident()?];
        loop {
            if self.eat_sym(".") || self.eat_sym("::") {
                segs.push(self.ident()?);
            } else {
                break;
            }
        }
        Ok(segs)
    }

    fn struct_lit(&mut self) -> PResult<Expr> {
        let line = self.line();
        let path = self.path()?;
        self.expect_sym("{")?;
        let mut fields = Vec::new();
        if !self.peek().is_sym("}") {
            loop {
                let fname = self.ident()?;
                if !self.eat_sym(":") && !self.eat_sym("=") {
                    return self.err("聚合字面量字段需要 `:` 或 `=`");
                }
                let value = self.expr()?;
                fields.push((fname, value));
                if !self.more_items("}") {
                    break;
                }
            }
        }
        self.expect_sym("}")?;
        Ok(Expr::new(ExprKind::StructLit { path, fields }, line))
    }

    fn looks_like_struct_lit(&self) -> bool {
        // Uppercase 开头 + `{` 后紧跟 `ident :` 或 `}` 才按结构体字面量解析，
        // 避免 `if flag { … }` 一类控制流与字面量的歧义。
        let mut i = 0;
        let mut last = match &self.peek_at(i).tok {
            Tok::Ident(s) => s.clone(),
            _ => return false,
        };
        i += 1;
        // 跳过 `::` / `.` 限定的类型路径，以最后一段判断首字母大小写。
        while self.peek_at(i).is_sym("::") || self.peek_at(i).is_sym(".") {
            match &self.peek_at(i + 1).tok {
                Tok::Ident(s) => last = s.clone(),
                _ => return false,
            }
            i += 2;
        }
        if !last
            .chars()
            .next()
            .map(|c| c.is_uppercase())
            .unwrap_or(false)
        {
            return false;
        }
        if !self.peek_at(i).is_sym("{") {
            return false;
        }
        i += 1;
        if self.peek_at(i).is_sym("}") {
            return true;
        }
        matches!(&self.peek_at(i).tok, Tok::Ident(_))
            && (self.peek_at(i + 1).is_sym(":") || self.peek_at(i + 1).is_sym("="))
    }

    /// 解析插值占位符里的表达式文本；行号沿用外层字符串所在行。
    fn embedded_expr(&mut self, src: &str, line: u32) -> PResult<Expr> {
        let toks = lex(src).map_err(|e| PErr {
            line,
            msg: format!("插值表达式词法错误：{}", e.msg),
        })?;
        let mut sub = Parser {
            toks,
            pos: 0,
            file: self.file.clone(),
            pending: Vec::new(),
            var_lines: Vec::new(),
            fn_attrs: FnAttrs::default(),
            depth: 0,
            type_depth: 0,
            pat_depth: 0,
        };
        let e = sub.expr()?;
        if !matches!(sub.peek().tok, Tok::Eof) {
            return Err(PErr {
                line,
                msg: format!(
                    "插值表达式在 `{}` 处有多余内容：{}",
                    src,
                    sub.peek().describe()
                ),
            });
        }
        self.var_lines.append(&mut sub.var_lines);
        Ok(e)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let line = self.line();
        match self.peek().tok.clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Int(v), line))
            }
            Tok::UInt(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::UInt(v), line))
            }
            Tok::Float(v) => {
                self.bump();
                Ok(Expr::new(ExprKind::Float(v), line))
            }
            Tok::Str(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::Str(s), line))
            }
            Tok::WStr(s) => {
                self.bump();
                Ok(Expr::new(ExprKind::WStr(s), line))
            }
            Tok::InterpStr(segs) => {
                self.bump();
                let mut parts = Vec::new();
                for seg in segs {
                    match seg {
                        crate::lexer::InterpSeg::Lit(u) => parts.push(InterpPart::Lit(u)),
                        crate::lexer::InterpSeg::Expr(src) => {
                            parts.push(InterpPart::Expr(self.embedded_expr(&src, line)?))
                        }
                    }
                }
                Ok(Expr::new(ExprKind::Interp(parts), line))
            }
            Tok::Ident(w) if w == "true" => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(true), line))
            }
            Tok::Ident(w) if w == "false" => {
                self.bump();
                Ok(Expr::new(ExprKind::Bool(false), line))
            }
            Tok::Ident(w) if w == "None" => {
                self.bump();
                Ok(Expr::new(ExprKind::NoneLit, line))
            }
            Tok::Ident(w) if w == "if" => {
                self.bump();
                let cond = if self.eat_sym("(") {
                    let e = self.expr()?;
                    self.expect_sym(")")?;
                    e
                } else {
                    self.expr()?
                };
                let then_blk = self.block()?;
                let else_blk = if self.eat_word("else") {
                    if self.peek().is_ident("if") {
                        Some(Box::new(self.primary()?))
                    } else {
                        let b = self.block()?;
                        Some(Box::new(Expr::new(ExprKind::Block(b), line)))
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
            Tok::Ident(w) if w == "match" => Err(PErr {
                line,
                msg: "`match` 已废弃；分支表达式统一写 `switch x { case 模式: 值 … default: 值 }`".into(),
            }),
            Tok::Ident(w) if w == "switch" => {
                self.bump();
                let scrut = if self.eat_sym("(") {
                    let e = self.expr()?;
                    self.expect_sym(")")?;
                    e
                } else {
                    self.expr()?
                };
                self.expect_sym("{")?;
                let mut arms = Vec::new();
                while !self.eat_sym("}") {
                    let al = self.line();
                    let pat = if self.eat_word("default") {
                        Pattern::Wild
                    } else {
                        self.expect_word("case")?;
                        self.pattern()?
                    };
                    self.expect_sym(":")?;
                    let body = if self.peek().is_sym("{") {
                        let b = self.block()?;
                        Expr::new(ExprKind::Block(b), al)
                    } else {
                        self.expr()?
                    };
                    self.eat_sym(",");
                    self.eat_sym(";");
                    arms.push(Arm {
                        pat,
                        body,
                        line: al,
                        binds: Vec::new(),
                        temps: Vec::new(),
                    });
                }
                Ok(Expr::new(
                    ExprKind::Match {
                        scrut: Box::new(scrut),
                        arms,
                    },
                    line,
                ))
            }
            Tok::Ident(w) if w == "new" => {
                self.bump();
                let path = self.type_path()?;
                if self.peek().is_sym("(") {
                    return self.err(
                        "本语言的聚合构造使用 `new 类型 { 字段 = 值 }`，不提供自定义构造函数",
                    );
                }
                self.expect_sym("{")?;
                let mut fields = Vec::new();
                if !self.peek().is_sym("}") {
                    loop {
                        let fname = self.ident()?;
                        if !self.eat_sym("=") && !self.eat_sym(":") {
                            return self.err("聚合初始化字段需要 `=` 或 `:`");
                        }
                        fields.push((fname, self.expr()?));
                        if !self.more_items("}") {
                            break;
                        }
                    }
                }
                self.expect_sym("}")?;
                Ok(Expr::new(ExprKind::StructLit { path, fields }, line))
            }
            Tok::Ident(w) if w == "nullptr" => Err(PErr {
                line,
                msg: "`nullptr` 已废弃；空句柄统一写 `null`".into(),
            }),
            Tok::Ident(w) if w == "null" => {
                self.bump();
                let callee = Expr::new(ExprKind::Path(vec!["handle".into(), "null".into()]), line);
                Ok(Expr::new(
                    ExprKind::Call {
                        callee: Box::new(callee),
                        args: Vec::new(),
                        method: false,
                    },
                    line,
                ))
            }
            Tok::Ident(w) if w == "guard" => {
                self.bump();
                let b = self.block()?;
                Ok(Expr::new(ExprKind::Guard(b), line))
            }
            Tok::Ident(_) => {
                if self.looks_like_struct_lit() {
                    return self.struct_lit();
                }
                let mut path = self.path()?;
                // `别名.类型::关联函数`：`user.PAINTSTRUCT::zeroed()`。
                // 只有“点后是大写标识符且紧跟 `::`”才并入路径，普通字段访问不受影响。
                loop {
                    if !self.peek().is_sym(".") {
                        break;
                    }
                    let upper = matches!(&self.peek_at(1).tok, Tok::Ident(s)
                        if s.chars().next().map(|c| c.is_uppercase()).unwrap_or(false));
                    if !(upper && self.peek_at(2).is_sym("::")) {
                        break;
                    }
                    self.bump(); // `.`
                    path.push(self.ident()?);
                    while self.peek().is_sym("::") {
                        self.bump();
                        path.push(self.ident()?);
                    }
                }
                if self.peek().is_sym("(") {
                    let args = self.args()?;
                    let callee = Expr::new(ExprKind::Path(path), line);
                    Ok(Expr::new(
                        ExprKind::Call {
                            callee: Box::new(callee),
                            args,
                            method: false,
                        },
                        line,
                    ))
                } else {
                    Ok(Expr::new(ExprKind::Path(path), line))
                }
            }
            Tok::Sym("{") => {
                let b = self.block()?;
                Ok(Expr::new(ExprKind::Block(b), line))
            }
            Tok::Sym("(") => {
                self.bump();
                if self.eat_sym(")") {
                    return Ok(Expr::new(ExprKind::Unit, line));
                }
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            _ => self.err(format!("期望表达式，实际是 {}", self.peek().describe())),
        }
    }

    fn pattern(&mut self) -> PResult<Pattern> {
        self.pat_depth += 1;
        if self.pat_depth > MAX_NEST {
            self.pat_depth -= 1;
            return self.err(format!("模式嵌套超过 {MAX_NEST} 层，拒绝继续解析"));
        }
        let result = self.pattern_inner();
        self.pat_depth -= 1;
        result
    }

    fn pattern_inner(&mut self) -> PResult<Pattern> {
        if self.peek().is_ident("_") {
            self.bump();
            return Ok(Pattern::Wild);
        }
        match self.peek().tok.clone() {
            Tok::Int(v) => {
                self.bump();
                Ok(Pattern::Int(v))
            }
            Tok::UInt(v) => {
                self.bump();
                // 模式比较按位模式进行，与 `Int` 同一套相等判断。
                Ok(Pattern::Int(v as i64))
            }
            Tok::Str(s) => {
                self.bump();
                Ok(Pattern::Str(s))
            }
            Tok::Ident(w) if w == "true" => {
                self.bump();
                Ok(Pattern::Int(1))
            }
            Tok::Ident(w) if w == "false" => {
                self.bump();
                Ok(Pattern::Int(0))
            }
            Tok::Ident(_) => {
                let first = self.ident()?;
                let mut path = vec![first];
                while self.peek().is_sym("::") || self.peek().is_sym(".") {
                    self.bump();
                    path.push(self.ident()?);
                }
                if path.len() == 1
                    && !self.peek().is_sym("(")
                    && path[0]
                        .chars()
                        .next()
                        .map(|c| c.is_lowercase())
                        .unwrap_or(false)
                {
                    // 小写标识符视为绑定
                    return Ok(Pattern::Bind(path.remove(0)));
                }
                let mut sub = Vec::new();
                if self.eat_sym("(") {
                    if !self.peek().is_sym(")") {
                        loop {
                            sub.push(self.pattern()?);
                            if !self.more_items(")") {
                                break;
                            }
                        }
                    }
                    self.expect_sym(")")?;
                }
                Ok(Pattern::Variant { path, sub })
            }
            _ => self.err(format!("期望模式，实际是 {}", self.peek().describe())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_deep_nesting_without_stack_overflow() {
        let src = format!(
            "namespace t;\nResult<(), WinError> Main() {{\n    let x: int32 = {}1{};\n    return Ok(());\n}}\n",
            "(".repeat(2000),
            ")".repeat(2000)
        );
        let err = parse_program("deep.pnb", &src).unwrap_err();
        assert!(err[0].msg.contains("嵌套超过"));
    }

    #[test]
    fn rejects_deep_type_and_pattern_nesting() {
        let ty = format!("List<{}int{}>", "List<".repeat(1000), ">".repeat(1000));
        let src = format!(
            "namespace t;\nResult<(), WinError> Main() {{\n    let y: {ty} = List::New();\n    return Ok(());\n}}\n"
        );
        let err = parse_program("ty.pnb", &src).unwrap_err();
        assert!(err[0].msg.contains("类型嵌套"));

        let pat = format!("{}_ {}", "Some(".repeat(1000), ")".repeat(1000));
        let src = format!(
            "namespace t;\nResult<(), WinError> Main() {{\n    let r: Result<(), WinError> = Ok(());\n    switch r {{\n        case {pat}: {{ return Ok(()); }}\n    }}\n    return Ok(());\n}}\n"
        );
        let err = parse_program("pat.pnb", &src).unwrap_err();
        assert!(err[0].msg.contains("模式嵌套"));
    }

    #[test]
    fn source_bom_is_ignored() {
        let src = "\u{feff}namespace t;\nResult<(), WinError> Main() { return Ok(()); }\n";
        assert!(parse_program("bom.pnb", src).is_ok());
    }

    #[test]
    fn switch_arm_trailing_try_is_not_a_ternary() {
        let src = r#"namespace t;
using System.Diagnostics as diag;
Result<(), WinError> Main() {
    let r: Result<(), WinError> = Ok(());
    switch r {
        case Ok(_): diag.Fail(w"x")?
        case Err(_): { return Ok(()); }
    }
}
"#;
        assert!(parse_program("arm.pnb", src).is_ok());
    }
}










