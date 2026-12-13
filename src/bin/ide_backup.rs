//! 未保存缓冲的落盘备份（IDE 侧）。
//!
//! 目的只有一个：进程被强杀（任务管理器结束、断电、崩溃）时，最后一次编辑不丢。
//! 约定：
//! * 备份写 `<项目根>\.umbra\backup\<键>.bak`，键是原文件绝对路径的 FNV-1a 哈希，
//!   另存一份 `<键>.path` 记原路径——只靠哈希反推不回原文件。
//! * 内容与磁盘一致（或已正常保存）时**立即删掉**备份，正常退出不留垃圾。
//! * 只做整文件快照，不做增量/历史版本：这是"顺手做的保险"，不是版本库。

use std::path::{Path, PathBuf};

/// 备份目录。有项目根时放项目里（跟着项目走），没有就放用户目录。
pub fn backup_dir(root: Option<&Path>) -> PathBuf {
    match root {
        Some(r) => r.join(".umbra").join("backup"),
        None => std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("AntumbraStudio")
            .join("backup"),
    }
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// 原文件路径 → 备份键（不含扩展名）。
pub fn key(src: &Path) -> String {
    format!("{:016x}", fnv1a(src.to_string_lossy().as_bytes()))
}

fn paths(dir: &Path, src: &Path) -> (PathBuf, PathBuf) {
    let k = key(src);
    (dir.join(format!("{k}.bak")), dir.join(format!("{k}.path")))
}

/// 写入/覆盖备份。内容为空也算有效状态（用户把文件清空了）。
pub fn write(dir: &Path, src: &Path, text: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let (bak, meta) = paths(dir, src);
    // 先写 tmp 再改名：半截文件比没有更危险（会被当成"最后编辑内容"恢复）。
    let tmp = bak.with_extension("bak.tmp");
    std::fs::write(&tmp, text.as_bytes())?;
    std::fs::rename(&tmp, &bak)?;
    std::fs::write(&meta, src.to_string_lossy().as_bytes())?;
    Ok(())
}

/// 删除备份（正常保存后、或与磁盘一致时）。
pub fn remove(dir: &Path, src: &Path) {
    let (bak, meta) = paths(dir, src);
    let _ = std::fs::remove_file(bak);
    let _ = std::fs::remove_file(meta);
}

/// 列出所有残留备份：`(备份文件, 原文件, 内容)`。原路径文件缺失/损坏的条目直接跳过。
pub fn list(dir: &Path) -> Vec<(PathBuf, PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for e in rd.flatten() {
        let bak = e.path();
        if bak.extension().and_then(|x| x.to_str()) != Some("bak") {
            continue;
        }
        let meta = bak.with_extension("path");
        let Ok(src_s) = std::fs::read_to_string(&meta) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&bak) else {
            continue;
        };
        out.push((bak, PathBuf::from(src_s.trim_end_matches(['\r', '\n'])), text));
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// 与磁盘内容比对：一致说明这份备份没有价值（文件已存过），可以删。
pub fn same_as_disk(src: &Path, text: &str) -> bool {
    match std::fs::read_to_string(src) {
        Ok(on_disk) => on_disk == text,
        // 原文件没了（新建未保存/被删）：备份就是唯一副本，必须保留。
        Err(_) => false,
    }
}

