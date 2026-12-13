//! 单实例（C14）：双击文件时不再新起一个进程，而是交给已开的窗口。
//!
//! 做法刻意保持"零 IPC 依赖"：
//! 1. 启动时抢一个命名互斥体（`CreateMutexW`）。抢不到说明已经有一个在跑。
//! 2. 后来者把"要打开的文件"写进 `%LOCALAPPDATA%\Antumbra\open-request.txt`，把自己前台叫起来，然后退出。
//! 3. 已在跑的那个每 400 ms 看一眼请求文件，有就读走并删掉。
//!
//! 为什么不用窗口消息 / 命名管道：转发的是一个路径，冲突概率极低；请求文件让"对方正在忙"
//! 这种情况天然安全（下个 tick 再读），也不需要为一次双击引入一条常驻消息循环。

use std::path::PathBuf;

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(attrs: *const core::ffi::c_void, initial: i32, name: *const u16) -> isize;
    fn GetLastError() -> u32;
    fn CloseHandle(handle: isize) -> i32;
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn ShowWindow(handle: isize, cmd: i32) -> i32;
    fn SetForegroundWindow(handle: isize) -> i32;
}

const ERROR_ALREADY_EXISTS: u32 = 183;
const MUTEX_NAME: &str = "Local\\AntumbraStudio.SingleInstance";
/// `SW_RESTORE`：窗口最小化时先还原，再抢前台。
const SW_RESTORE: i32 = 9;

/// 互斥体句柄的守卫：活到进程结束，进程退出时系统自动释放。
pub(crate) struct Guard {
    #[cfg(windows)]
    handle: isize,
}

impl Drop for Guard {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            if self.handle != 0 {
                CloseHandle(self.handle);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 抢单实例权。`Some` = 自己是唯一实例；`None` = 已经有一个在跑。
pub(crate) fn claim() -> Option<Guard> {
    #[cfg(not(windows))]
    {
        // 非 Windows 平台先不做单实例：用文件锁要处理"崩溃残留"，收益不抵复杂度。
        Some(Guard {})
    }
    #[cfg(windows)]
    {
        let name = wide(MUTEX_NAME);
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle == 0 {
            // 建不出来就当作唯一实例：宁可多开一个窗口，也不要让程序起不来。
            return Some(Guard { handle: 0 });
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                CloseHandle(handle);
            }
            return None;
        }
        Some(Guard { handle })
    }
}

fn request_path() -> PathBuf {
    let root = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    root.join("Antumbra").join("open-request.txt")
}

/// 后来者用：把要打开的文件塞给已在跑的实例。
pub(crate) fn forward(path: Option<&PathBuf>) -> bool {
    let Some(path) = path else {
        return false;
    };
    let target = request_path();
    if let Some(dir) = target.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(&target, path.display().to_string()).is_ok()
}

/// 已在跑的那个用：读走请求（读完即删，避免重复打开）。
pub(crate) fn take_request() -> Option<PathBuf> {
    let target = request_path();
    let text = std::fs::read_to_string(&target).ok()?;
    let _ = std::fs::remove_file(&target);
    let text = text.trim().trim_matches('"').trim().to_string();
    if text.is_empty() {
        return None;
    }
    let path = PathBuf::from(text);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// 后来者用：把已开的窗口叫到前台。失败无声——抢前台在 Windows 上本来就可能被拒。
pub(crate) fn focus_existing() {
    #[cfg(windows)]
    unsafe {
        let title = wide(super::APP_NAME);
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd != 0 {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
    }
}
