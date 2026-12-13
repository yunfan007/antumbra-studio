//! 代码生成：AST（已带解析结果）→ 字节码。
//!
//! 原则：
//! * 只依据 `Resolved` 出指令，不再查名字；
//! * 每个局部变量一个槽位，表达式在操作数栈上求值；
//! * 线性句柄的清理点显式生成（`close.slot`），不依赖隐式析构；
//! * guard 生成为“入口登记 → 捕获处理程序”的结构，故障值以对象形式传递。

use std::collections::HashMap;

use crate::ast::*;
use crate::bytecode::{BinOp, BuiltinOp, Instr, ProjInfo, TypeInfo, UnOp};
use crate::sema::{Class, TypeKind, World};
use crate::ty::{Prim, Ty};

#[derive(Clone)]
/// 一个函数编译后的字节码：签名 + 局部槽数 + 指令序列。
pub struct FuncCode {
    /// World 里的函数索引（字节码 `call` 用的就是这个）。
    pub index: u32,
    pub name: String,
    pub module: String,
    pub locals: u32,
    pub ret: Ty,
    pub code: Vec<Instr>,
}

/// 一个模块的编译产物：函数表 + 两张常量池 + 编译器自身的不变量故障。
pub struct ModuleCode {
    pub module: String,
    pub funcs: Vec<FuncCode>,
    pub wstrs: Vec<Vec<u16>>,
    pub strs: Vec<String>,
    /// 生成本模块时撞到的**编译器自身**不变量破坏（不是用户代码错）。
    /// 以前这里直接 `panic!`，等于把"编译器有 bug"报成"程序崩了"；
    /// 现在记下来交给上游报 `PN-E900`，用户至少能看见是哪段代码触发的。
    pub faults: Vec<String>,
}

/// `uint` 的位模式与 `int` 相同；只有比较、除法、取余与右移需要无符号解释。
/// 其余运算（加减乘、位运算、左移）在补码下与有符号版本逐位一致。
fn unsigned_binop(b: BinOp, ty: Option<&Ty>) -> BinOp {
    if !matches!(ty, Some(Ty::Prim(crate::ty::Prim::U64))) {
        return b;
    }
    match b {
        BinOp::Div => BinOp::DivU,
        BinOp::Rem => BinOp::RemU,
        BinOp::Shr => BinOp::ShrU,
        BinOp::Lt => BinOp::LtU,
        BinOp::Le => BinOp::LeU,
        BinOp::Gt => BinOp::GtU,
        BinOp::Ge => BinOp::GeU,
        other => other,
    }
}

struct Gen<'a> {
    w: &'a World,
    code: Vec<Instr>,
    wstrs: Vec<Vec<u16>>,
    strs: Vec<String>,
    /// 槽位静态类型：句柄清理点需要它来决定该不该 close。
    slot_ty: HashMap<u32, Ty>,
    /// 函数内出现过的最大槽位。
    max_slot: u32,
    /// 临时槽位计数（match、scratch）。
    scratch: Vec<u32>,
    /// 正在展开的循环：break 目标补丁表。
    loops: Vec<Vec<usize>>,
    /// continue 目标补丁表：for 的步进、do-while 的条件只有在循环体之后才知道地址。
    continue_jumps: Vec<Vec<usize>>,
    /// 函数的声明槽位数（来自 sema）。
    base_locals: u32,
    /// 正在展开的 try 语句：catch 槽位与该区域内 `?` 的补丁点。
    try_ctx: Vec<TryCtx>,
    /// 编译期类型强引用图结果：`true` 的类型分配时写 `new.escrow`。
    cycle_flags: Vec<bool>,
    /// 编译器自身不变量被破坏时的说明（见 `ModuleCode::faults`）。
    faults: Vec<String>,
}

struct TryCtx {
    slot: u32,
    jumps: Vec<usize>,
}

fn collect_fns<'x>(items: &'x [Item], out: &mut Vec<&'x FnDecl>) {
    for it in items {
        match it {
            Item::Fn(f) => out.push(f),
            Item::Layer(l) => collect_fns(&l.items, out),
            Item::Impl(im) => {
                for f in &im.fns {
                    out.push(f);
                }
            }
            _ => {}
        }
    }
}

fn collect_deinits<'x>(items: &'x [Item], out: &mut Vec<&'x StructDecl>) {
    for it in items {
        match it {
            Item::Struct(s) if s.deinit.is_some() => out.push(s),
            Item::Layer(l) => collect_deinits(&l.items, out),
            _ => {}
        }
    }
}

/// 编译一个模块：先给每个函数分配槽位，再逐函数生成指令。
///
/// 函数下标在进入本函数前就已经定好（`World::fns` 的顺序），
/// 所以生成期的 `call` 可以直接写死目标下标，不需要回填。
pub fn gen_module(w: &World, mod_idx: usize, prog: &Program) -> ModuleCode {
    let mut funcs = Vec::new();
    let mut wstrs = Vec::new();
    let mut strs = Vec::new();
    let mut faults: Vec<String> = Vec::new();
    let mut flist: Vec<&FnDecl> = Vec::new();
    collect_fns(&prog.items, &mut flist);
    for f in flist {
        {
            let key = match &f.owner {
                Some(owner) => format!("{}::{}", owner, f.name),
                None => f.name.clone(),
            };
            let fi = w.modules[mod_idx].fns.get(&key).copied();
            let meta = fi.map(|i| w.fns[i as usize].clone());
            let (locals, ret, name) = match &meta {
                Some(m) => (m.locals, m.ret.clone(), m.short.clone()),
                None => (0, f.ret.clone(), f.name.clone()),
            };
            let mut g = Gen {
                w,
                code: Vec::new(),
                wstrs: Vec::new(),
                strs: Vec::new(),
                slot_ty: HashMap::new(),
                max_slot: locals.saturating_sub(1),
                scratch: Vec::new(),
                loops: Vec::new(),
                continue_jumps: Vec::new(),
                base_locals: locals,
            try_ctx: Vec::new(),
            cycle_flags: crate::link::type_cycle_flags(w),
            faults: Vec::new(),
            };
            // 参数槽位：sema 约定参数占 0..n；类型取已解析的 FnMeta，
            // 否则短名 Tracked 会被 needs_drop 当成未知类型。
            match &meta {
                Some(m) => {
                    for (i, p) in m.params.iter().enumerate() {
                        g.slot_ty.insert(i as u32, p.ty.clone());
                    }
                }
                None => {
                    for (i, p) in f.params.iter().enumerate() {
                        g.slot_ty.insert(i as u32, p.ty.clone());
                    }
                }
            }
            g.gen_block(&f.body, true);
            let tail_slot = f.body.tail.as_ref().and_then(|e| Gen::return_slot(e));
            g.drop_live_values(tail_slot);
            // 函数出口统一关一次：已显式 close 过的句柄在 VM 里是幂等的。
            g.close_live_handles(tail_slot);
            g.emit(Instr::Ret);
            let mut code = std::mem::take(&mut g.code);
            // 常量池跨函数共用：把本函数的下标抬到模块池当前的基址上。
            let wbase = wstrs.len() as u32;
            let sbase = strs.len() as u32;
            for ins in code.iter_mut() {
                match ins {
                    Instr::ConstWStr(i) => *i += wbase,
                    Instr::ConstStr(i) => *i += sbase,
                    _ => {}
                }
            }
            let end_slot = g.max_slot + 1;
            wstrs.append(&mut g.wstrs);
            strs.append(&mut g.strs);
            faults.append(&mut g.faults);
            funcs.push(FuncCode {
                index: fi.unwrap_or(u32::MAX),
                name,
                module: w.modules[mod_idx].name.clone(),
                locals: end_slot.max(g.base_locals),
                ret,
                code,
            });
        }
    }
    // 用户 deinit 不是普通 Item::Fn，但它在 sema 里已经拿到函数索引；这里按同一套
    // 字节码生成，确保 VM 能真正调用它。
    let mut dlist: Vec<&StructDecl> = Vec::new();
    collect_deinits(&prog.items, &mut dlist);
    for s in dlist {
        let mod_name = &w.modules[mod_idx].name;
        let tyidx = match w
            .types
            .iter()
            .position(|t| t.short == s.name && &t.module == mod_name)
        {
            Some(i) => i as u32,
            None => continue,
        };
        let fnidx = match w.types[tyidx as usize].deinit {
            Some(f) => f,
            None => continue,
        };
        let meta = w.fns[fnidx as usize].clone();
        let body = match s.deinit.as_ref() {
            Some(b) => b,
            None => continue,
        };
        let mut g = Gen {
            w,
            code: Vec::new(),
            wstrs: Vec::new(),
            strs: Vec::new(),
            slot_ty: HashMap::new(),
            max_slot: meta.locals.saturating_sub(1),
            scratch: Vec::new(),
            loops: Vec::new(),
            continue_jumps: Vec::new(),
            base_locals: meta.locals,
            try_ctx: Vec::new(),
            cycle_flags: crate::link::type_cycle_flags(w),
            faults: Vec::new(),
        };
        if let Some(p) = meta.params.first() {
            g.slot_ty.insert(0, p.ty.clone());
        }
        g.gen_block(body, true);
        g.drop_live_values(None);
        g.close_live_handles(None);
        g.emit(Instr::Ret);
        let mut code = std::mem::take(&mut g.code);
        let wbase = wstrs.len() as u32;
        let sbase = strs.len() as u32;
        for ins in code.iter_mut() {
            match ins {
                Instr::ConstWStr(i) => *i += wbase,
                Instr::ConstStr(i) => *i += sbase,
                _ => {}
            }
        }
        let end_slot = g.max_slot + 1;
        wstrs.append(&mut g.wstrs);
        strs.append(&mut g.strs);
        faults.append(&mut g.faults);
        funcs.push(FuncCode {
            index: fnidx,
            name: format!("{}::deinit", s.name),
            module: w.modules[mod_idx].name.clone(),
            locals: end_slot.max(g.base_locals),
            ret: Ty::Unit,
            code,
        });
    }
    ModuleCode {
        module: w.modules[mod_idx].name.clone(),
        funcs,
        wstrs,
        strs,
        faults,
    }
}

