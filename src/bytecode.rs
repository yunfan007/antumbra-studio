//! 字节码：指令集、二进制编解码、反汇编。
//!
//! Penumbra 的第一版后端是“字节码运行器”：源程序不落到真实机器码，而是编译成
//! 本模块定义的字节码，由 `vm` 解释执行。这样做的目的是让语义（线性句柄、guard、
//! 投影契约）先在可观测、可断言的层面上跑通，而不是先去面对寄存器分配和调用约定。

use crate::ty::Ty;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// 二元运算符。判别值与 `.pnbx` 里的编码绑定：改判别值就是改格式。
pub enum BinOp {
    Add = 0,
    Sub = 1,
    Mul = 2,
    Div = 3,
    Rem = 4,
    And = 5,
    Or = 6,
    Xor = 7,
    Shl = 8,
    Shr = 9,
    Eq = 10,
    Ne = 11,
    Lt = 12,
    Le = 13,
    Gt = 14,
    Ge = 15,
    /// 无符号整数专用：同一操作数位模式下，`uint` 的除法/取余/右移/比较
    /// 必须按 64 位无符号解释。带符号版本把 0xFFFF…FF 当 -1，会算错。
    DivU = 16,
    RemU = 17,
    ShrU = 18,
    LtU = 19,
    LeU = 20,
    GtU = 21,
    GeU = 22,
}

impl BinOp {
    /// 源码写法（`+`、`==`、`<<`）→ 运算符；不认识返回 None。
    pub fn from_name(s: &str) -> Option<BinOp> {
        Some(match s {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            "/" => BinOp::Div,
            "%" => BinOp::Rem,
            "&" => BinOp::And,
            "|" => BinOp::Or,
            "^" => BinOp::Xor,
            "<<" => BinOp::Shl,
            ">>" => BinOp::Shr,
            "==" => BinOp::Eq,
            "!=" => BinOp::Ne,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            _ => return None,
        })
    }

