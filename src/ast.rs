//! 语法树。核心产生式按规范第 8 章（O.3 + guard/layer 两处增量）重建，
//! 投影文件语法见 pnbi.rs（附录 A）。

use crate::ty::Ty;

#[derive(Debug)]
pub struct Program {
    pub file: String,
    pub module: String,
    pub imports: Vec<Import>,
    pub items: Vec<Item>,
    /// 使用 `var` / `auto` 推导的局部声明所在行。IDE 一律对它们报提示，
    /// CLI 加 `--warn-var` 后才输出（默认保持构建日志干净）。
    pub var_lines: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub path: String,
    pub alias: String,
    pub line: u32,
}

#[derive(Debug)]
pub enum Item {
    Struct(StructDecl),
    Enum(EnumDecl),
    Fn(FnDecl),
    Layer(LayerDecl),
    Const(ConstDecl),
    Impl(ImplDecl),
    /// `[DllImport(...)] extern` 声明：源码侧直接绑定 Windows DLL，不经过 .pnbi。
    Extern(DllImportDecl),
}

/// `[DLL="路径"]函数签名{类型转换要求}` 声明：源码侧直接绑定 Windows DLL。
///
/// 类型转换要求是一组 `参数名: ABI 内置类型;`（可选的 `return: ABI 内置类型;`），
/// 写明签名里的语言类型怎样落到机器层。缺失或对不上时编译期报错，不会留到运行时猜。
#[derive(Debug)]
pub struct DllImportDecl {
    pub name: String,
    pub entry: String,
    pub dll: String,
    pub cc: String,
    pub params: Vec<Param>,
    pub ret: Ty,
    /// 参数名 → ABI 内置类型（`lpcwstr`、`int32`、`bool32`……）。
    pub conv: Vec<(String, String, u32)>,
    /// 返回值 → ABI 内置类型；缺省按签名类型推断。
    pub ret_conv: Option<String>,
    pub line: u32,
}

#[derive(Debug, Default, Clone)]
pub struct FnAttrs {
    /// `[Obsolete("…")]`：调用点给出迁移提示。
    pub obsolete: Option<String>,
    /// `[Deprecated("…")]`：比 Obsolete 更明确的“将被移除”。
    pub deprecated: Option<String>,
    /// `[Pure]`：无副作用，可安全用于补全与常量折叠候选。
    pub pure: bool,
    /// `[NotNull]`：参数与返回值不允许 null，Null 实参在检查期被拒。
    pub not_null: bool,
}

#[derive(Debug, Default, Clone)]
pub struct TypeAttrs {
    pub exclusive: bool,
    pub safe: bool,
    pub local: bool,
    /// `[exposed]`：类型被外部域持有（COM 对端、回调登记表等）。对称持有检查
    /// （XL-E004）与外部根登记以此为触发点；取代旧写法 `Root::pin(x)` 的逐值令牌。
    pub exposed: bool,
    /// cycle(accepted, reason)：显式接受环，进入泄漏承诺清单（规范 5.5 出路二）。
    pub cycle_accepted: Option<String>,
    /// cycle(external, reason)：跨域环的外部回指被显式登记。运行期不再尝试
    /// 自动清算该类型的环核，而是把它当作外部根持有的受控泄漏。
    pub external_cycle: bool,
}

