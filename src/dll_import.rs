//! `pnb dll import`：从一枚真实 DLL 读出导出表，为它生成可引用的 `.pnb` 声明文件。
//!
//! 只读 PE 的导出目录（IMAGE_EXPORT_DIRECTORY），不反汇编、不猜签名——签名本来就
//! 不在二进制里，导出表只有名字和序号。所以生成物只钉死两件确定的事：
//!   ① `type <别名> = dll "<dll 名>";`（地址别名，之后 `import f from <别名>` 就能用）
//!   ② 导出符号清单（写成注释，供 IDE 在补全时提示、供人核对拼写）
//! 类型转换要求必须由人（或 IDE 生成器）按真实签名写，语言侧不替它编。
//!
//! 这是「任何没被投影的 DLL 函数都能被引用」这条能力的入口：没有它，写的人得先
//! 知道导出名拼写；有了它，`user32.dll` 里那几百个名字是可查的。

use std::path::{Path, PathBuf};

/// PE 导出表里的一条：名字 + 序号 + 转发目标（若有）。
///
/// 转发（forwarder）指向另一个 DLL 的导出，生成声明时要落成对目标库的调用。
pub struct Export {
    pub name: String,
    pub ordinal: u32,
}

/// 读 PE 导出表。只做边界检查后取值，任何越界一律报错而不是 panic。
pub fn read_exports(path: &Path) -> Result<Vec<Export>, String> {
    let data = std::fs::read(path).map_err(|e| format!("读不出来：{e}"))?;
    let bad = |what: &str| format!("不是可用的 PE 文件：{what}");

    if data.len() < 0x40 || &data[0..2] != b"MZ" {
        return Err(bad("缺 DOS 头"));
    }
    let lfanew = read_u32(&data, 0x3c)? as usize;
    if lfanew + 24 > data.len() || &data[lfanew..lfanew + 4] != b"PE\0\0" {
        return Err(bad("PE 签名对不上"));
    }
    let coff = lfanew + 4;
    let nsec = read_u16(&data, coff + 2)? as usize;
    let size_opt = read_u16(&data, coff + 16)? as usize;
    let opt = coff + 20;
    if opt + size_opt > data.len() {
        return Err(bad("可选头越界"));
    }
    let magic = read_u16(&data, opt)?;
    let dir_off = match magic {
        0x10b => opt + 96,  // PE32
        0x20b => opt + 112, // PE32+
        other => return Err(bad(&format!("可选头魔数 {other:#x}"))),
    };
    if dir_off + 8 > data.len() {
        return Err(bad("数据目录越界"));
    }
    let exp_rva = read_u32(&data, dir_off)?;
    if exp_rva == 0 {
        return Err("这枚 DLL 没有导出表（是资源 DLL 或纯 exe？）".into());
    }

    // 节表：RVA → 文件偏移
    let secs = opt + size_opt;
    let mut sections = Vec::new();
    for i in 0..nsec {
        let s = secs + i * 40;
        if s + 40 > data.len() {
            return Err(bad("节表越界"));
        }
        let va = read_u32(&data, s + 12)?;
        let vsize = read_u32(&data, s + 8)?;
        let raw_size = read_u32(&data, s + 16)?;
        let raw_ptr = read_u32(&data, s + 20)?;
        sections.push((va, vsize.max(raw_size), raw_ptr));
    }
    let rva2off = |rva: u32| -> Option<usize> {
        for (va, size, ptr) in &sections {
            if rva >= *va && rva < va.saturating_add(*size) {
                return Some((rva - va + ptr) as usize);
            }
        }
        None
    };

    let dir = rva2off(exp_rva).ok_or_else(|| bad("导出目录不在任何节里"))?;
    if dir + 40 > data.len() {
        return Err(bad("导出目录越界"));
    }
    let base = read_u32(&data, dir + 16)?;
    let n_funcs = read_u32(&data, dir + 20)?;
    let n_names = read_u32(&data, dir + 24)?;
    let addr_funcs = read_u32(&data, dir + 28)?;
    let addr_names = read_u32(&data, dir + 32)?;
    let addr_ords = read_u32(&data, dir + 36)?;

    let names_off = rva2off(addr_names).ok_or_else(|| bad("名字表不在节里"))?;
    let ords_off = rva2off(addr_ords).ok_or_else(|| bad("序号表不在节里"))?;
    // 函数表必须落在节里——不读它的地址，但表坏了说明导出目录本身是伪造的
    let _funcs_off = rva2off(addr_funcs).ok_or_else(|| bad("函数表不在节里"))?;

    let mut out = Vec::new();
    for i in 0..n_names as usize {
        let name_rva = read_u32(&data, names_off + i * 4)?;
        let off = rva2off(name_rva).ok_or_else(|| bad("导出名不在节里"))?;
        let name = read_cstr(&data, off)?;
        let ord_idx = read_u16(&data, ords_off + i * 2)? as usize;
        // 序号表给的是函数表下标；对外序号 = Base + 下标
        if ord_idx >= n_funcs as usize {
            continue;
        }
        let ordinal = base.wrapping_add(ord_idx as u32);
        out.push(Export { name, ordinal });
    }
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(out)
}

fn read_u16(d: &[u8], off: usize) -> Result<u16, String> {
    d.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
        .ok_or_else(|| "读 u16 越界".to_string())
}

fn read_u32(d: &[u8], off: usize) -> Result<u32, String> {
    d.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "读 u32 越界".to_string())
}