    /// 运算符 → 源码写法。反汇编与诊断都用它。
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
            BinOp::And => "&",
            BinOp::Or => "|",
            BinOp::Xor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::DivU => "/",
            BinOp::RemU => "%",
            BinOp::ShrU => ">>",
            BinOp::LtU => "<",
            BinOp::LeU => "<=",
            BinOp::GtU => ">",
            BinOp::GeU => ">=",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// 一元运算符：取负、按位取反、逻辑非。
pub enum UnOp {
    Neg = 0,
    Not = 1,
    BitNot = 2,
}

/// 内建操作码（`Resolved::Builtin` 落到这里）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinOp {
    /// `T::zeroed()`：按类型布局造零值。
    Zeroed = 0,
    /// `handle::null()`：空句柄。
    NullHandle = 1,
    /// `BytesMut::with_capacity(n)`：容量 n 的空缓冲。
    WithCapacity = 2,
    /// `callback(f)`：函数值。
    Callback = 3,
    /// 弱引用 upgrade。
    Upgrade = 4,
    /// Root::pin / unpin：只影响曝光记录，运行期空操作。
    Noop = 5,
    /// Root::pin(obj)：登记表持有一份强引用。
    RootPin = 6,
    /// root.unpin() / root.raw()。
    RootUnpin = 7,
    RootRaw = 8,
    /// Retained::clone：外部 AddRef。
    RetainedClone = 9,
    /// Pinned::new(obj)。
    PinnedNew = 10,
    /// pinned.raw()：返回固定对象的对象编号。
    PinnedRaw = 11,
    // 内建 String 方法。
    StrLength = 12,
    StrIsEmpty = 13,
    StrContains = 14,
    StrStartsWith = 15,
    StrEndsWith = 16,
    StrIndexOf = 17,
    StrSubstring = 18,
    StrToUpper = 19,
    StrToLower = 20,
    StrTrim = 21,
    StrToString = 22,
    // 内建泛型容器。
    ListNew = 23,
    ListAdd = 24,
    ListGet = 25,
    ListSet = 26,
    ListGetOrDefault = 27,
    ListCount = 28,
    ListIsEmpty = 29,
    ListContains = 30,
    ListIndexOf = 31,
    ListRemoveAt = 32,
    ListInsert = 33,
    ListClear = 34,
    DictNew = 35,
    DictPut = 36,
    DictGet = 37,
    DictGetOrDefault = 38,
    DictContainsKey = 39,
    DictRemove = 40,
    DictCount = 41,
    DictIsEmpty = 42,
    DictClear = 43,
    /// Retained::downgrade：建弱引用，不增加强计数。
    RetainedDowngrade = 44,
    /// 插值字符串：把栈顶任意值转成 WStr。
    ValueToWStr = 45,
    /// 插值字符串：拼接栈顶两个 WStr。
    ValueConcat = 46,
    /// `List<int>.SortInts()`：原地排序。
    ListSort = 47,
    /// `List<int>.DistinctInts()`：按首次出现顺序去重，返回新列表。
    ListDistinct = 48,
    /// `List<int>.JoinInts(sep)`：用分隔符拼接整数，返回 WStr。
    ListJoinInts = 49,
    /// `List<WStr>.JoinStrings(sep)`：用分隔符拼接字符串，返回 WStr。
    ListJoinStrings = 50,
    /// 槽位追加：`s += v` 的字符串专用路径。`aux` 是目标槽号，
    /// 运行器把槽里的串**取走**（独占即原地 extend，非独占才拷贝），
    /// 因此循环内追加摊还 O(1)。标量 `+=` 仍走 load/bin/store。
    StrAppend = 51,
    /// `Clone x`：引用类型复制一份。
    ///
    /// 分两类：句柄（`Handle<T>` / COM 对象）只是**多一个持有者**，
    /// 共享同一个底层资源、计数加一；其余引用类型（`String`、`List`、`Dict`、
    /// 结构体对象）做深拷贝，副本改不动原件。
    Clone = 52,
    /// `Ptr.of(v)`：把值放进一格受管内存，得到 `Ptr<T>`。
    PtrOf = 53,
    /// `p.read()`：读那一格。
    PtrRead = 54,
    /// `p.write(v)`：写那一格。
    PtrWrite = 55,
    /// `p.at(i)`：按元素偏移取地址（VM 后端只有一格，越界报错）。
    PtrAt = 56,
    /// `p.add(n)`：指针算术（同上）。
    PtrAdd = 57,
    /// `p.is_null()`：这一格是否为空。
    PtrIsNull = 58,
    /// `p.addr()`：逻辑地址（VM 后端是对象编号，原生后端是真地址）。
    PtrAddr = 59,
    /// `Ptr.new(n)`：开 n 格连续缓冲，得到指向首格的 `Ptr<T>`。
    /// 这是 `at`/`add` 真正有意义的来源——`Ptr.of(v)` 只有一格。
    PtrNew = 60,
    /// `Task.Delay(ms)`：造一个"到点才完成"的任务，结果恒为 `()`。
    ///
    /// 它和 `await … within` 共用调度器的时间轴，但方向相反：`within` 是"我等别人，
    /// 超时就认输"，`TaskDelay` 是"我自己到点再醒"。调度器里对应 `sleepers` 表。
    TaskDelay = 61,
}

