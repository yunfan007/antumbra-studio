//! 类型表示与布局计算。
//! 本语言自身的类型系统不引入 union、位域与任意对齐（规范 4.2）；这些只出现在 extern struct。

/// 基本类型。
///
/// 只列 ABI 上有明确定义的那些：宽度、符号、浮点位宽都写死在字节码里，
/// 不在这一层的类型（结构体、枚举、句柄）一律走 `Ty::Named`。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Prim {
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    Bool,
    UIntPtr,
    IntPtr,
}

/// 旧类型名 → 规范名的唯一真源。诊断建议、`pnb fix-types` 的映射都从这张表生成，
/// 不许在别处手写零散分支。
///
/// 前十条是宽度缩写（`i32`、`u8`、`f32` 这一批）；后面是公测版改名后不再接受的写法
/// （`int64` / `uint64` / `float64` 与 C# 词）。`int` / `uint` / `float` 本身是正式名，
/// 只在"旧拼写"这一侧出现一次，用于把历史上当三十二位用的 `int` 迁到 `int32`。
pub const RENAMED_TYPES: &[(&str, &str)] = &[
    ("i8", "int8"),
    ("i16", "int16"),
    ("i32", "int32"),
    ("i64", "int"),
    ("u8", "uint8"),
    ("u16", "uint16"),
    ("u32", "uint32"),
    ("u64", "uint"),
    ("f32", "float32"),
    ("f64", "float"),
    ("int64", "int"),
    ("uint64", "uint"),
    ("float64", "float"),
    ("long", "int"),
    ("ulong", "uint"),
    ("short", "int16"),
    ("ushort", "uint16"),
    ("byte", "uint8"),
    ("sbyte", "int8"),
    ("double", "float"),
    ("nint", "intptr"),
    ("nuint", "uintptr"),
];

