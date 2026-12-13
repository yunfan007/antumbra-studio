//! 链接产物格式：`.pnbo`（单模块字节码）与 `.pnbx`（链接后整图）。
//!
//! 容器是自定义的紧凑二进制：没有第三方序列化依赖，字段顺序固定，
//! 任何一个损坏都会在读取时给出明确错误而不是 UB。

use crate::bytecode::{decode, encode, Instr, ProjInfo, TypeInfo};
use crate::codegen::{FuncCode, ModuleCode};
use crate::sema::World;
use crate::vm::Image;

/// 单模块产物（`.pnbo`）的魔数：调试与教学用，一个模块一份。
pub const PNBO_MAGIC: &[u8; 4] = b"PNBO";
/// 整图产物（`.pnbx`）的魔数：可执行文件里嵌的就是它。
pub const PNBX_MAGIC: &[u8; 4] = b"PNBX";
/// 字节码图格式版本。与元数据版本（`reflect::META_VERSION`）分开演进。
pub const FORMAT_VERSION: u32 = 11;

struct W {
    b: Vec<u8>,
    /// 字符串表密钥。0 = 明文；非 0 时 `str`/`wstr` 的载荷逐字节异或（`bits` 混淆的
    /// 重档用）。字节码 `bytes` 永不参与异或——它有自己的编码，改了就解不开。
    key: u32,
}

/// 载荷的第 i 个字节用密钥的哪个字节去异或。
fn mask_of(key: u32, i: usize) -> u8 {
    (key >> ((i % 4) * 8)) as u8
}

impl W {
    fn new() -> W {
        W { b: Vec::new(), key: 0 }
    }
    fn u8(&mut self, v: u8) {
        self.b.push(v);
    }
    fn u32(&mut self, v: u32) {
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    /// 原始字节（长度 + 原样）。字节码、类型表这类结构数据走这里。
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.b.extend_from_slice(v);
    }
    /// 字符串载荷（长度 + 可能编码过的字节）。
    fn payload(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        for (i, b) in v.iter().enumerate() {
            let x = if self.key == 0 { *b } else { b ^ mask_of(self.key, i) };
            self.b.push(x);
        }
    }
    fn str(&mut self, s: &str) {
        self.payload(s.as_bytes());
    }
    fn wstr(&mut self, s: &[u16]) {
        let mut raw = Vec::with_capacity(s.len() * 2);
        for c in s {
            raw.extend_from_slice(&c.to_le_bytes());
        }
        self.payload(&raw);
    }
}

struct R<'a> {
    b: &'a [u8],
    p: usize,
    key: u32,
}

impl<'a> R<'a> {
    fn new(b: &'a [u8]) -> R<'a> {
        R { b, p: 0, key: 0 }
    }
    fn need(&self, n: usize, what: &str) -> Result<(), String> {
        if self.p + n > self.b.len() {
            return Err(format!("产物被截断：读取 {what} 时越界"));
        }
        Ok(())
    }
    fn u8(&mut self) -> Result<u8, String> {
        self.need(1, "u8")?;
        let v = self.b[self.p];
        self.p += 1;
        Ok(v)
    }
    fn u32(&mut self) -> Result<u32, String> {
        self.need(4, "u32")?;
        let mut a = [0u8; 4];
        a.copy_from_slice(&self.b[self.p..self.p + 4]);
        self.p += 4;
        Ok(u32::from_le_bytes(a))
    }
    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let n = self.u32()? as usize;
        self.need(n, "bytes")?;
        let v = self.b[self.p..self.p + n].to_vec();
        self.p += n;
        Ok(v)
    }
    /// 字符串载荷：长度 + 可能编码过的字节。密钥来自图头（重档混淆才非 0）。
    fn payload(&mut self) -> Result<Vec<u8>, String> {
        let n = self.u32()? as usize;
        self.need(n, "string")?;
        let mut v = Vec::with_capacity(n);
        for i in 0..n {
            let b = self.b[self.p + i];
            v.push(if self.key == 0 { b } else { b ^ mask_of(self.key, i) });
        }
        self.p += n;
        Ok(v)
    }
    fn str(&mut self) -> Result<String, String> {
        let b = self.payload()?;
        String::from_utf8(b).map_err(|_| "产物里的字符串不是 UTF-8".to_string())
    }
    fn wstr(&mut self) -> Result<Vec<u16>, String> {
        let raw = self.payload()?;
        if raw.len() % 2 != 0 {
            return Err("产物里的宽字符串长度不是偶数".into());
        }
        let mut out = Vec::with_capacity(raw.len() / 2);
        for c in raw.chunks_exact(2) {
            out.push(u16::from_le_bytes([c[0], c[1]]));
        }
        Ok(out)
    }
}

