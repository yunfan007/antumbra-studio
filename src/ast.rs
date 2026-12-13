//! 语法树。核心产生式按规范第 8 章（O.3 + guard/layer 两处增量）重建，
//! 投影文件语法见 pnbi.rs（附录 A）。

use crate::ty::Ty;

#[derive(Debug)]
/// 一份源文件的解析结果：模块名 + 导入 + 顶层项。
///
/// 一个文件对应一个模块（`namespace a.b;`），模块名在全工程内唯一；
/// 跨文件引用一律走 `import`，不做隐式全局可见。
pub struct Program {
    pub file: String,
    /// 源文件的绝对路径（诊断里显示的就是它）。
    pub module: String,
    /// 源码声明的模块名，例如 `namespace app.main;` 得到 `app.main`。
    pub imports: Vec<Import>,
    /// 本文件显式导入的模块/成员。
    pub items: Vec<Item>,
    /// 顶层项，按出现顺序排列（顺序只影响诊断先后，不影响语义）。
    /// 使用 `var` / `auto` 推导的局部声明所在行。IDE 一律对它们报提示，
    /// CLI 加 `--warn-var` 后才输出（默认保持构建日志干净）。
    pub var_lines: Vec<u32>,
    /// 这份源码是被哪条 `type M = lib "…"` 拉进来的。
    /// 由工程侧填写：库里的模块必须写成 `M.命名空间.类`，裸写报 W-804。
    pub from_lib_alias: Option<String>,
}

#[derive(Debug, Clone)]
/// 一条 `import 路径 [as 别名] from 库别名` 导入。
pub struct Import {
    /// 被导入的模块路径或成员名，`.` 分隔。
    pub path: String,
    /// 本地使用的短名；等于路径最后一段时可以不写 `as`。
    pub alias: String,
    /// 声明所在行，用于诊断定位。
    pub line: u32,
}

#[derive(Debug)]
/// 顶层项：结构体 / 枚举 / 函数 / 层 / 常量 / impl / extern / 路径别名。
///
/// 没有任何"包"这一层：一个文件就是一个模块，模块内的项直接可见。
pub enum Item {
    Struct(StructDecl),
    Enum(EnumDecl),
    Fn(FnDecl),
    Layer(LayerDecl),
    Const(ConstDecl),
    Impl(ImplDecl),
    /// `[DllImport(...)] extern` 声明：源码侧直接绑定 Windows DLL，不经过 .pnbi。
    Extern(DllImportDecl),
    /// `type User32 = dll "user32.dll";` / `type M = lib "../m.pnb";`
    /// 路径别名：把一段地址换成一个能当模块前缀写的名字。
    TypeAlias(TypeAliasDecl),
}

/// 路径别名指向什么：外部二进制库（DLL）还是本语言源码库（.pnb/.krt）。
///
/// 两者在检查期的处理不同：DLL 别名换成真实库名去查投影，库别名换成
/// 该库的模块名并要求写 `别名.命名空间.类`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasTarget {
    /// 外部二进制库。允许写模块名（`user32.dll`）或相对路径。
    Dll,
    /// 本语言的源码库（.pnb / .krt）。
    Lib,
}