#[derive(Clone, Debug)]
/// 一条字节码指令。
///
/// 设计原则：操作数里只放已经解析好的索引/立即数，运行期不再查名字；
/// 每条指令都能独立反汇编成一行，便于对着 `.pnbx` 排查。
pub enum Instr {
    Nop,
    /// 源码行号，仅用于诊断与反汇编。
    Line(u32),
    ConstI(i64),
    ConstF(f64),
    /// 宽字符串常量池下标。
    ConstWStr(u32),
    /// 普通字符串（String 语义）常量池下标。
    ConstStr(u32),
    ConstUnit,
    Load(u32),
    /// 存槽并保留值。
    Store(u32),
    Pop,
    Dup,
    Bin(BinOp),
    Un(UnOp),
    Jmp(u32),
    Jz(u32),
    Jnz(u32),
    Call {
        func: u32,
        argc: u32,
    },
    CallProj {
        proj: u32,
        argc: u32,
    },
    Ret,
    NewStruct {
        ty: u32,
        n: u32,
    },
    NewEnum {
        ty: u32,
        tag: u32,
        n: u32,
    },
    /// VERDICT 环根分配：类型被编译期判为 `CYCLE`，分配时登记站点。
    NewEscrow {
        ty: u32,
        n: u32,
        site: u32,
    },
    NewEscrowEnum {
        ty: u32,
        tag: u32,
        n: u32,
        site: u32,
    },
    GetField(u32),
    SetField(u32),
    EnumTag,
    EnumField(u32),
    /// 取引用：聚合本来就是堆对象，标量装箱成 Cell。
    Ref,
    /// `?`：Result 为 Err 时直接携带错误返回。
    Try,
    /// `?` 的 catch 版：Err 时把载荷写入 `slot` 并跳到 `target`；Ok 时解包。
    TryCatch {
        slot: u32,
        target: u32,
    },
    /// 标量转换：0 = i64→f64，1 = f64→i64，2 = 截断到 i32 位宽。
    Cast(u8),
    Builtin {
        op: BuiltinOp,
        aux: u32,
    },
    /// 故障捕获块入口，操作数是捕获后处理程序的绝对地址。
    GuardBegin(u32),
    GuardEnd,
    /// 关闭槽位里的句柄（已关闭则空操作）。
    CloseSlot(u32),
    /// 释放槽位里的拥有型值：跑用户 deinit、递归字段、释放 Retained/Pinned/Root。
    DropSlot(u32),
    /// 释放一个静态已知唯一的线性值：跳过全堆可达性核对，直接走析构。
    DropSlotTrusted(u32),
    /// 主动抛出故障：栈顶是 Fault 对象（投影 ABI 的 raise_seh 用）。
    Raise,
    /// 建任务：弹出 `argc` 个实参，压入新的 `Task<T>` 句柄（调度器负责执行）。
    Spawn {
        func: u32,
        argc: u32,
    },
    /// 等待栈顶的 Task 完成，把其结果压栈（已完成的任务直接复用缓存结果）。
    Await,
    /// 带超时的等待：栈上是 `[毫秒, Task]`，压入 `Result<T, WinError>`。
    AwaitWithin,
    /// 请求取消栈顶的 Task（任务不再被调度，等待者收到 Err(1223)）。
    CancelTask,
}

impl Instr {
    /// 操作码字节，写 `.pnbx` 时用。必须与 `decode` 的分派表一一对应。
    pub fn opcode(&self) -> u8 {
        match self {
            Instr::Nop => 0x00,
            Instr::Line(_) => 0x01,
            Instr::ConstI(_) => 0x02,
            Instr::ConstF(_) => 0x03,
            Instr::ConstWStr(_) => 0x04,
            Instr::ConstStr(_) => 0x05,
            Instr::ConstUnit => 0x06,
            Instr::Load(_) => 0x07,
            Instr::Store(_) => 0x08,
            Instr::Pop => 0x09,
            Instr::Dup => 0x0a,
            Instr::Bin(_) => 0x0b,
            Instr::Un(_) => 0x0c,
            Instr::Jmp(_) => 0x0d,
            Instr::Jz(_) => 0x0e,
            Instr::Jnz(_) => 0x0f,
            Instr::Call { .. } => 0x10,
            Instr::CallProj { .. } => 0x11,
            Instr::Ret => 0x12,
            Instr::NewStruct { .. } => 0x13,
            Instr::NewEnum { .. } => 0x14,
            Instr::GetField(_) => 0x15,
            Instr::SetField(_) => 0x16,
            Instr::EnumTag => 0x17,
            Instr::EnumField(_) => 0x18,
            Instr::Ref => 0x19,
            Instr::Try => 0x1a,
            Instr::Cast(_) => 0x1b,
            Instr::Builtin { .. } => 0x1c,
            Instr::GuardBegin(_) => 0x1d,
            Instr::GuardEnd => 0x1e,
            Instr::CloseSlot(_) => 0x1f,
            Instr::Raise => 0x20,
            Instr::DropSlot(_) => 0x21,
            Instr::TryCatch { .. } => 0x22,
            Instr::DropSlotTrusted(_) => 0x23,
            Instr::NewEscrow { .. } => 0x30,
            Instr::NewEscrowEnum { .. } => 0x31,
            Instr::Spawn { .. } => 0x40,
            Instr::Await => 0x41,
            Instr::AwaitWithin => 0x42,
            Instr::CancelTask => 0x43,
        }
    }

