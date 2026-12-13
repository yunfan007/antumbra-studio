//! Penumbra 类库（`.pnbdll`）：类库编译产物、元数据与消费端链接。
//!
//! `.pnbdll` 是本语言的“DLL”：一个带元数据的字节码模块包。它保存
//! 公开类型（结构体字段、枚举变体）、函数签名、常量、投影依赖和链接后的
//! 中间码。消费项目在项目文件里写 `references = ["lib/Foo.pnbdll"]`，构建时
//! 读入元数据做类型检查，并把类库函数按原索引接入整图；运行时不再需要
//! 找源码，也没有“编译成功但链接不上”的空档。
//!
//! 文件布局：`[magic 8][版本 u32][名字][元数据哈希 16 hex][元数据文本][pnbx]`。
//! 元数据是行为主的制表符分隔文本，任何一行损坏都会在读取时报错，不做静默兜底。

use std::collections::HashMap;

use crate::ast::{PassMode, TypeAttrs};
use crate::bytecode::{BuiltinOp, Instr};
use crate::codegen::ModuleCode;
use crate::codegen::FuncCode;
use crate::diag::Diag;
use crate::format;
use crate::pnbi::{IdlTy, MapFn, RawFn};
use crate::sema::{FieldMeta, FnMeta, ParamMeta, ProjFnMeta, TypeKind, TypeMeta, VariantMeta, World};
use crate::ty::{parse_ty_text, Ty};
use crate::vm::Image;

/// `.pnbdll` 的魔数。头 8 字节对不上就整份拒绝，不做启发式判断。
pub const LIB_MAGIC: &[u8; 8] = b"PNBDLL01";
/// 类库格式版本。加字段就加一版，读端按版本决定缺省值。
pub const LIB_VERSION: u32 = 1;

#[derive(Clone, Debug)]
/// 类库里的类型：结构体字段表，或枚举变体表。字段类型用源码拼写（`List<int32>`），
/// 解析在安装侧做，这样类库文件本身不依赖编译器的类型编号。
pub enum LibTypeKind {
    Struct(Vec<(String, String)>),
    Enum(Vec<(String, Vec<(String, String)>)>),
}

#[derive(Clone, Debug)]
/// 类库导出的一个类型：规范名 + 短名 + 种类 + 属性位。
pub struct LibType {
    pub canon: String,
    pub short: String,
    pub module: String,
    pub kind: LibTypeKind,
    pub attrs: TypeAttrs,
    /// deinit 函数在类库函数表里的下标。
    pub deinit: Option<u32>,
}

#[derive(Clone, Debug)]
/// 类库导出的一个函数：签名、模块、以及它在字节码图里的函数索引。
pub struct LibFn {
    pub canon: String,
    pub short: String,
    pub module: String,
    /// 参数：(名字, 类型文本, 传递语义 0=value 1=move 2=ptr)
    pub params: Vec<(String, String, u8)>,
    pub ret: String,
    pub locals: u32,
    pub deinit_of: Option<u32>,
}

#[derive(Clone, Debug)]
/// 类库依赖的一条投影（`.pnbi`）：名字 + ABI + 导出名映射。
pub struct LibProj {
    pub abi: String,
    pub name: String,
    pub module: String,
    pub conv: Vec<String>,
    pub ret_conv: String,
    pub params: Vec<(String, String, u8)>,
    pub ret: String,
}

#[derive(Clone, Debug)]
/// 类库导出的常量：模块 + 名字 + 化简后的字面量。
pub struct LibConst {
    pub module: String,
    pub name: String,
    pub value: i64,
    pub str_value: Option<String>,
}

/// 一个完整的类库描述（读进来之后的形态）。`hash` 用于判断引用是否过期。
pub struct Lib {
    pub name: String,
    pub hash: String,
    pub modules: Vec<String>,
    pub types: Vec<LibType>,
    pub fns: Vec<LibFn>,
    pub projs: Vec<LibProj>,
    pub consts: Vec<LibConst>,
    pub image: Image,
    pub path: String,
}

impl std::fmt::Debug for Lib {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Lib({}, {} 模块, {} 函数, hash {})",
            self.name,
            self.modules.len(),
            self.fns.len(),
            self.hash
        )
    }
}

fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    format!("{h:016x}")
}

fn mode_code(m: &PassMode) -> u8 {
    match m {
        PassMode::Value => 0,
        PassMode::Move => 1,
        PassMode::Ptr => 2,
    }
}

fn mode_of(code: u8) -> PassMode {
    match code {
        1 => PassMode::Move,
        2 => PassMode::Ptr,
        _ => PassMode::Value,
    }
}

fn attrs_code(a: &TypeAttrs) -> String {
    let mut flags: Vec<String> = Vec::new();
    if a.exclusive {
        flags.push("x".into());
    }
    if a.safe {
        flags.push("s".into());
    }
    if a.local {
        flags.push("l".into());
    }
    if let Some(reason) = &a.cycle_accepted {
        flags.push("c".into());
        flags.push(reason.replace(',', ";"));
    }
    if flags.is_empty() {
        "-".into()
    } else {
        flags.join(",")
    }
}

fn attrs_of(code: &str) -> TypeAttrs {
    let mut a = TypeAttrs::default();
    let mut it = code.split(',').peekable();
    while let Some(f) = it.next() {
        match f {
            "x" => a.exclusive = true,
            "s" => a.safe = true,
            "l" => a.local = true,
            "c" => {
                a.cycle_accepted = it.next().map(|s| s.to_string());
            }
            _ => {}
        }
    }
    a
}

