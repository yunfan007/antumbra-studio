//! 原生 x64 后端（v2）。
//!
//! 目标不是替代 VM，而是给 Penumbra 一个可被 C/C++ 直接链接的 ABI 子集：
//! * 生成 MASM 风格的 `.asm`，由 Microsoft x64 调用约定导出；
//! * 同时生成 C++ 头文件与 ABI 清单；
//! * 标量（bool / 8/16/32/64 位整数 / float / double）按值传递与返回；
//! * `WStr` / `String` 作为只读指针：参数、返回值、局部变量、结构体字段；
//! * `struct`（字段为标量或字符串指针）：按值语义，参数以指针传入、被调方
//!   拷贝进自身帧；返回值走隐藏出参指针（头文件声明成
//!   `void f(struct T * _ret, …)`）；字段读写、结构体字面量、整体赋值可用；
//! * `.pnbi` 的平面投影（`dll:` 导出函数）可以直接 `call`：参数按 `conv`
//!   封送，符号以 `EXTERN` 声明，由链接期的导入库解析；
//! * 枚举 / `Result` / `Option`、`match`、COM 接口方法（虚表调用）、`guard`、
//!   `try`、`await`、`impl` 实例方法仍只由 VM 后端执行，原生后端对它们给出
//!   明确诊断而不是生成半成品。
//!
//! 结构体布局是固定的“每字段 8 字节槽”：第 i 个字段在偏移 `8*i`，结构体大小
//! `8*字段数`，整体 8 字节对齐。头文件用 `alignas(8)` 修饰每个字段，于是 C++
//! 侧的布局与原生代码一致。

use crate::ast::{Block, Expr, ExprKind, FnDecl, Item, Program, Resolved, Stmt};
use crate::sema::{TypeKind, World};
use crate::ty::{Prim, Ty};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

/// 内联汇编默认的 ABI 名。写进 `.pnbi` 的 `abi` 字段，必须与链接期一致。
pub const ABI_NAME: &str = "penumbra-native-abi-v3";
/// 默认调用约定（Win64 只有一种整数/浮点约定，这里显式写出来是为了自证）。
pub const CALLING_CONVENTION: &str = "win64";

/// 结构体暂存区按“最多这么多个参数”开空间。
const MAX_ARGS: usize = 12;

/// `match` 的被匹配值：表达式本身（取类型与常量）、它在帧里的偏移、是否为聚合值。
/// 三样永远一起用，合成一个参数，`arm_test` 的参数表才不至于长到没人读。
pub struct Scrut<'a> {
    pub expr: &'a Expr,
    pub off: usize,
    pub agg: bool,
}

#[derive(Debug)]
/// 一段汇编的汇编结果：机器码、重定位、符号表、诊断。
///
/// 重定位与符号分开存：汇编阶段还不知道最终地址，链接阶段才填。
pub struct NativeOutput {
    pub asm: String,
    pub header: String,
    pub manifest: String,
    /// 用到字符串/集合运行时的函数时附带的 C 运行时源码。
    pub runtime_c: Option<String>,
    /// 用到 COM 投影时附带的 C 运行时源码（`<base>.com.c`）。
    pub com_c: Option<String>,
    pub exported: usize,
    pub skipped: usize,
    pub notes: Vec<String>,
}

#[derive(Clone)]
struct FnSig {
    idx: u32,
    name: String,
    symbol: String,
    params: Vec<(String, Ty)>,
    ret: Ty,
    /// `async fn`：调用点生成 `pnb_rt_task_spawn`，导出符号本身仍是同步体。
    is_async: bool,
}

struct FnDef<'a> {
    decl: &'a FnDecl,
    sig: FnSig,
}

#[derive(Clone, Debug)]
struct Import {
    symbol: String,
    source: String,
}

/// 一个函数内的帧布局。
struct FnPlan {
    locals: usize,
    /// 结构体槽：slot → (结构体首地址的负偏移, 字节数)
    struct_slots: HashMap<u32, (usize, usize)>,
    /// `catch` 变量槽 → 实际承载的类型（`?` 的 Err 载荷，与参考实现一致）
    catch_tys: HashMap<u32, Ty>,
    /// 结构体字面量临时区（按嵌套深度分块，从 `lit_top` 往下长）
    lit_top: usize,
    lit_size: usize,
    /// 结构体实参暂存区（按嵌套深度、实参序号分块）
    stage_top: usize,
    stage_size: usize,
    /// 结构体返回值的隐藏出参指针
    hidden_off: usize,
    /// 聚合形参的入参指针保存槽：`(实参序号, 私有槽号)`。
    ///
    /// 参考实现的 struct 是对象语义：形参与实参是同一块内存，函数里改字段外面
    /// 看得见。原生按指针传入后要拷一份进本帧才能做槽分配，所以必须在返回前
    /// 把这块抄回入参指针指向的原对象，语义才对齐。
    agg_ptrs: Vec<(u32, u32)>,
    frame: i32,
}

impl FnPlan {
    fn slot_off(slot: u32) -> usize {
        (slot as usize + 1) * 8
    }
    fn scratch_off(locals: usize, depth: usize) -> usize {
        (locals + depth + 1) * 8
    }
    fn arg_off(locals: usize, depth: usize, i: usize) -> usize {
        (locals + 8 + depth * MAX_ARGS + i + 1) * 8
    }
    /// 结构体字面量临时块：`[off-lit_size, off]`。
    fn lit_addr(&self, depth: usize) -> usize {
        self.lit_top - (depth % 4) * self.lit_size
    }
    /// 结构体实参暂存块：`[off-stage_size, off]`。
    fn stage_addr(&self, depth: usize, i: usize) -> usize {
        self.stage_top - (depth % 2) * MAX_ARGS * self.stage_size - (i + 1) * self.stage_size
    }
}

struct FnCtx {
    plan: FnPlan,
    ret_ty: Ty,
    ret_label: String,
    sret: bool,
}

/// 一层 `try { … } catch (e) { … }`：`?` 命中错误时把载荷写进 `slot` 并跳 `catch_label`。
#[derive(Clone)]
struct TryCtx {
    catch_label: String,
    slot: u32,
}

// ── 类型形状 ──────────────────────────────────────────────────────────────
//
// 原生侧统一按“8 字节槽”布局：标量、字符串指针、句柄/指针各占 1 槽；结构体按
// 字段顺序连续占槽；枚举 / `Result` / `Option` / `Fault` / `HResult` 的首槽是
// tag，其后是各变体载荷的重叠区（长度取最大变体）。C++ 侧照头文件写
// `alignas(8)` 即可与原生代码一致。

#[derive(Clone, Debug)]
enum Shape {
    Unit,
    Scalar,
    /// 只读字符串指针：`WStr`（UTF-16）或 `String`（UTF-8）。
    Str,
    /// 句柄、`Retained`、`ptr`、`Task`、`List`/`Dictionary`：一份地址。
    Opaque,
    Agg(Box<AggShape>),
}

#[derive(Clone, Debug)]
struct AggShape {
    /// 可读类型名（`Result<(), WinError>` 这种），用于清单与注释。
    label: String,
    /// C 侧结构体名（`pnb_s_…`）。
    c_name: String,
    /// 总槽数（8 字节/槽）。
    slots: usize,
    /// 首槽是否是 tag。
    tag: bool,
    /// 结构体字段（slot 为相对聚合基址的绝对槽偏移）。
    fields: Vec<SlotField>,
    /// 枚举变体（tag=true 时有效）。
    variants: Vec<SlotVariant>,
}

#[derive(Clone, Debug)]
struct SlotField {
    name: String,
    ty: Ty,
    slot: usize,
}

#[derive(Clone, Debug)]
struct SlotVariant {
    name: String,
    tag: u32,
    fields: Vec<SlotField>,
}

impl Shape {
    fn slots(&self) -> usize {
        match self {
            Shape::Unit => 0,
            Shape::Scalar | Shape::Str | Shape::Opaque => 1,
            Shape::Agg(a) => a.slots,
        }
    }
}

