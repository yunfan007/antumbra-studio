//! 句柄角色的编译期推断（规范 5.2 / 17.12）。
//!
//! 源码只写 `handle<T>`：程序员不选“关闭 / 计数 / 固定地址 / 根令牌”。角色由编译器
//! 按**值的来源**与**值往哪去**定：
//!
//! * 来源：投影（`.pnbi`）与内建函数已经声明了返回 `Retained<T>` / `handle<T>`，
//!   调用点沿用来源角色，这一步在 `sema_check` 里完成，不需要本模块。
//! * 去向：一个按来源应当是“作用域关闭”的句柄，只要它离开本帧——被结构体/枚举字面量
//!   收进字段、塞进 `List` / `Dictionary`、赋给已有对象的字段、或者作为返回值交出去——
//!   就提升为拥有型（引用计数，随宿主一起释放）。本模块做这件事。
//!
//! 提升是保守方向：宁可多一次计数，不可提前关闭。没有逃逸证据的句柄保持作用域关闭，
//! 这是规范 5.4 的唯一隐式清理点。

use crate::ast::*;
use crate::ty::Ty;
use std::collections::{HashMap, HashSet};

/// 一次提升的记录，给 `pnb build --explain-handles` 与构建日志用。
#[derive(Debug, Clone)]
pub struct Promotion {
    pub file: String,
    pub fn_name: String,
    pub var: String,
    pub line: u32,
    /// 触发提升的原因（可读文本）。
    pub reason: &'static str,
}

struct Scope {
    /// 槽位 → (变量名, 行号)；只有源码里写成 `handle<T>` 的局部才进来。
    candidates: HashMap<u32, (String, u32)>,
    /// 已判定为拥有型的槽位。
    owned: HashSet<u32>,
    /// 流向边：`src` 的值被交给 `dst`（`let dst = move src` / `dst = src`）。
    flows: Vec<(u32, u32)>,
    /// 槽位 → 提升原因。
    reasons: HashMap<u32, &'static str>,
}

impl Scope {
    fn mark(&mut self, slot: u32, reason: &'static str) {
        if self.candidates.contains_key(&slot) && self.owned.insert(slot) {
            self.reasons.insert(slot, reason);
        }
    }

    fn fixpoint(&mut self) {
        loop {
            let mut changed = false;
            for (src, dst) in self.flows.clone() {
                if self.owned.contains(&dst) && self.candidates.contains_key(&src)
                    && self.owned.insert(src) {
                        self.reasons.entry(src).or_insert("被交给拥有型变量");
                        changed = true;
                    }
            }
            if !changed {
                break;
            }
        }
    }
}

/// 表达式里“被当作值读出来”的局部槽位。穿透 `move` / `?` / `as`。
fn read_slots(e: &Expr, out: &mut Vec<u32>) {
    match &e.kind {
        ExprKind::Move(inner) | ExprKind::Try(inner) | ExprKind::Clone(inner) => read_slots(inner, out),
        ExprKind::Cast { expr, .. } => read_slots(expr, out),
        ExprKind::Path(_) => {
            if let Some(Resolved::Local(s)) = &e.res {
                out.push(*s);
            }
        }
        _ => {
            for child in children(e) {
                read_slots(child, out);
            }
        }
    }
}

/// 子表达式列表（不含块，块单独走 `scan_block`）。
fn children(e: &Expr) -> Vec<&Expr> {
    match &e.kind {
        ExprKind::Call { callee, args, .. } => {
            let mut v: Vec<&Expr> = vec![callee];
            v.extend(args.iter());
            v
        }
        ExprKind::Field(b, _) => vec![b],
        ExprKind::StructLit { fields, .. } => fields.iter().map(|(_, e)| e).collect(),
        ExprKind::Unary { expr, .. } => vec![expr],
        ExprKind::Binary { lhs, rhs, .. } => vec![lhs, rhs],
        ExprKind::If { cond, .. } => vec![cond],
        ExprKind::Match { scrut, .. } => vec![scrut],
        ExprKind::Try(inner)
        | ExprKind::Move(inner)
        | ExprKind::Clone(inner)
        | ExprKind::Await(inner)
        | ExprKind::Cast { expr: inner, .. } => vec![inner],
        _ => Vec::new(),
    }
}

