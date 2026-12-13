//! 崩溃报告（IDE 侧）。默认只写本地，永不联网。
//!
//! 三个约定：
//! 1. 报告落在 `%LOCALAPPDATA%\AntumbraStudio\crashes\<时间戳>.log`，纯文本，可读可 grep。
//! 2. 报告里的"最近操作"来自一个固定 20 条的环形缓冲，只在关键动作处记一行，
//!    不做全量埋点——埋点成本一高就没人愿意维护。
//! 3. 导出用系统自带的压缩（PowerShell `Compress-Archive`），不为此引入压缩库。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// 环形缓冲容量：够看清"崩之前人在干什么"，又不至于让报告变成流水账。
const RECENT_OPS: usize = 20;

static OPS: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static OPEN_FILES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// 崩溃报告目录。
pub fn crash_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("AntumbraStudio").join("crashes")
}

/// 记一条操作。时间戳只到秒，够用且省事。
pub fn note_op(msg: impl Into<String>) {
    let stamp = local_hms();
    let line = format!("{stamp} {}", msg.into());
    if let Ok(mut q) = OPS.lock() {
        if q.len() >= RECENT_OPS {
            q.pop_front();
        }
        q.push_back(line);
    }
}

/// 记一个"当前打开的文件"。重复记录要能识别，所以先查重。
pub fn note_file(path: &Path) {
    let s = path.display().to_string();
    if let Ok(mut v) = OPEN_FILES.lock() {
        if !v.iter().any(|x| x == &s) {
            v.push(s);
        }
    }
}

/// 文件关闭/项目切换时清空，避免报告里列出早就关掉的旧文件。
pub fn clear_files() {
    if let Ok(mut v) = OPEN_FILES.lock() {
        v.clear();
    }
}

fn hms_from(secs: u64) -> String {
    let h = (secs / 3600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn local_hms() -> String {
    // 用 SystemTime 推当地时分秒需要时区库；这里只用 UTC 偏移近似不行，
    // 所以退一步：取进程启动以来的时钟（std 没有本地时区），显示成 UTC。
    // 报告的落盘文件名用 Unix 秒，排序不受影响。
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("UTC{}", hms_from(secs))
}

fn build_report(info: &std::panic::PanicHookInfo<'_>) -> String {
    let mut s = String::new();
    s.push_str("Penumbra / Antumbra Studio 崩溃报告\n");
    s.push_str("====================================\n\n");
    s.push_str(&format!("版本         : {}\n", env!("CARGO_PKG_VERSION")));
    s.push_str(&format!("程序         : antumbra.exe\n"));
    s.push_str(&format!("目标         : {}-{}\n", std::env::consts::ARCH, std::env::consts::OS));
    s.push_str(&format!(
        "提交哈希     : {}\n",
        option_env!("PNB_GIT_SHA").unwrap_or("（构建时未写入）")
    ));
    s.push_str(&format!("时间(Unix秒) : {}\n", unix_now()));
    s.push_str(&format!("时间(UTC)    : {}\n", local_hms()));
    s.push_str(&format!("当前目录     : {}\n", std::env::current_dir().map(|p| p.display().to_string()).unwrap_or_else(|_| "?".into())));

    s.push_str("\n--- panic ---\n");
    let msg = info.to_string();
    s.push_str(&format!("{msg}\n"));
    if let Some(loc) = info.location() {
        s.push_str(&format!("位置         : {}:{}:{}\n", loc.file(), loc.line(), loc.column()));
    }

    s.push_str("\n--- 打开的文件 ---\n");
    match OPEN_FILES.lock() {
        Ok(v) if v.is_empty() => s.push_str("（无）\n"),
        Ok(v) => {
            for f in v.iter() {
                s.push_str(&format!("{f}\n"));
            }
        }
        Err(_) => s.push_str("（读取失败：锁中毒）\n"),
    }

    s.push_str("\n--- 最近 20 条操作（旧 → 新） ---\n");
    match OPS.lock() {
        Ok(q) if q.is_empty() => s.push_str("（无）\n"),
        Ok(q) => {
            for op in q.iter() {
                s.push_str(&format!("{op}\n"));
            }
        }
        Err(_) => s.push_str("（读取失败：锁中毒）\n"),
    }

    s.push_str("\n--- 调用栈 ---\n");
    let bt = std::backtrace::Backtrace::force_capture();
    s.push_str(&format!("{bt}\n"));
    s
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 装 panic 钩子。可重复调用（`set_hook` 会覆盖上一次）。
pub fn install() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // 先落盘，再交回默认钩子打印到 stderr——顺序不能反，
        // 默认钩子之后进程可能立刻 abort（panic=abort 时）。
        if let Err(e) = write_report(info) {
            eprintln!("[崩溃报告] 写入失败：{e}");
        }
        default(info);
    }));
}

fn write_report(info: &std::panic::PanicHookInfo<'_>) -> std::io::Result<PathBuf> {
    let dir = crash_dir();
    std::fs::create_dir_all(&dir)?;
    let ts = unix_now();
    let path = dir.join(format!("{ts}.log"));
    std::fs::write(&path, build_report(info))?;
    Ok(path)
}

/// 列本地报告，新 → 旧。
pub fn list_reports() -> Vec<(PathBuf, u64, String)> {
    let dir = crash_dir();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("log") {
            continue;
        }
        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
        let stamp = p
            .file_stem()
            .and_then(|x| x.to_str())
            .unwrap_or("?")
            .to_string();
        out.push((p, size, stamp));
    }
    out.sort_by(|a, b| b.2.cmp(&a.2));
    out
}

/// 把全部报告打成一个 zip，返回 zip 路径。用系统自带压缩，不引依赖。
pub fn export_zip(dest: &Path) -> Result<PathBuf, String> {
    let dir = crash_dir();
    if !dir.is_dir() {
        return Err("还没有任何崩溃报告".into());
    }
    let count = list_reports().len();
    if count == 0 {
        return Err("还没有任何崩溃报告".into());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
    }
    let script = format!(
        "Compress-Archive -Path '{}' -DestinationPath '{}' -Force",
        dir.display(),
        dest.display()
    );
    let out = std::process::Command::new("pwsh")
        .arg("-NoProfile")
        .arg("-NonInteractive")
        .arg("-Command")
        .arg(script)
        .output()
        .map_err(|e| format!("调用 pwsh 失败：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("压缩失败：{}", err.trim()));
    }
    if !dest.is_file() {
        return Err("压缩命令返回成功但没见到产物".into());
    }
    Ok(dest.to_path_buf())
}

