//! AST → UMBX 代码生成（规范 14.1、14.3、14.4）。
//!
//! 目标是一台栈式机，28 条指令里没有算术、没有取下标，这两类都通过 `call.ext`
//! 走运行时内建（`num.add`、`idx.get` 这类符号）。这样加功能不必动指令集，
//! 也是 14.5"同一大版本内只增指令"的自然延伸。
//!
//! 三个格式上的补充，规范 0.4 要记：
//! 一，函数表（14.2 未列）。`call` 的操作数是"函数索引"，没有表就落不了地。
//! 二，`call.virt` 的第二个操作数在 14.3 写作"方法序号"，没说实参个数；这里取
//!    （方法序号，实参个数）。
//! 三，`catch.enter` 的操作数取处理器入口的指令下标（u16），不是表索引。

use crate::ast::{self, Block, Expr, ExprKind, Item, Member, Pattern, Stmt, Type};
use crate::gc::Policy;
use crate::umbx::{self as ub, Instr, CMP_EQ, CMP_GE, CMP_GT, CMP_LE, CMP_LT, CMP_NE};
use std::collections::{HashMap, HashSet};

/// 代码生成阶段的一条失败：位置 + 说明。
///
/// 到了这一层还能失败的，基本是“检查期漏掉的不变量”，所以文案要写清是编译器的问题。
pub struct Fail {
    pub line: u32,
    pub col: u32,
    pub msg: String,
}

struct KindInfo {
    bases: Vec<String>,
    fields: Vec<(String, u16)>,
    /// 字段的声明类型名（10.2 的 TypeInfo 分析要用；只放外层名字，泛型参数不含）
    field_tys: Vec<(String, String)>,
    /// 字段类型渲染成整串（`list<Rec>`、`N?`），给"按静态类型定位字段"用
    field_full: HashMap<String, String>,
    /// 10.1：类型所在的 space 声明的策略
    policy: Policy,
    /// 10.2：TypeInfo.flags 里的 CYCLE —— 只有这种类型发 new.escrow
    cycle: bool,
    has_ctor: bool,
    is_static: bool,
    /// 6.6 属性访问器读到的属性名（`def get celsius` 里的 celsius）
    gets: Vec<String>,
    sets: Vec<String>,
}

/// 10.4 跨策略边界的两条指令
#[derive(Clone, Copy)]
enum Cross {
    ExtIn,
    Pin,
}

struct LoopCtx {
    breaks: Vec<usize>,
    /// continue 跳到哪条指令；回填时才知道具体位置，所以用"已就位的目标下标"。
    continue_to: Option<usize>,
    continue_fix: Vec<usize>,
    /// 7.2：循环前的标签，`break outer;` 用它定位到第几层
    label: Option<String>,
}

struct FnBuild {
    name: String,
    argc: u8,
    params: Vec<String>,
    locals: u16,
    scopes: Vec<HashMap<String, u16>>,
    code: Vec<Instr>,
    loops: Vec<LoopCtx>,
    self_kind: Option<String>,
    lines: Vec<(u32, u32)>,
    /// 14.4 的局部变量名表：(槽号, 名字)，出作用域也不删，调试时按槽号回名字
    names: Vec<(u16, String)>,
    /// (catch.enter 指令下标, 处理器在函数内代码里的局部下标)
    catch_patches: Vec<(usize, usize)>,
    /// 与 params 对齐的默认值（5.2：默认值必须是编译期常量，调用处就地展开）
    defaults: Vec<Option<ast::Expr>>,
    /// 与 params 对齐的声明类型名（重载解析按它比）
    ptys: Vec<String>,
    /// 5.2 可变参数在 params 里的下标，没有就是 -1
    variadic_at: i32,
    /// 8.3：包住当前语句的 finally 块，以及进入它时的循环层数
    finallys: Vec<(ast::Block, usize)>,
    /// 正在编译的 catch 体所属 try 的 finally 下标（重抛时只跑它）
    catch_finally: Vec<usize>,
    /// 8.4：当前所在 catch 体的错误变量槽，`throw;` 用它重抛
    catch_vars: Vec<u16>,
    /// 5.5：按引用捕获的外层变量名 → 装着值的单元素列表槽（写操作落到 box 里）
    refs: HashMap<String, u16>,
    /// 5.5：本函数里被 `&name` 点名按引用捕获的局部变量，声明时就装进盒子
    amp: HashSet<String>,
    /// 槽号 → 声明类型名（只有推得出来才记）。
    ///
    /// 用映射而不是与 `locals` 平行的数组：`drop_slot` 这类地方直接抬 `locals`
    /// 不经过 `declare`，平行数组迟早错位，错位后"类型看着有、其实是别人的"，
    /// 比没有还糟。
    local_tys: HashMap<u16, String>,
    /// 本函数的返回类型名（不是 kind 就空着），给 `kind_of` 推方法返回值用
    ret_ty: String,
}

impl FnBuild {
    fn new(name: String, params: Vec<String>, self_kind: Option<String>) -> FnBuild {
        FnBuild {
            name,
            argc: params.len() as u8,
            params,
            locals: 0,
            scopes: vec![HashMap::new()],
            code: Vec::new(),
            loops: Vec::new(),
            self_kind,
            lines: Vec::new(),
            names: Vec::new(),
            catch_patches: Vec::new(),
            defaults: Vec::new(),
            ptys: Vec::new(),
            variadic_at: -1,
            finallys: Vec::new(),
            catch_finally: Vec::new(),
            catch_vars: Vec::new(),
            refs: HashMap::new(),
            amp: HashSet::new(),
            local_tys: HashMap::new(),
            ret_ty: String::new(),
        }
    }
}

/// 5.5 局部函数的登记项：模块函数序号 + 按值捕获的名字 + 按引用捕获的名字。
type LocalFnEntry = (u32, Vec<String>, Vec<String>);

/// 一个模块的生成器状态：常量池、函数表、类型表、字段编号、当前函数缓冲。
///
/// 字段编号是全局单调的（同一个字段名在所有类型里共用一个 u16 槽），
/// 这样 `get.field` 只带一个编号，不用带类型。
pub struct Gen {
    consts: Vec<String>,
    cmap: HashMap<String, u16>,
    funcs: Vec<FnBuild>,
    fmap: HashMap<String, u32>,
    kinds: HashMap<String, KindInfo>,
    field_idx: HashMap<String, u16>,
    next_field: u16,
    static_kinds: Vec<String>,
    cur: FnBuild,
    diags: Vec<Fail>,
    gc: ub::Gc,
    /// 5.5 局部函数：名字 → (模块函数序号, 捕获的变量名)
    local_fns: Vec<HashMap<String, LocalFnEntry>>,
    /// 10.2：类型 → 簇站点号
    site_ids: HashMap<String, u16>,
    /// 16.3：`@test` 函数的名字（finish 时换成函数表下标）
    test_names: Vec<String>,
    /// 9.1：async 函数序号：调用它们得到 Task，不就地跑
    async_fns: std::collections::HashSet<u32>,
    /// 9.1/9.5：第一遍收下的 async 函数全名（还没换成函数下标）
    async_qnames: std::collections::HashSet<String>,
    /// 11 章：外部符号表 + 名字到下标
    externs: Vec<ub::ExternSym>,
    extern_ids: HashMap<String, u16>,
    /// 48：`import f from 别名` 引入的外部函数按**裸名**调用（不写 `别名.f`）。
    /// 只收 lib 形如路径/文件名的那些（带 `.` 或 `/`），传统 `extern space X`
    /// 仍要求 `X.f(...)`，两种写法互不影响。
    imported: HashMap<String, u16>,
    /// 11.2：与 `externs` 同下标，记每个形参的 Krait 类型名（判结构体按值传要用）
    extern_tys: Vec<Vec<String>>,
    /// 11.2：每个外部符号的返回类型名（void 为空串），用来判断是否结构体返回
    extern_rets: Vec<String>,
    /// 11.2：`assert sizeof(X) == N` 登记的尺寸，按值传时按它算槽数
    size_asserts: HashMap<String, u32>,
    /// 5.4：全限定名 → const 的初值表达式（`Space.NAME` / 模块级 `NAME`）
    const_vals: HashMap<String, Expr>,
    /// 5.4：全局变量名（含全限定名）→ 类型名。运行期用 `global.get/set.<name>` 存取。
    globals: HashMap<String, String>,
    /// const 展开的递归深度，防止 `const A = B; const B = A;` 死循环
    const_depth: u32,
}

/// 编译一个模块到 UMBX：入口是 `main`（没有就用第一个函数）。
///
/// 返回 `Err(Vec<Fail>)` 时表示生成期撞到不变量破坏，调用方要按“编译器错误”报，
/// 而不是当成用户代码错。
pub fn compile(_file: &str, m: &ast::Module) -> Result<ub::Module, Vec<Fail>> {
    let gc = match m.gc {
        ast::Gc::Verdict => ub::Gc::Verdict,
        ast::Gc::ArcGc => ub::Gc::ArcGc,
    };
    let mut g = Gen {
        consts: Vec::new(),
        cmap: HashMap::new(),
        funcs: Vec::new(),
        fmap: HashMap::new(),
        kinds: HashMap::new(),
        field_idx: HashMap::new(),
        next_field: 0,
        static_kinds: Vec::new(),
        cur: FnBuild::new(String::new(), Vec::new(), None),
        diags: Vec::new(),
        gc,
        local_fns: vec![HashMap::new()],
        site_ids: HashMap::new(),
        test_names: Vec::new(),
        async_fns: std::collections::HashSet::new(),
        async_qnames: std::collections::HashSet::new(),
        externs: Vec::new(),
        extern_ids: HashMap::new(),
        imported: HashMap::new(),
        extern_tys: Vec::new(),
        extern_rets: Vec::new(),
        size_asserts: HashMap::new(),
        const_vals: HashMap::new(),
        globals: HashMap::new(),
        const_depth: 0,
    };
    g.collect(&m.items, "");
    g.analyze_types();
    if !g.diags.is_empty() {
        return Err(g.diags);
    }
    // 9.1/9.5：async 函数表在第一遍之后一次算清（重载项带 `|序号` 后缀，按基名比）。
    for (k, idx) in g.fmap.clone() {
        let base = k.split('|').next().unwrap_or(&k).to_string();
        if g.async_qnames.contains(&base) {
            g.async_fns.insert(idx);
        }
    }
    g.emit_all(&m.items, "");
    g.emit_globals_init(&m.items, "");
    if !g.diags.is_empty() {
        return Err(g.diags);
    }
    Ok(g.finish())
}

impl Gen {
    // ---------- 常量池 ----------
    fn kconst(&mut self, s: &str) -> u16 {
        if let Some(i) = self.cmap.get(s) {
            return *i;
        }
        let i = self.consts.len() as u16;
        self.consts.push(s.to_string());
        self.cmap.insert(s.to_string(), i);
        i
    }

    /// 2.3：字节串进字符串常量池时用"一字节一字符"的可逆映射。
    /// 这样常量池仍然只有一张表、UMBX 格式不用动版本；VM 的 const.bstr
    /// 按同一个映射还原成字节（vm.rs::Instr::ConstBytes）。
    fn kbytes(&mut self, b: &[u8]) -> u16 {
        let s: String = b.iter().map(|x| *x as char).collect();
        self.kconst(&s)
    }

    fn fail(&mut self, line: u32, col: u32, msg: impl Into<String>) {
        self.diags.push(Fail {
            line,
            col,
            msg: msg.into(),
        });
    }

    /// 名字 → 函数下标：先精确，再按「以 `.名字` 结尾」唯一匹配（`dbl` → `T.B2.dbl`）。
    fn func_index(&self, n: &str) -> Option<u32> {
        if let Some(fi) = self.fmap.get(n) {
            return Some(*fi);
        }
        let hits: Vec<u32> = self
            .fmap
            .iter()
            .filter(|(k, _)| k.ends_with(&format!(".{n}")))
            .map(|(_, v)| *v)
            .collect();
        if hits.len() == 1 {
            Some(hits[0])
        } else {
            None
        }
    }

    // ---------- 第一遍：收集签名、类型与字段 ----------
    fn collect(&mut self, items: &[Item], prefix: &str) {
        let policy = match self.gc {
            ub::Gc::Verdict => Policy::Verdict,
            ub::Gc::ArcGc => Policy::ArcGc,
        };
        self.collect_in(items, prefix, policy)
    }

    fn collect_in(&mut self, items: &[Item], prefix: &str, policy: Policy) {
        for it in items {
            match it {
                Item::Space {
                    name, items, gc, ..
                } => {
                    let p = format!("{prefix}{name}.");
                    // 10.1：策略可以下放到 space（`space legacy gc = arc-gc { ... }`）
                    let sub = match gc {
                        Some(ast::Gc::ArcGc) => Policy::ArcGc,
                        Some(ast::Gc::Verdict) => Policy::Verdict,
                        None => policy,
                    };
                    self.collect_in(items, &p, sub);
                }
                // 5.4：const 是编译期常量，登记初值，用的时候就地展开
                Item::Const { name, value, .. } => {
                    self.const_vals
                        .insert(format!("{prefix}{name}"), value.clone());
                }
                // 5.4：可变全局占运行期存储，登记名字与类型
                Item::Global { name, ty, .. } => {
                    let key = format!("{prefix}{name}");
                    self.globals.insert(key, ty.name.clone());
                    // 短名也登记：同一个 space 内直接写名字，跨 space 写全限定名。
                    self.globals
                        .entry(name.clone())
                        .or_insert_with(|| ty.name.clone());
                }
                // 7.3：枚举变体也是编译期常量，`Color.Red` 展开成序号
                Item::Enum {
                    name, variants, line, ..
                } => {
                    for (i, v) in variants.iter().enumerate() {
                        let e = Expr {
                            kind: ExprKind::Int(i.to_string()),
                            line: *line,
                            col: 1,
                        };
                        self.const_vals
                            .insert(format!("{prefix}{name}.{v}"), e.clone());
                        // 同一个 space 里写短名 `Color.Red` 也要能用（sema 的天花板同理）
                        self.const_vals
                            .entry(format!("{name}.{v}"))
                            .or_insert(e);
                    }
                }
                Item::Kind {
                    name,
                    is_static,
                    bases,
                    members,
                    ..
                } => {
                    let mut info = KindInfo {
                        bases: bases.iter().map(|t| t.name.clone()).collect(),
                        fields: Vec::new(),
                        field_tys: Vec::new(),
                        field_full: HashMap::new(),
                        policy,
                        cycle: false,
                        has_ctor: false,
                        is_static: *is_static,
                        gets: Vec::new(),
                        sets: Vec::new(),
                    };
                    for m in members {
                        match m {
                            Member::Field {
                                name: fname, ty, ..
                            } => {
                                let key = format!("{name}.{fname}");
                                let idx = self.next_field;
                                self.next_field += 1;
                                self.field_idx.insert(key, idx);
                                info.fields.push((fname.clone(), idx));
                                info.field_tys.push((fname.clone(), ty.name.clone()));
                                info.field_full.insert(fname.clone(), ty_text(ty));
                            }
                            Member::Method(f) => {
                                if let Some(prop) = f.name.strip_prefix("get ") {
                                    info.gets.push(prop.to_string());
                                } else if let Some(prop) = f.name.strip_prefix("set ") {
                                    info.sets.push(prop.to_string());
                                }
                            }
                            Member::Ctor(_) => info.has_ctor = true,
                            _ => {}
                        }
                    }
                    if *is_static {
                        self.static_kinds.push(name.clone());
                    }
                    self.kinds.insert(name.clone(), info);
                    // 方法
                    for m in members {
                        match m {
                            Member::Ctor(f) => {
                                let q = format!("{name}.__init");
                                if f.is_async {
                                    self.async_qnames.insert(q.clone());
                                }
                                self.add_sig(q, f, Some(name.clone()));
                            }
                            Member::Method(f) | Member::Deinit(f) => {
                                let q = format!("{name}.{}", f.name);
                                if f.is_async {
                                    self.async_qnames.insert(q.clone());
                                }
                                self.add_sig(q, f, Some(name.clone()));
                            }
                            _ => {}
                        }
                    }
                }
                Item::Interface { members, .. } => {
                    for m in members {
                        if let Member::Method(f) = m {
                            if f.body.is_some() {
                                let q = format!("{prefix}{}", f.name);
                                self.add_sig(q, f, None);
                            }
                        }
                    }
                }
                Item::Func(f) => {
                    let q = format!("{prefix}{}", f.name);
                    // 9.1/9.5：async 身份在第一遍就登记，别再等到 emit_fn ——
                    // 主函数先于 async 函数发射时，调用点会错编成同步 call。
                    if f.is_async {
                        self.async_qnames.insert(q.clone());
                    }
                    self.add_sig(q, f, None);
                }
                Item::Extern {
                    abi,
                    space: sp,
                    funcs,
                    ..
                } => {
                    if abi != "c" && abi != "stdcall" {
                        self.fail(
                            0,
                            1,
                            format!("11.1：只接受 \"c\"，`{abi}` 不认识（64 位下 stdcall 等同 c）"),
                        );
                    }
                    for f in funcs {
                        let yes: Vec<String> = f.params.iter().map(|p| p.ty.name.clone()).collect();
                        let mut params: Vec<u8> = f
                            .params
                            .iter()
                            .map(|p| self.extern_width(&p.ty.name))
                            .collect();
                        // 11.2：结构体返回 >8 字节时，隐藏的缓冲区指针排在第 0 个实参
                        if let Some(t) = f.ret.as_ref() {
                            if self.kinds.contains_key(&t.name)
                                && self.size_asserts.get(&t.name).copied().unwrap_or(0) > 8
                            {
                                params.insert(0, ub::W_PTRBUF);
                            }
                        }
                        let ret = f
                            .ret
                            .as_ref()
                            .map(|t| self.extern_ret_width(&t.name))
                            .unwrap_or(ub::W_VOID);
                        let id = self.externs.len() as u16;
                        self.externs.push(ub::ExternSym {
                            lib: sp.clone(),
                            name: f.name.clone(),
                            params,
                            ret,
                            errno: f.attrs.iter().any(|a| a == "errno"),
                        });
                        self.extern_tys.push(yes);
                        self.extern_rets
                            .push(f.ret.as_ref().map(|t| t.name.clone()).unwrap_or_default());
                        self.extern_ids.insert(format!("{sp}.{}", f.name), id);
                        self.extern_ids
                            .insert(format!("{prefix}{sp}.{}", f.name), id);
                        // 48：来自 `import f from 别名` 的 extern（lib 是 DLL 路径）
                        // 额外登记裸名，调用处直接写 `f(...)`。
                        if sp.contains('.') || sp.contains('/') || sp.contains('\\') {
                            self.imported.insert(f.name.clone(), id);
                        }
                    }
                }
                Item::SizeAssert { name, size, .. } => {
                    self.size_asserts.insert(name.clone(), *size);
                }
                _ => {}
            }
        }
    }

