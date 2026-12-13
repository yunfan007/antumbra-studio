//! Windows 任务栏图标：Facula 与 Antumbra / kc 是同一类问题，解法也同一套。
//!
//! 1. **AppUserModelID**：不给显式 ID，任务栏按"谁把我拉起来的"分组，
//!    按钮上的图标经常变成宿主的，或者空白。
//! 2. **ICON_BIG**：任务栏按钮、Alt+Tab、任务视图读的是 `WM_SETICON` 的
//!    大图标那一档。`winit` 建窗时设的那份在部分外壳下不够，必须显式再设一次。
//!
//! 窗口图标本身由 `gui::run` 里的 `with_icon` 提供（像素来自 `assets/facula-128.rgba`）；
//! 这里只负责"让 Windows 认这扇窗是个独立应用，并且三个档位都有图"。

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn SetCurrentProcessExplicitAppUserModelID(app_id: *const u16) -> i32;
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    fn SendMessageW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    fn LoadImageW(inst: isize, name: *const u16, kind: u32, cx: i32, cy: i32, flags: u32) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> isize;
}

#[cfg(windows)]
const WM_SETICON: u32 = 0x0080;
#[cfg(windows)]
const ICON_SMALL: usize = 0;
#[cfg(windows)]
const ICON_BIG: usize = 1;
#[cfg(windows)]
const ICON_SMALL2: usize = 2;
#[cfg(windows)]
const IMAGE_ICON: u32 = 1;
#[cfg(windows)]
const LR_SHARED: u32 = 0x8000;
/// 图标组 ID，与 `build.rs` 写的 `RT_GROUP_ICON id=1` 一致。
#[cfg(windows)]
const ICON_RESOURCE_ID: usize = 1;
#[cfg(windows)]
const SM_CXICON: i32 = 11;
#[cfg(windows)]
const SM_CYICON: i32 = 12;
#[cfg(windows)]
const SM_CXSMICON: i32 = 49;
#[cfg(windows)]
const SM_CYSMICON: i32 = 50;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 给进程一个稳定的应用标识，要在建窗之前调用。
pub(crate) fn set_app_id(id: &str) {
    #[cfg(windows)]
    unsafe {
        let w = wide(id);
        let _ = SetCurrentProcessExplicitAppUserModelID(w.as_ptr());
    }
    #[cfg(not(windows))]
    {
        let _ = id;
    }
}

/// 把 exe 资源段里的图标塞进窗口三个档位，返回大图标是否设上。
pub(crate) fn apply_icons(title: &str) -> bool {
    #[cfg(windows)]
    unsafe {
        let t = wide(title);
        let hwnd = FindWindowW(std::ptr::null(), t.as_ptr());
        if hwnd == 0 {
            return false;
        }
        let inst = GetModuleHandleW(std::ptr::null());
        let mut ok = false;
        let big = LoadImageW(
            inst,
            ICON_RESOURCE_ID as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_SHARED,
        );
        if big != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG, big);
            ok = true;
        }
        let small = LoadImageW(
            inst,
            ICON_RESOURCE_ID as *const u16,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        if small != 0 {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL, small);
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL2, small);
        }
        ok
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        false
    }
}

static TITLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 建窗之前登记标题（`FindWindowW` 靠它找自己那扇窗）。
pub(crate) fn request(title: &str) {
    let _ = TITLE.set(title.to_string());
}

/// 每帧一次：首帧窗口还没建好就留到下一帧；设上之后只剩一次原子读。
pub(crate) fn tick() {
    use std::sync::atomic::Ordering;
    if DONE.load(Ordering::Relaxed) {
        return;
    }
    let Some(title) = TITLE.get() else {
        return;
    };
    if apply_icons(title) {
        DONE.store(true, Ordering::Relaxed);
    }
}
