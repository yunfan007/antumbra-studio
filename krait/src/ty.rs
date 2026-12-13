//! 类型表示（规范 4 章、21.1 布局附表）。

/// 整数宽度。符号性由 `Ty::Int` / `Ty::UInt` 决定，宽度单独成类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IntW {
    W8,
    W16,
    W32,
    W64,
}

impl IntW {
    /// 位宽（8/16/32/64）。布局计算与截断指令都查它。
    pub fn bits(self) -> u32 {
        match self {
            IntW::W8 => 8,
            IntW::W16 => 16,
            IntW::W32 => 32,
            IntW::W64 => 64,
        }
    }
}

/// 浮点宽度。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FloatW {
    F32,
    F64,
}

/// 检查期的类型。
///
/// 和 `umbx` 的宽度码分开：这一层有 `Decimal`、`Str`、`Var`（类型变量）这些
/// 只存在于检查期的概念，落字节码时才映射成宽度码。
#[derive(Clone, PartialEq, Debug)]
pub enum Ty {
    Void,
    Bool,
    Int(IntW),
    UInt(IntW),
    Float(FloatW),
    Decimal,
    Char,
    Str,
    Bytes,
    Var,
    Handle,
    /// 用户类型：kind、interface、别名。带全限定名以便跨 space 比对。
    Named(String),
    List(Box<Ty>),
    Dict(Box<Ty>, Box<Ty>),
    Task(Box<Ty>),
    Nullable(Box<Ty>),
    /// 4.5 联合类型：最多四个成员，参与运算前必须用 is 收窄。
    Union(Vec<Ty>),
    Func(Vec<Ty>, Box<Ty>),
    /// 检查过程里的垫底类型：出错时用它吞掉级联，避免一条错报十条。
    Error,
    Unknown,
}

impl Ty {
    /// 是不是错误类型：检查失败后用它占位，避免一个错引发一串连锁错。
    pub fn is_error(&self) -> bool {
        matches!(self, Ty::Error | Ty::Unknown)
    }

    /// 加上可空标记（`T` → `T?`）。已经是可空的就不重复加。
    pub fn nullable(self) -> Ty {
        match self {
            Ty::Nullable(_) => self,
            Ty::Error => Ty::Error,
            t => Ty::Nullable(Box::new(t)),
        }
    }

    /// 去掉可空标记。空安全收窄（`if x != null`）之后用它。
    pub fn strip_null(&self) -> Ty {
        match self {
            Ty::Nullable(t) => (**t).clone(),
            t => t.clone(),
        }
    }

    /// 是否可空。可空值不能直接调成员，必须先收窄。
    pub fn is_nullable(&self) -> bool {
        matches!(self, Ty::Nullable(_))
    }

    /// 是不是数值（整数/无符号/浮点/十进制）。算术与比较的准入条件。
    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            Ty::Int(_) | Ty::UInt(_) | Ty::Float(_) | Ty::Decimal
        )
    }

    /// 是不是整数（含有符号与无符号）。位运算、取模、索引只接受整数。
    pub fn is_int(&self) -> bool {
        matches!(self, Ty::Int(_) | Ty::UInt(_))
    }

    /// 规范 4.6：变量之间不做隐式数值转换；只有字面量到目标类型可以无损落地。
    /// 这里判断“同一族、位宽更宽”，用于字面量提升与重载的最后一档。
    pub fn wider_than(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Int(a), Ty::Int(b)) => a.bits() > b.bits(),
            (Ty::UInt(a), Ty::UInt(b)) => a.bits() > b.bits(),
            (Ty::Float(FloatW::F64), Ty::Float(FloatW::F32)) => true,
            _ => false,
        }
    }

    /// 类型的显示名（诊断、反汇编、`kc doc` 都用它）。
    pub fn name(&self) -> String {
        match self {
            Ty::Void => "void".into(),
            Ty::Bool => "bool".into(),
            Ty::Int(w) => match w {
                IntW::W64 => "int".into(),
                IntW::W8 => "int8".into(),
                IntW::W16 => "int16".into(),
                IntW::W32 => "int32".into(),
            },
            Ty::UInt(w) => match w {
                IntW::W64 => "uint".into(),
                IntW::W8 => "uint8".into(),
                IntW::W16 => "uint16".into(),
                IntW::W32 => "uint32".into(),
            },
            Ty::Float(FloatW::F32) => "float32".into(),
            Ty::Float(FloatW::F64) => "float".into(),
            Ty::Decimal => "decimal".into(),
            Ty::Char => "char".into(),
            Ty::Str => "str".into(),
            Ty::Bytes => "bytes".into(),
            Ty::Var => "Var".into(),
            Ty::Handle => "Handle".into(),
            Ty::Named(n) => n.clone(),
            Ty::List(t) => format!("list<{}>", t.name()),
            Ty::Dict(k, v) => format!("dict<{}, {}>", k.name(), v.name()),
            Ty::Task(t) => format!("Task<{}>", t.name()),
            Ty::Nullable(t) => format!("{}?", t.name()),
            Ty::Union(ts) => {
                let ps: Vec<String> = ts.iter().map(|x| x.name()).collect();
                ps.join(" | ")
            }
            Ty::Func(a, r) => {
                let ps: Vec<String> = a.iter().map(|x| x.name()).collect();
                format!("def({}) returns {}", ps.join(", "), r.name())
            }
            Ty::Error => "<错误>".into(),
            Ty::Unknown => "<未知>".into(),
        }
    }
}

/// 字面量整数能不能落进目标宽度（规范 4.6：必须无损，否则 K-T030）。
pub fn int_literal_fits(v: i128, w: IntW, signed: bool) -> bool {
    let bits = w.bits();
    if signed {
        let lo = -(1i128 << (bits - 1));
        let hi = (1i128 << (bits - 1)) - 1;
        v >= lo && v <= hi
    } else {
        let hi = (1i128 << bits) - 1;
        v >= 0 && v <= hi
    }
}

/// 把源码里的类型名解析成 `Ty`。不认识的返回 `None`，由调用方报未知类型。
pub fn parse_type_name(name: &str) -> Option<Ty> {
    Some(match name {
        "void" => Ty::Void,
        "bool" => Ty::Bool,
        "int" => Ty::Int(IntW::W64),
        "int8" => Ty::Int(IntW::W8),
        "int16" => Ty::Int(IntW::W16),
        "int32" => Ty::Int(IntW::W32),
        "int64" => Ty::Int(IntW::W64),
        "uint" => Ty::UInt(IntW::W64),
        "uint8" => Ty::UInt(IntW::W8),
        "uint16" => Ty::UInt(IntW::W16),
        "uint32" => Ty::UInt(IntW::W32),
        "uint64" => Ty::UInt(IntW::W64),
        "float" => Ty::Float(FloatW::F64),
        "float32" => Ty::Float(FloatW::F32),
        "decimal" => Ty::Decimal,
        "char" => Ty::Char,
        "str" => Ty::Str,
        "bytes" => Ty::Bytes,
        "Var" => Ty::Var,
        "Handle" => Ty::Handle,
        _ => return None,
    })
}