    /// 反汇编成一行（`ldc.i 42`、`call 7` …）。`pnb disasm` 直接用这个。
    pub fn disasm(&self) -> String {
        match self {
            Instr::Nop => "nop".into(),
            Instr::Line(l) => format!("line {l}"),
            Instr::ConstI(v) => format!("const.i64 {v}"),
            Instr::ConstF(v) => format!("const.f64 {v}"),
            Instr::ConstWStr(i) => format!("const.wstr #{i}"),
            Instr::ConstStr(i) => format!("const.str #{i}"),
            Instr::ConstUnit => "const.unit".into(),
            Instr::Load(s) => format!("load s{s}"),
            Instr::Store(s) => format!("store s{s}"),
            Instr::Pop => "pop".into(),
            Instr::Dup => "dup".into(),
            Instr::Bin(op) => format!("bin {}", op.name()),
            Instr::Un(UnOp::Neg) => "un.neg".into(),
            Instr::Un(UnOp::Not) => "un.not".into(),
            Instr::Un(UnOp::BitNot) => "un.bitnot".into(),
            Instr::Jmp(t) => format!("jmp {t:04}"),
            Instr::Jz(t) => format!("jz {t:04}"),
            Instr::Jnz(t) => format!("jnz {t:04}"),
            Instr::Call { func, argc } => format!("call f{func}/{argc}"),
            Instr::CallProj { proj, argc } => format!("call.proj p{proj}/{argc}"),
            Instr::Ret => "ret".into(),
            Instr::NewStruct { ty, n } => format!("new.struct t{ty}/{n}"),
            Instr::NewEnum { ty, tag, n } => format!("new.enum t{ty}/{tag}/{n}"),
            Instr::NewEscrow { ty, n, site } => format!("new.escrow t{ty}/{n}/s{site}"),
            Instr::NewEscrowEnum { ty, tag, n, site } => {
                format!("new.escrow.enum t{ty}/{tag}/{n}/s{site}")
            }
            Instr::GetField(i) => format!("get.field {i}"),
            Instr::SetField(i) => format!("set.field {i}"),
            Instr::EnumTag => "enum.tag".into(),
            Instr::EnumField(i) => format!("enum.field {i}"),
            Instr::Ref => "ref".into(),
            Instr::Try => "try".into(),
            Instr::Cast(k) => format!("cast {k}"),
            Instr::Builtin { op, aux } => match op {
                BuiltinOp::StrAppend => format!("builtin str.append s{aux}"),
    BuiltinOp::Clone => "builtin clone".into(),
    BuiltinOp::PtrOf => "builtin ptr.of".into(),
    BuiltinOp::PtrRead => "builtin ptr.read".into(),
    BuiltinOp::PtrWrite => "builtin ptr.write".into(),
    BuiltinOp::PtrAt => "builtin ptr.at".into(),
    BuiltinOp::PtrAdd => "builtin ptr.add".into(),
    BuiltinOp::PtrIsNull => "builtin ptr.is_null".into(),
    BuiltinOp::PtrAddr => "builtin ptr.addr".into(),
            BuiltinOp::PtrNew => "builtin ptr.new".into(),
                    BuiltinOp::TaskDelay => "builtin task.delay".into(),
                _ => format!("builtin {:?}/{aux}", op),
            },
            Instr::GuardBegin(t) => format!("guard.begin {t:04}"),
            Instr::GuardEnd => "guard.end".into(),
            Instr::CloseSlot(s) => format!("close.slot s{s}"),
            Instr::DropSlot(s) => format!("drop.slot s{s}"),
            Instr::DropSlotTrusted(s) => format!("drop.slot.trusted s{s}"),
            Instr::TryCatch { slot, target } => format!("try.catch s{slot} -> {target:04}"),
            Instr::Raise => "raise".into(),
            Instr::Spawn { func, argc } => format!("spawn f{func}/{argc}"),
            Instr::Await => "await".into(),
            Instr::AwaitWithin => "await.within".into(),
            Instr::CancelTask => "cancel.task".into(),
        }
    }
}

