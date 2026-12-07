//! 语法树。节点带行列，供诊断与后续 IDE 悬浮使用。

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gc {
    Verdict,
    ArcGc,
}

#[derive(Clone, Debug)]
pub struct Module {
    pub name: String,
    pub gc: Gc,
    pub items: Vec<Item>,
}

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

#[derive(Clone, Debug)]
pub struct Param {
    pub ty: Type,
    pub name: String,
    pub default: Option<Expr>,
    pub variadic: bool,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub struct Type {
    pub name: String,
    pub args: Vec<Type>,
    pub nullable: bool,
    pub union: Vec<Type>,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub line: u32,
    /// 空块里有没有注释；K-S041 靠它判定。
    pub had_comment: bool,
}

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

#[derive(Clone, Debug)]
pub enum Pattern {
    Lit(Expr),
    Range(Expr, Expr),
    Name(String),
    Tuple(Vec<Pattern>),
    Wildcard,
}

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
    pub col: u32,
}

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
    Cast(Box<Expr>, Type, bool),
    /// 11.2：`sizeof(T)` 编译期常量，给跨边界的结构体写尺寸断言用
    SizeOf(Type),
    Is(Box<Expr>, Type),
    NotNull(Box<Expr>),
    Lambda(Vec<Param>, Option<Type>, Block),
}