/// 走一遍表达式，按上下文判定逃逸。
fn scan_expr(e: &Expr, scope: &mut Scope) {
    match &e.kind {
        // 结构体/枚举字面量：字段里的句柄被宿主收下，随宿主一起活。
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields {
                let mut slots = Vec::new();
                read_slots(v, &mut slots);
                for s in slots {
                    scope.mark(s, "被聚合字面量收进字段");
                }
                scan_expr(v, scope);
            }
        }
        ExprKind::Call {
            callee,
            args,
            method,
        } => {
            // 容器插入：值从此归容器所有。
            if *method {
                if let ExprKind::Path(segs) = &callee.kind {
                    if let Some(name) = segs.last() {
                        if matches!(
                            name.as_str(),
                            "add" | "Add" | "push" | "Push" | "insert" | "Insert" | "set"
                        ) {
                            for a in args {
                                let mut slots = Vec::new();
                                read_slots(a, &mut slots);
                                for s in slots {
                                    scope.mark(s, "被存进容器");
                                }
                            }
                        }
                    }
                }
            }
            scan_expr(callee, scope);
            for a in args {
                scan_expr(a, scope);
            }
        }
        ExprKind::If {
            cond,
            then_blk,
            else_blk,
        } => {
            scan_expr(cond, scope);
            scan_block(then_blk, scope);
            if let Some(e) = else_blk {
                scan_expr(e, scope);
            }
        }
        ExprKind::Match { scrut, arms } => {
            scan_expr(scrut, scope);
            for a in arms {
                scan_expr(&a.body, scope);
            }
        }
        ExprKind::Block(b) | ExprKind::Guard(b) => scan_block(b, scope),
        _ => {
            for child in children(e) {
                scan_expr(child, scope);
            }
        }
    }
}

