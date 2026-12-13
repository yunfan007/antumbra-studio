//! 投影文件（.pnbi）解析与核验：附录 A 的产生式，加附录 A 末尾的五条语义规定。

use crate::diag::Diag;
use crate::lexer::{lex, Tok, Token};
use crate::ty::{compute_layout, FieldLayout, Prim, SizeAlign, Ty};
use std::collections::HashMap;

#[derive(Debug, Clone)]
/// 投影文件（`.pnbi`）里的类型。和语言类型分开：这里还要带位宽、打包、指针层级，
/// 这些信息只在 ABI 边界上有意义。
pub enum IdlTy {
    Unit,
    Scalar(Prim),
    /// 不透明指针（SDK 里没有 pointee 结构的 `void*`）。
    Ptr,
    /// 类型化指针：`ptr<T>` / `ptr mut<T>`。只表示按地址传参，不表示借用。
    PtrTo(Box<IdlTy>, bool),
    Move(Box<IdlTy>),
    Out(Box<IdlTy>),
    InOut(Box<IdlTy>),
    Named(String, Vec<IdlTy>),
    /// SDK typedef：显示保持别名，ABI 与检查都落到 target。
    Alias(String, Box<IdlTy>),
}

impl IdlTy {
    /// 打印成 `.pnbi` 里能写回去的样子，诊断里引用类型时用。
    pub fn display(&self) -> String {
        match self {
            IdlTy::Unit => "()".into(),
            IdlTy::Scalar(p) => p.name().into(),
            IdlTy::Ptr => "opaque ptr".into(),
            IdlTy::PtrTo(t, m) => {
                if *m {
                    format!("ptr mut<{}>", t.display())
                } else {
                    format!("ptr<{}>", t.display())
                }
            }
            IdlTy::Move(t) => format!("move {}", t.display()),
            IdlTy::Out(t) => format!("out {}", t.display()),
            IdlTy::InOut(t) => format!("inout {}", t.display()),
            IdlTy::Named(n, args) => {
                if args.is_empty() {
                    n.clone()
                } else {
                    format!(
                        "{}<{}>",
                        n,
                        args.iter()
                            .map(|a| a.display())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }
            IdlTy::Alias(n, _) => n.clone(),
        }
    }

    /// 投影到本语言类型（供调用点检查）。
    /// 生产路径走 `sema::ty_from_idl`（要按 `abi` 前缀与句柄短名归一）；这里保留一份
    /// 不做归一的直译实现，作为单元测试里核对 IDL → 语言类型的基准。
    #[allow(dead_code)]
    pub fn to_ty(&self) -> Ty {
        match self {
            IdlTy::Unit => Ty::Unit,
            IdlTy::Scalar(p) => Ty::Prim(*p),
            IdlTy::Ptr => Ty::Named("uintptr".into(), vec![]),
            IdlTy::PtrTo(t, _) => t.to_ty(),
            IdlTy::Move(t) | IdlTy::Out(t) | IdlTy::InOut(t) => t.to_ty(),
            IdlTy::Named(n, args) => Ty::Named(n.clone(), args.iter().map(|a| a.to_ty()).collect()),
            IdlTy::Alias(_, target) => target.to_ty(),
        }
    }

    /// 参数的传递方式；别名需要沿 target 递归。
    pub fn pass_hint(&self) -> ParamPass {
        match self {
            IdlTy::Move(_) => ParamPass::Move,
            IdlTy::PtrTo(..) => ParamPass::Ptr,
            IdlTy::Alias(_, target) => target.pass_hint(),
            _ => ParamPass::Value,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// 形参传递方式：按值、按地址、移交。
pub enum ParamPass {
    Value,
    /// 按地址传递（`ptr<T>` / `ptr mut<T>`）。
    Ptr,
    Move,
}

#[derive(Debug, Clone)]
/// extern struct 的一个字段。`union_fields` 非空表示这是一个联合体字段组
/// （联合只允许出现在 extern struct 里）。
pub struct ExtField {
    pub name: String,
    pub ty: IdlTy,
    pub bit: Option<u32>,
    pub line: u32,
    pub union_fields: Vec<ExtField>,
}

#[derive(Debug, Clone)]
/// extern struct：字段表 + 可选的 `pack(n)` / `align(n)`。
///
/// `has_layout` 表示文件里显式写了布局指令；没写就按默认 Win64 规则排。
pub struct ExtStruct {
    pub name: String,
    pub pack: Option<usize>,
    pub align: Option<usize>,
    pub fields: Vec<ExtField>,
    pub line: u32,
    pub has_layout: bool,
}

#[derive(Debug, Clone)]
/// 句柄声明：怎么关、什么值算空、哪些是伪句柄（不需要关）、是否幂等。
///
/// 这几项直接决定生成的 `deinit` 怎么还资源：漏了 `pseudo` 会把
/// `INVALID_HANDLE_VALUE` 当真的句柄关掉，漏了 `idempotent` 会重复关闭。
pub struct HandleDecl {
    pub name: String,
    pub release: Option<String>,
    pub null: Option<i64>,
    pub pseudo: Vec<i64>,
    pub idempotent: bool,
    pub family: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// 状态码的家族：HRESULT / NTSTATUS / Win32 错误码 / BOOL。
///
/// 决定失败判定怎么写（`< 0`、`!= 0`、`== 0`、`== FALSE`）。
pub enum StatusKind {
    Hr,
    NtStatus,
    Win32,
    Bool,
}

#[derive(Debug, Clone)]
/// 直通声明：`raw` 函数，参数按 ABI 原样传，不做错误翻译。
pub struct RawFn {
    pub name: String,
    pub params: Vec<(String, IdlTy, u32)>,
    pub ret: IdlTy,
    pub cc: String,
    pub import: String,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 映射声明：`map` 函数，把返回值翻译成 `Result<T, WinError>`。
///
/// 翻译规则来自这里的字段：`invalid` 是“成功但无意义”的哨兵值，
/// `error_last` 表示失败时读 `GetLastError`，`status` 指明状态码家族。
pub struct MapFn {
    pub name: String,
    pub params: Vec<(String, IdlTy, u32)>,
    pub ret: IdlTy,
    pub invalid: Option<i64>,
    pub error_last: bool,
    pub on_error_release: Option<String>,
    pub status: Option<StatusKind>,
    pub partial: Option<i64>,
    pub contract: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 常量声明：整型或字符串常量（后者用 `str_value`）。
pub struct ConstDecl {
    pub name: String,
    pub ty: IdlTy,
    pub value: i64,
    pub str_value: Option<String>,
    pub line: u32,
}

/// 编译器 SDK 层提供的透明类型别名。只允许出现在 .pnbi 投影文件里；
/// 语言源码不能声明 alias，避免用户自定义名义类型绕过 ABI 校准。
#[derive(Debug, Clone)]
pub struct AliasDecl {
    pub name: String,
    pub target: IdlTy,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 投影文件里的一条声明。
pub enum PDecl {
    Struct(ExtStruct),
    Handle(HandleDecl),
    Raw(RawFn),
    Map(MapFn),
    Const(ConstDecl),
    Alias(AliasDecl),
}

#[derive(Debug)]
/// 解析完成的投影文件：模块名 + 声明表 + 各类索引（按名字查）。
///
/// 解析阶段的诊断不抛异常，全部塞进 `diags`，让调用方一次报完。
pub struct PnbFile {
    pub file: String,
    pub abi: String,
    pub sdk: String,
    pub module: String,
    pub decls: Vec<PDecl>,
    pub structs: HashMap<String, ExtStruct>,
    pub handles: HashMap<String, HandleDecl>,
    pub raws: HashMap<String, RawFn>,
    pub maps: HashMap<String, MapFn>,
    pub consts: HashMap<String, ConstDecl>,
    pub aliases: HashMap<String, AliasDecl>,
    pub diags: Vec<Diag>,
}

impl PnbFile {
    /// 所有 `map` 声明，按文件出现顺序。生成调用面时按这个顺序排。
    pub fn map_fns(&self) -> Vec<&MapFn> {
        let mut v: Vec<&MapFn> = self
            .decls
            .iter()
            .filter_map(|d| match d {
                PDecl::Map(m) => Some(m),
                _ => None,
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }
}

/// 解析一份 `.pnbi`。语法错误就地记进 `diags`，能继续解析的部分照常产出。
pub fn parse_pnbi(file: &str, src: &str) -> PnbFile {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut diags = Vec::new();
    let toks = match lex(src) {
        Ok(t) => t,
        Err(e) => {
            diags.push(Diag::error(
                "PN-L001",
                file,
                e.line,
                format!("投影文件词法错误：{}", e.msg),
            ));
            return empty(file, diags);
        }
    };
    let mut p = PnbiParser {
        toks,
        pos: 0,
        file: file.to_string(),
    };
    match p.file() {
        Ok(mut f) => {
            f.diags = diags;
            f.diags.extend(check(&f));
            f
        }
        Err(e) => {
            diags.push(Diag::error("PN-S001", file, e.line, e.msg));
            empty(file, diags)
        }
    }
}

fn empty(file: &str, diags: Vec<Diag>) -> PnbFile {
    PnbFile {
        file: file.into(),
        abi: "?".into(),
        sdk: "?".into(),
        module: "?".into(),
        decls: vec![],
        structs: HashMap::new(),
        handles: HashMap::new(),
        raws: HashMap::new(),
        maps: HashMap::new(),
        consts: HashMap::new(),
        aliases: HashMap::new(),
        diags,
    }
}

struct PErr {
    line: u32,
    msg: String,
}
type PResult<T> = Result<T, PErr>;

struct PnbiParser {
    toks: Vec<Token>,
    pos: usize,
    file: String,
}

impl PnbiParser {
    fn peek(&self) -> &Token {
        &self.toks[self.pos.min(self.toks.len() - 1)]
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

    fn file(&mut self) -> PResult<PnbFile> {
        self.expect_word("abi")?;
        let abi_line = self.line();
        let abi = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("abi 后必须是字符串"),
        };
        self.expect_word("sdk")?;
        let sdk = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("sdk 后必须是字符串"),
        };
        // `as "win.dyn"`：给投影模块起一个能写进源码的名字。
        // 任意 DLL 的 abi 是 `dll:<文件名>`，里面带冒号和点，没法当标识符用，
        // 所以这一族必须靠 `as` 指定模块名。
        let mut as_name: Option<String> = None;
        if matches!(&self.peek().tok, Tok::Ident(n) if n == "as") {
            self.bump();
            match self.peek().tok.clone() {
                Tok::Str(s) => {
                    self.bump();
                    as_name = Some(s);
                }
                _ => return self.err("as 后必须是字符串（模块名）"),
            }
        }
        self.expect_sym("{")?;
        let mut decls = Vec::new();
        while !self.eat_sym("}") {
            if matches!(self.peek().tok, Tok::Eof) {
                return self.err("abi 块未闭合");
            }
            decls.push(self.decl()?);
        }
        let module = match as_name {
            Some(n) => n,
            None => {
                if abi.starts_with("penumbra.") {
                    abi.clone()
                } else {
                    format!("win.{}", abi)
                }
            }
        };
        let mut f = PnbFile {
            file: self.file.clone(),
            abi,
            sdk,
            module,
            decls,
            structs: HashMap::new(),
            handles: HashMap::new(),
            raws: HashMap::new(),
            maps: HashMap::new(),
            consts: HashMap::new(),
            aliases: HashMap::new(),
            diags: Vec::new(),
        };
        for d in &f.decls {
            if let PDecl::Alias(a) = d {
                if f.aliases.insert(a.name.clone(), a.clone()).is_some() {
                    // 重复声明在 check() 里报，不在这里中断解析。
                }
            }
        }
        resolve_aliases(&mut f);
        for d in &f.decls {
            match d {
                PDecl::Struct(s) => {
                    f.structs.insert(s.name.clone(), s.clone());
                }
                PDecl::Handle(h) => {
                    f.handles.insert(h.name.clone(), h.clone());
                }
                PDecl::Raw(r) => {
                    f.raws.insert(r.name.clone(), r.clone());
                }
                PDecl::Map(m) => {
                    f.maps.insert(m.name.clone(), m.clone());
                }
                PDecl::Const(c) => {
                    f.consts.insert(c.name.clone(), c.clone());
                }
                PDecl::Alias(_) => {}
            }
        }
        let _ = abi_line;
        Ok(f)
    }

    fn decl(&mut self) -> PResult<PDecl> {
        if self.peek().is_ident("struct") {
            return Ok(PDecl::Struct(self.struct_decl()?));
        }
        if self.peek().is_ident("handle") {
            return Ok(PDecl::Handle(self.handle_decl()?));
        }
        if self.peek().is_ident("raw") {
            return Ok(PDecl::Raw(self.raw_fn()?));
        }
        if self.peek().is_ident("map") {
            return Ok(PDecl::Map(self.map_fn()?));
        }
        if self.peek().is_ident("const") {
            return Ok(PDecl::Const(self.const_decl()?));
        }
        if self.peek().is_ident("alias") {
            return Ok(PDecl::Alias(self.alias_decl()?));
        }
        self.err(format!(
            "投影文件中无法识别的声明：{}",
            self.peek().describe()
        ))
    }

    fn alias_decl(&mut self) -> PResult<AliasDecl> {
        let line = self.line();
        self.expect_word("alias")?;
        let name = self.ident()?;
        self.expect_sym("=")?;
        let target = self.idl_type()?;
        self.expect_sym(";")?;
        Ok(AliasDecl { name, target, line })
    }

    fn struct_decl(&mut self) -> PResult<ExtStruct> {
        let line = self.line();
        self.expect_word("struct")?;
        let name = self.ident()?;
        let mut pack = None;
        let mut align = None;
        let mut has_layout = false;
        if self.eat_word("layout") {
            has_layout = true;
            self.expect_sym("(")?;
            self.expect_word("msvc")?;
            while self.eat_sym(",") {
                let key = self.ident()?;
                self.expect_sym("=")?;
                let v = match self.peek().tok {
                    Tok::Int(v) => v as usize,
                    _ => return self.err("layout 参数必须是整数"),
                };
                self.bump();
                match key.as_str() {
                    "pack" => pack = Some(v),
                    "align" => align = Some(v),
                    _ => return self.err(format!("未知的 layout 参数 `{}`", key)),
                }
            }
            self.expect_sym(")")?;
        }
        self.expect_sym("{")?;
        let mut fields = Vec::new();
        while !self.eat_sym("}") {
            fields.push(self.field_decl()?);
        }
        Ok(ExtStruct {
            name,
            pack,
            align,
            fields,
            line,
            has_layout,
        })
    }

    fn field_decl(&mut self) -> PResult<ExtField> {
        let line = self.line();
        let name = self.ident()?;
        self.expect_sym(":")?;
        if self.peek().is_ident("union") {
            self.bump();
            self.expect_sym("{")?;
            let mut inner = Vec::new();
            while !self.eat_sym("}") {
                inner.push(self.field_decl()?);
            }
            return Ok(ExtField {
                name,
                ty: IdlTy::Ptr,
                bit: None,
                line,
                union_fields: inner,
            });
        }
        let ty = self.idl_type()?;
        let bit = if self.eat_sym(":") {
            match self.peek().tok {
                Tok::Int(v) => {
                    self.bump();
                    Some(v as u32)
                }
                _ => return self.err("位域宽度必须是整数字面量"),
            }
        } else {
            None
        };
        self.eat_sym(";");
        Ok(ExtField {
            name,
            ty,
            bit,
            line,
            union_fields: Vec::new(),
        })
    }

    fn idl_type(&mut self) -> PResult<IdlTy> {
        if self.eat_sym("(") {
            self.expect_sym(")")?;
            return Ok(IdlTy::Unit);
        }
        if self.peek().is_ident("opaque") {
            self.bump();
            let k = self.ident()?;
            return match k.as_str() {
                "ptr" | "field" | "fn" => Ok(IdlTy::Ptr),
                _ => self.err("opaque 后必须是 ptr / field / fn"),
            };
        }
        if self.eat_word("borrow") {
            return self.err("`borrow` 关键字已取消；本语言没有借用机制，请写 `ptr<T>` 或 `ptr mut<T>`");
        }
        // 类型化指针：`ptr<T>` / `ptr mut<T>`。与 `opaque ptr` 的区别是有 pointee 结构。
        if self.peek().is_ident("ptr") {
            self.bump();
            let m = self.eat_word("mut");
            if self.eat_sym("<") {
                let inner = self.idl_type()?;
                self.expect_sym(">")?;
                return Ok(IdlTy::PtrTo(Box::new(inner), m));
            }
            return self.err("ptr 必须带 pointee 类型：`ptr<T>` / `ptr mut<T>`；不透明指针写 `opaque ptr`");
        }
        if self.eat_word("move") {
            let inner = self.idl_type()?;
            return Ok(IdlTy::Move(Box::new(inner)));
        }
        if self.eat_word("out") {
            let inner = self.idl_type()?;
            return Ok(IdlTy::Out(Box::new(inner)));
        }
        if self.eat_word("inout") {
            let inner = self.idl_type()?;
            return Ok(IdlTy::InOut(Box::new(inner)));
        }
        let name = self.ident()?;
        if let Some(p) = Prim::parse(&name) {
            return Ok(IdlTy::Scalar(p));
        }
        // .pnbi 是兼容既有 SDK 头文件的投影格式；旧宽度缩写在这里仍折叠为标量，
        // .pnb 源码侧的废弃检查不受影响。
        if let Some(canonical) = Prim::legacy_alias(&name) {
            if let Some(p) = Prim::parse(canonical) {
                return Ok(IdlTy::Scalar(p));
            }
        }
        let mut args = Vec::new();
        if self.eat_sym("<") {
            if !self.peek().is_sym(">") {
                loop {
                    args.push(self.idl_type()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                }
            }
            self.expect_sym(">")?;
        }
        Ok(IdlTy::Named(name, args))
    }

    fn handle_decl(&mut self) -> PResult<HandleDecl> {
        let line = self.line();
        self.expect_word("handle")?;
        let name = self.ident()?;
        self.expect_sym(":")?;
        self.expect_word("opaque")?;
        self.expect_sym("{")?;
        let mut h = HandleDecl {
            name,
            release: None,
            null: None,
            pseudo: Vec::new(),
            idempotent: false,
            family: None,
            line,
        };
        while !self.eat_sym("}") {
            let key = self.ident()?;
            self.expect_sym(":")?;
            match key.as_str() {
                "release" => {
                    let v = self.ident()?;
                    h.release = if v == "none" { None } else { Some(v) };
                }
                "null" => {
                    let v = self.eat_int()?;
                    h.null = Some(v);
                }
                "pseudo" => loop {
                    h.pseudo.push(self.eat_int()?);
                    if !self.eat_sym(",") {
                        break;
                    }
                },
                "idempotent" => {
                    h.idempotent = if self.eat_word("true") {
                        true
                    } else {
                        self.expect_word("false")?;
                        false
                    };
                }
                "family" => {
                    h.family = Some(self.ident()?);
                }
                _ => return self.err(format!("未知的 handle 属性 `{}`", key)),
            }
            self.expect_sym(";")?;
        }
        Ok(h)
    }

    fn eat_int(&mut self) -> PResult<i64> {
        if self.eat_sym("-") {
            match self.peek().tok {
                Tok::Int(v) => {
                    self.bump();
                    Ok(-v)
                }
                _ => self.err("期望整数"),
            }
        } else {
            match self.peek().tok {
                Tok::Int(v) => {
                    self.bump();
                    Ok(v)
                }
                _ => self.err("期望整数"),
            }
        }
    }

    fn params(&mut self) -> PResult<Vec<(String, IdlTy, u32)>> {
        self.expect_sym("(")?;
        let mut params = Vec::new();
        if !self.peek().is_sym(")") {
            loop {
                let line = self.line();
                let name = self.ident()?;
                self.expect_sym(":")?;
                let ty = self.idl_type()?;
                params.push((name, ty, line));
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        self.expect_sym(")")?;
        Ok(params)
    }

    fn raw_fn(&mut self) -> PResult<RawFn> {
        let line = self.line();
        self.expect_word("raw")?;
        self.expect_word("fn")?;
        let name = self.ident()?;
        let params = self.params()?;
        self.expect_sym("->")?;
        let ret = self.idl_type()?;
        let mut cc = String::new();
        if self.eat_word("cc") {
            self.expect_sym("(")?;
            cc = self.ident()?;
            self.expect_sym(")")?;
        }
        self.expect_word("import")?;
        let import = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("import 后必须是字符串"),
        };
        self.expect_sym(";")?;
        Ok(RawFn {
            name,
            params,
            ret,
            cc,
            import,
            line,
        })
    }

    fn map_fn(&mut self) -> PResult<MapFn> {
        let line = self.line();
        self.expect_word("map")?;
        self.expect_word("fn")?;
        let name = self.ident()?;
        let params = self.params()?;
        self.expect_sym("->")?;
        let ret = self.idl_type()?;
        self.expect_sym("=")?;
        self.expect_word("raw")?;
        self.expect_sym("{")?;
        let mut m = MapFn {
            name,
            params,
            ret,
            invalid: None,
            error_last: false,
            on_error_release: None,
            status: None,
            partial: None,
            contract: None,
            line,
        };
        while !self.eat_sym("}") {
            let key = self.ident()?;
            self.expect_sym(":")?;
            match key.as_str() {
                "invalid" => {
                    m.invalid = Some(self.expr_int()?);
                }
                "error" => {
                    self.expect_word("last_error")?;
                    m.error_last = true;
                }
                "on_error_release" => {
                    m.on_error_release = Some(self.ident()?);
                }
                "status" => {
                    let s = self.ident()?;
                    m.status = Some(match s.as_str() {
                        "hr" => StatusKind::Hr,
                        "ntstatus" => StatusKind::NtStatus,
                        "win32" => StatusKind::Win32,
                        "bool" => StatusKind::Bool,
                        _ => return self.err("status 必须是 hr / ntstatus / win32 / bool"),
                    });
                }
                "partial" => {
                    m.partial = Some(self.expr_int()?);
                }
                _ => return self.err(format!("未知的 map 规则 `{}`", key)),
            }
            self.expect_sym(";")?;
        }
        self.expect_word("contract")?;
        m.contract = Some(match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                s
            }
            _ => return self.err("contract 后必须是字符串"),
        });
        self.expect_sym(";")?;
        Ok(m)
    }

    fn expr_int(&mut self) -> PResult<i64> {
        if self.peek().is_ident("uintptr") || self.peek().is_ident("intptr") {
            self.bump();
            self.expect_sym("(")?;
            let v = self.eat_int()?;
            self.expect_sym(")")?;
            return Ok(v);
        }
        self.eat_int()
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        let line = self.line();
        self.expect_word("const")?;
        let name = self.ident()?;
        self.expect_sym(":")?;
        let ty = self.idl_type()?;
        self.expect_sym("=")?;
        let (value, str_value) = match self.peek().tok.clone() {
            Tok::Str(s) => {
                self.bump();
                (0, Some(s))
            }
            Tok::WStr(w) => {
                self.bump();
                (
                    0,
                    Some(
                        w.iter()
                            .map(|c| char::from_u32(*c as u32).unwrap_or('\u{fffd}'))
                            .collect(),
                    ),
                )
            }
            _ => (self.expr_int()?, None),
        };
        self.expect_sym(";")?;
        Ok(ConstDecl {
            name,
            ty,
            value,
            str_value,
            line,
        })
    }
}

/// 把 `Named` 中命中的 SDK 别名折叠为 `Alias(名字, 目标)`。
/// 别名只在 .pnbi 里声明；折叠后 display 仍保留 SDK 名字，to_ty 继续走底层 ABI 类型。
fn resolve_aliases(f: &mut PnbFile) {
    let aliases = f.aliases.clone();
    for d in &mut f.decls {
        match d {
            PDecl::Struct(s) => {
                for field in &mut s.fields {
                    resolve_field(field, &aliases, 0);
                }
            }
            PDecl::Raw(r) => {
                for (_, t, _) in &mut r.params {
                    *t = resolve_idl(t, &aliases, 0);
                }
                r.ret = resolve_idl(&r.ret, &aliases, 0);
            }
            PDecl::Map(m) => {
                for (_, t, _) in &mut m.params {
                    *t = resolve_idl(t, &aliases, 0);
                }
                m.ret = resolve_idl(&m.ret, &aliases, 0);
            }
            PDecl::Const(c) => {
                c.ty = resolve_idl(&c.ty, &aliases, 0);
            }
            PDecl::Alias(a) => {
                a.target = resolve_idl(&a.target, &aliases, 0);
            }
            PDecl::Handle(_) => {}
        }
    }
}

fn resolve_field(field: &mut ExtField, aliases: &HashMap<String, AliasDecl>, depth: u32) {
    field.ty = resolve_idl(&field.ty, aliases, depth);
    for inner in &mut field.union_fields {
        resolve_field(inner, aliases, depth);
    }
}

fn resolve_idl(t: &IdlTy, aliases: &HashMap<String, AliasDecl>, depth: u32) -> IdlTy {
    if depth > 32 {
        return t.clone();
    }
    match t {
        IdlTy::Unit | IdlTy::Scalar(_) | IdlTy::Ptr => t.clone(),
        IdlTy::PtrTo(inner, m) => {
            IdlTy::PtrTo(Box::new(resolve_idl(inner, aliases, depth + 1)), *m)
        }
        IdlTy::Move(inner) => IdlTy::Move(Box::new(resolve_idl(inner, aliases, depth + 1))),
        IdlTy::Out(inner) => IdlTy::Out(Box::new(resolve_idl(inner, aliases, depth + 1))),
        IdlTy::InOut(inner) => IdlTy::InOut(Box::new(resolve_idl(inner, aliases, depth + 1))),
        IdlTy::Named(n, args) => {
            let resolved_args: Vec<IdlTy> = args
                .iter()
                .map(|a| resolve_idl(a, aliases, depth + 1))
                .collect();
            if let Some(a) = aliases.get(n) {
                if a.name == *n {
                    let target = resolve_idl(&a.target, aliases, depth + 1);
                    return IdlTy::Alias(n.clone(), Box::new(target));
                }
            }
            IdlTy::Named(n.clone(), resolved_args)
        }
        IdlTy::Alias(n, target) => {
            IdlTy::Alias(n.clone(), Box::new(resolve_idl(target, aliases, depth + 1)))
        }
    }
}

/// 投影文件的自检：PB-E001 / PB-E002 / PB-W001 / PB-E005（第 4 章、附录 A）。
fn check(f: &PnbFile) -> Vec<Diag> {
    let mut d = Vec::new();
    // 同名重复声明：索引表按名字覆盖，重复会让后面的声明静默替换前面的，
    // 因此在声明序列上单独查一遍，并报出首次出现的位置。
    let mut seen: HashMap<String, (u32, &'static str)> = HashMap::new();
    for decl in &f.decls {
        let (name, line, class) = match decl {
            PDecl::Struct(s) => (s.name.clone(), s.line, "类型"),
            PDecl::Handle(h) => (h.name.clone(), h.line, "句柄族"),
            // raw 与 map 是同一个导出的两条形态（原始签名 + 封装签名），按规范必须
            // 同名成对出现；只有各自内部重复才是错误，故分成两个类各自去重。
            PDecl::Raw(r) => (r.name.clone(), r.line, "raw 函数"),
            PDecl::Map(m) => (m.name.clone(), m.line, "map 函数"),
            PDecl::Const(c) => (c.name.clone(), c.line, "常量"),
            PDecl::Alias(a) => (a.name.clone(), a.line, "别名"),
        };
        let key = format!("{class}::{name}");
        if let Some((first, _)) = seen.get(&key) {
            d.push(
                Diag::error(
                    "PB-E001",
                    &f.file,
                    line,
                    format!("{class} `{name}` 重复声明（首次出现在第 {first} 行）"),
                )
                .remedy("合并成一条声明；ABI 事实只允许有一份"),
            );
        } else {
            seen.insert(key, (line, class));
        }
    }
    for decl in &f.decls {
        match decl {
            PDecl::Struct(s) => {
                if !s.has_layout {
                    d.push(
                        Diag::error(
                            "PB-E001",
                            &f.file,
                            s.line,
                            format!("extern struct {} 缺少 abi(msvc) 布局声明", s.name),
                        )
                        .note(format!("投影 SDK 版本：{}", f.sdk))
                        .remedy("补 layout(msvc, pack=8) 并逐字段核对尺寸与偏移"),
                    );
                    continue;
                }
                // 布局参数本身要合法：MSVC 只接受 1/2/4/8/16 的对齐与打包值。
                for (what, v) in [("pack", s.pack), ("align", s.align)] {
                    if let Some(v) = v {
                        if !matches!(v, 1 | 2 | 4 | 8 | 16) {
                            d.push(
                                Diag::error(
                                    "PB-E001",
                                    &f.file,
                                    s.line,
                                    format!("extern struct {} 的 {what}={v} 不是 MSVC 允许的 1/2/4/8/16", s.name),
                                )
                                .remedy("按编译器实际布局改写；非法值会让逐字段偏移核对失去意义"),
                            );
                        }
                    }
                }
                // 位域只能在整型上：类型与位宽都对不上时，偏移核对无法成立。
                let mut bad_bit = false;
                for fl in &s.fields {
                    let Some(bits) = fl.bit else { continue };
                    if !matches!(fl.ty, IdlTy::Scalar(_)) {
                        bad_bit = true;
                        d.push(
                            Diag::error(
                                "PB-E005",
                                &f.file,
                                fl.line,
                                format!("位域字段 {} 的类型 {} 不是整型", fl.name, fl.ty.display()),
                            )
                            .remedy("位域只能落在整型上；需要别的类型请拆成普通字段"),
                        );
                        continue;
                    }
                    let sa = size_align(&fl.ty, f, 0);
                    if bits == 0 || bits as usize > sa.size * 8 {
                        bad_bit = true;
                        d.push(
                            Diag::error(
                                "PB-E005",
                                &f.file,
                                fl.line,
                                format!(
                                    "位域字段 {} 声明 {bits} 位，超出 {} 的 {} 位宽度",
                                    fl.name,
                                    fl.ty.display(),
                                    sa.size * 8
                                ),
                            )
                            .remedy("位宽必须大于 0 且不超过该整型的位宽；跨类型请另起分配单元"),
                        );
                    }
                }
                // 只有字段全部可算时才报出布局结论，避免把推导错误当成事实展示。
                if !bad_bit {
                    let (size, align, fields) = struct_layout(s, f);
                    for fl in &s.fields {
                        if !fl.union_fields.is_empty() && fl.union_fields.iter().any(|u| u.bit.is_some())
                        {
                            d.push(
                                Diag::error(
                                    "PB-E005",
                                    &f.file,
                                    fl.line,
                                    format!("union 字段 {} 含位域成员，MSVC 布局不可推导", fl.name),
                                )
                                .remedy("把位域移出 union，或改用普通整型成员"),
                            );
                        }
                    }
                    if !s.fields.is_empty() && (size == 0 || align == 0) {
                        d.push(
                            Diag::error(
                                "PB-E001",
                                &f.file,
                                s.line,
                                format!("extern struct {} 的布局退化为 size={size}, align={align}", s.name),
                            )
                            .remedy("检查字段类型是否都在投影里可解析（未知类型按 8 字节处理）"),
                        );
                    }
                    // 字段偏移必须落在结构体尺寸内——布局自洽的最后一道核对。
                    for fl in &fields {
                        if fl.offset + fl.size > size {
                            d.push(
                                Diag::error(
                                    "PB-E001",
                                    &f.file,
                                    s.line,
                                    format!(
                                        "extern struct {} 的字段 {} 越界：offset {} + size {} > {}",
                                        s.name, fl.name, fl.offset, fl.size, size
                                    ),
                                )
                                .remedy("核对 pack/align 与字段顺序；MSVC 不允许字段越过结构体尾"),
                            );
                        }
                    }
                }
            }
            PDecl::Raw(r) => {
                if r.cc.is_empty() {
                    d.push(
                        Diag::error(
                            "PB-E002",
                            &f.file,
                            r.line,
                            format!("extern 声明 {} 缺少 cc(...)", r.name),
                        )
                        .remedy(
                            "补 cc(c) 或 cc(stdcall)：默认约定在 x86 与 x64 上含义相反，不做推断",
                        ),
                    );
                }
            }
            PDecl::Map(m) => {
                match f.raws.get(&m.name) {
                    None => d.push(
                        Diag::error(
                            "PB-E005",
                            &f.file,
                            m.line,
                            format!("map fn {} 没有同名 raw 声明", m.name),
                        )
                        .remedy("map 必须与同名 raw 成对出现：raw 是 ABI 事实，map 是语义投影"),
                    ),
                    Some(r) => {
                        if r.params.len() != m.params.len() {
                            d.push(
                                Diag::error(
                                    "PB-E005",
                                    &f.file,
                                    m.line,
                                    format!(
                                        "map fn {} 的参数个数（{}）与 raw（{}）不一致",
                                        m.name,
                                        m.params.len(),
                                        r.params.len()
                                    ),
                                )
                                .remedy("保持参数顺序一致；签名可以不同，但顺序不得改变"),
                            );
                        }
                    }
                }
                if m.contract.is_none() {
                    d.push(
                        Diag::warning(
                            "PB-W001",
                            &f.file,
                            m.line,
                            format!("投影 {} 缺少人工契约条目", m.name),
                        )
                        .remedy("补 contract \"CT-…\"，并附一条可执行测试；无测试不得投影该接口"),
                    );
                }
                if m.invalid.is_some() && m.status.is_some() {
                    d.push(
                        Diag::error(
                            "PB-E005",
                            &f.file,
                            m.line,
                            format!("{} 同时声明了 invalid 与 status", m.name),
                        )
                        .remedy("二者择一：invalid 用于返回值即失败标记，status 用于按域判据"),
                    );
                }
            }
            PDecl::Handle(h) => {
                if h.release.is_some() && !h.pseudo.is_empty() {
                    d.push(
                        Diag::error(
                            "PB-E005",
                            &f.file,
                            h.line,
                            format!("句柄族 {} 既有关闭器又有伪值", h.name),
                        )
                        .remedy("伪句柄族必须 release: none"),
                    );
                }
                if let Some(fam) = &h.family {
                    if !f.handles.contains_key(fam) {
                        d.push(
                            Diag::error(
                                "PB-E001",
                                &f.file,
                                h.line,
                                format!("句柄族 {} 声明的 family `{}` 不存在", h.name, fam),
                            )
                            .remedy("先声明族句柄，再用 family 归入"),
                        );
                    }
                }
            }
            _ => {}
        }
    }
    d
}

/// 计算 extern struct 的 MSVC 布局。
pub fn struct_layout(s: &ExtStruct, f: &PnbFile) -> (usize, usize, Vec<FieldLayout>) {
    let mut fields = Vec::new();
    for fl in &s.fields {
        let sa = size_align(&fl.ty, f, 0);
        if !fl.union_fields.is_empty() {
            // union 的大小为其最大成员，对齐取最大
            let mut max_size = 0;
            let mut max_align = 1;
            for uf in &fl.union_fields {
                let usa = size_align(&uf.ty, f, 0);
                max_size = max_size.max(usa.size);
                max_align = max_align.max(usa.align);
            }
            fields.push((
                fl.name.clone(),
                SizeAlign {
                    size: max_size,
                    align: max_align,
                },
                None,
            ));
        } else {
            fields.push((fl.name.clone(), sa, fl.bit));
        }
    }
    let r = compute_layout(&fields, s.pack, s.align);
    (r.size, r.align, r.fields)
}

/// 计算一个投影类型的尺寸与对齐。`depth` 是递归深度上限（结构体互相包含时防死循环）。
pub fn size_align(t: &IdlTy, f: &PnbFile, depth: usize) -> SizeAlign {
    match t {
        IdlTy::Unit => SizeAlign { size: 0, align: 1 },
        IdlTy::Scalar(p) => SizeAlign {
            size: p.size(),
            align: p.align(),
        },
        IdlTy::Ptr => SizeAlign { size: 8, align: 8 },
        IdlTy::PtrTo(..) | IdlTy::Move(..) | IdlTy::Out(..) | IdlTy::InOut(..) => {
            SizeAlign { size: 8, align: 8 }
        }
        IdlTy::Alias(_, target) => size_align(target, f, depth + 1),
        IdlTy::Named(n, _) => match n.as_str() {
            "handle" => SizeAlign { size: 8, align: 8 },
            "WStr" | "Bytes" => SizeAlign { size: 8, align: 8 },
            "WStrBuf" => SizeAlign { size: 16, align: 8 },
            "BytesMut" => SizeAlign { size: 16, align: 8 },
            _ => {
                if depth > 8 {
                    return SizeAlign { size: 8, align: 8 };
                }
                if let Some(s) = f.structs.get(n) {
                    let (size, align, _) = struct_layout(s, f);
                    SizeAlign { size, align }
                } else {
                    SizeAlign { size: 8, align: 8 }
                }
            }
        },
    }
}