    /// 11.2：外部形参的宽度。结构体 ≤8 字节占一槽、9..16 占两槽、超过 16 走指针。
    fn extern_width(&self, ty: &str) -> u8 {
        if self.kinds.contains_key(ty) {
            let size = self.size_asserts.get(ty).copied().unwrap_or(0) as u64;
            return if size <= 8 {
                ub::W_STRUCT1
            } else {
                // MS x64：>8 字节的结构体一律传"指向副本的指针"（语义仍是按值）
                ub::W_STRUCT2
            };
        }
        extern_width(ty)
    }

    /// 11.2：外部函数的返回宽度。结构体 ≤8 字节在 RAX 里返回；>8 字节按 MS x64
    /// 走 sret —— caller 传隐藏的缓冲区指针，callee 返回 void，所以这里给 W_VOID。
    fn extern_ret_width(&self, ty: &str) -> u8 {
        if self.kinds.contains_key(ty) {
            let size = self.size_asserts.get(ty).copied().unwrap_or(0) as u64;
            return if size <= 8 { ub::W_STRUCT1 } else { ub::W_VOID };
        }
        extern_width(ty)
    }

    /// 11.2：把 callee 填好的缓冲区拆回 Krait 结构体对象（栈上已有缓冲区）。
    fn emit_struct_unpack(&mut self, kind: &str) {
        let fields: Vec<(String, String)> = self
            .kinds
            .get(kind)
            .map(|k| k.field_tys.clone())
            .unwrap_or_default();
        let t = self.declare(&format!("$retbuf{}", self.cur.locals));
        self.store_local(t);
        let k = self.kconst(kind);
        self.cur.code.push(Instr::New(k));
        let o = self.declare(&format!("$retobj{}", self.cur.locals));
        self.store_local(o);
        let mut off = 0usize;
        for (fname, fty) in fields.iter() {
            let idx = self.find_field(kind, fname).unwrap_or(0);
            let tag = pack_tag(fty);
            let w: usize = tag.trim_start_matches('b').parse().unwrap_or(8);
            off = off.div_ceil(w) * w;
            self.cur.code.push(Instr::Load(o));
            self.cur.code.push(Instr::Load(t));
            self.cur.code.push(Instr::ConstI(off as i64));
            let tk = self.kconst(tag);
            self.cur.code.push(Instr::ConstS(tk));
            let f = self.kconst("ffi.unpack_field/3");
            self.cur.code.push(Instr::CallExt(f as u32));
            self.cur.code.push(Instr::FieldSet(idx));
            off += w;
        }
        self.cur.code.push(Instr::Load(o));
    }

    /// 11.2：把结构体按声明顺序摊成 `值, 宽度标签` 的对，`CallExt("ffi.packbuf")` 再打成一串字节。
    fn emit_struct_pack(&mut self, arg: &Expr, kind: &str) -> usize {
        let fields: Vec<(String, String)> = self
            .kinds
            .get(kind)
            .map(|k| k.field_tys.clone())
            .unwrap_or_default();
        let mut n = 0usize;
        for (_fname, fty) in fields.iter() {
            let idx = self.find_field(kind, _fname).unwrap_or(0);
            self.expr(arg, None);
            self.cur.code.push(Instr::FieldGet(idx));
            let tag = pack_tag(fty);
            let k = self.kconst(tag);
            self.cur.code.push(Instr::ConstS(k));
            n += 1;
        }
        let s = self.kconst(&format!("ffi.packbuf/{}", n * 2));
        self.cur.code.push(Instr::CallExt(s as u32));
        let size = self.size_asserts.get(kind).copied().unwrap_or(0) as usize;
        size.div_ceil(8)
    }

    /// 11.2：按值传的结构体实参 —— ≤8 字节取成一个整数槽；>8 字节按 MS x64 ABI
    /// 传"指向副本的指针"，所以直接把打包好的缓冲区当槽值。
    fn emit_struct_slots(&mut self, arg: &Expr, kind: &str) {
        let size = self.size_asserts.get(kind).copied().unwrap_or(0) as usize;
        let _ = self.emit_struct_pack(arg, kind);
        let tmp = self.declare(&format!("$pack{}", self.cur.locals));
        self.store_local(tmp);
        self.cur.code.push(Instr::Load(tmp));
        if size <= 8 {
            self.cur.code.push(Instr::ConstI(0));
            let f = self.kconst("ffi.word/2");
            self.cur.code.push(Instr::CallExt(f as u32));
        }
    }

    /// 10.2 的 TypeInfo 分析：算 CYCLE 类型并给每个类型一个稳定的簇站点号。
    ///
    /// 判环只看字段的声明类型：类型 A 的字段能走回 A，A 就是 CYCLE。
    /// （指针环、容器里的环要靠运行期，编译期先把直接与间接的字段环算出来。）
    fn analyze_types(&mut self) {
        let mut edges: HashMap<String, Vec<String>> = HashMap::new();
        for (k, info) in &self.kinds {
            let mut to = Vec::new();
            for (_, t) in &info.field_tys {
                if self.kinds.contains_key(t) && !to.contains(t) {
                    to.push(t.clone());
                }
            }
            edges.insert(k.clone(), to);
        }
        let mut cyclic: Vec<String> = Vec::new();
        for k in self.kinds.keys() {
            let mut seen: HashSet<String> = HashSet::new();
            let mut stack: Vec<String> = edges.get(k).cloned().unwrap_or_default();
            while let Some(n) = stack.pop() {
                if &n == k {
                    cyclic.push(k.clone());
                    break;
                }
                if !seen.insert(n.clone()) {
                    continue;
                }
                if let Some(next) = edges.get(&n) {
                    stack.extend(next.iter().cloned());
                }
            }
        }
        for k in cyclic {
            if let Some(info) = self.kinds.get_mut(&k) {
                info.cycle = true;
            }
        }
        // 站点号按名字排序，保证同一份源码每次编译得到同一个号
        let mut names: Vec<String> = self.kinds.keys().cloned().collect();
        names.sort();
        for (i, n) in names.iter().enumerate() {
            self.site_ids.insert(n.clone(), i as u16);
        }
    }

    fn site_of(&self, kind: &str) -> u16 {
        self.site_ids.get(kind).copied().unwrap_or(0)
    }

    /// 字段名 → 所属 kind（跨 kind 唯一时才算数，10.4 的跨边界发射要用）
    fn owner_of_field(&self, field: &str) -> Option<(String, String, Policy)> {
        let mut hit: Option<(String, String, Policy)> = None;
        for (k, info) in &self.kinds {
            for (fname, fty) in &info.field_tys {
                if fname == field {
                    if hit.is_some() {
                        return None;
                    }
                    hit = Some((k.clone(), fty.clone(), info.policy));
                }
            }
        }
        hit
    }

    /// 10.4：判断一次字段写是不是跨策略边界，返回 (站点号, 走哪条指令)。
    fn cross_boundary(&self, field: &str) -> Option<(u16, Cross)> {
        let (owner, fty, owner_policy) = self.owner_of_field(field)?;
        let _ = owner;
        let target = self.kinds.get(&fty)?;
        if owner_policy == Policy::ArcGc && target.policy == Policy::Verdict && target.cycle {
            // ARC 持有 VERDICT 对象：算外部引用
            return Some((self.site_of(&fty), Cross::ExtIn));
        }
        if owner_policy == Policy::Verdict && target.policy == Policy::ArcGc {
            // VERDICT 持有 ARC 对象：把 ARC 对象钉成根
            return Some((self.site_of(&fty), Cross::Pin));
        }
        None
    }

    fn add_sig(&mut self, q: String, f: &ast::Func, self_kind: Option<String>) {
        // 5.3 重载：同名不同参数表的几份都收，第一份用原名，其余加 `|序号` 后缀
        let mut ord = 0usize;
        let mut key = q.clone();
        loop {
            if !self.fmap.contains_key(&key) {
                break;
            }
            // 已经有一份同样参数表的：视为重复定义，保留第一份
            if self
                .fmap
                .get(&key)
                .map(|i| {
                    let fb = &self.funcs[*i as usize];
                    let off = fb.params.len() - f.params.len();
                    fb.params.len() == f.params.len() + off
                        && f.params.iter().enumerate().all(|(k, p)| {
                            fb.ptys
                                .get(k + off)
                                .map(|t| *t == p.ty.name)
                                .unwrap_or(false)
                        })
                })
                .unwrap_or(false)
            {
                return;
            }
            ord += 1;
            key = format!("{q}|{ord}");
        }
        let mut params: Vec<String> = f.params.iter().map(|p| p.name.clone()).collect();
        if let Some(k) = &self_kind {
            // 方法把接收者当第 0 个参数；static kind 的成员全是静态，没有接收者
            let is_static = self.kinds.get(k).map(|i| i.is_static).unwrap_or(false);
            if !is_static {
                params.insert(0, String::from("self"));
            }
        }
        let idx = self.funcs.len() as u32;
        let mut fb = FnBuild::new(key.clone(), params, self_kind);
        // 默认值与 params 对齐（方法多出来的 self 位置给 None）
        if fb.params.first().map(|p| p == "self").unwrap_or(false) {
            fb.defaults.push(None);
            fb.ptys.push(String::from("self"));
        }
        for p in &f.params {
            fb.defaults.push(p.default.clone());
            fb.ptys.push(p.ty.name.clone());
        }
        // 5.2 可变参数的位置（调用处要把多余实参打包）
        for (i, p) in f.params.iter().enumerate() {
            if p.variadic {
                fb.variadic_at = (i + if fb.params.first().map(|x| x == "self").unwrap_or(false) {
                    1
                } else {
                    0
                }) as i32;
            }
        }
        self.funcs.push(fb);
        self.fmap.insert(key, idx);
    }

    fn emit_all(&mut self, items: &[Item], prefix: &str) {
        for it in items {
            match it {
                Item::Space { name, items, .. } => {
                    let p = format!("{prefix}{name}.");
                    self.emit_all(items, &p);
                }
                Item::Kind { name, members, .. } => {
                    let has_ctor = self.kinds.get(name).map(|k| k.has_ctor).unwrap_or(false);
                    for m in members {
                        match m {
                            Member::Ctor(f) => {
                                let q = format!("{name}.__init");
                                self.emit_fn(&q, f, Some(name.clone()));
                            }
                            Member::Method(f) | Member::Deinit(f) => {
                                let q = format!("{name}.{}", f.name);
                                self.emit_fn(&q, f, Some(name.clone()));
                            }
                            _ => {}
                        }
                    }
                    self.emit_field_defaults(name, members);
                    if !has_ctor {
                        self.emit_synth_ctor(name, members);
                    }
                }
                Item::Interface { .. } => {}
                Item::Enum { .. } => {}
                Item::Func(f) => {
                    let q = format!("{prefix}{}", f.name);
                    if f.attrs.iter().any(|a| a == "test") {
                        self.test_names.push(q.clone());
                    }
                    self.emit_fn(&q, f, None);
                }
                _ => {}
            }
        }
    }

    /// 5.4：全局变量的键（精确名优先，其次匹配全限定名的后缀）。
    fn global_key(&self, n: &str) -> Option<String> {
        if self.globals.contains_key(n) {
            return Some(n.to_string());
        }
        self.globals
            .keys()
            .find(|k| k.ends_with(&format!(".{n}")))
            .cloned()
    }

    /// 5.4：把模块级 `Var` 的初始化式编成一个 `__globals_init`，运行期在 main 之前跑。
    /// 顺序按声明顺序，后面的初始化式能看到前面的全局（与源码阅读顺序一致）。
    fn emit_globals_init(&mut self, items: &[ast::Item], prefix: &str) {
        let mut list: Vec<(String, ast::Type, ast::Expr)> = Vec::new();
        Self::collect_globals(items, prefix, &mut list);
        if list.is_empty() {
            return;
        }
        self.cur = FnBuild::new(
            String::from("__globals_init"),
            Vec::new(),
            Some(String::from("void")),
        );
        for (key, ty, value) in list {
            self.expr(&value, Some(&ty));
            let s = self.kconst(&format!("global.set.{key}/1"));
            self.cur.code.push(Instr::CallExt(s as u32));
        }
        self.cur.code.push(Instr::ConstNull);
        self.cur.code.push(Instr::Ret);
        let done = std::mem::replace(&mut self.cur, heap_stub());
        self.funcs.push(done);
    }

    fn collect_globals(
        items: &[ast::Item],
        prefix: &str,
        out: &mut Vec<(String, ast::Type, ast::Expr)>,
    ) {
        for it in items {
            match it {
                ast::Item::Space { name, items, .. } => {
                    Self::collect_globals(items, &format!("{prefix}{name}."), out);
                }
                ast::Item::Global { name, ty, value, .. } => {
                    out.push((format!("{prefix}{name}"), ty.clone(), value.clone()));
                }
                _ => {}
            }
        }
    }

    /// 每个 kind 一个 `Kind.__defaults`：按声明顺序给字段落初始值。
    /// 没写初始化式的字段按类型给零值（int 0 / float 0.0 / bool false / char 0 / str "" / 其余 null），
    /// 这样 `private int c;` 不会留成 null。
    fn emit_field_defaults(&mut self, kind: &str, members: &[Member]) {
        let fields: Vec<(String, Type, Option<Box<Expr>>)> = members
            .iter()
            .filter_map(|m| match m {
                Member::Field { ty, name, init, .. } => {
                    Some((name.clone(), ty.clone(), init.clone()))
                }
                _ => None,
            })
            .collect();
        if fields.is_empty() {
            return;
        }
        self.cur = FnBuild::new(
            format!("{kind}.__defaults"),
            vec![String::from("self")],
            Some(kind.to_string()),
        );
        for (fname, ty, init) in fields {
            let Some(fidx) = self.field_idx.get(&format!("{kind}.{fname}")).copied() else {
                continue;
            };
            self.push_load_self();
            match init {
                Some(e) => self.expr(&e, Some(&ty)),
                None => self.push_default(&ty),
            }
            self.cur.code.push(Instr::FieldSet(fidx));
        }
        self.cur.code.push(Instr::ConstNull);
        self.cur.code.push(Instr::Ret);
        let done = std::mem::replace(&mut self.cur, heap_stub());
        self.funcs.push(done);
    }

    /// 类型零值。
    fn push_default(&mut self, ty: &Type) {
        let n = ty.name.as_str();
        if n.starts_with("float") || n == "decimal" {
            self.cur.code.push(Instr::ConstF(0.0));
        } else if n.starts_with("int") || n.starts_with("uint") || n == "bool" || n == "char" {
            self.cur.code.push(Instr::ConstI(0));
        } else if n == "str" {
            let k = self.kconst("");
            self.cur.code.push(Instr::ConstS(k));
        } else {
            self.cur.code.push(Instr::ConstNull);
        }
    }

    fn emit_synth_ctor(&mut self, kind: &str, members: &[Member]) {
        self.cur = FnBuild::new(format!("{kind}.__init"), Vec::new(), Some(kind.to_string()));
        for m in members {
            if let Member::Field {
                ty,
                name,
                init: Some(e),
                ..
            } = m
            {
                let fidx = *self.field_idx.get(&format!("{kind}.{name}")).unwrap();
                self.push_load_self();
                let ty = ty.clone();
                self.expr(e, Some(&ty));
                self.cur.code.push(Instr::FieldSet(fidx));
            }
        }
        self.cur.code.push(Instr::ConstNull);
        self.cur.code.push(Instr::Ret);
        let done = std::mem::replace(&mut self.cur, heap_stub());
        self.funcs.push(done);
    }