fn magic_ok(b: &[u8], m: &[u8; 4]) -> bool {
    b.len() >= 4 && &b[0..4] == m
}

/// 每模块的 `.pnbo`：只含本模块函数的字节码与常量池。
pub fn write_pnbo(code: &ModuleCode) -> Vec<u8> {
    let mut w = W::new();
    w.b.extend_from_slice(PNBO_MAGIC);
    w.u32(1);
    w.str(&code.module);
    w.u32(code.funcs.len() as u32);
    for f in &code.funcs {
        w.u32(f.index);
        w.str(&f.name);
        w.u32(f.locals);
        w.bytes(&encode(&f.code));
    }
    w.u32(code.wstrs.len() as u32);
    for s in &code.wstrs {
        w.wstr(s);
    }
    w.u32(code.strs.len() as u32);
    for s in &code.strs {
        w.str(s);
    }
    w.b
}

/// 读出来的单模块产物：模块名 + 函数表（索引、名字、行数、指令）。
pub struct PnboModule {
    pub module: String,
    pub funcs: Vec<(u32, String, u32, Vec<Instr>)>,
    pub wstrs: Vec<Vec<u16>>,
    pub strs: Vec<String>,
}

/// 读 `.pnbo`。魔数与版本都要对上，否则报“产物不匹配”。
pub fn read_pnbo(b: &[u8]) -> Result<PnboModule, String> {
    if !magic_ok(b, PNBO_MAGIC) {
        return Err("不是 PNBO 产物（魔数不匹配）".into());
    }
    let mut r = R::new(b);
    r.p = 4;
    let ver = r.u32()?;
    if ver != 1 {
        return Err(format!("不支持的 PNBO 版本 {ver}"));
    }
    let module = r.str()?;
    let n = r.u32()? as usize;
    if n > 100_000 {
        return Err("函数个数异常".into());
    }
    let mut funcs = Vec::new();
    for _ in 0..n {
        let index = r.u32()?;
        let name = r.str()?;
        let locals = r.u32()?;
        let code_bytes = r.bytes()?;
        let code =
            decode(&code_bytes).map_err(|e| format!("{} 的字节码无法解码：{}", name, e.0))?;
        funcs.push((index, name, locals, code));
    }
    let nw = r.u32()? as usize;
    let mut wstrs = Vec::new();
    for _ in 0..nw {
        wstrs.push(r.wstr()?);
    }
    let ns = r.u32()? as usize;
    let mut strs = Vec::new();
    for _ in 0..ns {
        strs.push(r.str()?);
    }
    Ok(PnboModule {
        module,
        funcs,
        wstrs,
        strs,
    })
}