impl<'a> Gen<'a> {
    fn emit(&mut self, i: Instr) -> usize {
        self.code.push(i);
        self.code.len() - 1
    }

    fn here(&self) -> u32 {
        self.code.len() as u32
    }

    /// 4.6：窄整数（int8/16/32、uint8/16/32）在赋值、传参、返回处按声明宽度回绕。
    /// 规范写的是"中间过程用宽的形式算完再收敛"——所以只在落点补一条同类型 Cast，
    /// 让 `truncate_int` 按声明宽度截一次；`int`/`uint` 是 64 位，不发指令。
    fn emit_narrow(&mut self, ty: &Ty) {
        let Some(p) = prim_of(ty) else { return };
        let code = prim_code(p);
        if matches!(code, 2 | 3 | 4 | 6 | 7 | 8) {
            self.emit(Instr::Cast(3 + code * 16 + code));
        }
    }

    fn patch_to_here(&mut self, at: usize) {
        let target = self.here();
        self.patch_to(at, target);
    }

    /// 补丁点的前提是"这条指令确实是跳转"。以前不满足就 `panic!`，
    /// 用户看到的是"编译器崩了"；现在记成故障，交给 `PN-E900` 报出来。
    fn patch_to(&mut self, at: usize, target: u32) {
        let Some(ins) = self.code.get_mut(at) else {
            self.faults
                .push(format!("补丁点 {at} 越界（指令总数 {}）", self.code.len()));
            return;
        };
        match ins {
            Instr::Jmp(t) | Instr::Jz(t) | Instr::Jnz(t) | Instr::GuardBegin(t) => *t = target,
            other => {
                let op = other.opcode();
                self.faults.push(format!(
                    "补丁点 {at} 是 0x{op:02X}，不是跳转指令（目标 {target}）"
                ));
            }
        }
    }

    fn alloc_scratch(&mut self) -> u32 {
        let s = self.max_slot + 1;
        self.max_slot = s;
        self.scratch.push(s);
        s
    }

    fn free_scratch(&mut self) {
        self.scratch.pop();
    }

    fn wstr_const(&mut self, s: &[u16]) -> u32 {
        if let Some(i) = self.wstrs.iter().position(|x| x == s) {
            return i as u32;
        }
        self.wstrs.push(s.to_vec());
        (self.wstrs.len() - 1) as u32
    }

    fn str_const(&mut self, s: &str) -> u32 {
        if let Some(i) = self.strs.iter().position(|x| x == s) {
            return i as u32;
        }
        self.strs.push(s.to_string());
        (self.strs.len() - 1) as u32
    }

    fn type_index(&self, short: &str) -> Option<u32> {
        if let Some(i) = self.w.type_by_name.get(short) {
            return Some(*i);
        }
        // 规范名 `mod.Type` 与短名混用，线性查找兜底。
        self.w
            .types
            .iter()
            .position(|t| t.short == short)
            .map(|i| i as u32)
    }

    fn tid_of(&self, t: &Ty) -> Option<u32> {
        match t {
            Ty::Named(n, _) => self.type_index(n),
            _ => None,
        }
    }

    fn is_closable_handle(&self, t: &Ty) -> bool {
        matches!(self.w.class(t), Class::Handle { closable: true, .. })
    }

    /// 返回表达式若是简单局部（含 move/try 包裹），返回它的槽位；
    /// 出口清理必须跳过这个槽位，否则会把正在返回的句柄/拥有型值提前关闭/析构。
    fn return_slot(e: &Expr) -> Option<u32> {
        match &e.kind {
            ExprKind::Path(_) => match &e.res {
                Some(Resolved::Local(s)) => Some(*s),
                _ => None,
            },
            ExprKind::Move(inner) | ExprKind::Try(inner) => Self::return_slot(inner),
            ExprKind::Cast { expr, .. } => Self::return_slot(expr),
            _ => None,
        }
    }

    /// 返回时关闭所有仍活着的可关闭句柄。线性语义下这是唯一“隐式”清理点：
    /// 规范 5.4 允许作用域归零即关闭，VM 侧对已关闭句柄是幂等的。
    fn close_live_handles(&mut self, skip: Option<u32>) {
        // 句柄退出清理分两路：有关闭器的走 CloseSlot；没有关闭器的（COM 接口这类
        // 引用计数族，release: refcount）只能按引用计数放手，走 DropSlotTrusted，
        // 否则作用域出口既不关闭也不减计数，等于泄漏。
        let mut slots: Vec<(u32, bool)> = self
            .slot_ty
            .iter()
            .filter(|(s, t)| {
                matches!(self.w.class(t), Class::Handle { .. }) && Some(**s) != skip
            })
            .map(|(s, t)| (*s, self.is_closable_handle(t)))
            .collect();
        slots.sort();
        for (s, closable) in slots {
            if closable {
                self.emit(Instr::CloseSlot(s));
            } else {
                self.emit(Instr::DropSlotTrusted(s));
            }
        }
    }

    /// 槽位里会不会压着一个堆对象。这类值即便没有 deinit（纯字段的普通结构体、
    /// 枚举、容器）也必须归还槽位；只按 needs_drop 判断会让它们每次覆盖都漏一个
    /// ——实测 100 轮循环留下 103 个存活对象，而它们既不跑 deinit 也不占用任何语言可见资源，
    /// 只有 VM 的堆槽账能看见。
    fn occupies_heap(&self, t: &Ty) -> bool {
        match self.w.class(t) {
            Class::Obj(_) | Class::Enum(_) | Class::List(_) | Class::Dict(..) => true,
            _ => self.w.needs_drop(t),
        }
    }

