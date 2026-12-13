//! 函数体检查：类型、线性性、guard 规则。作为 sema 的第二部分，与注册/解析阶段共用 World。

use super::*;

struct VarInfo {
    slot: u32,
    ty: Ty,
    mutable: bool,
    moved: bool,
    line: u32,
}

struct Checker<'a> {
    w: &'a mut World,
    mod_idx: usize,
    file: String,
    scopes: Vec<HashMap<String, VarInfo>>,
    locals: u32,
    ret: Ty,
    /// 当前 guard 展开层数：GF-E002 限两层，GF-W001 依层数判断清理路径。
    guard_depth: u32,
    /// 处于 `move` 前缀内部时为 1，用于抑制“跨作用域必须 move”的重复诊断。
    move_ctx: u32,
    /// 当前方法调用点的期望类型（`Ptr.new` 靠它定元素类型）。
    site_expected: Option<Ty>,
    /// 正在检查指针实参：此处的 `move` 是否让源失效，由 `ptr_consumes` 决定。
    ptr_arg: bool,
    /// 当前引用实参的 pointee 是 OS/内存资源：`move` 后源变量失效。
    ptr_consumes: bool,
    loops: u32,
    /// `Unsafe { … }` 嵌套深度。只有 > 0 时 `Ptr<T>` 才允许解引用、读写与算术；
    /// 出了这个区域一律 `PN-P401`。
    unsafe_depth: u32,
}

/// 检查一个函数体：建局部作用域、逐语句走、在返回点核对返回值与归属。
///
/// 错误不中断：一条语句错了记进 `World::diags` 后继续下一条，
/// 这样编辑器里能一次看到整个函数的所有问题。
pub fn check_fn(w: &mut World, mod_idx: usize, file: &str, gidx: u32, f: &mut FnDecl) {
    let fm = w.fns[gidx as usize].clone();
    let params = fm.params.clone();
    let mut c = Checker {
        w,
        mod_idx,
        file: file.to_string(),
        scopes: Vec::new(),
        locals: params.len() as u32,
        ret: fm.ret.clone(),
        guard_depth: 0,
        move_ctx: 0,
        site_expected: None,
        ptr_arg: false,
        ptr_consumes: false,
        loops: 0,
        unsafe_depth: 0,
    };
    let mut scope = HashMap::new();
    for (i, p) in params.iter().enumerate() {
        scope.insert(
            p.name.clone(),
            VarInfo {
                slot: i as u32,
                ty: p.ty.clone(),
                // 参数与局部绑定一样默认可写；取消 mut / 借用后不再区分。
                mutable: true,
                moved: false,
                line: p.line,
            },
        );
    }
    c.scopes.push(scope);
    let body_ty = c.check_block(&mut f.body, Some(fm.ret.clone()));
    if !c.compat(&body_ty, &fm.ret) && !(f.body.tail.is_none() && block_diverges(&f.body)) {
        let line = f.body.line;
        c.error(
            "PN-E002",
            line,
            format!(
                "函数 {} 的返回类型是 {}，函数体的值是 {}",
                f.name,
                fm.ret.display(),
                body_ty.display()
            ),
        );
    }
    let locals = c.locals;
    w.fns[gidx as usize].locals = locals;
}

/// 检查 `deinit`：只允许释放字段、不允许返回值、不允许逃逸 `self`。
///
/// 这条限制是环回收正确性的前提——析构里再存一个指向自己的引用，
/// 试删除就永远删不干净。
pub fn check_deinit(w: &mut World, mod_idx: usize, file: &str, gidx: u32, body: &mut Block) {
    let fm = w.fns[gidx as usize].clone();
    let mut c = Checker {
        w,
        mod_idx,
        file: file.to_string(),
        scopes: Vec::new(),
        locals: 1,
        ret: Ty::Unit,
        guard_depth: 0,
        move_ctx: 0,
        site_expected: None,
        ptr_arg: false,
        ptr_consumes: false,
        loops: 0,
        unsafe_depth: 0,
    };
    let mut scope = HashMap::new();
    if let Some(p) = fm.params.first() {
        scope.insert(
            p.name.clone(),
            VarInfo {
                slot: 0,
                ty: p.ty.clone(),
                mutable: true,
                moved: false,
                line: p.line,
            },
        );
    }
    c.scopes.push(scope);
    let _ = c.check_block(body, Some(Ty::Unit));
    let locals = c.locals;
    w.fns[gidx as usize].locals = locals;
}

impl<'a> Checker<'a> {
    fn error(&mut self, code: &'static str, line: u32, msg: impl Into<String>) {
        let f = self.file.clone();
        self.w.diags.push(Diag::error(code, &f, line, msg));
    }

    fn warn(&mut self, code: &'static str, line: u32, msg: impl Into<String>) {
        let f = self.file.clone();
        self.w.diags.push(Diag::warning(code, &f, line, msg));
    }

    fn new_slot(&mut self) -> u32 {
        let s = self.locals;
        self.locals += 1;
        s
    }

    fn get_var(&self, name: &str) -> Option<VarInfo> {
        for sc in self.scopes.iter().rev() {
            if let Some(v) = sc.get(name) {
                return Some(VarInfo {
                    slot: v.slot,
                    ty: v.ty.clone(),
                    mutable: v.mutable,
                    moved: v.moved,
                    line: v.line,
                });
            }
        }
        None
    }

    /// 变量所在作用域层的下标：0 是最外层。用于判断一次读取是否跨越了块边界。
    fn var_scope_index(&self, name: &str) -> Option<usize> {
        (0..self.scopes.len())
            .rev()
            .find(|&i| self.scopes[i].contains_key(name))
    }

    /// 引用/线性值离开自己所在的小作用域时，必须显式 `move`：语言不引入完整所有权
    /// 体系，但“一个句柄同时被两层块当作持有者”是真实存在的双所有者错误。
    fn needs_explicit_move(&self, ty: &Ty, name: &str) -> bool {
        if self.move_ctx > 0 {
            return false;
        }
        let Some(i) = self.var_scope_index(name) else {
            return false;
        };
        if i + 1 >= self.scopes.len() {
            return false;
        }
        self.w.is_linear(ty)
            || matches!(ty, Ty::Ptr(..))
            || matches!(ty, Ty::Named(n, _) if n == "View")
    }

    /// 引用实参的 pointee 是否是“引用类型”语义：`Retained<T>` / `View<T>` /
    /// `ptr<T>` / `weak<T>`。这类值 move 后源变量失效；`handle<T>` 是资源句柄，
    /// 仍由调用方持有并在作用域出口关闭，不因一次按地址调用被摘走。
    fn ref_pointee_is_resource(t: &Ty) -> bool {
        match t {
            Ty::Ptr(..) | Ty::Weak(..) => true,
            Ty::Named(n, _) => matches!(n.as_str(), "Retained" | "View" | "weak"),
            _ => false,
        }
    }

    fn mark_moved(&mut self, name: &str) {
        for sc in self.scopes.iter_mut().rev() {
            if let Some(v) = sc.get_mut(name) {
                v.moved = true;
                return;
            }
        }
    }

    fn linear(&self, t: &Ty) -> bool {
        self.w.is_linear(t)
    }

    fn compat(&self, actual: &Ty, expected: &Ty) -> bool {
        if actual == expected {
            return true;
        }
        match (actual, expected) {
            // 来源推断（A7）：投影/内建已经声明了拥有型角色（`Retained<T>`），源码那一侧
            // 只写 `handle<T>`。角色以来源为准，调用点不重复标注。
            (Ty::Named(a, aa), Ty::Named(b, ba))
                if b == "handle" && matches!(a.as_str(), "Retained" | "Pinned") =>
            {
                aa.len() == 1 && ba.len() == 1 && self.compat(&aa[0], &ba[0])
            }
            (Ty::Named(a, aa), Ty::Named(b, ba)) if a == "handle" && b == "handle" => {
                match (aa.first(), ba.first()) {
                    (Some(Ty::Named(an, _)), Some(Ty::Named(bn, _))) => {
                        if an == bn {
                            return true;
                        }
                        // family 归并（规范 5.2：同一对象族可统一关闭）
                        if let Some((_inner, h, abi)) = self.w.handle_of(actual) {
                            if let Some(f) = &h.family {
                                if f == bn || format!("{}.{}", abi, f) == *bn {
                                    return true;
                                }
                            }
                        }
                        false
                    }
                    _ => false,
                }
            }
            (Ty::Named(a, aa), Ty::Named(b, ba)) if a == "Result" && b == "Result" => {
                aa.len() == 2
                    && ba.len() == 2
                    && self.compat(&aa[0], &ba[0])
                    && self.compat(&aa[1], &ba[1])
            }
            (Ty::Named(a, aa), Ty::Named(b, ba)) if a == "Option" && b == "Option" => {
                aa.len() == 1 && ba.len() == 1 && self.compat(&aa[0], &ba[0])
            }
            // 引用只与同 pointee 的引用相容；除此之外不做隐式取址。
            (Ty::Ptr(a, _), Ty::Ptr(b, _)) => self.compat(a, b),
            (Ty::Prim(a), Ty::Prim(b)) => a == b,
            // 函数指针：callback 的 __func 可存进 ABI 的函数指针字段
            (Ty::Named(a, _), Ty::Prim(Prim::UIntPtr)) if a == "__func" => true,
            _ => false,
        }
    }

    fn is_place(e: &Expr) -> bool {
        matches!(e.kind, ExprKind::Path(_) | ExprKind::Field(_, _))
    }

    /// 引用型形参（投影的 `ptr<T>` / `ptr mut<T>`）的实参必须写成 `move 变量`：
    /// 地址交出去不转移所有权，但调用点必须显式声明“这块内存交给被调方用”。
    /// 函数签名里不写 move。
    fn require_ref_move(&mut self, a: &Expr, pname: &str, pty: &Ty) {
        if matches!(pty, Ty::Ptr(..))
            && Self::is_place(a)
            && !matches!(a.kind, ExprKind::Move(_))
        {
            let f = self.file.clone();
            let note = match pty {
                Ty::Ptr(inner, _) if Self::ref_pointee_is_resource(inner) => {
                    "引用指向 OS/内存资源：move 在调用点声明使用权移交，调用后源变量失效；签名里不写 move"
                }
                _ => "引用型形参按地址传递，`move` 只是调用点的显式声明；签名里不写 move",
            };
            self.w.diags.push(
                Diag::error(
                    "XL-E006",
                    &f,
                    a.line,
                    format!("引用型参数 `{pname}` 的实参缺少 move"),
                )
                .note(note)
                .remedy(format!("写成 `move {}`", Self::place_text(a))),
            );
        }
    }

    /// 诊断里显示实参的名字，字段链退化成 `<表达式>`。
    fn place_text(a: &Expr) -> String {
        match Self::root_var(a) {
            Some(n) => n.to_string(),
            None => "<表达式>".into(),
        }
    }

    fn root_var(e: &Expr) -> Option<&str> {
        match &e.kind {
            ExprKind::Path(segs) if segs.len() == 1 => Some(&segs[0]),
            ExprKind::Field(inner, _) => Self::root_var(inner),
            _ => None,
        }
    }

    fn check_block(&mut self, b: &mut Block, expected: Option<Ty>) -> Ty {
        self.scopes.push(HashMap::new());
        for s in &mut b.stmts {
            self.check_stmt(s);
        }
        let ty = match &mut b.tail {
            Some(t) => {
                let t = t.as_mut();
                self.infer(t, expected.as_ref())
            }
            None => Ty::Unit,
        };
        self.scopes.pop();
        ty
    }