fn w_u32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn w_u64(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

/// 指令序列编码。跳转目标写成绝对指令下标，解码时按“指令条数”重新编号。
pub fn encode(code: &[Instr]) -> Vec<u8> {
    let mut out = Vec::new();
    for i in code {
        out.push(i.opcode());
        match i {
            Instr::Nop
            | Instr::Pop
            | Instr::Dup
            | Instr::Ret
            | Instr::EnumTag
            | Instr::Ref
            | Instr::Try
            | Instr::ConstUnit
            | Instr::GuardEnd
            | Instr::Raise
            | Instr::Await
            | Instr::AwaitWithin
            | Instr::CancelTask => {}
            Instr::Spawn { func, argc } => {
                w_u32(&mut out, *func);
                w_u32(&mut out, *argc);
            }
            Instr::TryCatch { slot, target } => {
                w_u32(&mut out, *slot);
                w_u32(&mut out, *target);
            }
            Instr::Line(l) => w_u32(&mut out, *l),
            Instr::Load(s) => w_u32(&mut out, *s),
            Instr::ConstI(v) => w_u64(&mut out, *v as u64),
            Instr::ConstF(v) => w_u64(&mut out, v.to_bits()),
            Instr::ConstWStr(x) | Instr::ConstStr(x) => w_u32(&mut out, *x),
            Instr::Store(s) | Instr::CloseSlot(s) => w_u32(&mut out, *s),
            Instr::DropSlot(s) | Instr::DropSlotTrusted(s) => w_u32(&mut out, *s),
            Instr::Bin(op) => out.push(*op as u8),
            Instr::Un(op) => out.push(*op as u8),
            Instr::Jmp(t) | Instr::Jz(t) | Instr::Jnz(t) | Instr::GuardBegin(t) => {
                w_u32(&mut out, *t)
            }
            Instr::Call { func, argc } | Instr::CallProj { proj: func, argc } => {
                w_u32(&mut out, *func);
                w_u32(&mut out, *argc);
            }
            Instr::NewStruct { ty, n } => {
                w_u32(&mut out, *ty);
                w_u32(&mut out, *n);
            }
            Instr::NewEnum { ty, tag, n } => {
                w_u32(&mut out, *ty);
                w_u32(&mut out, *tag);
                w_u32(&mut out, *n);
            }
            Instr::NewEscrow { ty, n, site } => {
                w_u32(&mut out, *ty);
                w_u32(&mut out, *n);
                w_u32(&mut out, *site);
            }
            Instr::NewEscrowEnum { ty, tag, n, site } => {
                w_u32(&mut out, *ty);
                w_u32(&mut out, *tag);
                w_u32(&mut out, *n);
                w_u32(&mut out, *site);
            }
            Instr::GetField(x) | Instr::SetField(x) | Instr::EnumField(x) => w_u32(&mut out, *x),
            Instr::Cast(k) => out.push(*k),
            Instr::Builtin { op, aux } => {
                out.push(*op as u8);
                w_u32(&mut out, *aux);
            }
        }
    }
    out
}

/// 解码失败：一句话说明，不返回半成品指令流。
pub struct DecodeErr(pub String);

fn r_u32(b: &[u8], p: &mut usize) -> Result<u32, DecodeErr> {
    if *p + 4 > b.len() {
        return Err(DecodeErr("字节码被截断（u32 操作数）".into()));
    }
    let v = u32::from_le_bytes([b[*p], b[*p + 1], b[*p + 2], b[*p + 3]]);
    *p += 4;
    Ok(v)
}

fn r_u64(b: &[u8], p: &mut usize) -> Result<u64, DecodeErr> {
    if *p + 8 > b.len() {
        return Err(DecodeErr("字节码被截断（u64 操作数）".into()));
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[*p..*p + 8]);
    *p += 8;
    Ok(u64::from_le_bytes(a))
}

/// 把 `.pnbx` 里的字节流解成指令表。
///
/// 长度不足、操作码越界、索引不自洽都当场报错：宁可加载失败，
/// 也不让运行期停在半条指令上。
pub fn decode(b: &[u8]) -> Result<Vec<Instr>, DecodeErr> {
    let mut p = 0usize;
    let mut out = Vec::new();
    while p < b.len() {
        let op = b[p];
        p += 1;
        let i = match op {
            0x00 => Instr::Nop,
            0x01 => Instr::Line(r_u32(b, &mut p)?),
            0x02 => Instr::ConstI(r_u64(b, &mut p)? as i64),
            0x03 => Instr::ConstF(f64::from_bits(r_u64(b, &mut p)?)),
            0x04 => Instr::ConstWStr(r_u32(b, &mut p)?),
            0x05 => Instr::ConstStr(r_u32(b, &mut p)?),
            0x06 => Instr::ConstUnit,
            0x07 => Instr::Load(r_u32(b, &mut p)?),
            0x08 => Instr::Store(r_u32(b, &mut p)?),
            0x09 => Instr::Pop,
            0x0a => Instr::Dup,
            0x0b => {
                let k = *b
                    .get(p)
                    .ok_or_else(|| DecodeErr("缺少 bin 子操作码".into()))?;
                p += 1;
                Instr::Bin(
                    [
                        BinOp::Add,
                        BinOp::Sub,
                        BinOp::Mul,
                        BinOp::Div,
                        BinOp::Rem,
                        BinOp::And,
                        BinOp::Or,
                        BinOp::Xor,
                        BinOp::Shl,
                        BinOp::Shr,
                        BinOp::Eq,
                        BinOp::Ne,
                        BinOp::Lt,
                        BinOp::Le,
                        BinOp::Gt,
                        BinOp::Ge,
                        BinOp::DivU,
                        BinOp::RemU,
                        BinOp::ShrU,
                        BinOp::LtU,
                        BinOp::LeU,
                        BinOp::GtU,
                        BinOp::GeU,
                    ]
                    .get(k as usize)
                    .copied()
                    .ok_or_else(|| DecodeErr(format!("未知 bin 子操作码 {k}")))?,
                )
            }
            0x0c => {
                let k = *b
                    .get(p)
                    .ok_or_else(|| DecodeErr("缺少 un 子操作码".into()))?;
                p += 1;
                Instr::Un(match k {
                    0 => UnOp::Neg,
                    1 => UnOp::Not,
                    2 => UnOp::BitNot,
                    _ => return Err(DecodeErr(format!("未知 un 子操作码 {k}"))),
                })
            }
            0x0d => Instr::Jmp(r_u32(b, &mut p)?),
            0x0e => Instr::Jz(r_u32(b, &mut p)?),
            0x0f => Instr::Jnz(r_u32(b, &mut p)?),
            0x10 => {
                let func = r_u32(b, &mut p)?;
                let argc = r_u32(b, &mut p)?;
                Instr::Call { func, argc }
            }
            0x11 => {
                let proj = r_u32(b, &mut p)?;
                let argc = r_u32(b, &mut p)?;
                Instr::CallProj { proj, argc }
            }
            0x12 => Instr::Ret,
            0x13 => {
                let ty = r_u32(b, &mut p)?;
                let n = r_u32(b, &mut p)?;
                Instr::NewStruct { ty, n }
            }
            0x14 => {
                let ty = r_u32(b, &mut p)?;
                let tag = r_u32(b, &mut p)?;
                let n = r_u32(b, &mut p)?;
                Instr::NewEnum { ty, tag, n }
            }
            0x30 => {
                let ty = r_u32(b, &mut p)?;
                let n = r_u32(b, &mut p)?;
                let site = r_u32(b, &mut p)?;
                Instr::NewEscrow { ty, n, site }
            }
            0x31 => {
                let ty = r_u32(b, &mut p)?;
                let tag = r_u32(b, &mut p)?;
                let n = r_u32(b, &mut p)?;
                let site = r_u32(b, &mut p)?;
                Instr::NewEscrowEnum {
                    ty,
                    tag,
                    n,
                    site,
                }
            }
            0x15 => Instr::GetField(r_u32(b, &mut p)?),
            0x16 => Instr::SetField(r_u32(b, &mut p)?),
            0x17 => Instr::EnumTag,
            0x18 => Instr::EnumField(r_u32(b, &mut p)?),
            0x19 => Instr::Ref,
            0x1a => Instr::Try,
            0x1b => {
                let k = *b
                    .get(p)
                    .ok_or_else(|| DecodeErr("缺少 cast 子操作码".into()))?;
                p += 1;
                Instr::Cast(k)
            }
            0x1c => {
                let k = *b
                    .get(p)
                    .ok_or_else(|| DecodeErr("缺少 builtin 子操作码".into()))?;
                p += 1;
                let op = match k {
                    0 => BuiltinOp::Zeroed,
                    1 => BuiltinOp::NullHandle,
                    2 => BuiltinOp::WithCapacity,
                    3 => BuiltinOp::Callback,
                    4 => BuiltinOp::Upgrade,
                    5 => BuiltinOp::Noop,
                    6 => BuiltinOp::RootPin,
                    7 => BuiltinOp::RootUnpin,
                    8 => BuiltinOp::RootRaw,
                    9 => BuiltinOp::RetainedClone,
                    10 => BuiltinOp::PinnedNew,
                    11 => BuiltinOp::PinnedRaw,
                    12 => BuiltinOp::StrLength,
                    13 => BuiltinOp::StrIsEmpty,
                    14 => BuiltinOp::StrContains,
                    15 => BuiltinOp::StrStartsWith,
                    16 => BuiltinOp::StrEndsWith,
                    17 => BuiltinOp::StrIndexOf,
                    18 => BuiltinOp::StrSubstring,
                    19 => BuiltinOp::StrToUpper,
                    20 => BuiltinOp::StrToLower,
                    21 => BuiltinOp::StrTrim,
                    22 => BuiltinOp::StrToString,
                    23 => BuiltinOp::ListNew,
                    24 => BuiltinOp::ListAdd,
                    25 => BuiltinOp::ListGet,
                    26 => BuiltinOp::ListSet,
                    27 => BuiltinOp::ListGetOrDefault,
                    28 => BuiltinOp::ListCount,
                    29 => BuiltinOp::ListIsEmpty,
                    30 => BuiltinOp::ListContains,
                    31 => BuiltinOp::ListIndexOf,
                    32 => BuiltinOp::ListRemoveAt,
                    33 => BuiltinOp::ListInsert,
                    34 => BuiltinOp::ListClear,
                    35 => BuiltinOp::DictNew,
                    36 => BuiltinOp::DictPut,
                    37 => BuiltinOp::DictGet,
                    38 => BuiltinOp::DictGetOrDefault,
                    39 => BuiltinOp::DictContainsKey,
                    40 => BuiltinOp::DictRemove,
                    41 => BuiltinOp::DictCount,
                    42 => BuiltinOp::DictIsEmpty,
                    43 => BuiltinOp::DictClear,
                    44 => BuiltinOp::RetainedDowngrade,
                    45 => BuiltinOp::ValueToWStr,
                    46 => BuiltinOp::ValueConcat,
                    47 => BuiltinOp::ListSort,
                    48 => BuiltinOp::ListDistinct,
                    49 => BuiltinOp::ListJoinInts,
                    50 => BuiltinOp::ListJoinStrings,
                    51 => BuiltinOp::StrAppend,
        52 => BuiltinOp::Clone,
        53 => BuiltinOp::PtrOf,
        54 => BuiltinOp::PtrRead,
        55 => BuiltinOp::PtrWrite,
        56 => BuiltinOp::PtrAt,
        57 => BuiltinOp::PtrAdd,
        58 => BuiltinOp::PtrIsNull,
        59 => BuiltinOp::PtrAddr,
        60 => BuiltinOp::PtrNew,
                    61 => BuiltinOp::TaskDelay,
                    _ => return Err(DecodeErr(format!("未知 builtin 子操作码 {k}"))),
                };
                let aux = r_u32(b, &mut p)?;
                Instr::Builtin { op, aux }
            }
            0x1d => Instr::GuardBegin(r_u32(b, &mut p)?),
            0x1e => Instr::GuardEnd,
            0x1f => Instr::CloseSlot(r_u32(b, &mut p)?),
            0x20 => Instr::Raise,
            0x21 => Instr::DropSlot(r_u32(b, &mut p)?),
            0x23 => Instr::DropSlotTrusted(r_u32(b, &mut p)?),
            0x22 => Instr::TryCatch {
                slot: r_u32(b, &mut p)?,
                target: r_u32(b, &mut p)?,
            },
            0x40 => Instr::Spawn {
                func: r_u32(b, &mut p)?,
                argc: r_u32(b, &mut p)?,
            },
            0x41 => Instr::Await,
            0x42 => Instr::AwaitWithin,
            0x43 => Instr::CancelTask,
            _ => return Err(DecodeErr(format!("未知操作码 0x{op:02x}"))),
        };
        out.push(i);
        // 防御：单函数指令条数上限，避免损坏文件把内存吃光。
        if out.len() > 4_000_000 {
            return Err(DecodeErr("单个函数指令数超过上限".into()));
        }
    }
    Ok(out)
}

/// 供 `dis` 与文档使用：带下标的完整反汇编。
pub fn disassemble(name: &str, locals: u32, code: &[Instr]) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "fn {name} (locals={locals}, {} instr)\n",
        code.len()
    ));
    for (i, ins) in code.iter().enumerate() {
        s.push_str(&format!("  {i:04}  {}\n", ins.disasm()));
    }
    s
}

