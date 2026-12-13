//! 语法树。节点带行列，供诊断与后续 IDE 悬浮使用。

/// 模块的回收策略。
///
/// `Verdict`：编译期归属 + 运行期环簇裁决；`ArcGc`：引用计数 + 环回收。
/// 两边语义不同，但都保证“不可达即释放”，所以同一份语法树都成立。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gc {
    Verdict,
    ArcGc,
}

/// 一个编译单元：空间名、回收策略、顶层项表。
#[derive(Clone, Debug)]
pub struct Module {
    pub name: String,
    pub gc: Gc,
    pub items: Vec<Item>,
}

/// 顶层项。`Space` 是命名空间（可嵌套），其余都是声明。
///
/// 语法上没有“文件级”概念：一个文件就是一个 module，import 引进来的是 space。
#[derive(Clone, Debug)]
pub enum Item {
    Space {
        name: String,
        items: Vec<Item>,
        gc: Option<Gc>,
        line: u32,
    },
    Kind {
        name: String,
        /// 4.4 用户泛型：`kind Box<T>` 的形参名。
        type_params: Vec<String>,
        is_static: bool,
        is_abstract: bool,
        bases: Vec<Type>,
        members: Vec<Member>,
        /// 10.1：策略下放到类型（kind Buffer gc = arc-gc { ... }）
        gc: Option<Gc>,
        line: u32,
    },
    Interface {
        name: String,
        bases: Vec<Type>,
        members: Vec<Member>,
        line: u32,
    },
    Func(Box<Func>),
    Const {
        ty: Type,
        name: String,
        value: Expr,
        line: u32,
    },
    /// 5.4：模块级可变全局，`Var counter: int = 0;`
    /// 与 `const` 的区别是它占运行期存储、可以赋值；初始化在 main 之前跑完。
    Global {
        ty: Type,
        name: String,
        value: Expr,
        line: u32,
    },
    TypeAlias {
        name: String,
        ty: Type,
        line: u32,
    },
    /// 7.3：枚举是一组编译期常量，`Color.Red` 直接展开成序号
    Enum {
        name: String,
        variants: Vec<String>,
        line: u32,
    },
    /// 48：`type User32 = dll "user32.dll"` —— 只承载地址的 DLL 别名。
    ///
    /// 别名里**不放函数**：一个 DLL 导出上千个符号，全塞进类型体等于引入即污染
    /// 命名空间。函数靠 `import 名字 from 别名` 逐个引入（解析期直接展开成
    /// `Item::Extern`，所以运行期看不到这一项）。
    DllAlias {
        name: String,
        path: String,
        line: u32,
    },
    Extern {
        abi: String,
        space: String,
        funcs: Vec<Func>,
        line: u32,
    },
    /// 11.2：跨边界结构体的尺寸断言 ssert sizeof(Header) == 68;（只能模块级）
    SizeAssert {
        name: String,
        size: u32,
        line: u32,
    },
}

/// 类型成员：字段、方法、构造、析构。
#[derive(Clone, Debug)]
pub enum Member {
    Field {
        ty: Type,
        name: String,
        /// 初始化式用 Box 存：Expr 有十几种形态，直接内联会把 Member
        /// 撑到 256 字节，所有 Item/Member 的搬运都要多付这份宽度。
        init: Option<Box<Expr>>,
        /// 6.7：成员默认私有，写 pub 才公开
        is_pub: bool,
        line: u32,
    },
    Method(Box<Func>),
    Ctor(Box<Func>),
    Deinit(Box<Func>),
}

/// 函数。顶层函数、方法、构造、析构共用一个形状，用 `name` 区分。
///
/// `body` 是 `None` 表示只有签名（接口方法、extern 声明）。
#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub is_async: bool,
    pub is_pub: bool,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Option<Block>,
    pub attrs: Vec<String>,
    pub type_params: Vec<String>,
    pub line: u32,
}

/// 形参。`variadic` 只允许出现在最后一个位置，检查器负责报错。
#[derive(Clone, Debug)]
pub struct Param {
    pub ty: Type,
    pub name: String,
    pub default: Option<Expr>,
    pub variadic: bool,
    pub line: u32,
}

/// 源码里的类型引用：名字 + 泛型实参 + 可空标记 + 联合成员。
///
/// 联合用 `Vec<Type>` 而不是单独的 `Union` 变体：`A?B` 与 `A|B` 在检查期
/// 是同一件东西，没必要在语法树上分两次。
#[derive(Clone, Debug)]
pub struct Type {
    pub name: String,
    pub args: Vec<Type>,
    pub nullable: bool,
    /// 联合成员（`A|B`）。空表示不是联合。
    pub union: Vec<Type>,
    pub line: u32,
}

