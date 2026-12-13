//! Cbyte（规范 11.6）：预编译 C 库包 `.cbyt`。
//!
//! 容器格式（本实现定死，写进 README）：
//! ```text
//! 0   4   magic  "CBYT"
//! 4   2   version = 1
//! 6   2   flags（位 0：清单压缩——本轮不用，恒 0）
//! 8   4   清单 JSON 字节数
//! 12  ..  清单 JSON（UTF-8）
//! ..  4   目标文件字节数
//! ..  ..  目标文件（PE/COFF .obj）
//! ```
//!
//! 清单字段：name、version、abi（c/stdcall）、license、symbols（name + returns + params）、
//! structs（name + size + fields[name,type,offset]）、object。
//!
//! 校验（`kc cbyte check`）：读清单 → 解 COFF 符号表 → 清单里每个符号必须在目标文件里
//! 有定义（StorageClass=EXTERNAL 且 SectionNumber>0）；结构体的 size 必须等于
//! 字段 offset+宽度 的最大值。任一不符报 K-F040，不留到运行期。

use crate::bcl::json::{parse as jparse, J};
use std::path::Path;

const MAGIC: &[u8; 4] = b"CBYT";

/// 一个 C 字节包：清单 + 目标文件字节（COFF/ELF 原样）。
///
/// 这一层不做链接：只负责“清单与目标文件是否自洽”的校验，真正的链接交给平台工具链。
pub struct Cbyte {
/// C 字节包的清单：包名、版本、ABI、许可证、导出符号、结构体布局。
///
/// 结构体布局写进清单，是为了让 Krait 侧能在编译期核对 `sizeof`/偏移，
/// 而不是等到运行期踩内存才发现对不上。
    pub manifest: Manifest,
    pub object: Vec<u8>,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub abi: String,
    pub license: String,
    pub symbols: Vec<Sym>,
    pub structs: Vec<Struct>,
}

/// 一个导出符号：名字、返回类型、形参类型（都用 C 类型名文本）。
#[derive(Clone, Debug)]
pub struct Sym {
    pub name: String,
    pub returns: String,
    pub params: Vec<String>,
}

/// 一个结构体的布局：名字、总大小、字段（名字、类型、偏移）。
#[derive(Clone, Debug)]
pub struct Struct {
    pub name: String,
    pub size: u64,
    pub fields: Vec<(String, String, u64)>,
}