/// 图像里的类型描述：VM 造对象、析构时只需要尺寸、字段个数与 deinit 函数。
#[derive(Clone, Debug)]
pub struct TypeInfo {
    pub name: String,
    pub size: u32,
    pub align: u32,
    pub is_enum: bool,
    pub fields: u32,
    /// enum 的变体数（非 enum 为 0）。
    pub variants: u32,
    /// struct 的字段名，按声明顺序；运行期调试展示只读这份元数据。
    pub field_names: Vec<String>,
    /// 字段的类型名（与 `field_names` 同序同长）。反射查询用：
    /// 有了它，外部工具和序列化器不必再回头查编译期符号表。
    pub field_types: Vec<String>,
    /// 用户 deinit 的函数索引；`u32::MAX` 表示没有。
    pub deinit: u32,
    /// 该类型是线性/唯一所有权类型；这类聚合不进 VERDICT 托管簇。
    pub linear: bool,
    /// `cycle(external, …)`：该类型的回指来自另一个域。运行期把它登记为
    /// 显式外部根边，环核不参与自动孤儿清算。
    pub external_cycle: bool,
    /// 编译期强引用类型图上的 SCC 结果：false 表示该类型不可能形成强引用环，
    /// 运行期对象可直接跳过环簇登记；动态容器/外部边仍为 true。
    pub may_cycle: bool,
    /// VERDICT 类型资质位：1 LINEAR、2 ACYC、4 CYCLE、8 EXTERNAL、16 OPAQUE。
    pub flags: u8,
}

