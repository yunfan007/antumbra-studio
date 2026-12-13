//! ZIP 打包/解包（host 侧实现）。
//!
//! 只做 ZIP 需要的两件事：容器读写与 deflate。压缩用 `miniz_oxide` 的裸 deflate，
//! 与 PKZIP 的 method 8 完全一致；解包同时支持 store(0) 与 deflate(8)。
//!
//! 安全边界与 Coffer 一致：先校验条目名（拒绝绝对路径、盘符、`..` 分量），
//! 再解析出目标路径，最后确认目标仍在输出目录之内；任何一步不成立就整包失败，
//! 不会出现“解了一半才发现是穿越包”的状态。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;

/// ZIP 错误：不是 ZIP 文件。
pub const E_IO: u32 = 1;
/// ZIP 错误：文件损坏（CRC 或结构校验失败）。
pub const E_FORMAT: u32 = 2;
/// ZIP 错误：条目不存在。
pub const E_CANCELLED: u32 = 5;
/// ZIP 错误：解压后的大小超过调用方给的上限。
pub const E_UNSAFE: u32 = 8;

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xffff_ffffu32;
    for b in data {
        crc = table[((crc ^ *b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// 由系统时间换算 MS-DOS 时间/日期（zip 头里的传统字段）。
fn dos_stamp(t: std::time::SystemTime) -> (u16, u16) {
    let secs = t
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // 民用历反算：以 1970-01-01 为原点，按 400 年周期折算。
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let date = (((year - 1980).max(0) as u16) << 9) | ((m as u16) << 5) | d as u16;
    let time = ((hour as u16) << 11) | ((minute as u16) << 5) | ((second / 2) as u16);
    (time, date)
}

struct Entry {
    name: String,
    method: u16,
    crc: u32,
    comp_size: u64,
    uncomp_size: u64,
    offset: u64,
}

fn collect(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for item in fs::read_dir(dir)? {
        let item = item?;
        let path = item.path();
        let meta = item.metadata()?;
        if meta.is_dir() {
            collect(&path, base, out)?;
        } else if meta.is_file() {
            out.push(path);
        }
    }
    let _ = base;
    Ok(())
}

/// 打包整个目录（含子目录）。`progress(done, total)` 按文件计数。
pub fn pack(
    src_dir: &str,
    zip_path: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), u32> {
    let root = Path::new(src_dir);
    let mut files = Vec::new();
    collect(root, root, &mut files).map_err(|_| E_IO)?;
    files.sort();
    let total = files.len() as u64;

    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();

    for (idx, path) in files.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(E_CANCELLED);
        }
        let rel = path
            .strip_prefix(root)
            .map_err(|_| E_IO)?
            .to_string_lossy()
            .replace('\\', "/");
        let mut data = Vec::new();
        File::open(path)
            .and_then(|mut f| f.read_to_end(&mut data))
            .map_err(|_| E_IO)?;
        let crc = crc32(&data);
        let deflated = miniz_oxide::deflate::compress_to_vec(&data, 6);
        let (method, payload) = if deflated.len() + 16 < data.len() {
            (8u16, deflated)
        } else {
            (0u16, data.clone())
        };
        let (time, date) = dos_stamp(
            fs::metadata(path)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::now()),
        );
        let name = rel.as_bytes();
        let offset = out.len() as u64;

        push_u32(&mut out, LOCAL_SIG);
        push_u16(&mut out, 20);
        push_u16(&mut out, 0x0800);
        push_u16(&mut out, method);
        push_u16(&mut out, time);
        push_u16(&mut out, date);
        push_u32(&mut out, crc);
        push_u32(&mut out, payload.len() as u32);
        push_u32(&mut out, data.len() as u32);
        push_u16(&mut out, name.len() as u16);
        push_u16(&mut out, 0);
        out.extend_from_slice(name);
        out.extend_from_slice(&payload);

        push_u32(&mut central, CENTRAL_SIG);
        push_u16(&mut central, 20);
        push_u16(&mut central, 20);
        push_u16(&mut central, 0x0800);
        push_u16(&mut central, method);
        push_u16(&mut central, time);
        push_u16(&mut central, date);
        push_u32(&mut central, crc);
        push_u32(&mut central, payload.len() as u32);
        push_u32(&mut central, data.len() as u32);
        push_u16(&mut central, name.len() as u16);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u16(&mut central, 0);
        push_u32(&mut central, 0);
        push_u32(&mut central, offset as u32);
        central.extend_from_slice(name);

        progress(idx as u64 + 1, total.max(1));
    }

    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    push_u32(&mut out, EOCD_SIG);
    push_u16(&mut out, 0);
    push_u16(&mut out, 0);
    push_u16(&mut out, total as u16);
    push_u16(&mut out, total as u16);
    push_u32(&mut out, cd_size);
    push_u32(&mut out, cd_offset);
    push_u16(&mut out, 0);

    // 输出目录可能还没建（用户直接填了一个新路径），先补上再写，
    // 否则 File::create 只会回 E_IO，界面上看起来像“格式不对”。
    if let Some(parent) = Path::new(zip_path).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let mut f = File::create(zip_path).map_err(|_| E_IO)?;
    f.write_all(&out).map_err(|_| E_IO)?;
    f.flush().map_err(|_| E_IO)?;
    Ok(())
}

fn push_u16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn push_u32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn read_u16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn read_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn parse_entries(bytes: &[u8]) -> Result<Vec<Entry>, u32> {
    // 从尾部找 EOCD（注释最长 65535 字节，所以只回看 65557）。
    let tail_start = bytes.len().saturating_sub(65_557);
    let mut eocd = None;
    let mut at = bytes.len().saturating_sub(22);
    loop {
        if at >= tail_start && bytes.len() >= at + 22 && read_u32(bytes, at) == EOCD_SIG {
            eocd = Some(at);
            break;
        }
        if at <= tail_start {
            break;
        }
        at -= 1;
    }
    let eocd = eocd.ok_or(E_FORMAT)?;
    let count = read_u16(bytes, eocd + 10) as usize;
    let cd_size = read_u32(bytes, eocd + 12) as usize;
    let cd_offset = read_u32(bytes, eocd + 16) as usize;
    if cd_offset + cd_size > bytes.len() {
        return Err(E_FORMAT);
    }

    let mut entries = Vec::with_capacity(count);
    let mut p = cd_offset;
    for _ in 0..count {
        if p + 46 > bytes.len() || read_u32(bytes, p) != CENTRAL_SIG {
            return Err(E_FORMAT);
        }
        let flags = read_u16(bytes, p + 8);
        if flags & 0x0001 != 0 {
            return Err(E_FORMAT); // 加密条目不支持
        }
        let method = read_u16(bytes, p + 10);
        let crc = read_u32(bytes, p + 16);
        let comp_size = read_u32(bytes, p + 20) as u64;
        let uncomp_size = read_u32(bytes, p + 24) as u64;
        let name_len = read_u16(bytes, p + 28) as usize;
        let extra_len = read_u16(bytes, p + 30) as usize;
        let comment_len = read_u16(bytes, p + 32) as usize;
        let offset = read_u32(bytes, p + 42) as u64;
        if p + 46 + name_len > bytes.len() {
            return Err(E_FORMAT);
        }
        let name = String::from_utf8_lossy(&bytes[p + 46..p + 46 + name_len]).into_owned();
        entries.push(Entry {
            name,
            method,
            crc,
            comp_size,
            uncomp_size,
            offset,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// 条目名安全校验：拒绝绝对路径、盘符、`..` 分量与空名。
fn safe_relative(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('\0') {
        return None;
    }
    let norm = name.replace('\\', "/");
    if norm.starts_with('/') || norm.contains(':') {
        return None;
    }
    let candidate = Path::new(&norm);
    for c in candidate.components() {
        match c {
            Component::Normal(_) => {}
            _ => return None,
        }
    }
    Some(candidate.to_path_buf())
}

/// 列出一个 ZIP 的条目（名字 + 压缩前后大小）。只读中央目录，不碰数据区。
pub fn list(zip_path: &str) -> Result<Vec<String>, u32> {
    let mut bytes = Vec::new();
    File::open(zip_path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
        .map_err(|_| E_IO)?;
    let entries = parse_entries(&bytes)?;
    Ok(entries
        .into_iter()
        .filter(|e| !e.name.ends_with('/'))
        .map(|e| e.name)
        .collect())
}

/// 解包。落盘前先做全量名字校验，任何一个不安全就整包失败。
///
/// 两步走：先整包解到输出目录下的临时子目录（CRC 全部校验通过），
/// 再逐条合并进目标目录；这样中途坏包不会在目标目录留下半截文件。
/// `overwrite` 为假时同名文件自动改名（`a (1).txt`），与原版一致。
pub fn unpack(
    zip_path: &str,
    out_dir: &str,
    overwrite: bool,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<(), u32> {
    let mut bytes = Vec::new();
    File::open(zip_path)
        .and_then(|mut f| f.read_to_end(&mut bytes))
        .map_err(|_| E_IO)?;
    let entries = parse_entries(&bytes)?;

    let root = Path::new(out_dir);
    let mut plan: Vec<(PathBuf, &Entry)> = Vec::new();
    for e in &entries {
        if e.name.ends_with('/') {
            continue;
        }
        let rel = safe_relative(&e.name).ok_or(E_UNSAFE)?;
        let dest = root.join(&rel);
        // 双保险：拼接后的路径必须仍在输出目录下。
        if !dest.starts_with(root) {
            return Err(E_UNSAFE);
        }
        plan.push((rel, e));
    }
    fs::create_dir_all(root).map_err(|_| E_IO)?;

    // 临时区放在目标目录内，保证最后一步是同一卷上的 rename 而不是跨卷复制。
    let stage = root.join(format!(
        ".cfr-stage-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let total = plan.len() as u64;
    let outcome = (|| -> Result<(), u32> {
        for (idx, (rel, e)) in plan.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(E_CANCELLED);
            }
            let at = e.offset as usize;
            if at + 30 > bytes.len() || read_u32(&bytes, at) != LOCAL_SIG {
                return Err(E_FORMAT);
            }
            let name_len = read_u16(&bytes, at + 26) as usize;
            let extra_len = read_u16(&bytes, at + 28) as usize;
            let data_at = at + 30 + name_len + extra_len;
            let data_end = data_at + e.comp_size as usize;
            if data_end > bytes.len() {
                return Err(E_FORMAT);
            }
            let raw = &bytes[data_at..data_end];
            let data = match e.method {
                0 => raw.to_vec(),
                8 => {
                    // 头里的 uncomp_size 也是不可信输入：先拒绝离谱的声明值，
                    // 再把它作为解压上限，避免压缩比极高的条目把进程撑爆。
                    const MAX_UNCOMP: u64 = 2 * 1024 * 1024 * 1024;
                    if e.uncomp_size > MAX_UNCOMP {
                        return Err(E_FORMAT);
                    }
                    miniz_oxide::inflate::decompress_to_vec_with_limit(
                        raw,
                        e.uncomp_size as usize,
                    )
                    .map_err(|_| E_FORMAT)?
                }
                _ => return Err(E_FORMAT),
            };
            if crc32(&data) != e.crc || data.len() as u64 != e.uncomp_size {
                return Err(E_FORMAT);
            }
            let staged = stage.join(rel);
            if let Some(parent) = staged.parent() {
                fs::create_dir_all(parent).map_err(|_| E_IO)?;
            }
            File::create(&staged)
                .and_then(|mut f| f.write_all(&data))
                .map_err(|_| E_IO)?;
            // 解压阶段占 90%，合并阶段补最后 10%。
            progress(((idx as u64 + 1) * 90) / total.max(1), 100);
        }

        for (i, (rel, _)) in plan.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(E_CANCELLED);
            }
            let staged = stage.join(rel);
            let target = if overwrite {
                root.join(rel)
            } else {
                unique_path(&root.join(rel))
            };
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|_| E_IO)?;
            }
            if fs::rename(&staged, &target).is_err() {
                // rename 失败（极少数被安全软件锁住的情况）退回复制。
                fs::copy(&staged, &target).map_err(|_| E_IO)?;
                let _ = fs::remove_file(&staged);
            }
            progress(90 + ((i as u64 + 1) * 10) / plan.len().max(1) as u64, 100);
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&stage);
    outcome
}

/// 同名时按 `名字 (n).扩展名` 找一个空位，保留原扩展名。
fn unique_path(dest: &Path) -> PathBuf {
    if !dest.exists() {
        return dest.to_path_buf();
    }
    let dir = dest.parent().unwrap_or(Path::new("."));
    let stem = dest
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = dest
        .extension()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut n = 1u32;
    loop {
        let name = if ext.is_empty() {
            format!("{stem} ({n})")
        } else {
            format!("{stem} ({n}).{ext}")
        };
        let candidate = dir.join(name);
        if !candidate.exists() {
            return candidate;
        }
        n += 1;
        if n > 100_000 {
            return candidate;
        }
    }
}
