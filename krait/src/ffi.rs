//! 11 章：外部调用（FFI）。
//!
//! 只做规范里写死的那几件事：按 space 名找库、按符号名找函数、按宽度表转换参数、
//! `[errno]` 非零转 OSError。不读头文件、不做隐式转换、不猜调用约定。

use std::collections::HashMap;
use std::sync::Mutex;

use crate::umbx::*;

static CACHE: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

#[cfg(windows)]
mod sys {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn LoadLibraryA(name: *const u8) -> *mut core::ffi::c_void;
        pub fn GetProcAddress(module: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
    }

    pub unsafe fn load(p: *const u8) -> *mut core::ffi::c_void {
        LoadLibraryA(p)
    }

    pub unsafe fn get(m: *mut core::ffi::c_void, n: *const u8) -> *mut core::ffi::c_void {
        GetProcAddress(m, n)
    }
}

#[cfg(not(windows))]
mod sys {
    extern "C" {
        pub fn dlopen(path: *const u8, mode: i32) -> *mut core::ffi::c_void;
        pub fn dlsym(handle: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
    }
    pub const RTLD_NOW: i32 = 2;

    pub unsafe fn load(p: *const u8) -> *mut core::ffi::c_void {
        dlopen(p, RTLD_NOW)
    }

    pub unsafe fn get(m: *mut core::ffi::c_void, n: *const u8) -> *mut core::ffi::c_void {
        dlsym(m, n)
    }
}

/// 11.1：库名就是 space 名。Windows 先试 `名字.dll` 再试原名；其他平台按 lib 前缀。
pub fn module(lib: &str) -> Result<usize, String> {
    let mut guard = CACHE.lock().map_err(|_| "FFI 缓存锁坏了".to_string())?;
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(h) = cache.get(lib) {
        return Ok(*h);
    }
    let mut names = Vec::new();
    #[cfg(windows)]
    {
        names.push(format!("{lib}.dll"));
        names.push(lib.to_string());
        names.push(format!("{lib}.DLL"));
    }
    #[cfg(not(windows))]
    {
        if lib.contains(".so") {
            names.push(lib.to_string());
        } else {
            names.push(format!("lib{lib}.so"));
            names.push(format!("lib{lib}.so.6"));
            names.push(lib.to_string());
        }
    }
    for n in &names {
        let mut c = n.clone().into_bytes();
        c.push(0);
        let h = unsafe { sys::load(c.as_ptr()) };
        if !h.is_null() {
            let h = h as usize;
            cache.insert(lib.to_string(), h);
            return Ok(h);
        }
    }
    Err(format!("找不到外部库 `{lib}`（试过 {}）", names.join(", ")))
}

pub fn symbol(lib: &str, name: &str) -> Result<usize, String> {
    let m = module(lib)?;
    let mut c = name.as_bytes().to_vec();
    c.push(0);
    let p = unsafe { sys::get(m as *mut core::ffi::c_void, c.as_ptr()) };
    if p.is_null() {
        return Err(format!("`{lib}` 里没有导出符号 `{name}`"));
    }
    Ok(p as usize)
}

/// 整数 / 指针参数（Windows x64 走 RCX,RDX,R8,R9；ARM64 与 SysV 由编译器安排）。
/// 超过 6 个参数的情况按规范建议改成传结构体指针，这里直接报错，不猜栈布局。
///
/// # Safety
///
/// 调用方必须保证 `f` 是目标库里真实存在的函数入口，且该函数的形参个数、
/// 整数/指针宽度与 `a` 的含义一致；`a` 里若是 `WStr`/结构体指针，
/// 指向的内存必须在调用期间一直有效。签名不匹配的调用会踩坏栈，这是 unsafe 的由来。
pub unsafe fn call_int(f: usize, a: &[u64]) -> u64 {
    let g = |i: usize| a.get(i).copied().unwrap_or(0);
    match a.len() {
        0 => (std::mem::transmute::<usize, extern "system" fn() -> u64>(f))(),
        1 => (std::mem::transmute::<usize, extern "system" fn(u64) -> u64>(f))(g(0)),
        2 => (std::mem::transmute::<usize, extern "system" fn(u64, u64) -> u64>(f))(g(0), g(1)),
        3 => (std::mem::transmute::<usize, extern "system" fn(u64, u64, u64) -> u64>(f))(
            g(0),
            g(1),
            g(2),
        ),
        4 => (std::mem::transmute::<usize, extern "system" fn(u64, u64, u64, u64) -> u64>(f))(
            g(0),
            g(1),
            g(2),
            g(3),
        ),
        // 11.2：sret 会在实参前面多一个隐藏缓冲区指针，5..8 个参数在 x64 上
        // 本来就走栈（前 4 个在 RCX,RDX,R8,R9），用同序函数指针直接调即可。
        5..=8 => {
            type F8 = extern "system" fn(u64, u64, u64, u64, u64, u64, u64, u64) -> u64;
            let f8: F8 = std::mem::transmute(f);
            f8(g(0), g(1), g(2), g(3), g(4), g(5), g(6), g(7))
        }
        _ => panic!("外部调用参数超过 8 个：改成传结构体指针（11.4）"),
    }
}

/// # Safety
///
/// `f` 必须是真的、接受四个 `f64` 参数的函数入口；`a` 的前四项按序传给
/// xmm0..xmm3，少于四项时补 0.0。签名不符会读到错误的寄存器。
pub unsafe fn call_float(f: usize, a: &[f64]) -> f64 {
    let f: extern "system" fn(f64, f64, f64, f64) -> f64 = std::mem::transmute(f);
    let g = |i: usize| a.get(i).copied().unwrap_or(0.0);
    f(g(0), g(1), g(2), g(3))
}

/// # Safety
///
/// `p` 必须是 0，或指向一个以 UTF-16 双字节 0 结尾、可读且长度有限的可读缓冲区。
/// 传野指针会直接读违例；这里最多读 2^20 个码元就停，不会无限扫。
pub unsafe fn read_wstr(p: usize) -> String {
    if p == 0 {
        return String::new();
    }
    let mut n = 0usize;
    let base = p as *const u16;
    while *base.add(n) != 0 {
        n += 1;
        if n > 1 << 20 {
            break;
        }
    }
    let s = std::slice::from_raw_parts(base, n);
    String::from_utf16_lossy(s)
}

/// # Safety
///
/// `p` 必须是 0，或指向一个以单字节 0 结尾的可读字符串；非 UTF-8 字节按
/// 宽松方式解码，不会 panic，但读到未映射的内存会访问违例。
pub unsafe fn read_cstr(p: usize) -> String {
    if p == 0 {
        return String::new();
    }
    let mut n = 0usize;
    let base = p as *const u8;
    while *base.add(n) != 0 {
        n += 1;
        if n > 1 << 20 {
            break;
        }
    }
    String::from_utf8_lossy(std::slice::from_raw_parts(base, n)).to_string()
}

/// 参数的暂存区：宽字符串 / C 字符串的缓冲区必须在调用期间活着。
#[derive(Default)]
pub struct Keep {
    wide: Vec<Vec<u16>>,
    narrow: Vec<Vec<u8>>,
    /// 11.2：>8 字节的结构体按 MS x64 ABI 传的是"指向副本的指针"，副本要活到调用结束
    bufs: Vec<std::rc::Rc<Vec<u8>>>,
}

impl Keep {
    /// 11.2：结构体副本的地址（ABI 要求 caller 分配、被调方只读）
    pub fn buf(&mut self, b: std::rc::Rc<Vec<u8>>) -> u64 {
        let p = b.as_ptr() as u64;
        self.bufs.push(b);
        p
    }

