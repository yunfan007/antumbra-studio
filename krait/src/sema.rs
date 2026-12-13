//! 语义层（规范 4、5、6、7、8、9 章里与类型有关的部分）。
//!
//! 这一层做四件事：名字解析、类型检查、可空收窄、重载解析。M1 的退出条件是
//! 第 18 章示例 `kc check` 零错，所以检查器对"还推不出来"的地方一律给 Error 型
//! 吞掉级联，而不是连报十条。

use crate::ast::*;
use crate::diag::{Diag, Sev};
use crate::gc::Policy;
use crate::ty::{int_literal_fits, parse_type_name, FloatW, IntW, Ty};
use std::collections::{HashMap, HashSet};

/// 函数签名。`qual` 是全限定名（`space.Kind.method`），重载按它分组。
#[derive(Clone, Debug)]
pub struct FnSig {
    pub qual: String,
    pub params: Vec<ParamSig>,
    pub ret: Ty,
    pub is_async: bool,
    pub is_static: bool,
    /// 6.7：跨 space 调用要求 pub
    pub is_pub: bool,
    pub type_params: usize,
    pub line: u32,
}

/// 形参签名：类型 + 有没有默认值 + 是否可变参数。默认值本身不进签名，只进调用检查。
#[derive(Clone, Debug)]
pub struct ParamSig {
    pub name: String,
    pub ty: Ty,
    pub has_default: bool,
    pub variadic: bool,
}

/// 一个 kind（类/结构/接口）的检查期信息：基类、字段、方法、构造、可见性。
///
/// 泛型只在这里留形参名，实例化时按实参替换字段与方法的类型——运行期擦除。
#[derive(Clone, Debug)]
pub struct KindInfo {
    pub qual: String,
    pub short: String,
    /// 4.4：泛型 kind 的形参名（空 = 非泛型）。运行期擦除，只在检查期用。
    pub type_params: Vec<String>,
    pub is_static: bool,
    pub is_abstract: bool,
    pub is_interface: bool,
    pub bases: Vec<String>,
    pub fields: HashMap<String, Ty>,
    /// 6.7：公开字段名单，不在这里的就是私有
    pub pub_fields: std::collections::HashSet<String>,
    pub methods: HashMap<String, Vec<FnSig>>,
    /// 声明这个 kind 的 space
    pub space: String,
    pub ctors: Vec<FnSig>,
    pub line: u32,
}

/// 全局符号环境：类型、函数、常量、外部空间、诊断。
///
/// 检查分两遍：先登记所有声明（前向引用不用特殊处理），再逐函数检查体。
/// `World` 是两遍之间唯一的共享状态。
pub struct World {
    /// 11.1：extern 声明的 space 名，当命名空间用
    pub extern_spaces: std::collections::HashSet<String>,
    /// 11.2：ssert sizeof(X) == N 登记的跨边界尺寸
    pub sizes: HashMap<String, u32>,
    pub kinds: HashMap<String, KindInfo>,
    /// 短名 → 全限定名（唯一时才收）
    pub short_kind: HashMap<String, String>,
    pub funcs: HashMap<String, Vec<FnSig>>,
    pub short_fn: HashMap<String, Vec<FnSig>>,
    pub consts: HashMap<String, Ty>,
    /// 5.4：模块级可变全局，名字（含全限定名）→ 声明类型
    pub globals: HashMap<String, Ty>,
    /// 4.5 类型别名：不产生新类型，只改名。
    pub aliases: HashMap<String, Ty>,
    /// 7.3：枚举名 → 变体表，给 match 的覆盖判定用
    pub enums: HashMap<String, Vec<String>>,
    /// 48：`type X = dll "…"` 的别名集合。只用于把 `X.f(...)` 报到 R-110。
    pub dll_aliases: std::collections::HashSet<String>,
}

impl World {
    fn new() -> World {
        let mut w = World {
            extern_spaces: std::collections::HashSet::new(),
            sizes: HashMap::new(),
            kinds: HashMap::new(),
            short_kind: HashMap::new(),
            funcs: HashMap::new(),
            short_fn: HashMap::new(),
            consts: HashMap::new(),
            globals: HashMap::new(),
            aliases: HashMap::new(),
            enums: HashMap::new(),
            dll_aliases: std::collections::HashSet::new(),
        };
        // 规范 8.2 的 Error 根与六个内建子类：它们不写在源码里，但要能被 new 与 catch。
        w.builtin_error("Error", "");
        for (n, base) in [
            ("OSError", "Error"),
            ("TimeoutError", "Error"),
            ("CancelError", "Error"),
            ("NullAssertError", "Error"),
            ("AssertError", "Error"),
            ("FormatError", "Error"),
        ] {
            w.builtin_error(n, base);
        }
        w
    }

    fn builtin_error(&mut self, name: &str, base: &str) {
        let mut fields = HashMap::new();
        if name == "Error" {
            fields.insert("message".to_string(), Ty::Str);
            fields.insert("causes".to_string(), Ty::List(Box::new(Ty::Unknown)));
            fields.insert("suppressed_count".to_string(), Ty::Int(IntW::W64));
        }
        if name == "OSError" {
            fields.insert("code".to_string(), Ty::Int(IntW::W64));
            fields.insert("path".to_string(), Ty::Str);
        }
        let mut methods = HashMap::new();
        {
            // 8.2：错误根上必须有 message() returns str（规范示例里写成方法调用）；
            // 内建子类一并带上，不然"抽象方法未实现"的检查会把内建类全报一遍。
            methods.insert(
                "message".to_string(),
                vec![FnSig {
                    qual: format!("{name}.message"),
                    params: Vec::new(),
                    ret: Ty::Str,
                    is_async: false,
                    is_static: false,
                    is_pub: true,
                    type_params: 0,
                    line: 0,
                }],
            );
        }
        // 内建类型：字段与方法对谁都可见，space 留空表示「不属于任何用户 space」
        let pub_fields: std::collections::HashSet<String> = fields.keys().cloned().collect();
        let k = KindInfo {
            qual: name.to_string(),
            short: name.to_string(),
            type_params: Vec::new(),
            is_static: false,
            is_abstract: name == "Error",
            is_interface: false,
            bases: if base.is_empty() {
                Vec::new()
            } else {
                vec![base.to_string()]
            },
            fields,
            pub_fields,
            methods,
            space: String::new(),
            ctors: Vec::new(),
            line: 0,
        };
        self.kinds.insert(name.to_string(), k);
        self.short_kind.insert(name.to_string(), name.to_string());
    }

    fn kind(&self, name: &str) -> Option<&KindInfo> {
        if let Some(k) = self.kinds.get(name) {
            return Some(k);
        }
        if let Some(q) = self.short_kind.get(name) {
            return self.kinds.get(q);
        }
        None
    }

    /// 把签名里的短类型名补成全限定名。
    ///
    /// 收集阶段是先登记 kind 再登记它的方法，所以"方法参数里写自己"这种
    /// 自引用（`def _walk(str root, Index idx)`）在那一刻还查不到短名，
    /// 会先落成裸 `Index`。等整个模块收完再统一规范化一遍，比较才不会
    /// 出现 `Probe.Index` 对 `Index` 的假不匹配。
    fn canon(&self, t: &Ty) -> Ty {
        match t {
            Ty::Named(n) => match self.short_kind.get(n) {
                Some(q) => Ty::Named(q.clone()),
                None => Ty::Named(n.clone()),
            },
            Ty::List(x) => Ty::List(Box::new(self.canon(x))),
            Ty::Dict(k, v) => Ty::Dict(Box::new(self.canon(k)), Box::new(self.canon(v))),
            Ty::Task(x) => Ty::Task(Box::new(self.canon(x))),
            Ty::Nullable(x) => Ty::Nullable(Box::new(self.canon(x))),
            Ty::Func(a, r) => Ty::Func(
                a.iter().map(|x| self.canon(x)).collect(),
                Box::new(self.canon(r)),
            ),
            other => other.clone(),
        }
    }

    fn canon_sig(s: &mut FnSig, w: &World) {
        for p in s.params.iter_mut() {
            p.ty = w.canon(&p.ty);
        }
        s.ret = w.canon(&s.ret);
    }

    /// 收集结束后跑一遍，把所有登记的签名都规范化。
    fn canon_all(&mut self) {
        let w = World {
            extern_spaces: self.extern_spaces.clone(),
            sizes: self.sizes.clone(),
            kinds: HashMap::new(),
            short_kind: self.short_kind.clone(),
            funcs: HashMap::new(),
            short_fn: HashMap::new(),
            consts: HashMap::new(),
            globals: HashMap::new(),
            aliases: self.aliases.clone(),
            enums: HashMap::new(),
            dll_aliases: self.dll_aliases.clone(),
        };
        for sigs in self.funcs.values_mut() {
            for s in sigs.iter_mut() {
                World::canon_sig(s, &w);
            }
        }
        for sigs in self.short_fn.values_mut() {
            for s in sigs.iter_mut() {
                World::canon_sig(s, &w);
            }
        }
        for k in self.kinds.values_mut() {
            for t in k.fields.values_mut() {
                *t = w.canon(t);
            }
            for sigs in k.methods.values_mut() {
                for s in sigs.iter_mut() {
                    World::canon_sig(s, &w);
                }
            }
        }
    }
}

/// 内建类型（规范 8.2 的根与六个子类，以及 12 章的 BCL 模块）。
fn builtin_kind(name: &str) -> Option<&'static str> {
    // 返回父类型名；None 表示不是内建类。
    Some(match name {
        "Error" => "",
        "OSError" => "Error",
        "TimeoutError" => "Error",
        "CancelError" => "Error",
        "NullAssertError" => "Error",
        "AssertError" => "Error",
        "FormatError" => "Error",
        _ => return None,
    })
}

/// 单函数检查器的上下文：当前 space、当前 kind、局部作用域栈、返回值类型。
pub struct Sem<'a> {
    pub file: String,
    pub src: &'a str,
    pub world: World,
    pub diags: Vec<Diag>,
    /// 这份源码是 Ecdysis 迁移产物（首行带标记）：动态槽按 B 级放行。
    ecdysis: bool,
    scopes: Vec<HashMap<String, Ty>>,
    /// 已经 `move` 走的局部变量（35 号条目 / `K-L301`）。只在函数体内有效：
    /// 移交是"这个名字从此不再指向那块值"，跨函数边界没有意义。
    moved: std::collections::HashSet<String>,
    narrow: Vec<HashMap<String, Ty>>,
    /// 声明的原始类型：流敏感收窄（4.3）之前的可空位，赋 null 时要看它
    declared: Vec<HashMap<String, Ty>>,
    cur_ret: Ty,
    cur_kind: Option<String>,
    /// 6.7：当前正在检查的 space（判「同 space 互见」用），空串表示模块根
    cur_space: String,
    in_catch: bool,
    /// 6.5：正在检查 deinit 体（析构里抛异常报 K-M020）
    in_deinit: bool,
    loop_depth: u32,
    /// 7.2：外层循环的标签栈，break/continue 带标签时按它查
    loop_labels: Vec<Option<String>>,
    /// 5.5 局部函数：名字 → (形参, 返回类型)
    local_fns: HashMap<String, (Vec<ParamSig>, Ty)>,
    /// 9.2：group 嵌套深度（裸 spawn 报 K-A021）
    group_depth: u32,
    /// 5.5：本块里已经按引用捕获的变量，之后再赋值报 K-T070
    ref_frozen: Vec<HashSet<String>>,
    /// 4.3：正在检查 `x?.m(...)` 的成员调用——接收者允许是 `T?`，
    /// 成员按 strip_null 后的 T 查，结果再包回可空。
    allow_null_recv: bool,
    /// 6.1：已经收下"带函数体"的签名（qual → 形参类型表），用来判 K-M001
    body_sigs: HashMap<String, Vec<Vec<Ty>>>,
    /// 4.4：当前正在检查的泛型 kind 的形参名。类型位置出现这些名字时按
    /// `Unknown` 放行——泛型是静态检查期的替换，运行期擦除。
    tp_scope: Vec<String>,
}

/// 检查一个模块：先收集声明，再逐函数检查函数体，最后返回环境与诊断。
///
/// 任何一步失败都只记诊断、不提前返回——用户要一次看到所有问题。
pub fn check(file: &str, src: &str, m: &Module) -> (World, Vec<Diag>) {
    let mut s = Sem::fresh(file, src);
    s.collect_module(m);
    s.world.canon_all();
    // 10.1：同一作用域内混用两套回收策略报 K-M030
    let top = match m.gc {
        crate::ast::Gc::ArcGc => Policy::ArcGc,
        crate::ast::Gc::Verdict => Policy::Verdict,
    };
    s.check_gc_mixing(&m.items, top);
    s.check_abstracts();
    s.check_module(m);
    s.check_doc_tags(m);
    (s.world, s.diags)
}

impl<'a> Sem<'a> {
    fn fresh(file: &str, src: &'a str) -> Sem<'a> {
        Sem {
            file: file.to_string(),
            src,
            world: World::new(),
            diags: Vec::new(),
            scopes: vec![HashMap::new()],
            moved: std::collections::HashSet::new(),
            narrow: vec![HashMap::new()],
            declared: vec![HashMap::new()],
            cur_ret: Ty::Void,
            cur_kind: None,
            cur_space: String::new(),
            in_catch: false,
            in_deinit: false,
            loop_depth: 0,
            loop_labels: Vec::new(),
            local_fns: HashMap::new(),
            group_depth: 0,
            ref_frozen: Vec::new(),
            allow_null_recv: false,
            body_sigs: HashMap::new(),
            tp_scope: Vec::new(),
            // Ecdysis 迁移产物在首行带标记：只有这类文件才允许“动态槽参与算术/落到具体类型”
            // （16.3 的 B 级）。手写 Krait 里 `Var → int` 仍旧报 K-T040，
            // 否则静态检查会被这一个宽松口子整片泡软。
            ecdysis: src
                .lines()
                .any(|l| l.trim() == "// ECDYSIS-MIGRATED"),
        }
    }
}

/// 16.2：把一个工程的多个源文件当成同一个模块检查。
///
/// 两遍走：先把所有文件的声明收进同一个 World（跨文件引用才解析得了），再逐文件
/// 检查体——每个文件查自己的体，`self.file` / `self.src` 就一直是它自己的，
/// 诊断里的文件名和 @doc 注释不会串到别的文件上。
pub fn check_project(files: &[(String, String, Module)]) -> (World, Vec<Diag>) {
    let mut s = match files.first() {
        Some((f, src, _)) => Sem::fresh(f, src.as_str()),
        None => Sem::fresh("", ""),
    };
    // 6.1：一个工程就是同一个模块——模块名与回收策略必须一致，不然生成的字节码
    // 只能挑一份，等于悄悄丢掉别的文件的声明。
    if let Some((_f, _s, first)) = files.first() {
        for (file, _src, m) in files.iter().skip(1) {
            if m.name != first.name {
                s.diags.push(Diag::new(
                    file,
                    1,
                    1,
                    "K-M002",
                    format!(
                        "工程里的 `module` 声明不一致：{} 写的是 `{}`，这一份写的是 `{}`",
                        files[0].0, first.name, m.name
                    ),
                ));
            }
            if m.gc != first.gc {
                s.diags.push(Diag::new(
                    file,
                    1,
                    1,
                    "K-M030",
                    "工程里的回收策略不一致：整个工程用同一个 gc，或者拆成两个工程".to_string(),
                ));
            }
        }
    }
    for (file, src, m) in files {
        s.file = file.clone();
        s.src = src.as_str();
        s.collect_module(m);
    }
    s.world.canon_all();
    for (_file, _src, m) in files {
        let top = match m.gc {
            crate::ast::Gc::ArcGc => Policy::ArcGc,
            crate::ast::Gc::Verdict => Policy::Verdict,
        };
        s.check_gc_mixing(&m.items, top);
    }
    s.check_abstracts();
    for (file, src, m) in files {
        s.file = file.clone();
        s.src = src.as_str();
        s.check_module(m);
        s.check_doc_tags(m);
    }
    (s.world, s.diags)
}

/// 5.4：把 `A.B.C` 这样的纯字段链还原成点分名；不是纯链就返回 None。
/// 用来查 space 级常量（`P.CA.LIMIT` 在语法上就是三层字段）。
fn dotted_path(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Ident(n) => Some(n.clone()),
        ExprKind::Field(o, f) if !f.starts_with("?.") => Some(format!("{}.{}", dotted_path(o)?, f)),
        _ => None,
    }
}

/// 5.5：块里被赋值的名字（含 `+=` 这类），用来判"按引用捕获"。
fn writes_in_block(b: &Block, out: &mut HashSet<String>) {
    for s in &b.stmts {
        writes_in_stmt(s, out);
    }
}

/// 5.5：语句里被赋值的名字（含 `+=` 这类），用来判"按引用捕获"。
fn writes_in_stmt(s: &Stmt, out: &mut HashSet<String>) {
    match s {
        Stmt::Assign { target, .. } => {
            if let ExprKind::Ident(n) = &target.kind {
                out.insert(n.clone());
            }
        }
        Stmt::If { then, els, .. } => {
            writes_in_block(then, out);
            if let Some(e) = els {
                writes_in_stmt(e, out);
            }
        }
        Stmt::While { body, .. } | Stmt::ForIn { body, .. } => writes_in_block(body, out),
        Stmt::ForClassic {
            init, body, step, ..
        } => {
            writes_in_stmt(init, out);
            writes_in_block(body, out);
            writes_in_stmt(step, out);
        }
        Stmt::Match { arms, .. } => {
            for (_, blk) in arms {
                writes_in_block(blk, out);
            }
        }
        Stmt::Try { body: blk, .. } => writes_in_block(blk, out),
        _ => {}
    }
}

/// 5.6：函数的声明行、参数名、是否 void，供文档标签核对用。
fn collect_decl_sigs(items: &[Item], out: &mut Vec<(u32, Vec<String>, bool)>) {
    fn push(f: &Func, out: &mut Vec<(u32, Vec<String>, bool)>) {
        let is_void = match &f.ret {
            None => true,
            Some(t) => {
                t.name == "void" || t.name == "Task" && t.args.iter().any(|a| a.name == "void")
            }
        };
        out.push((
            f.line,
            f.params.iter().map(|p| p.name.clone()).collect(),
            is_void,
        ));
    }
    for it in items {
        match it {
            Item::Space { items, .. } => collect_decl_sigs(items, out),
            Item::Kind { members, .. } | Item::Interface { members, .. } => {
                for m in members {
                    match m {
                        Member::Method(f) | Member::Ctor(f) | Member::Deinit(f) => push(f, out),
                        _ => {}
                    }
                }
            }
            Item::Func(f) => push(f, out),
            Item::Extern { funcs, .. } => {
                for f in funcs {
                    push(f, out);
                }
            }
            _ => {}
        }
    }
}