    fn check_stmt(&mut self, s: &mut Stmt) {
        match s {
            Stmt::Let {
                name,
                mutable,
                ty,
                value,
                line,
                slot,
            } => {
                let declared = ty
                    .as_ref()
                    .map(|t| resolve_ty(self.w, self.mod_idx, t, &self.file.clone(), *line));
                *ty = declared.clone();
                let vt = match value {
                    Some(v) => {
                        // 先推导初值类型，再判断线性复制：早期实现先读 `v.ty`，
                        // 那时表达式还没定型，`let b = a` 会绕过线性检查。
                        if let Some(d) = &declared {
                            self.check_int_literal(v, d, *line);
                        }
                        let vt0 = self.infer(v, declared.as_ref());
                        if Self::is_place(v) && self.w.is_linear(&vt0) {
                            let f = self.file.clone();
                            let src = Self::place_text(v);
                            self.w.diags.push(
                                Diag::error(
                                    "PN-L301",
                                    &f,
                                    *line,
                                    format!("线性值 `{src}` 被非移交地复制到 `{name}`"),
                                )
                                .remedy(format!("写成 `let {name} = move {src};`；或让函数返回新值")),
                            );
                        }
                        // 纯视图（`View` / `ptr<T>`）是地址，同一小作用域内复制不需要 move；
                        // 但它被保存到更内层的作用域时，两层会同时认为这块地址归自己，
                        // 必须显式 move 说明“交给新作用域”。
                        if let Some(vn) = Self::root_var(v) {
                            let pure_ref = matches!(vt0, Ty::Ptr(..))
                                || matches!(&vt0, Ty::Named(n, _) if n == "View");
                            if pure_ref && self.needs_explicit_move(&vt0, vn) {
                                let f = self.file.clone();
                                self.w.diags.push(
                                    Diag::error(
                                        "XL-E007",
                                        &f,
                                        *line,
                                        format!("引用型值 `{vn}` 被保存到更内层的作用域且没有写 move"),
                                    )
                                    .remedy(format!(
                                        "写成 `let {name} = move {vn};`：引用不复制资源，缺的是显式位置转移"
                                    )),
                                );
                            }
                        }
                        vt0
                    }
                    None => declared.clone().unwrap_or(Ty::Unit),
                };
                // 无类型声明的推导结果留给 `pnb fix-let`：它据此把 `let x = e;`
                // 就地补成 `let x: T = e;`。`var` 同样落在这里，由 fix-let 按源码文本跳过。
                if declared.is_none() && value.is_some() {
                    self.w
                        .let_infer
                        .push((self.file.clone(), *line, name.clone(), vt.display()));
                }
                if let Some(d) = &declared {
                    if !self.compat(&vt, d) {
                        self.error(
                            "PN-E002",
                            *line,
                            format!(
                                "变量 {} 的标注类型是 {}，初始值是 {}",
                                name,
                                d.display(),
                                vt.display()
                            ),
                        );
                    }
                }
                let slot_v = self.new_slot();
                *slot = slot_v;
                // 来源推断（A7）：标注写 `handle<T>`、初值却是拥有型角色时，以来源为准。
                // 记回 `Stmt::Let` 的类型，代码生成据此选“出口关闭”还是“出口释放”。
                let role_from_origin = match (&declared, &vt) {
                    (Some(Ty::Named(d, _)), Ty::Named(v, _))
                        if d == "handle" && matches!(v.as_str(), "Retained" | "Pinned") =>
                    {
                        Some(vt.clone())
                    }
                    _ => None,
                };
                let ty_final = role_from_origin.clone().unwrap_or_else(|| {
                    declared.clone().unwrap_or_else(|| vt.clone())
                });
                if let Some(t) = role_from_origin {
                    *ty = Some(t);
                }
                if self.w.is_owned(&ty_final) {
                    // 拥有型值进入局部：所有权随之转移，无需额外计数
                }
                if self.guard_depth > 0 && self.w.has_deinit(&ty_final) {
                    self.error(
                        "GF-E003",
                        *line,
                        format!("guard 作用域内声明了带非平凡 deinit 的值 `{}`", name),
                    );
                }
                self.scopes.last_mut().unwrap().insert(
                    name.clone(),
                    VarInfo {
                        slot: slot_v,
                        ty: ty_final,
                        mutable: *mutable,
                        moved: false,
                        line: *line,
                    },
                );
            }
            Stmt::Assign {
                target,
                value,
                line,
            } => {
                if !Self::is_place(target) {
                    self.error("PN-E002", *line, "赋值左侧必须是局部变量或字段");
                }
                let tt = self.infer_place(target);
                let vt = self.infer(value, Some(&tt));
                self.check_int_literal(value, &tt, *line);
                if !self.compat(&vt, &tt) {
                    self.error(
                        "PN-E002",
                        *line,
                        format!(
                            "赋值的类型不匹配：目标是 {}，值是 {}",
                            tt.display(),
                            vt.display()
                        ),
                    );
                }
                // 线性值（handle / Retained / 含它们的 struct）赋值只能显式 move，
                // 否则旧值和目标槽位会同时指向同一份资源。
                if self.w.is_linear(&tt) && Self::is_place(value) && !matches!(value.kind, ExprKind::Move(_)) {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::error(
                            "PN-L301",
                            &f,
                            *line,
                            format!("线性值 `{}` 被直接赋值，旧槽位会失去所有权", tt.display()),
                        )
                        .remedy("写成 move <值>；或改用返回新值的函数"),
                    );
                }
            }
            Stmt::AssignOp {
                target,
                op,
                value,
                line,
            } => {
                if !Self::is_place(target) {
                    self.error("PN-E002", *line, "赋值左侧必须是局部变量或字段");
                }
                let tt = self.infer_place(target);
                let vt = self.infer(value, Some(&tt));
                self.check_int_literal(value, &tt, *line);
                if matches!(&tt, Ty::Named(n, _) if n == "WStr" || n == "String") && *op != "+" {
                    self.error(
                        "PN-E002",
                        *line,
                        format!("字符串的复合赋值只支持 `+=`，不支持 `{op}=`"),
                    );
                }
                if !self.compat(&vt, &tt) {
                    self.error(
                        "PN-E002",
                        *line,
                        format!(
                            "复合赋值的类型不匹配：目标是 {}，值是 {}",
                            tt.display(),
                            vt.display()
                        ),
                    );
                }
            }
            Stmt::Expr(e) => {
                self.infer(e, None);
            }
            Stmt::Try {
                body,
                catch_name,
                catch_block,
                finally,
                line,
                catch_slot,
            } => {
                let _ = self.check_block(body, None);
                if let Some(block) = catch_block {
                    self.scopes.push(HashMap::new());
                    let slot = self.new_slot();
                    *catch_slot = slot;
                    if let Some(name) = catch_name {
                        self.scopes.last_mut().unwrap().insert(
                            name.clone(),
                            VarInfo {
                                slot,
                                ty: Ty::named("WinError"),
                                mutable: false,
                                moved: false,
                                line: *line,
                            },
                        );
                    }
                    let _ = self.check_block(block, None);
                    self.scopes.pop();
                }
                if let Some(block) = finally {
                    let _ = self.check_block(block, None);
                }
            }
            Stmt::While { cond, body, line } => {
                let ct = self.infer(cond, Some(&Ty::Prim(Prim::Bool)));
                if !self.compat(&ct, &Ty::Prim(Prim::Bool)) {
                    self.error("PN-E002", *line, "while 条件必须是 bool");
                }
                self.loops += 1;
                let _ = self.check_block(body, None);
                self.loops -= 1;
            }
            Stmt::For {
                init,
                cond,
                step,
                body,
                line,
            } => {
                self.scopes.push(HashMap::new());
                if let Some(i) = init {
                    self.check_stmt(i);
                }
                if let Some(c) = cond {
                    let ct = self.infer(c, Some(&Ty::Prim(Prim::Bool)));
                    if !self.compat(&ct, &Ty::Prim(Prim::Bool)) {
                        self.error("PN-E002", *line, "for 条件必须是 bool");
                    }
                }
                self.loops += 1;
                let _ = self.check_block(body, None);
                self.loops -= 1;
                if let Some(s) = step {
                    self.check_stmt(s);
                }
                self.scopes.pop();
            }
            Stmt::DoWhile { body, cond, line } => {
                self.loops += 1;
                let _ = self.check_block(body, None);
                self.loops -= 1;
                let ct = self.infer(cond, Some(&Ty::Prim(Prim::Bool)));
                if !self.compat(&ct, &Ty::Prim(Prim::Bool)) {
                    self.error("PN-E002", *line, "do-while 条件必须是 bool");
                }
            }
            Stmt::Loop { body, line } => {
                let _ = line;
                self.loops += 1;
                let _ = self.check_block(body, None);
                self.loops -= 1;
            }
            // `Unsafe { … }`：进块开深度，出块关回去。里面允许 `Ptr<T>` 的解引用、
            // 读写与指针算术；出了这块，同样的写法就是 `PN-P401`。
            Stmt::Unsafe { body, line } => {
                let _ = line;
                self.unsafe_depth += 1;
                let _ = self.check_block(body, None);
                self.unsafe_depth -= 1;
            }
            Stmt::Return(v, line) => {
                if self.guard_depth > 0 {
                    self.warn(
                        "GF-W002",
                        *line,
                        "guard 体内不得 return（规范 7.6 其三：块值必须从块内产出，清理清单须可枚举）",
                    );
                }
                let rt = self.ret.clone();
                match v {
                    Some(e) => {
                        self.check_int_literal(e, &rt, *line);
                        let t = self.infer(e, Some(&rt));
                        if !self.compat(&t, &rt) {
                            self.error(
                                "PN-E002",
                                *line,
                                format!(
                                    "return 的类型是 {}，函数返回 {}",
                                    t.display(),
                                    rt.display()
                                ),
                            );
                        }
                    }
                    None => {
                        if !rt.is_unit() {
                            self.error("PN-E002", *line, "函数声明了非单位返回类型，return 缺少值");
                        }
                    }
                }
            }
            Stmt::Break(line) | Stmt::Continue(line) => {
                if self.loops == 0 {
                    self.error("PN-E002", *line, "break/continue 不在循环中");
                }
            }
        }
    }

    /// 以“场所”语义求值：字段读取不消耗对象，返回字段类型。
    fn infer_place(&mut self, e: &mut Expr) -> Ty {
        match &mut e.kind {
            ExprKind::Path(segs) => {
                if segs.len() == 1 {
                    let name = segs[0].clone();
                    if let Some(v) = self.get_var(&name) {
                        if v.moved {
                            let f = self.file.clone();
                            self.w.diags.push(
                                Diag::error(
                                    "PN-L304",
                                    &f,
                                    e.line,
                                    format!("使用了已移交的值 `{}`", name),
                                )
                                .remedy(
                                    "移交之后再使用同一线性值会重复转移；改为重新取得，或让函数返回新值",
                                ),
                            );
                        }
                        e.res = Some(Resolved::Local(v.slot));
                        e.ty = Some(v.ty.clone());
                        return v.ty;
                    }
                }
                
                self.infer(e, None)
            }
            _ => self.infer(e, None),
        }
    }

    fn infer(&mut self, e: &mut Expr, expected: Option<&Ty>) -> Ty {
        let t = self.infer_inner(e, expected);
        e.ty = Some(t.clone());
        t
    }

    fn infer_inner(&mut self, e: &mut Expr, expected: Option<&Ty>) -> Ty {
        // 字段读取先处理：需要同时写 e.res，不能与 match 的可变借用重叠。
        if let ExprKind::Field(obj, name) = &mut e.kind {
            let fname = name.clone();
            // `别名.CONST`：投影常量；`别名.Type`：类型引用
            if let ExprKind::Path(segs) = &obj.kind {
                if segs.len() == 1 {
                    if let Some(mi) = self.import_target(&segs[0]) {
                        if let Some(tid) = self.w.modules[mi].types.get(&fname).copied() {
                            e.res = Some(Resolved::TypeRef(tid));
                            return Ty::Named(self.w.types[tid as usize].name.clone(), Vec::new());
                        }
                        let cv = self.w.modules[mi].consts.get(&fname).copied();
                        let cs = self.w.modules[mi].const_strs.get(&fname).cloned();
                        let cw = self.w.modules[mi].const_wstrs.get(&fname).cloned();
                        if let Some(v) = cv {
                            e.res = Some(Resolved::ConstInt(v));
                            let ty = match expected {
                                Some(Ty::Prim(p)) if p.is_int() => Ty::Prim(*p),
                                Some(Ty::Prim(Prim::F64)) => Ty::Prim(Prim::F64),
                                Some(Ty::Prim(Prim::Bool)) => Ty::Prim(Prim::Bool),
                                _ => Ty::Prim(Prim::I32),
                            };
                            return ty;
                        }
                        if let Some(s) = cs {
                            e.res = Some(Resolved::ConstStr(s));
                            return Ty::named("String");
                        }
                        if let Some(units) = cw {
                            e.res = Some(Resolved::ConstWStr(units));
                            return Ty::named("WStr");
                        }
                    }
                }
            }
            let ot = self.infer(obj, None);
            let (ty, fidx) = self.field_lookup(&ot, &fname, e.line);
            e.res = fidx.map(Resolved::Field);
            return ty;
        }
        match &mut e.kind {
            ExprKind::Unit => Ty::Unit,
            ExprKind::Bool(_) => Ty::Prim(Prim::Bool),
            ExprKind::Int(_) => match expected {
                Some(Ty::Prim(p)) if p.is_int() => Ty::Prim(*p),
                Some(Ty::Prim(Prim::F64)) => Ty::Prim(Prim::F64),
                _ => Ty::Prim(Prim::I32),
            },
            ExprKind::UInt(_) => match expected {
                Some(Ty::Prim(p)) if p.is_int() => Ty::Prim(*p),
                Some(Ty::Prim(Prim::F64)) => Ty::Prim(Prim::F64),
                _ => Ty::Prim(Prim::U64),
            },
            ExprKind::Float(_) => match expected {
                Some(Ty::Prim(Prim::F32)) => Ty::Prim(Prim::F32),
                _ => Ty::Prim(Prim::F64),
            },
            ExprKind::Str(_) => Ty::named("String"),
            ExprKind::WStr(_) => Ty::named("WStr"),
            ExprKind::Interp(parts) => {
                for part in parts.iter_mut() {
                    if let InterpPart::Expr(x) = part {
                        self.infer(x, None);
                    }
                }
                Ty::named("WStr")
            }
            ExprKind::NoneLit => match expected {
                Some(t @ Ty::Named(n, _)) if n == "Option" => t.clone(),
                _ => {
                    self.error("PN-E002", e.line, "无法推断 None 的类型参数");
                    Ty::named("Option")
                }
            },
            ExprKind::Path(segs) => {
                let segs = segs.clone();
                self.resolve_path(&segs, e, expected)
            }
            ExprKind::Call {
                callee,
                args,
                method,
            } => {
                let m = *method;
                let mut a = std::mem::take(args);
                let t = self.check_call(callee, &mut a, m, expected, e.line);
                *args = a;
                t
            }
            ExprKind::Field(..) => Ty::Unit,
            ExprKind::StructLit { path, fields } => {
                let canon = self.resolve_type_path(path, e.line);
                let direct = canon
                    .as_ref()
                    .and_then(|c| self.w.type_by_name.get(c).copied());
                // 泛型 struct：字面量本身没有类型实参位，类型从目标类型（注解/形参）取得。
                let idx = match direct {
                    Some(i) => i,
                    None => {
                        let pname = path.join(".");
                        match generic_type_lookup(self.w, self.mod_idx, &pname) {
                            Some(tpl) => {
                                let t = self.w.gty_tpls[tpl as usize].clone();
                                let want = format!("{}.{}$", t.module, t.decl.name);
                                match expected {
                                    Some(Ty::Named(n, _)) if n.starts_with(&want) => {
                                        match self.w.type_by_name.get(n).copied() {
                                            Some(i) => i,
                                            None => return Ty::Unit,
                                        }
                                    }
                                    _ => {
                                        let f = self.file.clone();
                                        self.w.diags.push(
                                            Diag::error(
                                                "PN-E002",
                                                &f,
                                                e.line,
                                                format!(
                                                    "无法推断 `{}` 的类型参数",
                                                    t.decl.name
                                                ),
                                            )
                                            .remedy(format!(
                                                "给出目标类型，例如 `{}<{}> v = new {} {{ … }};`",
                                                t.decl.name,
                                                t.decl.type_params.join(", "),
                                                t.decl.name
                                            )),
                                        );
                                        return Ty::Unit;
                                    }
                                }
                            }
                            None => {
                                let f = self.file.clone();
                                let pname = path.join("::");
                                self.w.diags.push(Diag::error(
                                    "PN-E001",
                                    &f,
                                    e.line,
                                    format!("结构体字面量引用了未知类型 `{}`", pname),
                                ));
                                return Ty::Unit;
                            }
                        }
                    }
                };
                let meta = self.w.types[idx as usize].clone();
                if let TypeKind::Struct(defs) = &meta.kind {
                    for (fname, fval) in fields.iter_mut() {
                        match defs.iter().find(|d| &d.name == fname) {
                            Some(d) => {
                                let ft = d.ty.clone();
                                self.check_int_literal(fval, &ft, fval.line);
                                let vt = self.infer(fval, Some(&ft));
                                if !self.compat(&vt, &ft) {
                                    self.error(
                                        "PN-E002",
                                        fval.line,
                                        format!(
                                            "字段 {} 需要 {}，得到 {}",
                                            fname,
                                            ft.display(),
                                            vt.display()
                                        ),
                                    );
                                }
                            }
                            None => self.error(
                                "PN-E002",
                                fval.line,
                                format!("{} 没有字段 {}", meta.short, fname),
                            ),
                        }
                    }
                    for d in defs {
                        if !fields.iter().any(|(n, _)| *n == d.name) {
                            self.error(
                                "PN-E002",
                                e.line,
                                format!("结构体字面量缺少字段 {}", d.name),
                            );
                        }
                    }
                }
                e.res = Some(Resolved::TypeRef(idx));
                Ty::Named(meta.name.clone(), Vec::new())
            }
            ExprKind::Await(inner) => {
                let it = self.infer(inner, None);
                match &it {
                    Ty::Named(n, args) if n == "Task" && args.len() == 1 => args[0].clone(),
                    _ => {
                        self.error(
                            "PN-E002",
                            e.line,
                            format!("`await` 需要一个 Task<T>，得到 {}", it.display()),
                        );
                        Ty::Unit
                    }
                }
            }
            ExprKind::AwaitWithin { task, ms } => {
                let it = self.infer(task, None);
                let mt = self.infer(ms, Some(&Ty::Prim(Prim::I32)));
                if !matches!(mt, Ty::Prim(p) if p.is_int()) {
                    self.error("PN-E002", e.line, "`within` 后面要毫秒整数");
                }
                let payload = match &it {
                    Ty::Named(n, args) if n == "Task" && args.len() == 1 => args[0].clone(),
                    _ => {
                        self.error(
                            "PN-E002",
                            e.line,
                            format!("`await … within` 需要一个 Task<T>，得到 {}", it.display()),
                        );
                        Ty::Unit
                    }
                };
                // 超时不抛异常：结果类型是 Result<T, WinError>，和任务内部错误分得开。
                Ty::Named("Result".into(), vec![payload, Ty::Named("WinError".into(), vec![])])
            }
            ExprKind::Cancel(inner) => {
                let it = self.infer(inner, None);
                if !matches!(&it, Ty::Named(n, args) if n == "Task" && args.len() == 1) {
                    self.error(
                        "PN-E002",
                        e.line,
                        format!("`cancel` 需要一个 Task<T>，得到 {}", it.display()),
                    );
                }
                Ty::Unit
            }
            ExprKind::Unary { op, expr } => {
                let t = self.infer(expr, expected);
                match *op {
                    "-" => {
                        if !matches!(t, Ty::Prim(p) if p.is_int() || p.is_float()) {
                            self.error("PN-E002", e.line, "一元 `-` 不能作用于该类型");
                        }
                        t
                    }
                    "!" => {
                        if !self.compat(&t, &Ty::Prim(Prim::Bool)) {
                            self.error("PN-E002", e.line, "`!` 需要 bool");
                        }
                        Ty::Prim(Prim::Bool)
                    }
                    _ => Ty::Unit,
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let lt = self.infer(lhs, expected);
                let rt = self.infer(rhs, Some(&lt));
                match *op {
                    "==" | "!=" => {
                        // PB-W002：句柄与整数比较即伪值混淆
                        if self.w.handle_of(&lt).is_some() && matches!(rhs.kind, ExprKind::Int(_)) {
                            self.warn(
                                "PB-W002",
                                e.line,
                                "用整数与句柄比较：空值与失败值不是同一个值，(HANDLE)-1 同时是 INVALID_HANDLE_VALUE 与当前进程伪句柄",
                            );
                        }
                        if !self.compat(&rt, &lt) && !self.compat(&lt, &rt)
                            && !(matches!(lt, Ty::Prim(p) if p.is_int())
                                && matches!(rt, Ty::Prim(p) if p.is_int()))
                            {
                                self.error("PN-E002", e.line, "比较两侧类型不一致");
                            }
                        Ty::Prim(Prim::Bool)
                    }
                    "<" | "<=" | ">" | ">=" => {
                        if !matches!(lt, Ty::Prim(p) if p.is_int() || p.is_float())
                            && !matches!(lt, Ty::Named(..))
                        {
                            self.error("PN-E002", e.line, "比较运算需要标量");
                        }
                        Ty::Prim(Prim::Bool)
                    }
                    "&&" | "||" => {
                        if !self.compat(&lt, &Ty::Prim(Prim::Bool))
                            || !self.compat(&rt, &Ty::Prim(Prim::Bool))
                        {
                            self.error("PN-E002", e.line, "逻辑运算需要 bool");
                        }
                        Ty::Prim(Prim::Bool)
                    }
                    _ => {
                        // 规范 1.2 / 8.6 / 17.6：字符串只有一种拼接写法——模板串（或 text.Concat）。
                        // `+` 一律报错，`+=` 是复合赋值（原地追加，见 Stmt::AssignOp），不受此限；
                        // String（UTF-8）与 WStr（UTF-16）不隐式互转，混用本来也不允许。
                        let is_str =
                            |t: &Ty| matches!(t, Ty::Named(n, _) if n == "WStr" || n == "String");
                        if is_str(&lt) || is_str(&rt) {
                            let f = self.file.clone();
                            self.w.diags.push(
                                Diag::error(
                                    "PN-E002",
                                    &f,
                                    e.line,
                                    if *op == "+" {
                                        format!(
                                            "字符串不能用 `+` 拼接：{} 与 {}",
                                            lt.display(),
                                            rt.display()
                                        )
                                    } else {
                                        format!("字符串不支持 `{op}`：{} 与 {}", lt.display(), rt.display())
                                    },
                                )
                                .remedy(
                                    "写成模板串 `…${x}…`，或 text.Concat(a, b)；原地追加用 `+=`",
                                ),
                            );
                            return lt;
                        }
                        if !matches!(lt, Ty::Prim(p) if p.is_int() || p.is_float()) {
                            self.error("PN-E002", e.line, "算术运算需要标量");
                        }
                        lt
                    }
                }
            }
            ExprKind::If {
                cond,
                then_blk,
                else_blk,
            } => {
                let ct = self.infer(cond, Some(&Ty::Prim(Prim::Bool)));
                if !self.compat(&ct, &Ty::Prim(Prim::Bool)) {
                    self.error("PN-E002", e.line, "if 条件必须是 bool");
                }
                let t = self.check_block(then_blk, expected.cloned());
                match else_blk {
                    Some(el) => {
                        let et = self.infer(el, expected);
                        if !self.compat(&et, &t) {
                            self.error(
                                "PN-E002",
                                e.line,
                                format!("if 分支类型不一致：{} 与 {}", t.display(), et.display()),
                            );
                        }
                        t
                    }
                    None => {
                        if !t.is_unit() {
                            self.error("PN-E002", e.line, "if 表达式缺少 else 分支，却产生了值");
                        }
                        Ty::Unit
                    }
                }
            }
            ExprKind::Match { scrut, arms } => {
                let st = self.infer(scrut, None);
                let scrut_ty = scrut.ty.clone().unwrap_or(st.clone());
                let mut result: Option<Ty> = None;
                for arm in arms.iter_mut() {
                    let line = arm.line;
                    self.scopes.push(HashMap::new());
                    let mut binds = Vec::new();
                    let mut temps = Vec::new();
                    self.resolve_pat(&mut arm.pat);
                    let pat = &arm.pat;
                    self.bind_pattern(pat, &scrut_ty, &mut binds, &mut temps, 0, line);
                    arm.binds = binds;
                    arm.temps = temps;
                    let at = self.infer(&mut arm.body, expected.or(result.as_ref()));
                    self.scopes.pop();
                    match &result {
                        None => result = Some(at),
                        Some(r) => {
                            if !self.compat(&at, r) {
                                self.error(
                                    "PN-E002",
                                    arm.line,
                                    format!(
                                        "match 各分支类型不一致：{} 与 {}",
                                        r.display(),
                                        at.display()
                                    ),
                                );
                            }
                        }
                    }
                }
                result.unwrap_or(Ty::Unit)
            }
            ExprKind::Block(b) => self.check_block(b, expected.cloned()),
            ExprKind::Guard(b) => {
                if self.guard_depth >= 2 {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::error("GF-E002", &f, e.line, "guard 嵌套超过两层")
                            .remedy("去掉内层 guard；每层展开表都是故障语义的一道边界"),
                    );
                }
                // GF-E003：活着的非平凡值不得跨入 guard
                let mut bad: Vec<(String, u32)> = Vec::new();
                for sc in &self.scopes {
                    for (n, v) in sc {
                        if self.w.has_deinit(&v.ty) {
                            bad.push((n.clone(), v.line));
                        }
                    }
                }
                for (n, l) in bad {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::error(
                            "GF-E003",
                            &f,
                            l,
                            format!(
                                "展开路径上将执行 `{}` 的用户 deinit：该值不得跨入 guard 作用域",
                                n
                            ),
                        )
                        .remedy("把该值移出 guard，或使 deinit 平凡化"),
                    );
                }
                // GF-W001：guard 体内语句/分配过多
                let stmt_count = b.stmts.len();
                if stmt_count > 8 {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::warning(
                            "GF-W001",
                            &f,
                            e.line,
                            format!(
                                "guard 体内有 {} 条语句，展开路径上需要清理的值随之增加",
                                stmt_count
                            ),
                        )
                        .remedy("只包住无法在调用前验证的那一处调用，把业务逻辑移出 guard"),
                    );
                }
                self.guard_depth += 1;
                let inner = self.check_block(b, None);
                self.guard_depth -= 1;
                Ty::result(inner, Ty::named("Fault"))
            }
            ExprKind::Try(inner) => {
                let t = self.infer(inner, None);
                match &t {
                    Ty::Named(n, args) if n == "Result" && args.len() == 2 => {
                        let ok = args[0].clone();
                        let err = args[1].clone();
                        match &self.ret {
                            Ty::Named(rn, ra) if rn == "Result" && ra.len() == 2 => {
                                if !self.compat(&err, &ra[1]) {
                                    self.error(
                                        "PN-E002",
                                        e.line,
                                        format!(
                                            "`?` 的错误类型是 {}，函数返回的错误类型是 {}",
                                            err.display(),
                                            ra[1].display()
                                        ),
                                    );
                                }
                            }
                            _ => {
                                self.error("PN-E002", e.line, "`?` 只能出现在返回 Result 的函数中");
                            }
                        }
                        ok
                    }
                    _ => {
                        self.error("PN-E002", e.line, "`?` 的操作数必须是 Result");
                        Ty::Unit
                    }
                }
            }
            // `Clone x`：只有引用类型才有"复制一份"的意义。值类型（标量、bool、
            // unit）本来赋值即复制，写 Clone 是误解，直接报 PN-C801。
            ExprKind::Clone(inner) => {
                let t = self.infer(inner, expected);
                let copyable = match &t {
                    Ty::Named(n, _) => matches!(
                        n.as_str(),
                        "handle"
                            | "Handle"
                            | "String"
                            | "WStr"
                            | "List"
                            | "Dict"
                            | "Retained"
                            | "Weak"
                            | "weak"
                            | "View"
                            | "Pinned"
                            | "Root"
                    ),
                    Ty::Ptr(..) => true,
                    _ => false,
                };
                if !copyable {
                    self.error(
                        "PN-C801",
                        e.line,
                        format!(
                            "`Clone` 只用于引用类型（`Handle<T>`、`String`、`List`、`Dict`、类实例），`{}` 是值类型",
                            t.display()
                        ),
                    );
                }
                t
            }
            ExprKind::Move(inner) => {
                self.move_ctx += 1;
                let t = self.infer(inner, expected);
                self.move_ctx -= 1;
                // 多余 move：纯值（int32 / bool / 浮点）本来就是复制语义，没有所有权可交。
                // 指针实参处的 move 是“交地址”的声明，不算多余。
                if !self.ptr_arg && matches!(t, Ty::Prim(_)) {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::error(
                            "PN-L303",
                            &f,
                            inner.line,
                            format!("`move` 用在可复制的纯值 {} 上", t.display()),
                        )
                        .remedy("去掉 move：值类型按值复制，写 move 只会误导读代码的人"),
                    );
                }
                if let ExprKind::Path(segs) = &inner.kind {
                    if segs.len() == 1 {
                        // 纯视图（View）只是地址说明，源仍可再用；但引用实参指向
                        // OS/内存资源时，`move` 是移交使用权，源变量必须失效，
                        // 防止调用返回后继续按旧名字操作同一块资源。
                        if (self.linear(&t) || self.ptr_consumes)
                            && (!self.ptr_arg || self.ptr_consumes) {
                                self.mark_moved(&segs[0]);
                            }
                    }
                } else if let ExprKind::Field(..) = &inner.kind {
                    // 指针实参上的 `move` 只是“把这块地址交给你”的声明，不摘走字段；
                    // 只有在真正移交的上下文里，移出字段才是错误。
                    if !self.ptr_arg {
                        self.error(
                            "PN-E002",
                            e.line,
                            "不得从对象中移出字段值（字段的所有权属于宿主对象）",
                        );
                    }
                }
                t
            }
            ExprKind::Cast { expr, ty } => {
                let from = self.infer(expr, None);
                let to = resolve_ty(self.w, self.mod_idx, ty, &self.file.clone(), e.line);
                if !(matches!(from, Ty::Prim(p) if p.is_int() || p.is_float())
                    && matches!(to, Ty::Prim(p) if p.is_int() || p.is_float()))
                {
                    self.error("PN-E002", e.line, "as 只允许标量之间的显式转换");
                }
                to
            }
        }
    }

    fn field_lookup(&mut self, ot: &Ty, name: &str, line: u32) -> (Ty, Option<u32>) {
        let mut base = ot.clone();
        if let Ty::Ptr(inner, _) = &base {
            base = (**inner).clone();
        }
        match self.w.class(&base) {
            Class::Obj(idx) => {
                let meta = self.w.types[idx as usize].clone();
                if let TypeKind::Struct(fields) = &meta.kind {
                    if let Some((i, f)) = fields.iter().enumerate().find(|(_, f)| f.name == name) {
                        return (f.ty.clone(), Some(i as u32));
                    }
                }
                self.error("PN-E002", line, format!("{} 没有字段 {}", meta.short, name));
                (Ty::Unit, None)
            }
            _ => {
                self.error(
                    "PN-E002",
                    line,
                    format!("类型 {} 不能取字段 `{}`", base.display(), name),
                );
                (Ty::Unit, None)
            }
        }
    }

    fn resolve_type_path(&mut self, path: &[String], line: u32) -> Option<String> {
        if path.is_empty() {
            return None;
        }
        let name = &path[0];
        if path.len() == 1 {
            if let Some(idx) = self.w.modules[self.mod_idx].types.get(name) {
                return Some(self.w.types[*idx as usize].name.clone());
            }
            if BUILTIN_TYPES.contains(&name.as_str()) {
                return Some(name.clone());
            }
            let imports = self.w.modules[self.mod_idx].imports.clone();
            for (_a, target) in &imports {
                if let Some(tidx) = self.w.module_by_name.get(target) {
                    if let Some(idx) = self.w.modules[*tidx].types.get(name) {
                        return Some(self.w.types[*idx as usize].name.clone());
                    }
                }
            }
        }
        if path.len() == 2 {
            let alias = &path[0];
            let tname = &path[1];
            if let Some(mi) = self.import_target(alias) {
                if let Some(idx) = self.w.modules[mi].types.get(tname) {
                    return Some(self.w.types[*idx as usize].name.clone());
                }
            }
        }
        let _ = line;
        None
    }

    fn resolve_path(&mut self, segs: &[String], e: &mut Expr, expected: Option<&Ty>) -> Ty {
        // 源码库前缀：`M.命名空间.类` 里的 M 只是别名，真正解析的是它后面的段。
        // 剥掉前缀再走下面所有分支，库里的类型/函数就和普通模块一样被找到。
        if segs.len() >= 2 && self.w.lib_aliases.contains_key(&segs[0]) {
            let rest = &segs[1..];
            return self.resolve_path(rest, e, expected);
        }
        // 裸用库模块名（`Ns.Class` 而不是 `M.Ns.Class`）：能找到，但工程里可能还有
        // 同名模块，读代码的人分不清是哪个——只提示，不阻断。
        if segs.len() >= 2 && self.w.lib_modules.contains(&segs[0]) {
            let bare = segs[0].clone();
            let f = self.file.clone();
            self.w.diags.push(
                Diag::warning(
                    "PN-W804",
                    &f,
                    e.line,
                    format!("`{bare}` 是库别名引入的模块，建议写成 `别名.{bare}.…`"),
                )
                .remedy("写清是哪一份库：`M.命名空间.类`"),
            );
        }
        if segs.len() == 1 {
            let name = &segs[0];
            if let Some(v) = self.get_var(name) {
                if v.moved {
                    let f = self.file.clone();
                    self.w.diags.push(
                        Diag::error(
                            "PN-L304",
                            &f,
                            e.line,
                            format!("使用了已移交的值 `{}`", name),
                        )
                        .remedy("线性值移交后即失效；改为重新取得，或让函数返回新值"),
                    );
                }
                e.res = Some(Resolved::Local(v.slot));
                return v.ty;
            }
            if let Some(v) = self.w.modules[self.mod_idx].consts.get(name) {
                e.res = Some(Resolved::ConstInt(*v));
                return Ty::Prim(Prim::I32);
            }
            if let Some(s) = self.w.modules[self.mod_idx].const_strs.get(name) {
                e.res = Some(Resolved::ConstStr(s.clone()));
                return Ty::named("String");
            }
            if let Some(units) = self.w.modules[self.mod_idx].const_wstrs.get(name) {
                e.res = Some(Resolved::ConstWStr(units.clone()));
                return Ty::named("WStr");
            }
            if let Some(idx) = self.w.modules[self.mod_idx].fns.get(name) {
                e.res = Some(Resolved::Fn(*idx));
                return Ty::named("__func");
            }
            if let Some(canon) = self.resolve_type_path(segs, e.line) {
                if let Some(idx) = self.w.type_by_name.get(&canon) {
                    e.res = Some(Resolved::TypeRef(*idx));
                    return Ty::Named(canon, Vec::new());
                }
                return Ty::Named(canon, Vec::new());
            }
            let f = self.file.clone();
            // 指向 DLL 别名的名字不能当模块用：`User32.GetSystemMetrics(...)` 是 C# 的
            // DllImport 习惯，本语言里别名只是地址，函数要逐个 `import … from 别名` 进来。
            if self.w.dll_aliases.contains_key(name) {
                self.w.diags.push(
                    Diag::error(
                        "PN-R110",
                        &f,
                        e.line,
                        format!("`{name}` 是 DLL 地址别名，不能当模块点函数"),
                    )
                    .remedy(format!(
                        "逐个导入：`import 函数名 from {name} (类型 名) -> 返回类型 {{ 名: ABI 类型; }}`，之后直接写函数名"
                    )),
                );
                return Ty::Unit;
            }
            // 裸用库模块名：必须写成 `别名.模块.…`。
            if self.w.lib_modules.contains(name) {
                let f = self.file.clone();
                self.w.diags.push(
                    Diag::warning(
                        "PN-W804",
                        &f,
                        e.line,
                        format!("`{name}` 是路径别名引入的库模块，裸写没有归属"),
                    )
                    .remedy("写成 `别名.模块.成员`（别名就是 `type M = lib \"…\"` 里的 M）"),
                );
            }
            self.w.diags.push(
                Diag::error("PN-E001", &f, e.line, format!("无法解析名字 `{}`", name))
                    .remedy("检查拼写；局部变量、常量、类型、函数四类名字中均未找到"),
            );
            return Ty::Unit;
        }
        let first = segs[0].clone();
        let second = segs[1].clone();
        // 类型名？
        let mut tcanon: Option<String> = None;
        if let Some(idx) = self.w.modules[self.mod_idx].types.get(&first) {
            tcanon = Some(self.w.types[*idx as usize].name.clone());
        } else if BUILTIN_TYPES.contains(&first.as_str()) {
            tcanon = Some(first.clone());
        } else {
            let imports = self.w.modules[self.mod_idx].imports.clone();
            for (_a, target) in &imports {
                if let Some(tidx) = self.w.module_by_name.get(target) {
                    if let Some(idx) = self.w.modules[*tidx].types.get(&first) {
                        tcanon = Some(self.w.types[*idx as usize].name.clone());
                        break;
                    }
                }
            }
        }
        if let Some(canon) = tcanon {
            if let Some(idx) = self.w.type_by_name.get(&canon) {
                let meta = self.w.types[*idx as usize].clone();
                if let TypeKind::Enum(vs) = &meta.kind {
                    // 无载荷变体值 `Color::Red`：按变体下标解析，别退化成类型引用。
                    if let Some(pos) = vs.iter().position(|v| v.name == second) {
                        e.res = Some(Resolved::Variant(pos as u32));
                        return Ty::Named(canon, expected_enum_args(expected));
                    }
                }
                e.res = Some(Resolved::TypeRef(*idx));
                if let TypeKind::Enum(_) = meta.kind {
                    // 变体
                    return Ty::Named(canon, expected_enum_args(expected));
                }
                return Ty::Named(canon, Vec::new());
            }
            return Ty::Named(canon, Vec::new());
        }
        // 模块别名？
        let imports = self.w.modules[self.mod_idx].imports.clone();
        for (alias, target) in &imports {
            if alias == &first {
                if let Some(tidx) = self.w.module_by_name.get(target) {
                    if let Some(v) = self.w.modules[*tidx].consts.get(&second) {
                        e.res = Some(Resolved::ConstInt(*v));
                        return Ty::Prim(Prim::I32);
                    }
                    if let Some(s) = self.w.modules[*tidx].const_strs.get(&second) {
                        e.res = Some(Resolved::ConstStr(s.clone()));
                        return Ty::named("String");
                    }
                    if let Some(units) = self.w.modules[*tidx].const_wstrs.get(&second) {
                        e.res = Some(Resolved::ConstWStr(units.clone()));
                        return Ty::named("WStr");
                    }
                    if let Some(f) = self.w.modules[*tidx].fns.get(&second).copied() {
                        e.res = Some(Resolved::Fn(f));
                        return Ty::named("__func");
                    }
                    if let Some(p) = self.w.modules[*tidx].proj_fns.get(&second).copied() {
                        e.res = Some(Resolved::ProjFn(p));
                        return Ty::named("__func");
                    }
                }
            }
        }
        // 别名.枚举::变体（无载荷值，如 `math.Mode::Red`）
        if segs.len() == 3 {
            if let Some(mi) = self.import_target(&segs[0]) {
                if let Some(tid) = self.w.modules[mi].types.get(&segs[1]).copied() {
                    let meta = self.w.types[tid as usize].clone();
                    if let TypeKind::Enum(vs) = &meta.kind {
                        if let Some(pos) = vs.iter().position(|v| v.name == segs[2]) {
                            e.res = Some(Resolved::Variant(pos as u32));
                            return Ty::Named(meta.name.clone(), expected_enum_args(expected));
                        }
                    }
                }
            }
        }
        let f = self.file.clone();
        self.w.diags.push(
            Diag::error(
                "PN-E001",
                &f,
                e.line,
                format!("无法解析路径 `{}`", segs.join("::")),
            )
            .remedy("首段应为类型名、模块别名或变体所属枚举"),
        );
        Ty::Unit
    }

    fn check_call(
        &mut self,
        callee: &mut Expr,
        args: &mut [Expr],
        method: bool,
        expected: Option<&Ty>,
        line: u32,
    ) -> Ty {
        if method {
            // 方法调用里的 `Ptr.new` 要靠调用点的期望类型定元素类型；
            // check_method 没有 expected 形参，这里把期望塞进 Checker 现场。
            self.site_expected = expected.cloned();
            let t = self.check_method(callee, args, line);
            self.site_expected = None;
            return t;
        }
        let segs = match &callee.kind {
            ExprKind::Path(s) => s.clone(),
            _ => {
                self.error("PN-E002", line, "被调用者必须是函数名或路径");
                return Ty::Unit;
            }
        };
        // 五档内存管理里没有任何一档要求手写释放：
        // 本语言对象归 VERDICT/CORONA，外部托管归对方的 GC，句柄出作用域自动关。
        // 所以 `Free/Release/Dispose/Dealloc` 一律当场拦下——这是 M-906 的定义。
        if let Some(last) = segs.last() {
            if matches!(last.as_str(), "Free" | "Release" | "Dispose" | "Dealloc") {
                let f = self.file.clone();
                self.w.diags.push(
                    Diag::error(
                        "PN-M906",
                        &f,
                        line,
                        format!("`{last}`：语言的五档内存管理都不需要手写释放"),
                    )
                    .note("本语言对象由 VERDICT/CORONA 回收；外部托管对象由对方的 GC/引用计数管；句柄出作用域自动关闭")
                    .remedy("删掉这次调用；要提前还回去就把值 move 进更短的块"),
                );
                // 参数照常推断，避免连带出"类型未定"的噪声；
                // 然后直接收摊——这条错误已经说清该怎么做，不必再报"名字不存在"。
                for a in args.iter_mut() {
                    self.infer(a, None);
                }
                return Ty::Unit;
            }
        }
        // `Ptr.of(x)`：把一个值放进一格受管内存，拿到 `Ptr<T>`。
        // 只在 `Unsafe { … }` 里合法——安全的代码不应该看见地址。
        if segs.len() == 2 && segs[0] == "Ptr" && segs[1] == "of" {
            if self.unsafe_depth == 0 {
                self.error(
                    "PN-P401",
                    line,
                    "`Ptr.of` 只能在 `Unsafe { … }` 块里用：出了这块，代码不该看见地址",
                );
            }
            if args.len() != 1 {
                self.error("PN-E010", line, "`Ptr.of` 只接受一个值");
                return Ty::Unit;
            }
            let t = self.infer(&mut args[0], expected);
            callee.res = Some(Resolved::Builtin("ptr_of", None));
            return Ty::Ptr(Box::new(t), true);
        }
        // `Task.Delay(ms)`：协作式定时器。返回一个`Task<()>`，`await` 它就会让出
        // 当前任务直到 ms 毫秒之后。它不是一个"睡死整个线程"的 Sleep：其它任务照常
        // 被调度，只有这一个任务在等时间。这正是调度器里 sleepers 表的用途。
        if segs.len() == 2 && segs[0] == "Task" && segs[1] == "Delay" {
            if args.len() != 1 {
                self.error("PN-E010", line, "`Task.Delay` 只接受一个毫秒数");
                return Ty::Unit;
            }
            let t = self.infer(&mut args[0], Some(&Ty::Prim(Prim::I32)));
            if !matches!(t, Ty::Prim(p) if p.is_int()) {
                self.error(
                    "PN-E002",
                    line,
                    format!("`Task.Delay` 的毫秒数必须是整数，得到 {}", t.display()),
                );
            }
            callee.res = Some(Resolved::Builtin("task_delay", None));
            return Ty::generic("Task", vec![Ty::Unit]);
        }
        // 内建泛型容器构造：`List<int> xs = List::New();`
        // 元素/键值类型从左侧声明（expected）取得，因为当前语法没有
        // `new List<int>()` 这种表达式级类型实参。
        let is_list_new = (segs.len() == 1 && segs[0] == "List")
            || (segs.len() == 2 && segs[0] == "List" && segs[1] == "New");
        if is_list_new {
            if args.is_empty() {
                if let Some(Ty::Named(n, a)) = expected {
                    if n == "List" && a.len() == 1 {
                        callee.res = Some(Resolved::Builtin("list_new", None));
                        return Ty::Named("List".into(), a.clone());
                    }
                }
                self.error(
                    "PN-E010",
                    line,
                    "List::New 需要显式目标类型，例如 `List<int> xs = List::New();`",
                );
                return Ty::Unit;
            }
            self.error("PN-E010", line, "List::New 不接受参数");
            return Ty::Unit;
        }
        let is_dict_new = (segs.len() == 1 && segs[0] == "Dictionary")
            || (segs.len() == 2 && segs[0] == "Dictionary" && segs[1] == "New");
        if is_dict_new {
            if args.is_empty() {
                if let Some(Ty::Named(n, a)) = expected {
                    if n == "Dictionary" && a.len() == 2 {
                        callee.res = Some(Resolved::Builtin("dict_new", None));
                        return Ty::Named("Dictionary".into(), a.clone());
                    }
                }
                self.error("PN-E010", line, "Dictionary::New 需要显式目标类型，例如 `Dictionary<int, WStr> d = Dictionary::New();`");
                return Ty::Unit;
            }
            self.error("PN-E010", line, "Dictionary::New 不接受参数");
            return Ty::Unit;
        }
        // 内建自由函数
        match segs.as_slice() {
            [n] if n == "size_of" => {
                if args.len() != 1 {
                    self.error("PN-E010", line, "size_of 需要且仅需要一个类型参数");
                    return Ty::Prim(Prim::U32);
                }
                let t = self.infer(&mut args[0], None);
                let idx = match &args[0].res {
                    Some(Resolved::TypeRef(i)) => Some(*i),
                    _ => None,
                };
                if idx.is_none() {
                    let _ = t;
                    self.error("PN-E010", line, "size_of 的参数必须是类型名");
                }
                callee.res = Some(Resolved::Builtin("size_of", idx));
                return Ty::Prim(Prim::U32);
            }
            [n] if n == "callback" => {
                if args.len() != 1 {
                    self.error("PN-E010", line, "callback 需要且仅需要一个函数引用");
                } else {
                    let _ = self.infer(&mut args[0], None);
                    if !matches!(args[0].res, Some(Resolved::Fn(_))) {
                        self.error("PN-E010", line, "callback 的参数必须是本语言函数名");
                    }
                }
                // 函数指针就是函数下标本身：之前这里把 aux 丢掉，`callback(f)` 一律
                // 求值成 0，于是任何回调都会打到映像里第 0 号函数上（窗口过程往往正是
                // 这样变成“入口函数自己”，点一下按钮就重入一遍 Main）。
                let target = match args.first().map(|a| a.res.clone()) {
                    Some(Some(Resolved::Fn(f))) => Some(f),
                    _ => None,
                };
                callee.res = Some(Resolved::Builtin("callback", target));
                return Ty::named("__func");
            }
            [n] if n == "Ok" || n == "Err" || n == "Some" || n == "None" => {
                return self.check_builtin_variant(n, callee, args, expected, line);
            }
            _ => {}
        }
        // 模块别名.函数
        if segs.len() == 2 {
            let first = &segs[0];
            let second = &segs[1];
            let imports = self.w.modules[self.mod_idx].imports.clone();
            for (alias, target) in &imports {
                if alias == first {
                    if let Some(tidx) = self.w.module_by_name.get(target) {
                        if let Some(p) = self.w.modules[*tidx].proj_fns.get(second).copied() {
                            callee.res = Some(Resolved::ProjFn(p));
                            return self.check_args_against_proj(p, args, line);
                        }
                        if let Some(f) = self.w.modules[*tidx].fns.get(second).copied() {
                            callee.res = Some(Resolved::Fn(f));
                            return self.check_args_against_fn(f, args, line, false);
                        }
                        let gkey = format!("{}.{}", self.w.modules[*tidx].name, second);
                        if let Some(t) = self.w.generic_fns.get(&gkey).copied() {
                            return self.check_generic_call(t, callee, args, expected, line);
                        }
                    }
                }
            }
        }
        // 别名.类型::关联函数（`user.PAINTSTRUCT::zeroed()`）
        if segs.len() == 3 {
            let (alias, tname, assoc) = (segs[0].clone(), segs[1].clone(), segs[2].clone());
            if let Some(mi) = self.import_target(&alias) {
                if let Some(tid) = self.w.modules[mi].types.get(&tname).copied() {
                    let meta = self.w.types[tid as usize].clone();
                    if let TypeKind::Enum(vs) = &meta.kind {
                        if let Some(pos) = vs.iter().position(|v| v.name == assoc) {
                            let ty = Ty::Named(meta.name.clone(), Vec::new());
                            let payloads = self.variant_payloads(&ty, &assoc);
                            self.check_args_against_types(&payloads, args, line);
                            callee.res = Some(Resolved::Variant(pos as u32));
                            return ty;
                        }
                    }
                    if assoc == "zeroed" {
                        callee.res = Some(Resolved::Builtin("zeroed", Some(tid)));
                        if !args.is_empty() {
                            self.error("PN-E010", line, "zeroed 不接受参数");
                        }
                        return Ty::Named(meta.name.clone(), Vec::new());
                    }
                    if assoc == "with_capacity" {
                        callee.res = Some(Resolved::Builtin("with_capacity", Some(tid)));
                        self.check_args_against_types(&[Ty::Prim(Prim::U32)], args, line);
                        return Ty::Named(meta.name.clone(), Vec::new());
                    }
                    let key = format!("{}::{}", meta.short, assoc);
                    if let Some(f) = self.w.modules[mi].fns.get(&key).copied() {
                        callee.res = Some(Resolved::Fn(f));
                        return self.check_args_against_fn(f, args, line, false);
                    }
                }
            }
        }
        // 类型::关联函数 / 变体
        if segs.len() == 2 {
            let first = segs[0].clone();
            let second = segs[1].clone();
            // 枚举变体
            if let Some(canon) = self.resolve_type_path(std::slice::from_ref(&first), line) {
                if let Some(idx) = self.w.type_by_name.get(&canon).copied() {
                    let meta = self.w.types[idx as usize].clone();
                    if let TypeKind::Enum(vs) = &meta.kind {
                        if let Some(pos) = vs.iter().position(|v| v.name == second) {
                            callee.res = Some(Resolved::Variant(pos as u32));
                            let enum_ty = Ty::Named(canon.clone(), expected_enum_args(expected));
                            let payloads = self.variant_payloads(&enum_ty, &second);
                            self.check_args_against_types(&payloads, args, line);
                            return enum_ty;
                        }
                    }
                    // 关联函数
                    if second == "zeroed" {
                        callee.res = Some(Resolved::Builtin("zeroed", Some(idx)));
                        if !args.is_empty() {
                            self.error("PN-E010", line, "zeroed 不接受参数");
                        }
                        return Ty::Named(canon, Vec::new());
                    }
                    if second == "with_capacity"
                        && matches!(meta.short.as_str(), "WStrBuf" | "BytesMut" | "String")
                    {
                        callee.res = Some(Resolved::Builtin("with_capacity", Some(idx)));
                        self.check_args_against_types(&[Ty::Prim(Prim::U32)], args, line);
                        return Ty::Named(meta.short.clone(), Vec::new());
                    }
                    // impl 关联函数
                    let key = format!("{}::{}", meta.short, second);
                    if let Some(f) = self.w.modules[self.mod_idx].fns.get(&key).copied() {
                        let first_param_is_self = {
                            let fm = &self.w.fns[f as usize];
                            fm.params.first().map(|p| p.name == "self").unwrap_or(false)
                        };
                        if first_param_is_self {
                            self.error(
                                "PN-E010",
                                line,
                                format!("{}::{} 是实例方法，需要接收者", meta.short, second),
                            );
                        }
                        callee.res = Some(Resolved::Fn(f));
                        return self.check_args_against_fn(f, args, line, false);
                    }
                }
            }
            // 内建关联构造（返回 Ty，命中即返回）
            let builtin_ret: Option<Ty> = match (first.as_str(), second.as_str()) {
                ("handle", "null") => {
                    callee.res = Some(Resolved::Builtin("handle_null", None));
                    if !args.is_empty() {
                        self.error("PN-E010", line, "handle::null 不接受参数");
                    }
                    match expected {
                        Some(t @ Ty::Named(n, _)) if n == "handle" => Some(t.clone()),
                        // `weak<T>` 的空值也写 `null`：它在运行期就是“没有目标”，
                        // `upgrade()` 得到 `None`。不额外发明一个 WeakNull 字面量，
                        // 保持“空值只有一种写法”的口径。
                        Some(t @ Ty::Weak(_)) => {
                            callee.res = Some(Resolved::Builtin("weak_null", None));
                            Some(t.clone())
                        }
                        _ => {
                            self.error(
                                "PN-E002",
                                line,
                                "无法推断 handle::null 的句柄族，需要上下文类型",
                            );
                            Some(Ty::Unit)
                        }
                    }
                }
                ("Root", "pin") => {
                    callee.res = Some(Resolved::Builtin("root_pin", None));
                    if args.len() != 1 {
                        self.error("PN-E010", line, "Root::pin 需要一个参数");
                    } else {
                        let at = self.infer(&mut args[0], None);
                        match self.w.class(&at) {
                            Class::Obj(idx) => {
                                let f = self.file.clone();
                                self.w.exposures.push(Exposure {
                                    ty: idx,
                                    file: f,
                                    line,
                                });
                            }
                            _ => self.error(
                                "PN-E010",
                                line,
                                format!("Root::pin 只能作用于本语言对象，得到 {}", at.display()),
                            ),
                        }
                    }
                    Some(Ty::named("Root"))
                }
                ("Pinned", "new") => {
                    callee.res = Some(Resolved::Builtin("pinned_new", None));
                    if args.len() != 1 {
                        self.error("PN-E010", line, "Pinned::new 需要一个参数");
                        Some(Ty::Named("Pinned".into(), vec![Ty::Unit]))
                    } else {
                        let at = self.infer(&mut args[0], None);
                        if self.w.has_strong_ref(&at, 0) {
                            let f = self.file.clone();
                            self.w.diags.push(
                                Diag::error(
                                    "XL-E005",
                                    &f,
                                    line,
                                    format!(
                                        "Pinned<{}> 的字段闭包含强引用；内核持有地址期间无法追踪",
                                        at.display()
                                    ),
                                )
                                .remedy("把强引用字段移出该结构，或改用完成事件回收后再重建"),
                            );
                        }
                        Some(Ty::Named("Pinned".into(), vec![at]))
                    }
                }
                ("Ctx", "lparam") => {
                    callee.res = Some(Resolved::Builtin("ctx_lparam", None));
                    if args.len() != 1 {
                        self.error("PN-E010", line, "Ctx::lparam 需要一个参数");
                    } else {
                        let _ = self.infer(&mut args[0], None);
                    }
                    Some(Ty::Prim(Prim::IntPtr))
                }
                _ => None,
            };
            if let Some(t) = builtin_ret {
                return t;
            }
        }
        // 单段：本模块函数
        if segs.len() == 1 {
            if let Some(f) = self.w.modules[self.mod_idx].fns.get(&segs[0]).copied() {
                callee.res = Some(Resolved::Fn(f));
                return self.check_args_against_fn(f, args, line, false);
            }
            // 本模块内的 DllImport / 投影函数。
            if let Some(p) = self.w.modules[self.mod_idx].proj_fns.get(&segs[0]).copied() {
                callee.res = Some(Resolved::ProjFn(p));
                return self.check_args_against_proj(p, args, line);
            }
            // 本模块内的泛型函数模板：按实参推断类型参数后单态化。
            let gkey = format!("{}.{}", self.w.modules[self.mod_idx].name, segs[0]);
            if let Some(t) = self.w.generic_fns.get(&gkey).copied() {
                return self.check_generic_call(t, callee, args, expected, line);
            }
        }
        self.error(
            "PN-E001",
            line,
            format!("无法解析被调用者 `{}`", segs.join("::")),
        );
        Ty::Unit
    }

    /// 泛型函数调用：先从上下文（返回值目标类型）与实参推断类型参数，再单态化。
    /// 推断是“左到右边推边绑”的：前面的实参绑定过的类型变量，后面的实参就能收到
    /// 具体形参作为期望类型。
    fn check_generic_call(
        &mut self,
        tidx: u32,
        callee: &mut Expr,
        args: &mut [Expr],
        expected: Option<&Ty>,
        line: u32,
    ) -> Ty {
        let tpl = self.w.gfn_tpls[tidx as usize].clone();
        let names = tpl.decl.type_params.clone();
        let mut bind: HashMap<String, Ty> = HashMap::new();
        if let Some(exp) = expected {
            let _ = unify_tvars(&names, &mut bind, &tpl.decl.ret, exp);
        }
        if args.len() != tpl.decl.params.len() {
            self.error(
                "PN-E010",
                line,
                format!(
                    "调用 {} 的参数个数不符：需要 {} 个，实际 {} 个",
                    tpl.decl.name,
                    tpl.decl.params.len(),
                    args.len()
                ),
            );
        }
        let mut errs: Vec<(u32, String)> = Vec::new();
        for (i, a) in args.iter_mut().enumerate() {
            let pat = tpl
                .decl
                .params
                .get(i)
                .map(|p| p.ty.clone())
                .unwrap_or(Ty::Unit);
            let partial = subst_ty(&pat, &bind);
            let open = ty_has_var(&partial, &names);
            let at = self.infer(a, if open { None } else { Some(&partial) });
            if let Err(msg) = unify_tvars(&names, &mut bind, &pat, &at) {
                errs.push((a.line, format!("第 {} 个参数：{msg}", i + 1)));
            }
        }
        for (l, msg) in errs {
            self.error("PN-E002", l, msg);
        }
        let missing: Vec<String> = names
            .iter()
            .filter(|n| !bind.contains_key(*n))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let f = self.file.clone();
            self.w.diags.push(
                Diag::error(
                    "PN-E002",
                    &f,
                    line,
                    format!(
                        "无法推断泛型函数 {} 的类型参数：{}",
                        tpl.decl.name,
                        missing.join(", ")
                    ),
                )
                .remedy(
                    "让实参带上具体类型（例如先 `let x: int64 = …` 再传），或给接收表达式一个目标类型",
                ),
            );
            return Ty::Unit;
        }
        let targs: Vec<Ty> = names.iter().map(|n| bind[n].clone()).collect();
        let file = self.file.clone();
        match instantiate_fn(self.w, tidx, &targs, &file, line) {
            Some(idx) => {
                callee.res = Some(Resolved::Fn(idx));
                let fm = self.w.fns[idx as usize].clone();
                if fm.is_async {
                    return Ty::generic("Task", vec![fm.ret]);
                }
                fm.ret
            }
            None => Ty::Unit,
        }
    }

    fn check_builtin_variant(
        &mut self,
        name: &str,
        callee: &mut Expr,
        args: &mut [Expr],
        expected: Option<&Ty>,
        line: u32,
    ) -> Ty {
        let (enum_name, tag) = match name {
            "Ok" => ("Result", 0u32),
            "Err" => ("Result", 1),
            "Some" => ("Option", 1),
            "None" => ("Option", 0),
            _ => ("Result", 0),
        };
        let ty = match expected {
            Some(t @ Ty::Named(n, args))
                if n == enum_name && args.len() == (if enum_name == "Result" { 2 } else { 1 }) =>
            {
                t.clone()
            }
            _ => {
                self.error(
                    "PN-E002",
                    line,
                    format!("无法推断 {} 的类型参数，需要上下文类型", name),
                );
                Ty::Named(enum_name.into(), vec![Ty::Unit, Ty::named("WinError")])
            }
        };
        let payloads = self.variant_payloads(&ty, name);
        self.check_args_against_types(&payloads, args, line);
        callee.res = Some(Resolved::Variant(tag));
        ty
    }

    fn variant_payloads(&self, ty: &Ty, variant: &str) -> Vec<Ty> {
        match ty {
            Ty::Named(n, args) if n == "Result" => match variant {
                "Ok" => vec![args.first().cloned().unwrap_or(Ty::Unit)],
                "Err" => vec![args.get(1).cloned().unwrap_or(Ty::Unit)],
                _ => vec![],
            },
            Ty::Named(n, args) if n == "Option" => match variant {
                "Some" => vec![args.first().cloned().unwrap_or(Ty::Unit)],
                _ => vec![],
            },
            Ty::Named(n, _) if n == "Fault" => match variant {
                "Seh" => vec![Ty::Prim(Prim::U32)],
                "Cxx" => vec![Ty::named("String")],
                _ => vec![],
            },
            Ty::Named(n, args) => {
                if let Some(idx) = self.w.type_by_name.get(n) {
                    if let TypeKind::Enum(vs) = &self.w.types[*idx as usize].kind {
                        if let Some(v) = vs.iter().find(|v| v.name == variant) {
                            let _ = args;
                            return v.fields.iter().map(|(_, t)| t.clone()).collect();
                        }
                    }
                }
                vec![]
            }
            _ => vec![],
        }
    }

    fn check_args_against_types(&mut self, expected: &[Ty], args: &mut [Expr], line: u32) {
        if expected.is_empty() {
            for a in args.iter_mut() {
                self.infer(a, None);
            }
            return;
        }
        if expected.len() == 1 && expected[0].is_unit() {
            for a in args.iter_mut() {
                self.infer(a, Some(&Ty::Unit));
            }
            if args.len() > 1 {
                self.error(
                    "PN-E010",
                    line,
                    format!("该调用只接受一个 `()` 参数，实际有 {} 个", args.len()),
                );
            }
            return;
        }
        if args.len() != expected.len() {
            self.error(
                "PN-E010",
                line,
                format!(
                    "参数个数不符：需要 {} 个，实际 {} 个",
                    expected.len(),
                    args.len()
                ),
            );
        }
        for (i, a) in args.iter_mut().enumerate() {
            let exp = expected.get(i).cloned().unwrap_or(Ty::Unit);
            self.check_int_literal(a, &exp, line);
            let at = self.infer(a, Some(&exp));
            if !self.compat(&at, &exp) {
                self.error(
                    "PN-E010",
                    a.line,
                    format!(
                        "第 {} 个参数需要 {}，得到 {}",
                        i + 1,
                        exp.display(),
                        at.display()
                    ),
                );
            }
        }
    }

    fn check_args_against_fn(
        &mut self,
        fidx: u32,
        args: &mut [Expr],
        line: u32,
        skip_self: bool,
    ) -> Ty {
        let fm = self.w.fns[fidx as usize].clone();
        let file = self.file.clone();
        if let Some(msg) = &fm.attrs.obsolete {
            self.w.diags.push(
                Diag::warning(
                    "PN-W031",
                    &file,
                    line,
                    format!("{} 已标记 [Obsolete]：{msg}", fm.short),
                )
                .remedy("按提示换用新入口；此警告不影响构建"),
            );
        }
        if let Some(msg) = &fm.attrs.deprecated {
            self.w.diags.push(
                Diag::warning(
                    "PN-W032",
                    &file,
                    line,
                    format!("{} 已标记 [Deprecated]，即将移除：{msg}", fm.short),
                )
                .remedy("尽快迁移到替代 API"),
            );
        }
        let params: Vec<ParamMeta> = if skip_self {
            fm.params.iter().skip(1).cloned().collect()
        } else {
            fm.params.clone()
        };
        if args.len() != params.len() {
            self.error(
                "PN-E010",
                line,
                format!(
                    "调用 {} 的参数个数不符：需要 {} 个，实际 {} 个",
                    fm.short,
                    params.len(),
                    args.len()
                ),
            );
        }
        for (i, a) in args.iter_mut().enumerate() {
            if fm.attrs.not_null && matches!(a.kind, ExprKind::NoneLit) {
                let f = self.file.clone();
                self.w.diags.push(
                    Diag::error(
                        "PN-E030",
                        &f,
                        a.line,
                        format!("{} 标记 [NotNull]，第 {} 个实参不允许 null", fm.short, i + 1),
                    )
                    .remedy("传入真实值，或在调用前判空并走错误分支"),
                );
            }
            let p = match params.get(i) {
                Some(p) => p.clone(),
                None => continue,
            };
            self.check_int_literal(a, &p.ty, a.line);
            match p.mode {
                PassMode::Move => {
                    let is_move = matches!(a.kind, ExprKind::Move(_));
                    if !is_move && Self::is_place(a) {
                        let f = self.file.clone();
                        self.w.diags.push(
                            Diag::error(
                                "PN-L301",
                                &f,
                                a.line,
                                format!("参数 {} 按移交语义传递，调用处缺少 move", p.name),
                            )
                            .remedy("写成 move <值>；或让函数返回新值"),
                        );
                    }
                    let at = self.infer(a, Some(&p.ty));
                    if !self.compat(&at, &p.ty) {
                        self.error(
                            "PN-E010",
                            a.line,
                            format!(
                                "参数 {} 需要 {}，得到 {}",
                                p.name,
                                p.ty.display(),
                                at.display()
                            ),
                        );
                    }
                }
                PassMode::Ptr => {
                    // 引用型参数：按 pointee 检查实参，且调用点必须写 `move 变量`。
                    self.require_ref_move(a, &p.name, &p.ty);
                    let want = match &p.ty {
                        Ty::Ptr(inner, _) => (**inner).clone(),
                        other => other.clone(),
                    };
                    let old_arg = self.ptr_arg;
                    let old_consumes = self.ptr_consumes;
                    self.ptr_arg = true;
                    self.ptr_consumes = Self::ref_pointee_is_resource(&want);
                    let at = self.infer(a, Some(&want));
                    self.ptr_arg = old_arg;
                    self.ptr_consumes = old_consumes;
                    if !self.compat(&at, &want) {
                        self.error(
                            "PN-E010",
                            a.line,
                            format!(
                                "参数 {} 是引用类型，需要 move {}，得到 {}",
                                p.name,
                                want.display(),
                                at.display()
                            ),
                        );
                    }
                }
                PassMode::Value => {
                    let at = self.infer(a, Some(&p.ty));
                    if self.w.is_linear(&at) && Self::is_place(a) {
                        let f = self.file.clone();
                        self.w.diags.push(
                            Diag::error(
                                "PN-L301",
                                &f,
                                a.line,
                                format!("线性值 `{}` 被按值复制", p.name),
                            )
                            .remedy("补 move；或让函数返回新值"),
                        );
                    }
                    if !self.compat(&at, &p.ty) {
                        self.error(
                            "PN-E010",
                            a.line,
                            format!(
                                "参数 {} 需要 {}，得到 {}",
                                p.name,
                                p.ty.display(),
                                at.display()
                            ),
                        );
                    }
                }
            }
        }
        if fm.is_async {
            // 调用 async fn 不执行函数体，只建一个任务：类型是 Task<返回类型>。
            return Ty::generic("Task", vec![fm.ret]);
        }
        fm.ret
    }

    fn check_args_against_proj(&mut self, pidx: u32, args: &mut [Expr], line: u32) -> Ty {
        let pm = self.w.proj_fns[pidx as usize].clone();
        if args.len() != pm.params.len() {
            self.error(
                "PN-E010",
                line,
                format!(
                    "调用 {} 的参数个数不符：需要 {} 个，实际 {} 个",
                    pm.name,
                    pm.params.len(),
                    args.len()
                ),
            );
        }
        for (i, a) in args.iter_mut().enumerate() {
            let p = match pm.params.get(i) {
                Some(p) => p.clone(),
                None => continue,
            };
            self.check_int_literal(a, &p.ty, a.line);
            match p.mode {
                PassMode::Move => {
                    if !matches!(a.kind, ExprKind::Move(_)) && Self::is_place(a) {
                        let f = self.file.clone();
                        self.w.diags.push(
                            Diag::error(
                                "PN-L301",
                                &f,
                                a.line,
                                format!("参数 {} 按移交语义传递，调用处缺少 move", p.name),
                            )
                            .remedy("写成 move <值>"),
                        );
                    }
                    let at = self.infer(a, Some(&p.ty));
                    if !self.compat(&at, &p.ty) {
                        let is_pseudo = matches!(self.w.class(&at), Class::Handle { .. })
                            && self
                                .w
                                .handle_of(&at)
                                .map(|(i, _, _)| i)
                                .unwrap_or_default()
                                .ends_with(".Pseudo");
                        if is_pseudo {
                            let f = self.file.clone();
                            self.w.diags.push(
                                Diag::error(
                                    "XL-E002",
                                    &f,
                                    a.line,
                                    format!("伪句柄被当作可关闭句柄传给 {}", p.name),
                                )
                                .note("(HANDLE)-1 同时是 INVALID_HANDLE_VALUE 与 GetCurrentProcess() 伪句柄，数值不能作为判据")
                                .remedy("改用 handle<Pseudo>；删除关闭动作"),
                            );
                        } else {
                            self.error(
                                "PN-E010",
                                a.line,
                                format!(
                                    "参数 {} 需要 {}，得到 {}",
                                    p.name,
                                    p.ty.display(),
                                    at.display()
                                ),
                            );
                        }
                    }
                }
                PassMode::Ptr => {
                    // 引用型参数：按 pointee 检查实参，且调用点必须写 `move 变量`。
                    self.require_ref_move(a, &p.name, &p.ty);
                    let want = match &p.ty {
                        Ty::Ptr(inner, _) => (**inner).clone(),
                        other => other.clone(),
                    };
                    let old_arg = self.ptr_arg;
                    let old_consumes = self.ptr_consumes;
                    self.ptr_arg = true;
                    self.ptr_consumes = Self::ref_pointee_is_resource(&want);
                    let at = self.infer(a, Some(&want));
                    self.ptr_arg = old_arg;
                    self.ptr_consumes = old_consumes;
                    if !self.compat(&at, &want) {
                        self.error(
                            "PN-E010",
                            a.line,
                            format!(
                                "参数 {} 是引用类型，需要 move {}，得到 {}",
                                p.name,
                                want.display(),
                                at.display()
                            ),
                        );
                    }
                }
                PassMode::Value => {
                    let at = self.infer(a, Some(&p.ty));
                    if !self.compat(&at, &p.ty) {
                        self.error(
                            "PN-E010",
                            a.line,
                            format!(
                                "参数 {} 需要 {}，得到 {}",
                                p.name,
                                p.ty.display(),
                                at.display()
                            ),
                        );
                    }
                }
            }
        }
        // map 的返回类型是语义结果
        let ret = pm.ret.clone();
        let _ = &pm.map;
        ret
    }

    fn check_method(&mut self, callee: &mut Expr, args: &mut [Expr], line: u32) -> Ty {
        let (recv, name) = match &mut callee.kind {
            ExprKind::Field(r, n) => (r.as_mut(), n.clone()),
            _ => {
                self.error("PN-E002", line, "方法调用形式错误");
                return Ty::Unit;
            }
        };
        // `Ptr.of(v)`：parser 把 `A.b(x)` 统一建成方法调用，所以这里也要认一次。
        if let ExprKind::Path(segs) = &recv.kind {
            if segs.len() == 1 && segs[0] == "Ptr" && name == "of" {
                if self.unsafe_depth == 0 {
                    self.error(
                        "PN-P401",
                        line,
                        "`Ptr.of` 只能在 `Unsafe { … }` 块里用：出了这块，代码不该看见地址",
                    );
                }
                if args.len() != 1 {
                    self.error("PN-E010", line, "`Ptr.of` 只接受一个值");
                    return Ty::Unit;
                }
                let t = self.infer(&mut args[0], None);
                callee.res = Some(Resolved::Builtin("ptr_of", None));
                return Ty::Ptr(Box::new(t), true);
            }
            // `Ptr.new(n)`：开 n 格连续缓冲。元素类型只能从左侧声明取
            // （`Ptr<int32, mut> p = Ptr.new(8);`），语法里没有表达式级类型实参。
            if segs.len() == 1 && segs[0] == "Ptr" && name == "new" {
                if self.unsafe_depth == 0 {
                    self.error(
                        "PN-P401",
                        line,
                        "`Ptr.new` 只能在 `Unsafe { … }` 块里用：出了这块，代码不该看见地址",
                    );
                }
                if args.len() != 1 {
                    self.error("PN-E010", line, "`Ptr.new` 只接受一个格数");
                    return Ty::Unit;
                }
                self.check_int_literal(&args[0], &Ty::Prim(Prim::I32), line);
                self.infer(&mut args[0], Some(&Ty::Prim(Prim::I32)));
                // 元素类型从左侧声明取：`Ptr<int32, mut> p = Ptr.new(8);`
                let want = self.site_expected.clone();
                match want {
                    Some(Ty::Ptr(inner, mutable)) => {
                        callee.res = Some(Resolved::Builtin("ptr_new", None));
                        return Ty::Ptr(inner.clone(), mutable);
                    }
                    _ => {
                        self.error(
                            "PN-E010",
                            line,
                            "`Ptr.new` 需要显式目标类型，例如 `Ptr<int32, mut> p = Ptr.new(8);`",
                        );
                        return Ty::Unit;
                    }
                }
            }
        }
        // `别名.fn(...)`：投影函数（parser 把 `a.b(x)` 统一建成方法调用）
        if let ExprKind::Path(segs) = &recv.kind {
            if segs.len() == 1 {
                if let Some(mi) = self.import_target(&segs[0]) {
                    if let Some(pf) = self.w.modules[mi].proj_fns.get(&name).copied() {
                        callee.res = Some(Resolved::ProjFn(pf));
                        let ret = self.w.proj_fns[pf as usize].ret.clone();
                        self.check_args_against_proj(pf, args, line);
                        return ret;
                    }
                    if let Some(f) = self.w.modules[mi].fns.get(&name).copied() {
                        callee.res = Some(Resolved::Fn(f));
                        return self.check_args_against_fn(f, args, line, false);
                    }
                }
            }
            // `类型::方法(...)` / `类型.方法(...)`：静态调用。类型名不是值，
            // 不能按实例方法省略第一个参数，否则带参数的静态方法永远对不上。
            let ty_seg = segs.last().cloned().unwrap_or_default();
            if let Some(idx) = self.type_named(&ty_seg) {
                let key = format!("{}::{}", self.w.types[idx as usize].short, name);
                if let Some(f) = self.w.modules[self.mod_idx].fns.get(&key).copied() {
                    callee.res = Some(Resolved::Fn(f));
                    return self.check_args_against_fn(f, args, line, false);
                }
                for mi in 0..self.w.modules.len() {
                    if let Some(f) = self.w.modules[mi].fns.get(&key).copied() {
                        callee.res = Some(Resolved::Fn(f));
                        let ret = self.w.fns[f as usize].ret.clone();
                        self.check_args_against_fn(f, args, line, false);
                        return ret;
                    }
                }
            }
        }
        let rt = self.infer(recv, None);
        // `Ptr<T>` 的四个操作。它们是唯一"看着像方法、实际在动内存"的调用，
        // 所以必须逐个检查 `Unsafe` 边界：外面写 `p.read()` 直接 PN-P401。
        if let Ty::Ptr(inner, mutable) = &rt {
            let some_ptr_method = matches!(
                name.as_str(),
                "read" | "write" | "at" | "add" | "is_null" | "addr"
            );
            if some_ptr_method {
                if self.unsafe_depth == 0 {
                    self.error(
                        "PN-P401",
                        line,
                        format!(
                            "`Ptr::{name}` 只能在 `Unsafe {{ … }}` 块里调用；安全区里拿到的是 `Handle<T>` 或普通值"
                        ),
                    );
                }
                let inner_ty = (**inner).clone();
                let is_mut = *mutable;
                callee.res = Some(Resolved::Builtin(match name.as_str() {
                    "read" => "ptr_read",
                    "write" => "ptr_write",
                    "at" => "ptr_at",
                    "add" => "ptr_add",
                    "is_null" => "ptr_is_null",
                    _ => "ptr_addr",
                }, None));
                return match name.as_str() {
                    "read" | "at" => inner_ty,
                    "write" => {
                        if !is_mut {
                            self.error(
                                "PN-P401",
                                line,
                                "`Ptr<T>` 是不可写的：要写就声明成 `Ptr<T, mut>`",
                            );
                        }
                        if args.len() != 1 {
                            self.error("PN-E010", line, "`Ptr.write` 只接受一个值");
                        } else {
                            let at = inner_ty.clone();
                            self.check_int_literal(&args[0], &at, line);
                            self.infer(&mut args[0], Some(&at));
                        }
                        Ty::Unit
                    }
                    "add" => {
                        if args.len() != 1 {
                            self.error("PN-E010", line, "`Ptr.add` 只接受一个偏移量");
                        }
                        Ty::Ptr(Box::new(inner_ty), is_mut)
                    }
                    "is_null" => Ty::Prim(Prim::Bool),
                    _ => Ty::Prim(Prim::UIntPtr),
                };
            }
        }
        let base = match &rt {
            Ty::Ptr(inner, _) => (**inner).clone(),
            _ => rt.clone(),
        };
        if matches!(&base, Ty::Named(n, _) if n == "String" || n == "WStr") {
            return self.check_string_method(callee, name.as_str(), args, line);
        }
        // `Task.Delay(ms)`：`Task` 在这里只是一个"命名空间式"的类型名，没有实例，
        // 所以它走的是方法分派这条路（`Task.Delay`）。返回 `Task<()>`，
        // 用户拿 `await` 去等；真正的计时在调度器 sleepers 表里。
        if name == "Delay" && matches!(&base, Ty::Named(n, a) if n == "Task" && a.is_empty()) {
            if args.len() != 1 {
                self.error("PN-E010", line, "`Task.Delay` 只接受一个毫秒数");
                return Ty::Unit;
            }
            let t = self.infer(&mut args[0], Some(&Ty::Prim(Prim::I32)));
            if !matches!(t, Ty::Prim(p) if p.is_int()) {
                self.error(
                    "PN-E002",
                    line,
                    format!("`Task.Delay` 的毫秒数必须是整数，得到 {}", t.display()),
                );
            }
            callee.res = Some(Resolved::Builtin("task_delay", None));
            return Ty::generic("Task", vec![Ty::Unit]);
        }
        match self.w.class(&base) {
            Class::Weak => {
                if name == "upgrade" {
                    let inner = match base {
                        Ty::Weak(i) => *i,
                        _ => Ty::Unit,
                    };
                    callee.res = Some(Resolved::Upgrade);
                    // `upgrade()` 的静态类型是 `Option<T>` 而不是 `Option<Retained<T>>`：
                    // `Retained` 已经退出源码（规范 5.2 说角色由编译器推断），再让返回值
                    // 顶着一个写不出来的类型，用户就没法 `let o: Option<T>` 接住它。
                    // 运行期行为不变：upgrade 先补一次强计数（见 vm 的 BuiltinOp::Upgrade），
                    // 结果按普通值在作用域出口释放，进出平衡。
                    return Ty::option(inner);
                }
                self.error(
                    "PN-E002",
                    line,
                    format!("弱引用没有方法 `{}`（只有 upgrade）", name),
                );
                Ty::Unit
            }
            Class::Retained => {
                if name == "clone" {
                    callee.res = Some(Resolved::Builtin("retained_clone", None));
                    if !args.is_empty() {
                        self.error("PN-E010", line, "Retained::clone 不接受参数");
                    }
                    return rt.clone();
                }
                if name == "downgrade" {
                    callee.res = Some(Resolved::Builtin("retained_downgrade", None));
                    if !args.is_empty() {
                        self.error("PN-E010", line, "Retained::downgrade 不接受参数");
                    }
                    let inner = match &base {
                        Ty::Named(n, a) if n == "Retained" && a.len() == 1 => a[0].clone(),
                        _ => Ty::Unit,
                    };
                    return Ty::Weak(Box::new(inner));
                }
                self.error(
                    "PN-E002",
                    line,
                    format!("Retained 没有方法 `{}`（只有 clone / downgrade）", name),
                );
                Ty::Unit
            }
            Class::Pinned => {
                if name == "raw" {
                    callee.res = Some(Resolved::Builtin("pinned_raw", None));
                    return Ty::Prim(Prim::UIntPtr);
                }
                self.error(
                    "PN-E002",
                    line,
                    format!("Pinned 没有方法 `{}`（只有 raw）", name),
                );
                Ty::Unit
            }
            Class::Root => {
                if name == "unpin" {
                    callee.res = Some(Resolved::Builtin("root_unpin", None));
                    return Ty::Unit;
                }
                if name == "raw" {
                    callee.res = Some(Resolved::Builtin("root_raw", None));
                    return Ty::Prim(Prim::UIntPtr);
                }
                self.error("PN-E002", line, format!("Root 令牌没有方法 `{}`", name));
                Ty::Unit
            }
            Class::List(elem) => self.check_list_method(callee, &name, &elem, args, line),
            Class::Dict(k, v) => self.check_dict_method(callee, &name, &k, &v, args, line),
            Class::Obj(idx) => {
                let meta = self.w.types[idx as usize].clone();
                let key = format!("{}::{}", meta.short, name);
                if let Some(f) = self.w.modules[self.mod_idx].fns.get(&key).copied() {
                    callee.res = Some(Resolved::Fn(f));
                    // 静态方法（首参不是 self）不能省略参数；实例方法才跳过 self。
                    let takes_self = Self::takes_self(self.w, f);
                    return self.check_args_against_fn(f, args, line, takes_self);
                }
                // 尝试任何模块中的同名 impl
                for mi in 0..self.w.modules.len() {
                    if let Some(f) = self.w.modules[mi].fns.get(&key).copied() {
                        callee.res = Some(Resolved::Fn(f));
                        let takes_self = Self::takes_self(self.w, f);
                        let ret = self.w.fns[f as usize].ret.clone();
                        self.check_args_against_fn(f, args, line, takes_self);
                        return ret;
                    }
                }
                // 普通对象自带一个方法：`downgrade()` → `weak<T>`。
                // 没有它，`weak<T>` 在源码里就没有任何合法来源（唯一的工厂
                // 原本是 `Retained::downgrade`，而 `Retained` 已经不许写进源码），
                // 类型系统支持弱引用就等于白支持。运行期等价于 RetainedDowngrade：
                // 只把对象 id 包进一个 Weak 单元，不加计数、不延长生命周期。
                if name == "downgrade" {
                    if !args.is_empty() {
                        self.error("PN-E010", line, "downgrade 不接受参数");
                    }
                    callee.res = Some(Resolved::Builtin("retained_downgrade", None));
                    return Ty::Weak(Box::new(rt.clone()));
                }
                self.error(
                    "PN-E002",
                    line,
                    format!("类型 {} 没有方法 `{}`", meta.short, name),
                );
                Ty::Unit
            }
            Class::Handle { .. } => {
                self.error("PN-E002", line, format!("句柄没有方法 `{}`", name));
                Ty::Unit
            }
            _ => {
                self.error(
                    "PN-E002",
                    line,
                    format!("类型 {} 没有方法 `{}`", rt.display(), name),
                );
                Ty::Unit
            }
        }
    }

    fn check_int_literal(&mut self, e: &Expr, want: &Ty, line: u32) {
        if let (ExprKind::Int(v), Ty::Prim(p)) = (&e.kind, want) {
            if p.is_int() && !p.fits_i64(*v) {
                self.error(
                    "PN-E002",
                    line,
                    format!(
                        "整数字面量 {} 超出 {} 的表示范围",
                        v,
                        p.name()
                    ),
                );
            }
            return;
        }
        if let (ExprKind::UInt(v), Ty::Prim(p)) = (&e.kind, want) {
            if p.is_int() && !p.fits_u64(*v) {
                self.error(
                    "PN-E002",
                    line,
                    format!(
                        "整数字面量 {} 超出 {} 的表示范围",
                        v,
                        p.name()
                    ),
                );
            }
            return;
        }
        // 负数字面量在 AST 里是 `-` + 正字面量；`let x:uint32 = -1` 这类
        // 写法不能静默回绕成 4294967295，也不能让 int8 的 -129 混过去。
        if let ExprKind::Unary { op, expr } = &e.kind {
            if *op == "-" {
                // 正字面量的量级统一按 u128 比：(Int 的绝对值, UInt 的值)。
                let mag: Option<u128> = match &expr.kind {
                    ExprKind::Int(m) => Some((*m as i128).unsigned_abs()),
                    ExprKind::UInt(m) => Some(*m as u128),
                    _ => None,
                };
                if let Some(mag) = mag {
                    let bad = match want {
                        Ty::Prim(Prim::U8)
                        | Ty::Prim(Prim::U16)
                        | Ty::Prim(Prim::U32)
                        | Ty::Prim(Prim::U64)
                        | Ty::Prim(Prim::UIntPtr) => true,
                        Ty::Prim(Prim::I8) => mag > 128,
                        Ty::Prim(Prim::I16) => mag > 32768,
                        Ty::Prim(Prim::I32) => mag > 2_147_483_648,
                        // i64 的负数下限是 2^63；再大一位就溢出了。
                        Ty::Prim(Prim::I64) | Ty::Prim(Prim::IntPtr) => {
                            mag > 9_223_372_036_854_775_808
                        }
                        _ => false,
                    };
                    if bad {
                        self.error(
                            "PN-E002",
                            line,
                            format!(
                                "负整数字面量 -{} 超出 {} 的表示范围",
                                mag,
                                want.display()
                            ),
                        );
                    }
                }
            }
        }
    }

    fn check_value_arg(&mut self, arg: &mut Expr, want: &Ty, line: u32) {
        let got = self.infer(arg, Some(want));
        self.check_int_literal(arg, want, line);
        if !self.compat(&got, want) {
            self.error(
                "PN-E002",
                line,
                format!(
                    "参数类型不匹配：需要 {}，实际为 {}",
                    want.display(),
                    got.display()
                ),
            );
        }
    }

    fn check_string_arg(&mut self, arg: &mut Expr, line: u32) {
        let got = self.infer(arg, None);
        if !matches!(&got, Ty::Named(n, _) if n == "String" || n == "WStr") {
            self.error(
                "PN-E002",
                line,
                format!("字符串参数需要 String/WStr，实际为 {}", got.display()),
            );
        }
    }

    fn check_index_arg(&mut self, arg: &mut Expr, line: u32) {
        let want = Ty::Prim(Prim::I32);
        self.check_value_arg(arg, &want, line);
    }

    fn check_string_method(
        &mut self,
        callee: &mut Expr,
        name: &str,
        args: &mut [Expr],
        line: u32,
    ) -> Ty {
        let bad_args = |this: &mut Self, n: usize| {
            if args.len() != n {
                this.error(
                    "PN-E010",
                    line,
                    format!("String.{} 需要 {} 个参数", name, n),
                );
            }
        };
        match name {
            "Length" => {
                bad_args(self, 0);
                callee.res = Some(Resolved::Builtin("str_length", None));
                Ty::Prim(Prim::I32)
            }
            "IsEmpty" => {
                bad_args(self, 0);
                callee.res = Some(Resolved::Builtin("str_is_empty", None));
                Ty::Prim(Prim::Bool)
            }
            "Contains" | "StartsWith" | "EndsWith" | "IndexOf" => {
                bad_args(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_string_arg(a, line);
                }
                let op = match name {
                    "Contains" => "str_contains",
                    "StartsWith" => "str_starts_with",
                    "EndsWith" => "str_ends_with",
                    _ => "str_index_of",
                };
                callee.res = Some(Resolved::Builtin(op, None));
                if name == "IndexOf" {
                    Ty::Prim(Prim::I32)
                } else {
                    Ty::Prim(Prim::Bool)
                }
            }
            "Substring" => {
                bad_args(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_index_arg(a, line);
                }
                callee.res = Some(Resolved::Builtin("str_substring", None));
                Ty::named("WStr")
            }
            "ToUpper" | "ToLower" | "Trim" | "ToString" => {
                bad_args(self, 0);
                let op = match name {
                    "ToUpper" => "str_to_upper",
                    "ToLower" => "str_to_lower",
                    "Trim" => "str_trim",
                    _ => "str_to_string",
                };
                callee.res = Some(Resolved::Builtin(op, None));
                Ty::named("WStr")
            }
            _ => {
                self.error("PN-E002", line, format!("String 没有方法 `{}`", name));
                Ty::Unit
            }
        }
    }

    fn check_list_method(
        &mut self,
        callee: &mut Expr,
        name: &str,
        elem: &Ty,
        args: &mut [Expr],
        line: u32,
    ) -> Ty {
        let expect = |this: &mut Self, n: usize| {
            if args.len() != n {
                this.error("PN-E010", line, format!("List.{} 需要 {} 个参数", name, n));
            }
        };
        match name {
            "Add" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, elem, line);
                }
                callee.res = Some(Resolved::Builtin("list_add", None));
                Ty::Unit
            }
            "Get" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                callee.res = Some(Resolved::Builtin("list_get", None));
                elem.clone()
            }
            "Set" => {
                expect(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_value_arg(a, elem, line);
                }
                callee.res = Some(Resolved::Builtin("list_set", None));
                Ty::Unit
            }
            "GetOrDefault" => {
                expect(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_value_arg(a, elem, line);
                }
                callee.res = Some(Resolved::Builtin("list_get_or_default", None));
                elem.clone()
            }
            "Count" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("list_count", None));
                Ty::Prim(Prim::I32)
            }
            "SortInts" => {
                expect(self, 0);
                if !matches!(elem, Ty::Prim(Prim::I32)) {
                    self.error(
                        "PN-E002",
                        line,
                        "SortInts 只能用于 List<int>",
                    );
                }
                callee.res = Some(Resolved::Builtin("list_sort", None));
                Ty::Unit
            }
            "DistinctInts" => {
                expect(self, 0);
                if !matches!(elem, Ty::Prim(Prim::I32)) {
                    self.error(
                        "PN-E002",
                        line,
                        "DistinctInts 只能用于 List<int>",
                    );
                }
                callee.res = Some(Resolved::Builtin("list_distinct", None));
                Ty::generic("List", vec![Ty::Prim(Prim::I32)])
            }
            "JoinInts" => {
                expect(self, 1);
                if !matches!(elem, Ty::Prim(Prim::I32)) {
                    self.error(
                        "PN-E002",
                        line,
                        "JoinInts 只能用于 List<int>",
                    );
                }
                if let Some(a) = args.get_mut(0) {
                    self.check_string_arg(a, line);
                }
                callee.res = Some(Resolved::Builtin("list_join_ints", None));
                Ty::named("WStr")
            }
            "JoinStrings" => {
                expect(self, 1);
                if !matches!(&elem, Ty::Named(n, _) if n == "WStr") {
                    self.error("PN-E002", line, "JoinStrings 只能用于 List<WStr>");
                }
                if let Some(a) = args.get_mut(0) {
                    self.check_string_arg(a, line);
                }
                callee.res = Some(Resolved::Builtin("list_join_strings", None));
                Ty::named("WStr")
            }
            "IsEmpty" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("list_is_empty", None));
                Ty::Prim(Prim::Bool)
            }
            "Contains" | "IndexOf" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, elem, line);
                }
                callee.res = Some(Resolved::Builtin(
                    if name == "Contains" {
                        "list_contains"
                    } else {
                        "list_index_of"
                    },
                    None,
                ));
                if name == "Contains" {
                    Ty::Prim(Prim::Bool)
                } else {
                    Ty::Prim(Prim::I32)
                }
            }
            "RemoveAt" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                callee.res = Some(Resolved::Builtin("list_remove_at", None));
                Ty::Unit
            }
            "Insert" => {
                expect(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_index_arg(a, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_value_arg(a, elem, line);
                }
                callee.res = Some(Resolved::Builtin("list_insert", None));
                Ty::Unit
            }
            "Clear" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("list_clear", None));
                Ty::Unit
            }
            _ => {
                self.error("PN-E002", line, format!("List 没有方法 `{}`", name));
                Ty::Unit
            }
        }
    }

    fn check_dict_method(
        &mut self,
        callee: &mut Expr,
        name: &str,
        key: &Ty,
        value: &Ty,
        args: &mut [Expr],
        line: u32,
    ) -> Ty {
        let expect = |this: &mut Self, n: usize| {
            if args.len() != n {
                this.error(
                    "PN-E010",
                    line,
                    format!("Dictionary.{} 需要 {} 个参数", name, n),
                );
            }
        };
        match name {
            "Put" | "Add" => {
                expect(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, key, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_value_arg(a, value, line);
                }
                callee.res = Some(Resolved::Builtin("dict_put", None));
                Ty::Unit
            }
            "Get" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, key, line);
                }
                callee.res = Some(Resolved::Builtin("dict_get", None));
                Ty::option(value.clone())
            }
            "GetOrDefault" => {
                expect(self, 2);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, key, line);
                }
                if let Some(a) = args.get_mut(1) {
                    self.check_value_arg(a, value, line);
                }
                callee.res = Some(Resolved::Builtin("dict_get_or_default", None));
                value.clone()
            }
            "ContainsKey" | "Remove" => {
                expect(self, 1);
                if let Some(a) = args.get_mut(0) {
                    self.check_value_arg(a, key, line);
                }
                callee.res = Some(Resolved::Builtin(
                    if name == "ContainsKey" {
                        "dict_contains_key"
                    } else {
                        "dict_remove"
                    },
                    None,
                ));
                Ty::Prim(Prim::Bool)
            }
            "Count" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("dict_count", None));
                Ty::Prim(Prim::I32)
            }
            "IsEmpty" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("dict_is_empty", None));
                Ty::Prim(Prim::Bool)
            }
            "Clear" => {
                expect(self, 0);
                callee.res = Some(Resolved::Builtin("dict_clear", None));
                Ty::Unit
            }
            _ => {
                self.error("PN-E002", line, format!("Dictionary 没有方法 `{}`", name));
                Ty::Unit
            }
        }
    }

    fn import_target(&self, alias: &str) -> Option<usize> {
        for (a, target) in &self.w.modules[self.mod_idx].imports {
            if a == alias {
                return self.w.module_by_name.get(target).copied();
            }
        }
        None
    }

    /// impl 方法是否带接收者：首参名为 `self` 即实例方法，否则是静态方法。
    fn takes_self(w: &World, f: u32) -> bool {
        w.fns[f as usize]
            .params
            .first()
            .map(|p| p.name == "self")
            .unwrap_or(false)
    }

    /// 按短名找类型：本模块优先，其次本模块导入的模块，最后全局唯一短名。
    /// 用于区分“类型名当静态接收者”和“真正的值接收者”。
    fn type_named(&self, short: &str) -> Option<u32> {
        let here = &self.w.modules[self.mod_idx];
        if let Some(idx) = here.types.get(short) {
            return Some(*idx);
        }
        for (_, target) in &here.imports {
            if let Some(mi) = self.w.module_by_name.get(target) {
                if let Some(idx) = self.w.modules[*mi].types.get(short) {
                    return Some(*idx);
                }
            }
        }
        let mut found: Option<u32> = None;
        for (n, idx) in &self.w.type_by_name {
            if n.rsplit('.').next() == Some(short) {
                if found.is_some() {
                    return None;
                }
                found = Some(*idx);
            }
        }
        found
    }

    fn const_of_path(&self, path: &[String]) -> Option<i64> {
        if path.len() == 1 {
            self.w.modules[self.mod_idx].consts.get(&path[0]).copied()
        } else if path.len() == 2 {
            self.import_target(&path[0])
                .and_then(|mi| self.w.modules[mi].consts.get(&path[1]).copied())
        } else {
            None
        }
    }

    fn resolve_pat(&mut self, p: &mut Pattern) {
        if let Pattern::Variant { path, sub } = p {
            if sub.is_empty() {
                if let Some(v) = self.const_of_path(path) {
                    *p = Pattern::Int(v);
                    return;
                }
            }
            for s in sub.iter_mut() {
                self.resolve_pat(s);
            }
        }
    }

    fn bind_pattern(
        &mut self,
        pat: &Pattern,
        ty: &Ty,
        binds: &mut Vec<(String, u32)>,
        temps: &mut Vec<u32>,
        depth: usize,
        line: u32,
    ) {
        match pat {
            Pattern::Wild => {}
            Pattern::Bind(name) => {
                let slot = self.new_slot();
                binds.push((name.clone(), slot));
                self.scopes.last_mut().unwrap().insert(
                    name.clone(),
                    VarInfo {
                        slot,
                        ty: ty.clone(),
                        mutable: false,
                        moved: false,
                        line,
                    },
                );
            }
            Pattern::Int(_) => {
                if !matches!(ty, Ty::Prim(p) if p.is_int() || *p == Prim::Bool) {
                    self.error(
                        "PN-E002",
                        line,
                        format!("字面量模式不能作用于 {}", ty.display()),
                    );
                }
            }
            Pattern::Str(_) => {}
            Pattern::Variant { path, sub } => {
                let vname = path.last().cloned().unwrap_or_default();
                let payloads = self.variant_payloads(ty, &vname);
                if payloads.is_empty() && !path.is_empty() {
                    let enum_ok = matches!(
                        self.w.class(ty),
                        Class::Enum(_) | Class::Prim(Prim::Bool)
                    );
                        if !enum_ok {
                            self.error(
                                "PN-E002",
                                line,
                                format!("{} 不是枚举，不能匹配变体 {}", ty.display(), vname),
                            );
                        }
                    }
                for (i, s) in sub.iter().enumerate() {
                    let pty = payloads.get(i).cloned().unwrap_or(Ty::Unit);
                    if depth >= 2 {
                        self.error("PN-E002", line, "模式嵌套超过两层");
                        break;
                    }
                    if let Pattern::Variant { .. } = s {
                        let t = self.new_slot();
                        temps.push(t);
                        self.scopes.last_mut().unwrap().insert(
                            format!("$temp{}", t),
                            VarInfo {
                                slot: t,
                                ty: pty.clone(),
                                mutable: false,
                                moved: false,
                                line,
                            },
                        );
                        self.bind_pattern(s, &pty, binds, temps, depth + 1, line);
                    } else {
                        self.bind_pattern(s, &pty, binds, temps, depth + 1, line);
                    }
                }
            }
        }
    }
}

fn expected_enum_args(expected: Option<&Ty>) -> Vec<Ty> {
    match expected {
        Some(Ty::Named(_, args)) => args.clone(),
        _ => Vec::new(),
    }
}

/// 块是否在所有路径上都不落到尾部（`return` / `break` / `continue`，或所有分支都如此）。
fn block_diverges(b: &Block) -> bool {
    b.stmts.last().map(stmt_diverges).unwrap_or(false)
}

fn stmt_diverges(s: &Stmt) -> bool {
    match s {
        Stmt::Return(..) | Stmt::Break(_) | Stmt::Continue(_) => true,
        Stmt::Expr(e) => expr_diverges(e),
        _ => false,
    }
}

fn expr_diverges(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Block(b) => block_diverges(b),
        ExprKind::If {
            then_blk, else_blk, ..
        } => {
            block_diverges(then_blk) && else_blk.as_ref().map(|e| expr_diverges(e)).unwrap_or(false)
        }
        ExprKind::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| expr_diverges(&a.body))
        }
        _ => false,
    }
}
