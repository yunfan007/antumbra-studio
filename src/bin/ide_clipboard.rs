//! 从 antumbra.rs 拆出的模块（A4）。父模块的私有项对子模块可见，use super::* 直接取。
#![allow(dead_code)]


mod win_clipboard {
    use std::ffi::c_void;
    use std::thread;
    use std::time::Duration;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(hwndnewowner: *mut c_void) -> i32;
        fn GetClipboardData(uformat: u32) -> *mut c_void;
        fn SetClipboardData(uformat: u32, hmem: *mut c_void) -> *mut c_void;
        fn EmptyClipboard() -> i32;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(hmem: *mut c_void) -> *mut c_void;
        fn GlobalLock(hmem: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(hmem: *mut c_void) -> i32;
    }

    const CF_UNICODETEXT: u32 = 13;
    const GMEM_MOVEABLE: u32 = 0x0002;

/// 往系统剪贴板写文本（CF_UNICODETEXT）。
///
/// 剪贴板可能被别的进程占着，所以重试几次再放弃；返回是否真的写成功，
/// 让调用方能提示“复制失败”而不是假装成功。
    pub fn set_text(text: &str) -> bool {
        let units: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut opened = false;
            for _ in 0..6 {
                if OpenClipboard(std::ptr::null_mut()) != 0 {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(12));
            }
            if !opened {
                return false;
            }
            let handle = GlobalAlloc(GMEM_MOVEABLE, units.len() * 2);
            if handle.is_null() {
                CloseClipboard();
                return false;
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                GlobalFree(handle);
                CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(
                units.as_ptr() as *const c_void,
                ptr,
                units.len() * 2,
            );
            let _ = GlobalUnlock(handle);
            if EmptyClipboard() == 0 {
                GlobalFree(handle);
                CloseClipboard();
                return false;
            }
            if SetClipboardData(CF_UNICODETEXT, handle).is_null() {
                GlobalFree(handle);
                CloseClipboard();
                return false;
            }
            // 成功后内存所有权归系统剪贴板，不能再 GlobalFree。
            CloseClipboard();
            true
        }
    }

/// 读系统剪贴板文本。没有文本内容时返回 None。
    pub fn text() -> Option<String> {
        unsafe {
            let mut opened = false;
            for _ in 0..6 {
                if OpenClipboard(std::ptr::null_mut()) != 0 {
                    opened = true;
                    break;
                }
                thread::sleep(Duration::from_millis(12));
            }
            if !opened {
                return None;
            }
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                CloseClipboard();
                return None;
            }
            let ptr = GlobalLock(handle);
            if ptr.is_null() {
                CloseClipboard();
                return None;
            }
            let mut units = Vec::new();
            let mut i = 0usize;
            loop {
                let unit = *(ptr as *const u16).add(i);
                if unit == 0 {
                    break;
                }
                units.push(unit);
                i += 1;
                if i >= 4_000_000 {
                    break;
                }
            }
            let _ = GlobalUnlock(handle);
            CloseClipboard();
            Some(String::from_utf16_lossy(&units))
        }
    }
}

#[cfg(windows)]
pub(crate) fn clipboard_text() -> Option<String> {
    win_clipboard::text()
}

#[cfg(windows)]
pub(crate) fn clipboard_set(text: &str) -> bool {
    win_clipboard::set_text(text)
}

#[cfg(not(windows))]
pub(crate) fn clipboard_set(_text: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub(crate) fn clipboard_text() -> Option<String> {
    None
}
