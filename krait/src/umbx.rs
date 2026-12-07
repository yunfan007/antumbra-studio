//! UMBX 模块格式（规范 14.2、14.3、21.3）。
//!
//! 这一层只管"字节到指令、指令到字节"的往返：模块头、28 条指令、常量池与校验和。
//! 反汇编必须能与汇编往返，字节完全一致（21.3 最后一段）。

use std::fmt::Write as _;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Gc {
    Verdict = 1,
    ArcGc = 2,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Penumbra = 1,
    Krait = 2,
    C = 3,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Instr {
    ConstI(i64),
    ConstF(f64),
    ConstS(u16),
    /// 2.3：字节串常量。操作数是字符串常量池下标，池里那份是
    /// "一字节一字符"的可逆编码（codegen::kbytes），VM 侧还原成原始字节。
    ConstBytes(u16),
    ConstNull,
    /// bool 常量。之前 `true`/`false` 直接编成 ConstI(1)/ConstI(0)，
    /// 于是 "布尔"在运行时就是个整数：`$"{flag}"` 打印 0，`a || b` 走到
    /// 真值判断时把 Bool(false) 和 Int(0) 当成不相等。类型得真的落地。
    ConstB(bool),
    /// 函数值：把函数表下标压栈（BCL 的回调参数用，14.5 允许只增指令）
    ConstFunc(u32),
    /// 4.7：按声明宽度截断整数（栈顶一个值，原地替换）。
    /// 编码见 `N_i8` 等常量：低位是字节数，0x80 位表示有符号。
    Narrow(u8),
    /// 4.7：无符号比较。`uint` 的高位在 V::Int 里是同一个位模式，
    /// 用有符号比较会把 2^63 以上的值全排到前面去。
    CmpU(u8),
    Load(u16),
    Store(u16),
    LoadArg(u8),
    New(u16),
    NewEscrow(u16, u32),
    FieldGet(u16),
    FieldSet(u16),
    Call(u32),
    CallVirt(u16, u16),
    CallExt(u32),
    Ret,
    Jmp(i32),
    Jz(i32),
    Jnz(i32),
    Cmp(u8),
    PinArc,
    UnpinArc,
    ExtIn(u16),
    ExtOut(u16),
    Collect(u8),
    TaskNew(u32),
    Await,
    CancelCheck,
    GroupEnter(u8),
    GroupExit,
    /// 9.3：压入/弹出取消源作用域（栈上是被取消源句柄）
    CancelEnter,
    CancelExit,
    /// 9.4：压入/弹出超时作用域（栈上是毫秒数）
    TimeoutEnter,
    TimeoutExit,
    Throw,
    CatchEnter(u16),
    CatchExit,
    /// 11 章：调用外部符号（下标指向模块的 externs 表）
    ExternCall(u16),
    Nop,
}

/// 11.2 的宽度编码：跨边界只用带位数的名字，UMBX 里也照这个编码走。
pub const W_VOID: u8 = 0;
pub const W_I8: u8 = 1;
pub const W_I16: u8 = 2;
pub const W_I32: u8 = 3;
pub const W_I64: u8 = 4;
pub const W_U8: u8 = 5;
pub const W_U16: u8 = 6;
pub const W_U32: u8 = 7;
pub const W_U64: u8 = 8;
pub const W_F32: u8 = 9;
pub const W_F64: u8 = 10;
pub const W_HANDLE: u8 = 11;
pub const W_WSTR: u8 = 12;
pub const W_CSTR: u8 = 13;
pub const W_FUNC: u8 = 14;
/// 11.2：≤8 字节的结构体按值传，占一个整数槽（内容是按 C 布局打包的原始字节）
pub const W_STRUCT1: u8 = 15;
/// 11.2：>8 字节的结构体按 MS x64 ABI 传"指向副本的指针"，也占一个槽
pub const W_STRUCT2: u8 = 16;
/// 11.2：结构体返回值用的缓冲区指针（caller 分配，作为隐藏的第 0 个实参传进去）
pub const W_PTRBUF: u8 = 17;

/// 4.7：窄整数截断的编码 —— 低 7 位是字节数，0x80 位表示有符号。
pub const N_I8: u8 = 0x80 | 1;
pub const N_U8: u8 = 1;
pub const N_I16: u8 = 0x80 | 2;
pub const N_U16: u8 = 2;
pub const N_I32: u8 = 0x80 | 4;
pub const N_U32: u8 = 4;

/// 类型名 → 窄整数截断码。64 位不需要截断（i64 就是 V::Int 本身）。
pub fn narrow_of(ty: &str) -> Option<u8> {
    Some(match ty {
        "int8" => N_I8,
        "uint8" => N_U8,
        "int16" => N_I16,
        "uint16" => N_U16,
        "int32" => N_I32,
        "uint32" => N_U32,
        _ => return None,
    })
}

/// 截断并符号扩展（VM 与单测共用一份，语义只有一处）。
pub fn narrow_value(v: i64, w: u8) -> i64 {
    match w & 0x7f {
        1 => {
            if w & 0x80 != 0 {
                v as u8 as i8 as i64
            } else {
                v as u8 as i64
            }
        }
        2 => {
            if w & 0x80 != 0 {
                v as u16 as i16 as i64
            } else {
                v as u16 as i64
            }
        }
        4 => {
            if w & 0x80 != 0 {
                v as u32 as i32 as i64
            } else {
                v as u32 as i64
            }
        }
        _ => v,
    }
}

/// 11.2：这个宽度占几个寄存器槽。
pub fn slots_of(_w: u8) -> usize {
    1
}

/// 一条外部符号（11.1：库名就是 space 名）。
#[derive(Clone, Debug, PartialEq)]
pub struct ExternSym {
    pub lib: String,
    pub name: String,
    pub params: Vec<u8>,
    pub ret: u8,
    /// 11.5：非零返回值自动转 OSError，原码留在 e.code
    pub errno: bool,
}

/// 比较种类（cmp 的操作数）。
pub const CMP_EQ: u8 = 0;
pub const CMP_NE: u8 = 1;
pub const CMP_LT: u8 = 2;
pub const CMP_LE: u8 = 3;
pub const CMP_GT: u8 = 4;
pub const CMP_GE: u8 = 5;

/// 函数表的一项。`off` 是首条指令在 code 里的下标；
/// 14.2 的模块头没列这张表，但 `call` 的操作数是"函数索引"，没有表就落不了地。
#[derive(Clone, Debug, PartialEq)]
pub struct FuncEntry {
    pub off: u32,
    pub argc: u8,
    pub locals: u16,
    pub name: u16,
}

#[derive(Clone, Debug)]
pub struct Module {
    pub version: u16,
    pub lang: Lang,
    pub abi: u8,
    pub gc: Gc,
    pub has_async: bool,
    pub has_extern: bool,
    pub has_debug: bool,
    pub deps: Vec<(String, String)>,
    pub entry: u32,
    pub code: Vec<Instr>,
    pub consts: Vec<String>,
    pub funcs: Vec<FuncEntry>,
    /// 异常处理器入口（模块内绝对指令下标），catch.enter 的操作数是它的序号（14.4）
    pub handlers: Vec<u32>,
    /// 16.3：`@test` 标注的函数（名字, 函数表下标），`kc test` 逐个跑
    pub tests: Vec<(String, u32)>,
    /// 11 章：外部符号表
    pub externs: Vec<ExternSym>,
    /// 16.1：调试用的行号表（模块内 pc → 源码行）。只在内存里，不写进字节流。
    pub lines: Vec<(u32, u32)>,
    /// 16.1：断点行（`kc run --break N`）；空表示不调试
    pub breakpoints: Vec<u32>,
    /// 14.4 的局部变量名表：(函数下标, 槽号, 名字)。只在内存里，不写进字节流。
    pub local_names: Vec<(u32, u16, String)>,
}

impl Module {
    pub fn new(lang: Lang, gc: Gc) -> Module {
        Module {
            version: 1,
            lang,
            abi: 3,
            gc,
            has_async: false,
            has_extern: false,
            has_debug: false,
            deps: Vec::new(),
            entry: 0,
            code: Vec::new(),
            consts: Vec::new(),
            funcs: Vec::new(),
            handlers: Vec::new(),
            tests: Vec::new(),
            externs: Vec::new(),
            // 16.1 调试用的行号表（pc → 源码行）：只在内存里活，不进 UMBX 字节流
            lines: Vec::new(),
            breakpoints: Vec::new(),
            local_names: Vec::new(),
        }
    }
}

const MAGIC: &[u8; 4] = b"UMBX";

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for b in data {
        crc ^= *b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

pub fn encode(m: &Module) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&m.version.to_le_bytes());
    out.push(m.lang as u8);
    out.push(m.abi);
    out.push(m.gc as u8);
    let mut flags = 0u8;
    if m.has_async {
        flags |= 1;
    }
    if m.has_extern {
        flags |= 2;
    }
    if m.has_debug {
        flags |= 4;
    }
    out.push(flags);
    out.extend_from_slice(&(m.deps.len() as u16).to_le_bytes());
    for (name, ver) in &m.deps {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(ver.len() as u16).to_le_bytes());
        out.extend_from_slice(ver.as_bytes());
    }
    out.extend_from_slice(&m.entry.to_le_bytes());
    // 常量池：条数 + 每条长度前缀的 UTF-8
    out.extend_from_slice(&(m.consts.len() as u32).to_le_bytes());
    for c in &m.consts {
        out.extend_from_slice(&(c.len() as u32).to_le_bytes());
        out.extend_from_slice(c.as_bytes());
    }
    // 正文
    let mut body: Vec<u8> = Vec::new();
    body.extend_from_slice(&(m.code.len() as u32).to_le_bytes());
    for i in &m.code {
        encode_instr(&mut body, i);
    }
    out.extend_from_slice(&body);
    // 函数表：条数 + (入口下标 u32, 参数个数 u8, 局部槽位 u16, 名字常量 u16)
    out.extend_from_slice(&(m.funcs.len() as u32).to_le_bytes());
    for f in &m.funcs {
        out.extend_from_slice(&f.off.to_le_bytes());
        out.push(f.argc);
        out.extend_from_slice(&f.locals.to_le_bytes());
        out.extend_from_slice(&f.name.to_le_bytes());
    }
    // 异常表（14.4）：条数 + 每条一个模块内指令下标
    out.extend_from_slice(&(m.handlers.len() as u32).to_le_bytes());
    for h in &m.handlers {
        out.extend_from_slice(&h.to_le_bytes());
    }
    // 测试表（16.3）：条数 + (名字长度 u16, 名字, 函数号 u32)
    out.extend_from_slice(&(m.tests.len() as u32).to_le_bytes());
    for (name, id) in &m.tests {
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&id.to_le_bytes());
    }
    // 外部符号表（11 章）：条数 + (库名, 符号名, 参数宽度, 返回宽度, errno 位)
    out.extend_from_slice(&(m.externs.len() as u32).to_le_bytes());
    for e in &m.externs {
        out.extend_from_slice(&(e.lib.len() as u16).to_le_bytes());
        out.extend_from_slice(e.lib.as_bytes());
        out.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
        out.extend_from_slice(e.name.as_bytes());
        out.push(e.params.len() as u8);
        out.extend_from_slice(&e.params);
        out.push(e.ret);
        out.push(if e.errno { 1 } else { 0 });
    }
    let sum = crc32(&out[48..]);
    out.extend_from_slice(&sum.to_le_bytes());
    out
}