    fn push_load_self(&mut self) {
        self.cur.code.push(Instr::LoadArg(0));
    }

    /// 9.1：调用一个函数。async 函数不就地跑，返回 Task（await 才执行）。
    fn emit_call(&mut self, fi: u32) {
        if self.async_fns.contains(&fi) {
            self.cur.code.push(Instr::TaskNew(fi));
        } else {
            self.cur.code.push(Instr::Call(fi));
        }
    }

    fn emit_fn(&mut self, q: &str, f: &ast::Func, self_kind: Option<String>) {
        // 重载的后续几份在表里带 `|序号` 后缀，按参数表认出是哪一份
        let extra = match &self_kind {
            Some(k) => {
                if self.kinds.get(k).map(|i| i.is_static).unwrap_or(false) {
                    0
                } else {
                    1
                }
            }
            None => 0,
        };
        let want_len = f.params.len() + extra;
        let mut key = None;
        let pre = format!("{q}|");
        let mut cands: Vec<&String> = self
            .fmap
            .keys()
            .filter(|k| k.as_str() == q || k.starts_with(&pre))
            .collect();
        cands.sort();
        for k in cands {
            let fb = &self.funcs[self.fmap[k] as usize];
            if fb.params.len() != want_len {
                continue;
            }
            let tyok = f.params.iter().enumerate().all(|(i, p)| {
                fb.ptys
                    .get(i + extra)
                    .map(|t| *t == p.ty.name)
                    .unwrap_or(false)
            });
            if tyok {
                key = Some(k.clone());
                break;
            }
        }
        let Some(key) = key else { return };
        let q = key.as_str();
        let pos = self.fmap[q] as usize;
        let mut placeholder = self.funcs[pos].clone_stub();
        placeholder.defaults = self.funcs[pos].defaults.clone();
        placeholder.ptys = self.funcs[pos].ptys.clone();
        if f.is_async {
            self.async_fns.insert(pos as u32);
        }
        self.cur = placeholder;
        // 返回类型记下来：调用点要靠它推"这个方法返回的是哪个 kind"
        self.cur.ret_ty = f.ret.as_ref().map(|t| t.name.clone()).unwrap_or_default();
        // 5.5：本函数里被 `&name` 点名的局部变量，声明时就装进盒子
        if let Some(b) = &f.body {
            let mut all: Vec<String> = Vec::new();
            idents_in_block(b, &mut all);
            for n in all {
                if let Some(r) = n.strip_prefix('&') {
                    self.cur.amp.insert(r.to_string());
                }
            }
        }
        if let Some(body) = &f.body {
            self.block(body);
        }
        if !self.diverge_tail() {
            self.cur.code.push(Instr::ConstNull);
            self.cur.code.push(Instr::Ret);
        }
        let done = std::mem::replace(&mut self.cur, heap_stub());
        self.funcs[pos] = done;
        let _ = self_kind;
    }

    fn finish(mut self) -> ub::Module {
        let mut m = ub::Module::new(ub::Lang::Krait, self.gc);
        m.consts = self.consts.clone();
        let mut off = 0u32;
        for f in &self.funcs {
            m.funcs.push(ub::FuncEntry {
                off,
                argc: f.argc,
                locals: f.locals,
                name: 0,
            });
            off += f.code.len() as u32;
        }
        // 16.1：行号表摊成模块内 pc 的绝对值，断点/单步靠它定位源码行
        for fi in 0..self.funcs.len() {
            let base = m.funcs[fi].off;
            for (pc, line) in &self.funcs[fi].lines {
                m.lines.push((base + *pc, *line));
            }
        }
        m.lines.sort_by_key(|(pc, _)| *pc);
        // 14.4 的局部变量名表：按函数下标摊平
        for fi in 0..self.funcs.len() {
            for (slot, name) in &self.funcs[fi].names {
                m.local_names.push((fi as u32, *slot, name.clone()));
            }
        }
        // 异常表（14.4）：catch.enter 的操作数是这张表的序号，表里存绝对指令下标。
        // FnBuild 里的处理器下标是"函数内"的，必须加上函数基址才是模块内地址。
        for fi in 0..self.funcs.len() {
            let base = m.funcs[fi].off as usize;
            let patches: Vec<(usize, usize)> = self.funcs[fi].catch_patches.clone();
            for (at, local) in patches {
                let abs = (base + local) as u32;
                m.handlers.push(abs);
                let idx = (m.handlers.len() - 1) as u16;
                self.funcs[fi].code[at] = Instr::CatchEnter(idx);
            }
        }
        // 函数名进常量池，回填名字索引
        for (i, f) in self.funcs.iter().enumerate() {
            let name = f.name.clone();
            m.funcs[i].name = self.kconst_into(&mut m.consts, &name);
        }
        for f in &self.funcs {
            m.code.extend(f.code.iter().cloned());
        }
        for (i, f) in self.funcs.iter().enumerate() {
            self.fmap.insert(f.name.clone(), i as u32);
        }
        for t in &self.test_names {
            if let Some(id) = self.fmap.get(t) {
                m.tests.push((t.clone(), *id));
            }
        }
        m.externs = self.externs.clone();
        m.has_extern = !m.externs.is_empty();
        m.entry = self
            .fmap
            .iter()
            .filter(|(k, _)| k.as_str() == "main" || k.ends_with(".main"))
            .map(|(_, v)| *v)
            .next()
            .unwrap_or(0);
        m
    }

    fn kconst_into(&self, consts: &mut Vec<String>, s: &str) -> u16 {
        if let Some(i) = consts.iter().position(|c| c == s) {
            return i as u16;
        }
        consts.push(s.to_string());
        (consts.len() - 1) as u16
    }

    // ---------- 语句 ----------
    fn block(&mut self, b: &Block) {
        self.cur.scopes.push(HashMap::new());
        self.local_fns.push(HashMap::new());
        // 5.5：先把本块里的局部函数提升成模块函数（捕获按值变成形参）
        let locals: Vec<(String, &ast::Func)> = b
            .stmts
            .iter()
            .filter_map(|s| match s {
                Stmt::LocalFunc(f) => Some((f.name.clone(), &**f)),
                _ => None,
            })
            .collect();
        // 本块里将要声明的名字：局部函数可以在声明点之前就引用它们（提升）
        let mut decls: Vec<String> = Vec::new();
        for s in &b.stmts {
            match s {
                Stmt::Decl { name, .. } | Stmt::Infer { name, .. } | Stmt::VarDecl { name, .. } => {
                    decls.push(name.clone())
                }
                _ => {}
            }
        }
        for (name, f) in locals {
            self.hoist_local(&name, f, &decls);
        }
        for s in &b.stmts {
            self.stmt(s);
        }
        self.cur.scopes.pop();
        self.local_fns.pop();
    }

    /// 局部函数提成模块级函数：外层可见的变量按值变成前几个形参。
    fn hoist_local(&mut self, name: &str, f: &ast::Func, decls: &[String]) {
        let mut used: Vec<String> = Vec::new();
        if let Some(b) = &f.body {
            idents_in_block(b, &mut used);
        }
        // 5.5：函数体里被赋值的外层变量必须按引用捕获，否则写不到外层
        let mut written: HashSet<String> = HashSet::new();
        if let Some(b) = &f.body {
            writes_in_block(b, &mut written);
        }
        let mut captures: Vec<String> = Vec::new();
        for raw in used {
            // 5.5：`&name` 是显式的按引用捕获
            let (n, amp) = match raw.strip_prefix('&') {
                Some(r) => (r.to_string(), true),
                None => (raw, false),
            };
            if amp {
                written.insert(n.clone());
            }
            if f.params.iter().any(|p| p.name == n) {
                continue;
            }
            if captures.contains(&n) {
                continue;
            }
            let visible = n == "self"
                || self.cur.params.contains(&n)
                || self.lookup(&n).is_some()
                || decls.contains(&n);
            if visible {
                captures.push(n);
            }
        }
        let boxed: Vec<String> = captures
            .iter()
            .filter(|c| written.contains(*c) && c.as_str() != "self")
            .cloned()
            .collect();
        // 5.5：形参的槽在参数区里，没有可写的实参槽；按引用捕获前先赋给局部变量
        for c in &boxed {
            if self.cur.params.iter().any(|p| p == c) {
                self.fail(
                    f.line,
                    1,
                    format!(
                        "`{name}` 按引用捕获了形参 `{c}`：先在函数里写 `int {c}0 = {c};` 再捕获那个局部变量"
                    ),
                );
            }
        }
        let key = format!("{}${name}", self.cur.name);
        let mut params: Vec<String> = captures.clone();
        for p in &f.params {
            params.push(p.name.clone());
        }
        let mut fb = FnBuild::new(key.clone(), params, self.cur.self_kind.clone());
        if fb.params.first().map(|p| p == "self").unwrap_or(false)
            && f.params.iter().all(|p| p.name != "self")
        {
            // 方法里的局部函数：self 从外层捕获，仍按第 0 个参数传
            fb.ptys.push(String::from("self"));
            fb.defaults.push(None);
        } else {
            for _ in &captures {
                fb.ptys.push(String::from("capture"));
                fb.defaults.push(None);
            }
        }
        if fb.ptys.len() < fb.params.len() {
            for p in &f.params {
                fb.ptys.push(p.ty.name.clone());
                fb.defaults.push(p.default.clone());
            }
        }
        let fi = self.funcs.len() as u32;
        self.funcs.push(fb);
        self.local_fns
            .last_mut()
            .unwrap()
            .insert(name.to_string(), (fi, captures.clone(), boxed.clone()));

        // 发它的函数体：captures 与前几个形参同名同槽
        let saved = std::mem::replace(&mut self.cur, self.funcs[fi as usize].clone_stub());
        self.cur.defaults = self.funcs[fi as usize].defaults.clone();
        self.cur.ptys = self.funcs[fi as usize].ptys.clone();
        // 5.5：按引用捕获的参数是装值的小列表，先落进局部槽，再让这个名字读写都走 box
        for (i, c) in captures.iter().enumerate() {
            if boxed.iter().any(|b| b == c) {
                let slot = self.declare(&format!("&{c}"));
                self.cur.code.push(Instr::LoadArg(i as u8));
                self.store_local(slot);
                self.cur.refs.insert(c.clone(), slot);
            }
        }
        if let Some(b) = &f.body {
            let mut all: Vec<String> = Vec::new();
            idents_in_block(b, &mut all);
            for n in all {
                if let Some(r) = n.strip_prefix('&') {
                    self.cur.amp.insert(r.to_string());
                }
            }
        }
        if let Some(body) = &f.body {
            self.block(body);
        }
        if !self.diverge_tail() {
            self.cur.code.push(Instr::ConstNull);
            self.cur.code.push(Instr::Ret);
        }
        let done = std::mem::replace(&mut self.cur, heap_stub());
        self.funcs[fi as usize] = done;
        self.cur = saved;
    }

    /// 4.7：往局部槽写值时按声明宽度截断。
    ///
    /// 截断放在"落槽"这一处，而不是每个算术点上：C 语义里窄类型的值就是在
    /// 赋值、传参、返回时收敛到声明宽度的，中间过程用宽的形式算完再截；
    /// 这样 `int8 a = 127; a = a + 1;` 得到 -128，而不是一个 int8 里装不下的 128。
    fn store_local(&mut self, slot: u16) {
        if let Some(ty) = self.cur.local_tys.get(&slot).cloned() {
            if let Some(w) = crate::umbx::narrow_of(&ty) {
                self.cur.code.push(Instr::Narrow(w));
            }
        }
        self.cur.code.push(Instr::Store(slot));
    }

    /// 4.7：字段的声明宽度对应的截断码（对象静态类型查得到才算）。
    fn field_narrow(&self, obj: &Expr, fname: &str) -> Option<u8> {
        let k = self.kind_of(obj).or_else(|| self.cur.self_kind.clone())?;
        let ki = self.kinds.iter().find(|(n, _)| *n == &k).map(|(_, v)| v)?;
        let ty = ki
            .field_tys
            .iter()
            .find(|(n, _)| n == fname)
            .map(|(_, t)| t.clone())?;
        crate::umbx::narrow_of(&ty)
    }

    /// 5.5：声明落槽。被 `&name` 点名按引用捕获的变量要装进单元素盒子，
    /// 之后这个名字的读写都走盒子，闭包与创建点才共享同一个值。
    fn emit_store_maybe_boxed(&mut self, name: &str, slot: u16) {
        if self.cur.amp.contains(name) {
            self.cur.code.push(Instr::ConstI(1));
            let s = self.ext_sym("list.new");
            self.cur.code.push(Instr::CallExt(s));
            self.store_local(slot);
            self.cur.refs.insert(name.to_string(), slot);
        } else {
            self.store_local(slot);
        }
    }

    /// 5.4：space 级 / 模块级 const 是编译期常量，用的时候就地展开成它的值。
    /// 查找顺序：本 space → 逐级外层 space → 模块根（与名字遮蔽一致）。
    fn const_expr(&mut self, n: &str) -> Option<Expr> {
        if self.const_depth > 8 {
            return None;
        }
        let mut prefix = match self.cur.name.rfind('.') {
            Some(i) => self.cur.name[..i + 1].to_string(),
            None => String::new(),
        };
        loop {
            if let Some(v) = self.const_vals.get(&format!("{prefix}{n}")).cloned() {
                return Some(v);
            }
            if prefix.is_empty() {
                return None;
            }
            let trimmed = prefix.trim_end_matches('.').to_string();
            prefix = match trimmed.rfind('.') {
                Some(i) => trimmed[..i + 1].to_string(),
                None => String::new(),
            };
        }
    }

    /// 展开一个 const 的初值。深度只在展开期间有效——`const A = B; const B = A;`
    /// 这种环会在第 8 层停下，而不是把整个编译卡死。
    fn expand_const(&mut self, v: &Expr, want: Option<&ast::Type>) {
        self.const_depth += 1;
        let w = want.cloned();
        self.expr(v, w.as_ref());
        self.const_depth -= 1;
    }

    fn declare(&mut self, name: &str) -> u16 {
        let slot = self.cur.locals;
        self.cur.locals += 1;

        if !name.is_empty() {
            self.cur.names.push((slot, name.to_string()));
        }
        if let Some(top) = self.cur.scopes.last_mut() {
            top.insert(name.to_string(), slot);
        }
        slot
    }