fn read_cstr(d: &[u8], off: usize) -> Result<String, String> {
    let rest = d.get(off..).ok_or_else(|| "字符串越界".to_string())?;
    let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    Ok(String::from_utf8_lossy(&rest[..end]).to_string())
}

/// 别名：文件名去掉扩展名，非标识符字符换下划线，首字母大写。
pub fn alias_of(dll: &Path) -> String {
    let stem = dll
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Dll")
        .to_string();
    let mut s = String::new();
    for (i, c) in stem.chars().enumerate() {
        if c.is_ascii_alphanumeric() || c == '_' {
            if i == 0 && c.is_ascii_digit() {
                s.push('_');
            }
            s.push(c);
        } else {
            s.push('_');
        }
    }
    let mut cs = s.chars();
    match cs.next() {
        Some(f) => f.to_ascii_uppercase().to_string() + cs.as_str(),
        None => "Dll".to_string(),
    }
}

/// 生成 `deps/<别名>.pnb`。已存在就覆盖——它是生成物，手改会被下一次向导冲掉。
pub fn write_decl(alias: &str, dll_name: &str, exports: &[Export]) -> String {
    let ns = format!("deps.{}", alias.to_ascii_lowercase());
    let mut s = String::new();
    s.push_str("// 由 `pnb dll import` 生成，别手改：重新跑一次向导会覆盖这个文件。\n");
    s.push_str(&format!(
        "// 源：{dll_name}（导出 {} 个符号）\n",
        exports.len()
    ));
    s.push_str("//\n");
    s.push_str("// 两步用起来：\n");
    s.push_str("//   ① 在本文件里补 import 行（下面留了模板），把每个参数落到哪种 ABI 类型写清楚；\n");
    s.push_str(&format!(
        "//   ② 在程序里 `type U = lib \"deps/{alias}.pnb\";`，之后 `U.函数名(...)` 直接调。\n//\n"
    ));
    s.push_str(&format!("namespace {ns};\n\n"));
    s.push_str(&format!("type {alias} = dll \"{dll_name}\";\n\n"));
    s.push_str("// 照着这行改成真函数：\n");
    s.push_str(&format!(
        "//   import GetSystemMetrics from {alias} (int32 index) -> int32 {{ index: int32; return: int32; }}\n\n"
    ));
    s.push_str("// 导出清单（按字母序）：\n");
    for e in exports {
        s.push_str(&format!("//   {} (序号 {})\n", e.name, e.ordinal));
    }
    s
}

/// 把生成物登记进工程的 `[references] dlls`。返回是否新增（已登记则不动，避免重复行）。
///
/// 注意登记在 `dlls` 而不是 `libs`：`libs` 里放的是 `.pnbdll` 二进制类库，构建时会
/// 被当成元数据读；`.pnb` 源码声明文件混进去会在读元数据那一步炸掉。
/// `dlls` 是纯登记，`PN-W802` 认这一行，真正把文件拉进编译的是源码里的
/// `type X = lib "deps/X.pnb"`。
pub fn register(project_file: &Path, decl: &Path) -> Result<bool, String> {
    let text = std::fs::read_to_string(project_file).map_err(|e| format!("读工程失败：{e}"))?;
    let rel = relative_slash_path(project_file, decl);
    if text.contains(&format!("\"{rel}\"")) {
        return Ok(false);
    }
    let mut lines: Vec<String> = text.lines().map(|s| s.to_string()).collect();

    // 找到 [references] 段的范围：段头之后到下一个段头之前
    let head = lines.iter().position(|l| l.trim() == "[references]");
    let Some(h) = head else {
        lines.push(String::new());
        lines.push("[references]".into());
        lines.push(format!("dlls = [\"{rel}\"]"));
        std::fs::write(project_file, lines.join("\n") + "\n")
            .map_err(|e| format!("写工程失败：{e}"))?;
        return Ok(true);
    };
    let end = lines
        .iter()
        .enumerate()
        .skip(h + 1)
        .find(|(_, l)| l.trim().starts_with('['))
        .map(|(i, _)| i)
        .unwrap_or(lines.len());

    let key = lines
        .iter()
        .enumerate()
        .skip(h + 1)
        .take(end.saturating_sub(h + 1))
        .find(|(_, l)| l.trim().starts_with("dlls"))
        .map(|(i, _)| i);
    match key {
        Some(i) => {
            // 已有 dlls：插到这一行数组的 `]` 之前
            let line = lines[i].clone();
            let idx = line.rfind(']').unwrap_or(line.len());
            let mut head_part = line[..idx].trim_end().to_string();
            if !head_part.ends_with('[') {
                head_part.push_str(", ");
            }
            lines[i] = format!("{head_part}\"{rel}\"]");
        }
        None => lines.insert(end, format!("dlls = [\"{rel}\"]")),
    }
    std::fs::write(project_file, lines.join("\n") + "\n")
        .map_err(|e| format!("写工程失败：{e}"))?;
    Ok(true)
}

/// 工程文件里的相对路径统一用正斜杠：Windows 上反斜杠在数组里要转义，容易写坏。
fn relative_slash_path(from_file: &Path, to: &Path) -> String {
    let base = from_file.parent().unwrap_or(Path::new("."));
    let (Ok(b), Ok(t)) = (base.canonicalize(), to.canonicalize()) else {
        return to.display().to_string().replace('\\', "/");
    };
    let rel = t
        .strip_prefix(&b)
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|_| PathBuf::from(t.display().to_string()));
    rel.display().to_string().replace('\\', "/")
}