// VERDICT 类型资质位（`TypeInfo::flags`）：下面五个常量按位或。
/// VERDICT 类型资质位（`TypeInfo::flags` 按位或）。
///
/// `VF_LINEAR`：线性类型，值不可复制，用过即失效。
/// `VF_ACYC`：结构上不可能成环，运行期可跳过环簇登记。
/// `VF_CYCLE`：可能成环，运行期按簇跟踪（默认）。
/// `VF_EXTERNAL`：持有跨域引用，环边界在语言之外。
/// `VF_OPAQUE`：环检测放弃精确判断，按“可能成环”处理。
pub const VF_LINEAR: u8 = 1;
/// 结构上不可能形成强引用环：运行期可以直接跳过环簇登记。
pub const VF_ACYC: u8 = 2;
/// 可能成环：运行期要按簇跟踪，这是默认值。
pub const VF_CYCLE: u8 = 4;
/// 持有跨域（外部）引用：环边界在语言之外。
pub const VF_EXTERNAL: u8 = 8;
/// 不透明类型：环检测放弃精确判断，按“可能成环”处理。
pub const VF_OPAQUE: u8 = 16;

impl Default for TypeInfo {
    fn default() -> TypeInfo {
        TypeInfo {
            name: String::new(),
            size: 0,
            align: 1,
            is_enum: false,
            fields: 0,
            variants: 0,
            field_names: Vec::new(),
            field_types: Vec::new(),
            deinit: u32::MAX,
            linear: false,
            external_cycle: false,
            may_cycle: true,
            flags: VF_CYCLE,
        }
    }
}

#[derive(Clone, Debug, Default)]
/// 投影函数在字节码里的元数据：调用点按它做类型转换。
pub struct ProjInfo {
    pub name: String,
    pub abi: String,
    pub module: String,
    /// 返回形态：0 具体值，1 Result，2 Option。
    pub ret_kind: u8,
    /// 每个形参的 ABI 落地类型（`int32`、`lpcwstr`、`lpstr`、`bool32`、`handle`……）。
    /// 空数组表示按堆对象自然形态搬运（`.pnbi` 投影的老路径）。
    pub conv: Vec<String>,
    /// 返回值的 ABI 落地类型；空表示按 ret_kind 推断。
    pub ret_conv: String,
}

/// 类型返回值分类。
pub fn ret_kind_of(t: &Ty) -> u8 {
    match t {
        Ty::Named(n, _) if n == "Result" => 1,
        Ty::Named(n, _) if n == "Option" => 2,
        _ => 0,
    }
}
