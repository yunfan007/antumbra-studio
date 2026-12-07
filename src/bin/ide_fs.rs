//! 用户文件的落盘工具。
//!
//! IDE 里所有“改写用户源码 / 工程文件”的地方都走这里：先写同目录临时文件，
//! 再改名覆盖。中途断电、崩溃、被杀进程，最坏留下一个 `.tmp<pid>`，
//! 不会把源文件截成半截——这是编辑器最不该犯的错。

use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;

/// 原子写文本。
pub(crate) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    write_atomic_bytes(path, text.as_bytes())
}

/// 原子写字节。截图之类二进制产物也走同一条路。
pub(crate) fn write_atomic_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "source".into());
    let tmp = path.with_file_name(format!("{name}.tmp{}", std::process::id()));
    {
        let mut file = fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        // 不 fsync 的话，断电后 rename 完成、内容却可能还是空的。
        // 源码文件就几 KB，这点代价换来“要么旧版、要么新版”。
        file.sync_all()?;
    }
    // Windows 上杀毒软件 / 索引器会短暂占着目标文件，`rename` 偶尔报
    // “拒绝访问”。重试几次比直接告诉用户“保存失败”有用得多。
    let mut last = None;
    for attempt in 0..6 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                if attempt < 5 {
                    std::thread::sleep(std::time::Duration::from_millis(10 * (attempt + 1)));
                }
            }
        }
    }
    let _ = fs::remove_file(&tmp);
    Err(last.unwrap_or_else(|| io::Error::other("rename failed")))
}

/// 文件指纹：mtime 毫秒 + 字节数。够用来发现“IDE 外被改过”，又不必读全文。
pub(crate) fn stamp(path: &Path) -> Option<(u64, u64)> {
    let meta = fs::metadata(path).ok()?;
    let ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Some((ms, meta.len()))
}
