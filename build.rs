//! 构建脚本：把 `assets/*.ico` 编进各自可执行文件的 Win32 资源段。
//!
//! 为什么不用 `winres` / `embed-resource`：它们要么拉一个新依赖（离线包要重做 vendor），
//! 要么依赖 `rc.exe`（只有装了完整 VS 才有）。链接器的 `.res` 输入是 MSVC 一贯支持的
//! 通道，而 `.res` 文件格式只有几十行——自己在构建脚本里生成，构建链保持零外部工具。
//!
//! 资源 ID 口径与 `dev/tools/set_exe_icon.py` 一致：图像用 RT_ICON(3) 的 1..N，
//! 图标组用 RT_GROUP_ICON(14) 的 ID 1（EXE 的默认图标就是组 1）。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// 0x0409 = en-US；资源语言不影响“默认图标”的选取，与 Python 版保持一致最重要。
const LANG_EN_US: u16 = 0x0409;
/// MOVEABLE | PURE | DISCARDABLE，与 `rc.exe` 产出的图标资源一致。
const MEMORY_FLAGS: u16 = 0x1010;

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR 未设置"));
    // (可执行文件名, 图标文件)。改这里的对应关系就等于改“谁长什么样”。
    let bins = [
        ("pnb", "assets/penumbra.ico"),
        ("antumbra", "assets/dfrisc-ide.ico"),
    ];
    for (bin, ico) in bins {
        let ico_path = Path::new(ico);
        println!("cargo:rerun-if-changed={ico}");
        println!("cargo:rerun-if-changed=build.rs");
        if !ico_path.is_file() {
            println!("cargo:warning=图标 {ico} 不存在，{bin} 将没有文件图标");
            continue;
        }
        match build_res(ico_path) {
            Ok(bytes) => {
                let res_path = out_dir.join(format!("{bin}.res"));
                if let Err(e) = fs::write(&res_path, &bytes) {
                    println!("cargo:warning=写入 {} 失败：{e}", res_path.display());
                    continue;
                }
                println!(
                    "cargo:rustc-link-arg-bin={}={}",
                    bin,
                    res_path.display()
                );
            }
            Err(e) => println!("cargo:warning={ico} 生成资源失败：{e}"),
        }
    }
}

/// 读 `.ico`，产出一份 `.res`：N 张 RT_ICON + 1 张 RT_GROUP_ICON。
fn build_res(ico: &Path) -> Result<Vec<u8>, String> {
    let data = fs::read(ico).map_err(|e| e.to_string())?;
    let images = parse_ico(&data)?;
    let mut res = Vec::new();
    // `.res` 以一条全零的“空资源头”开场：TYPE/NAME 都是序号 0、长度为 0。
    // 少了这 32 字节，link.exe 一律报 LNK1136，与后面内容对不对无关。
    res.extend_from_slice(&resource_entry(0, 0, &[]));

    // 单张图像：RT_ICON, id = 1..N。
    for (i, img) in images.iter().enumerate() {
        let id = (i + 1) as u16;
        res.extend_from_slice(&resource_entry(
            RT_ICON,
            id,
            &img.bytes,
        ));
    }

    // 图标组：结构与 ICONDIR 相同，但每项 14 字节且用资源 id 代替偏移。
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type = icon
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (i, img) in images.iter().enumerate() {
        group.push(img.width);
        group.push(img.height);
        group.push(img.color_count);
        group.push(0); // reserved
        group.extend_from_slice(&img.planes.to_le_bytes());
        group.extend_from_slice(&img.bit_count.to_le_bytes());
        group.extend_from_slice(&(img.bytes.len() as u32).to_le_bytes());
        group.extend_from_slice(&((i + 1) as u16).to_le_bytes());
    }
    res.extend_from_slice(&resource_entry(RT_GROUP_ICON, 1, &group));
    Ok(res)
}

struct IcoImage {
    width: u8,
    height: u8,
    color_count: u8,
    planes: u16,
    bit_count: u16,
    bytes: Vec<u8>,
}

/// 只做 `.ico` 的拆包：校验魔数，按目录项切出每张图的原始字节。
/// 每张图的字节原样交给 Windows——它认识的格式（BMP/PNG）这里不需要理解。
fn parse_ico(data: &[u8]) -> Result<Vec<IcoImage>, String> {
    if data.len() < 6 {
        return Err("文件太短".into());
    }
    let reserved = u16::from_le_bytes([data[0], data[1]]);
    let kind = u16::from_le_bytes([data[2], data[3]]);
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    if reserved != 0 || kind != 1 {
        return Err("不是 .ico（ICONDIR 头不符）".into());
    }
    if count == 0 || count > 64 {
        return Err(format!("图像数 {count} 不合理"));
    }
    let need = 6 + count * 16;
    if data.len() < need {
        return Err("目录项被截断".into());
    }
    let mut images = Vec::with_capacity(count);
    for i in 0..count {
        let p = 6 + i * 16;
        let width = data[p];
        let height = data[p + 1];
        let color_count = data[p + 2];
        let planes = u16::from_le_bytes([data[p + 4], data[p + 5]]);
        let bit_count = u16::from_le_bytes([data[p + 6], data[p + 7]]);
        let size = u32::from_le_bytes([data[p + 8], data[p + 9], data[p + 10], data[p + 11]]) as usize;
        let offset =
            u32::from_le_bytes([data[p + 12], data[p + 13], data[p + 14], data[p + 15]]) as usize;
        // `map_or(true, …)` 会被 clippy 判成可简化；这里要的正是"越界或溢出都算坏"，
        // 写成 match 比 `is_none_or` 更不挑 rustc 版本（1.82 之前没有那个方法）。
        let in_range = match offset.checked_add(size) {
            Some(end) => end <= data.len(),
            None => false,
        };
        if size == 0 || !in_range {
            return Err(format!("第 {i} 张图越界"));
        }
        images.push(IcoImage {
            width,
            height,
            color_count,
            planes,
            bit_count,
            bytes: data[offset..offset + size].to_vec(),
        });
    }
    Ok(images)
}

/// 拼一条 RESOURCEHEADER + 数据（数据按 DWORD 对齐），HeaderSize 固定 32 字节。
///
/// TYPE / NAME 各占 4 字节：`0xFFFF` + 16 位序号表示“这是整数 ID”，
/// 或用以 0 结尾的 UTF-16 名字。这里只用整数 ID。
/// 另外 `.res` 文件必须以一条 `resource_entry(0, 0, &[])` 的空头开场，
/// 这不是可选项——缺了它链接器直接判 LNK1136。
fn resource_entry(type_id: u16, name_id: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + data.len() + 3);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // TYPE：序号
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // NAME：序号
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&MEMORY_FLAGS.to_le_bytes());
    out.extend_from_slice(&LANG_EN_US.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    debug_assert_eq!(out.len(), 32);
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

