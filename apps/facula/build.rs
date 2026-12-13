//! 构建脚本：把 `assets/facula.ico` 编进 facula 的 Win32 资源段。
//!
//! 没有这一步，facula.exe 在资源管理器、任务栏、Alt+Tab 里都是一张白纸——
//! 用户只能靠窗口标题猜哪个是自己要的那个程序（2026-12-13 修的就是这类问题）。
//!
//! 不用 `winres` / `embed-resource`：它们要么拉新依赖，要么要 `rc.exe`（只有
//! 完整 VS 才有）。链接器接受 `.res` 输入，而 `.res` 格式只有几十行，
//! 自己生成能让构建链保持零外部工具。
//!
//! 资源 ID 口径与 `dev/tools/set_exe_icon.py`、仓库根 `build.rs` 一致：
//! 图像占 RT_ICON(3) 的 1..N，图标组占 RT_GROUP_ICON(14) 的 ID 1。

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// 0x0409 = en-US。语言 ID 不影响"默认图标"的选取，跨脚本保持一致最要紧。
const LANG_EN_US: u16 = 0x0409;
/// MOVEABLE | PURE | DISCARDABLE，与 `rc.exe` 产出的图标资源一致。
const MEMORY_FLAGS: u16 = 0x1010;
/// 图标相对 build.rs 的路径：`源码/apps/facula` → `源码/assets`。
const ICO: &str = "../../assets/facula.ico";
const BIN: &str = "facula";

fn main() {
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed={ICO}");
    println!("cargo:rerun-if-changed=build.rs");
    let ico = Path::new(ICO);
    if !ico.is_file() {
        // 只警告不失败：图标缺失不该让整个程序编不出来。
        println!("cargo:warning=图标 {ICO} 不存在，{BIN} 将没有文件图标");
        return;
    }
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR 未设置"));
    match build_res(ico) {
        Ok(bytes) => {
            let res = out_dir.join(format!("{BIN}.res"));
            if let Err(e) = fs::write(&res, &bytes) {
                println!("cargo:warning=写入 {} 失败：{e}", res.display());
                return;
            }
            // 只对这一个 bin 生效：cargo 允许多个 [[bin]] 时逐个注入链接参数。
            println!("cargo:rustc-link-arg-bin={BIN}={}", res.display());
        }
        Err(e) => println!("cargo:warning={ICO} 生成资源失败：{e}"),
    }
}

/// 读 `.ico`，产出一份 `.res`：N 张 RT_ICON + 1 张 RT_GROUP_ICON。
fn build_res(ico: &Path) -> Result<Vec<u8>, String> {
    let data = fs::read(ico).map_err(|e| e.to_string())?;
    let images = parse_ico(&data)?;
    let mut res = Vec::new();
    // `.res` 必须以一条全零的空资源头开场：TYPE/NAME 都是序号 0、长度 0。
    // 少了这 32 字节，link.exe 一律报 LNK1136，与后面内容对不对无关。
    res.extend_from_slice(&resource_entry(0, 0, &[]));
    for (i, img) in images.iter().enumerate() {
        res.extend_from_slice(&resource_entry(RT_ICON, (i + 1) as u16, &img.bytes));
    }
    // 图标组：与 ICONDIR 同结构，但每项 14 字节且末字段是资源 id 而不是文件偏移。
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

/// 只做 `.ico` 拆包：校验魔数，按目录项切出每张图的原始字节。
/// 每张图的字节原样交给 Windows——它认识的格式（BMP/PNG）这里不必理解。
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
        let size =
            u32::from_le_bytes([data[p + 8], data[p + 9], data[p + 10], data[p + 11]]) as usize;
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
/// TYPE / NAME 各占 4 字节：`0xFFFF` + 16 位序号表示"这是整数 ID"，
/// 或用以 0 结尾的 UTF-16 名字。这里只用整数 ID。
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
    debug_assert_eq!(out.len(), 32, "资源头必须正好 32 字节");
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}
