//! 语义分析：名字解析、类型检查、线性性与 guard 规则（规范 5.2、7.6、11.1）。

use crate::ast::*;
use crate::diag::{Diag, DiagBag};
use crate::pnbi::{HandleDecl, IdlTy, MapFn, ParamPass, PnbFile, RawFn};
use crate::ty::{Prim, Ty};
use std::collections::HashMap;

pub use crate::builtin_types::BUILTIN_TYPES;

#[derive(Clone, Debug)]
/// 语义层给表达式归的类。
///
/// 它比 `Ty` 更粗：`Class` 只回答“这个值在归属/生命周期上算什么”，
/// 不关心具体宽度。检查器用它决定谁要 `deinit`、谁能复制、谁能跨帧逃逸。
pub enum Class {
    Unit,
    Prim(Prim),
    Obj(u32),
    Enum(u32),
    Handle { closable: bool },
    Retained,
    View,
    Pinned,
    Root,
    Buffer,
    /// 引用类型：可复制的地址值，不参与线性/关闭语义。
    Ptr,
    Func,
    Weak,
    /// 内建泛型序列：元素类型为 T。
    List(Box<Ty>),
    /// 内建泛型映射：键/值类型为 K/V。
    Dict(Box<Ty>, Box<Ty>),
    /// 异步任务句柄：`Task<T>`。`T` 只影响 `await` 的推断结果（见
    /// `sema_check` 的 `Await` 分支），归属/线性规则只关心“它是拥有型值”。
    Task,
}

#[derive(Clone, Debug)]
/// 结构体字段的语义元信息。`weak` 表示弱引用字段，不参与环检测的所有权边。
pub struct FieldMeta {
    pub name: String,
    pub ty: Ty,
    pub weak: bool,
    pub line: u32,
}

#[derive(Clone, Debug)]
/// 枚举变体：名字 + 字段表（字段名对无名变体是 `0`、`1`… 的位置名）。
pub struct VariantMeta {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
}

#[derive(Clone, Debug)]
/// 类型的形状：结构体 / 枚举 / 内建。
pub enum TypeKind {
    Struct(Vec<FieldMeta>),
    Enum(Vec<VariantMeta>),
    Builtin,
}

#[derive(Clone, Debug)]
/// 一个已登记类型的全部元信息。
///
/// `short` 是不带命名空间的名字（诊断里用），`name` 是全名（代码里用），
/// `deinit` 是析构函数在函数表里的下标（没有就是 None）。
pub struct TypeMeta {
    pub name: String,
    pub short: String,
    pub kind: TypeKind,
    pub attrs: TypeAttrs,
    pub deinit: Option<u32>,
    pub file: String,
    pub line: u32,
    pub module: String,
}

#[derive(Clone, Debug)]
/// 形参元信息：名字、类型、传递方式。
pub struct ParamMeta {
    pub name: String,
    pub ty: Ty,
    pub mode: PassMode,
    pub line: u32,
}

#[derive(Clone, Debug)]
/// 一个函数的元信息：签名 + 位置 + 局部槽数 + 属性。
///
/// `locals` 是给代码生成用的槽位上限，编译期就定死，运行期不再扩栈。
pub struct FnMeta {
    pub name: String,
    pub short: String,
    pub module: String,
    pub params: Vec<ParamMeta>,
    pub ret: Ty,
    pub deinit_of: Option<u32>,
    pub file: String,
    pub line: u32,
    pub locals: u32,
    pub attrs: FnAttrs,
    /// `async fn`：调用点改为 spawn，返回 `Task<T>`。
    pub is_async: bool,
}

#[derive(Clone, Debug)]
/// 投影函数（来自 `.pnbi` 的 raw/map）的元信息。
///
/// `conv`/`ret_conv` 是 ABI 层面的类型串（例如 `ptr`、`i32`、`handle`），
/// 和语言层的 `Ty` 分开：语言层允许隐式收窄，ABI 层不允许。
pub struct ProjFnMeta {
    pub name: String,
    pub abi: String,
    pub module: String,
    pub raw: RawFn,
    pub map: MapFn,
    pub params: Vec<ParamMeta>,
    pub ret: Ty,
    /// 形参落地的 ABI 类型（见 `dll_abi` 约定）；`.pnbi` 投影按签名类型推断。
    pub conv: Vec<String>,
    pub ret_conv: String,
}

/// 泛型函数模板（`fn Max<T>(…)` 与 `impl` 内的方法）。模板本身不进符号表，
/// 使用点按实参类型单态化成普通函数后登记，代码生成与 VM 都不知道泛型存在。
#[derive(Clone, Debug)]
pub struct GenericFnTpl {
    pub module: String,
    /// 模板所在的 program 下标：实例化的函数体写回该程序的 items。
    pub prog: usize,
    pub decl: FnDecl,
}

/// 泛型结构体模板。实例化即注册一个新的 `TypeMeta`，字段类型按实参替换后解析。
#[derive(Clone, Debug)]
pub struct GenericTyTpl {
    pub module: String,
    pub decl: StructDecl,
}

#[derive(Clone, Debug, Default)]
/// 一个命名空间（模块）的符号表。
///
/// `imports` 存 `(别名, 目标模块)`，解析 `A.B.C` 时先查别名再查模块。
pub struct ModuleSyms {
    pub name: String,
    pub file: String,
    pub imports: Vec<(String, String)>,
    pub types: HashMap<String, u32>,
    pub fns: HashMap<String, u32>,
    /// 投影函数的索引空间与本地函数分开（同名的 raw/map 与本地函数不冲突）。
    pub proj_fns: HashMap<String, u32>,
    pub consts: HashMap<String, i64>,
    pub const_strs: HashMap<String, String>,
    /// UTF-16 常量原样保存码元，不做有损折叠（代理对必须成对到达 `ConstWStr`）。
    pub const_wstrs: HashMap<String, Vec<u16>>,
    pub layer: Option<String>,
}

#[derive(Clone, Debug)]
/// 一次 `pub` 导出：类型下标 + 声明位置（类库对外暴露面就是这张表）。
pub struct Exposure {
    pub ty: u32,
    pub file: String,
    pub line: u32,
}

#[derive(Default)]
/// 全局语义环境：所有模块、类型、函数、句柄与诊断的容器。
///
/// 检查器是“先收集、后检查”两遍：第一遍把所有声明登记进来（这样前向引用
/// 不需要额外处理），第二遍才逐函数检查函数体。`World` 就是这两遍之间
/// 唯一的共享状态，所以字段都是 `pub` 的——检查器各阶段各取所需。
pub struct World {
    pub modules: Vec<ModuleSyms>,
    pub types: Vec<TypeMeta>,
    pub fns: Vec<FnMeta>,
    pub proj_fns: Vec<ProjFnMeta>,
    pub type_by_name: HashMap<String, u32>,
    pub module_by_name: HashMap<String, usize>,
    pub handles: HashMap<String, HandleDecl>,
    pub handle_abi: HashMap<String, String>,
    pub diags: DiagBag,
    pub exposures: Vec<Exposure>,
    /// 项目属性 `allow_unsafe`；关闭时 `[Unsafe(CPP)]` 一律报错。
    pub allow_unsafe: bool,
    /// 已接入的类库与链接映射；代码生成据此把类库中间码写回整图。
    pub libs: Vec<crate::library::Installed>,
    /// 泛型模板（键 → 模板下标）。
    pub generic_fns: HashMap<String, u32>,
    pub generic_typs: HashMap<String, u32>,
    pub gfn_tpls: Vec<GenericFnTpl>,
    pub gty_tpls: Vec<GenericTyTpl>,
    /// 单态化产物：函数实例检查完后排在这里，第 7 步结束后统一写回所属程序的 items。
    pub pending_items: Vec<(usize, Item)>,
    /// `pnb fix-let` 的输入：无类型局部声明的推导结果（文件、行、变量名、类型文本）。
    /// 只记录 `let x = e;` 这类需要补类型的写法；`var` 不在此列。
    pub let_infer: Vec<(String, u32, String, String)>,
    /// 句柄角色推断结果（A7）：源码里只写 `handle<T>`，逃逸出本帧的值被提升为拥有型。
    pub handle_promotions: Vec<crate::lifetime::Promotion>,
    /// `type X = dll "…";` 声明的路径别名：别名 → 地址。
    /// `import f from X` 注册时按这张表换成真实 DLL 名。
    pub dll_aliases: HashMap<String, String>,
    /// `type M = lib "…";` 声明的源码库别名：别名 → 该库的模块名。
    /// 库里的类型必须写 `M.命名空间.类`；裸写模块名报 W-804。
    pub lib_aliases: HashMap<String, String>,
    /// 由库别名拉进来的模块名集合（裸用这些名字时给提示）。
    pub lib_modules: std::collections::HashSet<String>,
}

impl World {
    /// 按名字查模块下标。
    pub fn module_idx(&self, name: &str) -> Option<usize> {
        self.module_by_name.get(name).copied()
    }

    /// 判断一个类型是不是句柄；是的话返回（句柄名、声明、ABI 名）。
    pub fn handle_of(&self, t: &Ty) -> Option<(String, HandleDecl, String)> {
        if let Ty::Named(n, args) = t {
            if n == "handle" && args.len() == 1 {
                if let Ty::Named(inner, _) = &args[0] {
                    if let Some(h) = self.handles.get(inner) {
                        let abi = self.handle_abi.get(inner).cloned().unwrap_or_default();
                        return Some((inner.clone(), h.clone(), abi));
                    }
                }
            }
        }
        None
    }

    /// `handle<T>` 的投影声明；`class()` 只关心关闭语义，故单独取一次。
    pub fn handle_decl(&self, t: &Ty) -> Option<HandleDecl> {
        self.handle_of(t).map(|(_, h, _)| h)
    }

    /// 按类型下标取它的语义类（`Class`）。这是 `Class` 唯一的构造入口，
    /// 保证“什么类型算什么类”只有一处定义。
    pub fn class(&self, t: &Ty) -> Class {
        match t {
            Ty::Unit => Class::Unit,
            Ty::Prim(p) => Class::Prim(*p),
            Ty::Ptr(..) => Class::Ptr,
            Ty::Weak(_) => Class::Weak,
            Ty::Named(n, _args) => match n.as_str() {
                "handle" => {
                    if let Some(h) = self.handle_decl(t) {
                        Class::Handle {
                            closable: h.release.is_some(),
                        }
                    } else {
                        Class::Handle { closable: false }
                    }
                }
                "Retained" => Class::Retained,
                "View" => Class::View,
                "Pinned" => Class::Pinned,
                "Root" => Class::Root,
                "WStrBuf" | "BytesMut" | "String" => Class::Buffer,
                "Task" if _args.len() == 1 => Class::Task,
                "List" if _args.len() == 1 => Class::List(Box::new(_args[0].clone())),
                "Dictionary" if _args.len() == 2 => {
                    Class::Dict(Box::new(_args[0].clone()), Box::new(_args[1].clone()))
                }
                "__func" => Class::Func,
                _ => {
                    if let Some(idx) = self.type_by_name.get(n) {
                        match &self.types[*idx as usize].kind {
                            TypeKind::Enum(_) => Class::Enum(*idx),
                            _ => Class::Obj(*idx),
                        }
                    } else {
                        // 未解析类型按值类型处理，错误已在前端报出
                        Class::Unit
                    }
                }
            },
        }
    }