/// 把一行文档注释里的标签切出来：`@param x 说明 @throws OSError` → ["param x 说明", "throws OSError"]。
fn split_doc_tags(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    for part in text.split('@').skip(1) {
        if let Some(c) = cur.take() {
            out.push(c);
        }
        cur = Some(part.trim().to_string());
    }
    if let Some(c) = cur {
        out.push(c);
    }
    out
}

impl<'a> Sem<'a> {
    /// 这个名字是不是用户声明的类型（11.2 的结构体判定）
    fn knows_kind(&self, name: &str) -> bool {
        self.world.short_kind.contains_key(name) || self.world.kinds.contains_key(name)
    }

    /// 5.6：`///` 里的 `@param` / `@returns` / `@throws` 在编译期核对，写错报 K-T071。
    fn check_doc_tags(&mut self, m: &Module) {
        let lines: Vec<&str> = self.src.lines().collect();
        let mut decls: Vec<(u32, Vec<String>, bool)> = Vec::new();
        collect_decl_sigs(&m.items, &mut decls);
        for (line, params, is_void) in decls {
            let mut tags: Vec<(u32, String)> = Vec::new();
            let mut i = line.saturating_sub(1) as usize;
            while i > 0 {
                let prev = lines.get(i - 1).map(|s| s.trim()).unwrap_or("");
                match prev.strip_prefix("///") {
                    Some(rest) => {
                        tags.push((i as u32, rest.trim().to_string()));
                        i -= 1;
                    }
                    None => break,
                }
            }
            for (tline, text) in tags.into_iter().rev() {
                let col = lines
                    .get(tline as usize - 1)
                    .and_then(|s| s.find('@'))
                    .map(|c| c as u32 + 1)
                    .unwrap_or(1);
                for tag in split_doc_tags(&text) {
                    let mut it = tag.splitn(2, char::is_whitespace);
                    let key = it.next().unwrap_or("").to_string();
                    let rest = it.next().unwrap_or("").trim().to_string();
                    match key.as_str() {
                        "param" => {
                            let name = rest.split_whitespace().next().unwrap_or("");
                            if !name.is_empty() && !params.iter().any(|p| p == name) {
                                self.err(
                                    tline,
                                    col,
                                    "K-T071",
                                    format!(
                                        "文档 @param 写的 `{name}` 不在参数表里：签名只有 {}",
                                        params.join("、")
                                    ),
                                );
                            }
                        }
                        "returns" => {
                            if is_void {
                                self.err(
                                    tline,
                                    col,
                                    "K-T071",
                                    "文档 @returns 写在了返回 void 的函数上：去掉 @returns，或让函数返回值",
                                );
                            }
                        }
                        "throws" => {
                            let names: Vec<String> = rest
                                .split([',', '、'])
                                .filter_map(|part| part.split_whitespace().next())
                                .map(|s| s.to_string())
                                .collect();
                            for n in names {
                                if !self.is_error_name(&n) {
                                    self.err(
                                        tline,
                                        col,
                                        "K-T071",
                                        format!("文档 @throws 写的 `{n}` 不是 Error 子类：只能写 8.2 的错误类型"),
                                    );
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// 8.2：内建错误类 + 用户声明的、继承链能走到 Error 的类型。
    fn is_error_name(&self, name: &str) -> bool {
        const BUILTIN: [&str; 7] = [
            "Error",
            "OSError",
            "TimeoutError",
            "CancelError",
            "NullAssertError",
            "AssertError",
            "FormatError",
        ];
        let short = name.rsplit('.').next().unwrap_or(name);
        if BUILTIN.contains(&short) {
            return true;
        }
        let mut cur = short.to_string();
        for _ in 0..16 {
            let info = match self.world.kinds.get(&cur) {
                Some(i) => i,
                None => match self.world.short_kind.get(&cur) {
                    Some(q) => match self.world.kinds.get(q) {
                        Some(i) => i,
                        None => return false,
                    },
                    None => return false,
                },
            };
            let mut next = None;
            for b in info.bases.iter() {
                let bs = b.rsplit('.').next().unwrap_or(b).to_string();
                if BUILTIN.contains(&bs.as_str()) {
                    return true;
                }
                if self.world.kinds.contains_key(&bs) {
                    next = Some(bs);
                    break;
                }
            }
            match next {
                Some(n) => cur = n,
                None => return false,
            }
        }
        false
    }

    fn err(&mut self, line: u32, col: u32, code: &'static str, msg: impl Into<String>) {
        self.diags.push(Diag::new(&self.file, line, col, code, msg));
    }

    fn warn(&mut self, line: u32, col: u32, code: &'static str, msg: impl Into<String>) {
        let mut d = Diag::new(&self.file, line, col, code, msg);
        d.sev = Sev::Warn;
        self.diags.push(d);
    }

    // ------------------------------------------------------------ 收集

    fn collect_module(&mut self, m: &Module) {
        for it in &m.items {
            self.collect_item(it, "");
        }
    }

    /// 10.1：同一个 space（或模块根）里直接声明的类型若落成两种不同策略就报 K-M030。
    /// 允许的写法是把声明下放到 space / kind，让两套策略各自待在自己的作用域里。
    fn check_gc_mixing(&mut self, items: &[Item], inherited: Policy) {
        let mut seen: Option<(Policy, String)> = None;
        for it in items {
            match it {
                Item::Space {
                    items: sub_items,
                    gc,
                    ..
                } => {
                    let sub = match gc {
                        Some(Gc::ArcGc) => Policy::ArcGc,
                        Some(Gc::Verdict) => Policy::Verdict,
                        None => inherited,
                    };
                    self.check_gc_mixing(sub_items, sub);
                }
                Item::Kind { name, gc, line, .. } => {
                    let p = match gc {
                        Some(Gc::ArcGc) => Policy::ArcGc,
                        Some(Gc::Verdict) => Policy::Verdict,
                        None => inherited,
                    };
                    match &seen {
                        None => seen = Some((p, name.clone())),
                        Some((q, first)) if *q != p => {
                            let msg = format!(
                                "同一模块内混用两种回收策略：`{}` 与 `{}`；把声明下放到 space 或 kind",
                                first, name
                            );
                            self.err(*line, 1, "K-M030", msg);
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }

    fn collect_item(&mut self, it: &Item, space: &str) {
        match it {
            // 48：DLL 别名只承载地址，不引入任何类型或函数；作用域里留个名字，
            // 好让 `User32.MessageBoxW(...)` 这类写法报到 R-110 而不是"未知变量"。
            Item::DllAlias { name, .. } => {
                self.world.dll_aliases.insert(name.clone());
            }
            Item::SizeAssert { name, size, .. } => {
                self.world.sizes.insert(name.clone(), *size);
            }
            Item::Space { name, items, .. } => {
                let q = join(space, name);
                for i in items {
                    self.collect_item(i, &q);
                }
            }
            // 7.3：枚举落到 int（变体是编译期常量），并登记变体表给 match 的覆盖判定
            Item::Enum {
                name, variants, ..
            } => {
                let qual = join(space, name);
                self.world.aliases.insert(qual.clone(), Ty::Int(IntW::W64));
                self.world
                    .aliases
                    .entry(name.clone())
                    .or_insert(Ty::Int(IntW::W64));
                self.world.enums.insert(name.clone(), variants.clone());
                self.world.enums.insert(qual.clone(), variants.clone());
                for v in variants {
                    self.world
                        .consts
                        .insert(format!("{name}.{v}"), Ty::Int(IntW::W64));
                    self.world
                        .consts
                        .insert(format!("{qual}.{v}"), Ty::Int(IntW::W64));
                }
            }
            Item::Kind {
                name,
                type_params,
                is_static,
                is_abstract,
                bases,
                members,
                line,
                ..
            } => {
                let qual = join(space, name);
                let mut k = KindInfo {
                    qual: qual.clone(),
                    short: name.clone(),
                    type_params: type_params.clone(),
                    is_static: *is_static,
                    is_abstract: *is_abstract,
                    is_interface: false,
                    bases: bases.iter().map(|b| b.name.clone()).collect(),
                    fields: HashMap::new(),
                    pub_fields: std::collections::HashSet::new(),
                    methods: HashMap::new(),
                    space: space.to_string(),
                    ctors: Vec::new(),
                    line: *line,
                };
                self.tp_scope.extend(type_params.iter().cloned());
                for mb in members {
                    if *is_static {
                        if let Member::Field {
                            name: fname,
                            line: fl,
                            ..
                        } = mb
                        {
                            self.err(
                                *fl,
                                1,
                                "K-T083",
                                format!("static kind `{name}` 没有实例，字段 `{fname}` 无处安放"),
                            );
                            continue;
                        }
                    }
                    self.collect_member(mb, &qual, &mut k);
                }
                self.tp_scope
                    .truncate(self.tp_scope.len().saturating_sub(type_params.len()));
                self.insert_kind(k);
            }
            Item::Interface {
                name,
                bases,
                members,
                line,
            } => {
                let qual = join(space, name);
                let mut k = KindInfo {
                    qual: qual.clone(),
                    short: name.clone(),
                    type_params: Vec::new(),
                    is_static: false,
                    is_abstract: false,
                    is_interface: true,
                    bases: bases.iter().map(|b| b.name.clone()).collect(),
                    fields: HashMap::new(),
                    pub_fields: std::collections::HashSet::new(),
                    methods: HashMap::new(),
                    space: space.to_string(),
                    ctors: Vec::new(),
                    line: *line,
                };
                for mb in members {
                    self.collect_member(mb, &qual, &mut k);
                }
                self.insert_kind(k);
            }
            Item::Func(f) => {
                let sig = self.sig_of(f, space, join(space, &f.name));
                // 6.1 / K-M001：同一个 owner 里两份同名同签名的实现。
                // 一份声明 + 一份实现是合法的（6.4 的接口与 abstract），只比"都有体"的。
                if f.body.is_some() {
                    let params: Vec<Ty> = sig.params.iter().map(|p| p.ty.clone()).collect();
                    let seen = self.body_sigs.entry(sig.qual.clone()).or_default();
                    if seen.contains(&params) {
                        self.err(
                            f.line,
                            1,
                            "K-M001",
                            format!("`{}` 在同一个 space 里有两份同签名的实现：合并成一份，或者改名", f.name),
                        );
                        return;
                    }
                    seen.push(params);
                }
                self.world
                    .funcs
                    .entry(sig.qual.clone())
                    .or_default()
                    .push(sig.clone());
                self.world
                    .short_fn
                    .entry(f.name.clone())
                    .or_default()
                    .push(sig);
            }
            Item::Const { ty, name, .. } => {
                let t = self.ty_of(ty);
                self.world.consts.insert(join(space, name), t);
            }
            // 5.4：可变全局只登记名字与类型；初始化式在函数体那一趟按普通表达式查。
            Item::Global { ty, name, line, .. } => {
                let t = self.ty_of(ty);
                let q = join(space, name);
                if self.world.globals.contains_key(&q) {
                    self.err(
                        *line,
                        1,
                        "K-M001",
                        format!("全局 `{q}` 重复声明：全局名在同一个模块里必须唯一"),
                    );
                }
                self.world.globals.insert(q, t.clone());
                self.world
                    .globals
                    .entry(name.clone())
                    .or_insert_with(|| t.clone());
            }
            Item::TypeAlias { name, ty, .. } => {
                let t = self.ty_of(ty);
                // 别名只改名，不产生新类型（4.5）：全限定名与短名都登记，短名给本 space 用。
                self.world.aliases.insert(join(space, name), t.clone());
                self.world
                    .aliases
                    .entry(name.clone())
                    .or_insert_with(|| t.clone());
                self.world.consts.insert(join(space, name), t);
            }
            Item::Extern {
                funcs, space: sp, ..
            } => {
                self.world.extern_spaces.insert(sp.clone());
                for f in funcs {
                    // 11.2：跨边界不许写裸 int / uint，必须带位数
                    for p in &f.params {
                        if p.ty.name == "int" || p.ty.name == "uint" {
                            self.err(
                                p.line,
                                1,
                                "K-F010",
                                format!("extern 参数 `{}` 用了裸 {}", p.name, p.ty.name),
                            );
                        }
                        // 11.2：结构体跨边界必须写死尺寸断言
                        if self.knows_kind(&p.ty.name) && !self.world.sizes.contains_key(&p.ty.name)
                        {
                            self.err(
                                p.line,
                                1,
                                "K-F011",
                                format!(
                                    "`{}` 跨边界但没有 `assert sizeof({}) == N;`",
                                    p.ty.name, p.ty.name
                                ),
                            );
                        }
                    }
                    if let Some(r) = &f.ret {
                        if r.name == "int" || r.name == "uint" {
                            self.err(
                                f.line,
                                1,
                                "K-F010",
                                format!("extern 返回值用了裸 {}", r.name),
                            );
                        }
                    }
                    let qual = join(space, &join(sp, &f.name));
                    let sig = self.sig_of(f, sp, qual.clone());
                    self.world.funcs.entry(qual).or_default().push(sig);
                }
            }
        }
    }

    fn collect_member(&mut self, mb: &Member, owner: &str, k: &mut KindInfo) {
        match mb {
            Member::Field {
                ty, name, is_pub, ..
            } => {
                k.fields.insert(name.clone(), self.ty_of(ty));
                if *is_pub {
                    k.pub_fields.insert(name.clone());
                }
            }
            Member::Method(f) => {
                // 6.2：init 不是构造名，只有 `super.init(...)` 那个位置是特例。
                // 写成 def init(...) 会得到一个普通方法，new 不会调用它、字段保持零值，
                // 且不会有任何编译错误——所以这里主动提示，别让人对着空字段找半天。
                if f.name == "init" {
                    let short = owner.rsplit('.').next().unwrap_or(owner).to_string();
                    self.warn(
                        f.line,
                        1,
                        "K-T094",
                        format!(
                            "`{short}` 的构造要与类型同名（def {short}(...)），`init` 只是 super.init(...) 的特例，new 不会调用这个方法"
                        ),
                    );
                }
                let sig = self.sig_of(f, owner, join(owner, &f.name));
                k.methods.entry(f.name.clone()).or_default().push(sig);
            }
            Member::Ctor(f) => {
                let mut sig = self.sig_of(f, owner, join(owner, &f.name));
                sig.is_static = false;
                k.ctors.push(sig);
            }
            Member::Deinit(_) => {}
        }
    }

    fn insert_kind(&mut self, k: KindInfo) {
        // 6.1 / K-M001：同一个 owner 里同名类型定义两次——后一份会静默盖掉前一份，
        // 于是"改的那份没生效"成了最费时间的排查项。
        if self.world.kinds.contains_key(&k.qual) {
            self.err(
                k.line,
                1,
                "K-M001",
                format!("类型 `{}` 在同一个 space 里定义了两次：合成一个，或者改名", k.qual),
            );
            return;
        }
        self.world.kinds.insert(k.qual.clone(), k.clone());
        // 短名只在唯一时登记，避免跨 space 同名误命中
        if let Some(prev) = self.world.short_kind.get(&k.short).cloned() {
            if prev != k.qual {
                self.world.short_kind.remove(&k.short);
                return;
            }
        }
        self.world.short_kind.insert(k.short.clone(), k.qual);
    }

    fn sig_of(&mut self, f: &Func, _space: &str, qual: String) -> FnSig {
        let tps = f.type_params.clone();
        let params = f
            .params
            .iter()
            .map(|p| ParamSig {
                name: p.name.clone(),
                // 4.4 泛型参数在签名里按"待定"处理：调用处看到的是 Unknown，
                // 具体类型由实参在运行期带。
                ty: if mentions_tp(&p.ty, &tps) {
                    Ty::Unknown
                } else {
                    self.ty_of(&p.ty)
                },
                has_default: p.default.is_some(),
                variadic: p.variadic,
            })
            .collect();
        let ret = if f.is_async {
            let inner = f.ret.as_ref().map(|t| self.ty_of(t)).unwrap_or(Ty::Void);
            let inner = match f.ret.as_ref() {
                Some(t) if mentions_tp(t, &tps) => Ty::Unknown,
                _ => inner,
            };
            match inner {
                Ty::Task(_) => inner,
                t => Ty::Task(Box::new(t)),
            }
        } else {
            match f.ret.as_ref() {
                Some(t) if mentions_tp(t, &tps) => Ty::Unknown,
                Some(t) => self.ty_of(t),
                None => Ty::Void,
            }
        };
        FnSig {
            qual,
            params,
            ret,
            is_async: f.is_async,
            is_static: false,
            is_pub: f.is_pub,
            type_params: f.type_params.len(),
            line: f.line,
        }
    }

    /// 把语法树里的类型引用转成检查期类型，同时做泛型实参个数与未知类型的检查。
    pub fn ty_of(&self, t: &Type) -> Ty {
        // 4.4：泛型形参（`kind Box<T>` 里的 T）在 kind 体内按“待定”放行；
        // 具体类型由实例化处的实参决定，运行期擦除。
        if self.tp_scope.iter().any(|p| p == &t.name) {
            return Ty::Unknown;
        }
        let base = match parse_type_name(&t.name) {
            Some(b) => b,
            None => {
                if t.name == "list" && t.args.len() == 1 {
                    Ty::List(Box::new(self.ty_of(&t.args[0])))
                } else if t.name == "dict" && t.args.len() == 2 {
                    Ty::Dict(
                        Box::new(self.ty_of(&t.args[0])),
                        Box::new(self.ty_of(&t.args[1])),
                    )
                } else if t.name == "Task" && t.args.len() == 1 {
                    Ty::Task(Box::new(self.ty_of(&t.args[0])))
                } else if t.name == "delegate" {
                    // 11.4：delegate<def(参数…) returns 返回> 在解析时把返回类型放在最后
                    if !t.args.is_empty() {
                        let ret = self.ty_of(&t.args[t.args.len() - 1]);
                        let ps: Vec<Ty> = t.args[..t.args.len() - 1]
                            .iter()
                            .map(|a| self.ty_of(a))
                            .collect();
                        Ty::Func(ps, Box::new(ret))
                    } else {
                        Ty::Func(vec![], Box::new(Ty::Void))
                    }
                } else {
                    // 4.5：别名先展开（只改名，不产生新类型）
                    if let Some(a) = self.world.aliases.get(&t.name) {
                        a.clone()
                    } else {
                        // 用户类型：先按短名查，查不到也先记名字，后面按需报"未定义"。
                        match self.world.short_kind.get(&t.name) {
                            Some(q) => Ty::Named(q.clone()),
                            None => Ty::Named(t.name.clone()),
                        }
                    }
                }
            }
        };
        let mut ty = base;
        if t.nullable {
            ty = ty.nullable();
        }
        // 4.5 联合类型：A | B（最多四个成员）
        if !t.union.is_empty() {
            let mut ts = vec![ty];
            for u in &t.union {
                ts.push(self.ty_of(u));
            }
            ty = Ty::Union(ts);
        }
        ty
    }

    // ------------------------------------------------------------ 检查

    fn check_module(&mut self, m: &Module) {
        for it in &m.items {
            self.check_item(it);
        }
    }

    fn check_item(&mut self, it: &Item) {
        match it {
            Item::DllAlias { .. } => {}
            Item::SizeAssert { .. } => {}
            Item::Enum { .. } => {}
            Item::Space { name, items, .. } => {
                let next = join(&self.cur_space, name);
                let saved = std::mem::replace(&mut self.cur_space, next);
                for i in items {
                    self.check_item(i);
                }
                self.cur_space = saved;
            }
            Item::Kind {
                name,
                type_params,
                members,
                is_static,
                is_abstract,
                ..
            } => {
                let qual = self
                    .world
                    .short_kind
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| name.clone());
                self.cur_kind = Some(qual.clone());
                self.tp_scope.extend(type_params.iter().cloned());
                for mb in members {
                    match mb {
                        Member::Method(f) | Member::Ctor(f) => {
                            self.check_func(f, Some(&qual), *is_static);
                        }
                        Member::Deinit(f) => {
                            self.in_deinit = true;
                            self.check_func(f, Some(&qual), *is_static);
                            // 6.5：析构里别去碰自己刚关掉的句柄（K-M021）
                            self.check_deinit_closed(f);
                            self.in_deinit = false;
                        }
                        Member::Field {
                            init: Some(e),
                            name: fname,
                            line,
                            ..
                        } => {
                            let declared = self
                                .world
                                .kind(&qual)
                                .and_then(|k| k.fields.get(fname).cloned())
                                .unwrap_or(Ty::Unknown);
                            self.push_scope();
                            let got = self.check_expr(e, Some(&declared));
                            self.assignable(&declared, &got, *line, e.col, "字段初值");
                            self.pop_scope();
                        }
                        _ => {}
                    }
                }
                self.tp_scope
                    .truncate(self.tp_scope.len().saturating_sub(type_params.len()));
                let _ = is_abstract;
                self.cur_kind = None;
            }
            Item::Interface { members, .. } => {
                for mb in members {
                    if let Member::Method(f) = mb {
                        self.check_func(f, None, false);
                    }
                }
            }
            Item::Func(f) => {
                self.check_func(f, None, false);
            }
            Item::Const {
                ty, value, line, ..
            } => {
                let t = self.ty_of(ty);
                self.push_scope();
                let got = self.check_expr(value, Some(&t));
                self.assignable(&t, &got, *line, value.col, "常量初值");
                self.pop_scope();
            }
            Item::Global {
                ty, value, line, ..
            } => {
                let t = self.ty_of(ty);
                self.push_scope();
                let got = self.check_expr(value, Some(&t));
                self.assignable(&t, &got, *line, value.col, "全局初值");
                self.pop_scope();
            }
            Item::Extern { .. } | Item::TypeAlias { .. } => {}
        }
    }

    fn check_func(&mut self, f: &Func, owner: Option<&str>, is_static_kind: bool) {
        let some_body = match &f.body {
            Some(b) => b,
            None => return,
        };
        let ret = if f.is_async {
            let inner = match f.ret.as_ref() {
                Some(t) if mentions_tp(t, &f.type_params) => Ty::Unknown,
                _ => f.ret.as_ref().map(|t| self.ty_of(t)).unwrap_or(Ty::Void),
            };
            match inner {
                Ty::Task(_) => inner,
                t => Ty::Task(Box::new(t)),
            }
        } else {
            match f.ret.as_ref() {
                // 4.4 泛型返回类型在函数体里按"待定"处理
                Some(t) if mentions_tp(t, &f.type_params) => Ty::Unknown,
                Some(t) => self.ty_of(t),
                None => Ty::Void,
            }
        };
        self.cur_ret = ret;
        // 每个函数体是新的"移交账本"：`move` 的记账不跨函数。
        self.moved.clear();
        let _ = is_static_kind;
        self.push_scope();
        // 参数进作用域
        for p in &f.params {
            let t = if mentions_tp(&p.ty, &f.type_params) {
                Ty::Unknown
            } else {
                self.ty_of(&p.ty)
            };
            self.scopes.last_mut().unwrap().insert(p.name.clone(), t);
        }
        // 成员方法：self 与字段进作用域
        if let Some(owner) = owner {
            if let Some(k) = self.world.kind(owner).cloned() {
                let self_ty = Ty::Named(k.qual.clone());
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert("self".to_string(), self_ty);
                let fields = k.fields.clone();
                for (n, t) in fields {
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(format!("self.{n}"), t);
                }
            }
        }
        // 构造里 super.init 必须在第一条（K-T082）
        if owner.is_some()
            && f.name
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false)
        {
            if let Some(first) = some_body.stmts.first() {
                let ok = is_super_init(first);
                if !ok {
                    let has_any = some_body.stmts.iter().any(is_super_init);
                    if has_any {
                        let l = some_body.stmts[0].line_of();
                        self.err(l, 1, "K-T082", "super.init(...) 必须是子构造的第一条语句");
                    }
                }
            }
        }
        self.check_block(some_body);
        self.pop_scope();
        self.cur_ret = Ty::Void;
    }

    fn push_scope(&mut self) {
        self.scopes.push(HashMap::new());
        self.narrow.push(HashMap::new());
        self.declared.push(HashMap::new());
    }
    fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
            self.narrow.pop();
            self.declared.pop();
        }
    }
    fn declared_of(&self, n: &str) -> Option<Ty> {
        for s in self.declared.iter().rev() {
            if let Some(t) = s.get(n) {
                return Some(t.clone());
            }
        }
        None
    }
    fn lookup(&self, n: &str) -> Option<Ty> {
        for s in self.scopes.iter().rev() {
            if let Some(t) = s.get(n) {
                return Some(t.clone());
            }
        }
        if let Some(t) = self.world.consts.get(n) {
            return Some(t.clone());
        }
        // 5.4：可变全局
        if let Some(t) = self.world.globals.get(n) {
            return Some(t.clone());
        }
        for (k, v) in &self.world.globals {
            if k.ends_with(&format!(".{n}")) {
                return Some(v.clone());
            }
        }
        // 全限定常量
        for (k, v) in &self.world.consts {
            if k.ends_with(&format!(".{n}")) {
                return Some(v.clone());
            }
        }
        None
    }
    fn narrow_of(&self, n: &str) -> Option<Ty> {
        for s in self.narrow.iter().rev() {
            if let Some(t) = s.get(n) {
                return Some(t.clone());
            }
        }
        None
    }
    fn define(&mut self, n: &str, t: Ty) {
        // 重新声明等于"这个名字又指向新值了"，之前 move 走的记录作废。
        self.moved.remove(n);
        self.scopes
            .last_mut()
            .unwrap()
            .insert(n.to_string(), t.clone());
        self.declared.last_mut().unwrap().insert(n.to_string(), t);
    }

    /// 4.3 流敏感收窄用：就地改最内层可见的那个局部变量类型。
    fn local_type_mut(&mut self, n: &str) -> Option<&mut Ty> {
        for i in (0..self.scopes.len()).rev() {
            if self.scopes[i].contains_key(n) {
                return self.scopes[i].get_mut(n);
            }
        }
        None
    }

    fn check_block(&mut self, b: &Block) {
        self.push_scope();
        self.ref_frozen.push(HashSet::new());
        for s in &b.stmts {
            self.check_stmt(s);
        }
        self.ref_frozen.pop();
        self.pop_scope();
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Decl {
                ty,
                name,
                value,
                line,
            } => {
                let t = self.ty_of(ty);
                let got = self.check_expr(value, Some(&t));
                self.assignable(&t, &got, *line, value.col, "初值");
                // 4.3：声明成可空、初值非空的，就地按非空用；但"声明类型"仍记可空
                self.declared
                    .last_mut()
                    .unwrap()
                    .insert(name.clone(), t.clone());
                if t.is_nullable() && !got.is_nullable() && !matches!(got, Ty::Unknown | Ty::Error)
                {
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(name.clone(), got.strip_null());
                } else {
                    self.define(name, t);
                }
            }
            Stmt::Infer { name, value, .. } => {
                let got = self.check_expr(value, None);
                self.define(name, got.strip_null());
            }
            Stmt::VarDecl { name, value, line } => {
                let _ = self.check_expr(value, None);
                let _ = line;
                self.define(name, Ty::Var);
            }
            Stmt::Assign {
                target,
                op,
                value,
                line,
            } => {
                if let ExprKind::Ident(n) = &target.kind {
                    if self.ref_frozen.iter().any(|s| s.contains(n)) {
                        self.err(
                            *line,
                            1,
                            "K-T070",
                            format!("`{n}` 已被局部函数按引用捕获，之后不能再赋值：改成在参数里进出，或换一个新变量名"),
                        );
                    }
                }
                let lt = self.check_expr(target, None);
                // 4.2：`int? x; x = null;` 合法 —— 期望类型取声明时的可空位，别用收窄后的
                let want = match &target.kind {
                    ExprKind::Ident(n) => self.declared_of(n).unwrap_or_else(|| lt.clone()),
                    _ => lt.clone(),
                };
                let rt = self.check_expr(value, Some(&want));
                if op == "??=" {
                    // 4.3：`x ??= v` 只在 x 为空时赋值，所以右侧要能赋给左侧的非空形态，
                    // 左侧必须是可空类型。原先把 ??= 混进算术复合赋值里，连 int? 都报
                    // 「两侧都必须能算数」，等于把 2.6 表里列出来的运算符废掉了。
                    if !lt.is_nullable() {
                        self.err(
                            *line,
                            target.col,
                            "K-T031",
                            "`??=` 的左侧必须是可空类型（非空值永远不为空，写了也不会生效）",
                        );
                    } else {
                        self.assignable(&lt.strip_null(), &rt, *line, value.col, "??=");
                    }
                } else if op != "=" {
                    // 2.6：`+` 对 str 是拼接，所以 `+=` 也要能拼字符串
                    let str_concat = op == "+=" && matches!(lt, Ty::Str) && matches!(rt, Ty::Str);
                    // 动态槽同上：只在迁移产物里放行，类型交运行期判定
                    let dyn_ok = self.ecdysis && (matches!(lt, Ty::Var) || matches!(rt, Ty::Var));
                    if !str_concat && !dyn_ok && (!lt.is_numeric() || !rt.is_numeric()) {
                        self.err(*line, target.col, "K-T031", "复合赋值的两侧都必须能算数");
                    }
                } else {
                    self.assignable(&want, &rt, *line, value.col, "赋值");
                    // 4.3 流敏感：给可空局部变量赋了非空值之后，它在后续直到再赋 null 之前是非空的
                    if let ExprKind::Ident(n) = &target.kind {
                        if lt.is_nullable() && !rt.is_nullable() && !matches!(rt, Ty::Unknown) {
                            if let Some(t) = self.local_type_mut(n) {
                                *t = rt.strip_null();
                            }
                        } else if lt.is_nullable() && rt.is_nullable() {
                            if let Some(t) = self.local_type_mut(n) {
                                *t = lt.clone();
                            }
                        }
                    }
                }
            }
            Stmt::If {
                cond,
                then,
                els,
                line,
            } => {
                let ct = self.check_expr(cond, Some(&Ty::Bool));
                if !ct.is_error() && ct != Ty::Bool {
                    self.err(*line, cond.col, "K-T090", "条件必须是 bool");
                }
                let narrow = self.narrow_from(cond, true);
                self.push_scope();
                for (n, t) in narrow {
                    self.narrow.last_mut().unwrap().insert(n, t);
                }
                self.check_block_inner(then);
                self.pop_scope();
                if let Some(e) = els {
                    // else 分支收窄：if x == null 的 else 里 x 非空
                    let narrow = self.narrow_from(cond, false);
                    self.push_scope();
                    for (n, t) in narrow {
                        self.narrow.last_mut().unwrap().insert(n, t);
                    }
                    self.check_stmt(e);
                    self.pop_scope();
                } else if exits(then) {
                    // if x == null { return; } 之后，x 非空
                    let narrow = self.narrow_from(cond, false);
                    for (n, t) in narrow {
                        self.narrow.last_mut().unwrap().insert(n, t);
                    }
                }
            }
            Stmt::While {
                cond,
                body,
                label,
                line,
            } => {
                let ct = self.check_expr(cond, Some(&Ty::Bool));
                if !ct.is_error() && ct != Ty::Bool {
                    self.err(*line, cond.col, "K-T090", "条件必须是 bool");
                }
                self.loop_depth += 1;
                self.loop_labels.push(label.clone());
                self.check_block(body);
                self.loop_labels.pop();
                self.loop_depth -= 1;
            }
            Stmt::ForClassic {
                init,
                cond,
                step,
                body,
                label,
                line,
            } => {
                self.push_scope();
                self.check_stmt(init);
                let ct = self.check_expr(cond, Some(&Ty::Bool));
                if !ct.is_error() && ct != Ty::Bool {
                    self.err(*line, cond.col, "K-T090", "条件必须是 bool");
                }
                self.check_stmt(step);
                self.loop_depth += 1;
                self.loop_labels.push(label.clone());
                self.check_block(body);
                self.loop_labels.pop();
                self.loop_depth -= 1;
                self.pop_scope();
            }
            Stmt::ForIn {
                pat,
                iter,
                body,
                label,
                ..
            } => {
                let it = self.check_expr(iter, None).strip_null();
                self.push_scope();
                match pat {
                    Pattern::Name(n) => {
                        let elem = match &it {
                            Ty::List(t) => (**t).clone(),
                            Ty::Dict(k, _) => (**k).clone(),
                            Ty::Str => Ty::Str,
                            Ty::Bytes => Ty::Int(IntW::W8),
                            Ty::Error | Ty::Unknown => Ty::Error,
                            other => {
                                self.err(
                                    iter.line,
                                    iter.col,
                                    "K-T031",
                                    format!("{} 不能直接 for-in 迭代", other.name()),
                                );
                                Ty::Error
                            }
                        };
                        self.define(n, elem);
                    }
                    Pattern::Tuple(ps) => {
                        // dict 解构成 (k, v)
                        if let Ty::Dict(k, v) = &it {
                            if ps.len() == 2 {
                                if let Pattern::Name(n) = &ps[0] {
                                    self.define(n, (**k).clone());
                                }
                                if let Pattern::Name(n) = &ps[1] {
                                    self.define(n, (**v).clone());
                                }
                            }
                        }
                        // 7.2：list 的元组解构按元素下标取——(i, e) 是下标与元素
                        if let Ty::List(t) = &it {
                            if ps.len() == 2 {
                                if let Pattern::Name(n) = &ps[0] {
                                    self.define(n, Ty::Int(IntW::W64));
                                }
                                if let Pattern::Name(n) = &ps[1] {
                                    self.define(n, (**t).clone());
                                }
                            }
                        }
                    }
                    _ => {}
                }
                self.loop_depth += 1;
                self.loop_labels.push(label.clone());
                self.check_block(body);
                self.loop_labels.pop();
                self.loop_depth -= 1;
                self.pop_scope();
            }
            Stmt::Match {
                subject,
                arms,
                has_else,
                line,
            } => {
                let st = self.check_expr(subject, None);
                for (pats, b) in arms {
                    self.push_scope();
                    for p in pats {
                        if let Pattern::Lit(e) = p {
                            let pt = self.check_expr(e, Some(&st));
                            if !pt.is_error() && !st.is_error() && pt != st {
                                self.err(
                                    e.line,
                                    e.col,
                                    "K-T031",
                                    "match 分支的字面量与主体类型不同",
                                );
                            }
                        } else if let Pattern::Range(a, b2) = p {
                            let _ = self.check_expr(a, Some(&st));
                            let _ = self.check_expr(b2, Some(&st));
                        }
                    }
                    self.check_block_inner(b);
                    self.pop_scope();
                }
                if !has_else {
                    // 7.3：判据是「有 else」或「枚举成员全覆盖」。后者只认
                    // 形如 `Color.Red` 的常量模式，且所有模式必须落在同一个枚举上。
                    let mut enum_name: Option<String> = None;
                    let mut covered: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    let mut only_enum = true;
                    for (pats, _) in arms {
                        for p in pats {
                            match p {
                                Pattern::Lit(e) => match dotted_path(e) {
                                    Some(path) => match path.rsplit_once('.') {
                                        Some((en, v)) if self.world.enums.contains_key(en) => {
                                            if enum_name.is_none() {
                                                enum_name = Some(en.to_string());
                                            }
                                            if enum_name.as_deref() != Some(en) {
                                                only_enum = false;
                                            }
                                            covered.insert(format!("{en}.{v}"));
                                        }
                                        _ => only_enum = false,
                                    },
                                    None => only_enum = false,
                                },
                                _ => only_enum = false,
                            }
                        }
                    }
                    let complete = match &enum_name {
                        Some(en) if only_enum => {
                            let qual = en.clone();
                            match self.world.enums.get(&qual) {
                                Some(vs) => vs
                                    .iter()
                                    .all(|v| covered.contains(&format!("{qual}.{v}"))),
                                None => false,
                            }
                        }
                        _ => false,
                    };
                    if !complete {
                        self.err(
                            *line,
                            1,
                            "K-T091",
                            "match 必须写 else，或把枚举成员写全（7.3）",
                        );
                    }
                }
            }
            Stmt::Try {
                body,
                catches,
                finally,
                ..
            } => {
                self.check_block(body);
                for (ty, name, b) in catches {
                    let ct = self.ty_of(ty);
                    if !self.is_error_type(&ct) {
                        self.err(
                            *ty.line_ref(),
                            1,
                            "K-T031",
                            format!("{} 不是 Error 的子类", ct.name()),
                        );
                    }
                    self.push_scope();
                    self.define(name, ct);
                    let was = self.in_catch;
                    self.in_catch = true;
                    self.check_block_inner(b);
                    self.in_catch = was;
                    self.pop_scope();
                }
                if let Some(f) = finally {
                    self.check_block(f);
                }
            }
            Stmt::Throw(e, line) => {
                // 6.5 / K-M020：析构里抛异常会把释放路径变成炸弹
                if self.in_deinit {
                    self.err(
                        *line,
                        1,
                        "K-M020",
                        "deinit 里不要抛异常：移到普通方法，或吞掉记日志",
                    );
                }
                match e {
                    Some(e) => {
                        let t = self.check_expr(e, None);
                        if !t.is_error() && !self.is_error_type(&t) {
                            self.err(*line, e.col, "K-T031", "throw 的必须是 Error 子类实例");
                        }
                    }
                    None => {
                        if !self.in_catch {
                            self.err(*line, 1, "K-S101", "`throw;` 只能写在 catch 块里重抛");
                        }
                    }
                }
            }
            Stmt::Return(e, line) => {
                let want = self.cur_ret.clone();
                match e {
                    Some(e) => {
                        let inner = match &want {
                            Ty::Task(t) => (**t).clone(),
                            other => other.clone(),
                        };
                        if inner == Ty::Void {
                            self.err(
                                *line,
                                e.col,
                                "K-T031",
                                "这个函数声明为 returns void，不能返回值",
                            );
                        }
                        let got = self.check_expr(e, Some(&inner.strip_null()));
                        if inner != Ty::Void {
                            self.assignable(&inner, &got, *line, e.col, "返回值");
                        }
                    }
                    None => {
                        let inner = match &want {
                            Ty::Task(t) => (**t).clone(),
                            other => other.clone(),
                        };
                        if inner != Ty::Void && !inner.is_error() {
                            self.err(
                                *line,
                                1,
                                "K-T031",
                                format!("这个函数要返回 {}，不能空 return", inner.name()),
                            );
                        }
                    }
                }
            }
            Stmt::Break(label, line) | Stmt::Continue(label, line) => {
                if self.loop_depth == 0 {
                    self.err(*line, 1, "K-S101", "break/continue 只能在循环里");
                } else if let Some(name) = label {
                    // 7.2：标签必须能找到同名循环，找不到就报，不做"默默当无标签"
                    if !self
                        .loop_labels
                        .iter()
                        .any(|l| l.as_deref() == Some(name.as_str()))
                    {
                        self.err(*line, 1, "K-S071", format!("标签 {name} 找不到同名循环"));
                    }
                }
            }
            Stmt::Expr(e) => {
                self.check_expr(e, None);
            }
            Stmt::With {
                kind,
                expr,
                body,
                line,
            } => {
                match kind.as_str() {
                    // 9.3：`with cancel(c)` 声明一个取消源
                    "cancel" => {
                        if let ExprKind::Ident(n) = &expr.kind {
                            self.define(n, Ty::Handle);
                        } else {
                            self.err(
                                *line,
                                expr.col,
                                "K-S101",
                                "`with cancel(名字)` 里要写一个变量名",
                            );
                        }
                    }
                    // 9.4：超时只接受带单位的时间字面量，且必须为正
                    "timeout" => match &expr.kind {
                        ExprKind::Duration(s) => {
                            let ms: i64 = s.parse().unwrap_or(0);
                            if ms <= 0 {
                                self.err(*line, expr.col, "K-A030", "timeout 不接受 0 与负数");
                            }
                        }
                        ExprKind::Int(_) => {
                            self.err(*line, expr.col, "K-A031", "时间要带单位：200ms / 3s / 2m");
                        }
                        _ => {
                            let t = self.check_expr(expr, None);
                            if !t.is_error() && t != Ty::Int(IntW::W64) && t != Ty::Unknown {
                                self.err(*line, expr.col, "K-A030", "timeout 要一个毫秒数");
                            }
                        }
                    },
                    _ => {
                        let _ = self.check_expr(expr, None);
                    }
                }
                self.check_block(body);
            }
            Stmt::LocalFunc(f) => {
                // 5.5：局部函数能看见外层变量（捕获默认按值，运行期由代码生成固定下来）
                let params: Vec<ParamSig> = f
                    .params
                    .iter()
                    .map(|p| ParamSig {
                        name: p.name.clone(),
                        ty: if mentions_tp(&p.ty, &f.type_params) {
                            Ty::Unknown
                        } else {
                            self.ty_of(&p.ty)
                        },
                        has_default: p.default.is_some(),
                        variadic: p.variadic,
                    })
                    .collect();
                let ret = match f.ret.as_ref() {
                    Some(t) if mentions_tp(t, &f.type_params) => Ty::Unknown,
                    Some(t) => self.ty_of(t),
                    None => Ty::Void,
                };
                self.local_fns
                    .insert(f.name.clone(), (params.clone(), ret.clone()));
                let saved = std::mem::replace(&mut self.cur_ret, ret);
                self.push_scope();
                for p in &params {
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(p.name.clone(), p.ty.clone());
                }
                if let Some(b) = &f.body {
                    self.check_block_inner(b);
                }
                self.pop_scope();
                self.cur_ret = saved;
                // 5.5 / K-T070：函数体里写了外层变量 ⇒ 这个变量按引用捕获，
                // 之后它在外层再被赋值就会与闭包看到的盒子脱节
                if let Some(b) = &f.body {
                    let mut w = HashSet::new();
                    writes_in_block(b, &mut w);
                    if let Some(top) = self.ref_frozen.last_mut() {
                        for n in w {
                            if f.params.iter().all(|p| p.name != n) {
                                top.insert(n);
                            }
                        }
                    }
                }
            }
            Stmt::Group(b, _) => {
                self.group_depth += 1;
                self.check_block(b);
                self.group_depth -= 1;
            }
            // 3.5：裸块只开一层作用域，不引入并发组
            Stmt::Block(b, _) => self.check_block(b),
            Stmt::Assert {
                cond, msg, line, ..
            } => {
                let ct = self.check_expr(cond, Some(&Ty::Bool));
                if !ct.is_error() && ct != Ty::Bool {
                    self.err(*line, cond.col, "K-T090", "assert 的条件必须是 bool");
                }
                if let Some(m) = msg {
                    let mt = self.check_expr(m, Some(&Ty::Str));
                    if !mt.is_error() && mt != Ty::Str {
                        self.err(m.line, m.col, "K-T031", "assert 的说明文字必须是 str");
                    }
                }
            }
        }
    }

    fn check_block_inner(&mut self, b: &Block) {
        for s in &b.stmts {
            self.check_stmt(s);
        }
    }

    /// 从条件里推出收窄表：`x != null` / `x is T`。
    fn narrow_from(&mut self, cond: &Expr, when_true: bool) -> HashMap<String, Ty> {
        let mut out = HashMap::new();
        match &cond.kind {
            ExprKind::Binary(op, l, r) => {
                if let Some((name, other_null)) = eq_null(l, r) {
                    let positive = match (*op, when_true) {
                        ("!=", true) | ("==", false) => !other_null,
                        _ => other_null,
                    };
                    if positive {
                        if let Some(declared) = self.lookup(&name) {
                            out.insert(name, declared.strip_null());
                        }
                    }
                }
            }
            ExprKind::Is(inner, ty) => {
                if let ExprKind::Ident(n) = &inner.kind {
                    if when_true {
                        out.insert(n.clone(), self.ty_of(ty));
                    } else if let Some(Ty::Union(ts)) = self.lookup(n) {
                        // 4.5：`is` 的 else 分支里去掉测过的成员，剩一个就收窄到它
                        let tested = self.ty_of(ty);
                        let rest: Vec<Ty> = ts.into_iter().filter(|t| *t != tested).collect();
                        if rest.len() == 1 {
                            out.insert(n.clone(), rest[0].clone());
                        }
                    }
                }
            }
            ExprKind::NotNull(inner) => {
                if when_true {
                    if let ExprKind::Ident(n) = &inner.kind {
                        if let Some(d) = self.lookup(n) {
                            out.insert(n.clone(), d.strip_null());
                        }
                    }
                }
            }
            ExprKind::Unary("!", inner) => {
                return self.narrow_from(inner, !when_true);
            }
            _ => {}
        }
        out
    }

    fn is_error_type(&self, t: &Ty) -> bool {
        if t.is_error() {
            return true;
        }
        match t {
            Ty::Named(n) => {
                let mut cur = n.clone();
                let mut guard = 0;
                loop {
                    if cur == "Error" || builtin_kind(&short(&cur)).is_some() {
                        return cur == "Error"
                            || builtin_kind(&short(&cur)).unwrap_or("") == "Error";
                    }
                    match self.world.kind(&cur) {
                        Some(k) if !k.bases.is_empty() => {
                            cur = k.bases[0].clone();
                        }
                        _ => return false,
                    }
                    guard += 1;
                    if guard > 16 {
                        return false;
                    }
                }
            }
            _ => false,
        }
    }

    // ------------------------------------------------------------ 表达式

    fn check_expr(&mut self, e: &Expr, expected: Option<&Ty>) -> Ty {
        let (t, _lit) = self.expr(e, expected);
        t
    }

    fn expr(&mut self, e: &Expr, expected: Option<&Ty>) -> (Ty, Option<i128>) {
        match &e.kind {
            // 4.2：字符字面量只有 char 一种类型，不参与整数的宽度推导
            ExprKind::Char(_) => {
                if let Some(want) = expected {
                    if !want.is_error() && want.strip_null() != Ty::Char {
                        self.err(
                            e.line,
                            e.col,
                            "K-T031",
                            format!("字符字面量是 char，不能当 {} 用", want.name()),
                        );
                    }
                }
                (Ty::Char, None)
            }
            ExprKind::Int(s) => {
                let v = parse_int(s);
                match expected {
                    Some(Ty::Int(w)) => {
                        if let Some(v) = v {
                            if !int_literal_fits(v, *w, true) {
                                self.err(
                                    e.line,
                                    e.col,
                                    "K-T030",
                                    format!("{:?} 放不进 int{}", v, w.bits()),
                                );
                            }
                        }
                        (Ty::Int(*w), v)
                    }
                    Some(Ty::UInt(w)) => {
                        if let Some(v) = v {
                            if !int_literal_fits(v, *w, false) {
                                self.err(
                                    e.line,
                                    e.col,
                                    "K-T030",
                                    format!("{:?} 放不进 uint{}", v, w.bits()),
                                );
                            }
                        }
                        (Ty::UInt(*w), v)
                    }
                    Some(Ty::Float(fw)) => (Ty::Float(*fw), v),
                    Some(Ty::Decimal) => (Ty::Decimal, v),
                    _ => (Ty::Int(IntW::W64), v),
                }
            }
            ExprKind::Float(s) => {
                let fw = match expected {
                    Some(Ty::Float(f)) => *f,
                    _ => FloatW::F64,
                };
                let _ = s;
                (Ty::Float(fw), None)
            }
            ExprKind::Dec(_) => (Ty::Decimal, None),
            ExprKind::Duration(_) => (Ty::Int(IntW::W64), None),
            ExprKind::Str(_, interp) => {
                if *interp {
                    // 插值里的表达式 M1 不展开，M2 再解析；这里只保证类型是 str。
                }
                (Ty::Str, None)
            }
            ExprKind::Bytes(_) => (Ty::Bytes, None),
            ExprKind::Bool(_) => (Ty::Bool, None),
            ExprKind::Null => match expected {
                Some(t) if t.is_nullable() || t.is_error() || *t == Ty::Var => (t.clone(), None),
                Some(t) => {
                    self.err(
                        e.line,
                        e.col,
                        "K-T010",
                        format!("null 不能赋给非可空类型 {}", t.name()),
                    );
                    (t.clone(), None)
                }
                None => (Ty::Nullable(Box::new(Ty::Unknown)), None),
            },
            ExprKind::Ident(n) => {
                // 35 号条目：`move` 走的名字不能再读。运行期没有额外动作——
                // 值还是那块值，只是这个名字在静态层面不再被承认。
                if self.moved.contains(n.as_str()) {
                    self.err(
                        e.line,
                        e.col,
                        "K-L301",
                        format!("`{n}` 已经 move 走了，这里读的是移交后的空壳：改成用接收方，或提前 Clone 一份"),
                    );
                    return (Ty::Error, None);
                }
                // 5.5：`&name` 表示按引用捕获/读取外层变量
                if let Some(r) = n.strip_prefix('&') {
                    if let Some(t) = self.lookup(r) {
                        return (t, None);
                    }
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!("按引用捕获的 `{r}` 不在作用域里"),
                    );
                    return (Ty::Error, None);
                }
                if let Some(t) = self.narrow_of(n) {
                    return (t, None);
                }
                if let Some(t) = self.lookup(n) {
                    return (t, None);
                }

                if let Some(sigs) = self.world.short_fn.get(n) {
                    // 11.4：把函数当值传时用真实签名，回调类型才比对得上
                    if let Some(s) = sigs.first() {
                        let ps: Vec<Ty> = s.params.iter().map(|p| p.ty.clone()).collect();
                        return (Ty::Func(ps, Box::new(s.ret.clone())), None);
                    }
                    return (Ty::Func(vec![], Box::new(Ty::Unknown)), None);
                }
                // 5.5 局部函数当函数值用
                if let Some((ps, ret)) = self.local_fns.get(n) {
                    let args: Vec<Ty> = ps.iter().map(|p| p.ty.clone()).collect();
                    return (Ty::Func(args, Box::new(ret.clone())), None);
                }
                // 11.1：extern space 名当命名空间用（`Kernel32.GetTickCount()`）
                if self.world.extern_spaces.contains(n) {
                    return (Ty::Named(format!("@{n}")), None);
                }
                // BCL 的 static kind 名（如 Fs）当命名空间用
                if is_bcl_space(n) {
                    return (Ty::Named(format!("@{n}")), None);
                }
                // 用户写的 static kind 同样当命名空间：`Util.twice(21)`
                if let Some(k) = self.world.kind(n) {
                    if k.is_static {
                        let q = k.qual.clone();
                        return (Ty::Named(format!("@{q}")), None);
                    }
                }
                // 名字其实是个类型：这是 `P.s()` 这种"拿类型当实例"的典型错法。
                // 说清楚该怎么改，比只报"未定义的名字"有用得多。
                if self.world.kind(n).is_some() {
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!(
                            "`{n}` 是类型名，不能当值用：实例方法要接实例（先 `{n} x = {n}()`），无接收者方法写成 `static kind`（6.3）"
                        ),                    );
                    return (Ty::Error, None);
                }
                // 48：DLL 别名只是地址。`User32.MessageBoxW(...)` 与把别名当值用
                // 都要报 R-110，并直接给出该写的那一行 import。
                if self.world.dll_aliases.contains(n) {
                    self.err(
                        e.line,
                        e.col,
                        "K-R110",
                        format!(
                            "`{n}` 是 DLL 地址别名，不含任何函数成员：改成 `import 函数名 from {n} (参数类型 参数名) returns 返回类型;`，再直接写函数名调用"
                        ),
                    );
                    return (Ty::Error, None);
                }
                self.err(e.line, e.col, "K-T031", format!("未定义的名字 `{n}`"));
                (Ty::Error, None)
            }
            ExprKind::SelfRef => match self.lookup("self") {
                Some(t) => (t, None),
                None => (Ty::Error, None),
            },
            ExprKind::SuperRef => (Ty::Unknown, None),
            ExprKind::New(name, args) => {
                let k = self.world.kind(name).cloned();
                match k {
                    Some(k) => {
                        if k.is_static {
                            self.err(
                                e.line,
                                e.col,
                                "K-T080",
                                format!("`{}` 是 static kind，不能用 new", k.short),
                            );
                            return (Ty::Error, None);
                        }
                        if k.is_interface {
                            self.err(e.line, e.col, "K-T031", "接口不能实例化");
                            return (Ty::Error, None);
                        }
                        let ctor = k.ctors.clone();
                        if let Some(c) = ctor.first() {
                            // 6.7：构造器也是成员，跨 space 要求 pub
                            let (sp, short_k, is_pub) =
                                (k.space.clone(), k.short.clone(), c.is_pub);
                            self.visible(
                                &sp,
                                &short_k,
                                &format!("{short_k}()"),
                                is_pub,
                                (e.line, e.col),
                                "构造器",
                            );
                            self.check_args(
                                &c.params,
                                args,
                                &format!("{}.{}", k.short, k.short),
                                e,
                            );
                        } else {
                            // 8.2：内建错误不写构造器，实参口径固定——OSError 是 (code, path)，
                            // 其余是 (message)。写错个数不静默丢弃，直接报 K-T093。
                            let want = match k.short.as_str() {
                                "OSError" => Some(2usize),
                                "Error" | "TimeoutError" | "CancelError" | "NullAssertError"
                                | "AssertError" | "FormatError" => Some(1usize),
                                _ => None,
                            };
                            if let Some(n) = want {
                                if args.len() != n {
                                    self.err(
                                        e.line,
                                        e.col,
                                        "K-T093",
                                        format!(
                                            "`{}` 的构造要 {} 个实参，这里写了 {}",
                                            k.short,
                                            n,
                                            args.len()
                                        ),
                                    );
                                }
                                for (i, a) in args.iter().enumerate() {
                                    let slot = if k.short == "OSError" {
                                        match i {
                                            0 => Some(Ty::Int(IntW::W64)),
                                            1 => Some(Ty::Str),
                                            _ => None,
                                        }
                                    } else if i == 0 {
                                        Some(Ty::Str)
                                    } else {
                                        None
                                    };
                                    match slot {
                                        Some(t) => {
                                            self.check_expr(a, Some(&t));
                                        }
                                        None => {
                                            self.check_expr(a, None);
                                        }
                                    }
                                }
                            } else {
                                for a in args {
                                    self.check_expr(a, None);
                                }
                            }
                        }
                        let mut t = Ty::Named(k.qual.clone());
                        t = t.strip_null();
                        (t, None)
                    }
                    None => {
                        for a in args {
                            self.check_expr(a, None);
                        }
                        self.err(e.line, e.col, "K-T031", format!("未定义的类型 `{name}`"));
                        (Ty::Error, None)
                    }
                }
            }
            ExprKind::Call(callee, args) => self.check_call(callee, args, e, expected),
            ExprKind::Field(obj, name) => {
                // 命名实参 name: value 在语法层记成 `@named:name` 的字段，这里直接取里面的值
                if name.starts_with("@named:") {
                    return self.expr(obj, None);
                }
                // 5.4：`A.MAX` / `A.B.MAX` 这种限定名引用 space 级常量，按点分名查表
                if let Some(path) = dotted_path(e) {
                    if let Some(t) = self.world.consts.get(&path).cloned() {
                        return (t, None);
                    }
                }
                // static kind 只是命名空间：`Util.twice(21)` 可以，`Util.count` 不行
                if let ExprKind::Ident(s) = &obj.kind {
                    if let Some(k) = self.world.kind(s) {
                        if k.is_static {
                            self.err(
                                e.line,
                                e.col,
                                "K-T083",
                                format!(
                                    "`{}` 是 static kind，只能写 `{}.方法()`，不能取字段",
                                    k.short, k.short
                                ),
                            );
                            return (Ty::Error, None);
                        }
                    }
                }
                let (t, _) = self.expr(obj, None);
                // 4.3：`x?.f` —— 可空接收者合法，结果是可空的
                if let Some(rest) = name.strip_prefix("?.") {
                    return (self.field_ty(&t.strip_null(), rest, e).nullable(), None);
                }
                if t.is_nullable() {
                    self.err(
                        e.line,
                        e.col,
                        "K-T011",
                        format!("`{}` 可能为 null，先判空或用 ?.", t.name()),
                    );
                    return (Ty::Error, None);
                }
                (self.field_ty(&t, name, e), None)
            }
            ExprKind::Index(obj, idx) => {
                let (t, _) = self.expr(obj, None).clone_pair();
                let (it, _) = self.expr(idx, None);
                let _ = it;
                let base = t.strip_null();
                match &base {
                    Ty::List(elem) => ((**elem).clone(), None),
                    Ty::Dict(_, v) => ((**v).clone(), None),
                    // 取下标得到的是一个"长度 1 的 str"，不是 char：
                    // 运行时 index_get 给的就是 V::Str，标成 char 会让
                    // `s[i] == "0"` 在类型层就报错，写起来只能到处 as 转换。
                    Ty::Str => (Ty::Str, None),
                    Ty::Bytes => (Ty::Int(IntW::W8), None),
                    Ty::Error | Ty::Unknown => (Ty::Error, None),
                    other => {
                        self.err(
                            e.line,
                            e.col,
                            "K-T031",
                            format!("{} 不能下标访问", other.name()),
                        );
                        (Ty::Error, None)
                    }
                }
            }
            ExprKind::Unary(op, inner) => match *op {
                "!" => {
                    let (t, _) = self.expr(inner, Some(&Ty::Bool));
                    if !t.is_error() && t != Ty::Bool {
                        self.err(e.line, e.col, "K-T031", "`!` 只能作用于 bool");
                    }
                    (Ty::Bool, None)
                }
                "-" => {
                    // 负号直接贴在整数字面量上时，按“整个负数”判范围：
                    // `int8 x = -128` 的对象是 -128，不是 128；若先按 int8 判 128 就会误报。
                    if let (ExprKind::Int(s), Some(w)) = (&inner.kind, expected) {
                        if let Some(v) = parse_int(s).map(|v| -v) {
                            match w {
                                Ty::Int(iw) => {
                                    if !int_literal_fits(v, *iw, true) {
                                        self.err(
                                            inner.line,
                                            inner.col,
                                            "K-T030",
                                            format!("{:?} 放不进 int{}", v, iw.bits()),
                                        );
                                    }
                                    return (Ty::Int(*iw), Some(v));
                                }
                                Ty::UInt(uw) => {
                                    if v < 0 {
                                        self.err(
                                            inner.line,
                                            inner.col,
                                            "K-T030",
                                            format!("{:?} 放不进 uint{}", v, uw.bits()),
                                        );
                                    }
                                    return (Ty::UInt(*uw), Some(v));
                                }
                                _ => {}
                            }
                        }
                    }
                    let (t, lit) = self.expr(inner, expected);
                    if let Some(v) = lit {
                        return (t, Some(-v));
                    }
                    if !t.is_error() && !t.is_numeric() {
                        self.err(e.line, e.col, "K-T031", "`-` 只能作用于数值");
                    }
                    (t, None)
                }
                "spawn" => {
                    // 9.2：group 之外裸 spawn 的任务没有父级，泄漏了没人管
                    if self.group_depth == 0 {
                        self.err(
                            e.line,
                            e.col,
                            "K-A021",
                            "group 外不要用 spawn：把 spawn 放进 group 里",
                        );
                    }
                    let (t, _) = self.expr(inner, None);
                    (t, None)
                }
                _ => (self.check_expr(inner, None), None),
            },
            ExprKind::Binary(op, l, r) => self.binary(op, l, r, e),
            ExprKind::Ternary(c, a, b) => {
                let _ = self.check_expr(c, Some(&Ty::Bool));
                let ta = self.expr(a, expected).0;
                let tb = self.expr(b, Some(&ta)).0;
                if ta == tb {
                    (ta, None)
                } else if ta.is_error() {
                    (tb, None)
                } else if tb.is_error() {
                    (ta, None)
                } else {
                    // 两个分支都推出具体类型却不同：不能悄悄取左边那份，
                    // 否则运行期可能把 str 当 int 用。按 7.6 的统一类型要求报出来。
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!(
                            "三元两个分支类型不同：`{}` 与 `{}`；要统一成一种",
                            ta.name(),
                            tb.name()
                        ),
                    );
                    (ta, None)
                }
            }
            ExprKind::Tuple(items) => {
                let ts: Vec<Ty> = items.iter().map(|i| self.check_expr(i, None)).collect();
                (
                    Ty::Named(format!(
                        "({})",
                        ts.iter().map(|t| t.name()).collect::<Vec<_>>().join(",")
                    )),
                    None,
                )
            }
            ExprKind::List(items) => {
                let want = match expected {
                    Some(Ty::List(e)) => Some((**e).clone()),
                    _ => None,
                };
                let mut elem = want.clone().unwrap_or(Ty::Unknown);
                for (i, it) in items.iter().enumerate() {
                    let t = self.check_expr(it, want.as_ref());
                    if i == 0 && want.is_none() {
                        elem = t.strip_null();
                    } else if want.is_none() && !t.is_error() && elem != t && elem != Ty::Unknown {
                        // 列表字面量元素类型不一致：以第一个为准，后续必须可赋值
                        self.assignable(&elem, &t, it.line, it.col, "列表元素");
                    }
                }
                (Ty::List(Box::new(elem)), None)
            }
            ExprKind::Dict(pairs) => {
                let (kw, vw) = match expected {
                    Some(Ty::Dict(k, v)) => (Some((**k).clone()), Some((**v).clone())),
                    _ => (None, None),
                };
                let mut kt = kw.clone().unwrap_or(Ty::Unknown);
                let mut vt = vw.clone().unwrap_or(Ty::Unknown);
                for (i, (k, v)) in pairs.iter().enumerate() {
                    let tk = self.check_expr(k, kw.as_ref());
                    let tv = self.check_expr(v, vw.as_ref());
                    if i == 0 {
                        if kw.is_none() {
                            kt = tk.strip_null();
                        }
                        if vw.is_none() {
                            vt = tv.strip_null();
                        }
                    }
                }
                // K-T050：引用类型做键必须实现 Equatable
                if let Ty::Named(n) = &kt {
                    if let Some(k) = self.world.kind(n) {
                        let has_eq = k.methods.contains_key("equals")
                            || k.bases.iter().any(|b| b == "Equatable");
                        if !has_eq && !k.is_interface {
                            self.err(
                                e.line,
                                e.col,
                                "K-T050",
                                format!("{} 做字典键必须实现 Equatable", k.short),
                            );
                        }
                    }
                }
                (Ty::Dict(Box::new(kt), Box::new(vt)), None)
            }
            ExprKind::Await(inner) => {
                // K-A020 只看"在不在 async 里"，和被 await 的东西是不是 Task 无关。
                if !self.cur_ret_is_async() {
                    self.err(e.line, e.col, "K-A020", "await 只能出现在 async 函数里");
                }
                let t = self.check_expr(inner, None);
                // 11.3：view 的生命周期绑在源缓冲上，跨 await 传递时报 K-F020
                if contains_view_expr(inner) {
                    self.err(
                        inner.line,
                        inner.col,
                        "K-F020",
                        "view 借的是源缓冲，跨 await 传递后源可能已释放：改成先把内容拷成 str，或在 await 之后重建视图",
                    );
                }
                match &t {
                    Ty::Task(inner_ty) => ((**inner_ty).clone(), None),
                    Ty::Error | Ty::Unknown => (Ty::Error, None),
                    other => {
                        self.err(
                            e.line,
                            e.col,
                            "K-T031",
                            format!("await 作用于 {}，它不是 Task", other.name()),
                        );
                        (Ty::Error, None)
                    }
                }
            }
            // 35 号条目：`move x`。运行时零成本（值本来就是指针/句柄），
            // 全部意义在编译期——移交之后旧名字作废，再读报 K-L301。
            ExprKind::Move(inner) => {
                let t = self.check_expr(inner, None);
                match &inner.kind {
                    ExprKind::Ident(n) => {
                        if !self.moved.insert(n.clone()) {
                            self.err(
                                e.line,
                                e.col,
                                "K-L301",
                                format!("`{n}` 已经移出过一次，同一份值不能移交两回"),
                            );
                        }
                        (t, None)
                    }
                    ExprKind::Field(_, _) => {
                        // `move obj.field` 允许，但不记账：字段不是独立的名字，
                        // 记了也没有地方复用这个判据。真正的归属检查在 Penumbra 侧。
                        (t, None)
                    }
                    _ => {
                        self.err(
                            e.line,
                            e.col,
                            "K-L301",
                            "move 只接受变量名或字段（`move x` / `move a.b`）",
                        );
                        (t, None)
                    }
                }
            }
            // 11.2：sizeof(T) 只认编译期类型，结果是 int（64 位）
            ExprKind::SizeOf(ty) => {
                let name = ty.name.clone();
                let prim = matches!(
                    name.as_str(),
                    "bool" | "int8" | "uint8" | "int16" | "uint16" | "int32" | "uint32" | "int"
                        | "uint" | "int64" | "float32" | "float" | "decimal" | "char" | "str"
                        | "bytes" | "Handle" | "list" | "dict" | "Task" | "delegate"
                );
                let known = prim
                    || self.world.kind(&name).is_some()
                    || self.world.aliases.contains_key(&name);
                if !known {
                    self.err(
                        e.line,
                        e.col,
                        "K-F021",
                        format!("`sizeof` 要一个具体类型，`{name}` 不是或测不出尺寸"),
                    );
                }
                (Ty::Int(IntW::W64), None)
            }
            ExprKind::Cast(inner, ty, soft) => {
                let (from, _) = self.expr(inner, None);
                let to = self.ty_of(ty);
                if !from.is_error() && !to.is_error() {
                    let numeric = from.is_numeric() && to.is_numeric();
                    let same = from.strip_null() == to.strip_null();
                    // 4.6 明确写了 `"12" as int` 是合法转换，运行时的 as 指令
                    // 也会真的解析；这里不认就等于规范写了实现不认。
                    let texty = matches!(
                        (&from, &to),
                        (Ty::Str, Ty::Int(_))
                            | (Ty::Int(_), Ty::Str)
                            | (Ty::Str, Ty::Float(_))
                            | (Ty::Float(_), Ty::Str)
                            | (Ty::Str, Ty::Bool)
                            | (Ty::Bool, Ty::Str)
                    );
                    let named_cast = matches!((&from, &to), (Ty::Named(_), Ty::Handle));
                    if !numeric && !same && !named_cast && !texty {
                        self.warn(
                            e.line,
                            e.col,
                            "K-T031",
                            format!(
                                "从 {} 到 {} 的转换没有定义，按原样放行",
                                from.name(),
                                to.name()
                            ),
                        );
                    }
                }
                if *soft {
                    (to.nullable(), None)
                } else {
                    (to, None)
                }
            }
            ExprKind::Is(inner, ty) => {
                let _ = self.check_expr(inner, None);
                let _ = self.ty_of(ty);
                (Ty::Bool, None)
            }
            ExprKind::NotNull(inner) => {
                let t = self.check_expr(inner, None);
                if !t.is_nullable() && !t.is_error() {
                    self.warn(e.line, e.col, "K-T031", "`!` 用在了非可空值上，多余");
                }
                (t.strip_null(), None)
            }
            // 5.5：lambda 字面量 —— 按声明的签名检查函数体，类型就是 `def(...) returns ...`
            ExprKind::Lambda(params, ret, b) => {
                let mut sig = Vec::new();
                self.scopes.push(HashMap::new());
                for p in params {
                    let t = self.ty_of(&p.ty);
                    self.scopes
                        .last_mut()
                        .unwrap()
                        .insert(p.name.clone(), t.clone());
                    sig.push(t);
                }
                let rt = ret.as_ref().map(|t| self.ty_of(t)).unwrap_or(Ty::Void);
                let saved = std::mem::replace(&mut self.cur_ret, rt.clone());
                self.check_block(b);
                self.cur_ret = saved;
                self.scopes.pop();
                // 5.5：`&x` 是被这个闭包按引用捕获 —— 闭包存活期间外层不许再给 x 赋值（K-T070）
                let mut used: Vec<String> = Vec::new();
                crate::codegen::idents_in_block(b, &mut used);
                let amp: Vec<String> = used
                    .iter()
                    .filter_map(|n| n.strip_prefix('&').map(|r| r.to_string()))
                    .collect();
                if !amp.is_empty() {
                    if let Some(top) = self.ref_frozen.last_mut() {
                        for n in amp {
                            top.insert(n);
                        }
                    }
                }
                (Ty::Func(sig, Box::new(rt)), None)
            }
        }
    }

    fn binary(&mut self, op: &str, l: &Expr, r: &Expr, e: &Expr) -> (Ty, Option<i128>) {
        let (lt, llit) = self.expr(l, None);
        let (rt, rlit) = self.expr(r, if lt.is_numeric() { Some(&lt) } else { None });
        match op {
            "+" | "-" | "*" | "/" | "%" | "**" => {
                if lt.is_error() || rt.is_error() {
                    return (Ty::Error, None);
                }
                if lt == Ty::Str && rt == Ty::Str {
                    // 规范 3.3 的示例就是 `"a" + "b"`，str 之间用 + 拼接是合法的
                    return (Ty::Str, None);
                }
                if lt == Ty::Str || rt == Ty::Str {
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        "字符串只能和字符串相加；其它类型先用 toString() 或 $\"...\" 插值",
                    );
                    return (Ty::Str, None);
                }
                let (a, b) = (lt.strip_null(), rt.strip_null());
                // 动态槽（`Var`）参与算术：静态类型无从判定，交给运行期的 num.*
                // 做真实类型检查，结果仍旧是动态值。Ecdysis 迁到 B 级的存量 Python
                // 正是这个形态——参数与返回值推不出类型，但代码本身是对的。
                if self.ecdysis && (a == Ty::Var || b == Ty::Var) {
                    return (Ty::Var, None);
                }
                if !a.is_numeric() || !b.is_numeric() {
                    self.err(e.line, e.col, "K-T031", format!("`{op}` 两侧必须都是数值"));
                    return (Ty::Error, None);
                }
                if a != b {
                    // 一侧是字面量时可以按另一侧落地（4.6 允许字面量无损转换）
                    if llit.is_some() {
                        return (b, None);
                    }
                    if rlit.is_some() {
                        return (a, None);
                    }
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!("{} 与 {} 不做隐式转换，显式写 as", a.name(), b.name()),
                    );
                    return (a, None);
                }
                (a, None)
            }
            "==" | "!=" => {
                // null 字面量落成 `X?`，剥掉可空后是 Unknown；可空比较不算类型冲突。
                let (a, b) = (lt.strip_null(), rt.strip_null());
                if !a.is_error() && !b.is_error()
                    && a != b && !(a.is_numeric() && b.is_numeric()) {
                        self.err(
                            e.line,
                            e.col,
                            "K-T031",
                            format!("{} 与 {} 不可比较", lt.name(), rt.name()),
                        );
                    }
                (Ty::Bool, None)
            }
            "<" | "<=" | ">" | ">=" => {
                let (a, b) = (lt.strip_null(), rt.strip_null());
                if !a.is_error() && !b.is_error() && !(a.is_numeric() && b.is_numeric()) {
                    self.err(e.line, e.col, "K-T031", "大小比较只支持数值");
                }
                (Ty::Bool, None)
            }
            "&&" | "||" => {
                for (t, x) in [(&lt, l), (&rt, r)] {
                    if !t.is_error() && *t != Ty::Bool {
                        self.err(x.line, x.col, "K-T031", "逻辑运算两侧必须是 bool");
                    }
                }
                (Ty::Bool, None)
            }
            "??" => {
                if !lt.is_nullable() && !lt.is_error() {
                    self.warn(e.line, e.col, "K-T031", "?? 左侧不是可空值");
                }
                (lt.strip_null(), None)
            }
            "in" => (Ty::Bool, None),
            _ => (lt, None),
        }
    }

    /// 6.7：成员只有两档可见性。同 space 直接用；跨 space 必须 pub。
    /// 内建类型的 space 是空串，按"对谁都公开"处理。
    fn visible(
        &mut self,
        owner_space: &str,
        owner: &str,
        member: &str,
        is_pub: bool,
        at: (u32, u32),
        what: &str,
    ) -> bool {
        if is_pub || owner_space.is_empty() || owner_space == self.cur_space {
            return true;
        }
        self.err(
            at.0,
            at.1,
            "K-T092",
            format!(
                "`{owner}` 的{what} `{member}` 是私有的，当前在 {space} 里，跨 space 访问要求 pub",
                space = if self.cur_space.is_empty() {
                    "模块根".to_string()
                } else {
                    format!("space {}", self.cur_space)
                }
            ),
        );
        false
    }

    fn field_ty(&mut self, t: &Ty, name: &str, e: &Expr) -> Ty {
        match t {
            Ty::Named(q) => {
                if let Some(k) = self.world.kind(q).cloned() {
                    if let Some(ft) = k.fields.get(name) {
                        let ok = k.pub_fields.contains(name);
                        let (sp, short_k) = (k.space.clone(), k.short.clone());
                        self.visible(&sp, &short_k, name, ok, (e.line, e.col), "字段");
                        return ft.clone();
                    }
                    // 基类字段（8.2：causes / suppressed_count 挂在 Error 根上）
                    let mut base = k.bases.first().and_then(|b| self.world.kind(b)).cloned();
                    while let Some(b) = base {
                        if let Some(ft) = b.fields.get(name) {
                            return ft.clone();
                        }
                        base = b.bases.first().and_then(|x| self.world.kind(x)).cloned();
                    }
                    // 6.6 访问器：`def get celsius` 让 `t.celsius` 有类型
                    if let Some(sigs) = k.methods.get(&format!("get {name}")) {
                        if let Some(s) = sigs.first().cloned() {
                            let (sp, short_k) = (k.space.clone(), k.short.clone());
                            self.visible(&sp, &short_k, name, s.is_pub, (e.line, e.col), "访问器");
                            return s.ret.clone();
                        }
                    }
                    if k.methods.contains_key(name) {
                        return Ty::Func(vec![], Box::new(Ty::Unknown));
                    }
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!("{} 没有成员 `{name}`", k.short),
                    );
                    return Ty::Error;
                }
                // BCL 的命名空间形（@Fs）
                if let Some(rest) = q.strip_prefix('@') {
                    let _ = rest;
                    return Ty::Func(vec![], Box::new(Ty::Unknown));
                }
                Ty::Unknown
            }
            Ty::List(_) | Ty::Dict(_, _) | Ty::Str | Ty::Bytes => {
                // 集合属性：count / length
                if name == "count" || name == "length" {
                    return Ty::Int(IntW::W64);
                }
                Ty::Unknown
            }
            Ty::Error | Ty::Unknown => Ty::Error,
            other => {
                self.err(
                    e.line,
                    e.col,
                    "K-T031",
                    format!("{} 没有成员 `{name}`", other.name()),
                );
                Ty::Error
            }
        }
    }

    fn check_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        e: &Expr,
        _expected: Option<&Ty>,
    ) -> (Ty, Option<i128>) {
        // 6.1：跨 space 调函数写全限定名 `A.B.f(...)` —— 先按点分串查函数表，
        // 命中了就不再把前缀当变量求值（否则 `T.QT.Shape.make()` 会报「未定义的名字 T」）。
        if let Some(path) = dotted_path(callee) {
            // extern space 的调用另有 11.4 的专门检查（回调只能写在注册处），不能被这条截胡
            let head = path.split('.').next().unwrap_or("");
            let is_extern = self.world.extern_spaces.contains(head);
            if !is_extern {
                if let Some(sigs) = self.world.funcs.get(&path).cloned() {
                    if sigs.len() == 1 {
                        let s = &sigs[0];
                        let ret = s.ret.clone();
                        self.check_args(&s.params, args, &path, e);
                        return (ret, None);
                    }
                    if !sigs.is_empty() {
                        return (self.pick_overload(&sigs, args, e, &path), None);
                    }
                }
            }
        }
        // 5.5：变量里放的函数值（lambda / 闭包）—— 按声明签名校验实参，结果类型是返回类型
        if let ExprKind::Ident(n) = &callee.kind {
            let is_fn_name = self.local_fns.contains_key(n) || self.world.short_fn.contains_key(n);
            if !n.starts_with('&') && !is_fn_name {
                match self.lookup(n) {
                    Some(Ty::Func(ps, ret)) => {
                        for (i, a) in args.iter().enumerate() {
                            let want = ps.get(i).cloned();
                            self.expr(a, want.as_ref());
                        }
                        return ((*ret).clone(), None);
                    }
                    // `var f = def(...)...;` 之后再调：动态槽，实参只查不比对
                    Some(ref t) if t.name() == "var" => {
                        for a in args {
                            self.expr(a, None);
                        }
                        return (Ty::Unknown, None);
                    }
                    _ => {}
                }
            }
        }
        // a.b(...)：方法调用或模块函数
        if let ExprKind::Field(obj, name) = &callee.kind {
            // 4.3：`x?.m(...)` —— 可空接收者合法，整段结果是可空的。
            // 按"去掉 ?. 再查一遍"处理，省得每个 return 点都包一次可空。
            if let Some(rest) = name.strip_prefix("?.") {
                let inner = Expr {
                    kind: ExprKind::Field(obj.clone(), rest.to_string()),
                    line: callee.line,
                    col: callee.col,
                };
                let saved = self.allow_null_recv;
                self.allow_null_recv = true;
                let (t, _) = self.check_call(&inner, args, e, _expected);
                self.allow_null_recv = saved;
                return (t.nullable(), None);
            }
            let (ot, _) = self.expr(obj, None);
            if ot.is_nullable() && !self.allow_null_recv {
                self.err(
                    e.line,
                    e.col,
                    "K-T011",
                    format!("`{}` 可能为 null，调用前先判空", ot.name()),
                );
                return (Ty::Error, None);
            }
            // 命名空间形态：`@` 开头是 BCL 模块或用户的 static kind
            if let Ty::Named(q) = &ot {
                if let Some(ns) = q.strip_prefix('@') {
                    // 11 章：外部符号调用（`Kernel32.GetTickCount()`）
                    if self.world.extern_spaces.contains(ns) {
                        let key = format!("{ns}.{name}");
                        let sig = self.world.funcs.get(&key).and_then(|s| s.first()).cloned();
                        if let Some(sig) = sig {
                            for (i, a) in args.iter().enumerate() {
                                if let Some(p) = sig.params.get(i) {
                                    // 11.4：回调必须写在注册处，不能先存局部变量
                                    if matches!(p.ty, Ty::Func(..)) {
                                        if let ExprKind::Ident(v) = &a.kind {
                                            if self.lookup(v).is_some() {
                                                self.err(
                                                    a.line,
                                                    a.col,
                                                    "K-F031",
                                                    format!(
                                                        "`{v}` 是局部变量：回调要在注册处直接写函数名"
                                                    ),
                                                );
                                                continue;
                                            }
                                        }
                                    }
                                    // 11.4：把函数名直接塞给非 delegate 参数就是"传裸函数指针"
                                    if !matches!(p.ty, Ty::Func(..)) {
                                        if let ExprKind::Ident(v) = &a.kind {
                                            let is_fn = self.world.short_fn.contains_key(v)
                                                || self.local_fns.contains_key(v);
                                            if is_fn {
                                                self.err(
                                                    a.line,
                                                    a.col,
                                                    "K-F030",
                                                    format!(
                                                        "`{v}` 是函数：回调参数要写成 delegate<def(...) returns ...>"
                                                    ),
                                                );
                                                continue;
                                            }
                                        }
                                    }
                                    let (at, _) = self.expr(a, Some(&p.ty));
                                    // 4.6：字面量按目标宽度落地，不在这里卡
                                    let is_lit =
                                        matches!(a.kind, ExprKind::Int(_) | ExprKind::Float(_));
                                    if is_lit && p.ty.is_numeric() {
                                        continue;
                                    }
                                    self.assignable(
                                        &p.ty,
                                        &at,
                                        a.line,
                                        a.col,
                                        &format!("{ns}.{name}"),
                                    );
                                }
                            }
                            if args.len() > sig.params.len() {
                                self.err(
                                    e.line,
                                    e.col,
                                    "K-T031",
                                    format!(
                                        "`{ns}.{name}` 只要 {} 个参数，给了 {}",
                                        sig.params.len(),
                                        args.len()
                                    ),
                                );
                            }
                            return (sig.ret.clone(), None);
                        }
                    }
                    if let Some(k) = self.world.kind(ns).cloned() {
                        if k.is_static {
                            match k.methods.get(name).cloned() {
                                Some(sigs) => {
                                    return (
                                        self.pick_overload(
                                            &sigs,
                                            args,
                                            e,
                                            &format!("{}.{name}", k.short),
                                        ),
                                        None,
                                    )
                                }
                                None => {
                                    self.err(
                                        e.line,
                                        e.col,
                                        "K-T031",
                                        format!("{} 没有静态方法 `{name}`", k.short),
                                    );
                                    return (Ty::Error, None);
                                }
                            }
                        }
                    }
                    return (self.bcl_call(ns, name, args, e), None);
                }
            }
            let base = ot.strip_null();
            if let Ty::Named(q) = &base {
                if let Some(k) = self.world.kind(q).cloned() {
                    if let Some(sigs) = k.methods.get(name).cloned() {
                        if let Some(s) = sigs.first() {
                            let (sp, short_k, is_pub) =
                                (k.space.clone(), k.short.clone(), s.is_pub);
                            self.visible(&sp, &short_k, name, is_pub, (e.line, e.col), "方法");
                        }
                        return (
                            self.pick_overload(&sigs, args, e, &format!("{}.{name}", k.short)),
                            None,
                        );
                    }
                    // 构造调用写法
                    if name
                        .chars()
                        .next()
                        .map(|c| c.is_uppercase())
                        .unwrap_or(false)
                    {
                        if let Some(k2) = self.world.kind(name).cloned() {
                            let _ = k2;
                        }
                    }
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!("{} 没有方法 `{name}`", k.short),
                    );
                    return (Ty::Error, None);
                }
            }
            if let Some(t) = self.collection_method(&base, name, args, e) {
                return (t, None);
            }
            for a in args {
                self.check_expr(a, None);
            }
            return (Ty::Unknown, None);
        }
        if let ExprKind::Ident(n) = &callee.kind {
            // 内建自由函数：没有 space 前缀也能直接写（规范 12.6 的 Console 简写）。
            if let Some(rt) = builtin_free_ret(n) {
                for a in args {
                    self.check_expr(a, None);
                }
                return (rt, None);
            }
            // 局部变量上的闭包调用
            if let Some(Ty::Func(ps, r)) = self.lookup(n) {
                let _ = ps;
                for a in args {
                    self.check_expr(a, None);
                }
                return ((*r).clone(), None);
            }
            if let Some(sigs) = self.world.short_fn.get(n).cloned() {
                return (self.pick_overload(&sigs, args, e, n), None);
            }
            // 5.5 局部函数：按它自己的签名查
            if let Some((ps, ret)) = self.local_fns.get(n).cloned() {
                self.check_args(&ps, args, n, e);
                return (ret, None);
            }
            // 有多个 space 时按全限定名找
            let mut found: Option<Vec<FnSig>> = None;
            for (q, sigs) in &self.world.funcs {
                if q.ends_with(&format!(".{n}")) {
                    found = Some(sigs.clone());
                    break;
                }
            }
            if let Some(sigs) = found {
                return (self.pick_overload(&sigs, args, e, n), None);
            }
            // 5.5：变量里的函数值（`var f = def(...)...; f(x)` 或显式签名声明）
            match self.lookup(n) {
                Some(Ty::Func(ps, ret)) => {
                    for (i, a) in args.iter().enumerate() {
                        let want = ps.get(i).cloned();
                        self.expr(a, want.as_ref());
                    }
                    return ((*ret).clone(), None);
                }
                Some(ref t) if t.name() == "var" => {
                    for a in args {
                        self.expr(a, None);
                    }
                    return (Ty::Unknown, None);
                }
                _ => {}
            }
            for a in args {
                self.check_expr(a, None);
            }
            self.err(e.line, callee.col, "K-T031", format!("未定义的函数 `{n}`"));
            return (Ty::Error, None);
        }
        let _ = self.check_expr(callee, None);
        for a in args {
            self.check_expr(a, None);
        }
        (Ty::Unknown, None)
    }

