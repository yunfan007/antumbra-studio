//! `.ico` 拆包：一处实现，构建脚本与运行时共用。
//!
//! 谁需要它：`build.rs` 把图标编进 `pnb.exe` / `antumbra.exe` 的资源段；
//! `icon` 模块在用 `--icon` 给用户程序换图标时又拆一次同一份字节。
//! 两边若各写一份，某天改了一边就只在一条路径上生效，所以解析放在这里，
//! `build.rs` 用 `#[path]` 直接引用本文件（构建脚本不能依赖主 crate）。

/// 一张图：目录项的原样字段 + 原始字节。
pub struct IcoImage {
    pub width: u8,
    pub height: u8,
    pub color_count: u8,
    pub planes: u16,
    pub bit_count: u16,
    pub bytes: Vec<u8>,
}

/// 拆 `.ico`：校验 ICONDIR，按目录项切出每张图的原始字节。
///
/// 每张图（BMP 或 PNG）原样交给 Windows——调用方不需要理解图像编码。
pub fn parse(data: &[u8]) -> Result<Vec<IcoImage>, String> {
    if data.len() < 6 {
        return Err("文件太短，连 ICONDIR 头都不完整".into());
    }
    let reserved = u16::from_le_bytes([data[0], data[1]]);
    let kind = u16::from_le_bytes([data[2], data[3]]);
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    if reserved != 0 || kind != 1 {
        return Err("不是 .ico：ICONDIR 保留位或类型不符".into());
    }
    if count == 0 {
        return Err(".ico 里一张图也没有".into());
    }
    if count > 64 {
        return Err(format!(".ico 声明了 {count} 张图，超出合理上限"));
    }
    let need = 6usize
        .checked_add(count.saturating_mul(16))
        .ok_or_else(|| ".ico 目录项长度溢出".to_string())?;
    if data.len() < need {
        return Err(format!(".ico 目录被截断：需要 {need} 字节，实际 {}", data.len()));
    }
    let mut images = Vec::with_capacity(count);
    for i in 0..count {
        let p = 6 + i * 16;
        let size = u32::from_le_bytes([data[p + 8], data[p + 9], data[p + 10], data[p + 11]]) as usize;
        let offset =
            u32::from_le_bytes([data[p + 12], data[p + 13], data[p + 14], data[p + 15]]) as usize;
        let end = offset
            .checked_add(size)
            .ok_or_else(|| format!("第 {i} 张图偏移溢出"))?;
        if size == 0 || end > data.len() {
            return Err(format!("第 {i} 张图越界（offset={offset} size={size}）"));
        }
        images.push(IcoImage {
            width: data[p],
            height: data[p + 1],
            color_count: data[p + 2],
            planes: u16::from_le_bytes([data[p + 4], data[p + 5]]),
            bit_count: u16::from_le_bytes([data[p + 6], data[p + 7]]),
            bytes: data[offset..end].to_vec(),
        });
    }
    Ok(images)
}

/// 构造 `GRPICONDIR`：与 ICONDIR 同构，但每项 14 字节且用资源 ID 代替偏移。
/// `first_id` 是第 0 张图的 RT_ICON 资源 ID（通常从 1 开始）。
pub fn group_dir(images: &[IcoImage], first_id: u16) -> Vec<u8> {
    let mut group = Vec::with_capacity(6 + images.len() * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // reserved
    group.extend_from_slice(&1u16.to_le_bytes()); // type = 1（图标）
    group.extend_from_slice(&(images.len() as u16).to_le_bytes());
    for (i, img) in images.iter().enumerate() {
        group.push(img.width);
        group.push(img.height);
        group.push(img.color_count);
        group.push(0); // reserved
        group.extend_from_slice(&img.planes.to_le_bytes());
        group.extend_from_slice(&img.bit_count.to_le_bytes());
        group.extend_from_slice(&(img.bytes.len() as u32).to_le_bytes());
        group.extend_from_slice(&(first_id.wrapping_add(i as u16)).to_le_bytes());
    }
    group
}