    /// 是否是需要移交/释放的拥有型值（ARC 对象、叶、缓冲）。
    pub fn is_owned(&self, t: &Ty) -> bool {
        matches!(
            self.class(t),
            Class::Obj(_)
                | Class::Enum(_)
                | Class::Buffer
                | Class::Retained
                | Class::View
                | Class::Pinned
                | Class::Root
                | Class::Handle { .. }
                | Class::List(_)
                | Class::Dict(_, _)
                | Class::Task
        )
    }

    /// 线性（spec 5.2）：handle / Retained / View / Pinned / Root，以及内嵌它们的
    /// struct / enum / Result / Option。含这些字段的复合值同样只能 move，不能按值复制。
    pub fn is_linear(&self, t: &Ty) -> bool {
        self.is_linear_depth(t, 0)
    }

    fn is_linear_depth(&self, t: &Ty, depth: u32) -> bool {
        if depth > 32 {
            // 类型图有环（`struct Ring { kids: List<Ring> }` 就是）时会撞上限。
            // 这里必须答“没证明唯一”，不能答“唯一”：答 true 会让代码生成发
            // DropSlotTrusted，跳过帧/栈可达性核对，把环里第一个被释放的成员
            // 连同整簇一起级联析构——外部还持有别的成员时就变成悬挂引用，
            // 而且整簇析构绕过了 CORONA 的代价上界。
            return false;
        }
        match self.class(t) {
            Class::Handle { closable, .. } => closable,
            Class::Retained | Class::View | Class::Pinned | Class::Root => true,
            Class::Obj(idx) => match &self.types[idx as usize].kind {
                TypeKind::Struct(fs) => {
                    self.types[idx as usize].deinit.is_some()
                        || fs
                            .iter()
                            .any(|f| self.is_linear_depth(&f.ty, depth + 1))
                }
                TypeKind::Enum(vs) => vs.iter().any(|v| {
                    v.fields
                        .iter()
                        .any(|(_, ft)| self.is_linear_depth(ft, depth + 1))
                }),
                _ => false,
            },
            Class::Enum(idx) => {
                if let Ty::Named(_, args) = t {
                    if args
                        .iter()
                        .any(|a| self.is_linear_depth(a, depth + 1))
                    {
                        return true;
                    }
                }
                match &self.types[idx as usize].kind {
                    TypeKind::Enum(vs) => vs.iter().any(|v| {
                        v.fields
                            .iter()
                            .any(|(_, ft)| self.is_linear_depth(ft, depth + 1))
                    }),
                    _ => false,
                }
            }
            Class::List(inner) => self.is_linear_depth(&inner, depth + 1),
            Class::Dict(k, v) => {
                self.is_linear_depth(&k, depth + 1) || self.is_linear_depth(&v, depth + 1)
            }
            _ => false,
        }
    }

    /// 登记一个类型，返回下标。同名类型重复登记时保留先登记的，后者只报诊断。
    pub fn add_type(&mut self, meta: TypeMeta) -> u32 {
        let idx = self.types.len() as u32;
        self.type_by_name.insert(meta.name.clone(), idx);
        self.types.push(meta);
        idx
    }

    /// 类型有没有析构函数（决定它是不是“拥有型资源”）。
    pub fn has_deinit(&self, t: &Ty) -> bool {
        self.has_deinit_at(t, 0)
    }

    /// 用户 deinit（含嵌套字段）是否存在。句柄关闭与 Retained 释放属于平凡清理，
    /// 不在这里计数，guard 的 GF-E003 只拦用户代码。
    fn has_deinit_at(&self, t: &Ty, depth: u32) -> bool {
        if depth > 32 {
            return false;
        }
        match self.class(t) {
            Class::Obj(idx) => {
                if self.types[idx as usize].deinit.is_some() {
                    return true;
                }
                if let TypeKind::Struct(fs) = &self.types[idx as usize].kind {
                    fs.iter().any(|f| self.has_deinit_at(&f.ty, depth + 1))
                } else {
                    false
                }
            }
            Class::Enum(idx) => {
                if let TypeKind::Enum(vs) = &self.types[idx as usize].kind {
                    vs.iter().any(|v| {
                        v.fields
                            .iter()
                            .any(|(_, ft)| self.has_deinit_at(ft, depth + 1))
                    })
                } else {
                    false
                }
            }
            Class::List(inner) => self.has_deinit_at(&inner, depth + 1),
            Class::Dict(k, v) => {
                self.has_deinit_at(&k, depth + 1) || self.has_deinit_at(&v, depth + 1)
            }
            _ => false,
        }
    }

    /// 代码生成需要“出口要清理”的值：用户 deinit、Retained/Pinned/Root，
    /// 以及含这些字段的聚合。句柄在顶层走 CloseSlot，在聚合字段里走递归 drop。
    pub fn needs_drop(&self, t: &Ty) -> bool {
        self.needs_drop_at(t, 0)
    }

    fn needs_drop_at(&self, t: &Ty, depth: u32) -> bool {
        if depth > 32 {
            return false;
        }
        match self.class(t) {
            Class::Retained | Class::Pinned | Class::Root => true,
            Class::Obj(idx) => {
                if self.types[idx as usize].deinit.is_some() {
                    return true;
                }
                if let TypeKind::Struct(fs) = &self.types[idx as usize].kind {
                    fs.iter().any(|f| self.field_needs_drop(&f.ty, depth + 1))
                } else {
                    false
                }
            }
            Class::Enum(idx) => {
                if let TypeKind::Enum(vs) = &self.types[idx as usize].kind {
                    vs.iter().any(|v| {
                        v.fields
                            .iter()
                            .any(|(_, ft)| self.field_needs_drop(ft, depth + 1))
                    })
                } else {
                    false
                }
            }
            Class::List(inner) => self.field_needs_drop(&inner, depth + 1),
            Class::Dict(k, v) => {
                self.field_needs_drop(&k, depth + 1) || self.field_needs_drop(&v, depth + 1)
            }
            _ => false,
        }
    }

    fn field_needs_drop(&self, t: &Ty, depth: u32) -> bool {
        if matches!(self.class(t), Class::Handle { closable: true, .. }) {
            return true;
        }
        self.needs_drop_at(t, depth)
    }

    /// Pinned<T> 的类型级约束：T 的字段闭包里不得有强引用（规范 10.3 / XL-E005）。
    pub fn has_strong_ref(&self, t: &Ty, depth: u32) -> bool {
        if depth > 32 {
            return true;
        }
        match self.class(t) {
            Class::Retained | Class::Root | Class::Pinned | Class::View => true,
            Class::Obj(idx) => {
                if let TypeKind::Struct(fs) = &self.types[idx as usize].kind {
                    fs.iter().any(|f| self.has_strong_ref(&f.ty, depth + 1))
                } else {
                    false
                }
            }
            Class::Enum(idx) => {
                if let TypeKind::Enum(vs) = &self.types[idx as usize].kind {
                    vs.iter().any(|v| {
                        v.fields
                            .iter()
                            .any(|(_, ft)| self.has_strong_ref(ft, depth + 1))
                    })
                } else {
                    false
                }
            }
            Class::List(inner) => self.has_strong_ref(&inner, depth + 1),
            Class::Dict(k, v) => {
                self.has_strong_ref(&k, depth + 1) || self.has_strong_ref(&v, depth + 1)
            }
            _ => false,
        }
    }

    /// 对称持有检查的简化输入：暴露类型的字段闭包里第一个 Retained 的路径。
    /// COM 投影对外只暴露统一 IUnknown 契约，因此不细分 IID/接口；判定偏保守。
    fn retained_path(&self, t: &Ty, depth: u32) -> Option<String> {
        if depth > 16 {
            return None;
        }
        let idx = match self.class(t) {
            Class::Obj(idx) => idx,
            _ => return None,
        };
        if let TypeKind::Struct(fs) = &self.types[idx as usize].kind {
            for f in fs {
                // 强引用闭包：拥有型角色（来源推断得到的 Retained / Pinned）与
                // 作用域句柄都算“本侧持有外部对象”，暴露给外部域就构成跨域环。
                if matches!(
                    self.class(&f.ty),
                    Class::Retained | Class::Pinned | Class::Handle { .. }
                ) {
                    return Some(format!(".{} -> handle<IUnknown>", f.name));
                }
                if let Some(rest) = self.retained_path(&f.ty, depth + 1) {
                    return Some(format!(".{}{}", f.name, rest));
                }
            }
        }
        None
    }
}

fn ty_from_idl(t: &IdlTy, abi: &str, handle_short: &HashMap<String, String>) -> Ty {
    match t {
        IdlTy::Unit => Ty::Unit,
        IdlTy::Scalar(p) => Ty::Prim(*p),
        IdlTy::Ptr => Ty::Prim(Prim::UIntPtr),
        // 投影里的 `ptr<T>` 是“按地址传”的引用类型：参数按引用落地，结构体字段仍按 pointee 检查。
        IdlTy::PtrTo(inner, _) => Ty::Ptr(Box::new(ty_from_idl(inner, abi, handle_short)), false),
        IdlTy::Move(inner) | IdlTy::Out(inner) | IdlTy::InOut(inner) => {
            ty_from_idl(inner, abi, handle_short)
        }
        IdlTy::Alias(_, target) => ty_from_idl(target, abi, handle_short),
        IdlTy::Named(n, args) => {
            let canon = if n == "handle" || n == "Retained" || n == "View" || n == "Pinned" {
                n.clone()
            } else if let Some(p) = Prim::parse(n) {
                return Ty::Prim(p);
            } else if BUILTIN_TYPES.contains(&n.as_str()) {
                n.clone()
            } else {
                handle_short
                    .get(n)
                    .cloned()
                    .unwrap_or_else(|| format!("{}.{}", abi, n))
            };
            Ty::Named(
                canon,
                args.iter()
                    .map(|a| ty_from_idl(a, abi, handle_short))
                    .collect(),
            )
        }
    }
}

#[path = "sema_check.rs"]
mod check;
pub use check::{check_deinit, check_fn};