    /// BCL 调用：只做参数个数的粗检查，类型表在 lib\ 下按 12.4 逐步补。
    fn bcl_call(&mut self, module: &str, name: &str, args: &[Expr], e: &Expr) -> Ty {
        for a in args {
            self.check_expr(a, None);
        }
        bcl_ret(module, name).unwrap_or_else(|| {
            let _ = e;
            Ty::Unknown
        })
    }

    fn collection_method(&mut self, base: &Ty, name: &str, args: &[Expr], e: &Expr) -> Option<Ty> {
        match (base, name) {
            (Ty::List(elem), "add") | (Ty::List(elem), "push") => {
                if let Some(a) = args.first() {
                    let t = self.check_expr(a, Some(elem));
                    self.assignable(elem, &t, a.line, a.col, "列表元素");
                }
                for a in args.iter().skip(1) {
                    self.check_expr(a, None);
                }
                Some(Ty::Void)
            }
            (Ty::List(elem), "get") => {
                for a in args {
                    self.check_expr(a, Some(&Ty::Int(IntW::W64)));
                }
                Some(elem.nullable_ty())
            }
            (Ty::List(_), "count") | (Ty::List(_), "clear") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(if name == "count" {
                    Ty::Int(IntW::W64)
                } else {
                    Ty::Void
                })
            }
            (Ty::List(_), "sort") | (Ty::List(_), "remove") | (Ty::List(_), "contains") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(if name == "contains" {
                    Ty::Bool
                } else {
                    Ty::Void
                })
            }
            (Ty::Dict(k, v), "put") => {
                if let Some(a) = args.first() {
                    let t = self.check_expr(a, Some(k));
                    self.assignable(k, &t, a.line, a.col, "字典键");
                }
                if let Some(a) = args.get(1) {
                    let t = self.check_expr(a, Some(v));
                    self.assignable(v, &t, a.line, a.col, "字典值");
                }
                for a in args.iter().skip(2) {
                    self.check_expr(a, None);
                }
                Some(Ty::Void)
            }
            (Ty::Dict(k, v), "get") => {
                for a in args {
                    self.check_expr(a, Some(k));
                }
                Some(v.nullable_ty())
            }
            (Ty::Dict(_, _), "count") | (Ty::Dict(_, _), "clear") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(if name == "count" {
                    Ty::Int(IntW::W64)
                } else {
                    Ty::Void
                })
            }
            (Ty::Dict(_, _), "contains_key")
            | (Ty::Dict(_, _), "remove")
            | (Ty::Dict(_, _), "keys") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(match name {
                    "contains_key" => Ty::Bool,
                    "keys" => Ty::List(Box::new(Ty::Str)),
                    _ => Ty::Void,
                })
            }
            (Ty::Str, "length") => Some(Ty::Int(IntW::W64)),
            // bytes 的方法：和 list 对齐，并且 get 给 -1 而不是 null，
            // 二进制里 0 是合法字节，不能拿 null 当"越界"。
            (Ty::Bytes, "count") | (Ty::Bytes, "length") => Some(Ty::Int(IntW::W64)),
            (Ty::Bytes, "get") => {
                for a in args {
                    self.check_expr(a, Some(&Ty::Int(IntW::W64)));
                }
                Some(Ty::Int(IntW::W64))
            }
            (Ty::Bytes, "concat") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::Bytes)
            }
            // trim / replace 返回的还是字符串。之前跟 split 挤在一条 arm 里
            // 全标成 list<str>，于是 `s.trim() as int` 这种写法类型层就废了。
            (Ty::Str, "split") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::List(Box::new(Ty::Str)))
            }
            (Ty::Str, "trim") | (Ty::Str, "replace") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::Str)
            }
            (Ty::Str, "starts_with") | (Ty::Str, "ends_with") | (Ty::Str, "contains") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::Bool)
            }
            (Ty::Str, "find") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::Int(IntW::W64).nullable_ty())
            }
            (Ty::Str, "to_int") | (Ty::Str, "parse_int") => {
                for a in args {
                    self.check_expr(a, None);
                }
                Some(Ty::Int(IntW::W64))
            }
            (Ty::Task(inner), "cancel") => {
                for a in args {
                    self.check_expr(a, None);
                }
                let _ = inner;
                Some(Ty::Void)
            }
            _ => {
                // 未知成员：报一次，不让级联
                for a in args {
                    self.check_expr(a, None);
                }
                let _ = e;
                None
            }
        }
    }

    fn pick_overload(&mut self, sigs: &[FnSig], args: &[Expr], e: &Expr, name: &str) -> Ty {
        // 逐候选试算：先精确匹配，再允许字面量落地
        let mut best: Option<(usize, FnSig)> = None;
        let mut tie = false;
        for s in sigs {
            // 有默认值的尾部参数可以不给；命名实参按名字单独对位
            let named = args
                .iter()
                .any(|a| matches!(&a.kind, ExprKind::Field(_, t) if t.starts_with("@named:")));
            if !named && !arity_ok(&s.params, args.len()) {
                continue;
            }
            let mut score = 0usize;
            let mut ok = true;
            for (i, a) in args.iter().enumerate() {
                if let ExprKind::Field(_, t) = &a.kind {
                    if let Some(nm) = t.strip_prefix("@named:") {
                        match s.params.iter().position(|p| p.name == nm) {
                            Some(ix) => {
                                let pt = s.params[ix].ty.clone();
                                let at = self.peek_ty(a);
                                if at.is_error() || pt.is_error() {
                                    continue;
                                }
                                if self.accepts_ty(&pt, &at) {
                                    score += 1;
                                } else {
                                    ok = false;
                                    break;
                                }
                            }
                            None => {
                                ok = false;
                                break;
                            }
                        }
                        continue;
                    }
                }
                let pt = param_ty(&s.params, i);
                // 5.2 多出来的实参按可变参数的元素类型算
                let pt = if i >= s.params.len() {
                    match &pt {
                        Ty::List(e) => (**e).clone(),
                        other => other.clone(),
                    }
                } else {
                    pt
                };
                let at = self.peek_ty(a);
                if at.is_error() || pt.is_error() {
                    continue;
                }
                if at == pt {
                    score += 2;
                } else if (pt.is_numeric() && is_literal(a))
                    || (pt.is_nullable() && at.strip_null() == pt.strip_null())
                {
                    score += 1;
                } else if pt == Ty::Var {
                    score += 0;
                } else if self.accepts_ty(&pt, &at) {
                    // 联合成员、子类/接口方向：能收，但不是精确匹配
                    score += 1;
                } else {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            match &best {
                None => best = Some((score, s.clone())),
                Some((bs, _)) if score > *bs => best = Some((score, s.clone())),
                Some((bs, _)) if score == *bs => tie = true,
                _ => {}
            }
        }
        let Some((_, s)) = best else {
            let mut arg_tys = Vec::new();
            for a in args {
                arg_tys.push(self.check_expr(a, None).clone());
            }
            // 没有匹配：个数不一致报个数，个数对得上就指出第一个类型对不上的实参
            if let Some(first) = sigs.first() {
                if first.params.len() == args.len() {
                    for (i, (a, at)) in args.iter().zip(arg_tys.iter()).enumerate() {
                        let want = &first.params[i].ty;
                        if !self.ty_fits(want, at) {
                            self.err(
                                a.line,
                                a.col,
                                "K-T031",
                                format!(
                                    "`{name}` 的第 {} 个参数要 {}，给了 {}（变量之间不做隐式数值转换，显式写 as {}）",
                                    i + 1,
                                    want.name(),
                                    at.name(),
                                    want.name()
                                ),
                            );
                            break;
                        }
                    }
                } else {
                    self.err(
                        e.line,
                        e.col,
                        "K-T031",
                        format!(
                            "`{name}` 的参数对不上：要 {} 个，给了 {} 个",
                            first.params.len(),
                            args.len()
                        ),
                    );
                }
            }
            return Ty::Error;
        };
        if tie {
            self.err(
                e.line,
                e.col,
                "K-T061",
                format!("`{name}` 的重载解析不唯一，显式转换实参"),
            );
        }
        // 落位与类型检查统一走 check_args（命名实参、默认值都在那里处理）
        let params = s.params.clone();
        self.check_args(&params, args, name, e);
        s.ret.clone()
    }

    /// 只推类型、不报错：用于重载解析的预扫描。
    fn peek_ty(&mut self, e: &Expr) -> Ty {
        let saved = self.diags.len();
        let t = self.check_expr(e, None);
        self.diags.truncate(saved);
        t
    }

    fn check_args(&mut self, params: &[ParamSig], args: &[Expr], name: &str, e: &Expr) {
        // 5.2：命名实参按名字落位；给了名字的必须是带默认值的参数
        let mut slots: Vec<Option<&Expr>> = vec![None; params.len()];
        let mut pi = 0usize;
        for a in args {
            if let ExprKind::Field(inner, tag) = &a.kind {
                if let Some(nm) = tag.strip_prefix("@named:") {
                    match params.iter().position(|p| p.name == nm) {
                        Some(ix) => {
                            if !params[ix].has_default {
                                self.err(
                                    a.line,
                                    a.col,
                                    "K-T031",
                                    format!("`{name}` 的参数 `{nm}` 没有默认值，不能按名字给"),
                                );
                            }
                            if slots[ix].is_some() {
                                self.err(a.line, a.col, "K-T031", format!("参数 `{nm}` 给了两次"));
                            }
                            slots[ix] = Some(inner);
                        }
                        None => self.err(
                            a.line,
                            a.col,
                            "K-T031",
                            format!("`{name}` 没有名为 `{nm}` 的参数"),
                        ),
                    }
                    continue;
                }
            }
            while pi < params.len() && slots[pi].is_some() {
                pi += 1;
            }
            if pi < params.len() {
                slots[pi] = Some(a);
                pi += 1;
            } else if let Some(vp) = params.iter().position(|p| p.variadic) {
                // 5.2：可变参数吃下剩下的实参，逐个按元素类型检查
                let elem = match &params[vp].ty {
                    Ty::List(e) => (**e).clone(),
                    other => other.clone(),
                };
                let got = self.check_expr(a, Some(&elem));
                self.assignable(&elem, &got, a.line, a.col, "可变实参");
            }
        }
        for (i, s) in slots.iter().enumerate() {
            match s {
                Some(a) => {
                    let mut pt = params[i].ty.clone();
                    // 5.2 可变参数位置上的实参按元素类型检查
                    if params[i].variadic {
                        if let Ty::List(e) = &pt {
                            pt = (**e).clone();
                        }
                    }
                    if pt == Ty::Unknown {
                        self.check_expr(a, None);
                    } else {
                        let got = self.check_expr(a, Some(&pt.strip_null()));
                        self.assignable(&pt, &got, a.line, a.col, "实参");
                    }
                }
                None => {
                    if !params[i].has_default && !params[i].variadic {
                        self.err(
                            e.line,
                            e.col,
                            "K-T031",
                            format!("`{name}` 少了参数 `{}`", params[i].name),
                        );
                    }
                }
            }
        }
    }

    fn cur_ret_is_async(&self) -> bool {
        matches!(self.cur_ret, Ty::Task(_))
    }

    /// `sub` 是不是 `base` 的子类型：沿 bases 链走，含接口。
    fn is_subtype(&self, sub: &str, base: &str) -> bool {
        if sub == base {
            return true;
        }
        let mut seen: HashSet<String> = HashSet::new();
        let mut stack: Vec<String> = vec![sub.to_string()];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            let Some(k) = self.world.kind(&cur) else {
                continue;
            };
            for b in &k.bases {
                let bq = self
                    .world
                    .short_kind
                    .get(b)
                    .cloned()
                    .unwrap_or_else(|| b.clone());
                if bq == base {
                    return true;
                }
                stack.push(bq);
            }
        }
        false
    }

    /// 抽象方法漏实现（K-T081）。只看直接基类：Krait 的单继承 + 接口多重实现
    /// 里，多出来的那一层由基类自己去满足。
    fn check_abstracts(&mut self) {
        let kinds: Vec<KindInfo> = self.world.kinds.values().cloned().collect();
        for k in &kinds {
            if k.is_abstract || k.is_interface {
                continue;
            }
            for b in &k.bases {
                let bq = self
                    .world
                    .short_kind
                    .get(b)
                    .cloned()
                    .unwrap_or_else(|| b.clone());
                let Some(bk) = self.world.kinds.get(&bq).cloned() else {
                    continue;
                };
                if !(bk.is_abstract || bk.is_interface) {
                    continue;
                }
                let mut missing: Vec<String> = Vec::new();
                for mname in bk.methods.keys() {
                    if !k.methods.contains_key(mname) {
                        missing.push(mname.clone());
                    }
                }
                missing.sort();
                for mname in missing {
                    self.err(
                        k.line,
                        1,
                        "K-T081",
                        format!("{} 没有实现抽象方法 {}.{mname}", k.short, bk.short),
                    );
                }
            }
        }
    }

    /// 值类型 got 能不能落进 want（不含字面量宽度提升，那是重载的最后一档）。
    fn accepts_ty(&self, want: &Ty, got: &Ty) -> bool {
        let g = got.strip_null();
        if *want == g {
            return true;
        }
        match want {
            Ty::Union(ts) => ts.iter().any(|t| {
                *t == g
                    || match (t, &g) {
                        (Ty::Named(w), Ty::Named(x)) => self.is_subtype(x, w),
                        _ => false,
                    }
            }),
            Ty::Named(w) => match &g {
                Ty::Named(x) => self.is_subtype(x, w),
                _ => false,
            },
            _ => false,
        }
    }

    /// 赋值相容（4.2、4.3、4.6）。
    /// assignable 的"只判不报"版本：重载全落空时用来定位到底是哪个实参的类型不对。
    fn ty_fits(&self, want: &Ty, got: &Ty) -> bool {
        if want.is_error() || got.is_error() || *want == Ty::Unknown || *got == Ty::Unknown {
            return true;
        }
        if *want == Ty::Var || want.name() == "var" || *got == Ty::Var {
            return true;
        }
        if want == got {
            return true;
        }
        if let (Ty::Named(w), Ty::Str) = (want, got) {
            if w == "wstr" || w == "cstr" {
                return true;
            }
        }
        if let Ty::Union(ts) = want {
            let g = got.strip_null();
            if ts.iter().any(|t| {
                *t == g
                    || match (t, &g) {
                        (Ty::Named(w), Ty::Named(x)) => self.is_subtype(x, w),
                        _ => false,
                    }
            }) {
                return true;
            }
        }
        if (has_unknown(want) || has_unknown(got))
            && same_shape(want, got) {
                return true;
            }
        if let (Ty::Named(w), Ty::Named(g)) = (want, got) {
            if self.is_subtype(g, w) {
                return true;
            }
        }
        if want.is_nullable() && want.strip_null() == got.strip_null() {
            return true;
        }
        if want.is_nullable() && matches!(got, Ty::Nullable(_)) {
            return true;
        }
        false
    }

    fn assignable(&mut self, want: &Ty, got: &Ty, line: u32, col: u32, what: &str) {
        if want.is_error() || got.is_error() || *want == Ty::Unknown || *got == Ty::Unknown {
            return;
        }
        // `var` 是动态槽：函数值（lambda / 闭包）同样能放进去
        if *want == Ty::Var || want.name() == "var" {
            return;
        }
        // 动态值往具体类型上落：只对 Ecdysis 迁移产物放行（16 章 B 级），
        // 手写 Krait 里 `Var → int` 仍旧报 K-T040，静态检查不为迁移层让路。
        if self.ecdysis && *got == Ty::Var {
            return;
        }
        if want == got {
            return;
        }
        // 11.3：str 进 wstr / cstr 是一次拷贝，允许隐式；反过来不行
        if let (Ty::Named(w), Ty::Str) = (want, got) {
            if w == "wstr" || w == "cstr" {
                return;
            }
        }
        // 4.5：联合成员可以往联合里放；联合往具体类型走必须先 is 收窄
        if let Ty::Union(ts) = want {
            let g = got.strip_null();
            if ts.iter().any(|t| {
                *t == g || {
                    match (t, &g) {
                        (Ty::Named(w), Ty::Named(x)) => self.is_subtype(x, w),
                        _ => false,
                    }
                }
            }) {
                return;
            }
        }
        // K-T040：Var 是"不知道具体类型"的槽，只能在 Var 之间流动。
        if *got == Ty::Var && *want != Ty::Var {
            self.err(
                line,
                col,
                "K-T040",
                format!("{what}：Var 不能直接当 {} 用，先显式转换", want.name()),
            );
            return;
        }
        if *want == Ty::Var {
            return;
        }
        // 集合里带 `未知`（Json.parse / List.map 这类推不出来的结果）时按通配放行：
        // 这些值本来就是运行时才知道形状的，别在类型层拦死。
        if (has_unknown(want) || has_unknown(got))
            && same_shape(want, got) {
                return;
            }
        // 6.4：子类与接口实现可以往基类/接口方向赋（单继承 + 接口多重实现）。
        if let (Ty::Named(w), Ty::Named(g)) = (want, got) {
            if self.is_subtype(g, w) {
                return;
            }
        }
        if want.is_nullable() {
            if want.strip_null() == got.strip_null() {
                return;
            }
            if matches!(got, Ty::Nullable(_)) {
                return;
            }
        }
        if want.is_numeric() && got.is_numeric() {
            self.err(
                line,
                col,
                "K-T031",
                format!(
                    "{what}：{} 不能直接当 {} 用，显式转换",
                    got.name(),
                    want.name()
                ),
            );
            return;
        }
        self.err(
            line,
            col,
            "K-T031",
            format!("{what}：要 {}，得到 {}", want.name(), got.name()),
        );
    }
}