fn scan_stmt(s: &Stmt, scope: &mut Scope) {
    match s {
        Stmt::Let {
            slot,
            ty,
            value,
            line,
            ..
        } => {
            if let Some(Ty::Named(n, _)) = ty {
                if n == "handle" {
                    scope
                        .candidates
                        .entry(*slot)
                        .or_insert((String::new(), *line));
                }
            }
            if let Some(v) = value {
                let mut slots = Vec::new();
                read_slots(v, &mut slots);
                for src in slots {
                    scope.flows.push((src, *slot));
                }
                scan_expr(v, scope);
            }
        }
        Stmt::Assign { target, value, .. } => {
            match &target.kind {
                // 赋给已有对象的字段：值随对象活到对象析构。
                ExprKind::Field(base, _) => {
                    let mut slots = Vec::new();
                    read_slots(value, &mut slots);
                    for st in slots {
                        scope.mark(st, "被写进对象字段");
                    }
                    scan_expr(value, scope);
                    scan_expr(base, scope);
                }
                ExprKind::Path(_) => {
                    if let Some(Resolved::Local(dst)) = &target.res {
                        let mut slots = Vec::new();
                        read_slots(value, &mut slots);
                        for src in slots {
                            scope.flows.push((src, *dst));
                        }
                    }
                    scan_expr(value, scope);
                }
                _ => {
                    scan_expr(value, scope);
                    scan_expr(target, scope);
                }
            }
        }
        Stmt::AssignOp { target, value, .. } => {
            scan_expr(value, scope);
            scan_expr(target, scope);
        }
        Stmt::Expr(e) => scan_expr(e, scope),
        // Unsafe 块内部同样是代码，句柄逃逸与流动照常统计。
        Stmt::Unsafe { body, .. } => scan_block(body, scope),
        Stmt::While { cond, body, .. } => {
            scan_expr(cond, scope);
            scan_block(body, scope);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
            ..
        } => {
            if let Some(i) = init {
                scan_stmt(i, scope);
            }
            if let Some(c) = cond {
                scan_expr(c, scope);
            }
            if let Some(st) = step {
                scan_stmt(st, scope);
            }
            scan_block(body, scope);
        }
        Stmt::DoWhile { body, cond, .. } => {
            scan_block(body, scope);
            scan_expr(cond, scope);
        }
        Stmt::Loop { body, .. } => scan_block(body, scope),
        Stmt::Return(v, _) => {
            if let Some(e) = v {
                let mut slots = Vec::new();
                read_slots(e, &mut slots);
                for s in slots {
                    scope.mark(s, "作为返回值离开本帧");
                }
                scan_expr(e, scope);
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) => {}
        Stmt::Try {
            body,
            catch_block,
            finally,
            ..
        } => {
            scan_block(body, scope);
            if let Some(c) = catch_block {
                scan_block(c, scope);
            }
            if let Some(f) = finally {
                scan_block(f, scope);
            }
        }
    }
}

fn scan_block(b: &Block, scope: &mut Scope) {
    for s in &b.stmts {
        scan_stmt(s, scope);
    }
    if let Some(t) = &b.tail {
        scan_expr(t, scope);
    }
}

fn rewrite_block(b: &mut Block, scope: &Scope) {
    for s in &mut b.stmts {
        rewrite_stmt(s, scope);
    }
    // tail 表达式里不再有声明，无需改类型。
}

fn rewrite_stmt(s: &mut Stmt, scope: &Scope) {
    match s {
        Stmt::Let { slot, ty, .. } => {
            if scope.owned.contains(slot) {
                if let Some(Ty::Named(n, args)) = ty {
                    if n == "handle" {
                        let args = args.clone();
                        *ty = Some(Ty::Named("Retained".into(), args));
                    }
                }
            }
        }
        Stmt::While { body, .. } | Stmt::Loop { body, .. } => rewrite_block(body, scope),
        Stmt::DoWhile { body, .. } => rewrite_block(body, scope),
        Stmt::For {
            init,
            body,
            step,
            ..
        } => {
            if let Some(i) = init {
                rewrite_stmt(i, scope);
            }
            if let Some(st) = step {
                rewrite_stmt(st, scope);
            }
            rewrite_block(body, scope);
        }
        Stmt::Try {
            body,
            catch_block,
            finally,
            ..
        } => {
            rewrite_block(body, scope);
            if let Some(c) = catch_block {
                rewrite_block(c, scope);
            }
            if let Some(f) = finally {
                rewrite_block(f, scope);
            }
        }
        _ => {}
    }
}

fn infer_fn(file: &str, name: &str, params: &[Param], body: &mut Block, out: &mut Vec<Promotion>) {
    if body.stmts.is_empty() && body.tail.is_none() {
        return;
    }
    let mut scope = Scope {
        candidates: HashMap::new(),
        owned: HashSet::new(),
        flows: Vec::new(),
        reasons: HashMap::new(),
    };
    scan_block(body, &mut scope);
    scope.fixpoint();
    if scope.owned.is_empty() {
        return;
    }
    // 变量名回填：扫描时还没有名字（声明顺序无所谓），这里补上。
    for st in &body.stmts {
        if let Stmt::Let {
            name, slot, line, ..
        } = st
        {
            if let Some(entry) = scope.candidates.get_mut(slot) {
                entry.0 = name.clone();
                entry.1 = *line;
            }
        }
    }
    for slot in scope.owned.iter() {
        if let Some((var, line)) = scope.candidates.get(slot) {
            out.push(Promotion {
                file: file.to_string(),
                fn_name: name.to_string(),
                var: var.clone(),
                line: *line,
                reason: scope.reasons.get(slot).copied().unwrap_or("逃逸"),
            });
        }
    }
    let _ = params;
    rewrite_block(body, &scope);
}

/// 对整个模块做一次推断，返回所有提升记录。
pub fn infer_program(p: &mut Program) -> Vec<Promotion> {
    let mut out = Vec::new();
    let file = p.file.clone();
    for item in &mut p.items {
        match item {
            Item::Fn(f) => {
                let name = f.name.clone();
                let params = f.params.clone();
                infer_fn(&file, &name, &params, &mut f.body, &mut out);
            }
            Item::Impl(im) => {
                for f in &mut im.fns {
                    let name = format!("{}::{}", im.ty_name, f.name);
                    let params = f.params.clone();
                    infer_fn(&file, &name, &params, &mut f.body, &mut out);
                }
            }
            Item::Layer(l) => {
                for it in &mut l.items {
                    match it {
                        Item::Fn(f) => {
                            let name = format!("{}.{}", l.name, f.name);
                            let params = f.params.clone();
                            infer_fn(&file, &name, &params, &mut f.body, &mut out);
                        }
                        Item::Impl(im) => {
                            for f in &mut im.fns {
                                let name = format!("{}::{}", im.ty_name, f.name);
                                let params = f.params.clone();
                                infer_fn(&file, &name, &params, &mut f.body, &mut out);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}