    /// 有 deinit / Retained / Pinned / Root 的局部值在函数出口释放。
    /// 只跳过正在返回的那个槽位，其余局部照常析构。
    fn drop_live_values(&mut self, skip: Option<u32>) {
        let mut slots: Vec<u32> = self
            .slot_ty
            .iter()
            .filter(|(s, t)| self.occupies_heap(t) && Some(**s) != skip)
            .map(|(s, _)| *s)
            .collect();
        slots.sort();
        for s in slots {
            let t = self.slot_ty.get(&s).cloned();
            let trusted = t.as_ref().map(|t| self.w.is_linear(t)).unwrap_or(false);
            if trusted {
                self.emit(Instr::DropSlotTrusted(s));
            } else {
                self.emit(Instr::DropSlot(s));
            }
        }
    }

    fn gen_block(&mut self, b: &Block, want_value: bool) {
        for s in &b.stmts {
            self.gen_stmt(s);
        }
        match &b.tail {
            Some(e) => self.gen_expr(e),
            None => {
                if want_value {
                    self.emit(Instr::ConstUnit);
                }
            }
        }
    }

    fn stmt_line(s: &Stmt) -> Option<u32> {
        match s {
            Stmt::Let { line, .. }
            | Stmt::Assign { line, .. }
            | Stmt::AssignOp { line, .. }
            | Stmt::While { line, .. }
            | Stmt::For { line, .. }
            | Stmt::DoWhile { line, .. }
            | Stmt::Loop { line, .. }
            | Stmt::Return(_, line)
            | Stmt::Break(line)
            | Stmt::Continue(line) => Some(*line),
            Stmt::Expr(e) => Some(e.line),
            Stmt::Try { line, .. } | Stmt::Unsafe { line, .. } => Some(*line),
        }
    }

    fn gen_stmt(&mut self, s: &Stmt) {
        if let Some(line) = Self::stmt_line(s) {
            self.emit(Instr::Line(line));
        }
        match s {
            Stmt::Let {
                value,
                slot,
                ty,
                ..
            } => {
                // 循环体里的声明每轮都会重跑，但槽位号是静态分配的、只有一份：
                // 上一轮存进去的对象还压在槽里，直接 Store 覆盖就把它整根丢掉，
                // 既不跑 deinit 也不还槽位（长循环里就是无界泄漏，实测 2000 轮留下 2006 个存活对象）。
                // 因此声明在循环内时，先释放槽位旧值再求值。空槽位是 Unit，Drop/Close 对它是空操作。
                if !self.loops.is_empty() {
                    let decl_ty = value
                        .as_ref()
                        .and_then(|e| e.ty.clone())
                        .or_else(|| ty.clone());
                    if let Some(t) = decl_ty {
                        if self.is_closable_handle(&t) {
                            self.emit(Instr::CloseSlot(*slot));
                        } else if self.occupies_heap(&t) {
                            if self.w.is_linear(&t) {
                                self.emit(Instr::DropSlotTrusted(*slot));
                            } else {
                                self.emit(Instr::DropSlot(*slot));
                            }
                        }
                    }
                }
                let vty = match value {
                    Some(e) => {
                        self.gen_expr(e);
                        e.ty.clone()
                    }
                    None => {
                        self.emit(Instr::ConstUnit);
                        ty.clone()
                    }
                };
                if let Some(t) = vty.or_else(|| ty.clone()) {
                    self.slot_ty.insert(*slot, t);
                }
                if let Some(t) = ty {
                    self.emit_narrow(t);
                }
                if *slot > self.max_slot {
                    self.max_slot = *slot;
                }
                self.emit(Instr::Store(*slot));
                // `Store` 会把值留在栈上；let 只声明局部，不产出值，
                // 这里必须弹掉，否则每次声明都在栈上留一份残值。
                self.emit(Instr::Pop);
            }
            Stmt::Assign { target, value, .. } => match &target.kind {
                ExprKind::Path(_) => {
                    if let Some(Resolved::Local(slot)) = &target.res {
                        let s = *slot;
                        self.gen_expr(value);
                        // C# 式重新赋值也要先释放目标槽位的旧所有权；
                        // 否则 h = move other 会泄漏 h 原来持有的句柄。
                        if let Some(t) = self.slot_ty.get(&s).cloned() {
                            if self.is_closable_handle(&t) {
                                self.emit(Instr::CloseSlot(s));
                            } else if self.occupies_heap(&t) {
                                if self.w.is_linear(&t) {
                                    self.emit(Instr::DropSlotTrusted(s));
                                } else {
                                    self.emit(Instr::DropSlot(s));
                                }
                            }
                        }
                        if let Some(t) = self.slot_ty.get(&s).cloned() {
                            self.emit_narrow(&t);
                        }
                        self.emit(Instr::Store(s));
                        self.emit(Instr::Pop);
                        return;
                    }
                    self.gen_expr(value);
                    self.emit(Instr::Pop);
                }
                ExprKind::Field(obj, _) => {
                    let idx = match &target.res {
                        Some(Resolved::Field(i)) => *i,
                        _ => 0,
                    };
                    self.gen_expr(obj);
                    self.gen_expr(value);
                    if let Some(t) = &target.ty {
                        self.emit_narrow(t);
                    }
                    self.emit(Instr::SetField(idx));
                }
                _ => {
                    self.gen_expr(value);
                    self.emit(Instr::Pop);
                }
            },
            Stmt::AssignOp {
                target, op, value, ..
            } => match &target.kind {
                ExprKind::Path(_) => {
                    if let Some(Resolved::Local(slot)) = &target.res {
                        let s = *slot;
                        // 字符串 `+=` 走槽位追加：codegen 不先 load（load 会给对象
                        // 打别名标记，逼出一次整串拷贝），而是由运行器把槽里的值取走、
                        // 独占就原地 extend。循环里追加因此是摊还 O(1)。
                        if *op == "+"
                            && self
                                .slot_ty
                                .get(&s)
                                .map(|t| matches!(t, Ty::Named(n, _) if n == "WStr" || n == "String"))
                                .unwrap_or(false)
                        {
                            self.gen_expr(value);
                            self.emit(Instr::Builtin {
                                op: BuiltinOp::StrAppend,
                                aux: s,
                            });
                            self.emit(Instr::Store(s));
                            self.emit(Instr::Pop);
                            return;
                        }
                        self.emit(Instr::Load(s));
                        self.gen_expr(value);
                        if let Some(b) = BinOp::from_name(op) {
                            let b = unsigned_binop(b, target.ty.as_ref());
                            self.emit(Instr::Bin(b));
                        }
                        if let Some(t) = self.slot_ty.get(&s).cloned() {
                            self.emit_narrow(&t);
                        }
                        self.emit(Instr::Store(s));
                        self.emit(Instr::Pop);
                    }
                }
                ExprKind::Field(obj, _) => {
                    let idx = match &target.res {
                        Some(Resolved::Field(i)) => *i,
                        _ => 0,
                    };
                    self.gen_expr(obj);
                    self.emit(Instr::Dup);
                    self.emit(Instr::GetField(idx));
                    self.gen_expr(value);
                    if let Some(b) = BinOp::from_name(op) {
                        let b = unsigned_binop(b, target.ty.as_ref());
                        self.emit(Instr::Bin(b));
                    }
                    if let Some(t) = &target.ty {
                        self.emit_narrow(t);
                    }
                    self.emit(Instr::SetField(idx));
                }
                _ => {}
            },
            Stmt::Expr(e) => {
                self.gen_expr(e);
                self.emit(Instr::Pop);
            }
            Stmt::Return(v, _line) => {
                match v {
                    Some(e) => {
                        self.gen_expr(e);
                        // 4.6：返回值按声明宽度回绕。
                        if let Some(t) = &e.ty {
                            self.emit_narrow(t);
                        }
                    }
                    None => {
                        self.emit(Instr::ConstUnit);
                    }
                }
                let skip = v.as_ref().and_then(Self::return_slot);
                self.drop_live_values(skip);
                self.close_live_handles(skip);
                self.emit(Instr::Ret);
            }
            Stmt::Try {
                body,
                catch_name: _,
                catch_block,
                finally,
                catch_slot,
                ..
            } => {
                self.try_ctx.push(TryCtx {
                    slot: *catch_slot,
                    jumps: Vec::new(),
                });
                self.gen_block(body, false);
                let ctx = self.try_ctx.pop().unwrap_or(TryCtx {
                    slot: 0,
                    jumps: Vec::new(),
                });
                let over = self.emit(Instr::Jmp(0));
                let catch_at = self.here();
                for at in ctx.jumps {
                    if let Instr::TryCatch { target, .. } = &mut self.code[at] {
                        *target = catch_at;
                    }
                }
                if let Some(block) = catch_block {
                    self.gen_block(block, false);
                }
                self.patch_to_here(over);
                if let Some(block) = finally {
                    self.gen_block(block, false);
                }
            }
            // `Unsafe { … }` 在字节码层面没有额外含义：它只是给语义检查看的边界，
            // 里面的语句照常生成；指针的读写在各自的指令里完成。
            Stmt::Unsafe { body, .. } => {
                self.gen_block(body, false);
            }
            Stmt::While { cond, body, .. } => {
                let top = self.here();
                self.gen_expr(cond);
                let jz = self.emit(Instr::Jz(0));
                self.loops.push(Vec::new());
                self.continue_jumps.push(Vec::new());
                self.gen_block(body, false);
                // continue 落回条件判断处，而不是落到循环外。
                let conts = self.continue_jumps.pop().unwrap_or_default();
                for c in conts {
                    self.patch_to(c, top);
                }
                let j = self.emit(Instr::Jmp(top));
                let _ = j;
                self.patch_to_here(jz);
                let breaks = self.loops.pop().unwrap_or_default();
                for b in breaks {
                    self.patch_to_here(b);
                }
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                ..
            } => {
                if let Some(i) = init {
                    self.gen_stmt(i);
                }
                // 首次进入跳过步进：jmp 到条件；continue 也落到步进。
                let step_at = if let Some(s) = step {
                    let entry = self.emit(Instr::Jmp(0));
                    let at = self.here();
                    self.gen_stmt(s);
                    self.patch_to_here(entry);
                    at
                } else {
                    self.here()
                };
                let jz = cond.as_ref().map(|c| {
                    self.gen_expr(c);
                    self.emit(Instr::Jz(0))
                });
                self.loops.push(Vec::new());
                self.continue_jumps.push(Vec::new());
                self.gen_block(body, false);
                // continue 先落到步进处，再由步进落回条件。
                let conts = self.continue_jumps.pop().unwrap_or_default();
                for c in conts {
                    self.patch_to(c, step_at);
                }
                self.emit(Instr::Jmp(step_at));
                if let Some(j) = jz {
                    self.patch_to_here(j);
                }
                let breaks = self.loops.pop().unwrap_or_default();
                for b in breaks {
                    self.patch_to_here(b);
                }
            }
            Stmt::DoWhile { body, cond, .. } => {
                let top = self.here();
                self.loops.push(Vec::new());
                self.continue_jumps.push(Vec::new());
                self.gen_block(body, false);
                let check = self.here();
                // continue 落到条件判断处。
                let conts = self.continue_jumps.pop().unwrap_or_default();
                for c in conts {
                    self.patch_to(c, check);
                }
                self.gen_expr(cond);
                self.emit(Instr::Jnz(top));
                let breaks = self.loops.pop().unwrap_or_default();
                for b in breaks {
                    self.patch_to_here(b);
                }
                let _ = check;
            }
            Stmt::Loop { body, .. } => {
                let top = self.here();
                self.loops.push(Vec::new());
                self.continue_jumps.push(Vec::new());
                self.gen_block(body, false);
                // continue 回到循环开头。
                let conts = self.continue_jumps.pop().unwrap_or_default();
                for c in conts {
                    self.patch_to(c, top);
                }
                self.emit(Instr::Jmp(top));
                let breaks = self.loops.pop().unwrap_or_default();
                for b in breaks {
                    self.patch_to_here(b);
                }
            }
            Stmt::Break(_) => {
                let j = self.emit(Instr::Jmp(0));
                if let Some(l) = self.loops.last_mut() {
                    l.push(j);
                }
            }
            Stmt::Continue(_) => {
                let j = self.emit(Instr::Jmp(0));
                if let Some(l) = self.continue_jumps.last_mut() {
                    l.push(j);
                }
            }
        }
    }