impl Ty {
    fn nullable_ty(&self) -> Ty {
        match self {
            Ty::Error | Ty::Unknown => Ty::Error,
            t => t.clone().nullable(),
        }
    }
}

trait PairClone {
    fn clone_pair(&self) -> (Ty, Option<i128>);
}
impl PairClone for (Ty, Option<i128>) {
    fn clone_pair(&self) -> (Ty, Option<i128>) {
        (self.0.clone(), self.1)
    }
}

trait LineOf {
    fn line_of(&self) -> u32;
}
impl LineOf for Stmt {
    fn line_of(&self) -> u32 {
        match self {
            Stmt::Decl { line, .. }
            | Stmt::Infer { line, .. }
            | Stmt::VarDecl { line, .. }
            | Stmt::Assign { line, .. }
            | Stmt::If { line, .. }
            | Stmt::While { line, .. }
            | Stmt::ForClassic { line, .. }
            | Stmt::ForIn { line, .. }
            | Stmt::Match { line, .. }
            | Stmt::Try { line, .. }
            | Stmt::With { line, .. }
            | Stmt::Assert { line, .. } => *line,
            Stmt::Throw(_, line)
            | Stmt::Return(_, line)
            | Stmt::Break(_, line)
            | Stmt::Continue(_, line)
            | Stmt::Group(_, line)
            | Stmt::Block(_, line) => *line,
            Stmt::LocalFunc(f) => f.line,
            Stmt::Expr(e) => e.line,
        }
    }
}