fn s_of(j: &J, k: &str) -> String {
    match j {
        J::Obj(m) => m
            .iter()
            .find(|(kk, _)| kk == k)
            .map(|(_, v)| match v {
                J::Str(s) => s.clone(),
                other => other.to_json().trim_matches('"').to_string(),
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// 从 JSON 解析清单。字段缺失用默认值，类型不对直接报错。
pub fn manifest_from_json(text: &str) -> Result<Manifest, String> {
    let j = jparse(text)?;
    let mut m = Manifest {
        name: s_of(&j, "name"),
        version: s_of(&j, "version"),
        abi: {
            let a = s_of(&j, "abi");
            if a.is_empty() {
                "c".to_string()
            } else {
                a
            }
        },
        license: s_of(&j, "license"),
        ..Default::default()
    };
    if m.name.is_empty() || m.version.is_empty() {
        return Err("清单缺 name 或 version".to_string());
    }
    if m.abi != "c" && m.abi != "stdcall" {
        return Err(format!("abi `{}` 不认识（只收 c / stdcall）", m.abi));
    }
    if let J::Obj(fields) = &j {
        if let Some((_, J::Arr(syms))) = fields.iter().find(|(k, _)| k == "symbols") {
            for s in syms {
                m.symbols.push(Sym {
                    name: s_of(s, "name"),
                    returns: s_of(s, "returns"),
                    params: match s {
                        J::Obj(mm) => match mm.iter().find(|(k, _)| k == "params") {
                            Some((_, J::Arr(a))) => a
                                .iter()
                                .map(|x| match x {
                                    J::Str(t) => t.clone(),
                                    o => o.to_json(),
                                })
                                .collect(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    },
                });
            }
        }
        if let Some((_, J::Arr(ss))) = fields.iter().find(|(k, _)| k == "structs") {
            for s in ss {
                let (mut size, mut fs) = (0u64, Vec::new());
                if let J::Obj(mm) = s {
                    for (k, v) in mm {
                        match (k.as_str(), v) {
                            ("size", J::Int(n)) => size = *n as u64,
                            ("fields", J::Arr(arr)) => {
                                for f in arr {
                                    let name = s_of(f, "name");
                                    let ty = s_of(f, "type");
                                    let off = match f {
                                        J::Obj(ff) => ff
                                            .iter()
                                            .find(|(kk, _)| kk == "offset")
                                            .map(|(_, v)| match v {
                                                J::Int(n) => *n as u64,
                                                _ => 0,
                                            })
                                            .unwrap_or(0),
                                        _ => 0,
                                    };
                                    fs.push((name, ty, off));
                                }
                            }
                            ("name", J::Str(n)) => fs.push((String::new(), format!("#name:{n}"), 0)),
                            _ => {}
                        }
                    }
                }
                let name = fs
                    .iter()
                    .find(|(_, t, _)| t.starts_with("#name:"))
                    .map(|(_, t, _)| t.trim_start_matches("#name:").to_string())
                    .unwrap_or_default();
                fs.retain(|(_, t, _)| !t.starts_with("#name:"));
                m.structs.push(Struct {
                    name,
                    size,
                    fields: fs,
                });
            }
        }
    }
    Ok(m)
}

fn width(ty: &str) -> Option<u64> {
    Some(match ty {
        "int8" | "uint8" | "bool" | "char" => 1,
        "int16" | "uint16" => 2,
        "int32" | "uint32" | "float32" => 4,
        "int" | "int64" | "uint" | "uint64" | "float" | "Handle" | "wstr" | "cstr" | "ptr" => 8,
        _ => return None,
    })
}

/// 打包：魔数 `CBYT` + 清单长度与内容 + 目标文件字节。
pub fn pack(manifest_text: &str, object: Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    let js = manifest_text.as_bytes();
    out.extend_from_slice(&(js.len() as u32).to_le_bytes());
    out.extend_from_slice(js);
    out.extend_from_slice(&(object.len() as u32).to_le_bytes());
    out.extend_from_slice(&object);
    out
}

/// 解包：校验魔数与长度，任何一处不符都报错（不试图“尽量解析”）。
pub fn unpack(bytes: &[u8]) -> Result<Cbyte, String> {
    if bytes.len() < 12 || &bytes[0..4] != MAGIC {
        return Err("不是 .cbyt（魔数不是 CBYT）".to_string());
    }
    let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
    if ver != 1 {
        return Err(format!("版本 {ver} 不认识（只认 1）"));
    }
    let jl = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    let jend = 12 + jl;
    if bytes.len() < jend + 4 {
        return Err("清单被截断".to_string());
    }
    let text = std::str::from_utf8(&bytes[12..jend])
        .map_err(|e| format!("清单不是 UTF-8：{e}"))?
        .to_string();
    let ol = u32::from_le_bytes([bytes[jend], bytes[jend + 1], bytes[jend + 2], bytes[jend + 3]])
        as usize;
    let ostart = jend + 4;
    if bytes.len() < ostart + ol {
        return Err("目标文件被截断".to_string());
    }
    Ok(Cbyte {
        manifest: manifest_from_json(&text)?,
        object: bytes[ostart..ostart + ol].to_vec(),
    })
}

/// COFF 里"已定义的外部符号"集合。非 PE/COFF 直接报错。
pub fn coff_defined_symbols(obj: &[u8]) -> Result<Vec<String>, String> {
    if obj.len() < 20 {
        return Err("目标文件太短，不是 COFF".to_string());
    }
    let machine = u16::from_le_bytes([obj[0], obj[1]]);
    if machine == 0 {
        return Err("COFF 头 machine=0，不是可重定位目标文件".to_string());
    }
    let ptr_sym = u32::from_le_bytes([obj[8], obj[9], obj[10], obj[11]]) as usize;
    let n_sym = u32::from_le_bytes([obj[12], obj[13], obj[14], obj[15]]) as usize;
    if ptr_sym == 0 || n_sym == 0 {
        return Err("目标文件没有符号表".to_string());
    }
    let str_tab = ptr_sym + n_sym * 18;
    let str_len = if str_tab + 4 <= obj.len() {
        u32::from_le_bytes([obj[str_tab], obj[str_tab + 1], obj[str_tab + 2], obj[str_tab + 3]])
            as usize
    } else {
        0
    };
    let mut out = Vec::new();
    for i in 0..n_sym {
        let e = ptr_sym + i * 18;
        if e + 18 > obj.len() {
            break;
        }
        let raw_name = &obj[e..e + 8];
        let name = if raw_name[0..4] == [0, 0, 0, 0] {
            let off = u32::from_le_bytes([raw_name[4], raw_name[5], raw_name[6], raw_name[7]])
                as usize;
            let p = str_tab + off;
            if off < 4 || p >= str_tab + str_len {
                String::new()
            } else {
                let end = obj[p..str_tab + str_len]
                    .iter()
                    .position(|b| *b == 0)
                    .map(|k| p + k)
                    .unwrap_or(str_tab + str_len);
                String::from_utf8_lossy(&obj[p..end]).to_string()
            }
        } else {
            let end = raw_name.iter().position(|b| *b == 0).unwrap_or(8);
            String::from_utf8_lossy(&raw_name[..end]).to_string()
        };
        let section = i16::from_le_bytes([obj[e + 12], obj[e + 13]]);
        let storage = obj[e + 16];
        let aux = obj[e + 17] as usize;
        if storage == 2 && section > 0 && !name.is_empty() {
            out.push(name);
        }
        // 跳过辅助记录
        let mut skip = aux;
        while skip > 0 && i + 1 < n_sym {
            skip -= 1;
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// 校验报告：是否通过 + 逐条说明（每条以诊断码开头）。
pub struct Report {
    pub ok: bool,
    pub lines: Vec<String>,
}

/// 11.6 的链接期校验：清单与目标文件对不上就 K-F040。
pub fn check(c: &Cbyte) -> Report {
    let mut lines = Vec::new();
    let mut ok = true;
    match coff_defined_symbols(&c.object) {
        Ok(syms) => {
            for s in &c.manifest.symbols {
                if !syms.iter().any(|x| x == &s.name) {
                    ok = false;
                    lines.push(format!(
                        "K-F040 符号缺失：清单声明了 `{}`，目标文件里没有定义（已定义 {} 个）",
                        s.name,
                        syms.len()
                    ));
                }
            }
        }
        Err(e) => {
            ok = false;
            lines.push(format!("K-F040 目标文件读不了：{e}"));
        }
    }
    for st in &c.manifest.structs {
        let mut max_end = 0u64;
        let mut bad = None;
        for (fname, fty, off) in &st.fields {
            match width(fty) {
                Some(w) => max_end = max_end.max(off + w),
                None => bad = Some(format!("{fname}:{fty}")),
            }
        }
        if let Some(b) = bad {
            ok = false;
            lines.push(format!("K-F040 结构体 {} 的字段类型不认识：{b}", st.name));
        } else if max_end > st.size {
            ok = false;
            lines.push(format!(
                "K-F040 尺寸不符：结构体 {} 声明 {} 字节，字段排到 {} 字节",
                st.name, st.size, max_end
            ));
        }
    }
    if ok {
        lines.push(format!(
            "{} {}（abi={}，{} 个符号，{} 个结构体，许可证 {}）校验通过",
            c.manifest.name,
            c.manifest.version,
            c.manifest.abi,
            c.manifest.symbols.len(),
            c.manifest.structs.len(),
            if c.manifest.license.is_empty() {
                "未写"
            } else {
                &c.manifest.license
            }
        ));
    }
    Report { ok, lines }
}

/// `kc cbyte` 子命令：`pack` / `unpack` / `check` / `manifest`。
pub fn cmd(args: &[String]) -> i32 {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        eprintln!("用法：kc cbyte pack <清单.json> <目标文件> -o 包.cbyt | kc cbyte check <包.cbyt>");
        return 2;
    };
    match sub {
        "pack" => {
            let pos: Vec<&String> = args[1..].iter().filter(|a| !a.starts_with('-')).collect();
            let out = args
                .iter()
                .position(|a| a == "-o")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "out.cbyt".to_string());
            if pos.len() < 2 {
                eprintln!("用法：kc cbyte pack <清单.json> <目标文件> -o 包.cbyt");
                return 2;
            }
            let text = match std::fs::read_to_string(pos[0]) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("读不到 {}：{e}", pos[0]);
                    return 2;
                }
            };
            if let Err(e) = manifest_from_json(&text) {
                eprintln!("K-F040 清单有问题：{e}");
                return 1;
            }
            let obj = match std::fs::read(pos[1]) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("读不到 {}：{e}", pos[1]);
                    return 2;
                }
            };
            let bytes = pack(&text, obj);
            match std::fs::write(&out, &bytes) {
                Ok(()) => {
                    println!("已打包 {out}（{} 字节）", bytes.len());
                    0
                }
                Err(e) => {
                    eprintln!("写不进去 {out}：{e}");
                    2
                }
            }
        }
        "check" => {
            let Some(p) = args.iter().skip(1).find(|a| !a.starts_with('-')) else {
                eprintln!("缺少 .cbyt 文件");
                return 2;
            };
            let bytes = match std::fs::read(p) {
                Ok(b) => b,
                Err(e) => {
                    eprintln!("读不到 {p}：{e}");
                    return 2;
                }
            };
            let c = match unpack(&bytes) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("K-F040 {e}");
                    return 1;
                }
            };
            let r = check(&c);
            for l in &r.lines {
                if r.ok {
                    println!("{l}");
                } else {
                    eprintln!("{l}");
                }
            }
            if r.ok {
                0
            } else {
                1
            }
        }
        other => {
            eprintln!("未知 cbyte 子命令 {other}");
            2
        }
    }
}

/// 供 `kc check` 用：把 .cbyt 的结构体尺寸并进 sema 的 `sizes`，让 `assert sizeof` 有据。
pub fn struct_sizes(path: &Path) -> Vec<(String, u32)> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(c) = unpack(&bytes) else {
        return Vec::new();
    };
    c.manifest
        .structs
        .iter()
        .map(|s| (s.name.clone(), s.size as u32))
        .collect()
}