fn c_type_name(label: &str) -> String {
    // 模块限定的类型名（`t.Pair`）只取末段，C 侧名字才稳定、可读；
    // 带类型实参的实例名（`Result<(), WinError>`）整体保留再净化。
    let base = if label.contains('<') {
        label
    } else {
        label.rsplit('.').next().unwrap_or(label)
    };
    let mut out = String::from("pnb_s_");
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

/// 把类型解析成形状，同时把所有遇到的聚合类型登记进 `out`。
///
/// `visiting` 用于拦住“结构体直接包含自己”这类无法按值布局的类型：这种类型
/// 必须用 `Retained` / `handle`（都是 1 槽地址）打破环，否则原生侧无法定尺寸。
fn shape_of(
    w: &World,
    t: &Ty,
    out: &mut HashMap<String, AggShape>,
    visiting: &mut HashSet<String>,
) -> Result<Shape, String> {
    match t {
        Ty::Unit => Ok(Shape::Unit),
        Ty::Prim(_) => Ok(Shape::Scalar),
        Ty::Ptr(..) | Ty::Weak(_) => Ok(Shape::Opaque),
        Ty::Named(n, args) => {
            if n == "WStr" {
                return Ok(Shape::Str);
            }
            if n == "String" {
                return Ok(Shape::Str);
            }
            if matches!(
                n.as_str(),
                "handle" | "Retained" | "View" | "Pinned" | "Root" | "Scope" | "Ctx" | "Task"
                    | "List" | "Dictionary" | "Unknown" | "Bytes" | "BytesMut" | "WStrBuf"
            ) {
                return Ok(Shape::Opaque);
            }
            if n == "Result" && args.len() == 2 {
                return build_result_shape(w, &args[0], &args[1], out, visiting);
            }
            if n == "Option" && args.len() == 1 {
                return build_option_shape(w, &args[0], out, visiting);
            }
            let Some(idx) = w.type_by_name.get(n).copied() else {
                return Err(format!(
                    "`{}` 不是可跨原生 ABI 的类型（缺少类型声明）",
                    t.display()
                ));
            };
            let meta = &w.types[idx as usize];
            let label = t.display();
            if let Some(a) = out.get(&label) {
                return Ok(Shape::Agg(Box::new(a.clone())));
            }
            if !visiting.insert(label.clone()) {
                return Err(format!(
                    "`{label}` 按值递归包含自己；原生布局无法定尺寸，请改用 Retained/handle"
                ));
            }
            let built = match &meta.kind {
                TypeKind::Struct(fs) => {
                    let mut fields = Vec::new();
                    let mut slot = 0usize;
                    for f in fs {
                        let sh = shape_of(w, &f.ty, out, visiting)?;
                        let n = sh.slots();
                        fields.push(SlotField {
                            name: f.name.clone(),
                            ty: f.ty.clone(),
                            slot,
                        });
                        slot += n;
                    }
                    AggShape {
                        label: label.clone(),
                        c_name: c_type_name(&label),
                        slots: slot.max(1),
                        tag: false,
                        fields,
                        variants: Vec::new(),
                    }
                }
                TypeKind::Enum(vs) => {
                    let mut variants = Vec::new();
                    let mut payload = 0usize;
                    for (i, v) in vs.iter().enumerate() {
                        let mut fields = Vec::new();
                        let mut slot = 1usize;
                        for (fname, fty) in &v.fields {
                            let sh = shape_of(w, fty, out, visiting)?;
                            let n = sh.slots();
                            fields.push(SlotField {
                                name: fname.clone(),
                                ty: fty.clone(),
                                slot,
                            });
                            slot += n;
                        }
                        payload = payload.max(slot - 1);
                        variants.push(SlotVariant {
                            name: v.name.clone(),
                            tag: i as u32,
                            fields,
                        });
                    }
                    AggShape {
                        label: label.clone(),
                        c_name: c_type_name(&label),
                        slots: 1 + payload,
                        tag: true,
                        fields: Vec::new(),
                        variants,
                    }
                }
                TypeKind::Builtin => {
                    return Err(format!("`{}` 是内建类型，不能按值跨原生 ABI", t.display()))
                }
            };
            visiting.remove(&label);
            out.insert(label, built.clone());
            Ok(Shape::Agg(Box::new(built)))
        }
    }
}

fn build_result_shape(
    w: &World,
    ok: &Ty,
    err: &Ty,
    out: &mut HashMap<String, AggShape>,
    visiting: &mut HashSet<String>,
) -> Result<Shape, String> {
    let label = Ty::result(ok.clone(), err.clone()).display();
    if let Some(a) = out.get(&label) {
        return Ok(Shape::Agg(Box::new(a.clone())));
    }
    if !visiting.insert(label.clone()) {
        return Err(format!("`{label}` 递归包含自己，原生布局无法定尺寸"));
    }
    let ok_shape = shape_of(w, ok, out, visiting)?;
    let err_shape = shape_of(w, err, out, visiting)?;
    let payload = ok_shape.slots().max(err_shape.slots());
    let variants = vec![
        SlotVariant {
            name: "Ok".into(),
            tag: 0,
            fields: vec![SlotField {
                name: "value".into(),
                ty: ok.clone(),
                slot: 1,
            }],
        },
        SlotVariant {
            name: "Err".into(),
            tag: 1,
            fields: vec![SlotField {
                name: "error".into(),
                ty: err.clone(),
                slot: 1,
            }],
        },
    ];
    let built = AggShape {
        label: label.clone(),
        c_name: c_type_name(&label),
        slots: 1 + payload,
        tag: true,
        fields: Vec::new(),
        variants,
    };
    visiting.remove(&label);
    out.insert(label, built.clone());
    Ok(Shape::Agg(Box::new(built)))
}

fn build_option_shape(
    w: &World,
    inner: &Ty,
    out: &mut HashMap<String, AggShape>,
    visiting: &mut HashSet<String>,
) -> Result<Shape, String> {
    let label = Ty::option(inner.clone()).display();
    if let Some(a) = out.get(&label) {
        return Ok(Shape::Agg(Box::new(a.clone())));
    }
    if !visiting.insert(label.clone()) {
        return Err(format!("`{label}` 递归包含自己，原生布局无法定尺寸"));
    }
    let inner_shape = shape_of(w, inner, out, visiting)?;
    let payload = inner_shape.slots();
    let variants = vec![
        SlotVariant {
            name: "None".into(),
            tag: 0,
            fields: Vec::new(),
        },
        SlotVariant {
            name: "Some".into(),
            tag: 1,
            fields: vec![SlotField {
                name: "value".into(),
                ty: inner.clone(),
                slot: 1,
            }],
        },
    ];
    let built = AggShape {
        label: label.clone(),
        c_name: c_type_name(&label),
        slots: 1 + payload,
        tag: true,
        fields: Vec::new(),
        variants,
    };
    visiting.remove(&label);
    out.insert(label, built.clone());
    Ok(Shape::Agg(Box::new(built)))
}

/// 解析一组根类型，返回“标签 → 聚合形状”表（已含全部嵌套聚合）。
fn build_aggs(w: &World, roots: &[Ty]) -> Result<HashMap<String, AggShape>, String> {
    let mut out: HashMap<String, AggShape> = HashMap::new();
    let mut visiting: HashSet<String> = HashSet::new();
    for t in roots {
        shape_of(w, t, &mut out, &mut visiting)?;
    }
    Ok(out)
}

/// 函数体里出现过的类型（局部变量、表达式结果），用于补齐“签名里没有、
/// 但函数体里要按槽布局”的聚合（例如 `d.Get(k)` 得到的 `Option<int>`）。
fn body_types(decl: &FnDecl) -> Vec<Ty> {
    fn walk_block(b: &Block, out: &mut Vec<Ty>) {
        for s in &b.stmts {
            walk_stmt(s, out);
        }
        if let Some(t) = &b.tail {
            walk_expr(t, out);
        }
    }
    fn walk_stmt(s: &Stmt, out: &mut Vec<Ty>) {
        match s {
            Stmt::Let { ty, value, .. } => {
                if let Some(t) = ty {
                    out.push(t.clone());
                }
                if let Some(v) = value {
                    walk_expr(v, out);
                }
            }
            Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
                walk_expr(target, out);
                walk_expr(value, out);
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => walk_expr(e, out),
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                walk_expr(cond, out);
                walk_block(body, out);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init.as_deref() {
                    walk_stmt(i, out);
                }
                if let Some(c) = cond.as_ref() {
                    walk_expr(c, out);
                }
                if let Some(s) = step.as_deref() {
                    walk_stmt(s, out);
                }
                walk_block(body, out);
            }
            Stmt::Loop { body, .. } => walk_block(body, out),
            Stmt::Try {
                body,
                catch_block,
                finally,
                ..
            } => {
                walk_block(body, out);
                if let Some(b) = catch_block.as_ref() {
                    walk_block(b, out);
                }
                if let Some(b) = finally.as_ref() {
                    walk_block(b, out);
                }
            }
            _ => {}
        }
    }
    fn walk_expr(e: &Expr, out: &mut Vec<Ty>) {
        if let Some(t) = &e.ty {
            out.push(t.clone());
        }
        match &e.kind {
            ExprKind::Call { callee, args, .. } => {
                walk_expr(callee, out);
                for a in args {
                    walk_expr(a, out);
                }
            }
            ExprKind::Field(x, _)
            | ExprKind::Unary { expr: x, .. }
            | ExprKind::Move(x)
            | ExprKind::Cast { expr: x, .. }
            | ExprKind::Try(x)
            | ExprKind::Await(x) => walk_expr(x, out),
            ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr(lhs, out);
                walk_expr(rhs, out);
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                walk_expr(cond, out);
                walk_block(then_blk, out);
                if let Some(e2) = else_blk.as_deref() {
                    walk_expr(e2, out);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_expr(scrut, out);
                for a in arms {
                    walk_expr(&a.body, out);
                }
            }
            ExprKind::Block(b) => walk_block(b, out),
            ExprKind::Guard(b) => walk_block(b, out),
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    walk_expr(v, out);
                }
            }
            ExprKind::Interp(parts) => {
                for p in parts {
                    if let crate::ast::InterpPart::Expr(x) = p {
                        walk_expr(x, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk_block(&decl.body, &mut out);
    out
}

fn is_float(t: &Ty) -> bool {
    matches!(t, Ty::Prim(p) if p.is_float())
}

/// 函数体里最大的 `catch` 变量槽号（没有 `try` 时返回 None）。
fn max_catch_slot(b: &Block) -> Option<u32> {
    fn in_block(b: &Block, best: &mut Option<u32>) {
        for s in &b.stmts {
            in_stmt(s, best);
        }
        if let Some(t) = &b.tail {
            in_expr(t, best);
        }
    }
    fn in_stmt(s: &Stmt, best: &mut Option<u32>) {
        match s {
            Stmt::Let { value: Some(v), .. } => in_expr(v, best),
            Stmt::Let { value: None, .. } => {}
            Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
                in_expr(target, best);
                in_expr(value, best);
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => in_expr(e, best),
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                in_expr(cond, best);
                in_block(body, best);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init.as_deref() {
                    in_stmt(i, best);
                }
                if let Some(c) = cond.as_ref() {
                    in_expr(c, best);
                }
                if let Some(s) = step.as_deref() {
                    in_stmt(s, best);
                }
                in_block(body, best);
            }
            Stmt::Loop { body, .. } => in_block(body, best),
            Stmt::Try {
                body,
                catch_block,
                finally,
                catch_slot,
                ..
            } => {
                if best.map(|b| *catch_slot > b).unwrap_or(true) {
                    *best = Some(*catch_slot);
                }
                in_block(body, best);
                if let Some(b) = catch_block.as_ref() {
                    in_block(b, best);
                }
                if let Some(b) = finally.as_ref() {
                    in_block(b, best);
                }
            }
            _ => {}
        }
    }
    fn in_expr(e: &Expr, best: &mut Option<u32>) {
        match &e.kind {
            ExprKind::Call { callee, args, .. } => {
                in_expr(callee, best);
                for a in args {
                    in_expr(a, best);
                }
            }
            ExprKind::Field(x, _)
            | ExprKind::Unary { expr: x, .. }
            | ExprKind::Move(x)
            | ExprKind::Cast { expr: x, .. }
            | ExprKind::Try(x)
            | ExprKind::Await(x) => in_expr(x, best),
                    | ExprKind::Cancel(x) => in_expr(x, best),
            ExprKind::Binary { lhs, rhs, .. } => {
                in_expr(lhs, best);
                in_expr(rhs, best);
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                in_expr(cond, best);
                in_block(then_blk, best);
                if let Some(e2) = else_blk.as_deref() {
                    in_expr(e2, best);
                }
            }
            ExprKind::Match { scrut, arms } => {
                in_expr(scrut, best);
                for a in arms {
                    in_expr(&a.body, best);
                }
            }
            ExprKind::Block(b) | ExprKind::Guard(b) => in_block(b, best),
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    in_expr(v, best);
                }
            }
            ExprKind::Interp(parts) => {
                for p in parts {
                    if let crate::ast::InterpPart::Expr(x) = p {
                        in_expr(x, best);
                    }
                }
            }
            _ => {}
        }
    }
    let mut best: Option<u32> = None;
    in_block(b, &mut best);
    best
}

fn is_signed(t: &Ty) -> bool {
    matches!(t, Ty::Prim(p) if p.signed())
}

fn is_unit(t: &Ty) -> bool {
    matches!(t, Ty::Unit)
}

/// 运行时调用的一个实参：值、取地址、立即整数、或本帧内的出缓冲地址。
enum RtArg<'a> {
    Val(&'a Expr),
    Addr(&'a Expr),
    Int(i64),
    Out(usize),
}

// ── 代码生成 ──────────────────────────────────────────────────────────────

struct Gen<'a> {
    w: &'a World,
    sigs: &'a HashMap<String, FnSig>,
    /// 本次导出涉及的全部聚合类型（含嵌套）。key 是 `Ty::display()`。
    shapes: &'a HashMap<String, AggShape>,
    asm: String,
    /// 字符串常量落在 `.data`，与 `.code` 分开收集，最后统一拼接。
    data: String,
    label: u32,
    string_label: u32,
    max_args: usize,
    /// 当前嵌套循环的 (break 标签, continue 标签)。
    loops: Vec<(String, String)>,
    imports: Vec<Import>,
    externs: HashSet<String>,
    /// `.asm` 里除了导出函数还要带的运行时辅助例程（按名字去重）。
    helpers: HashSet<&'static str>,
    /// `.rt.c` 里被引用的运行时函数（非空时随产物一起写出 C 运行时）。
    rt_used: HashSet<&'static str>,
    /// `.com.c` 里被引用的 COM 运行时函数（非空时随产物一起写出）。
    com_used: HashSet<&'static str>,
    /// 当前嵌套的 try 块：`?` 优先跳到最近的 catch。
    try_ctx: Vec<TryCtx>,
    /// 模块内所有 struct 的最大字节数，用于给字面量/实参暂存区定块大小。
    max_struct: usize,
}

impl<'a> Gen<'a> {
    fn next_label(&mut self, prefix: &str) -> String {
        self.label += 1;
        format!("{prefix}_{}", self.label)
    }

    fn mem(off: usize) -> String {
        format!("qword ptr [rbp-{off}]")
    }

    /// 聚合形状查找（导出集合已校验过，正常情况下一定命中）。
    fn agg(&self, t: &Ty) -> Option<&AggShape> {
        self.shapes.get(&t.display())
    }

    /// 聚合的字节数（槽数 × 8）；非聚合返回 0。
    fn agg_bytes(&self, t: &Ty) -> usize {
        self.agg(t).map(|a| a.slots * 8).unwrap_or(0)
    }

    /// 变体字段表：结构体传 `tag=None` 取字段，枚举类按 tag 取载荷。
    fn variant_fields(&self, t: &Ty, tag: u32) -> Vec<SlotField> {
        match self.agg(t) {
            Some(a) => a
                .variants
                .iter()
                .find(|v| v.tag == tag)
                .map(|v| v.fields.clone())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    }

    fn float_mem(off: usize, ty: &Ty) -> String {
        if matches!(ty, Ty::Prim(Prim::F32)) {
            format!("dword ptr [rbp-{off}]")
        } else {
            format!("qword ptr [rbp-{off}]")
        }
    }

    fn emit_load_slot(&mut self, slot: u32, ty: &Ty) {
        if is_float(ty) {
            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                "movss"
            } else {
                "movsd"
            };
            let m = Self::float_mem(FnPlan::slot_off(slot), ty);
            let _ = writeln!(self.asm, "    {ins} xmm0, {m}");
        } else {
            let m = Self::mem(FnPlan::slot_off(slot));
            let _ = writeln!(self.asm, "    mov rax, {m}");
        }
    }

    fn emit_store_slot(&mut self, slot: u32, ty: &Ty) {
        if is_float(ty) {
            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                "movss"
            } else {
                "movsd"
            };
            let m = Self::float_mem(FnPlan::slot_off(slot), ty);
            let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
        } else {
            let m = Self::mem(FnPlan::slot_off(slot));
            let _ = writeln!(self.asm, "    mov {m}, rax");
        }
    }

    fn emit_wstr_literal(&mut self, units: &[u16]) -> String {
        self.string_label += 1;
        let label = format!("pnb_wstr_{}", self.string_label);
        let body = units
            .iter()
            .map(|u| format!("{u:04X}h"))
            .chain(std::iter::once("0000h".to_string()))
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(self.data, "ALIGN 2\n{label} dw {body}");
        label
    }

    fn emit_str_literal(&mut self, text: &str) -> String {
        self.string_label += 1;
        let label = format!("pnb_str_{}", self.string_label);
        let body = text
            .as_bytes()
            .iter()
            .map(|b| format!("{b:02X}h"))
            .chain(std::iter::once("00h".to_string()))
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(self.data, "ALIGN 1\n{label} db {body}");
        label
    }

    fn zero_value(&mut self, ty: &Ty) {
        if is_float(ty) {
            let _ = writeln!(self.asm, "    pxor xmm0, xmm0");
        } else {
            let _ = writeln!(self.asm, "    xor eax, eax");
        }
    }

    fn zero_bytes_at(&mut self, off: usize, size: usize) {
        let _ = writeln!(self.asm, "    xor eax, eax");
        for k in 0..(size / 8) {
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rax", off - 8 * k);
        }
    }

    /// 把 `[rax]` 起的 `size` 字节拷到 `[rbp-off]`。
    fn copy_from_rax_to_frame(&mut self, off: usize, size: usize) {
        for k in 0..(size / 8) {
            let _ = writeln!(self.asm, "    mov rcx, qword ptr [rax+{}]", 8 * k);
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rcx", off - 8 * k);
        }
    }

    /// 把 `[rax]` 起的 `size` 字节拷到 `rcx` 指向的地址。
    fn copy_from_rax_to_rcx(&mut self, size: usize) {
        for k in 0..(size / 8) {
            let _ = writeln!(self.asm, "    mov rdx, qword ptr [rax+{}]", 8 * k);
            let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rdx", 8 * k);
        }
    }

    fn build_plan(&mut self, sig: &FnSig, body: &Block, locals: usize) -> Result<FnPlan, String> {
        let mut slot_tys: HashMap<u32, Ty> = HashMap::new();
        let mut catch_tys: HashMap<u32, Ty> = HashMap::new();
        for (i, (_, ty)) in sig.params.iter().enumerate() {
            if self.agg(ty).is_some() {
                slot_tys.insert(i as u32, ty.clone());
            }
        }
        collect_agg_slots(self, body, &mut slot_tys, &mut catch_tys);

        // 聚合形参各要一格私有槽保存入参指针（返回前据此把改动抄回原对象）。
        let mut locals = locals;
        let mut agg_ptrs: Vec<(u32, u32)> = Vec::new();
        for (i, (_, ty)) in sig.params.iter().enumerate() {
            if self.agg(ty).is_some() {
                agg_ptrs.push((i as u32, locals as u32));
                locals += 1;
            }
        }

        // 标量槽：`(slot+1)*8`；二元运算暂存区紧跟其后；实参暂存区再往后；
        // 聚合 arena 从隐藏出参指针之下开始，逐块向下（偏移递增）分配。
        let hidden_off = (locals + 8 + 7 * MAX_ARGS + 8) * 8;
        let mut arena_top = hidden_off - 8;
        let mut entries: Vec<(u32, Ty)> = slot_tys.into_iter().collect();
        entries.sort_by_key(|(s, _)| *s);
        let mut struct_slots = HashMap::new();
        let mut max_struct = self.max_struct.max(8);
        for (slot, ty) in entries {
            let size = self.agg_bytes(&ty).max(8);
            max_struct = max_struct.max(size);
            // 聚合以 `rbp-off` 为基址，占 `[off-size, off]` 这段偏移。
            struct_slots.insert(slot, (arena_top, size));
            arena_top -= size;
        }
        let lit_top = arena_top;
        let lit_size = max_struct;
        let stage_top = lit_top - 4 * lit_size;
        let stage_size = max_struct;
        let stage_total = 2 * MAX_ARGS * stage_size;
        let stack_args = self.max_args.saturating_sub(4) * 8;
        let raw = stage_top + stage_total + stack_args + 64;
        let frame = ((raw + 15) & !15) as i32;
        if frame > 64 * 1024 {
            return Err(format!(
                "原生后端帧过大（{frame} 字节）：结构体参数/字面量太多"
            ));
        }
        Ok(FnPlan {
            locals,
            struct_slots,
            catch_tys,
            lit_top,
            lit_size,
            stage_top,
            stage_size,
            hidden_off,
            agg_ptrs,
            frame,
        })
    }

    fn emit_fn(&mut self, def: &FnDef) -> Result<(), String> {
        let meta = &self.w.fns[def.sig.idx as usize];
        // 捕获槽（`catch` 变量）可能落在 `locals` 之后一格，临时区必须避开它。
        let extra = max_catch_slot(&def.decl.body).map(|s| s as usize + 1).unwrap_or(0);
        let locals = (meta.locals as usize)
            .max(def.sig.params.len())
            .max(extra)
            .max(1);
        let plan = self.build_plan(&def.sig, &def.decl.body, locals)?;
        let ret_label = self.next_label("ret");
        let sret = self.agg(&def.sig.ret).is_some();
        let _ = writeln!(
            self.asm,
            "\n; {}\nPUBLIC {}\n{} PROC",
            def.sig.name, def.sig.symbol, def.sig.symbol
        );
        let _ = writeln!(self.asm, "    push rbp");
        let _ = writeln!(self.asm, "    mov rbp, rsp");
        if plan.frame > 0 {
            let _ = writeln!(self.asm, "    sub rsp, {}", plan.frame);
        }
        let ctx = FnCtx {
            plan,
            ret_ty: def.sig.ret.clone(),
            ret_label: ret_label.clone(),
            sret,
        };
        self.save_params(&ctx, &def.sig)?;
        self.emit_block(&def.decl.body, &ctx, 0)?;
        if is_unit(&def.sig.ret) {
            // void：不要求返回值。
        } else if ctx.sret {
            let size = self.agg_bytes(&ctx.ret_ty).max(8);
            if let Some(t) = &def.decl.body.tail {
                self.emit_struct_result(t, &ctx, 0)?;
            } else {
                // 没有尾表达式：给 C 调用方一个清零的结构体。
                let _ = writeln!(
                    self.asm,
                    "    mov rcx, qword ptr [rbp-{}]",
                    ctx.plan.hidden_off
                );
                let _ = writeln!(self.asm, "    xor eax, eax");
                for k in 0..(size / 8) {
                    let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 * k);
                }
                let _ = writeln!(
                    self.asm,
                    "    mov rax, qword ptr [rbp-{}]",
                    ctx.plan.hidden_off
                );
            }
        } else if def.decl.body.tail.is_none() {
            // 没有尾表达式时给 C ABI 一个确定的零值；显式 return 已跳到 ret。
            self.zero_value(&def.sig.ret);
        }
        let _ = writeln!(self.asm, "{}:", ret_label);
        // 聚合形参写回：参考实现里形参就是实参对象，改动必须对调用方可见。
        // 只用 rcx/rdx，`rax`/`xmm0` 里的返回值不受影响。
        for (pidx, pslot) in ctx.plan.agg_ptrs.clone() {
            let Some((off, size)) = ctx.plan.struct_slots.get(&pidx).copied() else {
                continue;
            };
            let _ = writeln!(
                self.asm,
                "    mov rdx, qword ptr [rbp-{}]",
                FnPlan::slot_off(pslot)
            );
            for k in 0..(size / 8) {
                let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{}]", off - 8 * k);
                let _ = writeln!(self.asm, "    mov qword ptr [rdx+{}], rcx", 8 * k);
            }
        }
        let _ = writeln!(self.asm, "    leave");
        let _ = writeln!(self.asm, "    ret");
        let _ = writeln!(self.asm, "{} ENDP", def.sig.symbol);
        if def.sig.is_async {
            self.emit_start_thunk(&def.sig)?;
        }
        Ok(())
    }

    /// `async fn` 的任务入口：`(void *argblock, void *ret)` → 常规调用。
    ///
    /// 实参在调用点已经求值并按 8 字节槽写进 `argblock`（聚合实参存指针），
    /// 入口把它们摊回寄存器/栈，再调用同步体；标量返回值写回 `ret`。
    fn emit_start_thunk(&mut self, sig: &FnSig) -> Result<(), String> {
        let sret = self.agg(&sig.ret).is_some();
        let shift = usize::from(sret);
        let total = sig.params.len() + shift;
        let stack_args = total.saturating_sub(4);
        let frame = (32 + stack_args * 8 + 16).div_ceil(16) * 16;
        let sym = start_symbol(&sig.symbol);
        let _ = writeln!(
            self.asm,
            "\n; `{}` 的任务入口（协程运行时调用）\nPUBLIC {sym}\n{sym} PROC",
            sig.name
        );
        let _ = writeln!(self.asm, "    push rbp");
        let _ = writeln!(self.asm, "    mov rbp, rsp");
        let _ = writeln!(self.asm, "    sub rsp, {frame}");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-8], rcx");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-16], rdx");
        if sret {
            let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-16]");
        }
        for (i, (_, ty)) in sig.params.iter().enumerate() {
            let pos = i + shift;
            let off = 8 * i;
            if is_float(ty) {
                if pos < 4 {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-8]");
                    let _ = writeln!(self.asm, "    movq xmm{pos}, qword ptr [rax+{off}]");
                } else {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-8]");
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rax+{off}]");
                    let _ = writeln!(
                        self.asm,
                        "    mov qword ptr [rsp+{}], rax",
                        32 + (pos - 4) * 8
                    );
                }
            } else if pos < 4 {
                let reg = ["rcx", "rdx", "r8", "r9"][pos];
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-8]");
                let _ = writeln!(self.asm, "    mov {reg}, qword ptr [rax+{off}]");
            } else {
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-8]");
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rax+{off}]");
                let _ = writeln!(
                    self.asm,
                    "    mov qword ptr [rsp+{}], rax",
                    32 + (pos - 4) * 8
                );
            }
        }
        let _ = writeln!(self.asm, "    call {}", sig.symbol);
        if !sret && !is_unit(&sig.ret) {
            let _ = writeln!(self.asm, "    mov rdx, qword ptr [rbp-16]");
            if is_float(&sig.ret) {
                let ins = if matches!(sig.ret, Ty::Prim(Prim::F32)) {
                    "movss"
                } else {
                    "movsd"
                };
                let _ = writeln!(self.asm, "    {ins} qword ptr [rdx], xmm0");
            } else {
                let _ = writeln!(self.asm, "    mov qword ptr [rdx], rax");
            }
        }
        let _ = writeln!(self.asm, "    leave");
        let _ = writeln!(self.asm, "    ret");
        let _ = writeln!(self.asm, "{sym} ENDP");
        Ok(())
    }

    fn save_params(&mut self, ctx: &FnCtx, sig: &FnSig) -> Result<(), String> {
        let shift = if ctx.sret { 1 } else { 0 };
        if ctx.sret {
            let _ = writeln!(
                self.asm,
                "    mov qword ptr [rbp-{}], rcx",
                ctx.plan.hidden_off
            );
        }
        for (i, (_, ty)) in sig.params.iter().enumerate() {
            let pos = i + shift;
            if self.agg(ty).is_some() {
                let (off, size) = *ctx
                    .plan
                    .struct_slots
                    .get(&(i as u32))
                    .ok_or_else(|| format!("结构体参数 {} 没有分配槽位", i))?;
                if pos < 4 {
                    let _ = writeln!(self.asm, "    mov rax, {}", ["rcx", "rdx", "r8", "r9"][pos]);
                } else {
                    let _ = writeln!(
                        self.asm,
                        "    mov rax, qword ptr [rbp+{}]",
                        48 + (pos - 4) * 8
                    );
                }
                // 入参指针先记进私有槽：返回前要按它把本帧的副本抄回去。
                if let Some((_, pslot)) = ctx.plan.agg_ptrs.iter().find(|(p, _)| *p == i as u32) {
                    let _ = writeln!(
                        self.asm,
                        "    mov qword ptr [rbp-{}], rax",
                        FnPlan::slot_off(*pslot)
                    );
                }
                self.copy_from_rax_to_frame(off, size);
                continue;
            }
            if is_float(ty) {
                let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                    "movss"
                } else {
                    "movsd"
                };
                let m = Self::float_mem(FnPlan::slot_off(i as u32), ty);
                if pos < 4 {
                    let _ = writeln!(self.asm, "    {ins} {m}, xmm{pos}");
                } else {
                    // 浮点栈参数按调用者压栈的 8 字节槽读取（shadow space 32 字节）。
                    let _ = writeln!(
                        self.asm,
                        "    {ins} xmm0, qword ptr [rbp+{}]",
                        48 + (pos - 4) * 8
                    );
                    let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                }
            } else {
                let m = Self::mem(FnPlan::slot_off(i as u32));
                if pos < 4 {
                    let reg = ["rcx", "rdx", "r8", "r9"][pos];
                    let _ = writeln!(self.asm, "    {}", extend_from_reg(ty, reg));
                    let _ = writeln!(self.asm, "    mov {m}, rax");
                } else {
                    let off = 48 + (pos - 4) * 8;
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp+{off}]");
                    let _ = writeln!(self.asm, "    mov {m}, rax");
                }
            }
        }
        Ok(())
    }

    fn emit_block(&mut self, b: &Block, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        for s in &b.stmts {
            self.emit_stmt(s, ctx, depth)?;
        }
        if let Some(t) = &b.tail {
            self.emit_expr(t, ctx, depth)?;
        }
        Ok(())
    }

    fn emit_stmt(&mut self, stmt: &Stmt, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        match stmt {
            // `Unsafe { … }` 在原生后端同样只是语义边界：里面的语句照常生成，
            // 指针解引用由 Load/Store 指令负责。
            Stmt::Unsafe { body, .. } => {
                self.emit_block(body, ctx, depth)?;
                Ok(())
            }
            Stmt::Try {
                body,
                catch_name: _,
                catch_block,
                finally,
                catch_slot,
                ..
            } => {
                let catch_l = self.next_label("catch");
                let end_l = self.next_label("tryend");
                self.try_ctx.push(TryCtx {
                    catch_label: catch_l.clone(),
                    slot: *catch_slot,
                });
                let r = self.emit_block(body, ctx, depth);
                self.try_ctx.pop();
                r?;
                // finally 在两条路径末尾各展开一次：这里没有析构/栈展开，重复代码
                // 换来的是一致的执行顺序，且不会引入跳转表。
                if let Some(f) = finally {
                    self.emit_block(f, ctx, depth)?;
                }
                let _ = writeln!(self.asm, "    jmp {end_l}");
                let _ = writeln!(self.asm, "{catch_l}:");
                if let Some(b) = catch_block {
                    self.emit_block(b, ctx, depth)?;
                }
                if let Some(f) = finally {
                    self.emit_block(f, ctx, depth)?;
                }
                let _ = writeln!(self.asm, "{end_l}:");
                Ok(())
            }
            Stmt::Let {
                slot, ty, value, ..
            } => {
                let vt = ty
                    .clone()
                    .or_else(|| value.as_ref().and_then(|v| v.ty.clone()))
                    .unwrap_or(Ty::Unit);
                if self.agg(&vt).is_some() {
                    let (off, size) = *ctx
                        .plan
                        .struct_slots
                        .get(slot)
                        .ok_or_else(|| format!("结构体局部变量没有分配槽位（行 {}）", stmt_line(stmt)))?;
                    match value {
                        Some(v) => self.emit_agg_into(off, v, ctx, depth)?,
                        None => self.zero_bytes_at(off, size),
                    }
                    return Ok(());
                }
                if let Some(v) = value {
                    self.emit_expr(v, ctx, depth)?;
                    let vt2 = v.ty.as_ref().or(ty.as_ref()).cloned().unwrap_or(Ty::Unit);
                    self.emit_store_slot(*slot, &vt2);
                } else {
                    let vt2 = ty.clone().unwrap_or(Ty::Unit);
                    self.zero_value(&vt2);
                    self.emit_store_slot(*slot, &vt2);
                }
                Ok(())
            }
            Stmt::Assign { target, value, .. } => {
                let vt = value
                    .ty
                    .clone()
                    .or_else(|| target.ty.clone())
                    .unwrap_or(Ty::Unit);
                if self.agg(&vt).is_some() {
                    let dest = self.field_addr_off(target, ctx).ok_or_else(|| {
                        format!(
                            "原生 v2 只支持把结构体整体赋给局部变量或字段（行 {}）",
                            target.line
                        )
                    })?;
                    self.emit_agg_into(dest, value, ctx, depth)?;
                    return Ok(());
                }
                match &target.kind {
                    ExprKind::Field(..) => {
                        let off = self.field_addr_off(target, ctx).ok_or_else(|| {
                            format!("原生后端只支持给局部聚合的字段赋值（行 {}）", target.line)
                        })?;
                        self.emit_expr(value, ctx, depth)?;
                        self.store_at(off, &vt);
                        Ok(())
                    }
                    _ => {
                        let slot = local_slot(target)?;
                        self.emit_expr(value, ctx, depth)?;
                        self.emit_store_slot(slot, &vt);
                        Ok(())
                    }
                }
            }
            Stmt::AssignOp {
                target, op, value, ..
            } => {
                let vt = target
                    .ty
                    .clone()
                    .or_else(|| value.ty.clone())
                    .unwrap_or(Ty::Unit);
                let direct = self.field_addr_off(target, ctx);
                let slot = match &target.res {
                    Some(Resolved::Local(s)) => Some(*s),
                    _ => None,
                };
                if direct.is_none() && slot.is_none() {
                    return Err(format!(
                        "原生 v2 只能给局部变量或结构体字段做复合赋值（行 {}）",
                        target.line
                    ));
                }
                self.emit_expr(target, ctx, depth)?;
                let lhs_off = FnPlan::scratch_off(ctx.plan.locals, depth);
                if is_float(&vt) {
                    let ins = if matches!(vt, Ty::Prim(Prim::F32)) {
                        "movss"
                    } else {
                        "movsd"
                    };
                    let m = Self::float_mem(lhs_off, &vt);
                    let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                    self.emit_expr(value, ctx, depth + 1)?;
                    let _ = writeln!(self.asm, "    movaps xmm1, xmm0");
                    let _ = writeln!(self.asm, "    {ins} xmm0, {m}");
                    self.emit_float_bin(op, &vt);
                } else {
                    let _ = writeln!(self.asm, "    mov [rbp-{lhs_off}], rax");
                    self.emit_expr(value, ctx, depth + 1)?;
                    let _ = writeln!(self.asm, "    mov rcx, rax");
                    let _ = writeln!(self.asm, "    mov rax, [rbp-{lhs_off}]");
                    self.emit_int_bin(op, &vt)?;
                }
                if let Some(off) = direct {
                    if is_float(&vt) {
                        let ins = if matches!(vt, Ty::Prim(Prim::F32)) {
                            "movss"
                        } else {
                            "movsd"
                        };
                        let m = Self::float_mem(off, &vt);
                        let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                    } else {
                        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
                    }
                } else if let Some(slot) = slot {
                    self.emit_store_slot(slot, &vt);
                }
                Ok(())
            }
            Stmt::Expr(e) => self.emit_expr(e, ctx, depth),
            Stmt::Return(v, _) => {
                match v {
                    Some(v) if ctx.sret => self.emit_struct_result(v, ctx, depth)?,
                    Some(v) => self.emit_expr(v, ctx, depth)?,
                    None => self.zero_value(&ctx.ret_ty),
                }
                let _ = writeln!(self.asm, "    jmp {}", ctx.ret_label);
                Ok(())
            }
            Stmt::While { cond, body, .. } => {
                let start = self.next_label("while");
                let end = self.next_label("wend");
                let _ = writeln!(self.asm, "{start}:");
                self.emit_expr(cond, ctx, depth)?;
                let _ = writeln!(self.asm, "    test eax, eax");
                let _ = writeln!(self.asm, "    jz {end}");
                self.loops.push((end.clone(), start.clone()));
                let r = self.emit_block(body, ctx, depth);
                self.loops.pop();
                r?;
                let _ = writeln!(self.asm, "    jmp {start}");
                let _ = writeln!(self.asm, "{end}:");
                Ok(())
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init {
                    self.emit_stmt(i, ctx, depth)?;
                }
                let start = self.next_label("for");
                let step_l = self.next_label("fstep");
                let end = self.next_label("fend");
                let _ = writeln!(self.asm, "{start}:");
                if let Some(c) = cond {
                    self.emit_expr(c, ctx, depth)?;
                    let _ = writeln!(self.asm, "    test eax, eax");
                    let _ = writeln!(self.asm, "    jz {end}");
                }
                self.loops.push((end.clone(), step_l.clone()));
                let r = self.emit_block(body, ctx, depth);
                self.loops.pop();
                r?;
                let _ = writeln!(self.asm, "{step_l}:");
                if let Some(s) = step {
                    self.emit_stmt(s, ctx, depth)?;
                }
                let _ = writeln!(self.asm, "    jmp {start}");
                let _ = writeln!(self.asm, "{end}:");
                Ok(())
            }
            Stmt::DoWhile { body, cond, .. } => {
                let start = self.next_label("do");
                let cond_l = self.next_label("docond");
                let end = self.next_label("doend");
                let _ = writeln!(self.asm, "{start}:");
                self.loops.push((end.clone(), cond_l.clone()));
                let r = self.emit_block(body, ctx, depth);
                self.loops.pop();
                r?;
                let _ = writeln!(self.asm, "{cond_l}:");
                self.emit_expr(cond, ctx, depth)?;
                let _ = writeln!(self.asm, "    test eax, eax");
                let _ = writeln!(self.asm, "    jnz {start}");
                let _ = writeln!(self.asm, "{end}:");
                Ok(())
            }
            Stmt::Loop { body, .. } => {
                let start = self.next_label("loop");
                let end = self.next_label("lend");
                let _ = writeln!(self.asm, "{start}:");
                self.loops.push((end.clone(), start.clone()));
                let r = self.emit_block(body, ctx, depth);
                self.loops.pop();
                r?;
                let _ = writeln!(self.asm, "    jmp {start}");
                let _ = writeln!(self.asm, "{end}:");
                Ok(())
            }
            Stmt::Break(line) => {
                let Some((end, _)) = self.loops.last() else {
                    return Err(format!("break 不在循环内（行 {line}）"));
                };
                let _ = writeln!(self.asm, "    jmp {end}");
                Ok(())
            }
            Stmt::Continue(line) => {
                let Some((_, next)) = self.loops.last() else {
                    return Err(format!("continue 不在循环内（行 {line}）"));
                };
                let _ = writeln!(self.asm, "    jmp {next}");
                Ok(())
            }
        }
    }

    /// 聚合表达式的帧内地址（负偏移）。支持局部变量与字段链。
    fn field_addr_off(&self, e: &Expr, ctx: &FnCtx) -> Option<usize> {
        match &e.kind {
            ExprKind::Path(_) => match &e.res {
                Some(Resolved::Local(slot)) => ctx.plan.struct_slots.get(slot).map(|(off, _)| *off),
                _ => None,
            },
            ExprKind::Field(base, _) => {
                let base_off = self.field_addr_off(base, ctx)?;
                let base_ty = base.ty.clone()?;
                let agg = self.agg(&base_ty)?;
                let idx = match &e.res {
                    Some(Resolved::Field(i)) => *i as usize,
                    _ => return None,
                };
                let slot = agg.fields.get(idx)?.slot;
                Some(base_off - 8 * slot)
            }
            _ => None,
        }
    }

    /// 把聚合表达式落到 `[rbp-off]`。
    fn emit_agg_into(
        &mut self,
        off: usize,
        src: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let ty = src.ty.clone().unwrap_or(Ty::Unit);
        let size = self.agg_bytes(&ty).max(8);
        match &src.kind {
            ExprKind::StructLit { fields, .. } => {
                let agg = self
                    .agg(&ty)
                    .cloned()
                    .ok_or_else(|| format!("结构体字面量缺少类型信息（行 {}）", src.line))?;
                let mut given: HashMap<&str, &Expr> = HashMap::new();
                for (name, value) in fields {
                    given.insert(name.as_str(), value);
                }
                self.zero_bytes_at(off, size);
                for f in &agg.fields {
                    let Some(value) = given.get(f.name.as_str()) else {
                        continue;
                    };
                    let foff = off - 8 * f.slot;
                    if self.agg(&f.ty).is_some() {
                        self.emit_agg_into(foff, value, ctx, depth + 1)?;
                        continue;
                    }
                    self.emit_expr(value, ctx, depth + 1)?;
                    self.store_at(foff, &f.ty);
                }
                Ok(())
            }
            ExprKind::Call { .. } => {
                let tag = match call_callee_res(src) {
                    Some(Resolved::Variant(t)) => Some(*t),
                    _ => None,
                };
                if let Some(tag) = tag {
                    let args = call_args(src);
                    self.emit_variant_into(off, &ty, tag, args, ctx, depth)?;
                    return Ok(());
                }
                // 内建集合操作把自己算在临时块里，这里再整块搬进目的块。
                if let ExprKind::Call { callee, args, .. } = &src.kind {
                    if let Some(Resolved::Builtin(name, _)) = &callee.res {
                        let name: String = (*name).to_string();
                        let args = args.clone();
                        let callee = callee.clone();
                        self.emit_builtin(&name, &callee, &args, src, ctx, depth + 1)?;
                        self.copy_bytes_from_rax(off, size);
                        return Ok(());
                    }
                }
                self.emit_call(src, ctx, depth, Some(off))
            }
            ExprKind::NoneLit => {
                // None 是 Option 的 tag 0，载荷区清零即可。
                self.zero_bytes_at(off, size);
                Ok(())
            }
            ExprKind::AwaitWithin { .. } | ExprKind::Cancel(_) => Err(
                "原生汇编后端还不支持 `await … within` / `cancel`——这两条只在字节码后端可用。\
                 用 `--backend vm`（默认）跑，或把这段逻辑留在 VM 侧。"
                    .into(),
            ),
            ExprKind::Await(_) => {
                self.emit_expr(src, ctx, depth)?;
                self.copy_bytes_from_rax(off, size);
                Ok(())
            }
            // `guard { … }` / `expr?` 在表达式位置直接求值成 Result 块的地址，
            // 这里整块搬到目的槽。
            ExprKind::Guard(_) | ExprKind::Try(_) => {
                self.emit_expr(src, ctx, depth + 1)?;
                self.copy_bytes_from_rax(off, size);
                Ok(())
            }
            ExprKind::Block(b) => {
                self.emit_block(b, ctx, depth)?;
                match &b.tail {
                    Some(t) => self.emit_agg_into(off, t, ctx, depth),
                    None => Ok(()),
                }
            }
            ExprKind::Path(_) if matches!(src.res, Some(Resolved::Variant(_))) => {
                // 无载荷变体（`Color::Red`、`Ok(())` 之外的 unit 变体）只写 tag。
                let tag = match &src.res {
                    Some(Resolved::Variant(t)) => *t,
                    _ => 0,
                };
                self.zero_bytes_at(off, size);
                if self.agg(&ty).map(|a| a.tag).unwrap_or(false) {
                    let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], {tag}");
                }
                Ok(())
            }
            ExprKind::Move(inner) | ExprKind::Cast { expr: inner, .. } => {
                self.emit_agg_into(off, inner, ctx, depth)
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                let else_l = self.next_label("aelse");
                let end = self.next_label("aend");
                self.emit_expr(cond, ctx, depth)?;
                let _ = writeln!(self.asm, "    test eax, eax");
                let _ = writeln!(self.asm, "    jz {else_l}");
                match &then_blk.tail {
                    Some(t) => self.emit_agg_into(off, t, ctx, depth)?,
                    None => self.zero_bytes_at(off, size),
                }
                let _ = writeln!(self.asm, "    jmp {end}");
                let _ = writeln!(self.asm, "{else_l}:");
                match else_blk.as_deref() {
                    Some(e2) => self.emit_agg_into(off, e2, ctx, depth)?,
                    None => self.zero_bytes_at(off, size),
                }
                let _ = writeln!(self.asm, "{end}:");
                Ok(())
            }
            ExprKind::Match { scrut, arms } => {
                self.emit_match_into(off, scrut, arms, src, ctx, depth)
            }
            _ => {
                self.emit_addr(src, ctx, depth)?;
                self.copy_from_rax_to_frame(off, size);
                Ok(())
            }
        }
    }

    /// 变体构造：首槽写 tag，其后按变体字段顺序写载荷。
    fn emit_variant_into(
        &mut self,
        off: usize,
        ty: &Ty,
        tag: u32,
        args: Vec<&Expr>,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let size = self.agg_bytes(ty).max(8);
        self.zero_bytes_at(off, size);
        if self.agg(ty).map(|a| a.tag).unwrap_or(false) {
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], {tag}");
        }
        let fields = self.variant_fields(ty, tag);
        for (i, a) in args.iter().enumerate() {
            let Some(f) = fields.get(i) else {
                return Err(format!(
                    "变体载荷参数多于字段数（`{}` tag {tag}，行 {}）",
                    ty.display(),
                    a.line
                ));
            };
            let foff = off - 8 * f.slot;
            if self.agg(&f.ty).is_some() {
                self.emit_agg_into(foff, a, ctx, depth + 1)?;
                continue;
            }
            self.emit_expr(a, ctx, depth + 1)?;
            self.store_at(foff, &f.ty);
        }
        Ok(())
    }

    /// 把 `rax`/`xmm0` 写进 `[rbp-off]`，按类型选宽度。
    fn store_at(&mut self, off: usize, ty: &Ty) {
        if is_float(ty) {
            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                "movss"
            } else {
                "movsd"
            };
            let m = Self::float_mem(off, ty);
            let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
        } else if matches!(ty, Ty::Prim(Prim::Bool)) {
            let _ = writeln!(self.asm, "    movzx eax, al");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::I8)) {
            let _ = writeln!(self.asm, "    movsx rax, al");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::U8)) {
            let _ = writeln!(self.asm, "    movzx eax, al");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::I16)) {
            let _ = writeln!(self.asm, "    movsx rax, ax");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::U16)) {
            let _ = writeln!(self.asm, "    movzx eax, ax");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::I32)) {
            // ABI 槽固定 8 字节：写入时符号扩展，C 侧按 int64 读才对。
            let _ = writeln!(self.asm, "    movsxd rax, eax");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else if matches!(ty, Ty::Prim(Prim::U32)) {
            let _ = writeln!(self.asm, "    mov eax, eax");
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        } else {
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
        }
    }

    /// 从 `[rbp-off]` 读进 `rax`/`xmm0`，按类型选宽度与符号扩展。
    fn load_at(&mut self, off: usize, ty: &Ty) {
        if is_float(ty) {
            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                "movss"
            } else {
                "movsd"
            };
            let m = Self::float_mem(off, ty);
            let _ = writeln!(self.asm, "    {ins} xmm0, {m}");
        } else if let Ty::Prim(p) = ty {
            match p {
                Prim::I8 => {
                    let _ = writeln!(self.asm, "    movsx rax, byte ptr [rbp-{off}]");
                }
                Prim::U8 | Prim::Bool => {
                    let _ = writeln!(self.asm, "    movzx eax, byte ptr [rbp-{off}]");
                }
                Prim::I16 => {
                    let _ = writeln!(self.asm, "    movsx rax, word ptr [rbp-{off}]");
                }
                Prim::U16 => {
                    let _ = writeln!(self.asm, "    movzx eax, word ptr [rbp-{off}]");
                }
                Prim::I32 => {
                    let _ = writeln!(self.asm, "    movsxd rax, dword ptr [rbp-{off}]");
                }
                Prim::U32 => {
                    let _ = writeln!(self.asm, "    mov eax, dword ptr [rbp-{off}]");
                }
                _ => {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{off}]");
                }
            }
        } else {
            let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{off}]");
        }
    }

    /// 聚合表达式求值为地址（`rax`）。
    fn emit_addr(&mut self, e: &Expr, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        match &e.kind {
            ExprKind::StructLit { .. } | ExprKind::Call { .. } | ExprKind::If { .. }
            | ExprKind::Match { .. } | ExprKind::NoneLit | ExprKind::Await(_) => {
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                let size = self.agg_bytes(&ty).max(8);
                if size > ctx.plan.lit_size {
                    return Err(format!("聚合临时值过大（行 {}）", e.line));
                }
                let off = ctx.plan.lit_addr(depth);
                self.emit_agg_into(off, e, ctx, depth)?;
                let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                Ok(())
            }
            ExprKind::Path(_) if matches!(e.res, Some(Resolved::Variant(_))) => {
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                let size = self.agg_bytes(&ty).max(8);
                if size > ctx.plan.lit_size {
                    return Err(format!("聚合临时值过大（行 {}）", e.line));
                }
                let off = ctx.plan.lit_addr(depth);
                self.emit_agg_into(off, e, ctx, depth)?;
                let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                Ok(())
            }
            ExprKind::Move(inner) => self.emit_addr(inner, ctx, depth),
            ExprKind::Block(b) => {
                self.emit_block(b, ctx, depth)?;
                match &b.tail {
                    Some(t) => self.emit_addr(t, ctx, depth),
                    None => Err(format!("聚合块没有尾表达式（行 {}）", e.line)),
                }
            }
            _ => match self.field_addr_off(e, ctx) {
                Some(off) => {
                    let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                    Ok(())
                }
                None => Err(format!(
                    "原生后端不支持这个聚合表达式（行 {}，种类 {}，res {:?}，ty {:?}）：只支持局部变量、字段、字面量、条件/匹配与原生调用",
                    e.line,
                    expr_kind_name(&e.kind),
                    e.res,
                    e.ty
                )),
            },
        }
    }

    /// 聚合返回值：写进隐藏出参，并让 `rax` 指回去。
    fn emit_struct_result(&mut self, value: &Expr, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        let size = self.agg_bytes(&ctx.ret_ty).max(8);
        self.emit_addr(value, ctx, depth)?;
        let _ = writeln!(
            self.asm,
            "    mov rcx, qword ptr [rbp-{}]",
            ctx.plan.hidden_off
        );
        self.copy_from_rax_to_rcx(size);
        let _ = writeln!(
            self.asm,
            "    mov rax, qword ptr [rbp-{}]",
            ctx.plan.hidden_off
        );
        Ok(())
    }

    /// 变体 tag：内建枚举的编号按规范固定，用户枚举按声明顺序。
    fn variant_tag(&self, ty: &Ty, path: &[String]) -> u32 {
        let want = path.last().map(|s| s.as_str()).unwrap_or("");
        if let Some(a) = self.agg(ty) {
            if let Some(v) = a.variants.iter().find(|v| v.name == want) {
                return v.tag;
            }
        }
        0
    }

    /// 把 `src`（聚合）整块拷到 `[rbp-dest_off]`，或按标量写进槽位。
    fn bind_value(
        &mut self,
        src_off: usize,
        ty: &Ty,
        dest_slot: u32,
        ctx: &FnCtx,
    ) -> Result<(), String> {
        if let Some((doff, size)) = ctx.plan.struct_slots.get(&dest_slot).copied() {
            let _ = writeln!(self.asm, "    lea rax, [rbp-{src_off}]");
            self.copy_from_rax_to_frame(doff, size.min(self.agg_bytes(ty).max(8)));
            return Ok(());
        }
        self.load_at(src_off, ty);
        self.emit_store_slot(dest_slot, ty);
        Ok(())
    }

    /// `match` 的标量结果形式：每个分支求值到 `rax`/`xmm0`。
    fn emit_match(
        &mut self,
        scrut: &Expr,
        arms: &[crate::ast::Arm],
        me: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let (scrut_off, scrut_agg) = self.stage_scrutinee(scrut, ctx, depth)?;
        let end = self.next_label("mend");
        let mut any = false;
        for arm in arms {
            let next = self.next_label("mnext");
            self.arm_test(
                arm,
                Scrut {
                    expr: scrut,
                    off: scrut_off,
                    agg: scrut_agg,
                },
                ctx,
                &next,
                None,
                depth,
            )?;
            self.emit_expr(&arm.body, ctx, depth + 1)?;
            let _ = writeln!(self.asm, "    jmp {end}");
            let _ = writeln!(self.asm, "{next}:");
            any = true;
        }
        let _ = any;
        // 没有分支命中：给一个确定的零值。
        let ty = me.ty.clone().unwrap_or(Ty::Unit);
        self.zero_value(&ty);
        let _ = writeln!(self.asm, "{end}:");
        Ok(())
    }

    /// `match` 的聚合结果形式：每个分支直接写进 `[rbp-off]`。
    fn emit_match_into(
        &mut self,
        off: usize,
        scrut: &Expr,
        arms: &[crate::ast::Arm],
        me: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let (scrut_off, scrut_agg) = self.stage_scrutinee(scrut, ctx, depth)?;
        let end = self.next_label("mend");
        for arm in arms {
            let next = self.next_label("mnext");
            self.arm_test(
                arm,
                Scrut {
                    expr: scrut,
                    off: scrut_off,
                    agg: scrut_agg,
                },
                ctx,
                &next,
                Some(off),
                depth,
            )?;
            self.emit_agg_into(off, &arm.body, ctx, depth + 1)?;
            let _ = writeln!(self.asm, "    jmp {end}");
            let _ = writeln!(self.asm, "{next}:");
        }
        let size = self.agg_bytes(&me.ty.clone().unwrap_or(Ty::Unit)).max(8);
        self.zero_bytes_at(off, size);
        let _ = writeln!(self.asm, "{end}:");
        Ok(())
    }

    /// 把 `rax` 指向的 `size` 字节整块搬到 `[rbp-off]`（保留 `rax` 不变）。
    fn copy_bytes_from_rax(&mut self, off: usize, size: usize) {
        let _ = writeln!(self.asm, "    mov rdx, rax");
        for k in 0..(size.div_ceil(8)) {
            let _ = writeln!(self.asm, "    mov rcx, qword ptr [rdx+{}]", 8 * k);
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rcx", off - 8 * k);
        }
    }

    /// 把被匹配值放到临时位置，返回 (帧偏移, 是否聚合)。
    fn stage_scrutinee(
        &mut self,
        scrut: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(usize, bool), String> {
        let ty = scrut.ty.clone().unwrap_or(Ty::Unit);
        if self.agg(&ty).is_some() {
            let off = ctx.plan.lit_addr(depth);
            self.emit_agg_into(off, scrut, ctx, depth)?;
            Ok((off, true))
        } else {
            let off = FnPlan::scratch_off(ctx.plan.locals, depth);
            self.emit_expr(scrut, ctx, depth)?;
            self.store_at(off, &ty);
            Ok((off, false))
        }
    }

    /// 生成一个分支的模式判定与绑定；不匹配时跳到 `next`。
    ///
    /// `agg_dest` 是“分支体已经写进哪块帧地址”，用于把 `Bind(name)` 的整值绑定
    /// 排除在外——绑定只写槽位，与结果位置无关。
    fn arm_test(
        &mut self,
        arm: &crate::ast::Arm,
        scrut: Scrut<'_>,
        ctx: &FnCtx,
        next: &str,
        _agg_dest: Option<usize>,
        depth: usize,
    ) -> Result<(), String> {
        use crate::ast::Pattern;
        let Scrut {
            expr,
            off: scrut_off,
            agg: scrut_agg,
        } = scrut;
        let sty = expr.ty.clone().unwrap_or(Ty::Unit);
        match &arm.pat {
            Pattern::Wild => {}
            Pattern::Bind(name) => {
                if let Some((_, slot)) = arm.binds.iter().find(|(n, _)| n == name) {
                    self.bind_value(scrut_off, &sty, *slot, ctx)?;
                }
            }
            Pattern::Int(v) => {
                self.load_at(scrut_off, &sty);
                let _ = writeln!(self.asm, "    mov rcx, {v}");
                let _ = writeln!(self.asm, "    cmp rax, rcx");
                let _ = writeln!(self.asm, "    jne {next}");
            }
            Pattern::Str(s) => {
                self.helpers.insert("cstr_eq");
                self.load_at(scrut_off, &sty);
                let label = self.emit_str_literal(s);
                let _ = writeln!(self.asm, "    mov rcx, rax");
                let _ = writeln!(self.asm, "    lea rdx, {label}");
                let _ = writeln!(self.asm, "    call pnb_rt_cstr_eq");
                let _ = writeln!(self.asm, "    test eax, eax");
                let _ = writeln!(self.asm, "    jz {next}");
            }
            Pattern::Variant { path, sub } => {
                if !scrut_agg {
                    let _ = writeln!(self.asm, "    jmp {next}");
                    return Ok(());
                }
                let want = self.variant_tag(&sty, path);
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{scrut_off}]");
                let _ = writeln!(self.asm, "    cmp rax, {want}");
                let _ = writeln!(self.asm, "    jne {next}");
                let fields = self.variant_fields(&sty, want);
                for (i, p) in sub.iter().enumerate() {
                    let Some(f) = fields.get(i) else { continue };
                    let foff = scrut_off - 8 * f.slot;
                    match p {
                        Pattern::Bind(name) => {
                            if let Some((_, slot)) = arm.binds.iter().find(|(n, _)| n == name) {
                                self.bind_value(foff, &f.ty, *slot, ctx)?;
                            }
                        }
                        Pattern::Wild => {}
                        _ => {
                            return Err(format!(
                                "原生后端的 match 只支持一层 `变体(绑定)` 模式（行 {}）",
                                arm.line
                            ))
                        }
                    }
                }
            }
        }
        let _ = depth;
        Ok(())
    }

    /// `?`：Err 时按语义把当前函数立即返回 `Err(载荷)`；在 try 块里则跳到 catch。
    fn emit_try_expr(
        &mut self,
        inner: &Expr,
        me: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let ity = inner.ty.clone().unwrap_or(Ty::Unit);
        if self.agg(&ity).is_none() {
            return Err(format!(
                "`?` 的操作数必须是 Result/Option 聚合（行 {}）",
                me.line
            ));
        }
        let off = ctx.plan.lit_addr(depth);
        self.emit_agg_into(off, inner, ctx, depth)?;
        // 标签编码：Result(Ok=0, Err=1)、Option(None=0, Some=1)。
        // 早期版本把 tag 1 一律当作失败载荷，导致 `Result<T>` 里的 `T` 取了 Err 的类型
        // （WinError 是聚合，`?` 于是吐出地址而不是值）。
        let is_option = matches!(&ity, Ty::Named(n, a) if n == "Option" && a.len() == 1);
        let err_tag: u32 = if is_option { 0 } else { 1 };
        let ok_tag: u32 = if is_option { 1 } else { 0 };
        let err_ty = self
            .variant_fields(&ity, err_tag)
            .first()
            .map(|f| f.ty.clone())
            .unwrap_or(Ty::Unit);
        let ok_ty = self
            .variant_fields(&ity, ok_tag)
            .first()
            .map(|f| f.ty.clone())
            .unwrap_or(Ty::Unit);
        let ok_l = self.next_label("tryok");
        let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{off}]");
        let _ = writeln!(self.asm, "    cmp rax, {err_tag}");
        let _ = writeln!(self.asm, "    jne {ok_l}");
        // ── 错误路径
        if let Some(tc) = self.try_ctx.last().cloned() {
            self.bind_value(off - 8, &err_ty, tc.slot, ctx)?;
            let _ = writeln!(self.asm, "    jmp {}", tc.catch_label);
            let _ = writeln!(self.asm, "{ok_l}:");
            let ok_off = off - 8;
            if self.agg(&ok_ty).is_some() {
                let _ = writeln!(self.asm, "    lea rax, [rbp-{ok_off}]");
            } else {
                self.load_at(ok_off, &ok_ty);
            }
            return Ok(());
        }
        let ret_ty = ctx.ret_ty.clone();
        let ret_is_tagged = matches!(&ret_ty, Ty::Named(n, a)
            if (n == "Result" && a.len() == 2) || (n == "Option" && a.len() == 1));
        if ctx.sret && ret_is_tagged {
            let size = self.agg_bytes(&ret_ty).max(8);
            let _ = writeln!(
                self.asm,
                "    mov rcx, qword ptr [rbp-{}]",
                ctx.plan.hidden_off
            );
            let _ = writeln!(self.asm, "    xor eax, eax");
            for k in 0..(size / 8) {
                let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 * k);
            }
            if err_tag != 0 {
                let _ = writeln!(self.asm, "    mov qword ptr [rcx], {err_tag}");
            }
            // 载荷：按槽逐块从 Result/Option 的载荷区搬到出参的载荷区。
            let err_bytes = if matches!(err_ty, Ty::Unit) {
                0
            } else {
                self.agg_bytes(&err_ty).max(8)
            };
            for k in 0..(err_bytes / 8) {
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{}]", off - 8 - 8 * k);
                let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 + 8 * k);
            }
            let _ = writeln!(
                self.asm,
                "    mov rax, qword ptr [rbp-{}]",
                ctx.plan.hidden_off
            );
        } else if ctx.sret {
            // 非 Result 但返回聚合：把载荷整块写进出参。
            let pbytes = self.agg_bytes(&err_ty).max(8);
            let _ = writeln!(
                self.asm,
                "    mov rcx, qword ptr [rbp-{}]",
                ctx.plan.hidden_off
            );
            for k in 0..(pbytes / 8) {
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{}]", off - 8 - 8 * k);
                let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 * k);
            }
            let _ = writeln!(
                self.asm,
                "    mov rax, qword ptr [rbp-{}]",
                ctx.plan.hidden_off
            );
        } else {
            self.load_at(off - 8, &err_ty);
        }
        let _ = writeln!(self.asm, "    jmp {}", ctx.ret_label);
        let _ = writeln!(self.asm, "{ok_l}:");
        let ok_off = off - 8;
        if self.agg(&ok_ty).is_some() {
            let _ = writeln!(self.asm, "    lea rax, [rbp-{ok_off}]");
        } else {
            self.load_at(ok_off, &ok_ty);
        }
        Ok(())
    }

    /// `guard { … }`：正常路径包成 `Ok(块值)`，故障路径包成 `Err(Fault::Seh{code})`。
    ///
    /// 故障由 `.rt.c` 里的向量化异常处理器接管：它在 guard 入口登记的帧里找到
    /// 续跑标签，把 `Rip/Rsp/Rbp` 改写成该标签后继续执行，效果等同解释器把
    /// 解释栈回卷到最近的 guard 处理点。
    fn emit_guard(
        &mut self,
        b: &Block,
        me: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let ty = me.ty.clone().unwrap_or(Ty::Unit);
        let size = self.agg_bytes(&ty).max(8);
        if size > ctx.plan.lit_size {
            return Err(format!("guard 结果过大（行 {}）", me.line));
        }
        if size < 24 {
            return Err(format!(
                "guard 的 `Result<T, Fault>` 至少需要 3 个槽（行 {}）",
                me.line
            ));
        }
        let off = ctx.plan.lit_addr(depth);
        let resume = self.next_label("guards");
        let done = self.next_label("guarde");
        self.zero_bytes_at(off, size);
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], 0");
        // 登记 SEH 帧：rcx=续跑标签，rdx=rsp，r8=rbp。
        let _ = writeln!(self.asm, "    lea rcx, [{resume}]");
        let _ = writeln!(self.asm, "    mov rdx, rsp");
        let _ = writeln!(self.asm, "    mov r8, rbp");
        self.rt_raw("pnb_seh_push");
        let _ = writeln!(self.asm, "    call pnb_seh_push");
        // 块内所有语句都要执行，块值（tail）才是 Ok 的载荷。
        for s in &b.stmts {
            self.emit_stmt(s, ctx, depth + 1)?;
        }
        if let Some(t) = &b.tail {
            let pty = t.ty.clone().unwrap_or(Ty::Unit);
            if self.agg(&pty).is_some() {
                self.emit_agg_into(off - 8, t, ctx, depth + 1)?;
            } else {
                self.emit_expr(t, ctx, depth + 1)?;
                self.store_at(off - 8, &pty);
            }
        }
        self.rt_raw("pnb_seh_pop");
        let _ = writeln!(self.asm, "    call pnb_seh_pop");
        let _ = writeln!(self.asm, "    jmp {done}");
        let _ = writeln!(self.asm, "{resume}:");
        // `pnb_seh_pop` 弹帧并返回它记下的故障码（正常路径下没人用它）。
        let _ = writeln!(self.asm, "    call pnb_seh_pop");
        // Err(Fault::Seh{code}) / Err(Fault::Cxx{name})：
        // Result tag=1（Err），Fault tag: Seh=0、Cxx=1，载荷占 Fault 的载荷槽。
        let cxx = self.next_label("guardcxx");
        let filled = self.next_label("guardf");
        // 注意：`rax` 里就是故障码，必须马上落槽，不能先清零（清零点会写 eax）。
        let _ = writeln!(self.asm, "    cmp rax, 0E06D7363h");
        let _ = writeln!(self.asm, "    je {cxx}");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], 1");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], 0", off - 8);
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rax", off - 16);
        let _ = writeln!(self.asm, "    jmp {filled}");
        let _ = writeln!(self.asm, "{cxx}:");
        self.rt_raw("pnb_seh_cxx_name");
        let _ = writeln!(self.asm, "    call pnb_seh_cxx_name");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], 1");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], 1", off - 8);
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rax", off - 16);
        let _ = writeln!(self.asm, "{filled}:");
        let _ = writeln!(self.asm, "{done}:");
        let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
        Ok(())
    }

    fn emit_expr(&mut self, e: &Expr, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        if depth > 30 {
            return Err(format!("表达式嵌套过深（行 {}）", e.line));
        }
        match &e.kind {
            ExprKind::Unit => self.zero_value(&Ty::Unit),
            ExprKind::AwaitWithin { .. } | ExprKind::Cancel(_) => {
                return Err("原生汇编后端还不支持 `await … within` / `cancel`；改用默认的字节码后端。".into())
            }
            ExprKind::Await(inner) => {
                // `await`：把任务句柄交给协程调度器，结果按 ABI 拷进堆缓冲再读回。
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                let size = self.agg_bytes(&ty).max(8);
                let hs = FnPlan::arg_off(ctx.plan.locals, depth, 0);
                let bs = FnPlan::arg_off(ctx.plan.locals, depth, 1);
                self.emit_expr(inner, ctx, depth + 1)?;
                let _ = writeln!(self.asm, "    mov qword ptr [rbp-{hs}], rax");
                let _ = writeln!(self.asm, "    mov rcx, {size}");
                self.rt_raw("pnb_rt_task_buf");
                let _ = writeln!(self.asm, "    call pnb_rt_task_buf");
                let _ = writeln!(self.asm, "    mov qword ptr [rbp-{bs}], rax");
                let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{hs}]");
                let _ = writeln!(self.asm, "    mov rdx, qword ptr [rbp-{bs}]");
                let _ = writeln!(self.asm, "    mov r8, {size}");
                self.rt_raw("pnb_rt_task_await");
                let _ = writeln!(self.asm, "    call pnb_rt_task_await");
                if is_unit(&ty) {
                    self.zero_value(&Ty::Unit);
                } else if self.agg(&ty).is_some() {
                    // 聚合结果留在堆缓冲里，值语义按地址传。
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{bs}]");
                } else if is_float(&ty) {
                    let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                        "movss"
                    } else {
                        "movsd"
                    };
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{bs}]");
                    let _ = writeln!(self.asm, "    {ins} xmm0, qword ptr [rax]");
                } else {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{bs}]");
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rax]");
                    let _ = writeln!(self.asm, "    {}", extend_from_reg(&ty, "rax"));
                }
            }
            ExprKind::Bool(v) => {
                let _ = writeln!(self.asm, "    mov eax, {}", if *v { 1 } else { 0 });
            }
            ExprKind::Int(v) => {
                let _ = writeln!(self.asm, "    mov rax, {v}");
            }
            ExprKind::UInt(v) => {
                let _ = writeln!(self.asm, "    mov rax, {v}");
            }
            ExprKind::Float(v) => {
                if let Some(Ty::Prim(Prim::F32)) = e.ty {
                    let bits = (*v as f32).to_bits();
                    let _ = writeln!(self.asm, "    mov eax, {bits}");
                    let _ = writeln!(self.asm, "    movd xmm0, eax");
                } else {
                    let bits = v.to_bits();
                    let _ = writeln!(self.asm, "    mov rax, {bits}");
                    let _ = writeln!(self.asm, "    movq xmm0, rax");
                }
            }
            ExprKind::WStr(units) => {
                let label = self.emit_wstr_literal(units);
                let _ = writeln!(self.asm, "    lea rax, {label}");
            }
            ExprKind::Str(text) => {
                let label = self.emit_str_literal(text);
                let _ = writeln!(self.asm, "    lea rax, {label}");
            }
            ExprKind::Path(_) => match &e.res {
                Some(Resolved::Local(slot)) => {
                    if let Some((off, _)) = ctx.plan.struct_slots.get(slot) {
                        let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                    } else {
                        let ty = ctx
                            .plan
                            .catch_tys
                            .get(slot)
                            .cloned()
                            .or_else(|| e.ty.clone())
                            .unwrap_or(Ty::Unit);
                        self.emit_load_slot(*slot, &ty);
                    }
                }
                Some(Resolved::ConstInt(v)) => {
                    let _ = writeln!(self.asm, "    mov rax, {v}");
                }
                Some(Resolved::ConstWStr(units)) => {
                    let label = self.emit_wstr_literal(units);
                    let _ = writeln!(self.asm, "    lea rax, {label}");
                }
                Some(Resolved::ConstStr(text)) => {
                    let label = self.emit_str_literal(text);
                    let _ = writeln!(self.asm, "    lea rax, {label}");
                }
                _ => {
                    return Err(format!(
                        "原生 v2 不支持路径 `{}`（行 {}）",
                        expr_name(e),
                        e.line
                    ))
                }
            },
            ExprKind::Field(..) => {
                // 命名空间限定的常量（`com.CLSID_Demo`、`com.IID_Unknown`）在 sema
                // 里解析成常量而不是界面字段，先按常量处理。
                match &e.res {
                    Some(Resolved::ConstInt(v)) => {
                        let _ = writeln!(self.asm, "    mov rax, {v}");
                        return Ok(());
                    }
                    Some(Resolved::ConstWStr(units)) => {
                        let label = self.emit_wstr_literal(units);
                        let _ = writeln!(self.asm, "    lea rax, {label}");
                        return Ok(());
                    }
                    Some(Resolved::ConstStr(text)) => {
                        let label = self.emit_str_literal(text);
                        let _ = writeln!(self.asm, "    lea rax, {label}");
                        return Ok(());
                    }
                    _ => {}
                }
                let off = self.field_addr_off(e, ctx).ok_or_else(|| {
                    format!("原生后端只支持读取聚合的字段（行 {}）", e.line)
                })?;
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                if self.agg(&ty).is_some() {
                    let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                } else {
                    self.load_at(off, &ty);
                }
            }
            ExprKind::StructLit { .. } => {
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                if self.agg(&ty).is_some() {
                    self.emit_addr(e, ctx, depth)?;
                } else {
                    return Err(format!("结构体字面量缺少聚合类型（行 {}）", e.line));
                }
            }
            ExprKind::NoneLit => {
                // `None` 是 Option 的 tag 0；写到临时块后返回地址，便于整体拷贝。
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                let size = self.agg_bytes(&ty).max(8);
                if size > ctx.plan.lit_size {
                    return Err(format!("`None` 的 Option 载荷过大（行 {}）", e.line));
                }
                let off = ctx.plan.lit_addr(depth);
                self.zero_bytes_at(off, size);
                let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
            }
            ExprKind::Match { scrut, arms } => {
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                if self.agg(&ty).is_some() {
                    self.emit_addr(e, ctx, depth)?;
                } else {
                    self.emit_match(scrut, arms, e, ctx, depth)?;
                }
            }
            ExprKind::Try(inner) => self.emit_try_expr(inner, e, ctx, depth)?,
            ExprKind::Guard(b) => self.emit_guard(b, e, ctx, depth)?,
            ExprKind::Call {
                callee, args, ..
            } => {
                if let Some(Resolved::Builtin(name, _)) = &callee.res {
                    return self.emit_builtin(name, callee, args, e, ctx, depth);
                }
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                if self.agg(&ty).is_some() {
                    // 聚合值在表达式位置求值成地址，调用方再决定整块拷贝。
                    self.emit_addr(e, ctx, depth)?;
                } else {
                    self.emit_call(e, ctx, depth, None)?;
                }
            }
            ExprKind::Interp(parts) => {
                self.emit_interp(parts, e, ctx, depth)?;
            }
            ExprKind::Unary { op, expr } => {
                self.emit_expr(expr, ctx, depth)?;
                let ty = expr.ty.clone().unwrap_or(Ty::Unit);
                match *op {
                    "-" if is_float(&ty) => {
                        if matches!(ty, Ty::Prim(Prim::F32)) {
                            let _ = writeln!(self.asm, "    mov eax, 2147483648");
                            let _ = writeln!(self.asm, "    movd xmm1, eax");
                            let _ = writeln!(self.asm, "    xorps xmm0, xmm1");
                        } else {
                            let _ = writeln!(self.asm, "    mov eax, 2147483648");
                            let _ = writeln!(self.asm, "    shl rax, 32");
                            let _ = writeln!(self.asm, "    movq xmm1, rax");
                            let _ = writeln!(self.asm, "    xorpd xmm0, xmm1");
                        }
                    }
                    "-" => {
                        let _ = writeln!(self.asm, "    neg rax");
                    }
                    "!" => {
                        let _ = writeln!(self.asm, "    test eax, eax");
                        let _ = writeln!(self.asm, "    sete al");
                        let _ = writeln!(self.asm, "    movzx eax, al");
                    }
                    "~" => {
                        let _ = writeln!(self.asm, "    not rax");
                    }
                    "+" => {}
                    other => {
                        return Err(format!("原生 v2 不支持一元运算 `{other}`（行 {}）", e.line))
                    }
                }
            }
            ExprKind::Binary { op, lhs, rhs } => self.emit_binary(op, lhs, rhs, ctx, depth, e)?,
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                let else_l = self.next_label("else");
                let end = self.next_label("endif");
                self.emit_expr(cond, ctx, depth)?;
                let _ = writeln!(self.asm, "    test eax, eax");
                let _ = writeln!(self.asm, "    jz {else_l}");
                self.emit_block(then_blk, ctx, depth)?;
                let _ = writeln!(self.asm, "    jmp {end}");
                let _ = writeln!(self.asm, "{else_l}:");
                if let Some(e2) = else_blk {
                    self.emit_expr(e2, ctx, depth)?;
                } else {
                    self.zero_value(&Ty::Unit);
                }
                let _ = writeln!(self.asm, "{end}:");
            }
            ExprKind::Block(b) => self.emit_block(b, ctx, depth)?,
            // 原生汇编后端还没有为 `Clone` 生成深拷贝/计数递增的代码路径。
            // 明确报错，而不是悄悄给出一份共享引用——那会把"副本"变回"别名"。
            ExprKind::Clone(_) => {
                return Err(format!(
                    "原生汇编后端尚未实现 `Clone`（行 {}）；改用 VM 后端，或在 Unsafe 块里自己做复制",
                    e.line
                ));
            }
            ExprKind::Move(inner) => self.emit_expr(inner, ctx, depth)?,            ExprKind::Cast { expr, ty } => {
                self.emit_expr(expr, ctx, depth)?;
                let dst = e.ty.clone().unwrap_or_else(|| ty.clone());
                let src = expr.ty.clone().unwrap_or(Ty::Unit);
                self.emit_cast(&src, &dst)?;
            }
        }
        Ok(())
    }

    /// 调用 `.rt.c` 里的 C 运行时函数。实参按 Microsoft x64 整数/浮点约定布局，
    /// 结果留在 `rax`（按 `ret` 做符号/零扩展）；指针类结果原样返回。
    fn emit_rt(
        &mut self,
        name: &'static str,
        args: &[RtArg<'_>],
        ret: Option<&Ty>,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let mut passes_ptr = vec![false; args.len()];
        for (i, a) in args.iter().enumerate() {
            let stage = FnPlan::arg_off(ctx.plan.locals, depth, i);
            match a {
                RtArg::Out(_) => {
                    passes_ptr[i] = true;
                }
                RtArg::Int(v) => {
                    let _ = writeln!(self.asm, "    mov rax, {v}");
                    let _ = writeln!(self.asm, "    mov qword ptr [rbp-{stage}], rax");
                }
                RtArg::Val(x) => {
                    let ty = x.ty.clone().unwrap_or(Ty::Unit);
                    self.emit_expr(x, ctx, depth + 1)?;
                    if is_float(&ty) {
                        let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                            "movss"
                        } else {
                            "movsd"
                        };
                        let m = Self::float_mem(stage, &ty);
                        let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                    } else {
                        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{stage}], rax");
                    }
                }
                RtArg::Addr(x) => {
                    let ty = x.ty.clone().unwrap_or(Ty::Unit);
                    if self.agg(&ty).is_some() {
                        self.emit_addr(x, ctx, depth + 1)?;
                        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{stage}], rax");
                    } else {
                        // 标量/指针：值先落进暂存槽，再把该槽的地址传过去。
                        self.emit_expr(x, ctx, depth + 1)?;
                        if is_float(&ty) {
                            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                                "movss"
                            } else {
                                "movsd"
                            };
                            let m = Self::float_mem(stage, &ty);
                            let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                        } else {
                            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{stage}], rax");
                        }
                        passes_ptr[i] = true;
                    }
                }
            }
        }
        for (i, a) in args.iter().enumerate() {
            let stage = FnPlan::arg_off(ctx.plan.locals, depth, i);
            let reg = ["rcx", "rdx", "r8", "r9"]
                .get(i)
                .copied()
                .unwrap_or("rcx");
            if let RtArg::Out(off) = a {
                if i >= 4 {
                    let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
                    let _ = writeln!(self.asm, "    mov qword ptr [rsp+{}], rax", 32 + (i - 4) * 8);
                } else {
                    let _ = writeln!(self.asm, "    lea {reg}, [rbp-{off}]");
                }
                continue;
            }
            let is_val_float = match a {
                RtArg::Val(x) => x.ty.as_ref().map(is_float).unwrap_or(false),
                _ => false,
            };
            if i >= 4 {
                if is_val_float {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{stage}]");
                } else if passes_ptr[i] {
                    let _ = writeln!(self.asm, "    lea rax, [rbp-{stage}]");
                } else {
                    let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{stage}]");
                }
                let _ = writeln!(self.asm, "    mov qword ptr [rsp+{}], rax", 32 + (i - 4) * 8);
                continue;
            }
            if is_val_float {
                let _ = writeln!(self.asm, "    movq xmm{i}, qword ptr [rbp-{stage}]");
            } else if passes_ptr[i] {
                let _ = writeln!(self.asm, "    lea {reg}, [rbp-{stage}]");
            } else {
                let _ = writeln!(self.asm, "    mov {reg}, qword ptr [rbp-{stage}]");
            }
        }
        let _ = writeln!(self.asm, "    call {name}");
        if self.externs.insert(name.to_string()) {
            self.rt_used.insert(name);
        }
        if let Some(t) = ret {
            match t {
                Ty::Prim(Prim::I32) | Ty::Prim(Prim::I16) | Ty::Prim(Prim::I8) => {
                    let _ = writeln!(self.asm, "    movsxd rax, eax");
                }
                Ty::Prim(Prim::U32) | Ty::Prim(Prim::U16) | Ty::Prim(Prim::U8) => {
                    let _ = writeln!(self.asm, "    mov eax, eax");
                }
                Ty::Prim(Prim::Bool) => {
                    let _ = writeln!(self.asm, "    movzx eax, al");
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 列表/字典的元素尺寸与比较种类（0 = 原始槽，1 = String，2 = WStr）。
    fn elem_kind(&self, t: &Ty) -> i64 {
        match t {
            Ty::Named(n, _) if n == "String" => 1,
            Ty::Named(n, _) if n == "WStr" => 2,
            _ => 0,
        }
    }

    fn elem_bytes(&self, t: &Ty) -> usize {
        self.agg_bytes(t).max(8)
    }

    /// 内建操作（`String`/`List`/`Dictionary` 方法与构造）。
    fn emit_builtin(
        &mut self,
        name: &str,
        callee: &Expr,
        args: &[Expr],
        e: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        let recv_expr = match &callee.kind {
            ExprKind::Field(r, _) => Some(r.as_ref()),
            _ => None,
        };
        let recv_ty = recv_expr
            .and_then(|r| r.ty.clone())
            .unwrap_or(Ty::Unit);
        let wide = matches!(&recv_ty, Ty::Named(n, _) if n == "WStr");
        let mut a: Vec<RtArg<'_>> = Vec::new();
        match name {
            "str_length" => {
                let r = recv_expr.ok_or_else(|| format!("`Length` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                let f = if wide {
                    "pnb_rt_wstr_length"
                } else {
                    "pnb_rt_str_length"
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "str_is_empty" => {
                let r = recv_expr.ok_or_else(|| format!("`IsEmpty` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                let f = if wide {
                    "pnb_rt_wstr_is_empty"
                } else {
                    "pnb_rt_str_is_empty"
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "str_contains" | "str_starts_with" | "str_ends_with" | "str_index_of" => {
                let r = recv_expr.ok_or_else(|| format!("字符串方法缺少接收者（行 {}）", e.line))?;
                let other = args
                    .first()
                    .ok_or_else(|| format!("字符串方法缺参数（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(other));
                let f = match (name, wide) {
                    ("str_contains", false) => "pnb_rt_str_contains",
                    ("str_contains", true) => "pnb_rt_wstr_contains",
                    ("str_starts_with", false) => "pnb_rt_str_starts_with",
                    ("str_starts_with", true) => "pnb_rt_wstr_starts_with",
                    ("str_ends_with", false) => "pnb_rt_str_ends_with",
                    ("str_ends_with", true) => "pnb_rt_wstr_ends_with",
                    (_, false) => "pnb_rt_str_index_of",
                    (_, true) => "pnb_rt_wstr_index_of",
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "str_substring" => {
                let r = recv_expr.ok_or_else(|| format!("`Substring` 缺少接收者（行 {}）", e.line))?;
                let s = args.first().ok_or_else(|| format!("`Substring` 缺起点（行 {}）", e.line))?;
                let n = args.get(1).ok_or_else(|| format!("`Substring` 缺长度（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(s));
                a.push(RtArg::Val(n));
                let f = if wide {
                    "pnb_rt_wstr_substring"
                } else {
                    "pnb_rt_str_substring"
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "str_to_upper" | "str_to_lower" | "str_trim" | "str_to_string" => {
                let r = recv_expr.ok_or_else(|| format!("字符串方法缺少接收者（行 {}）", e.line))?;
                if wide && name == "str_to_string" {
                    // `WStr.ToString()` 在参考实现里仍是 `WStr`：原值返回。
                    return self.emit_expr(r, ctx, depth);
                }
                a.push(RtArg::Val(r));
                let f = match (name, wide) {
                    ("str_to_upper", false) => "pnb_rt_str_upper",
                    ("str_to_upper", true) => "pnb_rt_wstr_upper",
                    ("str_to_lower", false) => "pnb_rt_str_lower",
                    ("str_to_lower", true) => "pnb_rt_wstr_lower",
                    ("str_trim", false) => "pnb_rt_str_trim",
                    ("str_trim", true) => "pnb_rt_wstr_trim",
                    (_, false) => "pnb_rt_str_to_wstr",
                    (_, true) => "pnb_rt_wstr_to_str",
                };
                // 参考实现里这些方法统一产出 `WStr`（`WStr.ToString()` 也是 `WStr`）。
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_new" => {
                let (elem, _) = match &e.ty {
                    Some(Ty::Named(n, xs)) if n == "List" => (
                        xs.first().cloned().unwrap_or(Ty::Unit),
                        Ty::Unit,
                    ),
                    _ => (Ty::Unit, Ty::Unit),
                };
                a.push(RtArg::Int(self.elem_bytes(&elem) as i64));
                a.push(RtArg::Int(self.elem_kind(&elem)));
                self.emit_rt("pnb_rt_list_new", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_add" | "list_insert" => {
                let r = recv_expr.ok_or_else(|| format!("`{name}` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                let value: Option<&Expr> = if name == "list_insert" {
                    let idx = args.first().ok_or_else(|| format!("`Insert` 缺下标（行 {}）", e.line))?;
                    a.push(RtArg::Val(idx));
                    args.get(1)
                } else {
                    args.first()
                };
                let v = value.ok_or_else(|| format!("`{name}` 缺元素（行 {}）", e.line))?;
                a.push(RtArg::Addr(v));
                let f = if name == "list_add" {
                    "pnb_rt_list_add"
                } else {
                    "pnb_rt_list_insert"
                };
                self.emit_rt(f, &a, None, ctx, depth)?;
            }
            "list_get" | "list_get_or_default" => {
                let r = recv_expr.ok_or_else(|| format!("`{name}` 缺少接收者（行 {}）", e.line))?;
                let idx = args.first().ok_or_else(|| format!("`{name}` 缺下标（行 {}）", e.line))?;
                let ret = e.ty.clone().unwrap_or(Ty::Unit);
                let size = self.agg_bytes(&ret).max(8);
                if size > ctx.plan.lit_size {
                    return Err(format!("聚合元素过大（行 {}）", e.line));
                }
                let out = ctx.plan.lit_addr(depth);
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(idx));
                a.push(RtArg::Out(out));
                let f = "pnb_rt_list_get";
                self.emit_rt_with_out(f, &a, out, &ret, ctx, depth)?;
            }
            "list_set" => {
                let r = recv_expr.ok_or_else(|| format!("`Set` 缺少接收者（行 {}）", e.line))?;
                let idx = args.first().ok_or_else(|| format!("`Set` 缺下标（行 {}）", e.line))?;
                let v = args.get(1).ok_or_else(|| format!("`Set` 缺元素（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(idx));
                a.push(RtArg::Addr(v));
                self.emit_rt("pnb_rt_list_set", &a, None, ctx, depth)?;
            }
            "list_count" => {
                let r = recv_expr.ok_or_else(|| format!("`Count` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_list_count", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_is_empty" => {
                let r = recv_expr.ok_or_else(|| format!("`IsEmpty` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_list_is_empty", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_contains" | "list_index_of" => {
                let r = recv_expr.ok_or_else(|| format!("`{name}` 缺少接收者（行 {}）", e.line))?;
                let v = args.first().ok_or_else(|| format!("`{name}` 缺元素（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(v));
                let f = if name == "list_contains" {
                    "pnb_rt_list_contains"
                } else {
                    "pnb_rt_list_index_of"
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_remove_at" => {
                let r = recv_expr.ok_or_else(|| format!("`RemoveAt` 缺少接收者（行 {}）", e.line))?;
                let idx = args.first().ok_or_else(|| format!("`RemoveAt` 缺下标（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(idx));
                self.emit_rt("pnb_rt_list_remove_at", &a, None, ctx, depth)?;
            }
            "list_clear" => {
                let r = recv_expr.ok_or_else(|| format!("`Clear` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_list_clear", &a, None, ctx, depth)?;
            }
            "list_sort" => {
                let r = recv_expr.ok_or_else(|| format!("`SortInts` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_list_sort_ints", &a, None, ctx, depth)?;
            }
            "list_distinct" => {
                let r = recv_expr.ok_or_else(|| format!("`DistinctInts` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_list_distinct_ints", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "list_join_ints" | "list_join_strings" => {
                let r = recv_expr.ok_or_else(|| format!("`{name}` 缺少接收者（行 {}）", e.line))?;
                let sep = args.first().ok_or_else(|| format!("`{name}` 缺分隔符（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Val(sep));
                let f = if name == "list_join_ints" {
                    "pnb_rt_list_join_ints"
                } else {
                    "pnb_rt_list_join_strings"
                };
                self.emit_rt(f, &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_new" => {
                let (key, val) = match &e.ty {
                    Some(Ty::Named(n, xs)) if n == "Dictionary" && xs.len() == 2 => {
                        (xs[0].clone(), xs[1].clone())
                    }
                    _ => (Ty::Unit, Ty::Unit),
                };
                a.push(RtArg::Int(self.elem_bytes(&val) as i64));
                a.push(RtArg::Int(self.elem_kind(&key)));
                self.emit_rt("pnb_rt_dict_new", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_put" => {
                let r = recv_expr.ok_or_else(|| format!("`Put` 缺少接收者（行 {}）", e.line))?;
                let k = args.first().ok_or_else(|| format!("`Put` 缺键（行 {}）", e.line))?;
                let v = args.get(1).ok_or_else(|| format!("`Put` 缺值（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(k));
                a.push(RtArg::Addr(v));
                self.emit_rt("pnb_rt_dict_put", &a, None, ctx, depth)?;
            }
            "dict_get" => {
                // `Get` 返回 `Option<T>`：tag 槽 + 载荷槽（载荷直接由运行时写入）。
                let r = recv_expr.ok_or_else(|| format!("`Get` 缺少接收者（行 {}）", e.line))?;
                let k = args.first().ok_or_else(|| format!("`Get` 缺键（行 {}）", e.line))?;
                let val = match &recv_ty {
                    Ty::Named(n, xs) if n == "Dictionary" && xs.len() == 2 => xs[1].clone(),
                    _ => Ty::Unit,
                };
                let size = self.agg_bytes(&val).max(8);
                if size + 8 > ctx.plan.lit_size {
                    return Err(format!("字典值过大（行 {}）", e.line));
                }
                let off = ctx.plan.lit_addr(depth);
                let payload = off - 8;
                for i in 0..((size + 8) / 8) {
                    let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], 0", off - i * 8);
                }
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(k));
                a.push(RtArg::Out(payload));
                self.emit_rt("pnb_rt_dict_get_opt", &a, Some(&Ty::Prim(Prim::I64)), ctx, depth)?;
                let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], rax");
                let _ = writeln!(self.asm, "    lea rax, [rbp-{off}]");
            }
            "dict_get_or_default" => {
                let r = recv_expr.ok_or_else(|| format!("`GetOrDefault` 缺少接收者（行 {}）", e.line))?;
                let k = args.first().ok_or_else(|| format!("`GetOrDefault` 缺键（行 {}）", e.line))?;
                let default = args
                    .get(1)
                    .ok_or_else(|| format!("`GetOrDefault` 缺默认值（行 {}）", e.line))?;
                let val = match &recv_ty {
                    Ty::Named(n, xs) if n == "Dictionary" && xs.len() == 2 => xs[1].clone(),
                    _ => Ty::Unit,
                };
                let size = self.agg_bytes(&val).max(8);
                if size > ctx.plan.lit_size {
                    return Err(format!("字典值过大（行 {}）", e.line));
                }
                let out = ctx.plan.lit_addr(depth);
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(k));
                a.push(RtArg::Out(out));
                self.emit_rt("pnb_rt_dict_get_opt", &a, Some(&Ty::Prim(Prim::I64)), ctx, depth)?;
                let have = self.next_label("dicthit");
                let _ = writeln!(self.asm, "    test rax, rax");
                let _ = writeln!(self.asm, "    jnz {have}");
                if self.agg(&val).is_some() {
                    self.emit_agg_into(out, default, ctx, depth + 1)?;
                } else {
                    self.emit_expr(default, ctx, depth + 1)?;
                    self.store_at(out, &val);
                }
                let _ = writeln!(self.asm, "{have}:");
                if self.agg(&val).is_some() {
                    let _ = writeln!(self.asm, "    lea rax, [rbp-{out}]");
                } else {
                    self.load_at(out, &val);
                }
            }
            "dict_contains_key" => {
                let r = recv_expr.ok_or_else(|| format!("`ContainsKey` 缺少接收者（行 {}）", e.line))?;
                let k = args.first().ok_or_else(|| format!("`ContainsKey` 缺键（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(k));
                self.emit_rt("pnb_rt_dict_contains_key", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_remove" => {
                let r = recv_expr.ok_or_else(|| format!("`Remove` 缺少接收者（行 {}）", e.line))?;
                let k = args.first().ok_or_else(|| format!("`Remove` 缺键（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                a.push(RtArg::Addr(k));
                self.emit_rt("pnb_rt_dict_remove", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_count" => {
                let r = recv_expr.ok_or_else(|| format!("`Count` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_dict_count", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_is_empty" => {
                let r = recv_expr.ok_or_else(|| format!("`IsEmpty` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_dict_is_empty", &a, e.ty.as_ref(), ctx, depth)?;
            }
            "dict_clear" => {
                let r = recv_expr.ok_or_else(|| format!("`Clear` 缺少接收者（行 {}）", e.line))?;
                a.push(RtArg::Val(r));
                self.emit_rt("pnb_rt_dict_clear", &a, None, ctx, depth)?;
            }
            "size_of" => {
                let ty = e.ty.clone().unwrap_or(Ty::Unit);
                let n = self.agg_bytes(&ty).max(8);
                let _ = writeln!(self.asm, "    mov rax, {n}");
            }
            other => {
                return Err(format!(
                    "原生后端尚未提供内建操作 `{other}`（行 {}）",
                    e.line
                ))
            }
        }
        Ok(())
    }

    /// 带 `out` 缓冲的运行时调用：从缓冲里取回结果（聚合返回地址）。
    fn emit_rt_with_out(
        &mut self,
        name: &'static str,
        args: &[RtArg<'_>],
        out: usize,
        ret: &Ty,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        self.emit_rt(name, args, None, ctx, depth)?;
        if self.agg(ret).is_some() {
            let _ = writeln!(self.asm, "    lea rax, [rbp-{out}]");
        } else {
            self.load_at(out, ret);
        }
        Ok(())
    }

    /// 登记一次运行时调用（`.asm` 侧写 `EXTERN`，产物侧决定是否附带 `.rt.c`）。
    fn rt_raw(&mut self, name: &'static str) {
        if self.externs.insert(name.to_string()) {
            self.rt_used.insert(name);
        }
    }

    /// 把一个值转成 `WStr`（`rax` 里是结果指针），供插值使用。
    fn emit_value_to_wstr(&mut self, x: &Expr, ctx: &FnCtx, depth: usize) -> Result<(), String> {
        let ty = x.ty.clone().unwrap_or(Ty::Unit);
        self.emit_expr(x, ctx, depth)?;
        match &ty {
            Ty::Named(n, _) if n == "WStr" => Ok(()),
            Ty::Named(n, _) if n == "String" => {
                let _ = writeln!(self.asm, "    mov rcx, rax");
                self.rt_raw("pnb_rt_str_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_str_to_wstr");
                Ok(())
            }
            Ty::Prim(Prim::Bool) => {
                let _ = writeln!(self.asm, "    mov rcx, rax");
                self.rt_raw("pnb_rt_bool_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_bool_to_wstr");
                Ok(())
            }
            Ty::Prim(Prim::F32) => {
                let _ = writeln!(self.asm, "    cvtss2sd xmm0, xmm0");
                self.rt_raw("pnb_rt_f64_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_f64_to_wstr");
                Ok(())
            }
            Ty::Prim(Prim::F64) => {
                self.rt_raw("pnb_rt_f64_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_f64_to_wstr");
                Ok(())
            }
            Ty::Prim(Prim::U64) | Ty::Prim(Prim::U32) | Ty::Prim(Prim::U16) | Ty::Prim(Prim::U8) => {
                let _ = writeln!(self.asm, "    mov rcx, rax");
                self.rt_raw("pnb_rt_u64_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_u64_to_wstr");
                Ok(())
            }
            Ty::Prim(_) => {
                let _ = writeln!(self.asm, "    mov rcx, rax");
                self.rt_raw("pnb_rt_i64_to_wstr");
                let _ = writeln!(self.asm, "    call pnb_rt_i64_to_wstr");
                Ok(())
            }
            other => Err(format!(
                "插值里不支持类型 `{}`（行 {}）",
                other.display(),
                x.line
            )),
        }
    }

    /// 字符串插值：逐段转成 `WStr` 后左折叠拼接。
    fn emit_interp(
        &mut self,
        parts: &[crate::ast::InterpPart],
        _e: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        if parts.is_empty() {
            let label = self.emit_wstr_literal(&[]);
            let _ = writeln!(self.asm, "    lea rax, {label}");
            return Ok(());
        }
        let acc = FnPlan::scratch_off(ctx.plan.locals, depth);
        let mut have = false;
        for part in parts {
            match part {
                crate::ast::InterpPart::Lit(u) => {
                    let label = self.emit_wstr_literal(u);
                    let _ = writeln!(self.asm, "    lea rax, {label}");
                }
                crate::ast::InterpPart::Expr(x) => {
                    self.emit_value_to_wstr(x, ctx, depth + 1)?;
                }
            }
            if have {
                let _ = writeln!(self.asm, "    mov rdx, rax");
                let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{acc}]");
                self.rt_raw("pnb_rt_wstr_concat");
                let _ = writeln!(self.asm, "    call pnb_rt_wstr_concat");
            }
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{acc}], rax");
            have = true;
        }
        let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{acc}]");
        Ok(())
    }

    /// 调用：本模块被导出的函数，或 `.pnbi` 的平面投影。
    fn emit_call(
        &mut self,
        e: &Expr,
        ctx: &FnCtx,
        depth: usize,
        sret_off: Option<usize>,
    ) -> Result<(), String> {
        let ExprKind::Call {
            callee,
            args,
            method,
        } = &e.kind
        else {
            return Err("内部错误：emit_call 收到非调用表达式".into());
        };
        if *method {
            match &callee.kind {
                ExprKind::Field(recv, _) => {
                    // 实例方法：接收者作为第 0 个实参（聚合按地址传、段内拷贝）。
                    // `com.RefCount(x)` 这类命名空间限定的投影调用：`com` 只是限定符，
                    // 不是实例接收者，按普通调用处理。
                    if let Some(Resolved::ProjFn(_)) = &callee.res {
                        return self.emit_fn_call(
                            &callee.res,
                            args.iter().collect(),
                            e,
                            ctx,
                            depth,
                            sret_off,
                        );
                    }
                    let mut all: Vec<&Expr> = vec![recv];
                    all.extend(args.iter());
                    return self.emit_fn_call(&callee.res, all, e, ctx, depth, sret_off);
                }
                _ => {
                    return Err(format!(
                        "原生后端只支持 `接收者.方法(…)` 形式的实例调用（行 {}）",
                        e.line
                    ))
                }
            }
        }
        self.emit_fn_call(&callee.res, args.iter().collect(), e, ctx, depth, sret_off)
    }

    /// 直接调用一个已解析的函数（含实例方法的接收者实参）。
    fn emit_fn_call(
        &mut self,
        res: &Option<Resolved>,
        arg_exprs: Vec<&Expr>,
        e: &Expr,
        ctx: &FnCtx,
        depth: usize,
        sret_off: Option<usize>,
    ) -> Result<(), String> {
        let args = arg_exprs;
        match res {
            Some(Resolved::Fn(idx)) => {
                let name = self.w.fns[*idx as usize].name.clone();
                let Some(sig) = self.sigs.get(&name).cloned() else {
                    return Err(format!(
                        "函数 `{}` 不属于原生 ABI 可导出集合（行 {}）",
                        name, e.line
                    ));
                };
                if args.len() != sig.params.len() {
                    return Err(format!("调用 `{}` 参数数量不匹配（行 {}）", name, e.line));
                }
                if sig.is_async {
                    return self.emit_spawn_call(&sig, &args, e, ctx, depth);
                }
                if depth >= 6 {
                    return Err(format!("原生 v2 调用嵌套超过 6 层（行 {}）", e.line));
                }
                let ret_struct = self.agg(&sig.ret).is_some();
                let shift = if ret_struct { 1 } else { 0 };
                // 聚合实参要写回左值：`(目标偏移, 暂存偏移, 字节数)`。
                let mut copy_back: Vec<(usize, usize, usize)> = Vec::new();
                // 1) 求值实参并暂存；结构体实参先拷进暂存区。
                for (i, a) in args.iter().enumerate() {
                    let pty = &sig.params[i].1;
                    if self.agg(pty).is_some() {
                        let size = self.agg_bytes(pty).max(8);
                        if size > ctx.plan.stage_size {
                            return Err(format!("结构体实参过大（行 {}）", a.line));
                        }
                        let stage = ctx.plan.stage_addr(depth, i);
                        self.emit_agg_into(stage, a, ctx, depth + 1)?;
                        // 只有可寻址的实参（局部/字段/形参）才写得回去；字面量与
                        // 临时值照旧按值传递。
                        if let Some(dest) = self.field_addr_off(a, ctx) {
                            copy_back.push((dest, stage, size));
                        }
                        continue;
                    }
                    self.emit_expr(a, ctx, depth + 1)?;
                    if is_float(pty) {
                        let ins = if matches!(pty, Ty::Prim(Prim::F32)) {
                            "movss"
                        } else {
                            "movsd"
                        };
                        let m = Self::float_mem(FnPlan::arg_off(ctx.plan.locals, depth, i), pty);
                        let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
                    } else {
                        let m = Self::mem(FnPlan::arg_off(ctx.plan.locals, depth, i));
                        let _ = writeln!(self.asm, "    mov {m}, rax");
                    }
                }
                // 2) 结构体返回值：出参指针占第一个整数槽。
                if shift == 1 {
                    let off = sret_off.ok_or_else(|| {
                        format!(
                            "返回结构体的调用只能出现在赋值/返回/实参位置（行 {}）",
                            e.line
                        )
                    })?;
                    let _ = writeln!(self.asm, "    lea rcx, [rbp-{off}]");
                }
                // 3) 装载寄存器与栈参数。
                for (i, (_, pty)) in sig.params.iter().enumerate() {
                    let pos = i + shift;
                    if self.agg(pty).is_some() {
                        let stage = ctx.plan.stage_addr(depth, i);
                        if pos < 4 {
                            let _ = writeln!(
                                self.asm,
                                "    lea {}, [rbp-{stage}]",
                                ["rcx", "rdx", "r8", "r9"][pos]
                            );
                        } else {
                            let _ = writeln!(self.asm, "    lea rax, [rbp-{stage}]");
                            let _ = writeln!(
                                self.asm,
                                "    mov qword ptr [rsp+{}], rax",
                                32 + (pos - 4) * 8
                            );
                        }
                        continue;
                    }
                    if pos < 4 {
                        if is_float(pty) {
                            let ins = if matches!(pty, Ty::Prim(Prim::F32)) {
                                "movss"
                            } else {
                                "movsd"
                            };
                            let m = Self::float_mem(FnPlan::arg_off(ctx.plan.locals, depth, i), pty);
                            let _ = writeln!(self.asm, "    {ins} xmm{pos}, {m}");
                        } else {
                            let m = Self::mem(FnPlan::arg_off(ctx.plan.locals, depth, i));
                            let reg = ["rcx", "rdx", "r8", "r9"][pos];
                            let _ = writeln!(self.asm, "    mov {reg}, {m}");
                        }
                    } else if is_float(pty) {
                        let ins = if matches!(pty, Ty::Prim(Prim::F32)) {
                            "movss"
                        } else {
                            "movsd"
                        };
                        let mf = Self::float_mem(FnPlan::arg_off(ctx.plan.locals, depth, i), pty);
                        let _ = writeln!(self.asm, "    {ins} xmm0, {mf}");
                        let _ = writeln!(
                            self.asm,
                            "    {ins} dword ptr [rsp+{}], xmm0",
                            32 + (pos - 4) * 8
                        );
                    } else {
                        let m = Self::mem(FnPlan::arg_off(ctx.plan.locals, depth, i));
                        let _ = writeln!(self.asm, "    mov rax, {m}");
                        let _ = writeln!(
                            self.asm,
                            "    mov qword ptr [rsp+{}], rax",
                            32 + (pos - 4) * 8
                        );
                    }
                }
                let _ = writeln!(self.asm, "    call {}", sig.symbol);
                // 4) 聚合实参写回：被调方已把它的本帧副本抄回拿到的指针（就是这里
                //    的暂存块），再抄到左值，调用方才能看到形参里的改动。
                //    只用 rcx/rdx，不影响 `rax`/`xmm0` 里的返回值。
                for (dest, stage, size) in copy_back {
                    for k in 0..(size / 8) {
                        let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{}]", stage - 8 * k);
                        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rcx", dest - 8 * k);
                    }
                }
                Ok(())
            }
            Some(Resolved::ProjFn(idx)) => {
                let p = self.w.proj_fns[*idx as usize].clone();
                if p.abi == "com" {
                    return self.emit_com_call(&p, &args, e, ctx, depth, sret_off);
                }
                // `penumbra.diag`：诊断投影由运行时直接实现，故障走 SEH。
                if p.abi == "penumbra.diag" {
                    let rt: &'static str = match p.name.as_str() {
                        "fault" => "pnb_seh_raise",
                        "trace" => "pnb_diag_trace",
                        other => {
                            return Err(format!(
                                "原生后端没有 `penumbra.diag.{other}` 的运行时实现（行 {}）",
                                e.line
                            ))
                        }
                    };
                    if let Some(a) = args.first() {
                        self.emit_expr(a, ctx, depth + 1)?;
                        let _ = writeln!(self.asm, "    mov rcx, rax");
                    }
                    self.rt_raw(rt);
                    let _ = writeln!(self.asm, "    call {rt}");
                    // `fault` 抛异常不再返回；`trace` 返回 0。
                    let _ = writeln!(self.asm, "    xor eax, eax");
                    return Ok(());
                }
                if args.len() != p.params.len() {
                    return Err(format!("投影 `{}` 参数数量不匹配（行 {}）", p.name, e.line));
                }
                for (i, a) in args.iter().enumerate() {
                    let aty = a.ty.clone().unwrap_or(Ty::Unit);
                    if self.agg(&aty).is_some() {
                        return Err(format!(
                            "原生 v2 不支持把结构体传给投影 `{}`（行 {}）",
                            p.name, e.line
                        ));
                    }
                    self.emit_expr(a, ctx, depth + 1)?;
                    let conv = p.conv.get(i).map(|s| s.as_str()).unwrap_or("");
                    let is_fconv = conv == "float32" || conv == "float64";
                    if i < 4 && is_fconv {
                        let _ = writeln!(self.asm, "    movaps xmm{i}, xmm0");
                    } else if i < 4 {
                        let reg = ["rcx", "rdx", "r8", "r9"][i];
                        let _ = writeln!(self.asm, "    mov {reg}, rax");
                    } else if is_fconv {
                        let _ = writeln!(
                            self.asm,
                            "    movsd qword ptr [rsp+{}], xmm0",
                            32 + (i - 4) * 8
                        );
                    } else {
                        let _ = writeln!(
                            self.asm,
                            "    mov qword ptr [rsp+{}], rax",
                            32 + (i - 4) * 8
                        );
                    }
                }
                let symbol = p.raw.name.clone();
                if self.externs.insert(symbol.clone()) {
                    self.imports.push(Import {
                        symbol: symbol.clone(),
                        source: format!("{}!{}", p.abi, p.name),
                    });
                }
                let _ = writeln!(self.asm, "    call {symbol}");
                if p.ret_conv == "float32" {
                    let _ = writeln!(self.asm, "    cvtss2sd xmm0, xmm0");
                }
                Ok(())
            }
            _ => Err(format!(
                "原生 v2 不支持这个被调用目标（行 {}）：只支持本模块导出函数与 `.pnbi` 平面投影",
                e.line
            )),
        }
    }

    /// `async fn` 的调用点：把实参写进堆上的 argblock、申请结果缓冲，再
    /// `pnb_rt_task_spawn` 排队；`rax` 得到 `Task<T>` 句柄（任务编号）。
    fn emit_spawn_call(
        &mut self,
        sig: &FnSig,
        args: &[&Expr],
        e: &Expr,
        ctx: &FnCtx,
        depth: usize,
    ) -> Result<(), String> {
        if sig.params.len() > MAX_ARGS {
            return Err(format!(
                "`{}` 的参数超过 {MAX_ARGS} 个，无法打包成任务（行 {}）",
                sig.name, e.line
            ));
        }
        let ablk = FnPlan::arg_off(ctx.plan.locals, depth, 0);
        let rblk = FnPlan::arg_off(ctx.plan.locals, depth, 1);
        let ret_bytes = self.agg_bytes(&sig.ret).max(8);
        // 1) argblock：n 个 8 字节槽。
        let _ = writeln!(self.asm, "    mov rcx, {}", sig.params.len() * 8);
        self.rt_raw("pnb_rt_task_buf");
        let _ = writeln!(self.asm, "    call pnb_rt_task_buf");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{ablk}], rax");
        for (i, a) in args.iter().enumerate() {
            let pty = sig.params[i].1.clone();
            if self.agg(&pty).is_some() {
                // 聚合实参：先在暂存块里构造，再拷到堆上（任务可能比本帧活得久）。
                let size = self.agg_bytes(&pty).max(8);
                if size > ctx.plan.stage_size {
                    return Err(format!("结构体实参过大（行 {}）", a.line));
                }
                let stage = ctx.plan.stage_addr(depth, i);
                self.emit_agg_into(stage, a, ctx, depth + 1)?;
                let _ = writeln!(self.asm, "    mov rcx, {size}");
                self.rt_raw("pnb_rt_task_buf");
                let _ = writeln!(self.asm, "    call pnb_rt_task_buf");
                for k in 0..size.div_ceil(8) {
                    let _ = writeln!(
                        self.asm,
                        "    mov rdx, qword ptr [rbp-{}]",
                        stage - 8 * k
                    );
                    let _ = writeln!(self.asm, "    mov qword ptr [rax+{}], rdx", 8 * k);
                }
                let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{ablk}]");
                let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 * i);
                continue;
            }
            self.emit_expr(a, ctx, depth + 1)?;
            let _ = writeln!(self.asm, "    mov rcx, qword ptr [rbp-{ablk}]");
            if is_float(&pty) {
                let _ = writeln!(self.asm, "    movq qword ptr [rcx+{}], xmm0", 8 * i);
            } else {
                let _ = writeln!(self.asm, "    mov qword ptr [rcx+{}], rax", 8 * i);
            }
        }
        // 2) 结果缓冲。
        let _ = writeln!(self.asm, "    mov rcx, {ret_bytes}");
        self.rt_raw("pnb_rt_task_buf");
        let _ = writeln!(self.asm, "    call pnb_rt_task_buf");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{rblk}], rax");
        // 3) 排队。
        let _ = writeln!(self.asm, "    lea rcx, {}", start_symbol(&sig.symbol));
        let _ = writeln!(self.asm, "    mov rdx, qword ptr [rbp-{ablk}]");
        let _ = writeln!(self.asm, "    mov r8, qword ptr [rbp-{rblk}]");
        let _ = writeln!(self.asm, "    mov r9, {ret_bytes}");
        self.rt_raw("pnb_rt_task_spawn");
        let _ = writeln!(self.asm, "    call pnb_rt_task_spawn");
        Ok(())
    }

    /// COM 投影（`abi == "com"`）：交给 `<base>.com.c` 里的真实 COM 运行时，
    /// 再按 `.pnbi` 里 `map` 的语义把 HRESULT 折成 `Result<_, WinError>`。
    fn emit_com_call(
        &mut self,
        p: &crate::sema::ProjFnMeta,
        args: &[&Expr],
        e: &Expr,
        ctx: &FnCtx,
        depth: usize,
        sret_off: Option<usize>,
    ) -> Result<(), String> {
        // kind: 1 = Result<(), WinError>，2 = Result<T, WinError>（T 从出参取），
        //       3 = 直接返回 u32。
        let (rt, kind, has_out): (&'static str, u8, bool) = match p.name.as_str() {
            "CoInitializeEx" => ("pnb_com_initialize", 1, false),
            "CoUninitialize" => ("pnb_com_uninitialize", 1, false),
            "CoCreateInstance" => ("pnb_com_create", 2, true),
            "CoCreateInstanceFromProgID" => ("pnb_com_create_progid", 2, true),
            "QueryInterface" => ("pnb_com_query_interface", 2, true),
            "RefCount" => ("pnb_com_refcount", 3, false),
            "Invoke" => ("pnb_com_invoke", 2, true),
            "Invoke4" => ("pnb_com_invoke4", 2, true),
            "InvokeWStr" => ("pnb_com_invoke_wstr", 2, true),
            "InvokeBool" => ("pnb_com_invoke_bool", 2, true),
            other => {
                return Err(format!(
                    "原生后端还没有 COM 投影 `{other}` 的运行时支持（行 {}）",
                    e.line
                ))
            }
        };
        if args.len() != p.params.len() {
            return Err(format!("COM 投影 `{}` 参数数量不匹配（行 {}）", p.name, e.line));
        }
        let outs = FnPlan::arg_off(ctx.plan.locals, depth, 8);
        let hrs = FnPlan::arg_off(ctx.plan.locals, depth, 9);
        for (i, a) in args.iter().enumerate() {
            self.emit_expr(a, ctx, depth + 1)?;
            let _ = writeln!(
                self.asm,
                "    mov qword ptr [rbp-{}], rax",
                FnPlan::arg_off(ctx.plan.locals, depth, i)
            );
        }
        let regs = ["rcx", "rdx", "r8", "r9"];
        let mut pos = 0usize;
        for i in 0..args.len() {
            let stage = FnPlan::arg_off(ctx.plan.locals, depth, i);
            if pos < 4 {
                let _ = writeln!(self.asm, "    mov {}, qword ptr [rbp-{stage}]", regs[pos]);
            } else {
                let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{stage}]");
                let _ = writeln!(
                    self.asm,
                    "    mov qword ptr [rsp+{}], rax",
                    32 + (pos - 4) * 8
                );
            }
            pos += 1;
        }
        if has_out {
            if pos < 4 {
                let _ = writeln!(self.asm, "    lea {}, [rbp-{outs}]", regs[pos]);
            } else {
                let _ = writeln!(self.asm, "    lea rax, [rbp-{outs}]");
                let _ = writeln!(
                    self.asm,
                    "    mov qword ptr [rsp+{}], rax",
                    32 + (pos - 4) * 8
                );
            }
        }
        self.com_raw(rt);
        let _ = writeln!(self.asm, "    call {rt}");
        if kind == 3 {
            let _ = writeln!(self.asm, "    mov eax, eax");
            return Ok(());
        }
        let off = sret_off.ok_or_else(|| {
            format!(
                "COM 投影 `{}` 返回 `Result`，只能出现在赋值/返回/实参位置（行 {}）",
                p.name, e.line
            )
        })?;
        let ty = e.ty.clone().unwrap_or(Ty::Unit);
        let size = self.agg_bytes(&ty).max(8);
        let err_l = self.next_label("comerr");
        let end_l = self.next_label("comend");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{hrs}], rax");
        let _ = writeln!(self.asm, "    test eax, eax");
        let _ = writeln!(self.asm, "    js {err_l}");
        self.zero_bytes_at(off, size);
        if kind == 2 {
            let pty = self
                .variant_fields(&ty, 0)
                .first()
                .map(|f| f.ty.clone())
                .unwrap_or(Ty::Unit);
            let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{outs}]");
            if matches!(pty, Ty::Prim(Prim::U32) | Ty::Prim(Prim::U8) | Ty::Prim(Prim::U16) | Ty::Prim(Prim::Bool)) {
                let _ = writeln!(self.asm, "    mov eax, eax");
            }
            let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rax", off - 8);
        }
        let _ = writeln!(self.asm, "    jmp {end_l}");
        let _ = writeln!(self.asm, "{err_l}:");
        self.zero_bytes_at(off, size);
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{off}], 1");
        let _ = writeln!(self.asm, "    mov rax, qword ptr [rbp-{hrs}]");
        // `WinError.code` 是 u32：低位写入即可。
        let _ = writeln!(self.asm, "    mov eax, eax");
        let _ = writeln!(self.asm, "    mov qword ptr [rbp-{}], rax", off - 8);
        let _ = writeln!(self.asm, "{end_l}:");
        Ok(())
    }

    /// 登记一处 `<base>.com.c` 运行时的引用。
    fn com_raw(&mut self, name: &'static str) {
        if self.externs.insert(name.to_string()) {
            self.com_used.insert(name);
        }
    }

    fn emit_binary(
        &mut self,
        op: &str,
        lhs: &Expr,
        rhs: &Expr,
        ctx: &FnCtx,
        depth: usize,
        e: &Expr,
    ) -> Result<(), String> {
        if op == "&&" || op == "||" {
            let false_l = self.next_label("boolf");
            let end = self.next_label("bende");
            self.emit_expr(lhs, ctx, depth + 1)?;
            let _ = writeln!(self.asm, "    test eax, eax");
            if op == "&&" {
                let _ = writeln!(self.asm, "    jz {false_l}");
            } else {
                let _ = writeln!(self.asm, "    jnz {false_l}");
            }
            self.emit_expr(rhs, ctx, depth + 2)?;
            let _ = writeln!(self.asm, "    test eax, eax");
            if op == "&&" {
                let _ = writeln!(self.asm, "    jz {false_l}");
            } else {
                let _ = writeln!(self.asm, "    jnz {false_l}");
            }
            let _ = writeln!(self.asm, "    mov eax, 1");
            let _ = writeln!(self.asm, "    jmp {end}");
            let _ = writeln!(self.asm, "{false_l}:");
            let _ = writeln!(self.asm, "    xor eax, eax");
            let _ = writeln!(self.asm, "{end}:");
            return Ok(());
        }
        let ty = lhs.ty.clone().unwrap_or(Ty::Unit);
        // 字符串没有 `+`（sema 报 PN-E002）：拼接只走模板串，落到 pnb_rt_wstr_concat（见 emit_interp）。
        if is_float(&ty) {
            self.emit_expr(lhs, ctx, depth + 1)?;
            let off = FnPlan::scratch_off(ctx.plan.locals, depth);
            let ins = if matches!(ty, Ty::Prim(Prim::F32)) {
                "movss"
            } else {
                "movsd"
            };
            let m = Self::float_mem(off, &ty);
            let _ = writeln!(self.asm, "    {ins} {m}, xmm0");
            self.emit_expr(rhs, ctx, depth + 2)?;
            let _ = writeln!(self.asm, "    movaps xmm1, xmm0");
            let _ = writeln!(self.asm, "    {ins} xmm0, {m}");
            self.emit_float_bin(op, &ty);
            return Ok(());
        }
        self.emit_expr(lhs, ctx, depth + 1)?;
        let off = FnPlan::scratch_off(ctx.plan.locals, depth);
        let _ = writeln!(self.asm, "    mov [rbp-{off}], rax");
        self.emit_expr(rhs, ctx, depth + 2)?;
        let _ = writeln!(self.asm, "    mov rcx, rax");
        let _ = writeln!(self.asm, "    mov rax, [rbp-{off}]");
        self.emit_int_bin(op, &ty)
            .map_err(|err| format!("{err}（行 {}）", e.line))
    }

    fn emit_int_bin(&mut self, op: &str, ty: &Ty) -> Result<(), String> {
        let signed = is_signed(ty);
        match op {
            "+" => {
                let _ = writeln!(self.asm, "    add rax, rcx");
            }
            "-" => {
                let _ = writeln!(self.asm, "    sub rax, rcx");
            }
            "*" => {
                let _ = writeln!(self.asm, "    imul rax, rcx");
            }
            "/" => {
                if signed {
                    let _ = writeln!(self.asm, "    cqo");
                    let _ = writeln!(self.asm, "    idiv rcx");
                } else {
                    let _ = writeln!(self.asm, "    xor edx, edx");
                    let _ = writeln!(self.asm, "    div rcx");
                }
            }
            "%" => {
                if signed {
                    let _ = writeln!(self.asm, "    cqo");
                    let _ = writeln!(self.asm, "    idiv rcx");
                } else {
                    let _ = writeln!(self.asm, "    xor edx, edx");
                    let _ = writeln!(self.asm, "    div rcx");
                }
                let _ = writeln!(self.asm, "    mov rax, rdx");
            }
            "&" => {
                let _ = writeln!(self.asm, "    and rax, rcx");
            }
            "|" => {
                let _ = writeln!(self.asm, "    or rax, rcx");
            }
            "^" => {
                let _ = writeln!(self.asm, "    xor rax, rcx");
            }
            "<<" => {
                let _ = writeln!(self.asm, "    shl rax, cl");
            }
            ">>" => {
                let _ = writeln!(
                    self.asm,
                    "    {} rax, cl",
                    if signed { "sar" } else { "shr" }
                );
            }
            "==" | "!=" | "<" | "<=" | ">" | ">=" => {
                let _ = writeln!(self.asm, "    cmp rax, rcx");
                let set = match op {
                    "==" => "sete",
                    "!=" => "setne",
                    "<" => {
                        if signed {
                            "setl"
                        } else {
                            "setb"
                        }
                    }
                    "<=" => {
                        if signed {
                            "setle"
                        } else {
                            "setbe"
                        }
                    }
                    ">" => {
                        if signed {
                            "setg"
                        } else {
                            "seta"
                        }
                    }
                    _ => {
                        if signed {
                            "setge"
                        } else {
                            "setae"
                        }
                    }
                };
                let _ = writeln!(self.asm, "    {set} al");
                let _ = writeln!(self.asm, "    movzx eax, al");
            }
            other => return Err(format!("原生 v2 不支持整数运算 `{other}`")),
        }
        Ok(())
    }

    fn emit_float_bin(&mut self, op: &str, ty: &Ty) {
        let sfx = if matches!(ty, Ty::Prim(Prim::F32)) {
            "ss"
        } else {
            "sd"
        };
        match op {
            "+" => {
                let _ = writeln!(self.asm, "    add{sfx} xmm0, xmm1");
            }
            "-" => {
                let _ = writeln!(self.asm, "    sub{sfx} xmm0, xmm1");
            }
            "*" => {
                let _ = writeln!(self.asm, "    mul{sfx} xmm0, xmm1");
            }
            "/" => {
                let _ = writeln!(self.asm, "    div{sfx} xmm0, xmm1");
            }
            "==" | "!=" | "<" | "<=" | ">" | ">=" => {
                let _ = writeln!(self.asm, "    ucomi{sfx} xmm0, xmm1");
                let set = match op {
                    "==" => "sete",
                    "!=" => "setne",
                    "<" => "setb",
                    "<=" => "setbe",
                    ">" => "seta",
                    _ => "setae",
                };
                let _ = writeln!(self.asm, "    {set} al");
                let _ = writeln!(self.asm, "    movzx eax, al");
            }
            _ => {
                let _ = writeln!(self.asm, "    ; unsupported float op {op}");
            }
        }
    }

    fn emit_cast(&mut self, src: &Ty, dst: &Ty) -> Result<(), String> {
        let sf = is_float(src);
        let df = is_float(dst);
        match (sf, df) {
            (false, false) => {
                // 整数之间：值都在 rax 里，按目标宽度真的收窄，
                // 否则 `x as int8` 会留下高位垃圾（与 VM 侧的 truncate_int 对齐）。
                match dst {
                    Ty::Prim(Prim::I8) => {
                        let _ = writeln!(self.asm, "    movsx rax, al");
                    }
                    Ty::Prim(Prim::U8) => {
                        let _ = writeln!(self.asm, "    movzx eax, al");
                    }
                    Ty::Prim(Prim::I16) => {
                        let _ = writeln!(self.asm, "    movsx rax, ax");
                    }
                    Ty::Prim(Prim::U16) => {
                        let _ = writeln!(self.asm, "    movzx eax, ax");
                    }
                    Ty::Prim(Prim::I32) => {
                        let _ = writeln!(self.asm, "    movsxd rax, eax");
                    }
                    Ty::Prim(Prim::U32) => {
                        let _ = writeln!(self.asm, "    mov eax, eax");
                    }
                    Ty::Prim(Prim::Bool) => {
                        let _ = writeln!(self.asm, "    test rax, rax");
                        let _ = writeln!(self.asm, "    setne al");
                        let _ = writeln!(self.asm, "    movzx eax, al");
                    }
                    _ => {}
                }
                Ok(())
            }
            (true, true) => {
                if matches!(src, Ty::Prim(Prim::F64)) && matches!(dst, Ty::Prim(Prim::F32)) {
                    let _ = writeln!(self.asm, "    cvtsd2ss xmm0, xmm0");
                } else if matches!(src, Ty::Prim(Prim::F32)) && matches!(dst, Ty::Prim(Prim::F64)) {
                    let _ = writeln!(self.asm, "    cvtss2sd xmm0, xmm0");
                }
                Ok(())
            }
            (false, true) => {
                let ins = if matches!(dst, Ty::Prim(Prim::F32)) {
                    "cvtsi2ss"
                } else {
                    "cvtsi2sd"
                };
                let _ = writeln!(self.asm, "    {ins} xmm0, rax");
                Ok(())
            }
            (true, false) => {
                let ins = if matches!(src, Ty::Prim(Prim::F32)) {
                    "cvttss2si"
                } else {
                    "cvttsd2si"
                };
                let _ = writeln!(self.asm, "    {ins} rax, xmm0");
                Ok(())
            }
        }
    }
}

fn stmt_line(s: &Stmt) -> u32 {
    match s {
        Stmt::Let { line, .. }
        | Stmt::Assign { line, .. }
        | Stmt::AssignOp { line, .. }
        | Stmt::While { line, .. }
        | Stmt::For { line, .. }
        | Stmt::DoWhile { line, .. }
        | Stmt::Loop { line, .. }
        | Stmt::Try { line, .. }
        | Stmt::Unsafe { line, .. } => *line,
        Stmt::Return(_, line) | Stmt::Break(line) | Stmt::Continue(line) => *line,
        Stmt::Expr(e) => e.line,
    }
}

/// 收集函数体内需要按聚合布局分配的槽：局部声明、局部引用、match 绑定、
/// `try/catch` 的捕获槽。集合以“槽 → 类型”表示，帧分配阶段据此算大小。
fn collect_agg_slots(
    g: &Gen,
    body: &Block,
    out: &mut HashMap<u32, Ty>,
    catch_tys: &mut HashMap<u32, Ty>,
) {
    // `catch` 变量槽里存的是 `?` 的 Err 载荷，不是 sema 报的 `WinError`：
    // 先记下这些槽，避免把声明类型当成布局。
    let mut catch_slots: HashSet<u32> = HashSet::new();
    fn gather_catches(b: &Block, set: &mut HashSet<u32>) {
        for s in &b.stmts {
            match s {
                Stmt::Try {
                    body,
                    catch_block,
                    finally,
                    catch_slot,
                    ..
                } => {
                    set.insert(*catch_slot);
                    gather_catches(body, set);
                    if let Some(b) = catch_block {
                        gather_catches(b, set);
                    }
                    if let Some(b) = finally {
                        gather_catches(b, set);
                    }
                }
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Loop { body, .. } => {
                    gather_catches(body, set)
                }
                Stmt::For { body, .. } => gather_catches(body, set),
                _ => {}
            }
        }
        if let Some(t) = &b.tail {
            let _ = t;
        }
    }
    gather_catches(body, &mut catch_slots);

    fn walk_block(
        g: &Gen,
        b: &Block,
        out: &mut HashMap<u32, Ty>,
        catch_tys: &mut HashMap<u32, Ty>,
        skip: &HashSet<u32>,
    ) {
        for s in &b.stmts {
            walk_stmt(g, s, out, catch_tys, skip);
        }
        if let Some(t) = &b.tail {
            walk_expr(g, t, out, catch_tys, skip);
        }
    }
    fn walk_stmt(
        g: &Gen,
        s: &Stmt,
        out: &mut HashMap<u32, Ty>,
        catch_tys: &mut HashMap<u32, Ty>,
        skip: &HashSet<u32>,
    ) {
        match s {
            Stmt::Let {
                slot, ty, value, ..
            } => {
                if let Some(t) = ty {
                    if g.agg(t).is_some() && !skip.contains(slot) {
                        out.insert(*slot, t.clone());
                    }
                }
                if let Some(v) = value {
                    walk_expr(g, v, out, catch_tys, skip);
                }
            }
            Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
                walk_expr(g, target, out, catch_tys, skip);
                walk_expr(g, value, out, catch_tys, skip);
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => walk_expr(g, e, out, catch_tys, skip),
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                walk_expr(g, cond, out, catch_tys, skip);
                walk_block(g, body, out, catch_tys, skip);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init {
                    walk_stmt(g, i, out, catch_tys, skip);
                }
                if let Some(c) = cond {
                    walk_expr(g, c, out, catch_tys, skip);
                }
                if let Some(s) = step {
                    walk_stmt(g, s, out, catch_tys, skip);
                }
                walk_block(g, body, out, catch_tys, skip);
            }
            Stmt::Loop { body, .. } => walk_block(g, body, out, catch_tys, skip),
            Stmt::Try {
                body,
                catch_block,
                finally,
                catch_slot,
                ..
            } => {
                walk_block(g, body, out, catch_tys, skip);
                // `?` 把错误载荷写进捕获槽：载荷是聚合时也要占 arena。
                if let Some(opt) = first_try_operand(body) {
                    if let Some(ity) = opt.ty.clone() {
                        // 与 `emit_try_expr` 同一套标签：Result 的 Err=1，Option 的 None=0。
                        let err_tag: u32 =
                            if matches!(&ity, Ty::Named(n, a) if n == "Option" && a.len() == 1) {
                                0
                            } else {
                                1
                            };
                        if let Some(f) = g.variant_fields(&ity, err_tag).first() {
                            catch_tys.insert(*catch_slot, f.ty.clone());
                            if g.agg(&f.ty).is_some() {
                                out.insert(*catch_slot, f.ty.clone());
                            }
                        }
                    }
                }
                if let Some(b) = catch_block {
                    walk_block(g, b, out, catch_tys, skip);
                }
                if let Some(b) = finally {
                    walk_block(g, b, out, catch_tys, skip);
                }
            }
            _ => {}
        }
    }
    fn first_try_operand(b: &Block) -> Option<&Expr> {
        fn in_stmt(s: &Stmt) -> Option<&Expr> {
            match s {
                Stmt::Expr(e) | Stmt::Return(Some(e), _) => in_expr(e),
                Stmt::Let { value, .. } => value.as_ref().and_then(in_expr),
                Stmt::Assign { value, .. } | Stmt::AssignOp { value, .. } => in_expr(value),
                Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Loop { body, .. } => {
                    in_block(body)
                }
                Stmt::For { body, .. } => in_block(body),
                _ => None,
            }
        }
        fn in_expr(e: &Expr) -> Option<&Expr> {
            if let ExprKind::Try(x) = &e.kind {
                return Some(x);
            }
            match &e.kind {
                ExprKind::Call { args, .. } => args.iter().find_map(in_expr),
                ExprKind::Binary { lhs, rhs, .. } => in_expr(lhs).or_else(|| in_expr(rhs)),
                ExprKind::Cast { expr, .. } | ExprKind::Unary { expr, .. } => in_expr(expr),
                _ => None,
            }
        }
        fn in_block(b: &Block) -> Option<&Expr> {
            b.stmts.iter().find_map(in_stmt)
        }
        in_block(b)
    }
    fn walk_expr(
        g: &Gen,
        e: &Expr,
        out: &mut HashMap<u32, Ty>,
        catch_tys: &mut HashMap<u32, Ty>,
        skip: &HashSet<u32>,
    ) {
        if let (Some(Resolved::Local(slot)), Some(t)) = (&e.res, &e.ty) {
            if g.agg(t).is_some() && !skip.contains(slot) {
                out.insert(*slot, t.clone());
            }
        }
        match &e.kind {
            ExprKind::Call { callee, args, .. } => {
                walk_expr(g, callee, out, catch_tys, skip);
                for a in args {
                    walk_expr(g, a, out, catch_tys, skip);
                }
            }
            ExprKind::Field(b, _) => walk_expr(g, b, out, catch_tys, skip),
            ExprKind::Unary { expr, .. } | ExprKind::Move(expr) | ExprKind::Await(expr) | ExprKind::Cancel(expr) => {
                walk_expr(g, expr, out, catch_tys, skip)
            }
            ExprKind::Cast { expr, .. } => walk_expr(g, expr, out, catch_tys, skip),
            ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr(g, lhs, out, catch_tys, skip);
                walk_expr(g, rhs, out, catch_tys, skip);
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                walk_expr(g, cond, out, catch_tys, skip);
                walk_block(g, then_blk, out, catch_tys, skip);
                if let Some(e2) = else_blk {
                    walk_expr(g, e2, out, catch_tys, skip);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_expr(g, scrut, out, catch_tys, skip);
                let sty = scrut.ty.clone().unwrap_or(Ty::Unit);
                for a in arms {
                    // 变体分支的绑定槽按变体字段类型登记聚合。
                    if let crate::ast::Pattern::Variant { path, sub } = &a.pat {
                        let tag = g.variant_tag(&sty, path);
                        let fields = g.variant_fields(&sty, tag);
                        for (i, p) in sub.iter().enumerate() {
                            if let crate::ast::Pattern::Bind(name) = p {
                                if let (Some(f), Some((_, slot))) =
                                    (fields.get(i), a.binds.iter().find(|(n, _)| n == name))
                                {
                                    if g.agg(&f.ty).is_some() {
                                        out.insert(*slot, f.ty.clone());
                                    }
                                }
                            }
                        }
                    }
                    walk_expr(g, &a.body, out, catch_tys, skip);
                }
            }
            ExprKind::Block(b) => walk_block(g, b, out, catch_tys, skip),
            ExprKind::Guard(b) => walk_block(g, b, out, catch_tys, skip),
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    walk_expr(g, v, out, catch_tys, skip);
                }
            }
            ExprKind::Interp(parts) => {
                for p in parts {
                    if let crate::ast::InterpPart::Expr(x) = p {
                        walk_expr(g, x, out, catch_tys, skip);
                    }
                }
            }
            _ => {}
        }
    }
    walk_block(g, body, out, catch_tys, &catch_slots);
}

fn local_slot(e: &Expr) -> Result<u32, String> {
    match &e.res {
        Some(Resolved::Local(slot)) => Ok(*slot),
        _ => Err(format!("原生 v2 只能给局部标量赋值（行 {}）", e.line)),
    }
}

fn extend_from_reg(ty: &Ty, reg: &str) -> String {
    let p = match ty {
        Ty::Prim(p) => *p,
        _ => return format!("mov rax, {reg}"),
    };
    match p {
        Prim::I8 => format!("movsx rax, {}", low_reg(reg, 8)),
        Prim::U8 | Prim::Bool => format!("movzx eax, {}", low_reg(reg, 8)),
        Prim::I16 => format!("movsx rax, {}", low_reg(reg, 16)),
        Prim::U16 => format!("movzx eax, {}", low_reg(reg, 16)),
        Prim::I32 => format!("movsxd rax, {}", low_reg(reg, 32)),
        Prim::U32 => format!("mov eax, {}", low_reg(reg, 32)),
        _ => format!("mov rax, {reg}"),
    }
}

fn low_reg(reg: &str, bits: u32) -> String {
    let s = match (reg, bits) {
        ("rax", 8) => "al",
        ("rax", 16) => "ax",
        ("rax", 32) => "eax",
        ("rcx", 8) => "cl",
        ("rcx", 16) => "cx",
        ("rcx", 32) => "ecx",
        ("rdx", 8) => "dl",
        ("rdx", 16) => "dx",
        ("rdx", 32) => "edx",
        ("r8", 8) => "r8b",
        ("r8", 16) => "r8w",
        ("r8", 32) => "r8d",
        ("r9", 8) => "r9b",
        ("r9", 16) => "r9w",
        ("r9", 32) => "r9d",
        _ => reg,
    };
    s.to_string()
}

fn expr_name(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Path(p) => p.join("."),
        _ => expr_kind_name(&e.kind).into(),
    }
}

fn call_callee_res(e: &Expr) -> Option<&Resolved> {
    match &e.kind {
        ExprKind::Call { callee, .. } => callee.res.as_ref(),
        _ => None,
    }
}

fn call_args(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::Call { args, .. } => args.iter().collect(),
        _ => Vec::new(),
    }
}

fn expr_kind_name(k: &ExprKind) -> &'static str {
    match k {
        ExprKind::Unit => "unit",
        ExprKind::Bool(_) => "bool",
        ExprKind::Int(_) => "int",
        ExprKind::UInt(_) => "uint",
        ExprKind::Float(_) => "float",
        ExprKind::Str(_) => "string",
        ExprKind::WStr(_) => "wstring",
        ExprKind::Interp(_) => "interp",
        ExprKind::NoneLit => "none",
        ExprKind::Path(_) => "path",
        ExprKind::Call { .. } => "call",
        ExprKind::Field(..) => "field",
        ExprKind::StructLit { .. } => "struct",
        ExprKind::Unary { .. } => "unary",
        ExprKind::Binary { .. } => "binary",
        ExprKind::If { .. } => "if",
        ExprKind::Match { .. } => "match",
        ExprKind::Block(_) => "block",
        ExprKind::Guard(_) => "guard",
        ExprKind::Try(_) => "try",
        ExprKind::Move(_) => "move",
        ExprKind::Clone(_) => "clone",
        ExprKind::Await(_) => "await",
        ExprKind::AwaitWithin { .. } => "await.within",
        ExprKind::Cancel(_) => "cancel",
        ExprKind::Cast { .. } => "cast",
    }
}

// ── 头文件 / 清单 ─────────────────────────────────────────────────────────

fn c_short(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

fn c_struct_name(name: &str) -> String {
    format!("pnb_s_{}", c_short(name))
}

fn abi_type(t: &Ty) -> String {
    match t {
        Ty::Unit => "void".into(),
        Ty::Named(n, _) if n == "WStr" => "const wchar_t *".into(),
        Ty::Named(n, _) if n == "String" => "const char *".into(),
        Ty::Named(n, _) => format!("{} *", c_struct_name(n)),
        Ty::Prim(p) => match p {
            Prim::I8 => "std::int8_t".into(),
            Prim::I16 => "std::int16_t".into(),
            Prim::I32 => "std::int32_t".into(),
            Prim::I64 => "std::int64_t".into(),
            Prim::U8 => "std::uint8_t".into(),
            Prim::U16 => "std::uint16_t".into(),
            Prim::U32 => "std::uint32_t".into(),
            Prim::U64 => "std::uint64_t".into(),
            Prim::F32 => "float".into(),
            Prim::F64 => "double".into(),
            Prim::Bool => "bool".into(),
            Prim::UIntPtr => "std::uintptr_t".into(),
            Prim::IntPtr => "std::intptr_t".into(),
        },
        Ty::Ptr(..) | Ty::Weak(_) => "void *".into(),
    }
}

/// 头文件里的 C 类型：聚合用其结构体名，句柄/列表/任务等一律 `void *`。
fn header_type(t: &Ty, shapes: &HashMap<String, AggShape>) -> String {
    if let Some(a) = shapes.get(&t.display()) {
        return a.c_name.clone();
    }
    match t {
        Ty::Unit => "void".into(),
        Ty::Ptr(..) | Ty::Weak(_) => "void *".into(),
        Ty::Named(n, _) if n == "WStr" => "const wchar_t *".into(),
        Ty::Named(n, _) if n == "String" => "const char *".into(),
        Ty::Named(..) => "void *".into(),
        Ty::Prim(_) => abi_type(t),
    }
}

/// 聚合定义顺序：被依赖的嵌套聚合排在前面。
fn agg_order(shapes: &HashMap<String, AggShape>) -> Vec<AggShape> {
    fn visit(
        a: &AggShape,
        shapes: &HashMap<String, AggShape>,
        seen: &mut HashSet<String>,
        out: &mut Vec<AggShape>,
    ) {
        if !seen.insert(a.label.clone()) {
            return;
        }
        for f in &a.fields {
            if let Some(inner) = shapes.get(&f.ty.display()) {
                visit(inner, shapes, seen, out);
            }
        }
        for v in &a.variants {
            for f in &v.fields {
                if let Some(inner) = shapes.get(&f.ty.display()) {
                    visit(inner, shapes, seen, out);
                }
            }
        }
        out.push(a.clone());
    }
    let mut labels: Vec<&String> = shapes.keys().collect();
    labels.sort();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for l in labels {
        visit(&shapes[l], shapes, &mut seen, &mut out);
    }
    out
}

fn make_header(defs: &[FnDef<'_>], module: &str, shapes: &HashMap<String, AggShape>) -> String {
    let mut h = String::new();
    let _ = writeln!(h, "// Penumbra native ABI v3 - Microsoft x64");
    let _ = writeln!(h, "// module: {module}");
    let _ = writeln!(
        h,
        "// layout: one 8-byte slot per scalar/pointer; aggregates = ordered slots."
    );
    let _ = writeln!(
        h,
        "// tagged aggregates (enum/Result/Option/Fault/HResult) put `_tag` in slot 0,"
    );
    let _ = writeln!(
        h,
        "// payload slots `_v0..` overlap between variants (max variant size wins)."
    );
    let _ = writeln!(
        h,
        "// aggregate params/returns are passed by pointer (`_ret` first for returns)."
    );
    let _ = writeln!(h, "#pragma once");
    let _ = writeln!(h, "#include <cstdint>");
    let _ = writeln!(h, "#include <cstddef>");
    let _ = writeln!(h, "#include <cwchar>");
    let _ = writeln!(h);
    let _ = writeln!(h, "#define PNB_ABI_VERSION 3");
    let _ = writeln!(h);
    for a in agg_order(shapes) {
        let _ = writeln!(h, "struct {} {{", a.c_name);
        if a.tag {
            let _ = writeln!(h, "    alignas(8) std::int64_t _tag;");
            for k in 0..(a.slots - 1) {
                let _ = writeln!(h, "    alignas(8) std::int64_t _v{k};");
            }
        } else {
            for f in &a.fields {
                let _ = writeln!(
                    h,
                    "    alignas(8) {} {};",
                    header_type(&f.ty, shapes),
                    f.name
                );
            }
        }
        let _ = writeln!(h, "}};");
        let _ = writeln!(h);
    }
    let _ = writeln!(h, "#ifdef __cplusplus");
    let _ = writeln!(h, "extern \"C\" {{");
    let _ = writeln!(h, "#endif");
    for d in defs {
        let mut parts: Vec<String> = Vec::new();
        let ret_agg = shapes.get(&d.sig.ret.display()).cloned();
        if let Some(a) = &ret_agg {
            parts.push(format!("{} * _ret", a.c_name));
        }
        for (i, (n, t)) in d.sig.params.iter().enumerate() {
            let name = if n.is_empty() {
                format!("arg{i}")
            } else {
                n.clone()
            };
            // 聚合实参按指针传（被调方拷贝进自己的帧，保持值语义）。
            let pty = match shapes.get(&t.display()) {
                Some(a) => format!("{} *", a.c_name),
                None => header_type(t, shapes),
            };
            parts.push(format!("{pty} {name}"));
        }
        let ret = if ret_agg.is_some() {
            "void".to_string()
        } else {
            header_type(&d.sig.ret, shapes)
        };
        let _ = writeln!(h, "{ret} {}({});", d.sig.symbol, parts.join(", "));
    }
    let _ = writeln!(h, "#ifdef __cplusplus");
    let _ = writeln!(h, "}}");
    let _ = writeln!(h, "#endif");
    h
}

fn make_manifest(
    defs: &[FnDef<'_>],
    module: &str,
    source: &str,
    notes: &[String],
    imports: &[Import],
    shapes: &HashMap<String, AggShape>,
) -> String {
    let mut m = String::new();
    let _ = writeln!(m, "{{");
    let _ = writeln!(m, "  \"abi\": \"{}\",", ABI_NAME);
    let _ = writeln!(m, "  \"calling_convention\": \"{}\",", CALLING_CONVENTION);
    let _ = writeln!(m, "  \"module\": \"{}\",", json_escape(module));
    let _ = writeln!(m, "  \"source\": \"{}\",", json_escape(source));
    let _ = writeln!(m, "  \"struct_layout\": \"field_slot_8_bytes\",");
    let _ = writeln!(m, "  \"types\": [");
    let ordered = agg_order(shapes);
    for (i, a) in ordered.iter().enumerate() {
        let comma = if i + 1 == ordered.len() { "" } else { "," };
        let mut body = String::new();
        if a.tag {
            body.push_str("\"tagged\":true,\"variants\":[");
            let vs: Vec<String> = a
                .variants
                .iter()
                .map(|v| {
                    let fs: Vec<String> = v
                        .fields
                        .iter()
                        .map(|f| {
                            format!(
                                "{{\"name\":\"{}\",\"offset\":{},\"type\":\"{}\"}}",
                                json_escape(&f.name),
                                f.slot * 8,
                                json_escape(&f.ty.display())
                            )
                        })
                        .collect();
                    format!(
                        "{{\"name\":\"{}\",\"tag\":{},\"fields\":[{}]}}",
                        json_escape(&v.name),
                        v.tag,
                        fs.join(", ")
                    )
                })
                .collect();
            body.push_str(&vs.join(", "));
            body.push(']');
        } else {
            body.push_str("\"tagged\":false,\"fields\":[");
            let fs: Vec<String> = a
                .fields
                .iter()
                .map(|f| {
                    format!(
                        "{{\"name\":\"{}\",\"offset\":{},\"type\":\"{}\"}}",
                        json_escape(&f.name),
                        f.slot * 8,
                        json_escape(&f.ty.display())
                    )
                })
                .collect();
            body.push_str(&fs.join(", "));
            body.push(']');
        }
        let _ = writeln!(
            m,
            "    {{\"name\":\"{}\",\"c_name\":\"{}\",\"size\":{},{}}}{}",
            json_escape(&a.label),
            a.c_name,
            a.slots * 8,
            body,
            comma
        );
    }
    let _ = writeln!(m, "  ],");
    let _ = writeln!(m, "  \"symbols\": [");
    for (i, d) in defs.iter().enumerate() {
        let comma = if i + 1 == defs.len() { "" } else { "," };
        let params = d
            .sig
            .params
            .iter()
            .map(|(n, t)| {
                format!(
                    "{{\"name\":\"{}\",\"type\":\"{}\"}}",
                    json_escape(n),
                    json_escape(&t.display())
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        // 只有聚合返回值走隐藏出参；WStr/String 是指针，按值返回。
        let ret_mode = if shapes.contains_key(&d.sig.ret.display()) {
            "sret"
        } else {
            "value"
        };
        let _ = writeln!(
            m,
            "    {{\"symbol\":\"{}\",\"function\":\"{}\",\"return\":\"{}\",\"return_mode\":\"{}\",\"params\":[{}]}}{}",
            d.sig.symbol,
            json_escape(&d.sig.name),
            json_escape(&d.sig.ret.display()),
            ret_mode,
            params,
            comma
        );
    }
    let _ = writeln!(m, "  ],");
    let _ = writeln!(m, "  \"imports\": [");
    for (i, im) in imports.iter().enumerate() {
        let comma = if i + 1 == imports.len() { "" } else { "," };
        let _ = writeln!(
            m,
            "    {{\"symbol\":\"{}\",\"source\":\"{}\"}}{}",
            json_escape(&im.symbol),
            json_escape(&im.source),
            comma
        );
    }
    let _ = writeln!(m, "  ],");
    let _ = writeln!(m, "  \"skipped\": [");
    for (i, n) in notes.iter().enumerate() {
        let comma = if i + 1 == notes.len() { "" } else { "," };
        let _ = writeln!(m, "    \"{}\"{}", json_escape(n), comma);
    }
    let _ = writeln!(m, "  ]");
    let _ = writeln!(m, "}}");
    m
}

fn json_escape(s: &str) -> String {
    s.chars()
        .flat_map(|c| match c {
            '"' => "\\\"".chars().collect::<Vec<_>>(),
            '\\' => "\\\\".chars().collect(),
            '\n' => "\\n".chars().collect(),
            '\r' => "\\r".chars().collect(),
            '\t' => "\\t".chars().collect(),
            c => vec![c],
        })
        .collect()
}

// ── 符号收集 ──────────────────────────────────────────────────────────────

fn decl_ref(d: &FnDecl) -> &FnDecl {
    d
}

fn collect_fns<'a>(items: &'a [Item], module: &str, out: &mut Vec<(String, &'a FnDecl)>) {
    for item in items {
        match item {
            Item::Fn(f) => out.push((canonical(module, f.owner.as_deref(), &f.name), f)),
            Item::Layer(l) => collect_fns(&l.items, module, out),
            Item::Impl(i) => {
                for f in &i.fns {
                    out.push((canonical(module, Some(&i.ty_name), &f.name), f));
                }
            }
            _ => {}
        }
    }
}

fn canonical(module: &str, owner: Option<&str>, name: &str) -> String {
    match owner {
        Some(t) => format!("{module}.{t}::{name}"),
        None => format!("{module}.{name}"),
    }
}

fn symbol_of(name: &str) -> String {
    let mut out = String::from("pnb_");
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    out
}

/// `async fn` 的任务入口符号：`pnb_x__Entry` → `pnb_x__Entry__start`。
fn start_symbol(sym: &str) -> String {
    format!("{sym}__start")
}

/// 找出“原生后端确实还降不了”的构造；返回第一个原因。
///
/// 这里只列**能力缺口**，不列实现细节：一旦某项在原生侧落地，就从这个函数里
/// 删掉对应分支，函数自然回到导出集合。
fn first_unsupported(w: &World, decl: &FnDecl) -> Option<String> {
    fn scan_block(w: &World, b: &Block) -> Option<String> {
        for s in &b.stmts {
            if let Some(r) = scan_stmt(w, s) {
                return Some(r);
            }
        }
        b.tail.as_deref().and_then(|t| scan_expr(w, t))
    }
    fn scan_stmt(w: &World, s: &Stmt) -> Option<String> {
        match s {
            Stmt::Let { value, .. } => value.as_ref().and_then(|v| scan_expr(w, v)),
            Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
                scan_expr(w, target).or_else(|| scan_expr(w, value))
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => scan_expr(w, e),
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                scan_expr(w, cond).or_else(|| scan_block(w, body))
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => init
                .as_deref()
                .and_then(|i| scan_stmt(w, i))
                .or_else(|| cond.as_ref().and_then(|c| scan_expr(w, c)))
                .or_else(|| step.as_deref().and_then(|s| scan_stmt(w, s)))
                .or_else(|| scan_block(w, body)),
            Stmt::Loop { body, .. } => scan_block(w, body),
            Stmt::Try {
                body,
                catch_block,
                finally,
                ..
            } => scan_block(w, body)
                .or_else(|| catch_block.as_ref().and_then(|b| scan_block(w, b)))
                .or_else(|| finally.as_ref().and_then(|b| scan_block(w, b))),
            _ => None,
        }
    }
    fn scan_expr(w: &World, e: &Expr) -> Option<String> {
        match &e.kind {
            ExprKind::Await(x) => scan_expr(w, x),
                    ExprKind::AwaitWithin { task, ms } => { scan_expr(w, task); scan_expr(w, ms) }
                    ExprKind::Cancel(x) => scan_expr(w, x),
            ExprKind::Interp(parts) => parts.iter().find_map(|p| match p {
                crate::ast::InterpPart::Expr(x) => scan_expr(w, x),
                _ => None,
            }),
            ExprKind::Call {
                callee,
                args,
                method: _,
            } => {
                scan_expr(w, callee).or_else(|| args.iter().find_map(|a| scan_expr(w, a)))
            }
            ExprKind::Field(x, _)
            | ExprKind::Unary { expr: x, .. }
            | ExprKind::Move(x)
            | ExprKind::Cast { expr: x, .. }
            | ExprKind::Try(x) => scan_expr(w, x),
            ExprKind::Binary { lhs, rhs, .. } => {
                scan_expr(w, lhs).or_else(|| scan_expr(w, rhs))
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => scan_expr(w, cond)
                .or_else(|| scan_block(w, then_blk))
                .or_else(|| else_blk.as_deref().and_then(|e| scan_expr(w, e))),
            ExprKind::Match { scrut, arms } => {
                scan_expr(w, scrut).or_else(|| arms.iter().find_map(|a| scan_expr(w, &a.body)))
            }
            ExprKind::Block(b) => scan_block(w, b),
            ExprKind::Guard(b) => scan_block(w, b),
            ExprKind::StructLit { fields, .. } => {
                fields.iter().find_map(|(_, v)| scan_expr(w, v))
            }
            _ => None,
        }
    }
    scan_block(w, &decl.body)
}

// ── 入口 ─────────────────────────────────────────────────────────────────

/// 生成阶段的总入口：把 `World` + 入口程序汇编成机器码与符号表。
///
/// 失败返回字符串而不是 panic：汇编器的输入来自用户代码（内联汇编、extern 声明），
/// 出错要能报成诊断。
pub fn generate(w: &World, entry: &Program) -> Result<NativeOutput, String> {
    let module = entry.module.clone();
    let mut raw: Vec<(String, &FnDecl)> = Vec::new();
    collect_fns(&entry.items, &module, &mut raw);

    let mut notes = Vec::new();
    let mut skipped = 0usize;
    let mut defs: Vec<FnDef> = Vec::new();
    for (canon, decl) in &raw {
        let Some(idx) = w.fns.iter().position(|f| f.name == *canon) else {
            continue;
        };
        let meta = &w.fns[idx];
        if meta.params.len() > MAX_ARGS {
            skipped += 1;
            notes.push(format!(
                "跳过 `{canon}`：参数超过 {MAX_ARGS} 个，超出当前原生栈参数区"
            ));
            continue;
        }
        if let Some(reason) = first_unsupported(w, decl) {
            skipped += 1;
            notes.push(format!("跳过 `{canon}`：{reason}"));
            continue;
        }
        let mut params = Vec::new();
        for p in &meta.params {
            params.push((p.name.clone(), p.ty.clone()));
        }
        defs.push(FnDef {
            decl: decl_ref(decl),
            sig: FnSig {
                idx: idx as u32,
                name: canon.clone(),
                symbol: symbol_of(canon),
                params,
                ret: meta.ret.clone(),
                is_async: meta.is_async,
            },
        });
    }

    // 类型布局：逐个函数单独解析，某个签名布局不了就只跳过它，不拖垮整份产物。
    let mut shapes: HashMap<String, AggShape> = HashMap::new();
    let mut kept: Vec<FnDef> = Vec::new();
    for d in defs {
        let mut roots: Vec<Ty> = vec![d.sig.ret.clone()];
        roots.extend(d.sig.params.iter().map(|(_, t)| t.clone()));
        match build_aggs(w, &roots) {
            Ok(m) => {
                for (k, v) in m {
                    shapes.entry(k).or_insert(v);
                }
                // 函数体里的临时聚合（`Option<int>`、`Result<(),E>` 等）也要有布局，
                // 布局不出来的单个类型只跳过它自己。
                for t in body_types(d.decl) {
                    if let Ok(m) = build_aggs(w, &[t]) {
                        for (k, v) in m {
                            shapes.entry(k).or_insert(v);
                        }
                    }
                }
                kept.push(d);
            }
            Err(e) => {
                skipped += 1;
                notes.push(format!("跳过 `{}`：{e}", d.sig.name));
            }
        }
    }
    let mut defs = kept;

    // 交叉引用收缩：调用了没被导出的函数时，调用方也导不出去（原生侧没有 VM，
    // 不存在“回落到解释器”的中间态）。反复剔除直到稳定。
    loop {
        let names: HashSet<String> = defs.iter().map(|d| d.sig.name.clone()).collect();
        let before = defs.len();
        let mut still = Vec::new();
        for d in defs {
            let missing = collect_called(d.decl)
                .into_iter()
                .map(|i| w.fns[i as usize].name.clone())
                .find(|n| !names.contains(n));
            match missing {
                Some(missing) => {
                    skipped += 1;
                    notes.push(format!(
                        "跳过 `{}`：调用 `{missing}`，而它没有被导出（原因见上）",
                        d.sig.name
                    ));
                }
                None => still.push(d),
            }
        }
        defs = still;
        if defs.len() == before {
            break;
        }
    }

    if defs.is_empty() {
        return Err(format!(
            "没有可导出的原生 ABI 函数。原生后端接受标量、字符串指针、聚合（struct/enum/Result/Option）\
及其字段，并支持 match / `?` / guard / try / impl 方法。\n{}",
            notes.join("\n")
        ));
    }

    defs.sort_by(|a, b| a.sig.symbol.cmp(&b.sig.symbol));
    let mut sigs = HashMap::new();
    for d in &defs {
        sigs.insert(d.sig.name.clone(), d.sig.clone());
    }
    // 临时块要能放下 `Option<T>`/`Result<T,E>` 的 tag 槽 + 载荷。
    let max_struct = shapes.values().map(|a| a.slots * 8).max().unwrap_or(8).max(8) + 8;

    let mut g = Gen {
        w,
        sigs: &sigs,
        shapes: &shapes,
        asm: String::new(),
        data: String::new(),
        label: 0,
        string_label: 0,
        max_args: defs.iter().map(|d| d.sig.params.len()).max().unwrap_or(0),
        loops: Vec::new(),
        imports: Vec::new(),
        externs: HashSet::new(),
        helpers: HashSet::new(),
        rt_used: HashSet::new(),
        com_used: HashSet::new(),
        try_ctx: Vec::new(),
        max_struct,
    };
    for d in &defs {
        g.emit_fn(d)?;
    }
    let mut externs: Vec<String> = g.externs.iter().cloned().collect();
    externs.sort();
    for e in &externs {
        let _ = writeln!(g.asm, "\nEXTERN {e}:PROC");
    }
    g.asm.push_str(&runtime_helpers(&g.helpers));
    g.asm.push_str("\nEND\n");
    let imports = g.imports.clone();
    let asm = format!(
        "; Penumbra native x64 backend (Microsoft x64 ABI)\n; generated by pnb build --backend native\noption casemap:none\n\n.data\n{}\n.code\n{}",
        g.data, g.asm
    );

    let mut header = make_header(&defs, &module, &shapes);
    if !imports.is_empty() {
        let _ = writeln!(header);
        let _ = writeln!(header, "// import symbols the host/import library must provide:");
        for i in &imports {
            let _ = writeln!(header, "//   EXTERN {}  <- {}", i.symbol, i.source);
        }
    }
    let manifest = make_manifest(&defs, &module, &entry.file, &notes, &imports, &shapes);
    let runtime_c = if g.rt_used.is_empty() {
        None
    } else {
        Some(include_str!("native_rt.c").to_string())
    };
    let com_c = if g.com_used.is_empty() {
        None
    } else {
        Some(include_str!("native_com.c").to_string())
    };
    Ok(NativeOutput {
        asm,
        header,
        manifest,
        runtime_c,
        com_c,
        exported: defs.len(),
        skipped,
        notes,
    })
}

/// 函数体里直接引用的本模块函数（按规范名）。
fn collect_called(decl: &FnDecl) -> Vec<u32> {
    fn walk_block(b: &Block, out: &mut Vec<u32>) {
        for s in &b.stmts {
            walk_stmt(s, out);
        }
        if let Some(t) = &b.tail {
            walk_expr(t, out);
        }
    }
    fn walk_stmt(s: &Stmt, out: &mut Vec<u32>) {
        match s {
            Stmt::Let { value: Some(v), .. } => walk_expr(v, out),
            Stmt::Let { value: None, .. } => {}
            Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
                walk_expr(target, out);
                walk_expr(value, out);
            }
            Stmt::Expr(e) | Stmt::Return(Some(e), _) => walk_expr(e, out),
            Stmt::While { cond, body, .. } | Stmt::DoWhile { cond, body, .. } => {
                walk_expr(cond, out);
                walk_block(body, out);
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init {
                    walk_stmt(i, out);
                }
                if let Some(c) = cond {
                    walk_expr(c, out);
                }
                if let Some(st) = step {
                    walk_stmt(st, out);
                }
                walk_block(body, out);
            }
            Stmt::Loop { body, .. } => walk_block(body, out),
            Stmt::Try {
                body,
                catch_block,
                finally,
                ..
            } => {
                walk_block(body, out);
                if let Some(b) = catch_block {
                    walk_block(b, out);
                }
                if let Some(b) = finally {
                    walk_block(b, out);
                }
            }
            _ => {}
        }
    }
    fn walk_expr(e: &Expr, out: &mut Vec<u32>) {
        if let ExprKind::Call { callee, args, .. } = &e.kind {
            if let Some(Resolved::Fn(idx)) = &callee.res {
                out.push(*idx);
            }
            walk_expr(callee, out);
            for a in args {
                walk_expr(a, out);
            }
        }
        match &e.kind {
            ExprKind::Field(x, _)
            | ExprKind::Unary { expr: x, .. }
            | ExprKind::Move(x)
            | ExprKind::Await(x)
            | ExprKind::Try(x)
            | ExprKind::Cast { expr: x, .. } => walk_expr(x, out),
            ExprKind::Binary { lhs, rhs, .. } => {
                walk_expr(lhs, out);
                walk_expr(rhs, out);
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                walk_expr(cond, out);
                walk_block(then_blk, out);
                if let Some(e2) = else_blk {
                    walk_expr(e2, out);
                }
            }
            ExprKind::Match { scrut, arms } => {
                walk_expr(scrut, out);
                for a in arms {
                    walk_expr(&a.body, out);
                }
            }
            ExprKind::Block(b) => walk_block(b, out),
            ExprKind::Guard(b) => walk_block(b, out),
            ExprKind::StructLit { fields, .. } => {
                for (_, v) in fields {
                    walk_expr(v, out);
                }
            }
            ExprKind::Interp(parts) => {
                for p in parts {
                    if let crate::ast::InterpPart::Expr(x) = p {
                        walk_expr(x, out);
                    }
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk_block(&decl.body, &mut out);
    out
}

/// `.asm` 里自带的极小运行时例程（不依赖堆，只做字节/字符串比较）。
fn runtime_helpers(used: &HashSet<&'static str>) -> String {
    let mut s = String::new();
    if used.contains("cstr_eq") {
        let _ = write!(
            s,
            "\n; 运行时辅助：UTF-8 字符串内容比较（rcx, rdx -> eax=0/1）\n\
             pnb_rt_cstr_eq PROC\n\
             \x20   xor r8d, r8d\n\
             pnb_rt_cstr_eq_loop:\n\
             \x20   mov al, byte ptr [rcx+r8]\n\
             \x20   mov r9b, byte ptr [rdx+r8]\n\
             \x20   cmp al, r9b\n\
             \x20   jne pnb_rt_cstr_eq_no\n\
             \x20   test al, al\n\
             \x20   jz pnb_rt_cstr_eq_yes\n\
             \x20   inc r8\n\
             \x20   jmp pnb_rt_cstr_eq_loop\n\
             pnb_rt_cstr_eq_yes:\n\
             \x20   mov eax, 1\n\
             \x20   ret\n\
             pnb_rt_cstr_eq_no:\n\
             \x20   xor eax, eax\n\
             \x20   ret\n\
             pnb_rt_cstr_eq ENDP\n"
        );
    }
    s
}
