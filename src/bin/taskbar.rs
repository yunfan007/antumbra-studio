//! Windows 任务栏图标：有两件事系统不会替我们做对。
//!
//! 1. **AppUserModelID**。没有它，任务栏按"谁把我拉起来的"分组：从终端、
//!    从资源管理器、从别的宿主进程各算一份，按钮上的图标经常是宿主的那枚，
//!    或者干脆是白纸。给进程一个显式 ID，Windows 才会把我们当成一个独立应用。
//! 2. **ICON_BIG**。`winit` 建窗时设的是小图标；任务栏按钮、Alt+Tab、任务视图
//!    读的是 `WM_SETICON` 的大图标那一档。缺了它，标题栏上有图、任务栏上是空白，
//!    正是"窗口看着正常、任务栏没图标"的典型症状。
//!
//! 两个都用裸 Win32：项目里已经有同样的写法（`single_instance.rs`），
//! 不为这一件事引入新依赖。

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
    fn LoadImageW(
        inst: isize,
        name: *const u16,
        kind: u32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> isize;
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetModuleHandleW(name: *const u16) -> isize;
}

#[cfg(windows)]
const WM_SETICON: u32 = 0x0080;
#[cfg(windows)]
const ICON_SMALL: usize = 0;
#[cfg(windows)]
const ICON_BIG: usize = 1;
/// 小图标第二档（高 DPI 的通知区/标题栏用）。
#[cfg(windows)]
const ICON_SMALL2: usize = 2;
#[cfg(windows)]
const IMAGE_ICON: u32 = 1;
/// 共享句柄：系统自己管生命周期，我们不需要 DestroyIcon，也不会漏。
#[cfg(windows)]
const LR_SHARED: u32 = 0x8000;
/// 图标组在资源段里的 ID，与 `build.rs` 写的 `RT_GROUP_ICON id=1` 对应。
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

/// 给当前进程一个稳定的应用标识。要在建窗之前调用（越早越好）。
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

/// 把 exe 资源段里那枚图标显式塞进窗口的三个档位。
///
/// `title` 是窗口标题：这里用 `FindWindowW` 找自己的窗口，而不是去拿 HWND 句柄——
/// eframe 不把原生句柄交出来，而标题是我们自己设的，知道它比知道句柄容易。
/// 返回 `true` 表示至少大图标设上了。
pub(crate) fn apply_icons(title: &str) -> bool {
    #[cfg(windows)]
    unsafe {
        let t = wide(title);
        let hwnd = FindWindowW(std::ptr::null(), t.as_ptr());
        if hwnd == 0 {
            return false;
        }
        let inst = GetModuleHandleW(std::ptr::null());
        let mut big_ok = false;
        // 大图标：任务栏按钮 / Alt+Tab / 任务视图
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
            big_ok = true;
        }
        // 小图标两档：标题栏与高 DPI 通知区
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
        big_ok
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        false
    }
}

/// 窗口标题只用来 `FindWindowW` 找自己那扇窗。存全局是因为 `IdeApp` 的构造函数
/// 拿不到 main 里算出来的标题，而这个值整个进程只变一次。
static TITLE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// 设上就不再试：每帧 `LoadImageW` 是浪费，而且反复 `WM_SETICON` 会让任务栏闪。
static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// main 里在建窗之前登记标题。
pub(crate) fn request(title: &str) {
    let _ = TITLE.set(title.to_string());
}

/// 每帧调用一次：窗口还没出来就留着下一帧再试，设上之后就是一次原子读。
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