/// 路径别名的声明。别名本身不加载任何东西，只是把字符串换成名字；
/// 真正加载发生在 `import … from 别名` 或工程登记的 libs 上。
#[derive(Debug, Clone)]
pub struct TypeAliasDecl {
    pub name: String,
    pub target: AliasTarget,
    pub path: String,
    pub line: u32,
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
/// 函数级属性的解析结果。全部为默认值表示"没写任何属性"。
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
/// 类型级属性（`[exclusive]`、`[exposed]`、`cycle(...)` 等）。
///
/// 这些标志直接决定内存模型怎么对待该类型的值：是否可复制、
/// 是否允许形成强引用环、坏引用要不要报错。
pub struct TypeAttrs {
    /// `[exclusive]`：独占所有权，不可复制，只能 move。
    pub exclusive: bool,
    /// `[safe]`：把 `Unsafe { }` 之外仍可能越界的操作也标为受检（见规范 6.4）。
    pub safe: bool,
    /// `[local]`：只在本工程可见，不进类库的公开面。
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
/// 结构体声明。字段顺序即布局顺序（除非写了 `pack`）。
pub struct StructDecl {
    pub name: String,
    /// 泛型形参（`struct Box<T, U>`）；空表示普通类型。使用方按具体类型实参单态化。
    pub type_params: Vec<String>,
    /// 该类型的属性集合。
    pub attrs: TypeAttrs,
    /// 字段列表，按声明顺序；布局规则见 `ty::compute_layout`。
    pub fields: Vec<FieldDecl>,
    /// `deinit { … }` 体：对象销毁前运行，用于还句柄、关文件。
    pub deinit: Option<Block>,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 结构体字段。`line` 指向字段名所在行。
pub struct FieldDecl {
    /// 字段名。
    pub name: String,
    /// 字段类型。
    pub ty: Ty,
    /// 字段声明行。
    pub line: u32,
}

#[derive(Debug)]
/// 枚举声明：一组带载荷的变体，穷尽性在 `match` 处检查。
pub struct EnumDecl {
    /// 枚举名。
    pub name: String,
    /// 变体列表，顺序即判别值顺序。
    pub variants: Vec<VariantDecl>,
    /// 声明行。
    pub line: u32,
}

#[derive(Debug)]
/// 枚举变体。`fields` 为空就是无载荷变体（等价于常量）。
pub struct VariantDecl {
    pub name: String,
    pub fields: Vec<(String, Ty)>,
    pub line: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// 参数传递语义。缺省是 `Value`（复制或借用，由类型决定）。
pub enum PassMode {
    Value,
    /// 移交语义：move（规范 5.1，附录 G.3 四种传递语义之一）。
    Move,
    /// 指针传参：按地址交给被调方（.pnbi 的 ptr<T> / ptr mut<T>）。
    Ptr,
}

#[derive(Debug, Clone)]
/// 形参：名字 + 类型 + 传递语义。
pub struct Param {
    pub name: String,
    pub ty: Ty,
    pub mode: PassMode,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 函数声明。`body` 即使在类库构建里也保留：`[Pure]` 常量折叠要用。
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
/// `layer` 块：把若干项关进一个带名字的域，跨层调用受 `wbl` 层规则约束。
pub struct LayerDecl {
    pub name: String,
    pub items: Vec<Item>,
    pub line: u32,
}

#[derive(Debug)]
/// 常量声明。`value` 必须是可在编译期求值的表达式。
pub struct ConstDecl {
    pub name: String,
    pub ty: Ty,
    pub value: Expr,
    pub line: u32,
}

#[derive(Debug)]
/// `impl 类型 { … }`：给类型挂方法/关联函数，`owner` 指回该类型。
pub struct ImplDecl {
    pub ty_name: String,
    pub fns: Vec<FnDecl>,
    pub line: u32,
}

#[derive(Debug, Default, Clone)]
/// 语句块：一串语句 + 可选的尾表达式（尾表达式就是块的值）。
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub tail: Option<Box<Expr>>,
    pub line: u32,
}

#[derive(Debug, Clone)]
/// 语句。所有分支都带源码行号，便于把运行期故障指回原文。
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
    /// `Unsafe { … }`：唯一允许直接操作 `Ptr<T>` 的区域。
    ///
    /// 取代旧的 `[Unsafe(CPP)] { … }` 内联 C++ 块——不安全代码不再是一门
    /// 塞进源文件的第二语言，而是同一套语义下"指针可以解引用、可以算"的区段。
    Unsafe {
        body: Block,
        line: u32,
    },
}

#[derive(Debug, Clone)]
/// 表达式节点：语法形状 + 位置 + 语义分析回填的槽位。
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
    /// 建一个尚未做语义分析的表达式节点（类型/解析结果留空）。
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
/// 表达式的语法形状。语义分析会在这里补类型与解析结果。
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
    /// `Clone x`：引用类型能复制就复制——给出一份独立副本。
    ///
    /// 值类型（内建标量、unit）没有"副本"这一说，写在这里报 `PN-C801`；
    /// 引用类型（`Handle<T>`、`List<T>`、`Dict<K,V>`、`String`、类实例）各按
    /// 自己的复制语义生成副本：句柄复制一份持有权，容器复制元素。
    Clone(Box<Expr>),
    /// `await expr`：等待一个 `Task<T>` 完成并取出 T。
    Await(Box<Expr>),
    /// `await expr within 毫秒`：带超时的等待，结果类型是 `Result<T, WinError>`。
    ///
    /// 超时不抛异常：到点把 `Err(WinError{258})` 交给等待者，任务本身继续跑
    /// （取消是另一件事，见 `Cancel`）。这样"超时"和"任务内部报错"在类型上
    /// 分得开，不会混成一条错误路径。
    AwaitWithin {
        task: Box<Expr>,
        ms: Box<Expr>,
    },
    /// `cancel expr`：请求取消一个 `Task<T>`（语句位置，类型 Unit）。
    ///
    /// 取消不是强杀：任务在自己下一个 `await` 处看到标记就结束，已获得的资源
    /// 按正常返回路径析构；等它的任务收到 `Err(WinError{1223})`。
    Cancel(Box<Expr>),
    /// as 转换，仅用于显式标量转换（不提供隐式互转，规范 4.3）。
    Cast {
        expr: Box<Expr>,
        ty: Ty,
    },
}

#[derive(Debug, Clone)]
/// `match` 的一个分支：模式 + 分支体 + 绑定槽位表。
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
/// 模式：`_`、绑定、字面量、带子模式的变体。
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