/// 整图：把所有模块的函数放到 World 的索引空间里，形成可直接执行的映像。
/// 常量池在这里从“每模块下标”重写成“整图下标”。
pub fn assemble(w: &World, codes: Vec<ModuleCode>, entry: u32) -> Image {
    let mut codes = codes;
    // 类库中间码在这里并入整图；顺序只影响调试输出，函数下标已按链接映射固定。
    codes.extend(crate::library::emit(&w.libs));
    let mut funcs: Vec<FuncCode> = w
        .fns
        .iter()
        .map(|f| FuncCode {
            index: u32::MAX,
            name: f.short.clone(),
            module: f.module.clone(),
            locals: f.locals,
            ret: f.ret.clone(),
            code: vec![Instr::ConstUnit, Instr::Ret],
        })
        .collect();
    let mut wstrs: Vec<Vec<u16>> = Vec::new();
    let mut strs: Vec<String> = Vec::new();
    for c in codes {
        for mut f in c.funcs {
            for ins in f.code.iter_mut() {
                if let Instr::ConstWStr(i) = ins {
                    let s = c.wstrs.get(*i as usize).cloned().unwrap_or_default();
                    let idx = match wstrs.iter().position(|x| x == &s) {
                        Some(p) => p,
                        None => {
                            wstrs.push(s);
                            wstrs.len() - 1
                        }
                    };
                    *i = idx as u32;
                }
                if let Instr::ConstStr(i) = ins {
                    let s = c.strs.get(*i as usize).cloned().unwrap_or_default();
                    let idx = match strs.iter().position(|x| x == &s) {
                        Some(p) => p,
                        None => {
                            strs.push(s);
                            strs.len() - 1
                        }
                    };
                    *i = idx as u32;
                }
            }
            let slot = f.index as usize;
            if std::env::var("PNB_DEBUG_CODES").is_ok() {
                println!("asm {} -> slot {slot} (module {})", f.name, f.module);
            }
            if slot < funcs.len() {
                funcs[slot] = f;
            }
        }
    }
    Image {
        modules: w.modules.iter().map(|m| m.name.clone()).collect(),
        types: crate::codegen::type_infos(w),
        funcs: {
            if std::env::var("PNB_DEBUG_CODES").is_ok() {
                for (i, f) in funcs.iter().enumerate().take(6) {
                    println!("slot #{i} {} (module {})", f.name, f.module);
                }
            }
            funcs
        },
        projs: crate::codegen::proj_infos(w),
        wstrs,
        strs,
        entry,
    }
}

/// 把整图写成 `.pnbx`（无键）。`write_pnbx_keyed` 是带校验键的实现。
pub fn write_pnbx(img: &Image) -> Vec<u8> {
    write_pnbx_keyed(img, 0)
}

/// 写整图，`key` 非 0 时所有字符串载荷逐字节异或（重档混淆）。
/// 版本跟着升到 10；比 10 旧的读者会明确报"不支持的版本"而不是读出乱码。
pub fn write_pnbx_keyed(img: &Image, key: u32) -> Vec<u8> {
    let mut w = W::new();
    w.key = key;
    w.b.extend_from_slice(PNBX_MAGIC);
    w.u32(FORMAT_VERSION);
    w.u32(key);
    w.u32(img.entry);
    w.u32(img.modules.len() as u32);
    for m in &img.modules {
        w.str(m);
    }
    w.u32(img.types.len() as u32);
    for t in &img.types {
        w.str(&t.name);
        w.u32(t.size);
        w.u32(t.align);
        w.u8(if t.is_enum { 1 } else { 0 });
        w.u32(t.fields);
        w.u32(t.variants);
        w.u32(t.deinit);
        w.u8(if t.linear { 1 } else { 0 });
        w.u8(if t.external_cycle { 1 } else { 0 });
        w.u8(if t.may_cycle { 1 } else { 0 });
        w.u8(t.flags);
        w.u32(t.field_names.len() as u32);
        for name in &t.field_names {
            w.str(name);
        }
        w.u32(t.field_types.len() as u32);
        for ty in &t.field_types {
            w.str(ty);
        }
    }
    w.u32(img.funcs.len() as u32);
    for f in &img.funcs {
        w.str(&f.name);
        w.str(&f.module);
        w.u32(f.locals);
        w.bytes(&encode(&f.code));
    }
    w.u32(img.projs.len() as u32);
    for p in &img.projs {
        w.str(&p.name);
        w.str(&p.abi);
        w.str(&p.module);
        w.u8(p.ret_kind);
        w.u32(p.conv.len() as u32);
        for c in &p.conv {
            w.str(c);
        }
        w.str(&p.ret_conv);
    }
    w.u32(img.wstrs.len() as u32);
    for s in &img.wstrs {
        w.wstr(s);
    }
    w.u32(img.strs.len() as u32);
    for s in &img.strs {
        w.str(s);
    }
    w.b
}