trait TypeLine {
    fn line_ref(&self) -> &u32;
}
impl TypeLine for Type {
    fn line_ref(&self) -> &u32 {
        &self.line
    }
}

fn join(a: &str, b: &str) -> String {
    if a.is_empty() {
        b.to_string()
    } else if b.is_empty() {
        a.to_string()
    } else {
        format!("{a}.{b}")
    }
}

fn short(q: &str) -> String {
    q.rsplit('.').next().unwrap_or(q).to_string()
}

fn is_super_init(s: &Stmt) -> bool {
    if let Stmt::Expr(e) = s {
        if let ExprKind::Call(c, _) = &e.kind {
            if let ExprKind::Field(o, n) = &c.kind {
                return n == "init" && matches!(o.kind, ExprKind::SuperRef);
            }
        }
    }
    false
}

fn exits(b: &Block) -> bool {
    matches!(
        b.stmts.last(),
        Some(Stmt::Return(..))
            | Some(Stmt::Throw(..))
            | Some(Stmt::Break(..))
            | Some(Stmt::Continue(..))
    )
}

fn eq_null(l: &Expr, r: &Expr) -> Option<(String, bool)> {
    match (&l.kind, &r.kind) {
        (ExprKind::Ident(n), ExprKind::Null) => Some((n.clone(), false)),
        (ExprKind::Null, ExprKind::Ident(n)) => Some((n.clone(), true)),
        _ => None,
    }
}