/// 语句块。`had_comment` 让“空块但写了注释”不被判成漏写实现（K-S041）。
#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub line: u32,
    /// 空块里有没有注释；K-S041 靠它判定。
    pub had_comment: bool,
}

/// 语句。每个变体自带行号：诊断要指到具体一行，而不是整个函数。
#[derive(Clone, Debug)]
pub enum Stmt {
    Decl {
        ty: Type,
        name: String,
        value: Expr,
        line: u32,
    },
    Infer {
        name: String,
        value: Expr,
        line: u32,
    },
    VarDecl {
        name: String,
        value: Expr,
        line: u32,
    },
    Assign {
        target: Expr,
        op: String,
        value: Expr,
        line: u32,
    },
    If {
        cond: Expr,
        then: Block,
        els: Option<Box<Stmt>>,
        line: u32,
    },
    While {
        cond: Expr,
        body: Block,
        label: Option<String>,
        line: u32,
    },
    ForClassic {
        init: Box<Stmt>,
        cond: Expr,
        step: Box<Stmt>,
        body: Block,
        label: Option<String>,
        line: u32,
    },
    ForIn {
        pat: Pattern,
        iter: Expr,
        body: Block,
        label: Option<String>,
        line: u32,
    },
    Match {
        subject: Expr,
        arms: Vec<(Vec<Pattern>, Block)>,
        has_else: bool,
        line: u32,
    },
    Try {
        body: Block,
        catches: Vec<(Type, String, Block)>,
        finally: Option<Block>,
        line: u32,
    },
    Throw(Option<Expr>, u32),
    Return(Option<Expr>, u32),
    Break(Option<String>, u32),
    Continue(Option<String>, u32),
    Expr(Expr),
    With {
        kind: String,
        expr: Expr,
        body: Block,
        line: u32,
    },
    Group(Block, u32),
    /// 3.5 裸块语句：语句位置的 `{ ... }`，自带一层作用域，不引入并发组
    Block(Block, u32),
    Assert {
        cond: Expr,
        msg: Option<Expr>,
        line: u32,
    },
    /// 5.5 局部函数：捕获外层变量（默认按值），代码生成时提升到模块层
    LocalFunc(Box<Func>),
}

/// `match` 的模式。范围用两个表达式表示（`1..10`），闭开区间由检查器判。
#[derive(Clone, Debug)]
pub enum Pattern {
    Lit(Expr),
    Range(Expr, Expr),
    Name(String),
    Tuple(Vec<Pattern>),
    Wildcard,
}

/// 表达式：形状 + 位置。位置单独成字段，所有表达式都能统一报错。
#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    pub col: u32,
}

/// 表达式的形状。
///
/// 字面量保存原始文本（`Int(String)`、`Dec(String)`），不在词法阶段就转成
/// 机器数：大整数、十进制精度、`b"..."` 的原始字节都需要原文。
#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(String),
    /// 2.3 / 4.2：`c'x'` 的字符字面量（Unicode 标量值）
    Char(u32),
    /// 9.4：带单位的时间字面量，存的是折算后的毫秒数
    Duration(String),
    Float(String),
    Dec(String),
    Str(String, bool),
    /// 2.3：`b"..."` 的原始字节（已经是解过转义的内容）
    Bytes(Vec<u8>),
    Bool(bool),
    Null,
    Ident(String),
    SelfRef,
    SuperRef,
    New(String, Vec<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Field(Box<Expr>, String),
    Index(Box<Expr>, Box<Expr>),
    Unary(&'static str, Box<Expr>),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Tuple(Vec<Expr>),
    List(Vec<Expr>),
    Dict(Vec<(Expr, Expr)>),
    Await(Box<Expr>),
    /// 线性移交：`move x` 之后 `x` 不能再被读。运行时是零成本——
    /// 值本来就是 ARC 句柄或对象引用，移交只是让编译期停止承认旧名字。
    Move(Box<Expr>),
    Cast(Box<Expr>, Type, bool),
    /// 11.2：`sizeof(T)` 编译期常量，给跨边界的结构体写尺寸断言用
    SizeOf(Type),
    Is(Box<Expr>, Type),
    NotNull(Box<Expr>),
    Lambda(Vec<Param>, Option<Type>, Block),
}