/// 读 `.pnbx`：魔数 → 版本 → 各段，最后交给 `vm::Image` 使用。
pub fn read_pnbx(b: &[u8]) -> Result<Image, String> {
    if !magic_ok(b, PNBX_MAGIC) {
        return Err("不是 PNBX 产物（魔数不匹配）".into());
    }
    let mut r = R::new(b);
    r.p = 4;
    let ver = r.u32()?;
    if !(1..=FORMAT_VERSION).contains(&ver) {
        return Err(format!("不支持的 PNBX 版本 {ver}"));
    }
    if ver >= 10 {
        r.key = r.u32()?;
    }
    let entry = r.u32()?;
    // 每个数组元素至少占 1 字节；用剩余长度兜住伪造的巨大计数，
    // 避免 `with_capacity` 先按 4G 元素分配而直接 OOM。
    let cap = |n: usize| -> Result<usize, String> {
        if n > b.len() {
            Err("PNBX 数组长度超过文件大小".into())
        } else {
            Ok(n)
        }
    };
    let nm = cap(r.u32()? as usize)?;
    let mut modules = Vec::new();
    for _ in 0..nm {
        modules.push(r.str()?);
    }
    let nt = cap(r.u32()? as usize)?;
    let mut types = Vec::new();
    for _ in 0..nt {
        let name = r.str()?;
        let size = r.u32()?;
        let align = r.u32()?;
        let is_enum = r.u8()? == 1;
        let fields = r.u32()?;
        let variants = r.u32()?;
        let deinit = if ver >= 2 { r.u32()? } else { u32::MAX };
        let linear = if ver >= 5 { r.u8()? == 1 } else { false };
        let external_cycle = if ver >= 6 { r.u8()? == 1 } else { false };
        // 旧图没有编译期环标记；保守地保留运行时环核。
        let may_cycle = if ver >= 7 { r.u8()? == 1 } else { true };
        let flags = if ver >= 8 {
            r.u8()?
        } else {
            let mut f = if linear {
                crate::bytecode::VF_LINEAR
            } else {
                0
            };
            f |= if may_cycle {
                crate::bytecode::VF_CYCLE
            } else {
                crate::bytecode::VF_ACYC
            };
            if external_cycle {
                f |= crate::bytecode::VF_EXTERNAL;
            }
            f
        };
        let field_names = if ver >= 9 {
            let n = cap(r.u32()? as usize)?;
            let mut names = Vec::with_capacity(n);
            for _ in 0..n {
                names.push(r.str()?);
            }
            names
        } else {
            Vec::new()
        };
        // v11 起带字段类型：反射与序列化器要在运行期知道"这个名字是什么类型"。
        let field_types = if ver >= 11 {
            let n = cap(r.u32()? as usize)?;
            let mut tys = Vec::with_capacity(n);
            for _ in 0..n {
                tys.push(r.str()?);
            }
            tys
        } else {
            Vec::new()
        };
        types.push(TypeInfo {
            name,
            size,
            align,
            is_enum,
            fields,
            variants,
            field_names,
            field_types,
            deinit,
            linear,
            external_cycle,
            may_cycle,
            flags,
        });
    }
    let nf = cap(r.u32()? as usize)?;
    let mut funcs = Vec::new();
    for _ in 0..nf {
        let name = r.str()?;
        let module = r.str()?;
        let locals = r.u32()?;
        let bytes = r.bytes()?;
        let code = decode(&bytes).map_err(|e| format!("函数 {name} 的字节码无法解码：{}", e.0))?;
        funcs.push(FuncCode {
            index: 0,
            name,
            module,
            locals,
            ret: crate::ty::Ty::Unit,
            code,
        });
    }
    let np = cap(r.u32()? as usize)?;
    let mut projs = Vec::new();
    for _ in 0..np {
        let name = r.str()?;
        let abi = r.str()?;
        let module = r.str()?;
        let ret_kind = r.u8()?;
        let mut conv = Vec::new();
        let mut ret_conv = String::new();
        if ver >= 4 {
            let nc = r.u32()? as usize;
            for _ in 0..nc {
                conv.push(r.str()?);
            }
            ret_conv = r.str()?;
        }
        projs.push(ProjInfo {
            name,
            abi,
            module,
            ret_kind,
            conv,
            ret_conv,
        });
    }
    let nw = cap(r.u32()? as usize)?;
    let mut wstrs = Vec::new();
    for _ in 0..nw {
        wstrs.push(r.wstr()?);
    }
    let ns = cap(r.u32()? as usize)?;
    let mut strs = Vec::new();
    for _ in 0..ns {
        strs.push(r.str()?);
    }
    Ok(Image {
        modules,
        types,
        funcs,
        projs,
        wstrs,
        strs,
        entry,
    })
}
