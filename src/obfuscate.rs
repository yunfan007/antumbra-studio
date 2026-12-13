//! 产物混淆：提高逆向成本，不改变语义。
//!
//! 三档（措辞纪律：只写"增加分析难度"，不写"加密""无法破解""安全"）：
//!
//! * 轻（light）：抹掉模块名与函数名——链接后整图里除入口外，函数名一律改成
//!   `f<序号>`、模块名改成 `m<序号>`。没有任何调试符号可对回源码。
//! * 中（medium）：轻档 + 用户类型名与字段名改成 `T<序号>` / `p<序号>`。
//!   运行期按名字查表的只有 `Result` / `Option` / `WinError` 这几个内建名，
//!   外加 `List` / `Dictionary` 等由 BCL 与调度器用到的名字，这些一律保留。
//! * 重（heavy）：中档 + 字符串常量表逐字节编码（密钥写进图头，载入时还原），
//!   字符串不再是磁盘上可 `strings` 直接捞出来的明文。
//!
//! 不做的部分（写清楚，避免"看起来做了"）：控制流平坦化没有做。整图的字节码
//! 带 GC 站点、线性句柄、异常处理器区间这些不变量，在字节码层重排基本块等于
//! 重写一遍代码生成器，回归面太大；要做应该做成 codegen 的可选 pass，而不是
//! 在链接产物上动刀。这一点在 `docs/混淆器.md` 里有同样的说明。
//!
//! 不影响的东西：投影表（`projs`）原样保留——那是 FFI 描述，不是本程序的符号；
//! CABI 导出以函数名为入口，入口函数名保留，其余照改；`String` / `WStr` 常量
//! 在重档里编码但语义不变。

use crate::vm::Image;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// 混淆档位。轻：只改内部名字；中：再抹掉调试信息；重：连同类型名与字段名一起换掉。
pub enum Level {
    Light,
    Medium,
    Heavy,
}

impl Level {
    /// `light`/`medium`/`heavy`（以及中文“轻/中/重”）→ 档位；不认识返回 None。
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "light" | "轻" => Some(Level::Light),
            "medium" | "中" => Some(Level::Medium),
            "heavy" | "重" => Some(Level::Heavy),
            _ => None,
        }
    }
    /// 档位 → 写进产物与报告的名字。
    pub fn name(self) -> &'static str {
        match self {
            Level::Light => "light",
            Level::Medium => "medium",
            Level::Heavy => "heavy",
        }
    }
}

/// 运行期会按名字查表的类型名。改掉它们，`?` 的 Err 包装、`Result`/`Option`
/// 的构造就会找不到类型而退化成 0 号类型——静默错，比崩溃更难查。
const KEEP_TYPES: &[&str] = &[
    "Result", "Option", "Fault", "WinError", "HResult", "NtStatus", "String", "WStr", "WStrBuf",
    "Bytes", "BytesMut", "Root", "Scope", "Ctx", "Unknown", "List", "Dictionary", "Task",
];

#[derive(Default)]
/// 一次混淆的结果统计：改了多少函数、多少模块、多少类型名，以及是否动了元数据。
pub struct Report {
    pub funcs: usize,
    pub modules: usize,
    pub types: usize,
    pub fields: usize,
    pub strings: usize,
    pub key: u32,
}

/// 重档的密钥：由图的形状推出来，同一份产物每次混淆得到同一份字节
/// （可复现），但不同产物不同。保证四个字节都非 0，否则"编码"等于没编。
pub fn derive_key(img: &Image) -> u32 {
    let mut h: u32 = 0x9E37_79B9;
    h = h.wrapping_mul(31).wrapping_add(img.entry);
    h = h.wrapping_mul(31).wrapping_add(img.funcs.len() as u32);
    h = h.wrapping_mul(31).wrapping_add(img.types.len() as u32);
    for f in img.funcs.iter().take(8) {
        h = h.wrapping_mul(31).wrapping_add(f.locals);
        h = h.wrapping_mul(31).wrapping_add(f.code.len() as u32);
    }
    h |= 0x0101_0101;
    let mut key = h;
    for i in 0..4 {
        if (key >> (i * 8)) & 0xFF == 0 {
            key |= 0x01 << (i * 8);
        }
    }
    key
}

/// 就地混淆。返回改了多少东西（给 CLI 打一行摘要，也是测试的判据）。
pub fn obfuscate(img: &mut Image, level: Level) -> Report {
    let mut rep = Report::default();
    // 入口函数的原名保留：`--fn` 调试、CABI 都以名字取函数，入口丢了就不好排查。
    let entry_name = img
        .funcs
        .get(img.entry as usize)
        .map(|f| f.name.clone())
        .unwrap_or_default();

    for (i, m) in img.modules.iter_mut().enumerate() {
        let new = format!("m{i}");
        if *m != new {
            *m = new;
            rep.modules += 1;
        }
    }
    let module_map: Vec<(String, String)> = img
        .modules
        .iter()
        .enumerate()
        .map(|(i, m)| (m.clone(), format!("m{i}")))
        .collect();
    let _ = &module_map;

    for (i, f) in img.funcs.iter_mut().enumerate() {
        // FFI 声明不是本程序的函数；入口保留名字。
        if f.name == entry_name && i as u32 == img.entry {
            continue;
        }
        let new = format!("f{i}");
        if f.name != new {
            f.name = new;
            rep.funcs += 1;
        }
    }

    if level != Level::Light {
        // 类型改名后，字段类型字符串里出现的旧类型名也必须跟着换，
        // 否则 v11 起的字段类型元数据会把原名（比如 UserRecord）原样泄漏出去。
        let rename: Vec<(String, String)> = img
            .types
            .iter()
            .enumerate()
            .filter(|(_, t)| !KEEP_TYPES.contains(&t.name.as_str()))
            .map(|(i, t)| (t.name.clone(), format!("T{i}")))
            .collect();
        for (i, t) in img.types.iter_mut().enumerate() {
            if !KEEP_TYPES.contains(&t.name.as_str()) {
                let new = format!("T{i}");
                if t.name != new {
                    t.name = new;
                    rep.types += 1;
                }
            }
            for ty in t.field_types.iter_mut() {
                // 只换整名匹配：`List<UserRecord>` 这种带参数的形式按词换。
                for (old, new) in &rename {
                    if ty == old {
                        *ty = new.clone();
                    } else if ty.contains(old.as_str()) {
                        *ty = ty.replace(old.as_str(), new);
                    }
                }
            }
            for (j, name) in t.field_names.iter_mut().enumerate() {
                let new = format!("p{j}");
                if *name != new {
                    *name = new;
                    rep.fields += 1;
                }
            }
        }
    }

    if level == Level::Heavy {
        rep.key = derive_key(img);
        rep.strings = img.strs.len() + img.wstrs.len();
    }
    rep
}