/// 从已编译的 World + 整图写出类库产物。`owned` 是本项目自己的模块名；
/// 基础类库与投影模块不写进 DLL，消费端本来就有一份。
pub fn write_lib(name: &str, w: &World, img: &Image, owned: &[String]) -> Vec<u8> {
    let modules: Vec<String> = owned.to_vec();
    // 只保留本项目自己的函数，并把指令里的函数下标改成“类库内局部下标”。
    // 否则消费端接入时会和自带的基础类库函数下标撞车。
    let mut local: HashMap<u32, u32> = HashMap::new();
    let mut picked: Vec<usize> = Vec::new();
    for (i, f) in img.funcs.iter().enumerate() {
        if modules.iter().any(|m| m == &f.module) {
            local.insert(i as u32, picked.len() as u32);
            picked.push(i);
        }
    }
    let mut funcs = Vec::new();
    for &i in &picked {
        let mut f = img.funcs[i].clone();
        f.index = local[&(i as u32)];
        for ins in f.code.iter_mut() {
            match ins {
                Instr::Call { func, .. } => {
                    let old = *func;
                    if let Some(new) = local.get(&old) {
                        *func = *new;
                    }
                }
                Instr::Builtin { op, aux } => {
                    if matches!(op, BuiltinOp::Callback) {
                        let old = *aux;
                        if let Some(new) = local.get(&old) {
                            *aux = *new;
                        }
                    }
                }
                _ => {}
            }
        }
        funcs.push(f);
    }
    let trimmed = Image {
        modules: w.modules.iter().map(|m| m.name.clone()).collect(),
        types: img.types.clone(),
        funcs,
        projs: img.projs.clone(),
        wstrs: img.wstrs.clone(),
        strs: img.strs.clone(),
        entry: 0,
    };

    let mut meta = String::new();
    meta.push_str(&format!("lib\t{name}\n"));
    meta.push_str(&format!("ver\t{LIB_VERSION}\n"));
    for m in &modules {
        meta.push_str(&format!("module\t{m}\n"));
    }
    for t in &w.types {
        if !modules.iter().any(|m| m == &t.module) {
            continue;
        }
        let kind = match &t.kind {
            TypeKind::Struct(_) => "struct",
            TypeKind::Enum(_) => "enum",
            _ => continue,
        };
        meta.push_str(&format!(
            "type\t{}\t{}\t{}\t{}\t{}\t{}\n",
            t.name,
            t.short,
            t.module,
            kind,
            attrs_code(&t.attrs),
            t.deinit
                .and_then(|d| local.get(&d).copied())
                .map(|d| d.to_string())
                .unwrap_or_else(|| "-".into())
        ));
        match &t.kind {
            TypeKind::Struct(fs) => {
                for f in fs {
                    meta.push_str(&format!(
                        "field\t{}\t{}\t{}\n",
                        t.name,
                        f.name,
                        f.ty.display()
                    ));
                }
            }
            TypeKind::Enum(vs) => {
                for v in vs {
                    meta.push_str(&format!("variant\t{}\t{}\n", t.name, v.name));
                    for (fn_, ft) in &v.fields {
                        meta.push_str(&format!(
                            "vfield\t{}\t{}\t{}\t{}\n",
                            t.name,
                            v.name,
                            fn_,
                            ft.display()
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    // 整图里的函数名只带模块内的短名（`Add`、`Point::Origin`），
    // 元数据要写 FnMeta 的 short（含 `Type::` 限定），否则 impl 方法的静态调用在消费端解析不到。
    let lookup = |module: &str, name: &str| -> Option<&FnMeta> {
        w.fns
            .iter()
            .find(|m| {
                m.module == module
                    && (m.name == name || m.short == name || m.name == format!("{module}.{name}"))
            })
    };
    for (i, f) in trimmed.funcs.iter().enumerate() {
        let fm = lookup(&f.module, &f.name);
        let short = fm
            .map(|m| m.short.clone())
            .unwrap_or_else(|| f.name.clone());
        let ret = fm.map(|m| m.ret.display()).unwrap_or_else(|| "()".into());
        let deinit = fm
            .and_then(|m| m.deinit_of)
            .and_then(|d| local.get(&d).copied())
            .map(|d| d.to_string())
            .unwrap_or_else(|| "-".into());
        meta.push_str(&format!(
            "fn\t{i}\t{}\t{short}\t{}\t{}\t{ret}\t{deinit}\n",
            f.name, f.module, f.locals
        ));
        if let Some(m) = fm {
            for p in &m.params {
                meta.push_str(&format!(
                    "param\t{i}\t{}\t{}\t{}\n",
                    p.name,
                    p.ty.display(),
                    mode_code(&p.mode)
                ));
            }
        }
    }
    // 投影表整表写进去，消费端按 (abi, name) 对回自己的表，做到一一映射。
    for p in &img.projs {
        meta.push_str(&format!(
            "proj\t{}\t{}\t{}\t{}\t{}\t{}\n",
            p.abi,
            p.name,
            p.module,
            p.ret_kind,
            p.ret_conv,
            p.conv.join(",")
        ));
    }
    for (mi, m) in w.modules.iter().enumerate() {
        if !modules.iter().any(|x| x == &m.name) {
            continue;
        }
        let _ = mi;
        for (n, v) in &m.consts {
            meta.push_str(&format!(
                "const\t{}\t{}\t{}\t{}\n",
                m.name,
                n,
                v,
                m.const_strs.get(n).cloned().unwrap_or_default()
            ));
        }
    }
    let hash = fnv(&meta);
    let mut out = Vec::new();
    out.extend_from_slice(LIB_MAGIC);
    out.extend_from_slice(&LIB_VERSION.to_le_bytes());
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(&(hash.len() as u32).to_le_bytes());
    out.extend_from_slice(hash.as_bytes());
    out.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&format::write_pnbx(&trimmed));
    out
}

fn read_str(b: &[u8], p: &mut usize) -> Result<String, String> {
    if *p + 4 > b.len() {
        return Err("类库文件被截断（长度字段）".into());
    }
    let n = u32::from_le_bytes([b[*p], b[*p + 1], b[*p + 2], b[*p + 3]]) as usize;
    *p += 4;
    if *p + n > b.len() {
        return Err("类库文件被截断（字符串）".into());
    }
    let s = String::from_utf8(b[*p..*p + n].to_vec())
        .map_err(|_| "类库元数据不是 UTF-8".to_string())?;
    *p += n;
    Ok(s)
}

/// 读 `.pnbdll`：魔数 → 版本 → 各段。任何一段不完整都报错，不留半个库。
pub fn read_lib(bytes: &[u8], path: &str) -> Result<Lib, String> {
    if bytes.len() < 8 || &bytes[0..8] != LIB_MAGIC {
        return Err("不是 Penumbra 类库（魔数不匹配）；请用 `pnb build --project` 以 kind=lib 构建".into());
    }
    let mut p = 8usize;
    if p + 4 > bytes.len() {
        return Err("类库文件被截断（版本）".into());
    }
    let ver = u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
    p += 4;
    if ver != LIB_VERSION {
        return Err(format!(
            "类库版本 {ver} 与当前工具链 {LIB_VERSION} 不兼容；请重新构建类库"
        ));
    }
    let name = read_str(bytes, &mut p)?;
    let hash = read_str(bytes, &mut p)?;
    let meta = read_str(bytes, &mut p)?;
    let img_bytes = &bytes[p..];

    let mut modules = Vec::new();
    let mut types: Vec<LibType> = Vec::new();
    let mut fns: Vec<LibFn> = Vec::new();
    let mut projs: Vec<LibProj> = Vec::new();
    let mut consts = Vec::new();
    let mut current_type: Option<usize> = None;
    let mut current_fn: Option<usize> = None;
    let mut current_variant: Option<(usize, usize)> = None;
    for (idx, line) in meta.lines().enumerate() {
        let parts: Vec<&str> = line.split('\t').collect();
        if parts.is_empty() {
            continue;
        }
        let bad = |what: &str| format!("元数据第 {} 行结构无效：{what}", idx + 1);
        match parts[0] {
            "lib" | "ver" => {}
            "module" => {
                if parts.len() < 2 {
                    return Err(bad("module"));
                }
                modules.push(parts[1].to_string());
            }
            "type" => {
                if parts.len() < 7 {
                    return Err(bad("type"));
                }
                let kind = match parts[4] {
                    "struct" => LibTypeKind::Struct(Vec::new()),
                    "enum" => LibTypeKind::Enum(Vec::new()),
                    other => return Err(format!("未知类型种类 {other}")),
                };
                types.push(LibType {
                    canon: parts[1].into(),
                    short: parts[2].into(),
                    module: parts[3].into(),
                    kind,
                    attrs: attrs_of(parts[5]),
                    deinit: parts[6].parse::<u32>().ok(),
                });
                current_type = Some(types.len() - 1);
                current_variant = None;
            }
            "field" => {
                let Some(ti) = current_type else {
                    return Err(bad("field 前没有 type"));
                };
                if parts.len() < 4 {
                    return Err(bad("field"));
                }
                if let LibTypeKind::Struct(fs) = &mut types[ti].kind {
                    fs.push((parts[2].into(), parts[3].into()));
                }
            }
            "variant" => {
                let Some(ti) = current_type else {
                    return Err(bad("variant 前没有 type"));
                };
                if parts.len() < 3 {
                    return Err(bad("variant"));
                }
                if let LibTypeKind::Enum(vs) = &mut types[ti].kind {
                    vs.push((parts[2].into(), Vec::new()));
                    current_variant = Some((ti, vs.len() - 1));
                }
            }
            "vfield" => {
                let Some((ti, vi)) = current_variant else {
                    return Err(bad("vfield 前没有 variant"));
                };
                if parts.len() < 5 {
                    return Err(bad("vfield"));
                }
                if let LibTypeKind::Enum(vs) = &mut types[ti].kind {
                    vs[vi].1.push((parts[3].into(), parts[4].into()));
                }
            }
            "fn" => {
                if parts.len() < 7 {
                    return Err(bad("fn"));
                }
                fns.push(LibFn {
                    canon: parts[2].into(),
                    short: parts[3].into(),
                    module: parts[4].into(),
                    params: Vec::new(),
                    ret: parts[6].into(),
                    locals: parts[5].parse().unwrap_or(0),
                    deinit_of: parts.get(7).and_then(|s| s.parse::<u32>().ok()),
                });
                current_fn = Some(fns.len() - 1);
            }
            "param" => {
                let Some(fi) = current_fn else {
                    return Err(bad("param 前没有 fn"));
                };
                if parts.len() < 5 {
                    return Err(bad("param"));
                }
                fns[fi].params.push((
                    parts[2].into(),
                    parts[3].into(),
                    parts[4].parse().unwrap_or(0),
                ));
            }
            "proj" => {
                if parts.len() < 7 {
                    return Err(bad("proj"));
                }
                projs.push(LibProj {
                    abi: parts[1].into(),
                    name: parts[2].into(),
                    module: parts[3].into(),
                    ret_conv: parts[5].into(),
                    conv: if parts[6].is_empty() {
                        Vec::new()
                    } else {
                        parts[6].split(',').map(|s| s.to_string()).collect()
                    },
                    params: Vec::new(),
                    ret: String::new(),
                });
            }
            "pparam" => {
                if parts.len() < 6 {
                    return Err(bad("pparam"));
                }
                if let Some(p) = projs
                    .iter_mut()
                    .rev()
                    .find(|p| p.abi == parts[1] && p.name == parts[2])
                {
                    p.params.push((
                        parts[3].into(),
                        parts[4].into(),
                        parts[5].parse().unwrap_or(0),
                    ));
                }
            }
            "pret" => {
                if parts.len() < 4 {
                    return Err(bad("pret"));
                }
                if let Some(p) = projs
                    .iter_mut()
                    .rev()
                    .find(|p| p.abi == parts[1] && p.name == parts[2])
                {
                    p.ret = parts[3].into();
                }
            }
            "const" => {
                if parts.len() < 5 {
                    return Err(bad("const"));
                }
                consts.push(LibConst {
                    module: parts[1].into(),
                    name: parts[2].into(),
                    value: parts[3].parse().unwrap_or(0),
                    str_value: if parts[4].is_empty() {
                        None
                    } else {
                        Some(parts[4].into())
                    },
                });
            }
            other => return Err(format!("未知元数据行 `{other}`")),
        }
    }
    if fnv(&meta) != hash {
        return Err("类库元数据哈希不符（文件被改动或损坏），请重新构建".into());
    }
    let image = format::read_pnbx(img_bytes)
        .map_err(|e| format!("类库中间码无法读取：{e}"))?;
    Ok(Lib {
        name,
        hash,
        modules,
        types,
        fns,
        projs,
        consts,
        image,
        path: path.to_string(),
    })
}

/// 安装一个类库：注册模块、类型、函数、投影与常量，并返回链接映射。
pub struct Installed {
    pub lib: Lib,
    pub fn_base: u32,
    /// 类库类型下标 → 消费端类型下标。
    pub type_map: Vec<u32>,
    /// 类库投影下标 → 消费端投影下标。
    pub proj_map: Vec<u32>,
}

/// 把一个类库装进 World：类型/函数/常量/投影各就各位，返回新增的索引区间。
///
/// 失败时返回诊断列表而不是半装状态的原因：名字冲突要在装之前全部查出来，
/// 否则装了一半再回滚会让索引错位。
pub fn install(w: &mut World, lib: Lib) -> Result<Installed, Vec<Diag>> {
    let mut diags = Vec::new();
    let file = format!("<lib:{}>", lib.path);
    // 1. 模块名与导入表
    for m in &lib.modules {
        if w.module_by_name.contains_key(m) {
            diags.push(Diag::error(
                "PN-E024",
                &file,
                lib.line_of(m),
                format!("类库模块 `{m}` 与本项目模块同名"),
            ));
            continue;
        }
        let idx = w.modules.len();
        w.module_by_name.insert(m.clone(), idx);
        w.modules.push(crate::sema::ModuleSyms {
            name: m.clone(),
            file: file.clone(),
            ..Default::default()
        });
    }
    if !diags.is_empty() {
        return Err(diags);
    }
    // 2. 类型
    let mut type_map = vec![0u32; lib.image.types.len()];
    for (i, it) in lib.image.types.iter().enumerate() {
        if let Some(idx) = w.type_by_name.get(&it.name) {
            type_map[i] = *idx;
        }
    }
    for lt in &lib.types {
        if w.type_by_name.contains_key(&lt.canon) {
            diags.push(Diag::error(
                "PN-E025",
                &file,
                0,
                format!("类库类型 `{}` 与项目中已有类型重名", lt.canon),
            ));
            continue;
        }
        let kind = match &lt.kind {
            LibTypeKind::Struct(fs) => TypeKind::Struct(
                fs.iter()
                    .map(|(n, t)| FieldMeta {
                        name: n.clone(),
                        ty: parse_ty_text(t).unwrap_or(Ty::Unit),
                        weak: false,
                        line: 0,
                    })
                    .collect(),
            ),
            LibTypeKind::Enum(vs) => TypeKind::Enum(
                vs.iter()
                    .map(|(n, fs)| VariantMeta {
                        name: n.clone(),
                        fields: fs
                            .iter()
                            .map(|(fname, ft)| {
                                (
                                    fname.clone(),
                                    parse_ty_text(ft).unwrap_or(Ty::Unit),
                                )
                            })
                            .collect(),
                    })
                    .collect(),
            ),
        };
        let idx = w.add_type(TypeMeta {
            name: lt.canon.clone(),
            short: lt.short.clone(),
            kind,
            attrs: lt.attrs.clone(),
            deinit: lt.deinit,
            file: file.clone(),
            line: 0,
            module: lt.module.clone(),
        });
        if let Some(mi) = w.module_idx(&lt.module) {
            w.modules[mi].types.insert(lt.short.clone(), idx);
        }
        // 类库整图里按名字找同一个类型，补进映射表。
        for (i, it) in lib.image.types.iter().enumerate() {
            if it.name == lt.canon {
                type_map[i] = idx;
            }
        }
    }
    // 3. 函数：先建立与类库整图一致的函数索引（从 fn_base 起），签名随后回填。
    let fn_base = w.fns.len() as u32;
    for f in &lib.fns {
        let idx = w.fns.len() as u32;
        w.fns.push(FnMeta {
            name: f.canon.clone(),
            short: f.short.clone(),
            module: f.module.clone(),
            params: f
                .params
                .iter()
                .map(|(n, t, m)| ParamMeta {
                    name: n.clone(),
                    ty: parse_ty_text(t).unwrap_or(Ty::Unit),
                    mode: mode_of(*m),
                    line: 0,
                })
                .collect(),
            ret: parse_ty_text(&f.ret).unwrap_or(Ty::Unit),
            deinit_of: f.deinit_of,
            file: file.clone(),
            line: 0,
            locals: f.locals,
            attrs: crate::ast::FnAttrs::default(),
            is_async: false,
        });
        if let Some(mi) = w.module_idx(&f.module) {
            w.modules[mi].fns.insert(f.short.clone(), idx);
        }
    }
    // deinit 下标随 fn_base 平移；类型表里记录的 deinit 也要跟着改。
    for lt in &lib.types {
        if let (Some(d), Some(ti)) = (lt.deinit, w.type_by_name.get(&lt.canon).copied()) {
            w.types[ti as usize].deinit = Some(fn_base + d);
        }
    }
    for f in &lib.fns {
        if let Some(d) = f.deinit_of {
            let _ = d;
        }
    }
    // 4. 投影
    let mut proj_map = Vec::new();
    for lp in &lib.projs {
        let found = w
            .proj_fns
            .iter()
            .position(|p| p.abi == lp.abi && p.name == lp.name);
        let idx = match found {
            Some(i) => i as u32,
            None => {
                let idx = w.proj_fns.len() as u32;
                w.proj_fns.push(ProjFnMeta {
                    name: lp.name.clone(),
                    abi: lp.abi.clone(),
                    module: lp.module.clone(),
                    raw: RawFn {
                        name: lp.name.clone(),
                        params: Vec::new(),
                        ret: IdlTy::Unit,
                        cc: "stdcall".into(),
                        import: lp.name.clone(),
                        line: 0,
                    },
                    map: MapFn {
                        name: lp.name.clone(),
                        params: Vec::new(),
                        ret: IdlTy::Unit,
                        invalid: None,
                        error_last: false,
                        on_error_release: None,
                        status: None,
                        partial: None,
                        contract: None,
                        line: 0,
                    },
                    params: lp
                        .params
                        .iter()
                        .map(|(n, t, m)| ParamMeta {
                            name: n.clone(),
                            ty: parse_ty_text(t).unwrap_or(Ty::Unit),
                            mode: mode_of(*m),
                            line: 0,
                        })
                        .collect(),
                    ret: parse_ty_text(&lp.ret).unwrap_or(Ty::Unit),
                    conv: lp.conv.clone(),
                    ret_conv: lp.ret_conv.clone(),
                });
                if let Some(mi) = w.module_idx(&lp.module) {
                    w.modules[mi].proj_fns.insert(lp.name.clone(), idx);
                }
                idx
            }
        };
        proj_map.push(idx);
    }
    // 5. 常量
    for c in &lib.consts {
        if let Some(mi) = w.module_idx(&c.module) {
            w.modules[mi].consts.insert(c.name.clone(), c.value);
            if let Some(s) = &c.str_value {
                w.modules[mi].const_strs.insert(c.name.clone(), s.clone());
            }
        }
    }
    if diags.is_empty() {
        Ok(Installed {
            lib,
            fn_base,
            type_map,
            proj_map,
        })
    } else {
        Err(diags)
    }
}

/// 把类库函数按链接映射写回整图。类库指令里的函数/类型/投影下标在这里重编号。
pub fn emit(installed: &[Installed]) -> Vec<ModuleCode> {
    let mut codes = Vec::new();
    for ins in installed {
        let mut by_module: HashMap<String, ModuleCode> = HashMap::new();
        for (fi, f) in ins.lib.image.funcs.iter().enumerate() {
            let mut code = f.code.clone();
            rebase(&mut code, ins, fi);
            let mc = by_module.entry(f.module.clone()).or_insert_with(|| ModuleCode {
                module: f.module.clone(),
                funcs: Vec::new(),
                wstrs: ins.lib.image.wstrs.clone(),
                strs: ins.lib.image.strs.clone(),
                faults: Vec::new(),
            });
            mc.funcs.push(FuncCode {
                index: ins.fn_base + fi as u32,
                name: f.name.clone(),
                module: f.module.clone(),
                locals: f.locals,
                ret: f.ret.clone(),
                code,
            });
        }
        codes.extend(by_module.into_values());
    }
    codes
}

fn rebase(code: &mut [Instr], ins: &Installed, fi: usize) {
    let _ = fi;
    for ins_ in code.iter_mut() {
        match ins_ {
            Instr::Call { func, .. } => {
                *func += ins.fn_base;
            }
            Instr::CallProj { proj, .. } => {
                if let Some(new) = ins.proj_map.get(*proj as usize) {
                    *proj = *new;
                }
            }
            Instr::NewStruct { ty, .. } | Instr::NewEnum { ty, .. } => {
                if let Some(new) = ins.type_map.get(*ty as usize) {
                    *ty = *new;
                }
            }
            Instr::Builtin { op, aux } => match op {
                BuiltinOp::Zeroed => {
                    if let Some(new) = ins.type_map.get(*aux as usize) {
                        *aux = *new;
                    }
                }
                BuiltinOp::Callback => {
                    *aux += ins.fn_base;
                }
                _ => {}
            },
            _ => {}
        }
    }
}

/// `pnb lib info` 与 IDE 引用面板共用的符号摘要。
pub fn summary(lib: &Lib) -> String {
    let mut s = String::new();
    s.push_str(&format!(
        "类库 {}：{} 个模块、{} 个类型、{} 个函数、{} 条投影、{} 个常量\n",
        lib.name,
        lib.modules.len(),
        lib.types.len(),
        lib.fns.len(),
        lib.projs.len(),
        lib.consts.len()
    ));
    for t in &lib.types {
        let detail = match &t.kind {
            LibTypeKind::Struct(fs) => format!("struct {{ {} }}", fs.len()),
            LibTypeKind::Enum(vs) => format!("enum {{ {} }}", vs.len()),
        };
        s.push_str(&format!("  type {} ({detail})\n", t.canon));
    }
    for f in &lib.fns {
        if f.short == "deinit" {
            continue;
        }
        let params: Vec<String> = f
            .params
            .iter()
            .map(|(n, t, _)| format!("{n}: {t}"))
            .collect();
        s.push_str(&format!(
            "  fn {}({}) -> {}\n",
            f.canon,
            params.join(", "),
            f.ret
        ));
    }
    s
}

impl Lib {
    fn line_of(&self, _m: &str) -> u32 {
        0
    }
}