fn is_literal(e: &Expr) -> bool {
    matches!(
        e.kind,
        ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Dec(_)
    )
}

/// 类型里有没有出现泛型参数名（4.4）。
fn mentions_tp(t: &Type, tps: &[String]) -> bool {
    if tps.contains(&t.name) {
        return true;
    }
    t.args.iter().any(|a| mentions_tp(a, tps)) || t.union.iter().any(|a| mentions_tp(a, tps))
}

fn arity_ok(params: &[ParamSig], n: usize) -> bool {
    let required = params.iter().filter(|p| !p.has_default).count();
    let variadic = params.last().map(|p| p.variadic).unwrap_or(false);
    if variadic {
        n + 1 >= required
    } else {
        n >= required && n <= params.len()
    }
}

fn param_ty(params: &[ParamSig], i: usize) -> Ty {
    match params.get(i) {
        // 5.2 可变参数在实参位置上按元素类型算
        Some(p) if p.variadic => match &p.ty {
            Ty::List(e) => (**e).clone(),
            other => other.clone(),
        },
        Some(p) => p.ty.clone(),
        None => params
            .last()
            .filter(|p| p.variadic)
            .map(|p| match &p.ty {
                Ty::List(e) => (**e).clone(),
                other => other.clone(),
            })
            .unwrap_or(Ty::Unknown),
    }
}