impl Prim {
    /// 规范 4.3 / 17.11：六十四位不写后缀（`int` / `uint` / `float`），其余写位数。
    /// 任何旧写法都只用来给建议，本身一律不再被识别为类型。
    pub fn suggestion(s: &str) -> Option<&'static str> {
        RENAMED_TYPES
            .iter()
            .find(|(old, _)| *old == s)
            .map(|(_, new)| *new)
    }

    /// 旧名查询：`i32` 这类缩写与 C# 词（`long` 等）都映射到规范名，
    /// 诊断里给“改成 `int32`”的提示时直接查这张表。
    pub fn legacy_alias(s: &str) -> Option<&'static str> {
        Self::suggestion(s)
    }

    /// 从规范名反查内建标量。别名与旧名不在这里（见 `legacy_alias`）。
    pub fn parse(s: &str) -> Option<Prim> {
        use Prim::*;
        Some(match s {
            "int8" => I8,
            "int16" => I16,
            "int32" => I32,
            "int" => I64,
            "uint8" => U8,
            "uint16" => U16,
            "uint32" => U32,
            "uint" => U64,
            "float32" => F32,
            "float" => F64,
            "bool" => Bool,
            "uintptr" => UIntPtr,
            "intptr" => IntPtr,
            _ => return None,
        })
    }
    /// 规范名（`int8` / `uint32` / `float` …）。写进字节码与诊断的就是这个拼写。
    pub fn name(&self) -> &'static str {
        use Prim::*;
        match self {
            I8 => "int8",
            I16 => "int16",
            I32 => "int32",
            I64 => "int",
            U8 => "uint8",
            U16 => "uint16",
            U32 => "uint32",
            U64 => "uint",
            F32 => "float32",
            F64 => "float",
            Bool => "bool",
            UIntPtr => "uintptr",
            IntPtr => "intptr",
        }
    }
    /// 机器宽度（字节）。指针与 `uint` 按 8 字节算——目标平台只有 x64/Win64。
    pub fn size(&self) -> usize {
        use Prim::*;
        match self {
            I8 | U8 | Bool => 1,
            I16 | U16 => 2,
            I32 | U32 | F32 => 4,
            I64 | U64 | F64 | UIntPtr | IntPtr => 8,
        }
    }
    /// 对齐要求。本语言的标量一律自然对齐，所以等于尺寸。
    pub fn align(&self) -> usize {
        self.size()
    }
    /// 是不是整数（`bool` 与浮点之外）。算术/比较走哪套指令按它分叉。
    pub fn is_int(&self) -> bool {
        !matches!(self, Prim::F32 | Prim::F64 | Prim::Bool)
    }
    /// 是不是浮点。`as` 转换与 `+` 的算术提升按这个分岔。
    pub fn is_float(&self) -> bool {
        matches!(self, Prim::F32 | Prim::F64)
    }
    /// 有符号吗？决定比较用 `lt` 还是 `lt_u`、右移用算术还是逻辑。
    pub fn signed(&self) -> bool {
        matches!(
            self,
            Prim::I8 | Prim::I16 | Prim::I32 | Prim::I64 | Prim::IntPtr
        )
    }

    /// 无符号字面量是否落在本类型可表示的范围内。
    /// `uint`/`uintptr` 覆盖整个 `u64`；`int`/`intptr` 只能到 `i64::MAX`。
    pub fn fits_u64(&self, v: u64) -> bool {
        match self {
            Prim::I8 => v <= i8::MAX as u64,
            Prim::I16 => v <= i16::MAX as u64,
            Prim::I32 => v <= i32::MAX as u64,
            Prim::I64 | Prim::IntPtr => v <= i64::MAX as u64,
            Prim::U8 => v <= u8::MAX as u64,
            Prim::U16 => v <= u16::MAX as u64,
            Prim::U32 => v <= u32::MAX as u64,
            Prim::U64 | Prim::UIntPtr => true,
            Prim::F32 | Prim::F64 | Prim::Bool => false,
        }
    }

    /// 整数字面量是否落在本类型可表示的范围内；float/bool 返回 false。
    pub fn fits_i64(&self, v: i64) -> bool {
        match self {
            Prim::I8 => (-128..=127).contains(&v),
            Prim::I16 => (-32768..=32767).contains(&v),
            Prim::I32 => (i32::MIN as i64..=i32::MAX as i64).contains(&v),
            Prim::I64 | Prim::IntPtr => true,
            Prim::U8 => (0..=255).contains(&v),
            Prim::U16 => (0..=65535).contains(&v),
            Prim::U32 => (0..=u32::MAX as i64).contains(&v),
            Prim::U64 | Prim::UIntPtr => v >= 0,
            Prim::F32 | Prim::F64 | Prim::Bool => false,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
/// 语义层的类型。`Named` 既表示用户类型，也表示内建泛型（`List<T>`、`Result<T,E>`）。
pub enum Ty {
    Unit,
    Prim(Prim),
    /// 用户类型或内建泛型：struct / enum / handle<T> / Retained<T> / Result<T,E> / Option<T> …
    Named(String, Vec<Ty>),
    /// 引用类型（只由 `.pnbi` 的 `ptr<T>` / `ptr mut<T>` 形参产生）：一份地址，可复制。
    /// 源码没有 `&` / `ptr` 写法；它不参与借用检查，只用来区分“地址”与“涉及内存的句柄”。
    Ptr(Box<Ty>, bool),
    /// 弱引用 weak<T>：不计数，必须显式升级（规则二 / I3）。
    Weak(Box<Ty>),
}

impl Ty {
    /// 不带类型实参的名字类型（`Config`、`String`）。
    pub fn named(name: &str) -> Ty {
        Ty::Named(name.to_string(), Vec::new())
    }
    /// 带类型实参的泛型实例（`List<int32>`、`handle<Window>`）。
    pub fn generic(name: &str, args: Vec<Ty>) -> Ty {
        Ty::Named(name.to_string(), args)
    }
    /// `Retained<T>`：强引用持有，参与引用计数与 VERDICT 环检测。
    ///
    /// 源码里已经不能写这个类型（`Retained` 三个字会报 `PN-H001`，角色由编译器推断），
    /// 所以语义检查不再构造它；保留这个构造函数是给内部诊断文本与 `weak<T>.upgrade()`
    /// 的说明性输出用的，避免别处再手写 `Ty::generic("Retained", …)` 时拼错名字。
    #[allow(dead_code)]
    pub fn retained(inner: Ty) -> Ty {
        Ty::generic("Retained", vec![inner])
    }
    /// `Option<T>` 的简写构造。
    pub fn option(inner: Ty) -> Ty {
        Ty::generic("Option", vec![inner])
    }
    /// `Result<T, E>` 的简写构造。错误侧通常是 `WinError`。
    pub fn result(ok: Ty, err: Ty) -> Ty {
        Ty::generic("Result", vec![ok, err])
    }
    /// 是不是 unit（没有值）。`()` 只在不关心返回值时出现。
    pub fn is_unit(&self) -> bool {
        matches!(self, Ty::Unit)
    }
    /// 打印成源码里能写回去的样子；诊断与反汇编都用它。
    pub fn display(&self) -> String {
        match self {
            Ty::Unit => "()".into(),
            Ty::Prim(p) => p.name().into(),
            Ty::Named(n, args) => {
                if args.is_empty() {
                    n.clone()
                } else {
                    format!(
                        "{}<{}>",
                        n,
                        args.iter()
                            .map(|a| a.display())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }
            Ty::Ptr(inner, m) => {
                if *m {
                    format!("ptr mut<{}>", inner.display())
                } else {
                    format!("ptr<{}>", inner.display())
                }
            }
            Ty::Weak(inner) => format!("weak<{}>", inner.display()),
        }
    }
}

/// 类库元数据里的类型文本 → `Ty`。与 `Ty::display()` 互逆：只处理值类型、
/// 命名泛型与 unit，不处理已取消的 Ref/Weak。
pub fn parse_ty_text(s: &str) -> Option<Ty> {
    fn parse(s: &str) -> Option<Ty> {
        let s = s.trim();
        if s.is_empty() {
            return None;
        }
        if s == "()" {
            return Some(Ty::Unit);
        }
        if let Some(p) = Prim::parse(s) {
            return Some(Ty::Prim(p));
        }
        let Some(open) = s.find('<') else {
            return Some(Ty::Named(s.to_string(), Vec::new()));
        };
        let name = s[..open].trim();
        let body = s[open + 1..].strip_suffix('>')?;
        let mut args = Vec::new();
        let mut depth = 0usize;
        let mut cur = String::new();
        for ch in body.chars() {
            match ch {
                '<' => {
                    depth += 1;
                    cur.push(ch);
                }
                '>' => {
                    depth = depth.checked_sub(1)?;
                    cur.push(ch);
                }
                ',' if depth == 0 => {
                    args.push(parse(&cur)?);
                    cur.clear();
                }
                _ => cur.push(ch),
            }
        }
        if !cur.trim().is_empty() {
            args.push(parse(&cur)?);
        }
        if name.is_empty() {
            return None;
        }
        Some(Ty::Named(name.to_string(), args))
    }
    if s.trim() == "()" {
        return Some(Ty::Unit);
    }
    if let Some(p) = Prim::parse(s.trim()) {
        return Some(Ty::Prim(p));
    }
    if !s.contains('<') {
        return Some(Ty::Named(s.trim().to_string(), Vec::new()));
    }
    parse(s)
}

/// MSVC x64 布局计算（规范 4.2：extern struct 必须携带 abi(msvc, pack=…) 并逐字段核对）。
pub struct FieldLayout {
    pub name: String,
    pub offset: usize,
    pub size: usize,
}

/// 一次布局计算的结果：总尺寸、总对齐、每个字段的落点。
pub struct LayoutResult {
    pub size: usize,
    pub align: usize,
    pub fields: Vec<FieldLayout>,
}

/// 字段的尺寸/对齐：由投影类型解析得到；bit_width 为位域宽度（只能出现在 extern struct 内）。
pub struct SizeAlign {
    pub size: usize,
    pub align: usize,
}

/// 按 Win64 规则给字段排位置。
///
/// 三条特殊规则：`pack(n)` 把对齐压到 n；`align_override` 整体抬对齐；
/// 带 `bit_width` 的字段按“位域分配单元”塞进同一个存储单元（只出现在 extern struct）。
pub fn compute_layout(
    fields: &[(String, SizeAlign, Option<u32>)],
    pack: Option<usize>,
    align_override: Option<usize>,
) -> LayoutResult {
    let mut offset = 0usize;
    let mut struct_align = 1usize;
    let mut out: Vec<FieldLayout> = Vec::new();
    // 位域分配单元状态：(单元基址, 单元大小, 已用位)
    let mut bit_unit: Option<(usize, usize, u32)> = None;

    for (name, sa, bw) in fields {
        if let Some(w) = bw {
            let unit_size = sa.size;
            let total_bits = (unit_size as u32) * 8;
            match bit_unit {
                Some((base, us, used)) if us == unit_size && used + *w <= total_bits => {
                    out.push(FieldLayout {
                        name: name.clone(),
                        offset: base,
                        size: unit_size,
                    });
                    bit_unit = Some((base, us, used + *w));
                }
                _ => {
                    // 新分配单元
                    let a = pack.map(|p| p.min(sa.align)).unwrap_or(sa.align);
                    offset = align_up(offset, a);
                    bit_unit = Some((offset, unit_size, *w));
                    out.push(FieldLayout {
                        name: name.clone(),
                        offset,
                        size: unit_size,
                    });
                    offset += unit_size;
                }
            }
            struct_align = struct_align.max(pack.map(|p| p.min(sa.align)).unwrap_or(sa.align));
        } else {
            bit_unit = None;
            let a = pack.map(|p| p.min(sa.align)).unwrap_or(sa.align);
            offset = align_up(offset, a);
            out.push(FieldLayout {
                name: name.clone(),
                offset,
                size: sa.size,
            });
            offset += sa.size;
            struct_align = struct_align.max(a);
        }
    }

    if let Some(a) = align_override {
        struct_align = struct_align.max(a);
    }
    let size = align_up(offset, struct_align);
    LayoutResult {
        size,
        align: struct_align,
        fields: out,
    }
}

/// 向上取整到 `a` 的整数倍。`a <= 1` 时不动。
pub fn align_up(v: usize, a: usize) -> usize {
    if a <= 1 {
        v
    } else {
        v.div_ceil(a) * a
    }
}