#[derive(Debug, Clone)]
pub struct StructDecl {
    pub name: String,
    /// 泛型形参（`struct Box<T, U>`）；空表示普通类型。使用方按具体类型实参单态化。
    pub type_params: Vec<String>,
    pub attrs: TypeAttrs,
    pub fields: Vec<FieldDecl>,
    pub deinit: Option<Block>,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct FieldDecl {
    pub name: String,
    pub ty: Ty,
    pub line: u32,
}

#[derive(Debug)]
pub struct EnumDecl {
    pub name: String,
    pub variants: Vec<VariantDecl>,
    pub line: u32,
}

#[derive(Debug)]
pub struct VariantDecl {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassMode {
    Value,
    /// 移交语义：move（规范 5.1，附录 G.3 四种传递语义之一）。
    Move,
    /// 指针传参：按地址交给被调方（.pnbi 的 ptr<T> / ptr mut<T>）。
    Ptr,
}

#[derive(Debug, Clone)]
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub mode: PassMode,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub struct FnDecl {
    pub name: String,
    /// 泛型形参（`fn Max<T>`）；空表示普通函数。调用点按实参类型单态化。
    pub type_params: Vec<String>,
    /// `async fn`：调用点改为 `spawn`（返回 `Task<T>`），函数体本身仍是普通函数。
    pub is_async: bool,
    pub params: Vec<Param>,
    pub ret: Ty,
    pub body: Block,
    pub line: u32,
    /// impl 块内的所属类型（方法 / 关联函数）。
    pub owner: Option<String>,
    /// 由 `[Unsafe(CPP)]` 内联块降级得到；仅在 `allow_unsafe` 打开时允许注册。
    pub unsafe_cpp: bool,
    /// 函数级属性（`[Obsolete]` / `[Deprecated]` / `[Pure]` / `[NotNull]`）。
    pub attrs: FnAttrs,
}

#[derive(Debug)]
pub struct LayerDecl {
    pub name: String,
    pub items: Vec<Item>,
    pub line: u32,
}

#[derive(Debug)]
pub struct ConstDecl {
    pub name: String,
    pub ty: Ty,
    pub value: Expr,
    pub line: u32,
}

#[derive(Debug)]
pub struct ImplDecl {
    pub ty_name: String,
    pub fns: Vec<FnDecl>,
    pub line: u32,
}

#[derive(Debug, Default, Clone)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub line: u32,
}

#[derive(Debug, Clone)]
pub enum Stmt {
    Let {
        name: String,
        mutable: bool,
        ty: Option<Ty>,
        value: Option<Expr>,
        line: u32,
        slot: u32,
    },
    Assign {
        target: Expr,
        value: Expr,
        line: u32,
    },
    /// C# 复合赋值 `x += 1` / 自增自减 `x++`；`op` 是基础二元运算符。
    AssignOp {
        target: Expr,
        op: &'static str,
        value: Expr,
        line: u32,
    },
    Expr(Expr),
    While {
        cond: Expr,
        body: Block,
        line: u32,
    },
    /// C# `for (init; cond; step) body`。任一子句可省略。
    For {
        init: Option<Box<Stmt>>,
        cond: Option<Expr>,
        step: Option<Box<Stmt>>,
        body: Block,
        line: u32,
    },
    /// C# `do { … } while (cond);`
    DoWhile {
        body: Block,
        cond: Expr,
        line: u32,
    },
    Loop {
        body: Block,
        line: u32,
    },
    Return(Option<Expr>, u32),
    Break(u32),
    Continue(u32),
    /// `try { … } catch (e) { … } finally { … }`：`?` 在 try 体内改为跳到 catch，
    /// 错误值写入 `catch_slot` 并绑定为 `catch_name`。
    Try {
        body: Block,
        catch_name: Option<String>,
        catch_block: Option<Block>,
        finally: Option<Block>,
        line: u32,
        catch_slot: u32,
    },
}

#[derive(Debug, Clone)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    /// 语义分析填入的静态类型。
    pub ty: Option<Ty>,
    /// 语义分析填入的解析结果（局部槽位、函数索引、字段序号……）。
    pub res: Option<Resolved>,
    /// 语义分析为 match 表达式预留的临时槽位（用于嵌套模式的中间对象）。
    pub temp: u32,
}

/// 名字解析结果。代码生成只依据它出指令，不再重复查名字。
#[derive(Debug, Clone)]
pub enum Resolved {
    Local(u32),
    Fn(u32),
    ProjFn(u32),
    ConstInt(i64),
    ConstStr(String),
    ConstWStr(Vec<u16>),
    Variant(u32),
    TypeRef(u32),
    /// 内建构造/查询：(&'static str, 可选类型索引)
    Builtin(&'static str, Option<u32>),
    Field(u32),
    /// 弱引用升级，返回 Option<T>
    Upgrade,
}

impl Expr {
    pub fn new(kind: ExprKind, line: u32) -> Expr {
        Expr {
            kind,
            line,
            ty: None,
            res: None,
            temp: 0,
        }
    }
}

/// 插值字符串的一段：要么是已解码字面量，要么是待求值表达式。
#[derive(Debug, Clone)]
pub enum InterpPart {
    Lit(Vec<u16>),
    Expr(Expr),
}

#[derive(Debug, Clone)]
pub enum ExprKind {
    Unit,
    Bool(bool),
    Int(i64),
    /// 只出现在源码里、落在 `i64::MAX` 以上的 `uint` 字面量。
    /// 位模式同 `Int(v as i64)`，但范围检查按无符号算。
    UInt(u64),
    Float(f64),
    Str(String),
    WStr(Vec<u16>),
    /// 插值字符串：字面段与表达式段交替，交给 codegen 折叠成拼接链。
    Interp(Vec<InterpPart>),
    NoneLit,
    Path(Vec<String>),
    Call {
        callee: Box<Expr>,
        args: Vec<Expr>,
        method: bool,
    },
    Field(Box<Expr>, String),
    StructLit {
        path: Vec<String>,
        fields: Vec<(String, Expr)>,
    },
    Unary {
        op: &'static str,
        expr: Box<Expr>,
    },
    Binary {
        op: &'static str,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    If {
        cond: Box<Expr>,
        then_blk: Block,
        else_blk: Option<Box<Expr>>,
    },
    Match {
        scrut: Box<Expr>,
        arms: Vec<Arm>,
    },
    Block(Block),
    Guard(Block),
    Try(Box<Expr>),
    Move(Box<Expr>),
    /// `await expr`：等待一个 `Task<T>` 完成并取出 T。
    Await(Box<Expr>),
    /// as 转换，仅用于显式标量转换（不提供隐式互转，规范 4.3）。
    Cast {
        expr: Box<Expr>,
        ty: Ty,
    },
}

#[derive(Debug, Clone)]
pub struct Arm {
    pub pat: Pattern,
    pub body: Expr,
    pub line: u32,
    /// 模式绑定名 → 槽位（按出现顺序）。
    pub binds: Vec<(String, u32)>,
    /// 嵌套模式的中间对象槽位。
    pub temps: Vec<u32>,
}

#[derive(Debug, Clone)]
pub enum Pattern {
    Wild,
    Bind(String),
    Int(i64),
    Str(String),
    Variant {
        path: Vec<String>,
        sub: Vec<Pattern>,
    },
}