fn parse_int(s: &str) -> Option<i128> {
    let t: String = s.chars().filter(|c| *c != '_').collect();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i128::from_str_radix(hex, 16).ok()
    } else if let Some(b) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        i128::from_str_radix(b, 2).ok()
    } else if let Some(o) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        i128::from_str_radix(o, 8).ok()
    } else {
        t.parse::<i128>().ok()
    }
}

/// 不用 space 前缀就能调的内建函数（规范 12.6 给出 Console 的简写形态）。
/// 只登记"有返回值类型可推"的那几个，其余一律当 void。
fn has_unknown(t: &Ty) -> bool {
    match t {
        Ty::Unknown => true,
        Ty::List(x) => has_unknown(x),
        Ty::Dict(k, v) => has_unknown(k) || has_unknown(v),
        Ty::Task(x) => has_unknown(x),
        Ty::Nullable(x) => has_unknown(x),
        Ty::Union(ts) => ts.iter().any(has_unknown),
        Ty::Func(a, r) => a.iter().any(has_unknown) || has_unknown(r),
        _ => false,
    }
}

/// 只比"外壳形状"：list<未知> 与 list<int> 同形，dict<未知,未知> 与 dict<str,未知> 同形。
fn same_shape(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Unknown, _) | (_, Ty::Unknown) => true,
        (Ty::List(x), Ty::List(y)) => same_shape(x, y),
        (Ty::Dict(k1, v1), Ty::Dict(k2, v2)) => same_shape(k1, k2) && same_shape(v1, v2),
        (Ty::Task(x), Ty::Task(y)) => same_shape(x, y),
        (Ty::Nullable(x), Ty::Nullable(y)) => same_shape(x, y),
        _ => a == b,
    }
}

/// 表达式里有没有 `xxx.view(...)`（11.3 的零拷贝视图）。
fn contains_view_expr(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Call(callee, args) => {
            let mut hit = matches!(&callee.kind, ExprKind::Ident(n) if n == "view");
            if let ExprKind::Field(recv, name) = &callee.kind {
                let _ = recv;
                hit = hit || name == "view";
            }
            hit || args.iter().any(contains_view_expr) || contains_view_expr(callee)
        }
        ExprKind::Await(inner) | ExprKind::Unary(_, inner) | ExprKind::NotNull(inner) => {
            contains_view_expr(inner)
        }
        ExprKind::Binary(_, a, b) => contains_view_expr(a) || contains_view_expr(b),
        ExprKind::Field(recv, name) => name == "view" || contains_view_expr(recv),
        ExprKind::Index(a, b) => contains_view_expr(a) || contains_view_expr(b),
        ExprKind::List(items) | ExprKind::Tuple(items) => items.iter().any(contains_view_expr),
        ExprKind::New(_, args) => args.iter().any(contains_view_expr),
        _ => false,
    }
}

fn builtin_free_ret(n: &str) -> Option<Ty> {
    Some(match n {
        // `Print` 是给习惯 Python 的人留的同一个函数：大小写不该决定能不能打印。
        "print" | "Print" | "println" | "panic" | "assert" | "sleep" | "collect" => Ty::Void,
        "len" => Ty::Int(IntW::W64),
        // 4.6：显式转换函数的返回类型。宽度决定运行期截断，语义在 cast_to 里。
        "str" => Ty::Str,
        "bytes" => Ty::Bytes,
        "int" | "int64" => Ty::Int(IntW::W64),
        "int32" => Ty::Int(IntW::W32),
        "int16" => Ty::Int(IntW::W16),
        "int8" => Ty::Int(IntW::W8),
        "uint" | "uint64" => Ty::UInt(IntW::W64),
        "uint32" => Ty::UInt(IntW::W32),
        "uint16" => Ty::UInt(IntW::W16),
        "uint8" => Ty::UInt(IntW::W8),
        "float" | "float64" => Ty::Float(FloatW::F64),
        "decimal" => Ty::Decimal,
        "char" => Ty::Char,
        "float32" => Ty::Float(FloatW::F32),
        "bool" => Ty::Bool,
        _ => return None,
    })
}