    fn lookup(&self, name: &str) -> Option<u16> {
        for s in self.cur.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(*v);
            }
        }
        None
    }

    /// 记下某个局部槽的声明类型名。
    fn note_local_ty(&mut self, slot: u16, ty: &str) {
        self.cur.local_tys.insert(slot, ty.to_string());
    }

    /// 尽量推出表达式的静态类型名（原样，不做 kind 过滤）。
    ///
    /// 只认几种"一眼就能看出来"的形状：局部变量的声明类型、`self`、`new X`、
    /// 字段的声明类型、方法/函数的返回类型、取下标/迭代的元素类型。
    /// 推不出不是错误——Krait 的类型标注本来就是可选的，推不出就走兜底；
    /// 但推得出的时候必须按它来，否则同名字段会读到别的类型的槽。
    /// 11.2 / 21.1：编译期尺寸与对齐，`sizeof` 与跨边界结构体断言共用这张表。
    /// 结构体按成员顺序排布，每个成员对齐到自身对齐，整体对齐取最大值。
    fn layout_of(&self, t: &ast::Type, depth: u32) -> Option<(u64, u64)> {
        if depth > 16 {
            return None;
        }
        // 4.5：联合按最大的那一支
        if !t.union.is_empty() {
            let mut best: Option<(u64, u64)> = None;
            for u in &t.union {
                let (s, a) = self.layout_of(u, depth + 1)?;
                if best.map(|(bs, _)| s > bs).unwrap_or(true) {
                    best = Some((s, a));
                }
            }
            return best;
        }
        // 可空不改变字节数：null 靠哨兵表示，不加前缀
        match t.name.as_str() {
            "bool" | "int8" | "uint8" => Some((1, 1)),
            "int16" | "uint16" => Some((2, 2)),
            "int32" | "uint32" | "float32" | "char" => Some((4, 4)),
            "int" | "uint" | "int64" | "float" | "Handle" => Some((8, 8)),
            "decimal" => Some((16, 8)),
            "str" | "bytes" => Some((16, 8)),
            "list" => Some((24, 8)),
            "dict" => Some((32, 8)),
            "Task" | "delegate" => Some((8, 8)),
            _ => {
                let k = self.kinds.get(&t.name)?;
                let (mut off, mut maxa) = (0u64, 1u64);
                for (_, tyname) in &k.field_tys {
                    let sub = ast::Type {
                        name: tyname.clone(),
                        args: Vec::new(),
                        nullable: false,
                        union: Vec::new(),
                        line: 0,
                    };
                    let (s, a) = self.layout_of(&sub, depth + 1)?;
                    if a == 0 {
                        return None;
                    }
                    off = off.div_ceil(a) * a;
                    off = off.checked_add(s)?;
                    maxa = maxa.max(a);
                }
                if maxa == 0 {
                    return None;
                }
                Some((off.div_ceil(maxa) * maxa, maxa))
            }
        }
    }

    /// 4.6：这个表达式的静态类型是不是无符号整数族（决定文本化走哪个入口）。
    fn is_uint_expr(&self, e: &Expr) -> bool {
        matches!(
            self.ty_name_of(e).as_deref(),
            Some("uint") | Some("uint8") | Some("uint16") | Some("uint32") | Some("uint64")
        )
    }

    fn ty_name_of(&self, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::SelfRef => self.cur.self_kind.clone(),
            ExprKind::Ident(n) => {
                let slot = self.lookup(n)?;
                self.cur.local_tys.get(&slot).cloned()
            }
            ExprKind::New(k, _) => Some(k.clone()),
            ExprKind::Cast(inner, t, _) => {
                if self.kinds.contains_key(&t.name) {
                    Some(t.name.clone())
                } else {
                    self.ty_name_of(inner)
                }
            }
            ExprKind::NotNull(inner) | ExprKind::Await(inner) => self.ty_name_of(inner),
            ExprKind::SizeOf(_) => Some("int".to_string()),
            ExprKind::Unary(op, inner) if *op == "&" || *op == "*" => self.ty_name_of(inner),
            ExprKind::Index(o, _) => elem_ty(&self.ty_name_of(o)?),
            ExprKind::Field(obj, f) => {
                let k = self.kind_of(obj)?;
                self.kinds.get(&k)?.field_full.get(f).cloned()
            }
            ExprKind::Call(callee, _) => match &callee.kind {
                // obj.m(...) → 方法 m 的返回类型
                ExprKind::Field(obj, m) => {
                    let k = self.kind_of(obj)?;
                    let q = format!("{k}.{m}");
                    let fi = *self.fmap.get(&q)? as usize;
                    Some(self.funcs.get(fi)?.ret_ty.clone())
                }
                // f(...) → 函数的返回类型
                ExprKind::Ident(n) => {
                    let fi = *self.fmap.get(n)? as usize;
                    Some(self.funcs.get(fi)?.ret_ty.clone())
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// 表达式的静态 kind 名（不是 kind 就当推不出）。
    fn kind_of(&self, e: &Expr) -> Option<String> {
        let t = self.ty_name_of(e)?;
        if self.kinds.contains_key(&t) {
            Some(t)
        } else {
            None
        }
    }

    /// 7.2：`break outer;` 的落点。没有标签就落在最近一层循环；
    /// 有标签就往外找到同名循环——找不到直接报错，不做"默默当无标签处理"。
    fn loop_target(&mut self, label: &Option<String>, line: u32, what: &str) -> Option<usize> {
        match label {
            None => match self.cur.loops.len() {
                0 => {
                    self.fail(line, 1, format!("{what} 不在任何循环里"));
                    None
                }
                n => Some(n - 1),
            },
            Some(name) => {
                if let Some(i) = self
                    .cur
                    .loops
                    .iter()
                    .rposition(|l| l.label.as_deref() == Some(name.as_str()))
                {
                    return Some(i);
                }
                self.fail(
                    line,
                    1,
                    format!(
                        "K-S071：{what} {name} 找不到同名循环标签（标签只对写在外层的循环有效）"
                    ),
                );
                None
            }
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        let line = stmt_line(s);
        self.cur.lines.push((self.cur.code.len() as u32, line));
        match s {
            Stmt::LocalFunc(_) => {
                // 已在 block() 里提升成模块函数，这里不产指令
            }
            Stmt::Decl { name, value, .. } | Stmt::Infer { name, value, .. } => {
                let t = ty_of(s);
                self.expr(value, t);
                let slot = self.declare(name);
                if let Some(t) = t {
                    self.note_local_ty(slot, &ty_text(t));
                }
                self.emit_store_maybe_boxed(name, slot);
            }
            Stmt::VarDecl { name, value, .. } => {
                self.expr(value, None);
                let slot = self.declare(name);
                self.emit_store_maybe_boxed(name, slot);
            }
            Stmt::Assign {
                target, op, value, ..
            } => self.assign(target, op, value, line),
            Stmt::If {
                cond, then, els, ..
            } => {
                self.expr(cond, None);
                let jz = self.jump(Instr::Jz(0));
                self.block(then);
                match els {
                    Some(e) => {
                        let jend = self.jump(Instr::Jmp(0));
                        self.patch(jz);
                        self.stmt(e);
                        self.patch(jend);
                    }
                    None => self.patch(jz),
                }
            }
            Stmt::While {
                cond, body, label, ..
            } => {
                let top = self.cur.code.len();
                self.expr(cond, None);
                let jz = self.jump(Instr::Jz(0));
                self.cur.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continue_to: Some(top),
                    continue_fix: Vec::new(),
                    label: label.clone(),
                });
                self.block(body);
                let l = self.cur.loops.pop().unwrap();
                self.cur
                    .code
                    .push(Instr::Jmp(rel(top, self.cur.code.len())));
                self.patch(jz);
                for b in l.breaks {
                    self.patch(b);
                }
            }
            Stmt::ForClassic {
                init,
                cond,
                step,
                body,
                label,
                ..
            } => {
                self.stmt(init);
                let top = self.cur.code.len();
                self.expr(cond, None);
                let jz = self.jump(Instr::Jz(0));
                self.cur.loops.push(LoopCtx {
                    breaks: Vec::new(),
                    continue_to: None,
                    continue_fix: Vec::new(),
                    label: label.clone(),
                });
                self.block(body);
                let step_at = self.cur.code.len();
                self.stmt(step);
                // continue 跳到 step
                let l = self.cur.loops.pop().unwrap();
                for f in l.continue_fix {
                    self.patch_to(f, step_at);
                }
                self.cur
                    .code
                    .push(Instr::Jmp(rel(top, self.cur.code.len())));
                self.patch(jz);
                for b in l.breaks {
                    self.patch(b);
                }
            }
            Stmt::ForIn {
                pat,
                iter,
                body,
                label,
                ..
            } => self.for_in(pat, iter, body, label),
            Stmt::Match {
                subject,
                arms,
                has_else,
                ..
            } => {
                self.expr(subject, None);
                let subj = self.declare("$match");
                self.store_local(subj);
                // 每支：逐个模式试，任一命中就跳到本支块
                let mut end_jumps = Vec::new();
                for (pats, b) in arms {
                    let mut hits = Vec::new();
                    let mut miss = None;
                    for (i, p) in pats.iter().enumerate() {
                        self.match_test(subj, p);
                        if i + 1 < pats.len() {
                            hits.push(self.jump(Instr::Jnz(0)));
                        } else {
                            miss = Some(self.jump(Instr::Jz(0)));
                        }
                    }
                    let body_at = self.cur.code.len();
                    for j in hits {
                        self.patch_to(j, body_at);
                    }
                    self.block(b);
                    end_jumps.push(self.jump(Instr::Jmp(0)));
                    if let Some(j) = miss {
                        self.patch(j);
                    }
                }
                // 没有 else 也照样生成：末支的 miss 直接落到 match 之后。
                // sema 已经保证「枚举成员写全」才会走到这里，所以落空不会发生。
                let _ = *has_else;
                for j in end_jumps {
                    self.patch(j);
                }
            }
            Stmt::Try {
                body,
                catches,
                finally,
                ..
            } => {
                // 8.3：finally 在正常出口、return、throw、break 四条路径上都要跑。
                // 本 try 的 finally 只由自己的"没接住"出口和结尾负责跑，
                // 别处的展开只跑更内层的，免得同一条 finally 跑两遍。
                let mut my_fin: Option<usize> = None;
                if let Some(f) = finally {
                    let d = self.cur.loops.len();
                    my_fin = Some(self.cur.finallys.len());
                    self.cur.finallys.push((f.clone(), d));
                }
                let at = self.cur.code.len();
                self.cur.code.push(Instr::CatchEnter(0));
                self.block(body);
                self.cur.code.push(Instr::CatchExit);
                let jend = self.jump(Instr::Jmp(0));
                let handler = self.cur.code.len();
                self.cur.catch_patches.push((at, handler));
                // 异常值在栈上；按 catch 顺序试
                let err_slot = self.declare("$err");
                self.store_local(err_slot);
                let mut done = Vec::new();
                for (ty, name, cb) in catches {
                    self.cur.code.push(Instr::Load(err_slot));
                    let test = format!("type:{}", self.type_alt(ty));
                    let k = self.kconst(&test);
                    self.cur.code.push(Instr::ConstS(k));
                    let s = self.ext_sym("type.is");
                    self.cur.code.push(Instr::CallExt(s));
                    let jz = self.jump(Instr::Jz(0));
                    let slot = self.declare(name);
                    self.cur.code.push(Instr::Load(err_slot));
                    self.store_local(slot);
                    if let Some(idx) = my_fin {
                        self.cur.catch_finally.push(idx);
                    }
                    // 8.4：catch 体里记下错误变量，`throw;` 靠它重抛
                    self.cur.catch_vars.push(slot);
                    self.block(cb);
                    self.cur.catch_vars.pop();
                    if my_fin.is_some() {
                        self.cur.catch_finally.pop();
                    }
                    done.push(self.jump(Instr::Jmp(0)));
                    self.patch(jz);
                }
                // 都不匹配：跑掉本块的 finally 再重抛（取消/异常路径同样守 8.3）
                if let Some(idx) = my_fin {
                    self.emit_one_finally(idx);
                }
                self.cur.code.push(Instr::Load(err_slot));
                self.cur.code.push(Instr::Throw);
                for d in done {
                    self.patch(d);
                }
                self.patch(jend);
                if let Some(f) = finally {
                    self.cur.finallys.pop();
                    self.block(f);
                }
                // try 的正常出口落在语句之后：末尾补一条空指令当落点。
                // 否则 catch 末尾的"都不匹配→throw"会让 diverge_tail 把整个 try
                // 误判成已终止，函数缺 Ret，正常路径顺势掉进下一个函数的指令里。
                self.cur.code.push(Instr::Nop);
            }
            Stmt::Throw(e, line) => {
                match e {
                    Some(e) => {
                        // 先算好错误值再跑 finally，finally 里的表达式不会把它挤掉
                        let slot = self.declare("$thrown");
                        self.expr(e, None);
                        self.store_local(slot);
                        // 在 catch 体里重抛：本块的 finally 由这里负责（外层的由外层负责）
                        if let Some(idx) = self.cur.catch_finally.last().copied() {
                            self.emit_one_finally(idx);
                        }
                        self.cur.code.push(Instr::Load(slot));
                    }
                    None => {
                        // 8.4：`throw;` 重抛当前 catch 的错误值（保留原实例，用于包装后不丢原信息）
                        match self.cur.catch_vars.last().copied() {
                            Some(slot) => {
                                if let Some(idx) = self.cur.catch_finally.last().copied() {
                                    self.emit_one_finally(idx);
                                }
                                self.cur.code.push(Instr::Load(slot));
                            }
                            None => {
                                self.fail(*line, 1, "throw; 只能写在 catch 块里（重抛当前错误）");
                                self.cur.code.push(Instr::ConstNull);
                            }
                        }
                    }
                }
                self.cur.code.push(Instr::Throw);
            }
            Stmt::Return(e, _) => {
                match e {
                    Some(e) => {
                        let slot = self.declare("$ret");
                        self.expr(e, None);
                        self.store_local(slot);
                        self.emit_finallys(None);
                        self.cur.code.push(Instr::Load(slot));
                    }
                    None => {
                        self.cur.code.push(Instr::ConstNull);
                        let slot = self.declare("$ret");
                        self.store_local(slot);
                        self.emit_finallys(None);
                        self.cur.code.push(Instr::Load(slot));
                    }
                }
                self.cur.code.push(Instr::Ret);
            }
            Stmt::Break(label, line) => {
                // 7.2：带标签时跳到标签所指的那层循环；不带标签就是最近一层
                let Some(idx) = self.loop_target(label, *line, "break") else {
                    return;
                };
                self.emit_finallys(Some(idx));
                let j = self.jump(Instr::Jmp(0));
                self.cur.loops[idx].breaks.push(j);
            }
            Stmt::Continue(label, line) => {
                let Some(idx) = self.loop_target(label, *line, "continue") else {
                    return;
                };
                self.emit_finallys(Some(idx));
                let target = self.cur.loops[idx].continue_to;
                match target {
                    Some(t) => {
                        let from = self.cur.code.len();
                        self.cur.code.push(Instr::Jmp(rel(t, from)));
                    }
                    None => {
                        let j = self.jump(Instr::Jmp(0));
                        self.cur.loops[idx].continue_fix.push(j);
                    }
                }
            }
            Stmt::Expr(e) => {
                self.expr(e, None);
                // 丢掉表达式语句的值：没有 pop 指令，暂用 store 到丢弃槽
                let slot = self.drop_slot();
                self.store_local(slot);
            }
            Stmt::With {
                kind, expr, body, ..
            } => {
                // 9.3：with cancel(c) { ... }——c 是取消源，只有持有它的人能取消
                // 9.4：with timeout(200ms) { ... }——到期抛 TimeoutError 并取消块内子任务
                match kind.as_str() {
                    "cancel" => {
                        let s = self.ext_sym("cancel.new");
                        self.cur.code.push(Instr::CallExt(s));
                        let name = match &expr.kind {
                            ExprKind::Ident(n) => n.clone(),
                            _ => String::from("$cancel"),
                        };
                        let slot = self.declare(&name);
                        self.store_local(slot);
                        self.cur.code.push(Instr::Load(slot));
                        self.cur.code.push(Instr::CancelEnter);
                        self.block(body);
                        self.cur.code.push(Instr::CancelExit);
                    }
                    "timeout" => {
                        self.expr(expr, None);
                        self.cur.code.push(Instr::TimeoutEnter);
                        self.block(body);
                        self.cur.code.push(Instr::TimeoutExit);
                    }
                    _ => {
                        self.expr(expr, None);
                        let slot = self.declare("$with");
                        self.store_local(slot);
                        self.block(body);
                    }
                }
            }
            Stmt::Group(b, _) => {
                self.cur.code.push(Instr::GroupEnter(0));
                self.block(b);
                self.cur.code.push(Instr::GroupExit);
            }
            // 3.5：裸块只是开一层作用域，指令上就是块体本身
            Stmt::Block(b, _) => self.block(b),
            Stmt::Assert {
                cond, msg, line, ..
            } => {
                self.expr(cond, None);
                let jnz = self.jump(Instr::Jnz(0));
                match msg {
                    Some(m) => self.expr(m, None),
                    None => {
                        let k = self.kconst("断言失败");
                        self.cur.code.push(Instr::ConstS(k));
                    }
                }
                let sym = self.ext_sym("assert.fail");
                self.cur.code.push(Instr::CallExt(sym));
                let _ = line;
                self.patch(jnz);
            }
        }
    }

    /// 把包住当前语句的 finally 块就地展开（内层先、外层后）。
    /// `min_loop` 是"这个出口会跳出到第几层循环之外"，只有比它更内层的 finally 才需要跑。
    /// 只展开指定的那一个 finally（本 try 自己的重抛出口用）
    fn emit_one_finally(&mut self, idx: usize) {
        if let Some((b, _)) = self.cur.finallys.get(idx).cloned() {
            self.block(&b);
        }
    }

    fn emit_finallys(&mut self, target: Option<usize>) {
        let blocks: Vec<ast::Block> = self
            .cur
            .finallys
            .iter()
            .rev()
            .filter(|(_, d)| match target {
                None => true,
                Some(t) => *d > t,
            })
            .map(|(b, _)| b.clone())
            .collect();
        for b in &blocks {
            self.block(b);
        }
    }

    fn drop_slot(&mut self) -> u16 {
        // 每条语句一个丢弃槽，省得复用逻辑出错
        let slot = self.cur.locals;
        self.cur.locals += 1;
        slot
    }

    fn for_in(&mut self, pat: &Pattern, iter: &Expr, body: &Block, label: &Option<String>) {
        // 迭代变量也要记类型：`for r in book.recs { r.hash }` 里 r 的类型
        // 只能从 book.recs 的元素类型推，推不出就只剩"按名字全局猜"这条路。
        let iter_ty = self.ty_name_of(iter);
        let elem = iter_ty.as_deref().and_then(elem_ty);
        // 7.2：dict 直接迭代得到键。idx.get(dict, 0) 会把 0 当键去查（KeyError），
        // 所以 dict 的迭代元素必须走 dict.key_at(dict, i)。
        let is_dict = iter_ty
            .as_deref()
            .map(|t| t.trim_start().starts_with("dict<"))
            .unwrap_or(false);
        // 7.2：list 的元组解构是 (下标, 元素)，取法跟 dict 的 (键, 值) 不同
        let is_list = iter_ty
            .as_deref()
            .map(|t| t.trim_start().starts_with("list<"))
            .unwrap_or(false);
        self.expr(iter, None);
        let it = self.declare("$it");
        self.store_local(it);
        let i = self.declare("$i");
        self.cur.code.push(Instr::ConstI(0));
        self.store_local(i);
        let top = self.cur.code.len();
        // cond: i < len(it)
        self.cur.code.push(Instr::Load(i));
        self.cur.code.push(Instr::Load(it));
        let s = self.ext_sym("len");
        self.cur.code.push(Instr::CallExt(s));
        self.cur.code.push(Instr::Cmp(CMP_LT));
        let jz = self.jump(Instr::Jz(0));
        // elem
        self.cur.code.push(Instr::Load(it));
        self.cur.code.push(Instr::Load(i));
        let s = if is_dict {
            self.ext_sym("dict.key_at")
        } else {
            self.ext_sym("idx.get")
        };
        self.cur.code.push(Instr::CallExt(s));
        match pat {
            Pattern::Name(n) => {
                let slot = self.declare(n);
                if let Some(e) = &elem {
                    // dict 迭代拿到的是键，不是值：elem_ty 给的是 "k, v"，取前半
                    let e = if is_dict {
                        e.split(',')
                            .next()
                            .map(|x| x.trim().to_string())
                            .unwrap_or_else(|| e.clone())
                    } else {
                        e.clone()
                    };
                    self.note_local_ty(slot, &e);
                }
                self.store_local(slot);
            }
            Pattern::Tuple(ps) => {
                let tmp = self.declare("$tup");
                self.store_local(tmp);
                for (k, p) in ps.iter().enumerate() {
                    if let Pattern::Name(n) = p {
                        if is_dict && k == 1 {
                            // 7.2 的 for (k, v) in map：值用刚拿到的键回查
                            self.cur.code.push(Instr::Load(it));
                            self.cur.code.push(Instr::Load(tmp));
                            let s = self.ext_sym("idx.get");
                            self.cur.code.push(Instr::CallExt(s));
                        } else if is_list && k == 0 {
                            // 7.2 的 for (i, e) in xs：第一个是元素下标
                            self.cur.code.push(Instr::Load(i));
                        } else if is_list && k == 1 {
                            // 第二个就是刚取到的元素本身，别再去拿它当下标
                            self.cur.code.push(Instr::Load(tmp));
                        } else {
                            self.cur.code.push(Instr::Load(tmp));
                            self.cur.code.push(Instr::ConstI(k as i64));
                            let s = self.ext_sym("idx.get");
                            self.cur.code.push(Instr::CallExt(s));
                        }
                        let slot = self.declare(n);
                        self.store_local(slot);
                    }
                }
            }
            _ => {
                let slot = self.declare("$e");
                self.store_local(slot);
            }
        }
        self.cur.loops.push(LoopCtx {
            breaks: Vec::new(),
            continue_to: None,
            continue_fix: Vec::new(),
            label: label.clone(),
        });
        self.block(body);
        let step_at = self.cur.code.len();
        let l = self.cur.loops.pop().unwrap();
        for f in l.continue_fix {
            self.patch_to(f, step_at);
        }
        self.cur.code.push(Instr::Load(i));
        self.cur.code.push(Instr::ConstI(1));
        let s = self.ext_sym("num.add");
        self.cur.code.push(Instr::CallExt(s));
        self.store_local(i);
        self.cur
            .code
            .push(Instr::Jmp(rel(top, self.cur.code.len())));
        self.patch(jz);
        for b in l.breaks {
            self.patch(b);
        }
    }

    fn match_test(&mut self, subj: u16, p: &Pattern) {
        match p {
            Pattern::Wildcard => {
                self.cur.code.push(Instr::ConstI(1));
            }
            Pattern::Lit(e) => {
                self.cur.code.push(Instr::Load(subj));
                self.expr(e, None);
                self.cur.code.push(Instr::Cmp(CMP_EQ));
            }
            Pattern::Range(a, b) => {
                // a <= s <= b（7.3：区间两端都含，400..499 含 499）
                self.cur.code.push(Instr::Load(subj));
                self.expr(a, None);
                self.cur.code.push(Instr::Cmp(CMP_GE));
                let jz = self.jump(Instr::Jz(0));
                self.cur.code.push(Instr::Load(subj));
                self.expr(b, None);
                self.cur.code.push(Instr::Cmp(CMP_LE));
                let jend = self.jump(Instr::Jmp(0));
                self.patch(jz);
                self.cur.code.push(Instr::ConstI(0));
                self.patch(jend);
            }
            Pattern::Name(n) => {
                let slot = self.declare(n);
                self.cur.code.push(Instr::Load(subj));
                self.store_local(slot);
                self.cur.code.push(Instr::ConstI(1));
            }
            Pattern::Tuple(_) => {
                self.cur.code.push(Instr::ConstI(1));
            }
        }
    }

    fn assign(&mut self, target: &Expr, op: &str, value: &Expr, line: u32) {
        match &target.kind {
            ExprKind::Ident(name) => {
                // 5.5：`&name = v` 与 `name = v` 是同一件事（在闭包里都写进盒子）
                let name = name.strip_prefix('&').unwrap_or(name.as_str()).to_string();
                let name = &name;
                // 5.5：按引用捕获的外层变量，写操作落到 box 里（`name = v` ⇒ `box[0] = v`）
                let boxed = self.cur.refs.get(name).copied();
                if let Some(b) = boxed {
                    if op == "??=" {
                        // 5.5：按引用捕获的变量存在盒子第 0 格，??= 同样只写空的那次
                        self.cur.code.push(Instr::Load(b));
                        self.cur.code.push(Instr::ConstI(0));
                        let g = self.ext_sym("idx.get");
                        self.cur.code.push(Instr::CallExt(g));
                        let jnz = self.jump(Instr::Jnz(0));
                        self.cur.code.push(Instr::Load(b));
                        self.cur.code.push(Instr::ConstI(0));
                        self.expr(value, None);
                        let s = self.ext_sym("idx.set");
                        self.cur.code.push(Instr::CallExt(s));
                        self.patch(jnz);
                        return;
                    }
                    self.cur.code.push(Instr::Load(b));
                    self.cur.code.push(Instr::ConstI(0));
                    if op != "=" {
                        self.cur.code.push(Instr::Load(b));
                        self.cur.code.push(Instr::ConstI(0));
                        let g = self.ext_sym("idx.get");
                        self.cur.code.push(Instr::CallExt(g));
                    }
                    self.expr(value, None);
                    if op != "=" {
                        let base = op.trim_end_matches('=');
                        let s = self.ext_sym(op_sym(base));
                        self.cur.code.push(Instr::CallExt(s));
                    }
                    let s = self.ext_sym("idx.set");
                    self.cur.code.push(Instr::CallExt(s));
                    return;
                }
                let slot = match self.lookup(name) {
                    Some(s) => s,
                    None => {
                        // 5.4：全局变量
                        if self.global_key(name).is_some() {
                            let key = self.global_key(name).unwrap();
                            if op == "??=" {
                                let g = self.kconst(&format!("global.get.{key}/1"));
                                self.cur.code.push(Instr::CallExt(g as u32));
                                let jnz = self.jump(Instr::Jnz(0));
                                self.expr(value, None);
                                let s = self.kconst(&format!("global.set.{key}/1"));
                                self.cur.code.push(Instr::CallExt(s as u32));
                                self.patch(jnz);
                                return;
                            }
                            if op == "=" {
                                self.expr(value, None);
                            } else {
                                let g = self.kconst(&format!("global.get.{key}/1"));
                                self.cur.code.push(Instr::CallExt(g as u32));
                                self.expr(value, None);
                                let base = op.trim_end_matches('=');
                                let s = self.ext_sym(op_sym(base));
                                self.cur.code.push(Instr::CallExt(s));
                            }
                            let s = self.kconst(&format!("global.set.{key}/1"));
                            self.cur.code.push(Instr::CallExt(s as u32));
                            return;
                        }
                        self.fail(line, 1, format!("给未声明的名字 `{name}` 赋值"));
                        return;
                    }
                };
                if op == "??=" {
                    // 4.3：`x ??= v` 只在 x 为空时求值右侧并写入。写成"读—判空—写"，
                    // 而不是 read-modify-write，右侧的副作用不会在非空时发生。
                    self.cur.code.push(Instr::Load(slot));
                    let jnz = self.jump(Instr::Jnz(0));
                    self.expr(value, None);
                    self.store_local(slot);
                    self.patch(jnz);
                    return;
                }
                if op == "=" {
                    self.expr(value, None);
                } else {
                    let base = op.trim_end_matches('=');
                    self.cur.code.push(Instr::Load(slot));
                    self.expr(value, None);
                    let s = self.ext_sym(op_sym(base));
                    self.cur.code.push(Instr::CallExt(s));
                }
                self.store_local(slot);
            }
            ExprKind::Field(obj, fname) => {
                // 6.6 有 set 访问器且没有同名字段时，赋值就是调用 `set xxx`
                if self.try_field(obj, fname).is_none() && self.has_setter(fname) && op == "=" {
                    self.expr(obj, None);
                    self.expr(value, None);
                    let m = self.method_id(&format!("set {fname}"));
                    self.cur.code.push(Instr::CallVirt(m, 1));
                    return;
                }
                let fidx = self.field_of(obj, fname, line);
                // 10.4：跨策略边界的四类指令编译器不得省略
                let cross = self.cross_boundary(fname);
                if let Some((site, _dir)) = cross {
                    if op == "=" {
                        // 旧值若存在，先把引用计数减回去（bounded：为 null 就跳过）
                        self.expr(obj, None);
                        self.cur.code.push(Instr::FieldGet(fidx));
                        let jz = self.jump(Instr::Jz(0));
                        self.cur.code.push(Instr::ExtOut(site));
                        self.patch(jz);
                    }
                }
                if op == "??=" {
                    // 4.3：字段版 `x.f ??= v` —— 读一次判空，空才求右侧并写回
                    self.expr(obj, None);
                    self.cur.code.push(Instr::FieldGet(fidx));
                    let jnz = self.jump(Instr::Jnz(0));
                    self.expr(obj, None);
                    self.expr(value, None);
                    if let Some(w) = self.field_narrow(obj, fname) {
                        self.cur.code.push(Instr::Narrow(w));
                    }
                    self.cur.code.push(Instr::FieldSet(fidx));
                    if let Some((site, dir)) = cross {
                        match dir {
                            Cross::ExtIn => {
                                let jz = {
                                    self.expr(obj, None);
                                    self.cur.code.push(Instr::FieldGet(fidx));
                                    self.jump(Instr::Jz(0))
                                };
                                self.cur.code.push(Instr::ExtIn(site));
                                self.patch(jz);
                            }
                            Cross::Pin => {
                                let drop = self.drop_slot();
                                self.expr(obj, None);
                                self.cur.code.push(Instr::FieldGet(fidx));
                                self.cur.code.push(Instr::PinArc);
                                self.store_local(drop);
                            }
                        }
                    }
                    self.patch(jnz);
                    return;
                }
                self.expr(obj, None);
                if op == "=" {
                    self.expr(value, None);
                } else {
                    let base = op.trim_end_matches('=');
                    self.expr(obj, None);
                    self.cur.code.push(Instr::FieldGet(fidx));
                    self.expr(value, None);
                    let s = self.ext_sym(op_sym(base));
                    self.cur.code.push(Instr::CallExt(s));
                }
                // 4.7：窄字段按声明宽度截断，和局部槽一个口径
                if op == "=" {
                    if let Some(w) = self.field_narrow(obj, fname) {
                        self.cur.code.push(Instr::Narrow(w));
                    }
                }
                self.cur.code.push(Instr::FieldSet(fidx));
                if let Some((site, dir)) = cross {
                    // 10.4：ARC 侧引用 VERDICT 对象 → ext.in；VERDICT 侧引用 ARC 对象 → pin.arc
                    match dir {
                        // 写进去的是 null 就不该记外部引用：回读字段现况再决定
                        Cross::ExtIn => {
                            let jz = {
                                self.expr(obj, None);
                                self.cur.code.push(Instr::FieldGet(fidx));
                                self.jump(Instr::Jz(0))
                            };
                            self.cur.code.push(Instr::ExtIn(site));
                            self.patch(jz);
                        }
                        Cross::Pin => {
                            let drop = self.drop_slot();
                            self.expr(obj, None);
                            self.cur.code.push(Instr::FieldGet(fidx));
                            self.cur.code.push(Instr::PinArc);
                            self.store_local(drop);
                        }
                    }
                }
            }
            ExprKind::Index(obj, idx) => {
                if op == "??=" {
                    // 4.3：下标版 `m[k] ??= v` —— 读一次判空，空才求右侧并写回
                    self.expr(obj, None);
                    self.expr(idx, None);
                    let g = self.ext_sym("idx.get");
                    self.cur.code.push(Instr::CallExt(g));
                    let jnz = self.jump(Instr::Jnz(0));
                    self.expr(obj, None);
                    self.expr(idx, None);
                    self.expr(value, None);
                    let s = self.ext_sym("idx.set");
                    self.cur.code.push(Instr::CallExt(s));
                    self.patch(jnz);
                    return;
                }
                self.expr(obj, None);
                self.expr(idx, None);
                if op == "=" {
                    self.expr(value, None);
                } else {
                    let base = op.trim_end_matches('=');
                    // 读-改-写：obj[idx] op v
                    self.expr(obj, None);
                    self.expr(idx, None);
                    let g = self.ext_sym("idx.get");
                    self.cur.code.push(Instr::CallExt(g));
                    self.expr(value, None);
                    let s = self.ext_sym(op_sym(base));
                    self.cur.code.push(Instr::CallExt(s));
                }
                let s = self.ext_sym("idx.set");
                self.cur.code.push(Instr::CallExt(s));
            }
            _ => self.fail(line, 1, "这个位置不能赋值"),
        }
    }

    fn try_field(&mut self, obj: &Expr, fname: &str) -> Option<u16> {
        // 一，按对象的静态类型查它自己的字段表——这是唯一权威的答案
        if let Some(k) = self.kind_of(obj) {
            if let Some(i) = self.find_field(&k, fname) {
                return Some(i);
            }
        }
        if let Some(k) = &self.cur.self_kind {
            if let Some(i) = self.find_field(k, fname) {
                return Some(i);
            }
        }
        // 二，兜底：全局只有唯一一个类型有这个字段时才认。
        // 有两个同名同字段的类型就宁可报错——猜错了就是读到别的类型的槽，
        // 出现"写进去是值、读出来是 null"这种最难查的静默错。
        let _ = obj;
        let suffix = format!(".{fname}");
        let hits: Vec<u16> = self
            .field_idx
            .iter()
            .filter(|(k, _)| k.ends_with(&suffix))
            .map(|(_, v)| *v)
            .collect();
        if hits.len() == 1 {
            return Some(hits[0]);
        }
        None
    }

    fn field_of(&mut self, obj: &Expr, fname: &str, line: u32) -> u16 {
        match self.try_field(obj, fname) {
            Some(i) => i,
            None => {
                self.fail(line, 1, format!("找不到字段 `{fname}`"));
                0
            }
        }
    }

    fn find_field(&self, kind: &str, fname: &str) -> Option<u16> {
        if let Some(i) = self.field_idx.get(&format!("{kind}.{fname}")) {
            return Some(*i);
        }
        if let Some(k) = self.kinds.get(kind) {
            for b in &k.bases {
                if let Some(i) = self.find_field(b, fname) {
                    return Some(i);
                }
            }
        }
        None
    }

    // ---------- 表达式 ----------
    fn expr(&mut self, e: &Expr, want: Option<&Type>) {
        match &e.kind {
            // 5.5：lambda 字面量 —— 提成模块函数；有捕获时打成 `closure.new`。
            // 捕获默认按值；函数体里写过（或写了 `&x`）的外层变量按引用装箱。
            ExprKind::Lambda(params, ret, body) => {
                let idx = self.funcs.len();
                let name = format!("$lambda{idx}");
                let f = ast::Func {
                    name: name.clone(),
                    is_async: false,
                    is_pub: false,
                    params: params.clone(),
                    ret: ret.clone(),
                    body: Some(body.clone()),
                    attrs: Vec::new(),
                    type_params: Vec::new(),
                    line: e.line,
                };
                self.hoist_local(&name, &f, &[]);
                if let Some((fi, caps, boxed)) = self.local_fn(&name) {
                    self.cur.code.push(Instr::ConstFunc(fi));
                    if !caps.is_empty() {
                        for c in &caps {
                            let ce = Expr {
                                kind: if c == "self" {
                                    ExprKind::SelfRef
                                } else {
                                    ExprKind::Ident(c.clone())
                                },
                                line: e.line,
                                col: e.col,
                            };
                            if boxed.iter().any(|b| b == c) {
                                // 按引用：直接把外面那个盒子交出去（同一个 Rc）
                                if let Some(b) = self.cur.refs.get(c).copied() {
                                    self.cur.code.push(Instr::Load(b));
                                } else {
                                    self.expr(&ce, None);
                                }
                            } else {
                                self.expr(&ce, None);
                            }
                        }
                        let s = self.kconst(&format!("closure.new/{}", caps.len() + 1));
                        self.cur.code.push(Instr::CallExt(s as u32));
                    }
                } else {
                    self.cur.code.push(Instr::ConstNull);
                }
            }
            // 4.2：char 的运行期表示是"长度 1 的 str"（见 vm::cast_to 的 char 分支），
            // 所以字符字面量直接落成那个单字符常量。
            ExprKind::Char(c) => {
                let text = char::from_u32(*c).map(|ch| ch.to_string()).unwrap_or_default();
                let k = self.kconst(&text);
                self.cur.code.push(Instr::ConstS(k));
            }
            ExprKind::Int(s) | ExprKind::Duration(s) => {
                let v = parse_int(s);
                self.cur.code.push(Instr::ConstI(v));
            }
            ExprKind::Float(s) => {
                let v: f64 = s.replace('_', "").parse().unwrap_or(0.0);
                self.cur.code.push(Instr::ConstF(v));
            }
            // 4.2：decimal 是 128 位定点，f64 装不下它的精度。
            // 文本进常量池，运行期由 builtin.dec 解析成 scale=4 的 i128。
            ExprKind::Dec(s) => {
                let k = self.kconst(s);
                self.cur.code.push(Instr::ConstS(k));
                let b = self.kconst("builtin.dec/1");
                self.cur.code.push(Instr::CallExt(b as u32));
            }
            ExprKind::Str(s, _) => {
                // 词法层已经把转义解完了（见 lex::string），这里绝不能再解一遍：
                // 再解一遍会把 `"\\"` 从"一个反斜杠"吃成空串，`"C:\new"` 里的 `\n`
                // 也会被当成换行——Windows 路径全废。
                let k = self.kconst(s);
                self.cur.code.push(Instr::ConstS(k));
            }
            ExprKind::Bytes(b) => {
                let k = self.kbytes(b);
                self.cur.code.push(Instr::ConstBytes(k));
            }
            ExprKind::Bool(b) => self.cur.code.push(Instr::ConstB(*b)),
            ExprKind::Null => self.cur.code.push(Instr::ConstNull),
            ExprKind::Ident(n) => {
                if n == "true" {
                    self.cur.code.push(Instr::ConstB(true));
                } else if n == "false" {
                    self.cur.code.push(Instr::ConstB(false));
                } else if n == "null" {
                    self.cur.code.push(Instr::ConstNull);
                } else if let Some(b) = self.cur.refs.get(n).copied() {
                    // 5.5：按引用捕获的变量读的是 box 里的现值
                    self.cur.code.push(Instr::Load(b));
                    self.cur.code.push(Instr::ConstI(0));
                    let s = self.ext_sym("idx.get");
                    self.cur.code.push(Instr::CallExt(s));
                } else if let Some(r) = n.strip_prefix('&') {
                    // 5.5：`&name` 读的是按引用捕获的盒子里的现值
                    if let Some(b) = self.cur.refs.get(r).copied() {
                        self.cur.code.push(Instr::Load(b));
                        self.cur.code.push(Instr::ConstI(0));
                        let s = self.ext_sym("idx.get");
                        self.cur.code.push(Instr::CallExt(s));
                    } else if let Some(slot) = self.lookup(r) {
                        self.cur.code.push(Instr::Load(slot));
                    } else {
                        self.fail(
                            e.line,
                            e.col,
                            format!("5.5：按引用捕获的 `{r}` 不在作用域里"),
                        );
                        self.cur.code.push(Instr::ConstNull);
                    }
                } else if let Some(slot) = self.lookup(n) {
                    self.cur.code.push(Instr::Load(slot));
                } else if let Some(key) = self.global_key(n) {
                    // 5.4：可变全局走运行期全局槽
                    let g = self.kconst(&format!("global.get.{key}/1"));
                    self.cur.code.push(Instr::CallExt(g as u32));
                } else if let Some(pi) = self.cur.params.iter().position(|p| p == n) {
                    self.cur.code.push(Instr::LoadArg(pi as u8));
                } else if let Some(fi) = self.func_index(n) {
                    // 函数当值用（BCL 的回调参数）：压一个 `const.func`
                    self.cur.code.push(Instr::ConstFunc(fi));
                } else if let Some(v) = self.const_expr(n) {
                    // 5.4：space 级 / 模块级 const 是编译期常量，就地展开成它的值
                    let t = want.cloned();
                    self.expand_const(&v, t.as_ref());
                } else {
                    self.fail(e.line, e.col, format!("未定义的标识符 `{n}`"));
                    self.cur.code.push(Instr::ConstNull);
                }
            }
            ExprKind::SelfRef => self.push_load_self(),
            ExprKind::SuperRef => self.push_load_self(),
            ExprKind::New(kind, args) => {
                if self.kinds.get(kind).map(|k| k.is_static).unwrap_or(false) {
                    self.fail(e.line, e.col, format!("`{kind}` 是 static kind，不能 new"));
                }
                // 内建错误类型没有构造函数：kind + 具名字段由运行时按 8.2 填
                if is_builtin_error(kind) {
                    let k = self.kconst(kind);
                    self.cur.code.push(Instr::New(k));
                    for a in args {
                        self.expr(a, None);
                    }
                    let sym = self.ext_sym(&format!("err.init/{kind}/{}", args.len()));
                    self.cur.code.push(Instr::CallExt(sym));
                    return;
                }
                // 6.1：`new A.B.K()` 允许写全限定名，但运行期对象的 kind 名与方法名
                // （emit_all 里的 `{短名}.__init`）必须是同一个串，否则 CallVirt 找不到
                // `A.B.K.__init`。这里统一落成短名。
                let kname = match kind.rsplit_once('.') {
                    Some((_, short)) => short.to_string(),
                    None => kind.clone(),
                };
                let k = self.kconst(&kname);
                // 10.2：只有 CYCLE 类型的分配走 new.escrow 并带站点号
                let escrow = self
                    .kinds
                    .get(kind)
                    .map(|i| i.cycle && i.policy == Policy::Verdict)
                    .unwrap_or(false);
                if escrow {
                    self.cur
                        .code
                        .push(Instr::NewEscrow(k, self.site_of(kind) as u32));
                } else {
                    self.cur.code.push(Instr::New(k));
                }
                let tmp = self.declare("$new");
                self.store_local(tmp);
                // 字段默认值：没有写初始化式的字段按类型给零值/空串/null，
                // 写了初始化式的字段在这里求值一次（有构造也照样先走这一遍）
                if self
                    .kinds
                    .get(kind)
                    .map(|i| !i.fields.is_empty())
                    .unwrap_or(false)
                {
                    self.cur.code.push(Instr::Load(tmp));
                    let d = self.method_id("__defaults");
                    self.cur.code.push(Instr::CallVirt(d, 0));
                    let drop = self.drop_slot();
                    self.store_local(drop);
                }
                self.cur.code.push(Instr::Load(tmp));
                for a in args {
                    self.expr(a, None);
                }
                let m = self.method_id("__init");
                self.cur.code.push(Instr::CallVirt(m, args.len() as u16));
                let drop = self.drop_slot();
                self.store_local(drop);
                self.cur.code.push(Instr::Load(tmp));
                // 临时槽要清掉：不清的话它会一直替对象攥着一份引用，
                // ARC 那边计数永远不归零（10.3）
                self.cur.code.push(Instr::ConstNull);
                self.store_local(tmp);
            }
            ExprKind::Call(callee, args) => self.call(callee, args, e),
            ExprKind::Field(obj, name) => {
                // 5.4：跨 space 引用常量写 `A.MAX`（多层 `A.B.MAX` 也行），就地展开
                if let Some(path) = dotted_path(e) {
                    if let Some(v) = self.const_vals.get(&path).cloned() {
                        let t = want.cloned();
                        self.expand_const(&v, t.as_ref());
                        return;
                    }
                }
                if name.starts_with("@named:") {
                    self.expr(obj, None);
                    return;
                }
                if let ExprKind::Ident(s) = &obj.kind {
                    if is_bcl_space(s) {
                        self.fail(e.line, e.col, format!("`{s}.{name}` 只能调用，不能当值取"));
                        self.cur.code.push(Instr::ConstNull);
                        return;
                    }
                }
                // 4.3：`a?.b` —— 接收者为 null 时整段求值成 null
                let mname = name.strip_prefix("?.").unwrap_or(name).to_string();
                let guard = self.emit_receiver(obj, name.starts_with("?."));
                match self.try_field(obj, &mname) {
                    Some(fidx) => {
                        self.cur.code.push(Instr::FieldGet(fidx));
                    }
                    None => {
                        // 6.6 访问器：`t.celsius` 就是调用 `get celsius`
                        if self.has_getter(&mname) {
                            let m = self.method_id(&format!("get {mname}"));
                            self.cur.code.push(Instr::CallVirt(m, 0));
                        // 属性式方法（`xs.count`、`text.length`）走方法表；
                        // 其余按名字取值，由运行时按对象类型解释。
                        } else if is_property(&mname) {
                            let m = self.method_id(&mname);
                            self.cur.code.push(Instr::CallVirt(m, 0));
                        } else {
                            let k = self.kconst(&mname);
                            self.cur.code.push(Instr::ConstS(k));
                            let s = self.ext_sym("field.named");
                            self.cur.code.push(Instr::CallExt(s));
                        }
                    }
                }
                self.end_guard(guard);
            }
            ExprKind::Index(o, i) => {
                self.expr(o, None);
                self.expr(i, None);
                let s = self.ext_sym("idx.get");
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::Unary(op, x) => {
                // `-<整数字面量>` 直接折成一个常量：这样 -9223372036854775808 是“一个负数”，
                // 而不是“先取 +9223372036854775808 再取负”，后者在 i64 里根本不存在。
                if *op == "-" {
                    if let ExprKind::Int(s) = &x.kind {
                        let v = parse_int(&format!("-{}", s));
                        self.cur.code.push(Instr::ConstI(v));
                        return;
                    }
                }
                self.expr(x, None);
                let sym = match *op {
                    "-" => "num.neg",
                    "not" | "!" => "bool.not",
                    "~" => "num.not",
                    "+" => "num.identity",
                    _ => "num.identity",
                };
                let s = self.ext_sym(sym);
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::Binary(op, a, b) => self.binary(op, a, b, e),
            ExprKind::Ternary(c, t, f) => {
                self.expr(c, None);
                let jz = self.jump(Instr::Jz(0));
                self.expr(t, want);
                let jend = self.jump(Instr::Jmp(0));
                self.patch(jz);
                self.expr(f, want);
                self.patch(jend);
            }
            ExprKind::Tuple(xs) | ExprKind::List(xs) => {
                let elem = want.and_then(|t| t.args.first()).cloned();
                for x in xs {
                    self.expr(x, elem.as_ref());
                }
                self.cur.code.push(Instr::ConstI(xs.len() as i64));
                let s = self.ext_sym("list.new");
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::Dict(pairs) => {
                for (k, v) in pairs {
                    self.expr(k, None);
                    self.expr(v, None);
                }
                self.cur.code.push(Instr::ConstI(pairs.len() as i64));
                let s = self.ext_sym("dict.new");
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::Await(x) => {
                self.expr(x, None);
                self.cur.code.push(Instr::Await);
            }
            // `move x` 运行期什么都不做：Krait 的值已经是 ARC 句柄/对象引用，
            // 移交只是让 sema 停止承认旧名字。这里照样求值一次，
            // 保证 `move f()` 这种（sema 会拒）也不会静默丢副作用。
            ExprKind::Move(x) => self.expr(x, None),
            // 11.2：sizeof(T) 在编译期算死，直接落成整数常量
            ExprKind::SizeOf(ty) => {
                match self.layout_of(ty, 0) {
                    Some((n, _)) => self.cur.code.push(Instr::ConstI(n as i64)),
                    None => {
                        self.fail(
                            e.line,
                            e.col,
                            format!("`sizeof` 测不出 `{}` 的尺寸", ty.name),
                        );
                        self.cur.code.push(Instr::ConstI(0));
                    }
                }
            }
            ExprKind::Cast(x, ty, soft) => {
                self.expr(x, None);
                let name = format!("cast:{}:{}", ty.name, if *soft { 1 } else { 0 });
                let k = self.kconst(&name);
                self.cur.code.push(Instr::ConstS(k));
                let s = self.ext_sym("cast");
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::Is(x, ty) => {
                self.expr(x, None);
                let name = format!("type:{}", ty.name);
                let k = self.kconst(&name);
                self.cur.code.push(Instr::ConstS(k));
                let s = self.ext_sym("type.is");
                self.cur.code.push(Instr::CallExt(s));
            }
            ExprKind::NotNull(x) => {
                self.expr(x, None);
                let s = self.ext_sym("unwrap");
                self.cur.code.push(Instr::CallExt(s));
            }
        }
    }

    fn binary(&mut self, op: &str, a: &Expr, b: &Expr, e: &Expr) {
        match op {
            "and" | "&&" => {
                self.expr(a, None);
                let jz = self.jump(Instr::Jz(0));
                self.expr(b, None);
                let jend = self.jump(Instr::Jmp(0));
                self.patch(jz);
                self.cur.code.push(Instr::ConstI(0));
                self.patch(jend);
                // 逻辑运算的结果必须是 bool（`print($"{}")` 要打 true/false，不是 1/0）
                self.ensure_bool();
            }
            "or" | "||" => {
                self.expr(a, None);
                let jnz = self.jump(Instr::Jnz(0));
                self.expr(b, None);
                let jend = self.jump(Instr::Jmp(0));
                self.patch(jnz);
                self.cur.code.push(Instr::ConstI(1));
                self.patch(jend);
                self.ensure_bool();
            }
            "==" | "!=" | "<" | "<=" | ">" | ">=" => {
                self.expr(a, None);
                self.expr(b, None);
                let k = match op {
                    "==" => CMP_EQ,
                    "!=" => CMP_NE,
                    "<" => CMP_LT,
                    "<=" => CMP_LE,
                    ">" => CMP_GT,
                    _ => CMP_GE,
                };
                // 4.7：uint 的高位是同一个位模式，用有符号比较会把 2^63 以上的
                // 值排到负数那一边，所以只要有一侧静态类型是无符号就走 CmpU。
                let unsigned = |t: Option<String>| {
                    matches!(
                        t.as_deref(),
                        Some("uint8")
                            | Some("uint16")
                            | Some("uint32")
                            | Some("uint")
                            | Some("uint64")
                    )
                };
                if unsigned(self.ty_name_of(a)) || unsigned(self.ty_name_of(b)) {
                    self.cur.code.push(Instr::CmpU(k));
                } else {
                    self.cur.code.push(Instr::Cmp(k));
                }
            }
            "in" => {
                self.expr(b, None);
                self.expr(a, None);
                let s = self.ext_sym("contains");
                self.cur.code.push(Instr::CallExt(s));
            }
            // `a ?? b`：a 不是 null 就取 a，否则算 b。用临时槽保住 a（栈上没有 dup）。
            "??" => {
                self.expr(a, None);
                let tmp = self.declare("$coal");
                self.store_local(tmp);
                self.cur.code.push(Instr::Load(tmp));
                let jnz = self.jump(Instr::Jnz(0));
                self.expr(b, None);
                let jend = self.jump(Instr::Jmp(0));
                self.patch(jnz);
                self.cur.code.push(Instr::Load(tmp));
                self.patch(jend);
            }
            _ => {
                self.expr(a, None);
                self.expr(b, None);
                let s = self.ext_sym(op_sym(op));
                self.cur.code.push(Instr::CallExt(s));
                let _ = e;
            }
        }
    }

    /// 把栈顶的"0/1 整数"变成真正的 bool 值：`cmp` 是唯一能产出 bool 的指令。
    /// 把栈顶值变成真正的 bool。原来走 `ConstI(0) + Cmp(NE)`，
    /// 一旦栈顶已经是 Bool(false)，比较就变成"Bool 与 Int 不相等" → true，
    /// `a || b` 在两边都假时给出真。真值判断统一交给运行时。
    fn ensure_bool(&mut self) {
        let s = self.ext_sym("bool.of");
        self.cur.code.push(Instr::CallExt(s));
    }

    /// 4.3：接收者入栈。`guarded` 为真时做 `?.` 短路——接收者为 null 就跳到
    /// 最后并压一个 null，实参/成员一条都不求值。返回 (结束跳转下标, 临时槽)。
    fn emit_receiver(&mut self, obj: &Expr, guarded: bool) -> Option<(usize, u16)> {
        self.expr(obj, None);
        if !guarded {
            return None;
        }
        let tmp = self.declare("$qd");
        self.store_local(tmp);
        self.cur.code.push(Instr::Load(tmp));
        // Jnz 跳"非空"分支；空的时候压 null 再跳到最后
        let jnz = self.jump(Instr::Jnz(0));
        self.cur.code.push(Instr::ConstNull);
        let end = self.jump(Instr::Jmp(0));
        self.patch(jnz);
        self.cur.code.push(Instr::Load(tmp));
        Some((end, tmp))
    }

    /// 守卫收尾：回填结束跳转，并把临时槽清空（否则它会一直替对象攥一份引用）。
    fn end_guard(&mut self, g: Option<(usize, u16)>) {
        if let Some((end, tmp)) = g {
            self.patch(end);
            self.cur.code.push(Instr::ConstNull);
            self.store_local(tmp);
        }
    }

    fn call(&mut self, callee: &Expr, args: &[Expr], e: &Expr) {
        // super.init / super.method：必须是直接基类的那一份，不能按虚调用再绕回自己
        if let ExprKind::Field(obj, name) = &callee.kind {
            if matches!(obj.kind, ExprKind::SuperRef) {
                let base = self
                    .cur
                    .self_kind
                    .clone()
                    .and_then(|k| self.kinds.get(&k).and_then(|i| i.bases.first().cloned()));
                if let Some(base) = base {
                    let key = if name == "init" {
                        format!("{base}.__init")
                    } else {
                        format!("{base}.{name}")
                    };
                    if let Some(fi) = self.fmap.get(&key).copied() {
                        let argc = self.funcs[fi as usize].argc as usize;
                        if args.len() + 1 != argc {
                            self.fail(
                                e.line,
                                e.col,
                                format!(
                                    "`super.{name}` 要 {} 个参数，给了 {}",
                                    argc - 1,
                                    args.len()
                                ),
                            );
                        }
                        self.push_load_self();
                        for a in args {
                            self.expr(a, None);
                        }
                        self.cur.code.push(Instr::Call(fi));
                        return;
                    }
                }
            }
        }
        // 6.1：跨 space 调函数写全限定名 `A.B.f(...)`。函数表里存的 key 就是全限定名，
        // 点分串命中就直接 Call，不走"先求值接收者再按方法解析"那条路。
        if let Some(path) = dotted_path(callee) {
            if let Some(fi) = self.fmap.get(&path).copied() {
                let n = self.funcs[fi as usize].params.len();
                if n == args.len() {
                    for a in args {
                        self.expr(a, None);
                    }
                    // 9.1：裸名字也会走到这里（dotted_path 对单段名同样命中），
                    // 所以必须过 emit_call——否则 async 函数被当同步函数就地跑。
                    self.emit_call(fi);
                    return;
                }
            }
        }
        // 静态 kind 的成员：`P.s(...)` 直接调 `P.s`，没有接收者。
        // 普通 kind 的方法在 `add_sig` 里被塞了 self 当第 0 个参数，参数表对不上，落到后面按值取。
        if let ExprKind::Field(obj, name) = &callee.kind {
            if let ExprKind::Ident(t) = &obj.kind {
                if self.kinds.contains_key(t.as_str()) {
                    let key = format!("{t}.{name}");
                    if let Some(fi) = self.fmap.get(&key).copied() {
                        let fb = &self.funcs[fi as usize];
                        let wants_self = fb.params.first().map(|p| p == "self").unwrap_or(false);
                        if !wants_self && fb.params.len() == args.len() {
                            for a in args {
                                self.expr(a, None);
                            }
                            self.cur.code.push(Instr::Call(fi));
                            return;
                        }
                    }
                }
            }
        }
        // BCL：Space.name
        if let ExprKind::Field(obj, name) = &callee.kind {
            if let ExprKind::Ident(s) = &obj.kind {
                if is_bcl_space(s) {
                    // 实参个数已经在符号名 `Space.name/N` 里，不再另外压一个整数
                    for (i, a) in args.iter().enumerate() {
                        let want = self.bcl_param(s, name, i);
                        let w = want.cloned();
                        self.expr(a, w.as_ref());
                        // 4.6：格式化类 BCL（Str.format / Console.println / Log.*）把值变成文本，
                        // uint 在这里也要按无符号打，否则 2^64-1 会印成 -1。
                        if matches!(name.as_str(), "format" | "println" | "print" | "WriteLine" | "write_line" | "Print" | "info" | "warn" | "error")
                            && self.is_uint_expr(a)
                        {
                            let b = self.kconst("builtin.uint_str/1");
                            self.cur.code.push(Instr::CallExt(b as u32));
                        }
                    }
                    let k = self.kconst(&format!("{s}.{name}/{}", args.len()));
                    self.cur.code.push(Instr::CallExt(k as u32));
                    return;
                }
            }
            // 11.1：外部符号 `User32.MessageBoxW(...)`
            if let ExprKind::Ident(s) = &obj.kind {
                if let Some(id) = self.extern_ids.get(&format!("{s}.{name}")).copied() {
                    let tys = self
                        .extern_tys
                        .get(id as usize)
                        .cloned()
                        .unwrap_or_default();
                    let ret_ty = self
                        .extern_rets
                        .get(id as usize)
                        .cloned()
                        .unwrap_or_default();
                    // 11.2：>8 字节的结构体返回值走 sret，caller 先分配隐藏缓冲区
                    let sret = self.kinds.contains_key(&ret_ty)
                        && self.size_asserts.get(&ret_ty).copied().unwrap_or(0) > 8;
                    if sret {
                        let size = self.size_asserts.get(&ret_ty).copied().unwrap_or(0) as i64;
                        self.cur.code.push(Instr::ConstI(size));
                        let f = self.kconst("ffi.buf/1");
                        self.cur.code.push(Instr::CallExt(f as u32));
                    }
                    for (i, a) in args.iter().enumerate() {
                        let ty = tys.get(i).map(|t| t.as_str()).unwrap_or("");
                        // 11.2：结构体按 C 布局打包，≤8 字节占一槽、9..16 占两槽
                        if self.kinds.contains_key(ty) {
                            self.emit_struct_slots(a, ty);
                            continue;
                        }
                        self.expr(a, None);
                    }
                    self.cur.code.push(Instr::ExternCall(id));
                    if self.kinds.contains_key(&ret_ty) {
                        self.emit_struct_unpack(&ret_ty);
                    }
                    return;
                }
            }
            // 静态方法：`Util.twice(21)`，没有接收者，直接按全名找函数
            if let ExprKind::Ident(s) = &obj.kind {
                if self.static_kinds.iter().any(|k| k == s) {
                    let key = format!("{s}.{name}");
                    if let Some(fi) = self.pick_fn(&key, args) {
                        self.emit_args_for(fi, args, false);
                        self.emit_call(fi);
                        return;
                    }
                }
            }
            // 方法调用：接收者在栈底，实参在上面
            // 4.3：`a?.m(...)` 的守卫在这里发，成员名去掉前缀再查
            let qname = name.strip_prefix("?.").map(|s| s.to_string());
            let mname = qname.clone().unwrap_or_else(|| name.clone());
            let guard = self.emit_receiver(obj, qname.is_some());
            let fi = self.method_fi(&mname);
            match fi {
                Some(fi) => {
                    self.emit_args_for(fi, args, true);
                    let n = self.method_arity(fi) as u16;
                    let m = self.method_id(&mname);
                    self.cur.code.push(Instr::CallVirt(m, n));
                }
                None => {
                    for a in args {
                        self.expr(a, None);
                        // 4.6：`$"…{x}"` 会落成 Str.format，uint 的插值同样按无符号打
                        if mname == "format" && self.is_uint_expr(a) {
                            let b = self.kconst("builtin.uint_str/1");
                            self.cur.code.push(Instr::CallExt(b as u32));
                        }
                    }
                    // 4.7：无符号的取值范围到 2^64-1，toString 必须按 u64 打，
                    // 否则 uint64 最大值印成 -1。编译器知道静态类型，这里换个入口即可。
                    let mut mname_cow = mname.as_str();
                    if matches!(mname_cow, "toString" | "to_string")
                        && matches!(
                            self.ty_name_of(obj).as_deref(),
                            Some("uint8")
                                | Some("uint16")
                                | Some("uint32")
                                | Some("uint")
                                | Some("uint64")
                        )
                    {
                        mname_cow = "to_string_u";
                    }
                    let m = self.method_id(mname_cow);
                    self.cur.code.push(Instr::CallVirt(m, args.len() as u16));
                }
            }
            self.end_guard(guard);
            return;
        }
        if let ExprKind::Ident(n) = &callee.kind {
            // 5.5 局部函数：先推捕获的值（按值），再推实参；按引用捕获的捕获位装箱
            if let Some((fi, caps, boxed)) = self.local_fn(n) {
                let mut backs: Vec<(String, u16)> = Vec::new();
                for c in &caps {
                    let ce = Expr {
                        kind: if c == "self" {
                            ExprKind::SelfRef
                        } else {
                            ExprKind::Ident(c.clone())
                        },
                        line: e.line,
                        col: e.col,
                    };
                    if boxed.iter().any(|b| b == c) {
                        // 装箱：单元素列表（V::List 是 Rc，副本共享同一个盒子），存槽后再当实参
                        self.expr(&ce, None);
                        self.cur.code.push(Instr::ConstI(1));
                        let s = self.ext_sym("list.new");
                        self.cur.code.push(Instr::CallExt(s));
                        let b = self.declare(&format!("$box{}", self.cur.locals));
                        self.store_local(b);
                        self.cur.code.push(Instr::Load(b));
                        backs.push((c.clone(), b));
                    } else {
                        self.expr(&ce, None);
                    }
                }
                self.emit_args_pre(fi, args, false, caps.len());
                self.emit_call(fi);
                if !backs.is_empty() {
                    // 返回值先收起来，回写会把栈顶占掉
                    let ret = self.declare("$ret");
                    self.store_local(ret);
                    for (c, b) in backs {
                        if let Some(slot) = self.lookup(&c) {
                            self.cur.code.push(Instr::Load(b));
                            self.cur.code.push(Instr::ConstI(0));
                            let g = self.ext_sym("idx.get");
                            self.cur.code.push(Instr::CallExt(g));
                            self.store_local(slot);
                        }
                    }
                    self.cur.code.push(Instr::Load(ret));
                }
                return;
            }
            // 48：`import f from 别名` 引入的外部函数，按裸名调用
            if let Some(id) = self.imported.get(n).copied() {
                let tys = self
                    .extern_tys
                    .get(id as usize)
                    .cloned()
                    .unwrap_or_default();
                let ret_ty = self
                    .extern_rets
                    .get(id as usize)
                    .cloned()
                    .unwrap_or_default();
                let sret = self.kinds.contains_key(&ret_ty)
                    && self.size_asserts.get(&ret_ty).copied().unwrap_or(0) > 8;
                if sret {
                    let size = self.size_asserts.get(&ret_ty).copied().unwrap_or(0) as i64;
                    self.cur.code.push(Instr::ConstI(size));
                    let f = self.kconst("ffi.buf/1");
                    self.cur.code.push(Instr::CallExt(f as u32));
                }
                for (i, a) in args.iter().enumerate() {
                    let ty = tys.get(i).map(|t| t.as_str()).unwrap_or("");
                    if self.kinds.contains_key(ty) {
                        self.emit_struct_slots(a, ty);
                        continue;
                    }
                    self.expr(a, None);
                }
                self.cur.code.push(Instr::ExternCall(id));
                if self.kinds.contains_key(&ret_ty) {
                    self.emit_struct_unpack(&ret_ty);
                }
                return;
            }
            if let Some(fi) = self.pick_fn(n, args) {
                // 5.2：默认值与命名实参在调用处展开，所以不再按个数严格比
                self.emit_args_for(fi, args, false);
                self.emit_call(fi);
                return;
            }
            // 5.5：变量里放的是函数值 —— `f(x)` 走 call.value（闭包会把捕获铺在前面）
            if let Some(slot) = self.lookup(n) {
                self.cur.code.push(Instr::Load(slot));
                for a in args {
                    self.expr(a, None);
                }
                let k = self.kconst(&format!("call.value/{}", args.len() + 1));
                self.cur.code.push(Instr::CallExt(k as u32));
                return;
            }
            if is_builtin(n) {
                // 内建名只有一套小写实现：`Print` 在发射前归一到 `print`，
                // 这样运行期、反汇编与错误信息里都只出现一个名字。
                let bname: &str = if n == "Print" { "print" } else { n.as_str() };
                for a in args {
                    self.expr(a, None);
                    // 4.6：uint 的文本化按无符号打。print/str 都是"先把值变成文本"，
                    // 在推实参的位置插一次 uint_str 就够，运行期看不到位模式的差别。
                    if matches!(bname, "print" | "println" | "str") && self.is_uint_expr(a) {
                        let b = self.kconst("builtin.uint_str/1");
                        self.cur.code.push(Instr::CallExt(b as u32));
                    }
                }
                let k = self.kconst(&format!("builtin.{bname}/{}", args.len()));
                self.cur.code.push(Instr::CallExt(k as u32));
                return;
            }
        }
        self.fail(e.line, e.col, "这个表达式不能调用");
        self.cur.code.push(Instr::ConstNull);
    }

    /// 把一个 catch 的类型展开成"所有兼容的 kind 名"，用 `|` 连起来。
    /// 运行期没有类型表，子类关系在编译期就摊平（8.3：按声明顺序匹配第一个相容类型）。
    fn type_alt(&self, ty: &Type) -> String {
        const BUILTIN: [&str; 7] = [
            "Error",
            "OSError",
            "TimeoutError",
            "CancelError",
            "NullAssertError",
            "AssertError",
            "FormatError",
        ];
        let mut names: Vec<String> = vec![ty.name.clone()];
        if ty.name == "Error" {
            for b in BUILTIN {
                if !names.iter().any(|n| n == b) {
                    names.push(b.to_string());
                }
            }
        }
        for (kname, info) in &self.kinds {
            let mut cur = info.bases.clone();
            let mut hit = false;
            while let Some(b) = cur.pop() {
                if b == ty.name {
                    hit = true;
                    break;
                }
                if let Some(bi) = self.kinds.get(&b) {
                    cur.extend(bi.bases.clone());
                }
            }
            if hit && !names.iter().any(|n| n == kname) {
                names.push(kname.clone());
            }
        }
        names.join("|")
    }

    fn bcl_param(&self, _space: &str, _name: &str, _i: usize) -> Option<&Type> {
        None
    }

    /// 5.3 重载：同名候选里按"实参个数 + 字面量类型"挑一份。
    fn pick_fn(&self, n: &str, args: &[Expr]) -> Option<u32> {
        let suffix = format!(".{n}");
        let mut cands: Vec<u32> = Vec::new();
        for (k, v) in &self.fmap {
            let base = k.split('|').next().unwrap_or(k);
            if base == n || base.ends_with(&suffix) {
                cands.push(*v);
            }
        }
        if cands.is_empty() {
            return None;
        }
        if cands.len() == 1 {
            return Some(cands[0]);
        }
        cands.sort();
        let lit: Vec<u8> = args.iter().map(lit_kind).collect();
        let mut best: Option<(usize, u32)> = None;
        for fi in cands {
            let f = &self.funcs[fi as usize];
            let start = if f.params.first().map(|p| p == "self").unwrap_or(false) {
                1
            } else {
                0
            };
            let n_args = f.params.len() - start;
            if args.len() > n_args {
                continue;
            }
            // 尾部缺的参数必须有默认值
            let mut ok = true;
            for i in args.len()..n_args {
                if f.defaults.get(i + start).cloned().flatten().is_none() {
                    ok = false;
                    break;
                }
            }
            if !ok {
                continue;
            }
            let mut score = 0usize;
            for (i, l) in lit.iter().enumerate() {
                let pt = f.ptys.get(i + start).cloned().unwrap_or_default();
                score += match (*l, pt.as_str()) {
                    (_, _) if *l == 0 => 1,
                    (1, "int") | (1, "int8") | (1, "int16") | (1, "int32") => 3,
                    (2, "float") | (2, "float32") => 3,
                    (3, "str") => 3,
                    (4, "bool") => 3,
                    (1, "float") | (1, "float32") => 2,
                    _ => 0,
                };
            }
            if best.map(|(bs, _)| score > bs).unwrap_or(true) {
                best = Some((score, fi));
            }
        }
        best.map(|(_, fi)| fi)
    }

    /// 方法序号：全局按名字编号，运行期按对象类型找 `Kind.name`。
    fn method_id(&mut self, name: &str) -> u16 {
        let key = format!("#m:{name}");
        self.kconst(&key)
    }

    fn has_getter(&self, prop: &str) -> bool {
        self.kinds
            .values()
            .any(|k| k.gets.iter().any(|p| p == prop))
    }

    /// 5.2：把实参落到形参上。命名实参按名字找位，其余按顺序填。
    fn slot_args(&self, params: &[String], args: &[Expr]) -> Vec<Option<usize>> {
        let mut slots: Vec<Option<usize>> = vec![None; params.len()];
        let mut pi = 0usize;
        for (ai, a) in args.iter().enumerate() {
            if let ExprKind::Field(_, tag) = &a.kind {
                if let Some(nm) = tag.strip_prefix("@named:") {
                    if let Some(ix) = params.iter().position(|p| p == nm) {
                        slots[ix] = Some(ai);
                    }
                    continue;
                }
            }
            while pi < params.len() && slots[pi].is_some() {
                pi += 1;
            }
            if pi < params.len() {
                slots[pi] = Some(ai);
                pi += 1;
            }
        }
        slots
    }

    /// 按形参顺序发实参；没给的用默认值，默认值也没有就补 null。
    fn emit_args_for(&mut self, fi: u32, args: &[Expr], skip_self: bool) {
        self.emit_args_pre(fi, args, skip_self, 0)
    }

    /// `pre`：最前面这些形参是闭包按值捕获的外部变量，调用处已经单独推过值了。
    fn emit_args_pre(&mut self, fi: u32, args: &[Expr], skip_self: bool, pre: usize) {
        let params = self.funcs[fi as usize].params.clone();
        let defaults = self.funcs[fi as usize].defaults.clone();
        let start = if skip_self && params.first().map(|p| p == "self").unwrap_or(false) {
            1
        } else {
            0
        } + pre;
        let names: Vec<String> = params[start..].to_vec();
        let slots = self.slot_args(&names, args);
        let variadic_at = self.funcs[fi as usize]
            .variadic_at
            .checked_sub(start as i32)
            .filter(|v| *v >= 0)
            .map(|v| v as usize);
        // 可变参数：除了固定形参占掉的，其余都按源码顺序打包
        let fixed_used: Vec<usize> = slots
            .iter()
            .enumerate()
            .filter(|(k, _)| Some(*k) != variadic_at)
            .filter_map(|(_, s)| *s)
            .collect();
        let extras: Vec<usize> = (0..args.len())
            .filter(|i| !fixed_used.contains(i))
            .collect();
        for (k, s) in slots.iter().enumerate() {
            if Some(k) == variadic_at {
                for i in &extras {
                    let a = args[*i].clone();
                    self.expr(&a, None);
                }
                self.cur.code.push(Instr::ConstI(extras.len() as i64));
                let s = self.ext_sym("list.new");
                self.cur.code.push(Instr::CallExt(s));
                continue;
            }
            match s {
                Some(ai) => {
                    let a = &args[*ai];
                    let inner = match &a.kind {
                        ExprKind::Field(v, t) if t.starts_with("@named:") => (**v).clone(),
                        _ => a.clone(),
                    };
                    self.expr(&inner, None);
                }
                None => match defaults.get(k + start).cloned().flatten() {
                    Some(d) => self.expr(&d, None),
                    None => self.cur.code.push(Instr::ConstNull),
                },
            }
        }
    }

    /// 按方法名找一份签名（跨 kind 取第一份）；找不到说明是内建属性。
    fn method_fi(&self, name: &str) -> Option<u32> {
        let suffix = format!(".{name}");
        self.fmap
            .iter()
            .find(|(k, _)| k.ends_with(&suffix))
            .map(|(_, v)| *v)
    }

    fn local_fn(&self, name: &str) -> Option<(u32, Vec<String>, Vec<String>)> {
        for m in self.local_fns.iter().rev() {
            if let Some((fi, caps, boxed)) = m.get(name) {
                return Some((*fi, caps.clone(), boxed.clone()));
            }
        }
        None
    }

    fn method_arity(&self, fi: u32) -> usize {
        let f = &self.funcs[fi as usize];
        let has_self = f.params.first().map(|p| p == "self").unwrap_or(false);
        f.params.len() - if has_self { 1 } else { 0 }
    }

    fn has_setter(&self, prop: &str) -> bool {
        self.kinds
            .values()
            .any(|k| k.sets.iter().any(|p| p == prop))
    }

    fn ext_sym(&mut self, s: &str) -> u32 {
        let key = format!("@{s}");
        self.kconst(&key) as u32
    }

    // ---------- 跳转 ----------
    fn jump(&mut self, i: Instr) -> usize {
        self.cur.code.push(i);
        self.cur.code.len() - 1
    }

    fn patch(&mut self, at: usize) {
        let target = self.cur.code.len();
        self.patch_to(at, target);
    }

    fn patch_to(&mut self, at: usize, target: usize) {
        let d = rel(target, at);
        self.cur.code[at] = match self.cur.code[at] {
            Instr::Jmp(_) => Instr::Jmp(d),
            Instr::Jz(_) => Instr::Jz(d),
            Instr::Jnz(_) => Instr::Jnz(d),
            ref other => {
                let _ = other;
                Instr::Nop
            }
        };
    }

    fn diverge_tail(&self) -> bool {
        matches!(
            self.cur.code.last(),
            Some(Instr::Ret) | Some(Instr::Jmp(_)) | Some(Instr::Throw)
        )
    }
}

impl FnBuild {
    fn clone_stub(&self) -> FnBuild {
        FnBuild {
            name: self.name.clone(),
            argc: self.argc,
            params: self.params.clone(),
            locals: self.locals,
            scopes: self.scopes.clone(),
            code: Vec::new(),
            loops: Vec::new(),
            self_kind: self.self_kind.clone(),
            lines: Vec::new(),
            names: Vec::new(),
            catch_patches: Vec::new(),
            defaults: Vec::new(),
            ptys: Vec::new(),
            variadic_at: self.variadic_at,
            finallys: Vec::new(),
            catch_finally: Vec::new(),
            catch_vars: Vec::new(),
            refs: HashMap::new(),
            amp: self.amp.clone(),
            // 形参不占局部槽（走 load.arg），这里只留空位；ret_ty 由调用方填
            local_tys: HashMap::new(),
            ret_ty: String::new(),
        }
    }
}

/// 5.4：把 `A.B.C` 这样的纯字段链还原成点分名；不是纯链就返回 None。
fn dotted_path(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Ident(n) => Some(n.clone()),
        ExprKind::Field(o, f) if !f.starts_with("?.") => Some(format!("{}.{}", dotted_path(o)?, f)),
        _ => None,
    }
}

fn heap_stub() -> FnBuild {
    FnBuild::new(String::new(), Vec::new(), None)
}

fn rel(target: usize, at: usize) -> i32 {
    target as i32 - (at as i32 + 1)
}

/// 实参的字面量类型：1 int、2 float、3 str、4 bool、0 其余。
fn lit_kind(e: &Expr) -> u8 {
    match &e.kind {
        ExprKind::Int(_) => 1,
        ExprKind::Float(_) | ExprKind::Dec(_) => 2,
        ExprKind::Str(..) => 3,
        ExprKind::Bool(_) => 4,
        _ => 0,
    }
}

/// 收集一块代码里用到的标识符名（5.5 捕获分析用，只看名字，不管绑定）。
pub fn idents_in_block(b: &Block, out: &mut Vec<String>) {
    for s in &b.stmts {
        idents_in_stmt(s, out);
    }
}

/// 5.5：块里被赋值（含 `+=`）的名字，用来判"必须按引用捕获"。
fn writes_in_block(b: &Block, out: &mut std::collections::HashSet<String>) {
    for s in &b.stmts {
        writes_in_stmt(s, out);
    }
}

fn writes_in_stmt(s: &Stmt, out: &mut std::collections::HashSet<String>) {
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
            for (_, b) in arms {
                writes_in_block(b, out);
            }
        }
        Stmt::Try { body: b, .. } => writes_in_block(b, out),
        _ => {}
    }
}

fn idents_in_stmt(s: &Stmt, out: &mut Vec<String>) {
    match s {
        Stmt::Decl { value, .. } | Stmt::Infer { value, .. } | Stmt::VarDecl { value, .. } => {
            idents_in_expr(value, out)
        }
        Stmt::Assign { target, value, .. } => {
            idents_in_expr(target, out);
            idents_in_expr(value, out);
        }
        Stmt::If {
            cond, then, els, ..
        } => {
            idents_in_expr(cond, out);
            idents_in_block(then, out);
            if let Some(e) = els {
                idents_in_stmt(e, out);
            }
        }
        Stmt::While { cond, body, .. } => {
            idents_in_expr(cond, out);
            idents_in_block(body, out);
        }
        Stmt::ForClassic {
            init,
            cond,
            step,
            body,
            ..
        } => {
            idents_in_stmt(init, out);
            idents_in_expr(cond, out);
            idents_in_stmt(step, out);
            idents_in_block(body, out);
        }
        Stmt::ForIn { iter, body, .. } => {
            idents_in_expr(iter, out);
            idents_in_block(body, out);
        }
        Stmt::Match { subject, arms, .. } => {
            idents_in_expr(subject, out);
            for (pats, b) in arms {
                for p in pats {
                    if let Pattern::Lit(e) | Pattern::Range(e, _) = p {
                        idents_in_expr(e, out);
                    }
                    if let Pattern::Range(_, e2) = p {
                        idents_in_expr(e2, out);
                    }
                }
                idents_in_block(b, out);
            }
        }
        Stmt::Try {
            body,
            catches,
            finally,
            ..
        } => {
            idents_in_block(body, out);
            for (_, _, b) in catches {
                idents_in_block(b, out);
            }
            if let Some(f) = finally {
                idents_in_block(f, out);
            }
        }
        Stmt::Throw(Some(e), _) => idents_in_expr(e, out),
        Stmt::Return(Some(e), _) => idents_in_expr(e, out),
        Stmt::Expr(e) => idents_in_expr(e, out),
        Stmt::With { expr, body, .. } => {
            idents_in_expr(expr, out);
            idents_in_block(body, out);
        }
        Stmt::Group(b, _) | Stmt::Block(b, _) => idents_in_block(b, out),
        Stmt::Assert { cond, msg, .. } => {
            idents_in_expr(cond, out);
            if let Some(m) = msg {
                idents_in_expr(m, out);
            }
        }
        Stmt::LocalFunc(f) => {
            if let Some(b) = &f.body {
                idents_in_block(b, out);
            }
        }
        _ => {}
    }
}

fn idents_in_expr(e: &Expr, out: &mut Vec<String>) {
    match &e.kind {
        ExprKind::Ident(n) => out.push(n.clone()),
        ExprKind::Binary(_, a, b) => {
            idents_in_expr(a, out);
            idents_in_expr(b, out);
        }
        ExprKind::Unary(_, a) | ExprKind::Await(a) | ExprKind::NotNull(a) => idents_in_expr(a, out),
        ExprKind::Call(c, args) => {
            idents_in_expr(c, out);
            for a in args {
                idents_in_expr(a, out);
            }
        }
        ExprKind::Index(a, b) => {
            idents_in_expr(a, out);
            idents_in_expr(b, out);
        }
        ExprKind::Field(a, _) => idents_in_expr(a, out),
        ExprKind::New(_, args) => {
            for a in args {
                idents_in_expr(a, out);
            }
        }
        ExprKind::Tuple(xs) | ExprKind::List(xs) => {
            for x in xs {
                idents_in_expr(x, out);
            }
        }
        ExprKind::Dict(pairs) => {
            for (k, v) in pairs {
                idents_in_expr(k, out);
                idents_in_expr(v, out);
            }
        }
        ExprKind::Ternary(a, b, c) => {
            idents_in_expr(a, out);
            idents_in_expr(b, out);
            idents_in_expr(c, out);
        }
        ExprKind::Cast(a, _, _) | ExprKind::Is(a, _) => idents_in_expr(a, out),
        ExprKind::Lambda(_, _, b) => idents_in_block(b, out),
        _ => {}
    }
}

fn stmt_line(s: &Stmt) -> u32 {
    match s {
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
        Stmt::Throw(_, l) | Stmt::Return(_, l) | Stmt::Break(_, l) | Stmt::Continue(_, l) => *l,
        Stmt::Expr(e) => e.line,
        Stmt::Group(_, l) | Stmt::Block(_, l) => *l,
        Stmt::LocalFunc(f) => f.line,
    }
}

/// 把声明类型渲染成 "list<Rec>" 这样的整串（`name` 只是外层名字，泛型参数在 args 里）。
fn ty_text(t: &Type) -> String {
    let mut s = t.name.clone();
    if !t.args.is_empty() {
        s.push('<');
        for (i, a) in t.args.iter().enumerate() {
            if i > 0 {
                s.push_str(", ");
            }
            s.push_str(&ty_text(a));
        }
        s.push('>');
    }
    if t.nullable {
        s.push('?');
    }
    s
}

/// 容器类型名的元素类型名：`list<Rec>` → `Rec`，`Rec[]` → `Rec`。
fn elem_ty(t: &str) -> Option<String> {
    let t = t.trim();
    if let Some(rest) = t.strip_suffix("??") {
        return Some(rest.to_string());
    }
    if let Some(rest) = t.strip_suffix('?') {
        return Some(rest.to_string());
    }
    if let Some(rest) = t.strip_suffix("[]") {
        return Some(rest.to_string());
    }
    if let Some(open) = t.find('<') {
        if t.ends_with('>') {
            return Some(t[open + 1..t.len() - 1].to_string());
        }
    }
    None
}

fn ty_of(s: &Stmt) -> Option<&Type> {
    match s {
        Stmt::Decl { ty, .. } => Some(ty),
        _ => None,
    }
}

fn op_sym(op: &str) -> &'static str {
    match op {
        "+" => "num.add",
        "-" => "num.sub",
        "*" => "num.mul",
        "/" => "num.div",
        "%" => "num.mod",
        "**" => "num.pow",
        "<<" => "num.shl",
        ">>" => "num.shr",
        "&" => "num.and",
        "|" => "num.or",
        "^" => "num.xor",
        _ => "num.add",
    }
}

/// 判断一个 space 名是不是 BCL 命名空间（`Str`、`Math`、`Io`……）。
///
/// BCL 调用不生成 `call`，而是编成 `bcl.<模块>.<函数>` 的专用指令，
/// 由 VM 直接分派到 Rust 实现。
pub fn is_bcl_space(s: &str) -> bool {
    matches!(
        s,
        "Fs" | "Io"
            | "Path"
            | "Regex"
            | "Log"
            | "Json"
            | "Time"
            | "Hash"
            | "Crypto"
            | "Str"
            | "List"
            | "Map"
            | "Set"
            | "Num"
            | "Math"
            | "Assert"
            | "Http"
            | "Url"
            | "Tcp"
            | "Os"
            | "Process"
            | "Env"
            | "Random"
            | "Term"
            | "Console"
            | "Mutex"
            | "Atomic"
            | "Timer"
            | "Task"
            | "Channel"
            | "RwLock"
            | "Udp"
            | "Tls"
            | "Codec"
            // 第二批：字节串与命令行解析
            | "Bytes"
            | "Cli"
    )
}

fn is_builtin_error(name: &str) -> bool {
    matches!(
        name,
        "Error"
            | "OSError"
            | "TimeoutError"
            | "CancelError"
            | "NullAssertError"
            | "AssertError"
            | "FormatError"
    )
}

fn is_property(s: &str) -> bool {
    matches!(s, "count" | "length" | "keys" | "values" | "size")
}

fn is_builtin(s: &str) -> bool {
    matches!(
        s,
        // `Print` 与 `print` 同义：Python 语感是大写，语言不该因此拒绝它。
        "print"
            | "Print"
            | "ignore"
            | "len"
            | "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "float"
            | "float32"
            | "float64"
            | "str"
            | "bytes"
            | "decimal"
            | "char"
            | "collect"
    )
}

fn parse_int(s: &str) -> i64 {
    // 先用 i128 收，再按位截到 i64：`uint` 的上界字面量（2^64-1）在源码里是合法的，
    // 落地后是同一个 8 字节位模式。之前直接用 i64 解析，超界一律 `unwrap_or(0)`，
    // 于是 18446744073709551615 被静默吞成 0。
    let t = s.replace('_', "");
    let (neg, body) = if let Some(r) = t.strip_prefix('-') {
        (true, r.to_string())
    } else {
        (false, t.clone())
    };
    let v = if let Some(h) = body.strip_prefix("0x") {
        i128::from_str_radix(h, 16)
    } else if let Some(o) = body.strip_prefix("0o") {
        i128::from_str_radix(o, 8)
    } else if let Some(b) = body.strip_prefix("0b") {
        i128::from_str_radix(b, 2)
    } else {
        body.parse::<i128>()
    };
    let v = match v {
        Ok(v) => {
            if neg {
                -v
            } else {
                v
            }
        }
        Err(_) => 0,
    };
    v as i64
}

/// 11.2 的宽度表：跨边界只认带位数的名字。
fn extern_width(t: &str) -> u8 {
    use ub::*;
    match t {
        "void" => W_VOID,
        "int8" => W_I8,
        "int16" => W_I16,
        "int32" => W_I32,
        "int64" => W_I64,
        "uint8" => W_U8,
        "uint16" => W_U16,
        "uint32" => W_U32,
        "uint64" | "uint" => W_U64,
        "float32" => W_F32,
        "float" => W_F64,
        "Handle" => W_HANDLE,
        "wstr" => W_WSTR,
        "cstr" => W_CSTR,
        "delegate" => W_FUNC,
        _ => W_I64,
    }
}

/// 11.2：结构体字段在 C 布局里的宽度标签，`ffi.packbuf` 按它对齐与落字节。
fn pack_tag(t: &str) -> &'static str {
    match t {
        "int8" | "uint8" | "bool" => "b1",
        "int16" | "uint16" => "b2",
        "int" | "int32" | "uint32" => "b4",
        "int64" | "uint64" | "uint" | "Handle" | "wstr" | "cstr" | "delegate" => "b8",
        "float32" => "b4",
        "float" | "float64" | "double" => "b8",
        _ => "b8",
    }
}