    fn gen_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Unit => {
                self.emit(Instr::ConstUnit);
            }
            ExprKind::Bool(b) => {
                self.emit(Instr::ConstI(if *b { 1 } else { 0 }));
            }
            ExprKind::Int(v) => {
                self.emit(Instr::ConstI(*v));
            }
            ExprKind::UInt(v) => {
                // 位模式直接落进 i64：`uint` 的 0xFFFF… 在 VM 里就是 -1 的位。
                self.emit(Instr::ConstI(*v as i64));
            }
            ExprKind::Float(v) => {
                self.emit(Instr::ConstF(*v));
            }
            ExprKind::Str(s) => {
                let i = self.str_const(s);
                self.emit(Instr::ConstStr(i));
            }
            ExprKind::WStr(s) => {
                let i = self.wstr_const(s);
                self.emit(Instr::ConstWStr(i));
            }
            ExprKind::Interp(parts) => {
                if parts.is_empty() {
                    let i = self.wstr_const(&[]);
                    self.emit(Instr::ConstWStr(i));
                }
                let mut first = true;
                for part in parts {
                    match part {
                        InterpPart::Lit(u) => {
                            let i = self.wstr_const(u);
                            self.emit(Instr::ConstWStr(i));
                        }
                        InterpPart::Expr(x) => {
                            self.gen_expr(x);
                            let is_wstr = matches!(
                                x.ty,
                                Some(Ty::Named(ref n, _)) if n == "WStr"
                            );
                            if !is_wstr {
                                self.emit(Instr::Builtin {
                                    op: crate::bytecode::BuiltinOp::ValueToWStr,
                                    aux: 0,
                                });
                            }
                        }
                    }
                    if !first {
                        self.emit(Instr::Builtin {
                            op: crate::bytecode::BuiltinOp::ValueConcat,
                            aux: 0,
                        });
                    }
                    first = false;
                }
            }
            ExprKind::NoneLit => {
                let ty = self.tid_of(e.ty.as_ref().unwrap_or(&Ty::Unit)).unwrap_or(0);
                self.emit(Instr::NewEnum { ty, tag: 0, n: 0 });
            }
            ExprKind::Path(_) => match &e.res {
                Some(Resolved::Local(s)) => {
                    self.emit(Instr::Load(*s));
                }
                Some(Resolved::Variant(tag)) => {
                    // 无载荷变体值：`Color::Red`
                    let tid = self.tid_of(e.ty.as_ref().unwrap_or(&Ty::Unit)).unwrap_or(0);
                    self.emit(Instr::NewEnum {
                        ty: tid,
                        tag: *tag,
                        n: 0,
                    });
                }
                Some(Resolved::ConstInt(v)) => {
                    self.emit(Instr::ConstI(*v));
                }
                Some(Resolved::ConstWStr(s)) => {
                    let i = self.wstr_const(s);
                    self.emit(Instr::ConstWStr(i));
                }
                Some(Resolved::ConstStr(s)) => {
                    let i = self.str_const(s);
                    self.emit(Instr::ConstStr(i));
                }
                Some(Resolved::TypeRef(_)) => {
                    // 类型名只在 size_of 里出现，由调用方处理。
                    self.emit(Instr::ConstUnit);
                }
                _ => {
                    self.emit(Instr::ConstUnit);
                }
            },
            ExprKind::Field(obj, _) => {
                let idx = match &e.res {
                    Some(Resolved::Field(i)) => *i,
                    _ => {
                        // 模块常量（别名.CONST）已在 sema 提升成 ConstInt。
                        if let Some(Resolved::ConstInt(v)) = &e.res {
                            self.emit(Instr::ConstI(*v));
                            return;
                        }
                        0
                    }
                };
                self.gen_expr(obj);
                self.emit(Instr::GetField(idx));
            }
            ExprKind::Move(inner) | ExprKind::Try(inner) => {
                self.gen_expr(inner);
                // 移交后源槽位不再持有值：把它清成 Unit，避免运行期把“已移交的旧槽位”
                // 继续算作所有者，导致析构被拖到外层作用域。栈上的值保持不动。
                // 纯视图（View / ptr<T>）只是地址，move 不清槽，源仍可再用。
                if matches!(e.kind, ExprKind::Move(_)) {
                    let linear = inner.ty.as_ref().map(|t| self.w.is_linear(t)).unwrap_or(false);
                    if linear {
                        if let Some(Resolved::Local(slot)) = inner.res {
                            self.emit(Instr::ConstUnit);
                            self.emit(Instr::Store(slot));
                            self.emit(Instr::Pop);
                        }
                    }
                }
                if matches!(e.kind, ExprKind::Try(_)) {
                    match self.try_ctx.last().map(|c| c.slot) {
                        Some(slot) => {
                            let at = self.emit(Instr::TryCatch { slot, target: 0 });
                            if let Some(ctx) = self.try_ctx.last_mut() {
                                ctx.jumps.push(at);
                            }
                        }
                        None => {
                            self.emit(Instr::Try);
                        }
                    }
                }
            }
            // `Clone x`：语义检查已保证 x 是引用类型（值类型报 PN-C801）。
            // 运行期按值的实际形态决定"多一个持有者"还是"深拷贝"。
            ExprKind::Clone(inner) => {
                self.gen_expr(inner);
                self.emit(Instr::Builtin {
                    op: BuiltinOp::Clone,
                    aux: 0,
                });
            }
            ExprKind::Unary { op, expr } => {
                self.gen_expr(expr);
                let u = match *op {
                    "-" => UnOp::Neg,
                    "!" => UnOp::Not,
                    "~" => UnOp::BitNot,
                    _ => UnOp::Neg,
                };
                self.emit(Instr::Un(u));
            }
            ExprKind::Binary { op, lhs, rhs } => {
                // `&&` / `||` 必须有短路语义：右侧只在左侧未决定结果时求值。
                // 字节码的 And/Or 是逐位运算，不能用来实现控制流短路。
                if *op == "&&" {
                    self.gen_expr(lhs);
                    let j_false = self.emit(Instr::Jz(0));
                    self.gen_expr(rhs);
                    let j_end = self.emit(Instr::Jmp(0));
                    self.patch_to_here(j_false);
                    self.emit(Instr::ConstI(0));
                    self.patch_to_here(j_end);
                    return;
                }
                if *op == "||" {
                    self.gen_expr(lhs);
                    let j_rhs = self.emit(Instr::Jz(0));
                    self.emit(Instr::ConstI(1));
                    let j_end = self.emit(Instr::Jmp(0));
                    self.patch_to_here(j_rhs);
                    self.gen_expr(rhs);
                    self.patch_to_here(j_end);
                    return;
                }
                self.gen_expr(lhs);
                self.gen_expr(rhs);
                if let Some(b) = BinOp::from_name(op) {
                    let b = unsigned_binop(b, lhs.ty.as_ref());
                    self.emit(Instr::Bin(b));
                }
            }
            ExprKind::Cast { expr, ty } => {
                self.gen_expr(expr);
                let from = expr.ty.clone().unwrap_or(Ty::Prim(Prim::I32));
                self.emit(Instr::Cast(cast_operand(&from, ty)));
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                self.emit(Instr::Line(e.line));
                self.gen_expr(cond);
                let jz = self.emit(Instr::Jz(0));
                self.gen_block(then_blk, true);
                let jend = self.emit(Instr::Jmp(0));
                self.patch_to_here(jz);
                match else_blk {
                    Some(e) => self.gen_expr(e),
                    None => {
                        self.emit(Instr::ConstUnit);
                    }
                }
                self.patch_to_here(jend);
            }
            ExprKind::Block(b) => self.gen_block(b, true),
            ExprKind::Await(inner) => {
                // 先求值出 Task 句柄，再交给调度器等待；结果由 VM 压栈。
                self.gen_expr(inner);
                self.emit(Instr::Await);
            }
            ExprKind::AwaitWithin { task, ms } => {
                // 先算毫秒（栈底），再算任务；VM 依次出栈。
                self.gen_expr(ms);
                self.gen_expr(task);
                self.emit(Instr::AwaitWithin);
            }
            ExprKind::Cancel(inner) => {
                self.gen_expr(inner);
                self.emit(Instr::CancelTask);
                // 语句位置的表达式要留一个 Unit 给栈平衡。
                self.emit(Instr::ConstUnit);
            }
            ExprKind::Guard(b) => {
                // guard 的静态类型是 Result<T, Fault>（规范 7.6）：正常路径包 Ok，捕获路径包 Err。
                self.emit(Instr::Line(e.line));
                let tid = self.tid_of(e.ty.as_ref().unwrap_or(&Ty::Unit)).unwrap_or(0);
                let gb = self.emit(Instr::GuardBegin(0));
                self.gen_block(b, true);
                self.emit(Instr::GuardEnd);
                self.emit(Instr::NewEnum {
                    ty: tid,
                    tag: 0,
                    n: 1,
                });
                let jend = self.emit(Instr::Jmp(0));
                // 捕获点：VM 把 Fault 对象压栈后跳到这里。
                self.patch_to_here(gb);
                self.emit(Instr::NewEnum {
                    ty: tid,
                    tag: 1,
                    n: 1,
                });
                self.patch_to_here(jend);
            }
            ExprKind::StructLit { path, fields } => {
                let tid = match &e.res {
                    Some(Resolved::TypeRef(i)) => *i,
                    _ => self
                        .type_index(path.last().map(|s| s.as_str()).unwrap_or(""))
                        .unwrap_or(0),
                };
                let order: Vec<String> =
                    match self.w.types.get(tid as usize).map(|t| t.kind.clone()) {
                        Some(TypeKind::Struct(fs)) => fs.iter().map(|f| f.name.clone()).collect(),
                        _ => fields.iter().map(|(n, _)| n.clone()).collect(),
                    };
                for fname in &order {
                    match fields.iter().find(|(n, _)| n == fname) {
                        Some((_, ex)) => self.gen_expr(ex),
                        None => {
                            self.emit(Instr::ConstUnit);
                        }
                    }
                }
                let site = e.line;
                if self.cycle_flags.get(tid as usize).copied().unwrap_or(true) {
                    self.emit(Instr::NewEscrow {
                        ty: tid,
                        n: order.len() as u32,
                        site,
                    });
                } else {
                    self.emit(Instr::NewStruct {
                        ty: tid,
                        n: order.len() as u32,
                    });
                }
            }
            ExprKind::Call { callee, args, .. } => self.gen_call(e, callee, args),
            ExprKind::Match { scrut, arms } => {
                self.emit(Instr::Line(e.line));
                self.gen_match(scrut, arms, e)
            }
        }
    }

    fn gen_call(&mut self, e: &Expr, callee: &Expr, args: &[Expr]) {
        // 内建构造与查询（以 `Resolved::Builtin` 为准，路径兜底 `handle::null` 这类原始写法）
        let path_builtin: Option<(&str, Option<u32>)> = match &callee.kind {
            ExprKind::Path(segs) if segs.len() == 2 && segs[0] == "handle" && segs[1] == "null" => {
                Some(("null", None))
            }
            ExprKind::Path(segs) if segs.len() == 1 && segs[0] == "size_of" => {
                Some(("size_of", None))
            }
            _ => None,
        };
        let builtin: Option<(String, Option<u32>)> = match &callee.res {
            Some(Resolved::Builtin(name, aux)) => Some((name.to_string(), *aux)),
            _ => path_builtin.map(|(n, a)| (n.to_string(), a)),
        };
        if let Some((name, aux)) = builtin {
            match name.as_str() {
                "size_of" => {
                    let tid = aux.unwrap_or(0);
                    let short = self
                        .w
                        .types
                        .get(tid as usize)
                        .map(|t| t.short.clone())
                        .unwrap_or_default();
                    let sz = ty_size(self.w, &Ty::Named(short, Vec::new()), 0);
                    self.emit(Instr::ConstI(sz as i64));
                    return;
                }
                "weak_null" => {
                    // 空弱引用在运行期就是一个“没有目标”的值；`upgrade()` 对它返回 `None`。
                    self.emit(Instr::ConstUnit);
                    return;
                }
                "null" | "handle_null" => {
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::NullHandle,
                        aux: aux.unwrap_or(0),
                    });
                    return;
                }
                "zeroed" => {
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::Zeroed,
                        aux: aux.unwrap_or(0),
                    });
                    return;
                }
                "with_capacity" => {
                    for a in args {
                        self.gen_expr(a);
                    }
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::WithCapacity,
                        aux: 0,
                    });
                    return;
                }
                "task_delay" => {
                    // 参数是毫秒数；`builtin TaskDelay` 会造一个睡觉任务并把 `Task<()>`
                    // 压回栈上。真正的等待发生在调用点的 `await`。
                    for a in args {
                        self.gen_expr(a);
                    }
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::TaskDelay,
                        aux: 0,
                    });
                    return;
                }
                "ptr_of" => {
                    for a in args {
                        self.gen_expr(a);
                    }
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::PtrOf,
                        aux: 0,
                    });
                    return;
                }
                n if n.starts_with("ptr_") => {
                    // 方法形式：先压接收者，再压实参。
                    if let ExprKind::Field(recv, _) = &callee.kind {
                        self.gen_expr(recv);
                    }
                    for a in args {
                        self.gen_expr(a);
                    }
                    let op = match n {
                        "ptr_read" => BuiltinOp::PtrRead,
                        "ptr_write" => BuiltinOp::PtrWrite,
                        "ptr_at" => BuiltinOp::PtrAt,
            "ptr_new" => BuiltinOp::PtrNew,
                        "ptr_add" => BuiltinOp::PtrAdd,
                        "ptr_is_null" => BuiltinOp::PtrIsNull,
                        _ => BuiltinOp::PtrAddr,
                    };
                    self.emit(Instr::Builtin { op, aux: 0 });
                    return;
                }
                "callback" => {
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::Callback,
                        aux: aux.unwrap_or(0),
                    });
                    return;
                }
                "root_pin" | "root_unpin" | "root_raw" => {
                    // Root::pin(obj) 是关联函数；token.unpin()/raw() 是方法，需先压接收者。
                    if name != "root_pin" {
                        if let ExprKind::Field(recv, _) = &callee.kind {
                            self.gen_expr(recv);
                        }
                    } else {
                        for a in args {
                            self.gen_expr(a);
                        }
                    }
                    let op = match name.as_str() {
                        "root_pin" => BuiltinOp::RootPin,
                        "root_unpin" => BuiltinOp::RootUnpin,
                        _ => BuiltinOp::RootRaw,
                    };
                    self.emit(Instr::Builtin { op, aux: 0 });
                    return;
                }
                "retained_clone" | "retained_downgrade" | "pinned_raw" => {
                    if let ExprKind::Field(recv, _) = &callee.kind {
                        self.gen_expr(recv);
                    }
                    let op = match name.as_str() {
                        "retained_clone" => BuiltinOp::RetainedClone,
                        "retained_downgrade" => BuiltinOp::RetainedDowngrade,
                        _ => BuiltinOp::PinnedRaw,
                    };
                    self.emit(Instr::Builtin { op, aux: 0 });
                    return;
                }
                "pinned_new" => {
                    for a in args {
                        self.gen_expr(a);
                    }
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::PinnedNew,
                        aux: 0,
                    });
                    return;
                }
                "list_new" => {
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::ListNew,
                        aux: 0,
                    });
                    return;
                }
                "dict_new" => {
                    self.emit(Instr::Builtin {
                        op: BuiltinOp::DictNew,
                        aux: 0,
                    });
                    return;
                }
                n if n.starts_with("str_") || n.starts_with("list_") || n.starts_with("dict_") => {
                    if let ExprKind::Field(recv, _) = &callee.kind {
                        self.gen_expr(recv);
                    }
                    for a in args {
                        self.gen_expr(a);
                    }
                    let op = match n {
                        "str_length" => BuiltinOp::StrLength,
                        "str_is_empty" => BuiltinOp::StrIsEmpty,
                        "str_contains" => BuiltinOp::StrContains,
                        "str_starts_with" => BuiltinOp::StrStartsWith,
                        "str_ends_with" => BuiltinOp::StrEndsWith,
                        "str_index_of" => BuiltinOp::StrIndexOf,
                        "str_substring" => BuiltinOp::StrSubstring,
                        "str_to_upper" => BuiltinOp::StrToUpper,
                        "str_to_lower" => BuiltinOp::StrToLower,
                        "str_trim" => BuiltinOp::StrTrim,
                        "str_to_string" => BuiltinOp::StrToString,
                        "list_add" => BuiltinOp::ListAdd,
                        "list_get" => BuiltinOp::ListGet,
                        "list_set" => BuiltinOp::ListSet,
                        "list_get_or_default" => BuiltinOp::ListGetOrDefault,
                        "list_count" => BuiltinOp::ListCount,
                        "list_is_empty" => BuiltinOp::ListIsEmpty,
                        "list_contains" => BuiltinOp::ListContains,
                        "list_index_of" => BuiltinOp::ListIndexOf,
                        "list_remove_at" => BuiltinOp::ListRemoveAt,
                        "list_insert" => BuiltinOp::ListInsert,
                        "list_clear" => BuiltinOp::ListClear,
                        "list_sort" => BuiltinOp::ListSort,
                        "list_distinct" => BuiltinOp::ListDistinct,
                        "list_join_ints" => BuiltinOp::ListJoinInts,
                        "list_join_strings" => BuiltinOp::ListJoinStrings,
                        "dict_put" => BuiltinOp::DictPut,
                        "dict_get" => BuiltinOp::DictGet,
                        "dict_get_or_default" => BuiltinOp::DictGetOrDefault,
                        "dict_contains_key" => BuiltinOp::DictContainsKey,
                        "dict_remove" => BuiltinOp::DictRemove,
                        "dict_count" => BuiltinOp::DictCount,
                        "dict_is_empty" => BuiltinOp::DictIsEmpty,
                        "dict_clear" => BuiltinOp::DictClear,
                        _ => BuiltinOp::Noop,
                    };
                    self.emit(Instr::Builtin { op, aux: 0 });
                    return;
                }
                _ => {}
            }
        }
        if let Some(Resolved::Upgrade) = &callee.res {
            // `w.upgrade()` 是方法调用：先把接收者压栈，再发 `builtin Upgrade`。
            // 这里原来漏了压接收者，于是 Upgrade 弹到的是栈上残留的别的值，
            // 表现为“弱引用还活着却 upgrade 出 None”。语义检查早就把类型对上了，
            // 错只在指令序列，所以只补这一条 load。
            if let ExprKind::Field(recv, _) = &callee.kind {
                self.gen_expr(recv);
            }
            self.emit(Instr::Builtin {
                op: BuiltinOp::Upgrade,
                aux: 0,
            });
            return;
        }
        // 枚举变体构造
        if let Some(Resolved::Variant(tag)) = &callee.res {
            let tid = self.tid_of(e.ty.as_ref().unwrap_or(&Ty::Unit)).unwrap_or(0);
            for a in args {
                self.gen_expr(a);
            }
            let site = e.line;
            if self.cycle_flags.get(tid as usize).copied().unwrap_or(true) {
                self.emit(Instr::NewEscrowEnum {
                    ty: tid,
                    tag: *tag,
                    n: args.len() as u32,
                    site,
                });
            } else {
                self.emit(Instr::NewEnum {
                    ty: tid,
                    tag: *tag,
                    n: args.len() as u32,
                });
            }
            return;
        }
        // 只有“首个参数名为 self”的函数才是实例方法；模块别名调用
        // `text.Concat(...)` 也是 Field 形状，但它是普通函数，不能塞接收者。
        let is_method = match &callee.res {
            Some(Resolved::Fn(f)) if matches!(callee.kind, ExprKind::Field(_, _)) => self
                .w
                .fns
                .get(*f as usize)
                .and_then(|fm| fm.params.first())
                .map(|p| p.name == "self")
                .unwrap_or(false),
            _ => false,
        };
        // 用户函数按值接收 Retained 时补一次 AddRef：调用方槽位保持自己的引用，
        // 被调方在出口 Release 自己那一份；这样参数析构不会提前把调用方的对象降到 0。
        let retained_args: Vec<bool> = match &callee.res {
            Some(Resolved::Fn(f)) => {
                let self_offset = if is_method { 1 } else { 0 };
                self.w
                    .fns
                    .get(*f as usize)
                    .map(|fm| {
                        fm.params
                            .iter()
                            .skip(self_offset)
                            .map(|p| matches!(self.w.class(&p.ty), Class::Retained))
                            .collect()
                    })
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        // 指针形参（`ptr<T>` / `ptr mut<T>`）位置的 `move` 只是显式位置声明：
        // 地址交出去不转移所有权，因此不清空调用方的源槽位，否则同一个句柄传给 API 一次就“死”了。
        let ptr_args: Vec<bool> = match &callee.res {
            Some(Resolved::Fn(f)) => {
                let self_offset = if is_method { 1 } else { 0 };
                self.w
                    .fns
                    .get(*f as usize)
                    .map(|fm| {
                        fm.params
                            .iter()
                            .skip(self_offset)
                            .map(|p| p.mode == PassMode::Ptr)
                            .collect()
                    })
                    .unwrap_or_default()
            }
            Some(Resolved::ProjFn(p)) => {
                let self_offset = if is_method { 1 } else { 0 };
                self.w
                    .proj_fns
                    .get(*p as usize)
                    .map(|pm| {
                        pm.params
                            .iter()
                            .skip(self_offset)
                            .map(|p| p.mode == PassMode::Ptr)
                            .collect()
                    })
                    .unwrap_or_default()
            }
            _ => Vec::new(),
        };
        // 实例方法 `p.M(x)` 的槽位布局是 `[self, x…]`，因此先压接收者，
        // 再压显式实参；不能反过来，否则多参数方法会整体错位。
        if is_method {
            if let ExprKind::Field(recv, _) = &callee.kind {
                self.gen_expr(recv);
            }
        }
        // 4.6：实参在进入被调方前按形参宽度收敛（形参是 int8/uint32 这类窄类型时）。
        let param_tys: Vec<Ty> = {
            let skip = if is_method { 1 } else { 0 };
            match &callee.res {
                Some(Resolved::Fn(f)) => self
                    .w
                    .fns
                    .get(*f as usize)
                    .map(|fm| fm.params.iter().skip(skip).map(|p| p.ty.clone()).collect())
                    .unwrap_or_default(),
                Some(Resolved::ProjFn(p)) => self
                    .w
                    .proj_fns
                    .get(*p as usize)
                    .map(|pm| pm.params.iter().skip(skip).map(|p| p.ty.clone()).collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            }
        };
        for (i, a) in args.iter().enumerate() {
            match (&a.kind, ptr_args.get(i).copied().unwrap_or(false)) {
                (ExprKind::Move(inner), true) => self.gen_expr(inner),
                _ => self.gen_expr(a),
            }
            if let Some(t) = param_tys.get(i) {
                self.emit_narrow(t);
            }
            if retained_args.get(i).copied().unwrap_or(false) {
                self.emit(Instr::Builtin {
                    op: BuiltinOp::RetainedClone,
                    aux: 0,
                });
            }
        }
        let argc = args.len() as u32 + if is_method { 1 } else { 0 };
        match &callee.res {
            Some(Resolved::Fn(f)) => {
                // async fn 的调用点只建任务，不压入被调帧。
                let is_async = self
                    .w
                    .fns
                    .get(*f as usize)
                    .map(|fm| fm.is_async)
                    .unwrap_or(false);
                if is_async {
                    self.emit(Instr::Spawn { func: *f, argc });
                } else {
                    self.emit(Instr::Call { func: *f, argc });
                }
            }
            Some(Resolved::ProjFn(p)) => {
                self.emit(Instr::CallProj { proj: *p, argc });
            }
            _ => {
                self.emit(Instr::Call { func: 0, argc });
            }
        }
    }

    fn gen_match(&mut self, scrut: &Expr, arms: &[Arm], me: &Expr) {
        let temp = if me.temp > 0 {
            me.temp
        } else {
            self.alloc_scratch()
        };
        self.gen_expr(scrut);
        // `Store` 在 VM 里是“存槽并把值留在栈上”，这里只要槽位，不留副本；
        // 否则整个 match 表达式在栈上多留一个被匹配值，作为实参时会把前一个实参顶掉。
        self.emit(Instr::Store(temp));
        self.emit(Instr::Pop);
        let mut end_jumps: Vec<usize> = Vec::new();
        for arm in arms {
            let mut next_arm: Vec<usize> = Vec::new();
            match &arm.pat {
                Pattern::Wild | Pattern::Bind(_) => {}
                Pattern::Int(v) => {
                    self.emit(Instr::Load(temp));
                    self.emit(Instr::ConstI(*v));
                    self.emit(Instr::Bin(BinOp::Eq));
                    next_arm.push(self.emit(Instr::Jz(0)));
                }
                Pattern::Str(s) => {
                    // 字符串模式按内容比较（String 语义）。
                    self.emit(Instr::Load(temp));
                    let i = self.str_const(s);
                    self.emit(Instr::ConstStr(i));
                    self.emit(Instr::Bin(BinOp::Eq));
                    next_arm.push(self.emit(Instr::Jz(0)));
                }
                Pattern::Variant { path: _, sub } => {
                    // 用被匹配值的静态类型来定 tag（Match 表达式自身的 ty 可能未回填）
                    let want_tag = match &arm.pat {
                        Pattern::Variant { path, .. } => {
                            self.variant_tag_of(scrut.ty.as_ref(), path)
                        }
                        _ => 0,
                    };
                    self.emit(Instr::Load(temp));
                    self.emit(Instr::EnumTag);
                    self.emit(Instr::ConstI(want_tag as i64));
                    self.emit(Instr::Bin(BinOp::Eq));
                    next_arm.push(self.emit(Instr::Jz(0)));
                    for (i, b) in sub.iter().enumerate() {
                        self.bind_sub(b, temp, i as u32, &arm.binds);
                    }
                }
            }
            if let Pattern::Bind(name) = &arm.pat {
                if let Some((_, slot)) = arm.binds.iter().find(|(n, _)| n == name) {
                    self.emit(Instr::Load(temp));
                    self.emit(Instr::Store(*slot));
                    self.emit(Instr::Pop);
                }
            }
            self.emit(Instr::Line(arm.line));
            self.gen_expr(&arm.body);
            end_jumps.push(self.emit(Instr::Jmp(0)));
            let here = self.here();
            for j in next_arm {
                self.patch_to(j, here);
            }
        }
        self.emit(Instr::ConstUnit);
        let end = self.here();
        for j in end_jumps {
            self.patch_to(j, end);
        }
        if me.temp == 0 {
            self.free_scratch();
        }
    }

    fn bind_sub(&mut self, pat: &Pattern, temp: u32, idx: u32, binds: &[(String, u32)]) {
        if let Pattern::Bind(name) = pat {
            if let Some((_, slot)) = binds.iter().find(|(n, _)| n == name) {
                self.emit(Instr::Load(temp));
                self.emit(Instr::EnumField(idx));
                self.emit(Instr::Store(*slot));
                self.emit(Instr::Pop);
            }
        }
    }

    fn variant_tag_of(&self, ty: Option<&Ty>, path: &[String]) -> u32 {
        let tyname = match ty {
            Some(Ty::Named(n, _)) => n.clone(),
            _ => return 0,
        };
        let want = path.last().map(|s| s.as_str()).unwrap_or("");
        // 内建枚举的变体顺序是规范固定的，类型表里可能没有变体明细。
        match tyname.as_str() {
            "Result" => return if want == "Ok" { 0 } else { 1 },
            "Option" => return if want == "None" { 0 } else { 1 },
            "Fault" => {
                return match want {
                    "Seh" => 0,
                    "Cxx" => 1,
                    _ => 2,
                }
            }
            _ => {}
        }
        if let Some(tid) = self.type_index(&tyname) {
            if let TypeKind::Enum(vs) = &self.w.types[tid as usize].kind {
                if let Some(i) = vs.iter().position(|v| v.name == want) {
                    return i as u32;
                }
            }
        }
        0
    }
}

/// 供链接期与文档使用：把 World 的类型/函数/投影表转成图像描述。
/// 结构体的尺寸按 MSVC 规则顺序累加（与投影层 `size_align` 的口径一致）。
/// 标量宽度码：与 VM / 原生后端共享的约定。`Instr::Cast` 的操作数是
/// `3 + from * 16 + to`；0/1/2 保留给旧的三档语义（转向浮点、来自浮点、
/// 截断到 i32），这样旧镜像仍然按旧语义解码。
pub fn prim_code(p: Prim) -> u8 {
    match p {
        Prim::F32 => 0,
        Prim::F64 => 1,
        Prim::I8 => 2,
        Prim::I16 => 3,
        Prim::I32 => 4,
        Prim::I64 => 5,
        Prim::U8 => 6,
        Prim::U16 => 7,
        Prim::U32 => 8,
        Prim::U64 => 9,
        Prim::UIntPtr => 10,
        Prim::IntPtr => 11,
        Prim::Bool => 12,
    }
}

/// 基础类型 → 字节码里的类型码。
pub fn prim_of(t: &Ty) -> Option<Prim> {
    match t {
        Ty::Prim(p) => Some(*p),
        _ => None,
    }
}

/// `as` 的操作数。取不到静态类型时退回 2（旧语义），与改造前的行为一致。
pub fn cast_operand(from: &Ty, to: &Ty) -> u8 {
    match (prim_of(from), prim_of(to)) {
        (Some(a), Some(b)) => 3 + prim_code(a) * 16 + prim_code(b),
        _ => 2,
    }
}

/// 类型的字节大小（ABI 视角）。
pub fn ty_size(w: &World, t: &Ty, depth: usize) -> u32 {
    if depth > 8 {
        return 8;
    }
    match t {
        Ty::Unit => 0,
        Ty::Prim(p) => p.size() as u32,
        Ty::Ptr(_, _) | Ty::Weak(_) => 8,
        Ty::Named(n, args) => {
            if n == "handle" {
                return 8;
            }
            if n == "List" || n == "Dictionary" {
                return 8;
            }
            if let Some(tid) = w.type_by_name.get(n).copied() {
                match &w.types[tid as usize].kind {
                    TypeKind::Struct(fs) => {
                        let mut off = 0u32;
                        let mut align = 1u32;
                        for f in fs {
                            let (s, a) = match &f.ty {
                                Ty::Prim(p) => (p.size() as u32, p.align() as u32),
                                _ => (ty_size(w, &f.ty, depth + 1), 8),
                            };
                            align = align.max(a.max(1));
                            off = off.div_ceil(a.max(1)) * a.max(1);
                            off += s;
                        }
                        off.div_ceil(align) * align
                    }
                    TypeKind::Enum(vs) => {
                        let mut max = 4u32;
                        for v in vs {
                            let mut off = 4u32;
                            for (_, ft) in &v.fields {
                                off += match ft {
                                    Ty::Prim(p) => p.size() as u32,
                                    _ => 8,
                                };
                            }
                            max = max.max(off);
                        }
                        max
                    }
                    _ => 8,
                }
            } else if let Some(Ty::Prim(_)) = args.first() {
                4
            } else {
                8
            }
        }
    }
}

/// 把 `World` 的类型表转成字节码的 `TypeInfo` 表（只保留字段名与形状）。
pub fn type_infos(w: &World) -> Vec<TypeInfo> {
    let cycle_flags = crate::link::type_cycle_flags(w);
    w.types
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let (is_enum, fields, variants, field_names, field_types) = match &t.kind {
                TypeKind::Struct(fs) => (
                    false,
                    fs.len() as u32,
                    0,
                    fs.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
                    fs.iter()
                        .map(|f| f.ty.display().to_string())
                        .collect::<Vec<_>>(),
                ),
                TypeKind::Enum(vs) => (true, 0, vs.len() as u32, Vec::new(), Vec::new()),
                _ => (false, 0, 0, Vec::new(), Vec::new()),
            };
            let size = if matches!(t.kind, TypeKind::Builtin) {
                8
            } else {
                ty_size(w, &Ty::Named(t.short.to_string(), Vec::new()), 0).max(if is_enum {
                    4
                } else {
                    0
                })
            };
            let linear = w.is_linear(&Ty::Named(t.short.to_string(), Vec::new()));
            TypeInfo {
                name: t.short.clone(),
                size,
                align: 8,
                is_enum,
                fields,
                variants,
                field_names,
                field_types,
                deinit: t.deinit.unwrap_or(u32::MAX),
                linear,
                external_cycle: t.attrs.external_cycle,
                may_cycle: cycle_flags.get(i).copied().unwrap_or(true),
                flags: {
                    let mut f = if linear {
                        crate::bytecode::VF_LINEAR
                    } else {
                        0
                    };
                    if cycle_flags.get(i).copied().unwrap_or(true) {
                        f |= crate::bytecode::VF_CYCLE;
                    } else {
                        f |= crate::bytecode::VF_ACYC;
                    }
                    if t.attrs.external_cycle {
                        f |= crate::bytecode::VF_EXTERNAL;
                    }
                    f
                },
            }
        })
        .collect()
}

/// 把投影函数表转成字节码的 `ProjInfo` 表。
pub fn proj_infos(w: &World) -> Vec<ProjInfo> {
    w.proj_fns
        .iter()
        .map(|p| {
            let dll = p.abi.starts_with("dll:");
            let ret_kind = if dll {
                match &p.ret {
                    Ty::Unit => 3,
                    Ty::Named(n, _) if n == "handle" || n == "Retained" => 4,
                    _ => 0,
                }
            } else {
                crate::bytecode::ret_kind_of(&p.ret)
            };
            // DLL 导入必须以真实导出名调用：`.pnbi` 里 `raw` 的 `import` 与源码侧
            // `map` 名不同时，GetProcAddress 只能按 `import` 找符号。
            let name = if dll && !p.raw.import.is_empty() {
                p.raw.import.clone()
            } else {
                p.name.clone()
            };
            ProjInfo {
                name,
                abi: p.abi.clone(),
                module: p.module.clone(),
                ret_kind,
                conv: p.conv.clone(),
                ret_conv: p.ret_conv.clone(),
            }
        })
        .collect()
}