fn is_bcl_space(n: &str) -> bool {
    matches!(
        n,
        "Str" | "List" | "Map" | "Set" | "Num" | "Time" | "Regex" | "Json" | "Io" | "Path"
            | "Log" | "Assert" | "Math" | "Task" | "Channel" | "Mutex" | "RwLock" | "Atomic"
            | "Timer" | "Tcp" | "Udp" | "Http" | "Url" | "Tls" | "Window" | "Control" | "Draw"
            | "Input" | "Os" | "Process" | "Env" | "Fs" | "Crypto" | "Hash" | "Console" | "Codec"
            // 第二批：字节串与命令行解析是独立命名空间
            | "Bytes" | "Cli"
            // 11.3：wstr/cstr 的静态 view 也是"名字空间.方法"的调用形态
            | "wstr" | "cstr"
    )
}

/// BCL 的返回类型速查（12.4 的 40 个 + 第 18 章示例用到的几个）。
fn bcl_ret(module: &str, name: &str) -> Option<Ty> {
    let s = Ty::Str;
    let i = Ty::Int(IntW::W64);
    let b = Ty::Bool;
    let v = Ty::Void;
    let list_str = Ty::List(Box::new(Ty::Str));
    Some(match (module, name) {
        // 11.3：零拷贝视图
        ("wstr", "view") => Ty::Named("wstr".to_string()),
        ("cstr", "view") => Ty::Named("cstr".to_string()),
        ("Io", "read_all") => s,
        ("Io", "write_all") => v,
        ("Io", "copy") => v,
        ("Fs", "list") => list_str,
        ("Fs", "walk") => list_str,
        ("Path", "join") => s,
        ("Path", "normalize") => s,
        ("Str", "split") => list_str,
        ("Str", "replace") => s,
        ("Str", "find") => i,
        ("Str", "trim") => s,
        ("Str", "format") => s,
        ("List", "sort") => Ty::List(Box::new(Ty::Unknown)),
        ("List", "map") => Ty::List(Box::new(Ty::Unknown)),
        ("List", "filter") => Ty::List(Box::new(Ty::Unknown)),
        ("List", "fold") => Ty::Unknown,
        ("Map", "get") => Ty::Unknown,
        ("Map", "put") => v,
        ("Map", "remove") => Ty::Unknown,
        ("Map", "keys") => Ty::List(Box::new(Ty::Unknown)),
        ("Set", "union") => Ty::List(Box::new(Ty::Unknown)),
        ("Json", "parse") => Ty::Unknown,
        ("Json", "stringify") => s,
        ("Regex", "match") => b,
        ("Regex", "replace") => s,
        ("Regex", "split") => list_str,
        ("Time", "now") => i,
        ("Time", "parse") => i,
        ("Time", "format") => s,
        ("Time", "format_utc") => s,
        ("Time", "parse_utc") => i,
        ("Time", "offset") => i,
        ("Hash", "sha256") => s,
        ("Hash", "md5") => s,
        ("Crypto", "aes_cbc") => s,
        ("Crypto", "aes_cbc_b64") => s,
        ("Crypto", "aes_cbc_raw") => Ty::Bytes,
        ("Codec", "base64_enc") => s,
        ("Codec", "base64_dec") => s,
        ("Codec", "base64_dec_bytes") => Ty::Bytes,
        ("Io", "append") => v,
        ("Io", "exists") => b,
        ("Io", "read_bytes") => Ty::Bytes,
        // 读到 EOF 时给 null，所以返回类型是可空 str
        ("Console", "read") => s.nullable_ty(),
        ("Console", "read_password") => s.nullable_ty(),
        ("Console", "clear") => v,
        ("Process", "exit") => v,
        ("Http", "get") => s,
        ("Http", "post") => s,
        ("Url", "parse") => Ty::Dict(Box::new(Ty::Str), Box::new(Ty::Unknown)),
        ("Tcp", "connect") => Ty::Handle,
        ("Tcp", "listen") => Ty::Handle,
        ("Channel", "new") => Ty::Handle,
        ("Channel", "send") => v,
        ("Channel", "recv") => Ty::Unknown,
        ("Mutex", "new") => Ty::Handle,
        ("Mutex", "lock") => b,
        ("Mutex", "unlock") => v,
        ("Atomic", "new") => Ty::Handle,
        ("Atomic", "add") => i,
        ("Atomic", "get") => i,
        ("Task", "sleep") => v,
        ("Log", "warn") | ("Log", "info") | ("Log", "error") | ("Log", "debug") => v,
        ("Console", "print") | ("Console", "println") | ("Console", "write_line") => v,
        ("Console", "read_line") => s.nullable_ty(),
        ("Assert", "equal") => v,
        ("Env", "get") => s,
        ("Os", "exit") => v,
        // ── BCL 第二批（2026-12-07）。这里一条都不能省：bcl_ret 返回 None 时
        // 调用表达式会被当成 void，`float y = Math.sqrt(9.0)` 直接报
        // "初值：要 float，得到 void"，等于新函数在语言层面不可用。
        ("Str", "upper") | ("Str", "lower") | ("Str", "substring") | ("Str", "char_at")
        | ("Str", "join") | ("Str", "trim_start") | ("Str", "trim_end") | ("Str", "reverse")
        | ("Str", "replace_first") | ("Str", "from_int") | ("Str", "from_float")
        | ("Str", "from_bool") | ("Str", "from_char_code") | ("Str", "pad_start")
        | ("Str", "pad_end") => s,
        ("Str", "len") | ("Str", "byte_len") | ("Str", "index_of") | ("Str", "last_index_of")
        | ("Str", "count") | ("Str", "char_code") | ("Str", "parse_int") | ("Str", "to_int") => i,
        ("Str", "parse_float") => Ty::Float(FloatW::F64),
        ("Str", "contains") | ("Str", "starts_with") | ("Str", "ends_with")
        | ("Str", "is_digit") | ("Str", "is_alpha") => b,
        // Math：abs/min/max/clamp/sign/pow 的返回类型跟着入参走，只能 Unknown
        ("Math", "abs") | ("Math", "min") | ("Math", "max") | ("Math", "clamp")
        | ("Math", "sign") | ("Math", "pow") => Ty::Unknown,
        ("Math", "floor") | ("Math", "ceil") | ("Math", "round") | ("Math", "trunc")
        | ("Math", "gcd") => i,
        ("Math", "sqrt") | ("Math", "log") | ("Math", "log10") | ("Math", "exp")
        | ("Math", "sin") | ("Math", "cos") | ("Math", "tan") | ("Math", "pi")
        | ("Math", "e") => Ty::Float(FloatW::F64),
        ("List", "append") | ("List", "concat") | ("List", "slice") | ("List", "reverse")
        | ("List", "remove_at") | ("List", "insert") | ("List", "unique")
        | ("List", "range") => Ty::List(Box::new(Ty::Unknown)),
        ("List", "push") => v,
        ("List", "index_of") | ("List", "len") => i,
        ("List", "sum") | ("List", "min") | ("List", "max") => Ty::Unknown,
        ("List", "contains") => b,
        ("List", "join") => s,
        ("Map", "new") => Ty::Dict(Box::new(Ty::Unknown), Box::new(Ty::Unknown)),
        ("Map", "contains") => b,
        ("Map", "values") | ("Map", "entries") => Ty::List(Box::new(Ty::Unknown)),
        ("Map", "clear") => v,
        ("Map", "len") => i,
        ("Map", "get_or") => Ty::Unknown,
        ("Set", "of") | ("Set", "add") | ("Set", "remove") | ("Set", "intersect")
        | ("Set", "difference") | ("Set", "to_list") => Ty::List(Box::new(Ty::Unknown)),
        ("Set", "contains") | ("Set", "is_subset") => b,
        ("Set", "len") => i,
        ("Fs", "exists") | ("Fs", "is_file") | ("Fs", "is_dir") => b,
        ("Fs", "mkdir") | ("Fs", "mkdir_all") | ("Fs", "remove") | ("Fs", "remove_dir_all")
        | ("Fs", "copy") | ("Fs", "rename") => v,
        ("Fs", "size") | ("Fs", "modified") => i,
        ("Fs", "temp_dir") | ("Fs", "cwd") => s,
        ("Path", "dirname") | ("Path", "basename") | ("Path", "ext") | ("Path", "stem")
        | ("Path", "absolute") | ("Path", "with_ext") | ("Path", "sep") => s,
        ("Path", "is_abs") => b,
        ("Io", "read_lines") => list_str,
        ("Io", "write_lines") | ("Io", "delete") => v,
        ("Io", "size") => i,
        ("Json", "is_valid") => b,
        ("Json", "pretty") => s,
        ("Json", "get") => Ty::Unknown,
        ("Time", "epoch") | ("Time", "from_epoch") | ("Time", "add_seconds")
        | ("Time", "diff_seconds") => i,
        ("Time", "parts") => Ty::Dict(Box::new(Ty::Str), Box::new(i)),
        ("Codec", "hex_enc") | ("Codec", "url_enc") | ("Codec", "url_dec") => s,
        ("Codec", "hex_dec") => Ty::Bytes,
        ("Hash", "sha1") => s,
        ("Hash", "crc32") => i,
        ("Crypto", "random_bytes") => Ty::Bytes,
        ("Bytes", "of") | ("Bytes", "concat") | ("Bytes", "slice") | ("Bytes", "from_list") => {
            Ty::Bytes
        }
        ("Bytes", "to_str") | ("Bytes", "hex") => s,
        ("Bytes", "len") | ("Bytes", "get") => i,
        ("Bytes", "to_list") => Ty::List(Box::new(i)),
        ("Env", "set") => v,
        ("Env", "cwd") | ("Env", "home") => s,
        ("Env", "args") | ("Cli", "args") | ("Process", "args") => list_str,
        ("Os", "platform") | ("Os", "arch") => s,
        ("Os", "pid") => i,
        ("Process", "run") => i,
        ("Process", "output") => s,
        ("Cli", "has_flag") => b,
        ("Cli", "option") => s,
        ("Regex", "is_match") | ("Regex", "is_valid") => b,
        ("Regex", "find_all") => list_str,
        ("Num", "parse") => i,
        ("Num", "parse_float") => Ty::Float(FloatW::F64),
        _ => {
            // 其余返回 void 的也常见（Log.*、List.* 的写操作）
            if name.starts_with("log") || name.starts_with("print") {
                v
            } else {
                return None;
            }
        }
    })
}

/// 未使用但保留：变量结构里会用到集合字面量的元素类型比对。
#[allow(dead_code)]
fn unify(a: &Ty, b: &Ty) -> Ty {
    if a == b {
        a.clone()
    } else if a.is_error() {
        b.clone()
    } else if b.is_error() {
        a.clone()
    } else {
        Ty::Unknown
    }
}

#[allow(dead_code)]
fn _hashset_marker(_: &HashSet<String>) {}

// ── 6.5：析构里的已关闭句柄（K-M021）────────────────────────────────────
//
// 这条检查只在 deinit 里做，理由很实在：别处 close 完再 open 一遍是正常写法，
// 而析构是"最后一段必然要跑的清理路径"，在那里碰到一个自己刚关掉的句柄，
// 一定是关早了一步。运行期也有兜底（句柄 close 后落 Closed 标记，再用报
// OSError），编译期这一层是为了让它根本跑不到那一步。
impl<'a> Sem<'a> {
    fn check_deinit_closed(&mut self, f: &Func) {
        let Some(body) = &f.body else { return };
        let mut closed: Vec<String> = Vec::new();
        let stmts = body.stmts.clone();
        self.walk_deinit(&stmts, &mut closed);
    }

    fn walk_deinit(&mut self, stmts: &[Stmt], closed: &mut Vec<String>) {
        for st in stmts {
            // 1. 这一句是不是把某个句柄关掉了
            let mut did_close = false;
            if let Stmt::Expr(e) = st {
                if let Some(name) = close_target(e) {
                    did_close = true;
                    // 重复 close 是幂等的（运行期也不报错），只记一次
                    if !closed.contains(&name) {
                        closed.push(name);
                    }
                }
            }
            // 2. 不是 close 的语句：看有没有用到前面关掉的句柄
            if !did_close {
                let mut used = Vec::new();
                stmt_uses(st, &mut used);
                // `h = ...` 是重开，不算"用"
                if let Stmt::Assign { target, op, .. } = st {
                    if op == "=" {
                        if let Some(n) = expr_name(target) {
                            used.retain(|u| *u != n);
                        }
                    }
                }
                let line = stmt_line(st);
                for n in used {
                    if closed.contains(&n) {
                        self.err(
                            line,
                            1,
                            "K-M021",
                            format!("{n} 在前面已经关闭：析构里访问已关闭句柄会失败，判 closed 或别在这里关"),
                        );
                    }
                }
            }
            // 3. 进分支：关闭状态带进去，但不带回来（只有必然执行的关闭才算数）
            let mut inner = closed.clone();
            for b in stmt_blocks(st) {
                self.walk_deinit(&b.stmts, &mut inner);
            }
            // 4. 重新赋值 = 重开
            if let Stmt::Assign { target, op, .. } = st {
                if op == "=" {
                    if let Some(n) = expr_name(target) {
                        closed.retain(|c| *c != n);
                    }
                }
            }
        }
    }
}

/// 能当"被关掉的东西"写的表达式：变量名，或 `self.字段`
fn expr_name(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Ident(n) => Some(n.clone()),
        ExprKind::Field(b, f) if matches!(b.kind, ExprKind::SelfRef) => Some(format!("self.{f}")),
        _ => None,
    }
}

/// `h.close()` 或 `close(h)` —— 返回被关掉的那个名字
fn close_target(e: &Expr) -> Option<String> {
    let ExprKind::Call(callee, args) = &e.kind else {
        return None;
    };
    if let ExprKind::Field(recv, m) = &callee.kind {
        if m == "close" {
            return expr_name(recv);
        }
    }
    if let ExprKind::Ident(n) = &callee.kind {
        if n == "close" && args.len() == 1 {
            return expr_name(&args[0]);
        }
    }
    None
}

/// 语句里直接出现的名字（不往嵌套块里挖，嵌套块由 walk_deinit 递归处理）
fn stmt_uses(st: &Stmt, out: &mut Vec<String>) {
    match st {
        Stmt::Decl { value, .. } | Stmt::Infer { value, .. } | Stmt::VarDecl { value, .. } => {
            expr_uses(value, out)
        }
        Stmt::Assign { target, value, .. } => {
            expr_uses(target, out);
            expr_uses(value, out);
        }
        Stmt::If { cond, .. } | Stmt::While { cond, .. } | Stmt::ForClassic { cond, .. } => {
            expr_uses(cond, out)
        }
        Stmt::ForIn { iter, .. } => expr_uses(iter, out),
        Stmt::Match { subject, .. } => expr_uses(subject, out),
        Stmt::Throw(Some(e), _) | Stmt::Return(Some(e), _) => expr_uses(e, out),
        Stmt::Expr(e) => expr_uses(e, out),
        Stmt::With { expr, .. } => expr_uses(expr, out),
        Stmt::Assert { cond, msg, .. } => {
            expr_uses(cond, out);
            if let Some(m) = msg {
                expr_uses(m, out);
            }
        }
        _ => {}
    }
}

fn expr_uses(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Ident(n) => out.push(n.clone()),
        ExprKind::Field(b, f) => {
            if matches!(b.kind, ExprKind::SelfRef) {
                out.push(format!("self.{f}"));
            } else {
                expr_uses(b, out);
            }
        }
        ExprKind::Call(c, args) => {
            expr_uses(c, out);
            for a in args {
                expr_uses(a, out);
            }
        }
        ExprKind::New(_, args) => {
            for a in args {
                expr_uses(a, out);
            }
        }
        ExprKind::Index(a, b) => {
            expr_uses(a, out);
            expr_uses(b, out);
        }
        ExprKind::Unary(_, a)
        | ExprKind::Await(a)
        | ExprKind::Cast(a, _, _)
        | ExprKind::NotNull(a)
        | ExprKind::Is(a, _) => expr_uses(a, out),
        ExprKind::Binary(_, a, b) => {
            expr_uses(a, out);
            expr_uses(b, out);
        }
        ExprKind::Ternary(a, b, c) => {
            expr_uses(a, out);
            expr_uses(b, out);
            expr_uses(c, out);
        }
        ExprKind::Tuple(v) | ExprKind::List(v) => {
            for a in v {
                expr_uses(a, out);
            }
        }
        ExprKind::Dict(v) => {
            for (k, val) in v {
                expr_uses(k, out);
                expr_uses(val, out);
            }
        }
        _ => {}
    }
}

fn stmt_line(st: &Stmt) -> u32 {
    match st {
        Stmt::Decl { line, .. }
        | Stmt::Infer { line, .. }
        | Stmt::VarDecl { line, .. }
        | Stmt::Assign { line, .. }
        | Stmt::If { line, .. }
        | Stmt::While { line, .. }
        | Stmt::ForClassic { line, .. }
        | Stmt::ForIn { line, .. }
        | Stmt::Match { line, .. }
        | Stmt::Try { line, .. }
        | Stmt::With { line, .. }
        | Stmt::Assert { line, .. } => *line,
        Stmt::Throw(_, l)
        | Stmt::Return(_, l)
        | Stmt::Break(_, l)
        | Stmt::Continue(_, l)
        | Stmt::Group(_, l)
        | Stmt::Block(_, l) => *l,
        Stmt::Expr(e) => e.line,
        Stmt::LocalFunc(f) => f.line,
    }
}

/// 语句直接带的块（不递归取子块，子块在 walk_deinit 里自然继续往下走）
fn stmt_blocks(st: &Stmt) -> Vec<&Block> {
    let mut out = Vec::new();
    match st {
        Stmt::If { then, els, .. } => {
            out.push(then);
            if let Some(e) = els {
                out.extend(stmt_blocks(e));
            }
        }
        Stmt::While { body, .. } => out.push(body),
        Stmt::ForClassic {
            init, step, body, ..
        } => {
            out.extend(stmt_blocks(init));
            out.extend(stmt_blocks(step));
            out.push(body);
        }
        Stmt::ForIn { body, .. } => out.push(body),
        Stmt::Match { arms, .. } => {
            for (_, b) in arms {
                out.push(b);
            }
        }
        Stmt::Try {
            body,
            catches,
            finally,
            ..
        } => {
            out.push(body);
            for (_, _, b) in catches {
                out.push(b);
            }
            if let Some(f) = finally {
                out.push(f);
            }
        }
        Stmt::With { body, .. } => out.push(body),
        Stmt::Group(b, _) | Stmt::Block(b, _) => out.push(b),
        _ => {}
    }
    out
}