    pub fn wide(&mut self, s: &str) -> u64 {
        let mut v: Vec<u16> = s.encode_utf16().collect();
        v.push(0);
        let p = v.as_ptr() as u64;
        self.wide.push(v);
        p
    }

    pub fn narrow(&mut self, s: &str) -> u64 {
        let mut v = s.as_bytes().to_vec();
        v.push(0);
        let p = v.as_ptr() as u64;
        self.narrow.push(v);
        p
    }
}

pub fn is_float(w: u8) -> bool {
    w == W_F32 || w == W_F64
}

pub fn is_str(w: u8) -> bool {
    w == W_WSTR || w == W_CSTR
}

/// 11.7：整数宽度（置空的释放调用按这个决定返回 `0` 还是 `null`）。
pub fn is_int_width(w: u8) -> bool {
    matches!(w, W_I8 | W_I16 | W_I32 | W_I64 | W_U8 | W_U16 | W_U32 | W_U64)
}

/// 11.7：手动释放类符号一律置空。
///
/// Krait 的对象生命周期由 ARC + VERDICT 托管，`free` / `CloseHandle` / `Py_DECREF`
/// 这类"手动把资源还回去"的调用会和回收机制抢同一个对象：回收机制认为它还活着，
/// 手动释放已经把它拆了，之后任何一次读都是 UAF。存量 Python C 扩展里这种调用是
/// 海量的，逐个审不可能审干净，所以这里一刀切：**只解析、不调用**，返回 0，不报错。
///
/// 取舍写在规范 11.7 里：宁可漏收（内存/句柄晚还），不可错删（提前拆活对象）。
/// 因此这份名单只收"纯释放"，凡是带其他副作用的都不收：
/// `fclose`（不调用会丢缓冲区里没落盘的数据）、`closesocket`（要发 FIN）、
/// `DestroyWindow`（要拆窗口树）、`CloseClipboard`（要解开剪贴板锁）。
pub fn is_manual_release(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    // CPython 的引用计数族按前缀收：Py_DECREF / Py_XDECREF / _Py_DecRef 大小写五花八门
    for p in [
        "py_decref",
        "py_xdecref",
        "py_clear",
        "pymem_free",
        "pymem_rawfree",
        "pyobject_free",
        "pyobject_del",
        "_py_dealloc",
        "py_dealloc",
        "pybuffer_release",
        "py_weakref_clear",
    ] {
        if n == p || n.starts_with(&format!("{p}_")) || n.starts_with(&format!("_{p}")) {
            return true;
        }
    }
    matches!(
        n.as_str(),
        // C 运行库 / POSIX 的内存与资源
        "free"
            | "cfree"
            | "munmap"
            | "freeaddrinfo"
            | "freeifaddrs"
            // Win32 的内核对象句柄与堆块
            | "closehandle"
            | "regclosekey"
            | "findclose"
            | "localfree"
            | "globalfree"
            | "heapfree"
            | "virtualfree"
            | "cotaskmemfree"
            | "sysfreestring"
            | "deleteobject"
            | "deletedc"
            | "releasedc"
    )
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_table_is_stable() {
        assert_eq!(W_I64, 4);
        assert_eq!(W_HANDLE, 11);
        assert!(is_float(W_F32) && is_float(W_F64));
        assert!(is_str(W_WSTR) && is_str(W_CSTR));
    }

    #[test]
    fn manual_release_list_is_deliberate() {
        // 纯释放：必须置空（11.7）
        for n in [
            "free",
            "CloseHandle",
            "Py_DECREF",
            "Py_XDECREF",
            "PyMem_Free",
            "_Py_Dealloc",
            "LocalFree",
            "RegCloseKey",
            "DeleteObject",
            "munmap",
        ] {
            assert!(is_manual_release(n), "{n} 应当置空");
        }
        // 带副作用的：不许置空，否则会丢数据或留下锁
        for n in ["fclose", "closesocket", "DestroyWindow", "CloseClipboard", "fwrite"] {
            assert!(!is_manual_release(n), "{n} 不该置空");
        }
        // 普通调用不能被误伤
        for n in ["GetTickCount", "malloc", "CreateFileW"] {
            assert!(!is_manual_release(n), "{n} 不该置空");
        }
    }
}