/// 入口：注册 → 解析类型 → 常量 → 检查函数体。
pub fn analyze(
    programs: &mut [Program],
    projs: &Vec<PnbFile>,
    wbl: &WblRegistry,
    allow_unsafe: bool,
    libs: Vec<crate::library::Lib>,
) -> World {
    let mut w = World {
        allow_unsafe,
        ..World::default()
    };

    // 1. 内建类型
    let core = "penumbra.core".to_string();
    let enum_meta = |name: &str, variants: Vec<(&str, Vec<(&str, Ty)>)>| TypeMeta {
        name: name.into(),
        short: name.into(),
        kind: TypeKind::Enum(
            variants
                .into_iter()
                .map(|(n, fs)| VariantMeta {
                    name: n.into(),
                    fields: fs.into_iter().map(|(f, t)| (f.to_string(), t)).collect(),
                })
                .collect(),
        ),
        attrs: TypeAttrs::default(),
        deinit: None,
        file: "<builtin>".into(),
        line: 0,
        module: core.clone(),
    };
    w.add_type(enum_meta(
        "Fault",
        vec![
            ("Seh", vec![("code", Ty::Prim(Prim::U32))]),
            ("Cxx", vec![("type_name", Ty::named("String"))]),
            ("Aborted", vec![]),
        ],
    ));
    w.add_type(enum_meta(
        "Result",
        vec![
            ("Ok", vec![("value", Ty::Named("T".into(), vec![]))]),
            ("Err", vec![("error", Ty::Named("E".into(), vec![]))]),
        ],
    ));
    w.add_type(enum_meta(
        "Option",
        vec![
            ("None", vec![]),
            ("Some", vec![("value", Ty::Named("T".into(), vec![]))]),
        ],
    ));
    w.add_type(enum_meta(
        "HResult",
        vec![
            ("Ok", vec![]),
            ("OkPartial", vec![]),
            ("Err", vec![("code", Ty::Prim(Prim::I32))]),
        ],
    ));
    w.add_type(enum_meta(
        "NtStatus",
        vec![("Ok", vec![]), ("Err", vec![("code", Ty::Prim(Prim::I32))])],
    ));
    // WinError：错误值，独立类型，不与 BOOL/int 互转（规范 4.3、6.3）
    w.add_type(TypeMeta {
        name: "WinError".into(),
        short: "WinError".into(),
        kind: TypeKind::Struct(vec![FieldMeta {
            name: "code".into(),
            ty: Ty::Prim(Prim::U32),
            weak: false,
            line: 0,
        }]),
        attrs: TypeAttrs::default(),
        deinit: None,
        file: "<builtin>".into(),
        line: 0,
        module: core.clone(),
    });
    for n in [
        "String", "WStr", "WStrBuf", "Bytes", "BytesMut", "Root", "Scope", "Ctx",
    ] {
        w.add_type(TypeMeta {
            name: n.into(),
            short: n.into(),
            kind: TypeKind::Builtin,
            attrs: TypeAttrs::default(),
            deinit: None,
            file: "<builtin>".into(),
            line: 0,
            module: core.clone(),
        });
    }

    // 2. 投影：句柄族、extern struct、map fn
    // 句柄名在投影间共享同一短名空间（handle<Module> 在 kernel32 与 user32 中同义）。
    let mut handle_short: HashMap<String, String> = HashMap::new();
    for p in projs {
        for name in p.handles.keys() {
            handle_short
                .entry(name.clone())
                .or_insert_with(|| format!("{}.{}", p.abi, name));
        }
    }
    for p in projs {
        for (name, h) in &p.handles {
            let canon = format!("{}.{}", p.abi, name);
            w.handles.insert(canon.clone(), h.clone());
            w.handle_abi.insert(canon.clone(), p.abi.clone());
            w.add_type(TypeMeta {
                name: canon.clone(),
                short: name.clone(),
                kind: TypeKind::Builtin,
                attrs: TypeAttrs::default(),
                deinit: None,
                file: p.file.clone(),
                line: h.line,
                module: p.module.clone(),
            });
        }
        for (name, s) in &p.structs {
            let canon = format!("{}.{}", p.abi, name);
            let fields = s
                .fields
                .iter()
                .map(|f| {
                    // SDK 结构里的指针字段按 pointee 参与赋值检查；布局仍由 .pnbi 决定。
                    let mut ty = ty_from_idl(&f.ty, &p.abi, &handle_short);
                    if let Ty::Ptr(inner, _) = ty {
                        ty = *inner;
                    }
                    FieldMeta {
                        name: f.name.clone(),
                        ty,
                        weak: false,
                        line: f.line,
                    }
                })
                .collect();
            w.add_type(TypeMeta {
                name: canon.clone(),
                short: name.clone(),
                kind: TypeKind::Struct(fields),
                attrs: TypeAttrs::default(),
                deinit: None,
                file: p.file.clone(),
                line: s.line,
                module: p.module.clone(),
            });
        }
        // 投影模块
        let mut ms = ModuleSyms {
            name: p.module.clone(),
            file: p.file.clone(),
            ..Default::default()
        };
        for name in p.structs.keys().chain(p.handles.keys()) {
            let canon = format!("{}.{}", p.abi, name);
            if let Some(idx) = w.type_by_name.get(&canon) {
                ms.types.insert(name.clone(), *idx);
            }
        }
        for (n, c) in &p.consts {
            ms.consts.insert(n.clone(), c.value);
            if let Some(s) = &c.str_value {
                ms.const_strs.insert(n.clone(), s.clone());
            }
        }
        let mod_idx = w.modules.len();
        w.module_by_name.insert(p.module.clone(), mod_idx);
        w.modules.push(ms);
        // map fn 注册
        for m in p.map_fns() {
            let raw = match p.raws.get(&m.name) {
                Some(r) => r.clone(),
                None => continue,
            };
            let params: Vec<ParamMeta> = m
                .params
                .iter()
                .map(|(n, t, l)| {
                    let mode = match t.pass_hint() {
                        ParamPass::Move => PassMode::Move,
                        ParamPass::Ptr => PassMode::Ptr,
                        ParamPass::Value => PassMode::Value,
                    };
                    // 投影里的 `ptr<T>` 是引用类型：参数按引用落地，调用点写 `move 变量`。
                    let ty = ty_from_idl(t, &p.abi, &handle_short);
                    ParamMeta {
                        name: n.clone(),
                        ty,
                        mode,
                        line: *l,
                    }
                })
                .collect();
            let ret = ty_from_idl(&m.ret, &p.abi, &handle_short);
            let conv: Vec<String> = params.iter().map(|pm| dll_abi(&pm.ty)).collect();
            let ret_conv = dll_abi(&ret);
            let idx = w.proj_fns.len() as u32;
            w.proj_fns.push(ProjFnMeta {
                name: m.name.clone(),
                abi: p.abi.clone(),
                module: p.module.clone(),
                raw,
                map: m.clone(),
                params,
                ret,
                conv,
                ret_conv,
            });
            w.modules[mod_idx].proj_fns.insert(m.name.clone(), idx);
        }
    }

    // 2.5 类库：类型与签名先入表，用户模块随后就能直接 `using` 并调用。
    for lib in libs {
        match crate::library::install(&mut w, lib) {
            Ok(ins) => w.libs.push(ins),
            Err(ds) => {
                for d in ds {
                    w.diags.push(d);
                }
            }
        }
    }

    // 3. 注册用户模块：先占位全部模块名，保证跨文件 import 与文件顺序无关。
    let user_base = w.modules.len();
    for (i, prog) in programs.iter().enumerate() {
        let mod_name = prog.module.clone();
        w.module_by_name.entry(mod_name).or_insert(user_base + i);
    }

    for prog in programs.iter() {
        let mod_name = prog.module.clone();
        let mut ms = ModuleSyms {
            name: mod_name.clone(),
            file: prog.file.clone(),
            ..Default::default()
        };
        for imp in &prog.imports {
            let target = if w.module_by_name.contains_key(&imp.path) {
                imp.path.clone()
            } else {
                w.diags.push(
                    Diag::error(
                        "PN-E001",
                        &prog.file,
                        imp.line,
                        format!("找不到模块 `{}`", imp.path),
                    )
                    .remedy("检查 module 名或投影文件名；投影模块名为 win.<abi> 或 penumbra.<abi>"),
                );
                continue;
            };
            ms.imports.push((imp.alias.clone(), target));
        }
        let mod_idx = w.modules.len();
        w.module_by_name.insert(mod_name.clone(), mod_idx);
        w.modules.push(ms);

        let mut type_idxs: Vec<u32> = Vec::new();
        for item in &prog.items {
            match item {
                Item::Struct(s) => {
                    let canon = format!("{}.{}", mod_name, s.name);
                    // 泛型 struct 只登记模板；实例在使用点按类型实参登记成普通类型。
                    if !s.type_params.is_empty() {
                        if s.deinit.is_some() {
                            w.diags.push(
                                Diag::error(
                                    "PN-E003",
                                    &prog.file,
                                    s.line,
                                    format!("泛型 struct `{}` 不能声明 deinit", s.name),
                                )
                                .remedy(
                                    "泛型实例不参与用户析构；把需要清理的资源放进非泛型外壳，或改用显式 close",
                                ),
                            );
                        }
                        if w.generic_typs.contains_key(&canon) {
                            w.diags.push(
                                Diag::error(
                                    "PN-E003",
                                    &prog.file,
                                    s.line,
                                    format!("泛型 struct `{}` 在模块内重复定义", s.name),
                                )
                                .remedy("泛型结构体的模板名在同一模块内必须唯一"),
                            );
                        } else {
                            let idx = w.gty_tpls.len() as u32;
                            w.gty_tpls.push(GenericTyTpl {
                                module: mod_name.clone(),
                                decl: s.clone(),
                            });
                            w.generic_typs.insert(canon, idx);
                        }
                        continue;
                    }
                    let idx = w.add_type(TypeMeta {
                        name: canon,
                        short: s.name.clone(),
                        kind: TypeKind::Struct(Vec::new()),
                        attrs: TypeAttrs {
                            exclusive: s.attrs.exclusive,
                            safe: s.attrs.safe,
                            local: s.attrs.local,
                            exposed: s.attrs.exposed,
                            cycle_accepted: s.attrs.cycle_accepted.clone(),
                            external_cycle: s.attrs.external_cycle,
                        },
                        deinit: None,
                        file: prog.file.clone(),
                        line: s.line,
                        module: mod_name.clone(),
                    });
                    type_idxs.push(idx);
                    w.modules[mod_idx].types.insert(s.name.clone(), idx);
                }
                Item::Enum(e) => {
                    let canon = format!("{}.{}", mod_name, e.name);
                    let idx = w.add_type(TypeMeta {
                        name: canon,
                        short: e.name.clone(),
                        kind: TypeKind::Enum(Vec::new()),
                        attrs: TypeAttrs::default(),
                        deinit: None,
                        file: prog.file.clone(),
                        line: e.line,
                        module: mod_name.clone(),
                    });
                    type_idxs.push(idx);
                    w.modules[mod_idx].types.insert(e.name.clone(), idx);
                }
                Item::Layer(l) => {
                    w.modules[mod_idx].layer = Some(l.name.clone());
                }
                Item::Const(_) | Item::Fn(_) | Item::Impl(_) | Item::Extern(_) => {}
                // 路径别名不产生类型：`type X = dll "…"` 只是名字到地址的映射。
                Item::TypeAlias(_) => {}
            }
        }
    }

    // 4. 解析字段类型与函数签名
    for prog in programs.iter() {
        let mod_name = prog.module.clone();
        let mod_idx = w.module_by_name[&mod_name];
        for item in &prog.items {
            match item {
                Item::Struct(s) => {
                    if !s.type_params.is_empty() {
                        continue;
                    }
                    let canon = format!("{}.{}", mod_name, s.name);
                    let idx = w.type_by_name[&canon];
                    let mut fields = Vec::new();
                    for f in &s.fields {
                        if let Some(prev) = fields.iter().find(|m: &&FieldMeta| m.name == f.name) {
                            let first_line = prev.line;
                            w.diags.push(
                                Diag::error(
                                    "PN-E003",
                                    &prog.file,
                                    f.line,
                                    format!("字段 `{}` 在 `{}` 内重复声明", f.name, s.name),
                                )
                                .note(format!("首次声明在第 {first_line} 行"))
                                .remedy("字段名在单个 struct 内必须唯一"),
                            );
                        }
                        // SDK 结构里的指针字段按 pointee 参与赋值检查；布局仍由 .pnbi 决定。
                        let mut ty = resolve_ty(&mut w, mod_idx, &f.ty, &prog.file, f.line);
                        if let Ty::Ptr(inner, _) = ty {
                            ty = *inner;
                        }
                        fields.push(FieldMeta {
                            name: f.name.clone(),
                            weak: matches!(ty, Ty::Weak(_)),
                            ty,
                            line: f.line,
                        });
                    }
                    w.types[idx as usize].kind = TypeKind::Struct(fields);
                    if let Some(_d) = &s.deinit {
                        let fn_idx = w.fns.len() as u32;
                        w.types[idx as usize].deinit = Some(fn_idx);
                        w.fns.push(FnMeta {
                            name: format!("{}::{}.deinit", mod_name, s.name),
                            short: "deinit".into(),
                            module: mod_name.clone(),
                            params: vec![ParamMeta {
                                name: "self".into(),
                                ty: Ty::Named(canon.clone(), vec![]),
                                mode: PassMode::Ptr,
                                line: s.line,
                            }],
                            ret: Ty::Unit,
                            deinit_of: Some(idx),
                            file: prog.file.clone(),
                            line: s.line,
                            locals: 1,
                            attrs: FnAttrs::default(),
                            is_async: false,
                        });
                    }
                }
                Item::Enum(e) => {
                    let canon = format!("{}.{}", mod_name, e.name);
                    let idx = w.type_by_name[&canon];
                    let mut variants = Vec::new();
                    for v in &e.variants {
                        let fs: Vec<(String, Ty)> = v
                            .fields
                            .iter()
                            .map(|(n, t)| {
                                (
                                    n.clone(),
                                    resolve_ty(&mut w, mod_idx, t, &prog.file, v.line),
                                )
                            })
                            .collect();
                        variants.push(VariantMeta {
                            name: v.name.clone(),
                            fields: fs,
                        });
                    }
                    w.types[idx as usize].kind = TypeKind::Enum(variants);
                }
                _ => {}
            }
        }
    }

    // 2.6 路径别名：先把 `type X = dll "…"` 收齐，后面 `import f from X` 才认得。
    // 别名不加载任何东西，只把一段地址换成能当模块前缀写的名字。
    for prog in programs.iter() {
        // 源码库别名：这一份文件是被 `type M = lib "…"` 拉进来的，
        // 记下 M → 模块名，供 `M.命名空间.类` 的解析用。
        if let Some(alias) = &prog.from_lib_alias {
            let mod_name = prog.module.clone();
            w.lib_modules.insert(mod_name.clone());
            match w.lib_aliases.get(alias) {
                Some(prev) if prev != &mod_name => {
                    w.diags.push(
                        Diag::error(
                            "PN-R109",
                            &prog.file,
                            1,
                            format!("库别名 `{alias}` 已指向模块 `{prev}`"),
                        )
                        .remedy("一个别名只能指向一份库；换一个别名"),
                    );
                }
                _ => {
                    w.lib_aliases.insert(alias.clone(), mod_name);
                }
            }
        }
        for item in &prog.items {
            if let Item::TypeAlias(a) = item {
                if a.target != AliasTarget::Dll {
                    continue;
                }
                match w.dll_aliases.get(&a.name) {
                    Some(prev) if prev != &a.path => {
                        w.diags.push(
                            Diag::error(
                                "PN-R109",
                                &prog.file,
                                a.line,
                                format!("DLL 别名 `{}` 已被绑定到 `{prev}`", a.name),
                            )
                            .remedy("一个别名只能指向一个地址；换一个别名，或改掉其中一处"),
                        );
                    }
                    _ => {
                        w.dll_aliases.insert(a.name.clone(), a.path.clone());
                    }
                }
            }
        }
    }

    // 库别名当模块别名用：`Kit.Twice(…)` 直接可写（命名空间已在库文件里声明过）。
    // 这是“必须带别名前缀”的落地：不带前缀裸写模块名会命中下面的 W-804。
    let lib_pairs: Vec<(String, String)> = w.lib_aliases.clone().into_iter().collect();
    if !lib_pairs.is_empty() {
        for ms in w.modules.iter_mut() {
            for (a, m) in &lib_pairs {
                if !ms.imports.iter().any(|(x, _)| x == a) && ms.name != *m {
                    ms.imports.push((a.clone(), m.clone()));
                }
            }
        }
    }

    for (pi, prog) in programs.iter().enumerate() {
        let mod_name = prog.module.clone();
        let mod_idx = w.module_by_name[&mod_name];        for item in &prog.items {
            match item {
                Item::Fn(f) => {
                    register_fn(&mut w, mod_idx, pi, f, &prog.file, None);
                }
                Item::Extern(e) => {
                    register_dll_import(&mut w, mod_idx, e, &prog.file);
                }
                // 别名已在 2.6 收齐；这里不重复动作。
                Item::TypeAlias(_) => {}
                Item::Impl(im) => {
                    // `impl` 的目标必须是本模块或已导入模块里真实存在的类型；
                    // 拼错类型名时过去只会得到一堆“找不到方法”，这里直接给出根因。
                    let owner = format!("{}.{}", mod_name, im.ty_name);
                    if w.generic_typs.contains_key(&owner) {
                        w.diags.push(
                            Diag::error(
                                "PN-E003",
                                &prog.file,
                                im.line,
                                format!("`impl {}` 指向泛型 struct：泛型类型的方法尚未支持", im.ty_name),
                            )
                            .remedy(
                                "把方法写成自由泛型函数（`fn area<T>(b: Box<T>) -> …`），或让该 struct 不带类型参数",
                            ),
                        );
                        continue;
                    }
                    if !w.type_by_name.contains_key(&owner)
                        && !matches!(
                            im.ty_name.as_str(),
                            "handle" | "Retained" | "View" | "Pinned" | "List" | "Dictionary"
                        )
                    {
                        w.diags.push(
                            Diag::error(
                                "PN-E003",
                                &prog.file,
                                im.line,
                                format!("`impl {}` 的目标类型不存在", im.ty_name),
                            )
                            .remedy(format!(
                                "检查类型名拼写；跨模块类型请先 `using` 导入，或写成 `impl {}.Name`",
                                mod_name
                            )),
                        );
                    }
                    for f in &im.fns {
                        register_fn(&mut w, mod_idx, pi, f, &prog.file, Some(im.ty_name.clone()));
                    }
                }
                Item::Layer(l) => {
                    for it in &l.items {
                        match it {
                            Item::Fn(f) => register_fn(&mut w, mod_idx, pi, f, &prog.file, None),
                            Item::Struct(s) => {
                                // layer 内类型已在外层注册的情况下不重复
                                let _ = s;
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // 5. 常量求值
    for prog in programs.iter() {
        let mod_idx = w.module_by_name[&prog.module];
        for item in &prog.items {
            if let Item::Const(c) = item {
                let v = const_eval(&c.value, &w, mod_idx);
                let declared = const_decl_kind(&c.ty);
                match v {
                    Some(ConstVal::Int(i)) => {
                        if let Some(k) = declared {
                            if k != ConstKind::Int {
                                w.diags.push(
                                    Diag::error(
                                        "PN-E002",
                                        &prog.file,
                                        c.line,
                                        format!(
                                            "常量 {} 声明为 {}，初值是数值",
                                            c.name,
                                            k.text()
                                        ),
                                    )
                                    .remedy("改初值为对应字面量，或修正声明的类型"),
                                );
                            }
                        }
                        w.modules[mod_idx].consts.insert(c.name.clone(), i);
                    }
                    Some(ConstVal::Str(s)) => {
                        if let Some(k) = declared {
                            if k != ConstKind::Str {
                                w.diags.push(
                                    Diag::error(
                                        "PN-E002",
                                        &prog.file,
                                         c.line,
                                        format!(
                                            "常量 {} 声明为 {}，初值是字符串字面量",
                                            c.name,
                                            k.text()
                                        ),
                                    )
                                    .remedy("宽字符串请写 `u\"…\"`，或用 `String` 声明"),
                                );
                            }
                        }
                        w.modules[mod_idx].const_strs.insert(c.name.clone(), s);
                    }
                    Some(ConstVal::WStr(units)) => {
                        if let Some(k) = declared {
                            if k != ConstKind::WStr {
                                w.diags.push(
                                    Diag::error(
                                        "PN-E002",
                                        &prog.file,
                                         c.line,
                                        format!(
                                            "常量 {} 声明为 {}，初值是宽字符串字面量",
                                            c.name,
                                            k.text()
                                        ),
                                    )
                                    .remedy("把声明类型改写成 `WStr`，或改用普通 `\"…\"` 字面量"),
                                );
                            }
                        }
                        w.modules[mod_idx].const_wstrs.insert(c.name.clone(), units);
                    }
                    None => w.diags.push(Diag::error(
                        "PN-E002",
                        &prog.file,
                        c.line,
                        format!("常量 {} 的值无法静态求值", c.name),
                    )),
                }
            }
        }
    }

    // 6. layer 登记检查（WB-E001 / WB-E002）
    for prog in programs.iter() {
        for item in &prog.items {
            if let Item::Layer(l) = item {
                match wbl.entries.get(&l.name) {
                    None => w.diags.push(
                        Diag::error("WB-E001", &prog.file, l.line, format!("有界层 `{}` 未登记", l.name))
                            .remedy("补 pnb-layer.toml 条目：标识/类/理由/薄层性/规模/审计范围/退场条件/复核"),
                    ),
                    Some(e) => {
                        let span = layer_line_span(l, &prog.items);
                        if let Some(limit) = e.limit_lines {
                            if span > limit {
                                w.diags.push(
                                    Diag::error(
                                        "WB-E002",
                                        &prog.file,
                                        l.line,
                                        format!("有界层 `{}` 规模 {} 行，超出登记上界 {} 行", l.name, span, limit),
                                    )
                                    .remedy("缩小薄层，把逻辑移回本语言侧"),
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    // 7. 检查函数体
    for prog in programs.iter_mut() {
        let (file, mod_name) = (prog.file.clone(), prog.module.clone());
        let mod_idx = w.module_by_name[&mod_name];
        let mut items: Vec<&mut Item> = prog.items.iter_mut().collect();
        // 先收集需要检查的函数索引（名字 → 全局索引）
        let mut fn_map: Vec<(String, u32)> = Vec::new();
        for (name, idx) in w.modules[mod_idx].fns.iter() {
            fn_map.push((name.clone(), *idx));
        }
        for it in items.iter_mut() {
            match it {
                Item::Fn(f) => {
                    let key = f.name.clone();
                    let gidx = fn_map.iter().find(|(n, _)| *n == key).map(|(_, i)| *i);
                    if let Some(g) = gidx {
                        check_fn(&mut w, mod_idx, &file, g, f);
                    }
                }
                Item::Impl(im) => {
                    for f in &mut im.fns {
                        let key = format!("{}::{}", im.ty_name, f.name);
                        let gidx = fn_map.iter().find(|(n, _)| *n == key).map(|(_, i)| *i);
                        if let Some(g) = gidx {
                            check_fn(&mut w, mod_idx, &file, g, f);
                        }
                    }
                }
                Item::Layer(l) => {
                    for it2 in &mut l.items {
                        if let Item::Fn(f) = it2 {
                            let key = f.name.clone();
                            let gidx = fn_map.iter().find(|(n, _)| *n == key).map(|(_, i)| *i);
                            if let Some(g) = gidx {
                                check_fn(&mut w, mod_idx, &file, g, f);
                            }
                        }
                    }
                }
                Item::Struct(s) => {
                    if !s.type_params.is_empty() {
                        continue;
                    }
                    if let Some(d) = s.deinit.as_mut() {
                        let ty_idx = w.type_by_name[&format!("{}.{}", mod_name, s.name)];
                        let Some(g) = w.types[ty_idx as usize].deinit else {
                            // 类型元数据里没有 deinit 索引，而结构体声明里有：两份数据不一致。
                            // 早先这里 unwrap，坏源码能把编译器打崩；跳过检查比崩掉好，但不能装没事。
                            debug_assert!(false, "结构体 deinit 与类型元数据不一致：{}", s.name);
                            continue;
                        };
                        check_deinit(&mut w, mod_idx, &file, g, d);
                    }
                }
                _ => {}
            }
        }
    }

    // 7b. 单态化产物写回程序：实例函数必须在代码生成前回到所属模块的 items 里。
    // 结构体实例在 `instantiate_struct` 里已经把 `TypeMeta` 登记好，`type_infos`
    // 直接遍历 `w.types`，因此不需要回到 items。
    let pend = std::mem::take(&mut w.pending_items);
    for (pi, item) in pend {
        if let Some(p) = programs.get_mut(pi) {
            p.items.push(item);
        }
    }

    // 7c. 句柄角色推断（A7）：源码只写 `handle<T>`；逃出本帧的值提升为拥有型。
    // 必须在单态化产物回写之后跑，否则泛型实例里的局部会漏判。
    let mut promotions = Vec::new();
    for p in programs.iter_mut() {
        promotions.extend(crate::lifetime::infer_program(p));
    }
    w.handle_promotions = promotions;

    // 8. 对称持有：被暴露给外部域的类型，其强引用闭包里不得出现引用计数持有。
    // 暴露点有两类：`[exposed]` 标注的类型（首选），以及历史上 `Root::pin` 的逐值登记。
    // COM 投影只暴露统一 IUnknown 契约，因此按“任何 Retained 字段”保守判定。
    let mut exposures = w.exposures.clone();
    for (i, t) in w.types.iter().enumerate() {
        if t.attrs.exposed {
            exposures.push(Exposure {
                ty: i as u32,
                file: t.file.clone(),
                line: t.line,
            });
        }
    }
    exposures.sort_by_key(|e| (e.ty, e.line));
    exposures.dedup_by_key(|e| e.ty);
    for e in exposures {
        let meta = &w.types[e.ty as usize];
        if meta.attrs.cycle_accepted.is_some() {
            continue;
        }
        let ty = Ty::Named(meta.name.clone(), Vec::new());
        if let Some(path) = w.retained_path(&ty, 0) {
            let name = meta.short.clone();
            w.diags.push(
                Diag::error(
                    "XL-E004",
                    &e.file,
                    e.line,
                    format!(
                        "对称持有：{} 暴露给外部域（[exposed]），且强引用闭包包含引用计数持有：{}{}（外部对端在编译期不可见）",
                        name, name, path
                    ),
                )
                .remedy("(1) 把 peer 改为弱持有：登记表编号 + 回调时查询，断掉跨域环；(2) 或标注 cycle(accepted, \"…\") 显式接受泄漏，并登记配额"),
            );
        }
    }

    w
}

fn layer_line_span(l: &LayerDecl, all: &[Item]) -> usize {
    // 近似规模：层内各项最后一行 - 层起始行
    let mut max_line = l.line;
    for it in &l.items {
        match it {
            Item::Fn(f) => max_line = max_line.max(fn_max_line(f)),
            Item::Struct(s) => max_line = max_line.max(s.line + s.fields.len() as u32 + 2),
            Item::Const(c) => max_line = max_line.max(c.line),
            _ => {}
        }
    }
    let _ = all;
    (max_line - l.line + 1) as usize
}

fn fn_max_line(f: &FnDecl) -> u32 {
    let mut max = f.line;
    for s in &f.body.stmts {
        max = max.max(stmt_line(s));
    }
    if let Some(t) = &f.body.tail {
        max = max.max(t.line);
    }
    max
}

fn stmt_line(s: &Stmt) -> u32 {
    match s {
        Stmt::Let { line, .. }
        | Stmt::Assign { line, .. }
        | Stmt::AssignOp { line, .. }
        | Stmt::While { line, .. }
        | Stmt::Loop { line, .. } => *line,
        Stmt::For { line, .. } | Stmt::DoWhile { line, .. } => *line,
        Stmt::Try { line, .. } | Stmt::Unsafe { line, .. } => *line,
        Stmt::Expr(e) => e.line,
        Stmt::Return(_, l) | Stmt::Break(l) | Stmt::Continue(l) => *l,
    }
}

enum ConstVal {
    Int(i64),
    Str(String),
    WStr(Vec<u16>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ConstKind {
    Int,
    Str,
    WStr,
}

impl ConstKind {
    fn text(self) -> &'static str {
        match self {
            ConstKind::Int => "数值",
            ConstKind::Str => "String",
            ConstKind::WStr => "WStr",
        }
    }
}

/// 常量声明的类型决定登记到哪张表：`String` 走 UTF-8，`WStr` 保留原始 UTF-16 码元，
/// 整数/浮点/布尔统一按 `i64` 存。
fn const_decl_kind(ty: &Ty) -> Option<ConstKind> {
    match ty {
        Ty::Named(n, _) if n == "WStr" || n == "wstr" => Some(ConstKind::WStr),
        Ty::Named(n, _) if n == "String" || n == "string" => Some(ConstKind::Str),
        Ty::Prim(p) if p.is_int() || p.is_float() => Some(ConstKind::Int),
        Ty::Prim(crate::ty::Prim::Bool) => Some(ConstKind::Int),
        _ => None,
    }
}

fn const_eval(e: &Expr, _w: &World, _mod_idx: usize) -> Option<ConstVal> {
    match &e.kind {
        ExprKind::Int(i) => Some(ConstVal::Int(*i)),
        // 大无符号字面量的位模式在 i64 里是负数；这里不折成常量，
        // 让 `-` 折叠和范围检查都按原样处理，避免 `wrapping_neg` 掩盖错误。
        ExprKind::UInt(_) => None,
        ExprKind::Bool(b) => Some(ConstVal::Int(if *b { 1 } else { 0 })),
        ExprKind::Str(s) => Some(ConstVal::Str(s.clone())),
        // 宽字符串常量必须保留 UTF-16 码元：逐 u16 转 char 会把代理对折成 U+FFFD。
        ExprKind::WStr(w) => Some(ConstVal::WStr(w.clone())),
        ExprKind::Unary { op: "-", expr } => match const_eval(expr, _w, _mod_idx) {
            Some(ConstVal::Int(i)) => Some(ConstVal::Int(i.wrapping_neg())),
            _ => None,
        },
        _ => None,
    }
}

fn dll_param_supported(ty: &Ty) -> bool {
    match ty {
        Ty::Prim(_) => true,
        Ty::Named(n, _) => matches!(
            n.as_str(),
            "handle" | "Retained" | "String" | "WStr" | "Bytes" | "BytesMut"
        ),
        _ => false,
    }
}

fn dll_return_supported(ty: &Ty) -> bool {
    match ty {
        Ty::Unit => true,
        Ty::Prim(_) => true,
        Ty::Named(n, _) => matches!(
            n.as_str(),
            "handle" | "String" | "WStr" | "Bytes" | "BytesMut"
        ),
        _ => false,
    }
}

/// 语言类型 → DLL 边界的默认 ABI 落地类型。`[DLL="…"]` 的类型转换要求
/// 必须显式写出同一关系，检查器拿它做交叉核对，运行时按它搬运。
pub fn dll_abi(ty: &Ty) -> String {
    match ty {
        Ty::Unit => String::new(),
        Ty::Prim(p) => p.name().to_string(),
        Ty::Named(n, args) => match n.as_str() {
            "WStr" | "WStrBuf" => "lpcwstr".into(),
            "String" => "lpstr".into(),
            "Bytes" | "BytesMut" => "buffer".into(),
            "handle" => "handle".into(),
            "Retained" => "object_ptr".into(),
            "IntPtr" | "intptr" => "intptr".into(),
            "UIntPtr" | "uintptr" => "uintptr".into(),
            _ => {
                if let Some(inner) = args.first() {
                    dll_abi(inner)
                } else {
                    "intptr".into()
                }
            }
        },
        _ => "intptr".into(),
    }
}

/// ABI 名字与语言类型是否一致。整型宽度必须完全相同；指针类（intptr/uintptr/
/// handle/object_ptr/lpstr/lpcwstr/buffer）只要求都是指针宽度，允许句柄写成 intptr。
fn dll_abi_matches(ty: &Ty, abi: &str) -> bool {
    let want = dll_abi(ty);
    if want == abi {
        return true;
    }
    let ptr = |s: &str| {
        matches!(
            s,
            "intptr" | "uintptr" | "handle" | "object_ptr" | "lpstr" | "lpcwstr" | "buffer"
        )
    };
    if ptr(&want) && ptr(abi) {
        return true;
    }
    // BOOL 在 Win32 上就是 32 位整数。
    matches!((want.as_str(), abi), ("bool", "bool32") | ("bool32", "bool"))
}

fn dll_abi_known(abi: &str) -> bool {
    matches!(
        abi,
        "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32" | "uint64"
            | "float32" | "float64" | "bool32" | "intptr" | "uintptr" | "handle" | "object_ptr"
            | "lpstr" | "lpcwstr" | "buffer"
    )
}

fn register_dll_import(w: &mut World, mod_idx: usize, e: &DllImportDecl, file: &str) {
    // `import f from User32` 写法里的 `dll` 是别名，这里换成真实地址。
    // 找不到别名时保留原文（兼容 `[DLL="路径"]` 这种直写地址的老写法）。
    let dll_name = w
        .dll_aliases
        .get(&e.dll)
        .cloned()
        .unwrap_or_else(|| e.dll.clone());
    if w.modules[mod_idx].proj_fns.contains_key(&e.name)
        || w.modules[mod_idx].fns.contains_key(&e.name)
    {
        w.diags.push(
            Diag::error(
                "PN-E001",
                file,
                e.line,
                format!("DLL 导入名字 `{}` 与本模块已有函数重名", e.name),
            )
            .remedy("改名，或删掉其中一份声明"),
        );
        return;
    }
    let mut params = Vec::new();
    let mut convs = Vec::new();
    for p in &e.params {
        let ty = resolve_ty(w, mod_idx, &p.ty, file, p.line);
        if !dll_param_supported(&ty) {
            w.diags.push(
                Diag::error(
                    "PN-E010",
                    file,
                    p.line,
                    format!(
                        "DLL 导入参数 `{}` 的类型 `{}` 暂不支持直接封送",
                        p.name,
                        ty.display()
                    ),
                )
                .remedy("改用 intptr / int32 / uint32 / WStr / String / handle<T>；结构体按值传请走 .pnbi 投影模板"),
            );
            return;
        }
        let Some((_, abi, _)) = e.conv.iter().find(|(n, _, _)| n == &p.name) else {
            w.diags.push(
                Diag::error(
                    "PN-E012",
                    file,
                    e.line,
                    format!("参数 `{}` 缺少类型转换要求", p.name),
                )
                .remedy(format!(
                    "在签名后的块里写 `{}: {};`，写明这个语言类型落到哪种 ABI 类型",
                    p.name,
                    dll_abi(&ty)
                )),
            );
            return;
        };
        if !dll_abi_known(abi) {
            w.diags.push(
                Diag::error(
                    "PN-E013",
                    file,
                    e.line,
                    format!("未知的 ABI 类型 `{abi}`"),
                )
                .remedy("可用：int32/uint32/int64/uint64/intptr/uintptr/bool32/lpcwstr/lpstr/handle/object_ptr/buffer/float32/float64"),
            );
            return;
        }
        if !dll_abi_matches(&ty, abi) {
            w.diags.push(
                Diag::error(
                    "PN-E014",
                    file,
                    e.line,
                    format!(
                        "参数 `{}` 的签名类型 `{}` 与声明的 ABI 类型 `{}` 对不上",
                        p.name,
                        ty.display(),
                        abi
                    ),
                )
                .remedy(format!("要么把声明改成 `{}`，要么把签名类型改成 {} 对应的语言类型", dll_abi(&ty), abi)),
            );
            return;
        }
        convs.push(abi.clone());
        params.push(ParamMeta {
            name: p.name.clone(),
            ty,
            mode: PassMode::Ptr,
            line: p.line,
        });
    }
    let ret = resolve_ty(w, mod_idx, &e.ret, file, e.line);
    if !dll_return_supported(&ret) {
        w.diags.push(
            Diag::error(
                "PN-E010",
                file,
                e.line,
                format!("DLL 导入返回类型 `{}` 暂不支持直接封送", ret.display()),
            )
            .remedy("返回 intptr / int32 / handle<T>，或把字符串/结构体交给 .pnbi 投影处理"),
        );
        return;
    }
    let ret_conv = match &e.ret_conv {
        Some(abi)
            if matches!(abi.as_str(), "lpstr" | "lpcwstr")
                && matches!(
                    ret,
                    Ty::Named(ref n, _) if n == "String" || n == "WStr"
                ) =>
        {
            abi.clone()
        }
        Some(abi) if matches!(abi.as_str(), "lpstr" | "lpcwstr") => {
            w.diags.push(
                Diag::error(
                    "PN-E015",
                    file,
                    e.line,
                    format!("返回 `{abi}` 需要签名返回 String 或 WStr"),
                )
                .remedy("把返回类型改成 String/WStr，或返回 intptr 由调用方接管"),
            );
            return;
        }
        Some(abi) if matches!(abi.as_str(), "buffer" | "object_ptr") => {
            w.diags.push(
                Diag::error(
                    "PN-E015",
                    file,
                    e.line,
                    format!("返回值不能直接是 `{abi}`；语言侧需要所有权，请返回 intptr 或 Bytes"),
                )
                .remedy("返回 intptr / handle<T> / String / WStr，由调用方或投影层接管释放"),
            );
            return;
        }
        Some(abi) if dll_abi_known(abi) => {
            if !dll_abi_matches(&ret, abi) && !matches!(ret, Ty::Unit) {
                w.diags.push(
                    Diag::error(
                        "PN-E014",
                        file,
                        e.line,
                        format!("返回值 `{}` 与声明的 ABI 类型 `{abi}` 对不上", ret.display()),
                    )
                    .remedy(format!("返回值对应的 ABI 类型是 `{}`", dll_abi(&ret))),
                );
                return;
            }
            abi.clone()
        }
        Some(abi) => {
            w.diags.push(
                Diag::error(
                    "PN-E013",
                    file,
                    e.line,
                    format!("未知的 ABI 类型 `{abi}`"),
                )
                .remedy("可用：int32/uint32/int64/uint64/intptr/uintptr/handle/bool32"),
            );
            return;
        }
        None => dll_abi(&ret),
    };
    let idx = w.proj_fns.len() as u32;
    w.proj_fns.push(ProjFnMeta {
        // 投影表按真实导出名调用；源码里的名字只作为本模块的别名。
        name: e.entry.clone(),
        abi: format!("dll:{}", dll_name),
        module: w.modules[mod_idx].name.clone(),
        raw: RawFn {
            name: e.entry.clone(),
            params: Vec::new(),
            ret: IdlTy::Unit,
            cc: e.cc.clone(),
            import: e.entry.clone(),
            line: e.line,
        },
        map: MapFn {
            name: e.name.clone(),
            params: Vec::new(),
            ret: IdlTy::Unit,
            invalid: None,
            error_last: false,
            on_error_release: None,
            status: None,
            partial: None,
            contract: None,
            line: e.line,
        },
        params,
        ret,
        conv: convs,
        ret_conv,
    });
    w.modules[mod_idx].proj_fns.insert(e.name.clone(), idx);
}

fn register_fn(
    w: &mut World,
    mod_idx: usize,
    prog: usize,
    f: &FnDecl,
    file: &str,
    owner: Option<String>,
) {
    // 泛型函数只登记模板：它的形参/返回值里含类型变量，无法解析成真实类型，
    // 也不能进符号表参与普通调用。使用点会单态化出普通函数。
    if !f.type_params.is_empty() {
        let key = match &owner {
            Some(t) => format!("{}::{}", t, f.name),
            None => f.name.clone(),
        };
        let full = format!("{}.{}", w.modules[mod_idx].name, key);
        if w.generic_fns.contains_key(&full) {
            w.diags.push(
                Diag::error(
                    "PN-E003",
                    file,
                    f.line,
                    format!("泛型函数 `{key}` 在模块内重复定义"),
                )
                .remedy("泛型函数的模板名在同一模块内必须唯一"),
            );
            return;
        }
        let idx = w.gfn_tpls.len() as u32;
        w.gfn_tpls.push(GenericFnTpl {
            module: w.modules[mod_idx].name.clone(),
            prog,
            decl: f.clone(),
        });
        w.generic_fns.insert(full, idx);
        return;
    }
    if f.unsafe_cpp && !w.allow_unsafe {
        w.diags.push(
            Diag::error(
                "PN-U001",
                file,
                f.line,
                format!(
                    "函数 `{}` 来自 `[Unsafe(CPP)]`，但当前项目未允许不安全代码",
                    f.name
                ),
            )
            .remedy(
                "在 IDE 的“项目属性”勾选“允许不安全代码”，或在 .pnbproj 的 [project] 写 allow_unsafe = true",
            ),
        );
    }
    let key = match &owner {
        Some(t) => format!("{}::{}", t, f.name),
        None => f.name.clone(),
    };
    // 同名函数在同一模块内只能有一个定义：以前后一份会静默覆盖前一份的登记，
    // 调用点于是调用到“看不见的第二份”，这里改为报错并保留首次登记。
    if let Some(prev) = w.modules[mod_idx].fns.get(&key).copied() {
        let first = &w.fns[prev as usize];
        let first_file = first.file.clone();
        let first_line = first.line;
        w.diags.push(
            Diag::error(
                "PN-E003",
                file,
                f.line,
                format!("函数 `{key}` 在模块内重复定义"),
            )
            .note(format!("首次定义：{first_file}:{first_line}"))
            .remedy("改名，或把第二个定义放进 `impl` 里（`impl` 方法名与模块函数名分属不同索引空间）"),
        );
        return;
    }
    let mod_name = w.modules[mod_idx].name.clone();
    let params: Vec<ParamMeta> = f
        .params
        .iter()
        .map(|p| ParamMeta {
            name: p.name.clone(),
            ty: resolve_ty(w, mod_idx, &p.ty, file, p.line),
            mode: p.mode,
            line: p.line,
        })
        .collect();
    let ret = resolve_ty(w, mod_idx, &f.ret, file, f.line);
    let idx = w.fns.len() as u32;
    w.fns.push(FnMeta {
        name: format!("{}.{}", mod_name, key),
        short: key.clone(),
        module: mod_name,
        params,
        ret,
        deinit_of: None,
        file: file.to_string(),
        line: f.line,
        locals: 0,
        attrs: f.attrs.clone(),
        is_async: f.is_async,
    });
    w.modules[mod_idx].fns.insert(key, idx);
}

/// 把语法类型解析成规范名：用户类型 → `module.Name`，投影类型 → `abi.Name`。
fn resolve_ty(w: &mut World, mod_idx: usize, ty: &Ty, file: &str, line: u32) -> Ty {
    match ty {
        Ty::Unit => Ty::Unit,
        Ty::Prim(p) => Ty::Prim(*p),
        Ty::Ptr(inner, m) => Ty::Ptr(Box::new(resolve_ty(w, mod_idx, inner, file, line)), *m),
        Ty::Weak(inner) => Ty::Weak(Box::new(resolve_ty(w, mod_idx, inner, file, line))),
        Ty::Named(name, args) => {
            let resolved_args: Vec<Ty> = args
                .iter()
                .map(|a| resolve_ty(w, mod_idx, a, file, line))
                .collect();
            let mod_name = w.modules[mod_idx].name.clone();
            // 泛型 struct 的用法：按类型实参单态化成真实类型。
            if let Some(tpl) = generic_type_lookup(w, mod_idx, name) {
                return match instantiate_struct(w, tpl, &resolved_args, file, line) {
                    Some(i) => Ty::Named(w.types[i as usize].name.clone(), Vec::new()),
                    None => Ty::Unit,
                };
            }
            if w.type_by_name.contains_key(name) {
                return Ty::Named(name.clone(), resolved_args);
            }
            if BUILTIN_TYPES.contains(&name.as_str())
                || matches!(name.as_str(), "handle" | "Retained" | "View" | "Pinned")
            {
                return Ty::Named(name.clone(), resolved_args);
            }
            if let Some(p) = Prim::parse(name) {
                return Ty::Prim(p);
            }
            if let Some(idx) = w.modules[mod_idx].types.get(name) {
                return Ty::Named(w.types[*idx as usize].name.clone(), resolved_args);
            }
            let imports: Vec<(String, String)> = w.modules[mod_idx].imports.clone();
            for (_alias, target) in &imports {
                if let Some(tidx) = w.module_by_name.get(target) {
                    if let Some(idx) = w.modules[*tidx].types.get(name) {
                        return Ty::Named(w.types[*idx as usize].name.clone(), resolved_args);
                    }
                }
            }
            // `别名.类型` / `别名::类型`
            let qual = name.split_once('.').or_else(|| name.split_once("::"));
            if let Some((alias, tname)) = qual {
                for (a, target) in &imports {
                    if a == alias {
                        if let Some(tidx) = w.module_by_name.get(target) {
                            if let Some(idx) = w.modules[*tidx].types.get(tname) {
                                return Ty::Named(
                                    w.types[*idx as usize].name.clone(),
                                    resolved_args,
                                );
                            }
                        }
                    }
                }
            }
            // 全局唯一短名（跨模块类型引用）
            let local = format!("{}.{}", mod_name, name);
            let mut cands: Vec<(String, String)> = Vec::new();
            for (n, idx) in &w.type_by_name {
                if n.ends_with(&format!(".{}", name)) && *n != local {
                    let tm = &w.types[*idx as usize];
                    let file = w
                        .modules
                        .iter()
                        .find(|m| m.name == tm.module)
                        .map(|m| m.file.clone())
                        .unwrap_or_default();
                    cands.push((n.clone(), file));
                }
            }
            match cands.len() {
                0 => {}
                1 => return Ty::Named(cands[0].0.clone(), resolved_args),
                _ => {
                    // 短名同时命中多个模块：过去只报“无法解析”，看不出到底撞了谁。
                    let mut d = Diag::error(
                        "PN-E001",
                        file,
                        line,
                        format!("类型 `{}` 在多个模块中都存在，无法确定指向", name),
                    );
                    for (canon, f) in &cands {
                        d = d.note(format!("候选：{canon}（{f}）"));
                    }
                    w.diags.push(d.remedy("用 `别名.类型` 限定来源，或赋予类型不同的名字"));
                    return Ty::Named(name.clone(), resolved_args);
                }
            }
            w.diags.push(
                Diag::error("PN-E001", file, line, format!("无法解析类型 `{}`", name))
                    .remedy("检查拼写，或补 import；跨模块类型请使用模块别名限定"),
            );
            Ty::Named(name.clone(), resolved_args)
        }
    }
}

// ---------------------------------------------------------------------------
// 泛型：单态化
//
// 语言不引入运行期泛型。泛型函数/结构体只是模板：使用点按实参（或注解）推断出
// 具体类型，把模板 AST 克隆一份、替换掉类型变量，再当作普通声明登记。于是
// 代码生成、字节码、VM、原生后端看到的全是普通函数与普通结构体。
// ---------------------------------------------------------------------------

/// 把语法类型里的类型变量换成具体类型。只替换“不带实参的命名类型”，
/// 因此 `T` 会被替换，而 `Box<T>` 里的 `Box` 不会。
pub fn subst_ty(t: &Ty, m: &HashMap<String, Ty>) -> Ty {
    match t {
        Ty::Named(n, args) if args.is_empty() => m.get(n).cloned().unwrap_or_else(|| t.clone()),
        Ty::Named(n, args) => Ty::Named(n.clone(), args.iter().map(|a| subst_ty(a, m)).collect()),
        Ty::Ptr(i, mu) => Ty::Ptr(Box::new(subst_ty(i, m)), *mu),
        Ty::Weak(i) => Ty::Weak(Box::new(subst_ty(i, m))),
        _ => t.clone(),
    }
}

/// 类型里是否还残留未绑定的类型变量。
pub fn ty_has_var(t: &Ty, names: &[String]) -> bool {
    match t {
        Ty::Named(n, args) => {
            (args.is_empty() && names.iter().any(|x| x == n))
                || args.iter().any(|a| ty_has_var(a, names))
        }
        Ty::Ptr(i, _) => ty_has_var(i, names),
        Ty::Weak(i) => ty_has_var(i, names),
        _ => false,
    }
}

/// 实例内部名：`Max$int32`、`Box$List_int32_`。只保留字母数字，避免汇编器/链接器
/// 对 `<`、`,`、`.` 之类字符过敏。
fn mangle_args(args: &[Ty]) -> String {
    let mut out = String::new();
    for (i, a) in args.iter().enumerate() {
        if i > 0 {
            out.push('_');
        }
        let text = a.display();
        let mut prev_us = false;
        for ch in text.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch);
                prev_us = false;
            } else if !prev_us {
                out.push('_');
                prev_us = true;
            }
        }
    }
    out
}

fn subst_expr(e: &mut Expr, m: &HashMap<String, Ty>) {
    if let Some(t) = &e.ty {
        e.ty = Some(subst_ty(t, m));
    }
    match &mut e.kind {
        ExprKind::Cast { expr, ty } => {
            subst_expr(expr, m);
            *ty = subst_ty(ty, m);
        }
        ExprKind::Call { callee, args, .. } => {
            subst_expr(callee, m);
            for a in args.iter_mut() {
                subst_expr(a, m);
            }
        }
        ExprKind::Field(o, _) => subst_expr(o, m),
        ExprKind::StructLit { fields, .. } => {
            for (_, v) in fields.iter_mut() {
                subst_expr(v, m);
            }
        }
        ExprKind::Unary { expr, .. } => subst_expr(expr, m),
        ExprKind::Binary { lhs, rhs, .. } => {
            subst_expr(lhs, m);
            subst_expr(rhs, m);
        }
        ExprKind::If {
            cond,
            then_blk,
            else_blk,
        } => {
            subst_expr(cond, m);
            subst_block(then_blk, m);
            if let Some(b) = else_blk {
                subst_expr(b, m);
            }
        }
        ExprKind::Match { scrut, arms } => {
            subst_expr(scrut, m);
            for a in arms.iter_mut() {
                subst_expr(&mut a.body, m);
            }
        }
        ExprKind::Block(b) | ExprKind::Guard(b) => subst_block(b, m),
        ExprKind::Try(i) | ExprKind::Move(i) => subst_expr(i, m),
        ExprKind::Interp(parts) => {
            for p in parts.iter_mut() {
                if let InterpPart::Expr(x) = p {
                    subst_expr(x, m);
                }
            }
        }
        _ => {}
    }
}

fn subst_stmt(s: &mut Stmt, m: &HashMap<String, Ty>) {
    match s {
        Stmt::Let { ty, value, .. } => {
            if let Some(t) = ty {
                *t = subst_ty(t, m);
            }
            if let Some(v) = value {
                subst_expr(v, m);
            }
        }
        Stmt::Assign { target, value, .. } | Stmt::AssignOp { target, value, .. } => {
            subst_expr(target, m);
            subst_expr(value, m);
        }
        Stmt::Expr(e) => subst_expr(e, m),
        Stmt::While { cond, body, .. } => {
            subst_expr(cond, m);
            subst_block(body, m);
        }
        Stmt::For {
            init,
            cond,
            step,
            body,
            ..
        } => {
            if let Some(i) = init {
                subst_stmt(i, m);
            }
            if let Some(c) = cond {
                subst_expr(c, m);
            }
            if let Some(s) = step {
                subst_stmt(s, m);
            }
            subst_block(body, m);
        }
        Stmt::DoWhile { body, cond, .. } => {
            subst_block(body, m);
            subst_expr(cond, m);
        }
        Stmt::Loop { body, .. } => subst_block(body, m),
        Stmt::Unsafe { body, .. } => subst_block(body, m),
        Stmt::Return(v, _) => {
            if let Some(e) = v {
                subst_expr(e, m);
            }
        }
        Stmt::Try {
            body,
            catch_block,
            finally,
            ..
        } => {
            subst_block(body, m);
            if let Some(b) = catch_block {
                subst_block(b, m);
            }
            if let Some(b) = finally {
                subst_block(b, m);
            }
        }
        Stmt::Break(_) | Stmt::Continue(_) => {}
    }
}

fn subst_block(b: &mut Block, m: &HashMap<String, Ty>) {
    for s in b.stmts.iter_mut() {
        subst_stmt(s, m);
    }
    if let Some(t) = &mut b.tail {
        subst_expr(t, m);
    }
}

/// 把模板函数整体替换成具体实例（形参、返回值、函数体里的类型标注）。
pub fn subst_fn_decl(f: &mut FnDecl, m: &HashMap<String, Ty>) {
    for p in f.params.iter_mut() {
        p.ty = subst_ty(&p.ty, m);
    }
    f.ret = subst_ty(&f.ret, m);
    subst_block(&mut f.body, m);
}

/// 类型名 → 泛型结构体模板：本模块短名、导入模块短名、`别名.类型`、全局唯一短名。
pub fn generic_type_lookup(w: &World, mod_idx: usize, name: &str) -> Option<u32> {
    if w.generic_typs.is_empty() {
        return None;
    }
    let mod_name = w.modules[mod_idx].name.clone();
    let local = format!("{}.{}", mod_name, name);
    if let Some(t) = w.generic_typs.get(&local) {
        return Some(*t);
    }
    for (_alias, target) in &w.modules[mod_idx].imports {
        let key = format!("{}.{}", target, name);
        if let Some(t) = w.generic_typs.get(&key) {
            return Some(*t);
        }
    }
    if let Some((alias, tname)) = name.split_once('.').or_else(|| name.split_once("::")) {
        for (a, target) in &w.modules[mod_idx].imports {
            if a == alias {
                let key = format!("{}.{}", target, tname);
                if let Some(t) = w.generic_typs.get(&key) {
                    return Some(*t);
                }
            }
        }
    }
    let suffix = format!(".{}", name);
    let cands: Vec<u32> = w
        .generic_typs
        .iter()
        .filter(|(k, _)| k.ends_with(&suffix))
        .map(|(_, v)| *v)
        .collect();
    if cands.len() == 1 {
        return Some(cands[0]);
    }
    None
}

/// `Box<int32>` → 登记（或复用）单态化实例 `mod.Box$int32`。
pub fn instantiate_struct(
    w: &mut World,
    tpl_idx: u32,
    args: &[Ty],
    file: &str,
    line: u32,
) -> Option<u32> {
    let tpl = w.gty_tpls.get(tpl_idx as usize)?.clone();
    let want = tpl.decl.type_params.len();
    if args.len() != want {
        w.diags.push(
            Diag::error(
                "PN-E003",
                file,
                line,
                format!(
                    "泛型 struct `{}` 需要 {} 个类型实参，实际给了 {} 个",
                    tpl.decl.name,
                    want,
                    args.len()
                ),
            )
            .remedy(format!(
                "写成 `{}<{}>`",
                tpl.decl.name,
                tpl.decl.type_params.join(", ")
            )),
        );
        return None;
    }
    let mangled = format!("{}${}", tpl.decl.name, mangle_args(args));
    let canon = format!("{}.{}", tpl.module, mangled);
    if let Some(i) = w.type_by_name.get(&canon) {
        return Some(*i);
    }
    let map: HashMap<String, Ty> = tpl
        .decl
        .type_params
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect();
    let mi = w.module_by_name[&tpl.module];
    // 先占位再解析字段：`Node<T> { next: Option<Node<T>> }` 会在这条路径上回指自身。
    let idx = w.add_type(TypeMeta {
        name: canon.clone(),
        short: mangled.clone(),
        kind: TypeKind::Struct(Vec::new()),
        attrs: TypeAttrs {
            exclusive: tpl.decl.attrs.exclusive,
            safe: tpl.decl.attrs.safe,
            local: tpl.decl.attrs.local,
            exposed: tpl.decl.attrs.exposed,
            cycle_accepted: tpl.decl.attrs.cycle_accepted.clone(),
            external_cycle: tpl.decl.attrs.external_cycle,
        },
        deinit: None,
        file: file.to_string(),
        line,
        module: tpl.module.clone(),
    });
    w.modules[mi].types.insert(mangled.clone(), idx);
    let mut fields: Vec<FieldMeta> = Vec::new();
    for f in &tpl.decl.fields {
        if let Some(prev) = fields.iter().find(|m| m.name == f.name) {
            let first_line = prev.line;
            w.diags.push(
                Diag::error(
                    "PN-E003",
                    file,
                    f.line,
                    format!("字段 `{}` 在 `{}` 内重复声明", f.name, tpl.decl.name),
                )
                .note(format!("首次声明在第 {first_line} 行")),
            );
            continue;
        }
        let mut ty = resolve_ty(w, mi, &subst_ty(&f.ty, &map), file, f.line);
        if let Ty::Ptr(inner, _) = ty {
            ty = *inner;
        }
        fields.push(FieldMeta {
            name: f.name.clone(),
            weak: matches!(ty, Ty::Weak(_)),
            ty,
            line: f.line,
        });
    }
    w.types[idx as usize].kind = TypeKind::Struct(fields);
    Some(idx)
}

/// 泛型函数按类型实参单态化：登记 `FnMeta`、立即检查实例函数体（实例里可能再触发
/// 新的单态化），最后把已检查的 `FnDecl` 排进待写回队列供代码生成使用。
pub fn instantiate_fn(
    w: &mut World,
    tpl_idx: u32,
    args: &[Ty],
    file: &str,
    line: u32,
) -> Option<u32> {
    let tpl = w.gfn_tpls.get(tpl_idx as usize)?.clone();
    let want = tpl.decl.type_params.len();
    if args.len() != want {
        w.diags.push(
            Diag::error(
                "PN-E003",
                file,
                line,
                format!(
                    "泛型函数 `{}` 需要 {} 个类型实参，实际给了 {} 个",
                    tpl.decl.name,
                    want,
                    args.len()
                ),
            )
            .remedy(format!(
                "写成 `{}<{}>(…)`",
                tpl.decl.name,
                tpl.decl.type_params.join(", ")
            )),
        );
        return None;
    }
    let base = match &tpl.decl.owner {
        Some(o) => format!("{}::{}", o, tpl.decl.name),
        None => tpl.decl.name.clone(),
    };
    let key = format!("{}${}", base, mangle_args(args));
    let mi = w.module_by_name[&tpl.module];
    if let Some(i) = w.modules[mi].fns.get(&key) {
        return Some(*i);
    }
    let map: HashMap<String, Ty> = tpl
        .decl
        .type_params
        .iter()
        .cloned()
        .zip(args.iter().cloned())
        .collect();
    let mut inst = tpl.decl.clone();
    subst_fn_decl(&mut inst, &map);
    inst.type_params.clear();
    inst.owner = None;
    inst.name = key.clone();
    let params: Vec<ParamMeta> = inst
        .params
        .iter()
        .map(|p| ParamMeta {
            name: p.name.clone(),
            ty: resolve_ty(w, mi, &p.ty, file, p.line),
            mode: p.mode,
            line: p.line,
        })
        .collect();
    let ret = resolve_ty(w, mi, &inst.ret, file, inst.line);
    let idx = w.fns.len() as u32;
    w.fns.push(FnMeta {
        name: format!("{}.{}", tpl.module, key),
        short: key.clone(),
        module: tpl.module.clone(),
        params,
        ret,
        deinit_of: None,
        file: file.to_string(),
        line,
        locals: 0,
        attrs: inst.attrs.clone(),
        is_async: inst.is_async,
    });
    // 先登记再检查函数体：`fn F<T>(x: T) { F(x) }` 这类自引用才会命中已有实例。
    w.modules[mi].fns.insert(key, idx);
    let mfile = w.modules[mi].file.clone();
    check_fn(w, mi, &mfile, idx, &mut inst);
    w.pending_items.push((tpl.prog, Item::Fn(inst)));
    Some(idx)
}

/// 形参类型与实参类型的结构化匹配：绑定类型变量，其余部分按相容性判断。
pub fn unify_tvars(
    names: &[String],
    bind: &mut HashMap<String, Ty>,
    pat: &Ty,
    actual: &Ty,
) -> Result<(), String> {
    match pat {
        Ty::Named(n, a) if a.is_empty() && names.iter().any(|x| x == n) => {
            match bind.get(n) {
                Some(prev) if prev != actual => Err(format!(
                    "类型参数 {n} 同时被推断为 {} 与 {}",
                    prev.display(),
                    actual.display()
                )),
                Some(_) => Ok(()),
                None => {
                    if ty_has_var(actual, names) {
                        // 实参本身还是类型变量：留给外层实例的替换，不在这里绑定。
                        return Ok(());
                    }
                    bind.insert(n.clone(), actual.clone());
                    Ok(())
                }
            }
        }
        Ty::Named(n, a) => match actual {
            Ty::Named(an, aa) if an == n && aa.len() == a.len() => {
                for (x, y) in a.iter().zip(aa.iter()) {
                    unify_tvars(names, bind, x, y)?;
                }
                Ok(())
            }
            _ => Err(format!(
                "参数类型 {} 与实参类型 {} 不匹配",
                pat.display(),
                actual.display()
            )),
        },
        Ty::Ptr(i, _) => match actual {
            Ty::Ptr(j, _) => unify_tvars(names, bind, i, j),
            _ => Err(format!(
                "参数类型 {} 与实参类型 {} 不匹配",
                pat.display(),
                actual.display()
            )),
        },
        Ty::Weak(i) => match actual {
            Ty::Weak(j) => unify_tvars(names, bind, i, j),
            _ => Err(format!(
                "参数类型 {} 与实参类型 {} 不匹配",
                pat.display(),
                actual.display()
            )),
        },
        Ty::Unit => {
            if actual.is_unit() {
                Ok(())
            } else {
                Err(format!("需要 ()，得到 {}", actual.display()))
            }
        }
        Ty::Prim(p) => match actual {
            // 整数字面量在实参位置按 int32 落地，交给具体形参宽度收窄。
            Ty::Prim(q) if p == q || (p.is_int() && q.is_int()) => Ok(()),
            Ty::Prim(q) if p.is_float() && q.is_float() => Ok(()),
            _ => Err(format!("需要 {}，得到 {}", p.name(), actual.display())),
        },
    }
}

/// 分层规则（`.wbl`）里的一条：类名 + 允许的最大行数。
pub struct LayerEntry {
    pub class: String,
    pub limit_lines: Option<usize>,
}

#[derive(Default)]
/// 分层规则表：类名 → 规则。
pub struct WblRegistry {
    pub entries: HashMap<String, LayerEntry>,
}

/// 解析 `.wbl` 分层规则文件。格式坏掉时返回已解析的部分，不整份丢弃。
pub fn parse_wbl(src: &str) -> WblRegistry {
    let src = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut reg = WblRegistry::default();
    let mut cur: Option<String> = None;
    for line in src.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') && t.ends_with(']') {
            let inner = t.trim_start_matches('[').trim_end_matches(']').trim();
            let name = inner
                .strip_prefix("layer.")
                .or_else(|| inner.strip_prefix("wbl."))
                .unwrap_or(inner)
                .to_string();
            cur = Some(name);
            continue;
        }
        if let Some(eq) = t.find('=') {
            let k = t[..eq].trim();
            let v = t[eq + 1..].trim().trim_matches('"');
            if let Some(name) = &cur {
                let entry = reg.entries.entry(name.clone()).or_insert(LayerEntry {
                    class: String::new(),
                    limit_lines: None,
                });
                match k {
                    "class" => entry.class = v.to_string(),
                    "limit_lines" => entry.limit_lines = v.parse().ok(),
                    _ => {}
                }
            }
        }
    }
    reg
}