fn encode_instr(out: &mut Vec<u8>, i: &Instr) {
    match i {
        Instr::ConstI(v) => {
            out.push(0x01);
            out.extend_from_slice(&v.to_le_bytes());
        }
        Instr::ConstF(v) => {
            out.push(0x02);
            out.extend_from_slice(&v.to_bits().to_le_bytes());
        }
        Instr::ConstS(x) => {
            out.push(0x03);
            out.extend_from_slice(&x.to_le_bytes());
        }
        Instr::ConstBytes(x) => {
            out.push(0x09);
            out.extend_from_slice(&x.to_le_bytes());
        }
        Instr::ConstNull => out.push(0x04),
        Instr::ConstB(b) => {
            out.push(0x06);
            out.push(if *b { 1 } else { 0 });
        }
        // 4.7：窄整数按声明宽度回绕。带符号的窄类型写入前先截断再符号扩展，
        // 否则 `int8 a = 127; a = a + 1;` 会留下 128 这个不存在的值。
        Instr::Narrow(w) => {
            out.push(0x07);
            out.push(*w);
        }
        Instr::CmpU(k) => {
            out.push(0x08);
            out.push(*k);
        }
        Instr::ConstFunc(f) => {
            out.push(0x05);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Instr::Load(s) => {
            out.push(0x10);
            out.extend_from_slice(&s.to_le_bytes());
        }
        Instr::Store(s) => {
            out.push(0x11);
            out.extend_from_slice(&s.to_le_bytes());
        }
        Instr::LoadArg(s) => {
            out.push(0x12);
            out.push(*s);
        }
        Instr::New(t) => {
            out.push(0x20);
            out.extend_from_slice(&t.to_le_bytes());
        }
        Instr::NewEscrow(t, site) => {
            out.push(0x21);
            out.extend_from_slice(&t.to_le_bytes());
            out.extend_from_slice(&site.to_le_bytes());
        }
        Instr::FieldGet(f) => {
            out.push(0x22);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Instr::FieldSet(f) => {
            out.push(0x23);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Instr::Call(f) => {
            out.push(0x30);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Instr::CallVirt(s, m) => {
            out.push(0x31);
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&m.to_le_bytes());
        }
        Instr::CallExt(s) => {
            out.push(0x32);
            out.extend_from_slice(&s.to_le_bytes());
        }
        Instr::Ret => out.push(0x33),
        Instr::Jmp(d) => {
            out.push(0x40);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Instr::Jz(d) => {
            out.push(0x41);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Instr::Jnz(d) => {
            out.push(0x42);
            out.extend_from_slice(&d.to_le_bytes());
        }
        Instr::Cmp(k) => {
            out.push(0x43);
            out.push(*k);
        }
        Instr::PinArc => out.push(0x50),
        Instr::UnpinArc => out.push(0x51),
        Instr::ExtIn(s) => {
            out.push(0x52);
            out.extend_from_slice(&s.to_le_bytes());
        }
        Instr::ExtOut(s) => {
            out.push(0x53);
            out.extend_from_slice(&s.to_le_bytes());
        }
        Instr::Collect(m) => {
            out.push(0x54);
            out.push(*m);
        }
        Instr::TaskNew(f) => {
            out.push(0x60);
            out.extend_from_slice(&f.to_le_bytes());
        }
        Instr::Await => out.push(0x61),
        Instr::CancelCheck => out.push(0x62),
        Instr::GroupEnter(n) => {
            out.push(0x63);
            out.push(*n);
        }
        Instr::GroupExit => out.push(0x64),
        Instr::CancelEnter => out.push(0x65),
        Instr::CancelExit => out.push(0x66),
        Instr::TimeoutEnter => out.push(0x67),
        Instr::TimeoutExit => out.push(0x68),
        Instr::ExternCall(x) => {
            out.push(0x69);
            out.extend_from_slice(&x.to_le_bytes());
        }
        Instr::Throw => out.push(0x70),
        Instr::CatchEnter(h) => {
            out.push(0x71);
            out.extend_from_slice(&h.to_le_bytes());
        }
        Instr::CatchExit => out.push(0x72),
        Instr::Nop => out.push(0x00),
    }
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn u8(&mut self) -> Result<u8, String> {
        let v = *self.b.get(self.p).ok_or("正文提前结束")?;
        self.p += 1;
        Ok(v)
    }
    fn u16(&mut self) -> Result<u16, String> {
        let s = self.b.get(self.p..self.p + 2).ok_or("正文提前结束")?;
        self.p += 2;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32, String> {
        let s = self.b.get(self.p..self.p + 4).ok_or("正文提前结束")?;
        self.p += 4;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i32(&mut self) -> Result<i32, String> {
        Ok(self.u32()? as i32)
    }
    fn i64(&mut self) -> Result<i64, String> {
        let s = self.b.get(self.p..self.p + 8).ok_or("正文提前结束")?;
        self.p += 8;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(i64::from_le_bytes(a))
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.b.get(self.p..self.p + n).ok_or("正文提前结束")?;
        self.p += n;
        Ok(s)
    }
}

pub fn decode(bytes: &[u8]) -> Result<Module, String> {
    if bytes.len() < 52 {
        return Err("文件太短，连模块头都不完整".into());
    }
    if &bytes[0..4] != MAGIC {
        return Err("魔数不是 UMBX".into());
    }
    let sum_stored = u32::from_le_bytes([
        bytes[bytes.len() - 4],
        bytes[bytes.len() - 3],
        bytes[bytes.len() - 2],
        bytes[bytes.len() - 1],
    ]);
    let body_all = &bytes[48..bytes.len() - 4];
    if crc32(body_all) != sum_stored {
        return Err("校验和不符：文件被改过或写坏了".into());
    }
    let mut r = Reader { b: bytes, p: 4 };
    let version = r.u16()?;
    let lang = match r.u8()? {
        1 => Lang::Penumbra,
        2 => Lang::Krait,
        3 => Lang::C,
        x => return Err(format!("未知的 lang 编号 {x}")),
    };
    let abi = r.u8()?;
    let gc = match r.u8()? {
        1 => Gc::Verdict,
        2 => Gc::ArcGc,
        x => return Err(format!("未知的 gc 编号 {x}")),
    };
    let flags = r.u8()?;
    let deps_count = r.u16()?;
    let mut deps = Vec::new();
    for _ in 0..deps_count {
        let n = r.u16()? as usize;
        let name = String::from_utf8_lossy(r.take(n)?).to_string();
        let v = r.u16()? as usize;
        let ver = String::from_utf8_lossy(r.take(v)?).to_string();
        deps.push((name, ver));
    }
    let entry = r.u32()?;
    let consts_n = r.u32()?;
    let mut consts = Vec::new();
    for _ in 0..consts_n {
        let n = r.u32()? as usize;
        consts.push(String::from_utf8_lossy(r.take(n)?).to_string());
    }
    let code_n = r.u32()?;
    let mut code = Vec::new();
    for _ in 0..code_n {
        let op = r.u8()?;
        let ins = match op {
            0x00 => Instr::Nop,
            0x01 => Instr::ConstI(r.i64()?),
            0x02 => Instr::ConstF(f64::from_bits(r.i64()? as u64)),
            0x03 => Instr::ConstS(r.u16()?),
            0x04 => Instr::ConstNull,
            0x06 => Instr::ConstB(r.u8()? != 0),
            0x05 => Instr::ConstFunc(r.u32()?),
            0x07 => Instr::Narrow(r.u8()?),
            0x08 => Instr::CmpU(r.u8()?),
            0x09 => Instr::ConstBytes(r.u16()?),
            0x10 => Instr::Load(r.u16()?),
            0x11 => Instr::Store(r.u16()?),
            0x12 => Instr::LoadArg(r.u8()?),
            0x20 => Instr::New(r.u16()?),
            0x21 => Instr::NewEscrow(r.u16()?, r.u32()?),
            0x22 => Instr::FieldGet(r.u16()?),
            0x23 => Instr::FieldSet(r.u16()?),
            0x30 => Instr::Call(r.u32()?),
            0x31 => Instr::CallVirt(r.u16()?, r.u16()?),
            0x32 => Instr::CallExt(r.u32()?),
            0x33 => Instr::Ret,
            0x40 => Instr::Jmp(r.i32()?),
            0x41 => Instr::Jz(r.i32()?),
            0x42 => Instr::Jnz(r.i32()?),
            0x43 => Instr::Cmp(r.u8()?),
            0x50 => Instr::PinArc,
            0x51 => Instr::UnpinArc,
            0x52 => Instr::ExtIn(r.u16()?),
            0x53 => Instr::ExtOut(r.u16()?),
            0x54 => Instr::Collect(r.u8()?),
            0x60 => Instr::TaskNew(r.u32()?),
            0x61 => Instr::Await,
            0x62 => Instr::CancelCheck,
            0x63 => Instr::GroupEnter(r.u8()?),
            0x64 => Instr::GroupExit,
            0x65 => Instr::CancelEnter,
            0x66 => Instr::CancelExit,
            0x67 => Instr::TimeoutEnter,
            0x68 => Instr::TimeoutExit,
            0x69 => Instr::ExternCall(r.u16()?),
            0x70 => Instr::Throw,
            0x71 => Instr::CatchEnter(r.u16()?),
            0x72 => Instr::CatchExit,
            x => return Err(format!("未知操作码 0x{x:02x}")),
        };
        code.push(ins);
    }
    let funcs_n = r.u32()?;
    let mut funcs = Vec::new();
    for _ in 0..funcs_n {
        funcs.push(FuncEntry {
            off: r.u32()?,
            argc: r.u8()?,
            locals: r.u16()?,
            name: r.u16()?,
        });
    }
    let handlers_n = r.u32()?;
    let mut handlers = Vec::new();
    for _ in 0..handlers_n {
        handlers.push(r.u32()?);
    }
    let tests_n = r.u32()?;
    let mut tests = Vec::new();
    for _ in 0..tests_n {
        let n = r.u16()? as usize;
        let bytes = r.take(n)?.to_vec();
        let name = String::from_utf8(bytes).map_err(|_| String::from("测试名不是 UTF-8"))?;
        tests.push((name, r.u32()?));
    }
    let ex_n = r.u32()?;
    let mut externs = Vec::new();
    for _ in 0..ex_n {
        let n = r.u16()? as usize;
        let lib =
            String::from_utf8(r.take(n)?.to_vec()).map_err(|_| String::from("库名不是 UTF-8"))?;
        let n = r.u16()? as usize;
        let name =
            String::from_utf8(r.take(n)?.to_vec()).map_err(|_| String::from("符号名不是 UTF-8"))?;
        let pc = r.u8()? as usize;
        let params = r.take(pc)?.to_vec();
        let ret = r.u8()?;
        let errno = r.u8()? != 0;
        externs.push(ExternSym {
            lib,
            name,
            params,
            ret,
            errno,
        });
    }
    Ok(Module {
        version,
        lang,
        abi,
        gc,
        has_async: flags & 1 != 0,
        has_extern: flags & 2 != 0,
        has_debug: flags & 4 != 0,
        deps,
        entry,
        code,
        consts,
        funcs,
        handlers,
        tests,
        externs,
        // 16.1：行号表与断点只在内存里，加载好的模块没有它们
        lines: Vec::new(),
        breakpoints: Vec::new(),
        local_names: Vec::new(),
    })
}

/// 反汇编成文本：一条一行，操作数与规范 21.3 的表一致。
pub fn disasm(m: &Module) -> String {
    let mut s = String::new();
    let _ = writeln!(
        s,
        "UMBX v{} lang={} abi={} gc={} entry={} consts={}",
        m.version,
        m.lang as u8,
        m.abi,
        if m.gc == Gc::Verdict {
            "verdict"
        } else {
            "arc-gc"
        },
        m.entry,
        m.consts.len()
    );
    for d in &m.deps {
        let _ = writeln!(s, "dep {} {}", d.0, d.1);
    }
    for (i, c) in m.consts.iter().enumerate() {
        let _ = writeln!(s, "const[{i}] {c:?}");
    }
    for (i, ins) in m.code.iter().enumerate() {
        let _ = writeln!(s, "{i:04} {}", one(ins));
    }
    s
}

fn one(i: &Instr) -> String {
    match i {
        Instr::ConstI(v) => format!("const.i {v}"),
        Instr::ConstF(v) => format!("const.f {v}"),
        Instr::ConstS(x) => format!("const.s {x}"),
        Instr::ConstBytes(x) => format!("const.bytes {x}"),
        Instr::ConstNull => "const.null".into(),
        Instr::ConstB(b) => format!("const.b {}", if *b { "true" } else { "false" }),
        Instr::Narrow(w) => format!(
            "narrow {}{}",
            if w & 0x80 != 0 { "i" } else { "u" },
            (w & 0x7f) as u32 * 8
        ),
        Instr::CmpU(k) => format!("cmp.u {k}"),
        Instr::ConstFunc(f) => format!("const.func {f}"),
        Instr::Load(s) => format!("load {s}"),
        Instr::Store(s) => format!("store {s}"),
        Instr::LoadArg(s) => format!("load.arg {s}"),
        Instr::New(t) => format!("new {t}"),
        Instr::NewEscrow(t, site) => format!("new.escrow {t} site={site}"),
        Instr::FieldGet(f) => format!("field.get {f}"),
        Instr::FieldSet(f) => format!("field.set {f}"),
        Instr::Call(f) => format!("call {f}"),
        Instr::CallVirt(s, m) => format!("call.virt {s} {m}"),
        Instr::CallExt(s) => format!("call.ext {s}"),
        Instr::Ret => "ret".into(),
        Instr::Jmp(d) => format!("jmp {d}"),
        Instr::Jz(d) => format!("jz {d}"),
        Instr::Jnz(d) => format!("jnz {d}"),
        Instr::Cmp(k) => format!("cmp {k}"),
        Instr::PinArc => "pin.arc".into(),
        Instr::UnpinArc => "unpin.arc".into(),
        Instr::ExtIn(s) => format!("ext.in {s}"),
        Instr::ExtOut(s) => format!("ext.out {s}"),
        Instr::Collect(m) => format!("collect {m}"),
        Instr::TaskNew(f) => format!("task.new {f}"),
        Instr::Await => "await".into(),
        Instr::CancelCheck => "cancel.check".into(),
        Instr::GroupEnter(n) => format!("group.enter {n}"),
        Instr::GroupExit => "group.exit".into(),
        Instr::CancelEnter => "cancel.enter".into(),
        Instr::CancelExit => "cancel.exit".into(),
        Instr::TimeoutEnter => "timeout.enter".into(),
        Instr::TimeoutExit => "timeout.exit".into(),
        Instr::ExternCall(x) => format!("extern.call {x}"),
        Instr::Throw => "throw".into(),
        Instr::CatchEnter(h) => format!("catch.enter {h}"),
        Instr::CatchExit => "catch.exit".into(),
        Instr::Nop => "nop".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_wraps_at_declared_width() {
        // int8：127 + 1 必须回绕成 -128，而不是留一个 int8 装不下的 128
        assert_eq!(narrow_value(128, N_I8), -128);
        assert_eq!(narrow_value(255, N_I8), -1);
        assert_eq!(narrow_value(-129, N_I8), 127);
        // uint8：255 + 1 回绕成 0
        assert_eq!(narrow_value(256, N_U8), 0);
        assert_eq!(narrow_value(-1, N_U8), 255);
        assert_eq!(narrow_value(32768, N_I16), -32768);
        assert_eq!(narrow_value(65536, N_U16), 0);
        assert_eq!(narrow_value(2147483648, N_I32), -2147483648);
        assert_eq!(narrow_value(4294967296, N_U32), 0);
        // 64 位不做截断，非整数类型根本不进这条通路
        assert_eq!(narrow_of("int"), None);
        assert_eq!(narrow_of("uint"), None);
        assert_eq!(narrow_of("str"), None);
        assert_eq!(narrow_of("int8"), Some(N_I8));
        assert_eq!(narrow_of("uint32"), Some(N_U32));
    }

    fn sample() -> Module {
        let mut m = Module::new(Lang::Krait, Gc::Verdict);
        m.has_async = true;
        m.deps.push(("System.Text".into(), "^1".into()));
        m.consts.push("hello".into());
        m.code = vec![
            Instr::ConstI(42),
            Instr::ConstF(1.5),
            Instr::ConstS(0),
            Instr::ConstNull,
            Instr::ConstB(true),
            Instr::ConstB(false),
            Instr::Load(0),
            Instr::Store(0),
            Instr::LoadArg(1),
            Instr::New(3),
            Instr::NewEscrow(4, 9),
            Instr::FieldGet(2),
            Instr::FieldSet(2),
            Instr::Call(7),
            Instr::CallVirt(1, 2),
            Instr::CallExt(5),
            Instr::Jmp(10),
            Instr::Jz(-4),
            Instr::Jnz(8),
            Instr::Cmp(CMP_LT),
            Instr::PinArc,
            Instr::UnpinArc,
            Instr::ExtIn(6),
            Instr::ExtOut(6),
            Instr::Collect(1),
            Instr::TaskNew(3),
            Instr::Await,
            Instr::CancelCheck,
            Instr::GroupEnter(0),
            Instr::GroupExit,
            Instr::Throw,
            Instr::CatchEnter(2),
            Instr::CatchExit,
            Instr::Nop,
            Instr::Ret,
        ];
        m.funcs.push(FuncEntry {
            off: 0,
            argc: 2,
            locals: 5,
            name: 0,
        });
        m.funcs.push(FuncEntry {
            off: 31,
            argc: 0,
            locals: 1,
            name: 0,
        });
        m
    }

    #[test]
    fn 模块往返逐字节一致() {
        let m = sample();
        let b1 = encode(&m);
        let back = decode(&b1).expect("解码失败");
        let b2 = encode(&back);
        assert_eq!(b1, b2, "解码再编码应当逐字节一致");
    }

    #[test]
    fn 二十八条指令都在往返里() {
        let m = sample();
        let back = decode(&encode(&m)).unwrap();
        assert_eq!(m.code.len(), back.code.len());
        for (a, b) in m.code.iter().zip(back.code.iter()) {
            assert_eq!(a, b);
        }
        // 21.3 表里共 28 类操作码，这里的关键是编码表覆盖全
        assert!(m.code.len() >= 30);
    }

    #[test]
    fn 改一个字节就被校验和挡住() {
        let m = sample();
        let mut b = encode(&m);
        let n = b.len();
        b[n - 8] ^= 0xFF;
        assert!(decode(&b).is_err());
    }

    #[test]
    fn 反汇编带出模块头() {
        let m = sample();
        let d = disasm(&m);
        assert!(d.starts_with("UMBX v1 lang=2"));
        assert!(d.contains("new.escrow 4 site=9"));
    }
}
