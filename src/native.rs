//! Windows ABI backend for the `proj/*.pnbi` projections.
//!
//! The language VM keeps its own heap and bytecode; this module is the only
//! place where a projection call crosses into the operating system.  Kernel32,
//! User32, WinHTTP and COM are called through `windows-sys`; no in-memory
//! replacement is kept here.

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use crate::vm::{FaultVal, Heap, HeapObj, Val};

/// `pnb run … -- prog args` 注入的程序参数。没有注入时退回进程自身的 argv，
/// 这样直接跑 exe 与 `pnb run` 两条路都读得到同一份东西。
static PROG_ARGS: OnceLock<Vec<String>> = OnceLock::new();
static PROC_ARGS: OnceLock<Vec<String>> = OnceLock::new();

/// 把宿主传给程序的参数转成 VM 可见的字符串数组（`init` 时调用一次）。
pub fn set_prog_args(a: Vec<String>) {
    let _ = PROG_ARGS.set(a);
}

fn prog_args() -> &'static Vec<String> {
    PROG_ARGS
        .get()
        .unwrap_or_else(|| PROC_ARGS.get_or_init(|| std::env::args().skip(1).collect()))
}

use windows_sys::Win32::Foundation::{
    CloseHandle as WinCloseHandle, FreeLibrary, GetLastError, HANDLE, HINSTANCE, HWND, INVALID_HANDLE_VALUE,
    LPARAM, LRESULT, RECT, WPARAM, SYSTEMTIME,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, EndPaint, FillRect, GetStockObject, SetBkColor,
    SetBkMode, SetTextColor, UpdateWindow, HDC, PAINTSTRUCT,
};
use windows_sys::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
    WINHTTP_FLAG_SECURE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CopyFileW, CreateFileW, DeleteFileW, GetFileAttributesW, GetFileSizeEx,
    ReadFile as WinReadFile, WriteFile as WinWriteFile,
    SetFilePointerEx,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, TerminateProcess,
    PROCESS_QUERY_LIMITED_INFORMATION,
    GetCurrentProcessId,
};
// 注册表：键句柄必须用 RegCloseKey 关，不能当内核对象 CloseHandle。
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, KEY_READ, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ,
};
// 查找句柄：FindClose 关，CloseHandle 无效。
use windows_sys::Win32::Storage::FileSystem::{
    FindClose, FindFirstFileW, FindNextFileW, WIN32_FIND_DATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassLongPtrW,
    GetClientRect, GetMessageW, GetSystemMetrics, GetWindowTextW, LoadIconW, LoadImageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetClassLongPtrW, ShowWindow,
    TranslateMessage, GCLP_HBRBACKGROUND, GCLP_HICON, GCLP_HICONSM, HMENU, ICON_BIG, ICON_SMALL,
    ICON_SMALL2, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LR_SHARED, MSG, SM_CXICON,
    SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_CLOSE, WM_SETICON, WNDCLASSEXW,
};

use windows_sys::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use windows_sys::Win32::Graphics::Gdi::InvalidateRect;

use windows_sys::Win32::Foundation::{SysAllocString, SysFreeString};
use windows_sys::Win32::System::Diagnostics::Debug::OutputDebugStringW;

/// 内建方法一次调用的结果。
///
/// 分成“有值 / 无值 / 失败”三态，而不是用 `Option<Val>` 加一个 bool：
/// 失败要带错误码，才能让 VM 走统一的错误路径（位置、栈回溯、诊断码）。
/// 这样内建函数里出错也不会 panic 穿透到解释器循环。
pub enum Outcome {
    Value(Val),
    Unit,
    ErrWin(u32),
    Fault(FaultVal),
    CallFn(u32, Vec<Val>),
}

#[derive(Clone)]
struct PendingMessage {
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    func: u32,
}

thread_local! {
    static WND_CALLBACKS: std::cell::RefCell<HashMap<isize, u32>> =
        std::cell::RefCell::new(HashMap::new());
    static PENDING_MESSAGES: std::cell::RefCell<Vec<PendingMessage>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// 控件配色与窗口底色。
    ///
    /// 为什么放在线程内全局表而不是 `Native` 里：窗口过程是 free function，
    /// 系统在 VM 的调用栈之外直接调它，只有线程内全局表能让两边看到同一份数据。
    /// `WM_CTLCOLOR*` / `WM_ERASEBKGND` 的返回值必须**同步**还给系统，
    /// 走“排队给 VM 再返回”的老路时返回值只会变成 `DispatchMessageW` 的结果，
    /// 系统看不到——表现就是标签顶着灰底、编辑框用系统灰、窗口底色丢失。
    static UI_STYLES: std::cell::RefCell<HashMap<isize, UiStyle>> =
        std::cell::RefCell::new(HashMap::new());
    static FORM_BG: std::cell::RefCell<HashMap<isize, u32>> =
        std::cell::RefCell::new(HashMap::new());
}

fn ui_style_of(hwnd: isize) -> Option<UiStyle> {
    UI_STYLES.with(|m| m.borrow().get(&hwnd).copied())
}

fn set_ui_style(hwnd: isize, style: UiStyle) {
    UI_STYLES.with(|m| {
        m.borrow_mut().insert(hwnd, style);
    });
}

fn drop_ui_style(hwnd: isize) {
    UI_STYLES.with(|m| {
        m.borrow_mut().remove(&hwnd);
    });
}

fn form_bg_of(hwnd: isize) -> Option<u32> {
    FORM_BG.with(|m| m.borrow().get(&hwnd).copied())
}

fn set_form_bg(hwnd: isize, color: u32) {
    FORM_BG.with(|m| {
        m.borrow_mut().insert(hwnd, color);
    });
}

fn drop_form_bg(hwnd: isize) {
    FORM_BG.with(|m| {
        m.borrow_mut().remove(&hwnd);
    });
}

/// 一次外部调用带的编组约定：实参、返回类型、参数/返回的字符串编组。
/// 这四样永远一起出现，单独成结构体，调用点才不至于排出一长串同型参数。
pub struct CallSpec<'a> {
    pub args: &'a [Val],
    pub ret_kind: u8,
    pub conv: &'a [String],
    pub ret_conv: &'a str,
}

#[derive(Default)]
/// 宿主状态：所有需要跨调用保持的东西都在这里。
///
/// 建窗、GDI、COM、加载的 DLL、异步任务、密码学上下文，全挂在 `Native` 上，
/// 由 VM 持有；`Drop` 里按创建顺序反向清理（窗口 → COM → DLL）。
/// 这样“进程退出时资源没还”的锅不会落到用户代码头上。
pub struct Native {
    pub tick: u64,
    pub log: Vec<String>,
    pub stdout: Vec<String>,
    pub quit: bool,
    windows: Vec<isize>,
    window_handles: HashMap<isize, u32>,
    classes: HashMap<String, Option<u32>>,
    hdc_by_window: HashMap<isize, HDC>,
    paint_by_window: HashMap<isize, PAINTSTRUCT>,
    com_cookie: Option<u32>,
    com_factory: Option<*mut c_void>,
    com_initialized: bool,
    dll_cache: HashMap<String, usize>,
    command_handlers: HashMap<(isize, u32, u32), u32>,
    uxtheme: Option<usize>,
    dwm: Option<usize>,
    /// 密码学与字节视图的句柄表（AES/HMAC 的流式上下文）。
    crypto: crate::native_crypto::CryptoState,
    jobs: crate::native_jobs::Jobs,
    app: crate::native_app::App,
    /// 目录查找的当前项名：句柄 → 文件名（FindFirstFileW/FindNextFileW 的载荷）。
    find_name: HashMap<isize, String>,
}

#[derive(Clone, Copy)]
struct UiStyle {
    foreground: u32,
    background: u32,
    transparent: bool,
}

impl Drop for Native {
    fn drop(&mut self) {
        for h in self.windows.drain(..) {
            unsafe {
                DestroyWindow(h as HWND);
            }
        }
        self.window_handles.clear();
        self.hdc_by_window.clear();
        self.paint_by_window.clear();
        if self.com_initialized {
            unsafe {
                windows_sys::Win32::System::Com::CoUninitialize();
            }
            self.com_initialized = false;
        }
        for (_, h) in self.dll_cache.drain() {
            if h != 0 {
                unsafe {
                    FreeLibrary(h as HINSTANCE);
                }
            }
        }
    }
}

fn str_of(heap: &Heap, v: &Val) -> String {
    match v {
        Val::O(id) => match heap.get(*id) {
            Some(HeapObj::WStr(u)) => u
                .iter()
                .map(|c| char::from_u32(*c as u32).unwrap_or('?'))
                .collect(),
            Some(HeapObj::Str(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 窗口类的大/小图标，从**当前 exe 的资源段**里取（图标组 ID 1）。
///
/// 为什么不把 `wc.hIcon` 留空：窗口图标在创建时从类继承，类上没有图标，
/// 这扇窗就永远没有 `ICON_BIG`——任务栏、Alt+Tab、任务视图全是一张白纸，
/// 而资源管理器里双击的那个 exe 明明有图标。这是“程序有图标、任务栏没图标”
/// 最容易被漏掉的一处（2026-12-13 修的就是这个）。
///
/// 取不到（比如 `pnb run` 直接在解释器进程里跑、exe 上没有图标资源）就退回
/// 系统默认应用图标：有默认总比空白好认。
fn class_icons(inst: HINSTANCE) -> (isize, isize) {
    let group = 1usize as *const u16; // MAKEINTRESOURCE(1)
    unsafe {
        let big = LoadImageW(
            inst,
            group,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTCOLOR | LR_SHARED,
        ) as isize;
        let small = LoadImageW(
            inst,
            group,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR | LR_SHARED,
        ) as isize;
        if big != 0 && small != 0 {
            return (big, small);
        }
        let fallback = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) as isize;
        if fallback != 0 {
            return (fallback, fallback);
        }
        (big, small)
    }
}

/// 进程级 GDI 对象缓存。
///
/// 每个 `Vm`（含 CABI 的每一次 `pnb_vm_call`）都会新建一个 `Native`；
/// 如果字体/画刷挂在 `Native` 上，每次调用都新建一批 HFONT/HBRUSH，
/// 用完随 `Vm` 一起消失却没人 `DeleteObject`——GDI 句柄只增不减，
/// 一万次调用后窗口就画不出来了。按参数缓存到进程级，句柄数量
/// 由“用到的字号/颜色种类”封顶。
fn font_for(size: i32) -> isize {
    static FONTS: OnceLock<Mutex<HashMap<i32, isize>>> = OnceLock::new();
    let cache = FONTS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    *map.entry(size).or_insert_with(|| {
        // 中文字形优先：“Segoe UI” 不含汉字，Win32 会回退到宋体，
        // 于是同一行里英文是几何无衬线、中文是宋体——这正是“上世纪软件”的观感来源。
        // “Microsoft YaHei UI” 是 Win10/11 的系统 UI 字体，中英文同族同字重。
        let face = wide("Microsoft YaHei UI");
        unsafe {
            CreateFontW(
                -(size.max(6) * 4 / 3),
                0,
                0,
                0,
                400,
                0,
                0,
                0,
                1,
                0,
                0,
                5,
                0,
                face.as_ptr(),
            ) as isize
        }
    })
}

fn brush_for_color(color: u32) -> isize {
    static BRUSHES: OnceLock<Mutex<HashMap<u32, isize>>> = OnceLock::new();
    let cache = BRUSHES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    *map.entry(color)
        .or_insert_with(|| unsafe { CreateSolidBrush(color) } as isize)
}

/// 以 Windows x64 调用约定调用任意函数指针。
///
/// 前四个实参按位置分别落入整数寄存器或 XMM 寄存器；第 5 个起写入调用者
/// 影子空间之后的栈槽。返回值同时取 RAX 与 XMM0，调用方按声明的 ABI 选择。
/// 这段汇编只负责建立调用帧，不接管异常展开；跨 DLL 的 SEH 异常仍由系统处理。
#[cfg(target_arch = "x86_64")]
unsafe fn win64_call(
    proc: usize,
    int_regs: [u64; 4],
    float_regs: [u64; 4],
    stack_args: &[u64],
) -> (u64, u64) {
    let frame = (32 + stack_args.len() * 8 + 15) & !15;
    let src = stack_args.as_ptr();
    let count = stack_args.len();
    let regs: [u64; 8] = [
        int_regs[0],
        int_regs[1],
        int_regs[2],
        int_regs[3],
        float_regs[0],
        float_regs[1],
        float_regs[2],
        float_regs[3],
    ];
    let regs_ptr = regs.as_ptr();
    let mut rax_out: u64;
    let mut xmm_out: u64;
    std::arch::asm!(
        "sub rsp, r12",
        "mov rsi, {src}",
        "mov rcx, {count}",
        "lea rdi, [rsp + 32]",
        "rep movsq",
        "mov rcx, [{regs}]",
        "mov rdx, [{regs} + 8]",
        "mov r8, [{regs} + 16]",
        "mov r9, [{regs} + 24]",
        "movq xmm0, [{regs} + 32]",
        "movq xmm1, [{regs} + 40]",
        "movq xmm2, [{regs} + 48]",
        "movq xmm3, [{regs} + 56]",
        "call {proc}",
        "movq {xmm_out}, xmm0",
        "add rsp, r12",
        in("r12") frame,
        proc = in(reg) proc,
        src = in(reg) src,
        count = in(reg) count,
        regs = in(reg) regs_ptr,
        lateout("rax") rax_out,
        xmm_out = out(reg) xmm_out,
        out("rcx") _,
        out("rdx") _,
        out("r8") _,
        out("r9") _,
        out("rsi") _,
        out("rdi") _,
        out("r10") _,
        out("r11") _,
        out("xmm0") _,
        out("xmm1") _,
        out("xmm2") _,
        out("xmm3") _,
    );
    (rax_out, xmm_out)
}

fn val_i(args: &[Val], i: usize) -> i64 {
    match args.get(i) {
        Some(Val::I(v)) => *v,
        _ => 0,
    }
}

fn preview(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

fn val_u32(args: &[Val], i: usize) -> u32 {
    val_i(args, i) as u32
}

fn handle_native(heap: &Heap, v: Val) -> isize {
    if let Val::O(id) = v {
        if let Some(HeapObj::Handle { native, .. }) = heap.get(id) {
            return *native as isize;
        }
    }
    0
}

fn handle_hwnd(heap: &Heap, v: Val) -> HWND {
    let raw = handle_native(heap, v);
    if raw <= 0 {
        ptr::null_mut()
    } else {
        raw as HWND
    }
}

impl Native {
/// 登记一个新句柄值。`meta` 是类型名，决定 `deinit` 走哪套释放逻辑。
    pub fn new_handle(&mut self, heap: &mut Heap, kind: &str, abi: &str, native: isize) -> Val {
        let id = heap.alloc(HeapObj::Handle {
            native: native as i64,
            kind: kind.to_string(),
            abi: abi.to_string(),
            closed: false, refs: 1,
        });
        if kind == "Window" {
            self.window_handles.insert(native, id);
        }
        Val::O(id)
    }

/// 主动关闭句柄（`Close` 内建）。已经关过的句柄重复关闭不算错。
    pub fn close(&mut self, heap: &mut Heap, h: Val) -> bool {
        let id = match h {
            Val::O(id) => id,
            _ => return false,
        };
        let (native, kind, already) = match heap.get(id) {
            Some(HeapObj::Handle {
                native,
                kind,
                closed,
                ..
            }) => (*native, kind.clone(), *closed),
            _ => return false,
        };
        if already {
            return true;
        }
        // `Clone` 出来的副本与原件共享同一个 native 句柄：只有最后一个持有者
        // 真正关闭。否则副本先出作用域就把原件变成悬空句柄。
        let mut shared = 0u32;
        if let Some(HeapObj::Handle { refs, .. }) = heap.get_mut(id) {
            if *refs > 1 {
                *refs -= 1;
                self.log.push(format!("close {kind}#{native} (refs-- -> {})", *refs));
                return true;
            }
            shared = *refs;
            *refs = 0;
        }
        let _ = shared;
        if let Some(HeapObj::Handle { closed, .. }) = heap.get_mut(id) {
            *closed = true;
        }
        let ok = match kind.as_str() {
            "Pseudo" | "Module" => true,
            "Window" => {
                self.window_handles.remove(&(native as isize));
                self.windows.retain(|w| *w != native as isize);
                self.hdc_by_window.remove(&(native as isize));
                self.paint_by_window.remove(&(native as isize));
                unsafe { DestroyWindow(native as HWND) != 0 }
            }
            // 注册表键：只有 RegCloseKey 能关，误用 CloseHandle 会泄漏键引用。
            "RegistryKey" | "Registry" => unsafe { RegCloseKey(native as HKEY) == 0 },
            // 目录查找：FindClose 释放查找上下文，CloseHandle 会失败。
            "Find" | "FindHandle" => {
                self.find_name.remove(&(native as isize));
                unsafe { FindClose(native as HANDLE) != 0 }
            }
            // 内核对象族：文件、进程、线程、事件、互斥体、作业、令牌、节、管道、
            // 映射文件、COM 的移交句柄，统一 CloseHandle。
            "File" | "KernelObject" | "Process" | "Thread" | "Event" | "Mutex" | "Semaphore"
            | "Job" | "Token" | "Section" | "Pipe" | "Mapping" | "ComObject" | "Handle" => {
                unsafe { WinCloseHandle(native as HANDLE) != 0 }
            }
            _ => unsafe { WinCloseHandle(native as HANDLE) != 0 },
        };
        self.log.push(format!("close {kind}#{native}"));
        if std::env::var("PNB_WND_TRACE").is_ok() {
            eprintln!(
                "close {kind}#{native}\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
        ok
    }

    fn last_error_or(&self, fallback: u32) -> u32 {
        let e = unsafe { GetLastError() };
        if e == 0 {
            fallback
        } else {
            e
        }
    }

/// 内建方法的总入口：按 `name` 分派到具体实现。
///
/// 返回 `None` 表示“不是内建方法”，交回给 VM 走普通函数调用；
/// 返回 `Some` 则连参数校验失败也包在里面，不在这一层抛。
    pub fn call(&mut self, abi: &str, name: &str, spec: CallSpec<'_>, heap: &mut Heap) -> Outcome {
        let CallSpec {
            args,
            ret_kind,
            conv,
            ret_conv,
        } = spec;
        match (abi, name) {
            ("kernel32", "CreateFileW") => {
                let path = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let access = val_u32(args, 1);
                let share = val_u32(args, 2);
                let disposition = val_u32(args, 4);
                let flags = val_u32(args, 5);
                let template = args.get(6).copied().unwrap_or(Val::Unit);
                let template_h = if matches!(template, Val::O(_)) {
                    let raw = handle_native(heap, template);
                    if raw <= 0 {
                        ptr::null_mut()
                    } else {
                        raw as HANDLE
                    }
                } else {
                    ptr::null_mut()
                };
                let path_w = wide(&path);
                let h = unsafe {
                    CreateFileW(
                        path_w.as_ptr(),
                        access,
                        share,
                        ptr::null(),
                        disposition,
                        flags | 0x80, // FILE_ATTRIBUTE_NORMAL for ordinary files
                        template_h,
                    )
                };
                if h == INVALID_HANDLE_VALUE {
                    return Outcome::ErrWin(self.last_error_or(2));
                }
                self.log.push(format!("open {path}"));
                Outcome::Value(self.new_handle(heap, "File", "kernel32", h as isize))
            }
            ("kernel32", "ReadFile") => {
                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if h == 0 {
                    return Outcome::ErrWin(6);
                }
                let n = val_u32(args, 2) as usize;
                let mut tmp = vec![0u8; n];
                let mut got = 0u32;
                let ok = unsafe {
                    WinReadFile(
                        h as HANDLE,
                        tmp.as_mut_ptr(),
                        n as u32,
                        &mut got,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Outcome::ErrWin(self.last_error_or(31));
                }
                if let Some(Val::O(id)) = args.get(1).copied() {
                    if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
                        data.extend_from_slice(&tmp[..got as usize]);
                    }
                }
                Outcome::Value(Val::I(got as i64))
            }
            ("kernel32", "WriteFile") => {
                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if h == 0 {
                    return Outcome::ErrWin(6);
                }
                let n = val_u32(args, 2) as usize;
                let bytes = match args.get(1).copied() {
                    Some(Val::O(id)) => match heap.get(id) {
                        Some(HeapObj::Buffer { data }) => data[..data.len().min(n)].to_vec(),
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                let mut written = 0u32;
                let ok = unsafe {
                    WinWriteFile(
                        h as HANDLE,
                        bytes.as_ptr(),
                        bytes.len() as u32,
                        &mut written,
                        ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    return Outcome::ErrWin(self.last_error_or(31));
                }
                Outcome::Value(Val::I(written as i64))
            }
            ("kernel32", "DeleteFileW") => {
                let path = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let w = wide(&path);
                if unsafe { DeleteFileW(w.as_ptr()) } == 0 {
                    Outcome::ErrWin(self.last_error_or(2))
                } else {
                    self.log.push(format!("delete {path}"));
                    Outcome::Unit
                }
            }
            ("kernel32", "CopyFileW") => {
                let from = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let to = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let fail = val_u32(args, 2);
                let fw = wide(&from);
                let tw = wide(&to);
                if unsafe { CopyFileW(fw.as_ptr(), tw.as_ptr(), fail as windows_sys::core::BOOL) }
                    == 0
                {
                    Outcome::ErrWin(self.last_error_or(2))
                } else {
                    self.log.push(format!("copy {from} -> {to}"));
                    Outcome::Unit
                }
            }
            ("kernel32", "GetFileAttributesW") => {
                let path = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let w = wide(&path);
                let a = unsafe { GetFileAttributesW(w.as_ptr()) };
                if a == 0xFFFF_FFFF {
                    Outcome::ErrWin(self.last_error_or(2))
                } else {
                    Outcome::Value(Val::I(a as i64))
                }
            }
            ("user32", "DateTimeGet") => {
                let hwnd = val_i(args, 0) as HWND;
                let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
                let ok = unsafe {
                    SendMessageW(hwnd, 0x1001 /* DTM_GETSYSTEMTIME */, 0, &mut st as *mut _ as isize)
                };
                if ok != 0 {
                    Outcome::ErrWin(87)
                } else {
                    Outcome::Value(Val::I(system_time_to_unix_ms(&st)))
                }
            }
            ("user32", "DateTimeSet") => {
                let hwnd = val_i(args, 0) as HWND;
                let ms = val_i(args, 1);
                let mut st = unix_ms_to_system_time(ms);
                let ok = unsafe {
                    SendMessageW(hwnd, 0x1002 /* DTM_SETSYSTEMTIME */, 0, &mut st as *mut _ as isize)
                };
                if ok == 0 {
                    Outcome::ErrWin(87)
                } else {
                    Outcome::Unit
                }
            }
            ("kernel32", "SetFilePointerEx") => {                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                let distance = val_i(args, 1);
                let origin = val_u32(args, 3);
                let mut newpos: i64 = 0;
                let ok = unsafe {
                    SetFilePointerEx(h as HANDLE, distance, &mut newpos as *mut i64, origin)
                };
                if ok == 0 {
                    Outcome::ErrWin(self.last_error_or(6))
                } else {
                    if let Some(Val::O(id)) = args.get(2).copied() {
                        if let Some(crate::vm::HeapObj::Cell(v)) = heap.get_mut(id) {
                            *v = Val::I(newpos);
                        }
                    }
                    Outcome::Unit
                }
            }
            ("kernel32", "GetFileSizeEx") => {
                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                let mut size = 0i64;
                if unsafe { GetFileSizeEx(h as HANDLE, &mut size) } == 0 {
                    Outcome::ErrWin(self.last_error_or(6))
                } else {
                    Outcome::Value(Val::I(size))
                }
            }
            ("kernel32", "CloseHandle") => {
                let h = args.first().copied().unwrap_or(Val::Unit);
                if self.close(heap, h) {
                    Outcome::Unit
                } else {
                    Outcome::ErrWin(6)
                }
            }
            ("kernel32", "GetCurrentProcess") => {
                let h = unsafe { GetCurrentProcess() };
                Outcome::Value(self.new_handle(heap, "Pseudo", "kernel32", h as isize))
            }
            ("kernel32", "GetCurrentProcessId") => {
                let pid = unsafe { GetCurrentProcessId() };
                Outcome::Value(Val::I(pid as i64))
            }
            ("kernel32", "GetModuleHandleW") => {
                let name = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let w = wide(&name);
                let mut h = unsafe { GetModuleHandleW(w.as_ptr()) };
                if h.is_null() {
                    h = unsafe { GetModuleHandleW(ptr::null()) };
                }
                if h.is_null() {
                    Outcome::ErrWin(self.last_error_or(126))
                } else {
                    Outcome::Value(self.new_handle(heap, "Module", "kernel32", h as isize))
                }
            }
            ("kernel32", "GetTickCount64") => {
                let t = unsafe { GetTickCount64() };
                self.tick = t;
                Outcome::Value(Val::I(t as i64))
            }
            // ---- 注册表：第三类句柄（键）。关闭由 close() 的 RegistryKey 分支走 RegCloseKey ----
            ("advapi32", "RegOpenKeyExW") => {
                let root = val_u32(args, 0);
                let sub = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let w = wide(&sub);
                let mut key: HKEY = ptr::null_mut();
                // 用 KEY_READ | KEY_WRITE 而不是只读：同一个 handle<RegistryKey> 既被
                // 读（RegQueryValueExW）也被写/删（RegSetValueExW / RegDeleteValueW）用。
                // 早先只申请 KEY_READ，导致 RegDeleteValueW 一律回 5（拒绝访问）——
                // 句柄看着是开的，删却永远失败。BCL 的 System.Settings.Delete 就是这么撞上的。
                let rc = unsafe {
                    RegOpenKeyExW(
                        root as usize as HKEY,
                        w.as_ptr(),
                        0,
                        KEY_READ | KEY_WRITE,
                        &mut key,
                    )
                };
                if rc != 0 {
                    return Outcome::ErrWin(rc);
                }
                self.log.push(format!("reg open {sub}"));
                Outcome::Value(self.new_handle(heap, "RegistryKey", "advapi32", key as isize))
            }
            ("advapi32", "RegCreateKeyExW") => {
                let root = val_u32(args, 0);
                let sub = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let w = wide(&sub);
                let mut key: HKEY = ptr::null_mut();
                let mut disp: u32 = 0;
                let rc = unsafe {
                    RegCreateKeyExW(
                        root as usize as HKEY,
                        w.as_ptr(),
                        0,
                        ptr::null(),
                        REG_OPTION_NON_VOLATILE,
                        KEY_READ | KEY_WRITE,
                        ptr::null(),
                        &mut key,
                        &mut disp,
                    )
                };
                if rc != 0 {
                    return Outcome::ErrWin(rc);
                }
                self.log.push(format!("reg create {sub} (disp={disp})"));
                Outcome::Value(self.new_handle(heap, "RegistryKey", "advapi32", key as isize))
            }
            ("advapi32", "RegQueryValueExW") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let name = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let nw = wide(&name);
                let mut ty: u32 = 0;
                let mut buf = vec![0u8; 4096];
                let mut len: u32 = buf.len() as u32;
                let rc = unsafe {
                    RegQueryValueExW(
                        raw as HKEY,
                        nw.as_ptr(),
                        ptr::null(),
                        &mut ty,
                        buf.as_mut_ptr(),
                        &mut len,
                    )
                };
                if rc != 0 {
                    return Outcome::ErrWin(rc);
                }
                // REG_SZ 的载荷是 UTF-16（含结尾 0）；别的类型原样按字节解 UTF-8。
                let units: Vec<u16> = if ty == REG_SZ {
                    let keep = (len as usize / 2).saturating_sub(1);
                    buf[..keep * 2]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect()
                } else {
                    let s = String::from_utf8_lossy(&buf[..(len as usize).min(buf.len())]).to_string();
                    s.encode_utf16().collect()
                };
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("advapi32", "RegSetValueExW") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let name = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let value = str_of(heap, args.get(2).unwrap_or(&Val::Unit));
                let nw = wide(&name);
                let vw = wide(&value);
                let rc = unsafe {
                    RegSetValueExW(
                        raw as HKEY,
                        nw.as_ptr(),
                        0,
                        REG_SZ,
                        vw.as_ptr() as *const u8,
                        (vw.len() * 2) as u32,
                    )
                };
                if rc != 0 {
                    Outcome::ErrWin(rc)
                } else {
                    Outcome::Unit
                }
            }
            ("advapi32", "RegDeleteValueW") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let name = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let nw = wide(&name);
                let rc = unsafe { RegDeleteValueW(raw as HKEY, nw.as_ptr()) };
                if rc != 0 {
                    Outcome::ErrWin(rc)
                } else {
                    Outcome::Unit
                }
            }
            // ---- 目录查找：第四类句柄。关闭走 FindClose ----
            ("kernel32", "FindFirstFileW") => {
                let pattern = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let w = wide(&pattern);
                let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
                let h = unsafe { FindFirstFileW(w.as_ptr(), &mut data) };
                if h == INVALID_HANDLE_VALUE {
                    return Outcome::ErrWin(self.last_error_or(2));
                }
                let name = String::from_utf16_lossy(
                    &data.cFileName[..data.cFileName.iter().position(|c| *c == 0).unwrap_or(0)],
                );
                self.find_name.insert(h as isize, name);
                self.log.push(format!("find {pattern}"));
                Outcome::Value(self.new_handle(heap, "Find", "kernel32", h as isize))
            }
            ("kernel32", "FindNameW") => {
                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                let name = self.find_name.get(&h).cloned().unwrap_or_default();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(name.encode_utf16().collect()))))
            }
            ("kernel32", "FindNextFileW") => {
                let h = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if h == 0 {
                    return Outcome::ErrWin(6);
                }
                let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
                let ok = unsafe { FindNextFileW(h as HANDLE, &mut data) };
                if ok == 0 {
                    self.find_name.remove(&h);
                    // 没有更多项：返回空串，不当作错误。
                    return Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(Vec::new()))));
                }
                let name = String::from_utf16_lossy(
                    &data.cFileName[..data.cFileName.iter().position(|c| *c == 0).unwrap_or(0)],
                );
                self.find_name.insert(h, name.clone());
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(name.encode_utf16().collect()))))
            }
            ("kernel32", "FindClose") => {
                let h = args.first().copied().unwrap_or(Val::Unit);
                if self.close(heap, h) {
                    Outcome::Unit
                } else {
                    Outcome::ErrWin(6)
                }
            }
            // ---- 进程：第二类句柄（内核对象，CloseHandle 关）----
            ("kernel32", "OpenProcess") => {
                let access = val_u32(args, 0);
                let pid = val_u32(args, 2);
                let access = if access == 0 {
                    PROCESS_QUERY_LIMITED_INFORMATION
                } else {
                    access
                };
                let h = unsafe { OpenProcess(access, 0, pid) };
                if h.is_null() {
                    Outcome::ErrWin(self.last_error_or(87))
                } else {
                    self.log.push(format!("open process {pid}"));
                    Outcome::Value(self.new_handle(heap, "Process", "kernel32", h as isize))
                }
            }
            ("kernel32", "TerminateProcess") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let code = val_u32(args, 1);
                let ok = unsafe { TerminateProcess(raw as HANDLE, code) };
                if ok == 0 {
                    Outcome::ErrWin(self.last_error_or(5))
                } else {
                    Outcome::Unit
                }
            }
            ("kernel32", "ProcessExitCode") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let mut code: u32 = 0;
                let ok = unsafe { GetExitCodeProcess(raw as HANDLE, &mut code) };
                if ok == 0 {
                    Outcome::ErrWin(self.last_error_or(6))
                } else {
                    Outcome::Value(Val::I(code as i64))
                }
            }
            ("kernel32", "ProcessId") => {
                let raw = handle_native(heap, args.first().copied().unwrap_or(Val::Unit));
                if raw == 0 {
                    return Outcome::ErrWin(6);
                }
                let pid = unsafe { windows_sys::Win32::System::Threading::GetProcessId(raw as HANDLE) };
                Outcome::Value(Val::I(pid as i64))
            }
            ("user32", "MenuFromId") => {
                let id = val_u32(args, 0) as isize;
                Outcome::Value(self.new_handle(heap, "Menu", "user32", id))
            }
            ("user32", "RegisterClassExW") => {
                let cls = args.first().copied().unwrap_or(Val::Unit);
                let mut class_name = String::new();
                let mut proc = 0u32;
                let mut instance: isize = 0;
                if let Val::O(id) = cls {
                    if let Some(HeapObj::Struct { fields, .. }) = heap.get(id) {
                        proc = fields
                            .get(2)
                            .map(|v| match v {
                                Val::I(x) => *x as u32,
                                _ => 0,
                            })
                            .unwrap_or(0);
                        instance = fields.get(5).map(|v| handle_native(heap, *v)).unwrap_or(0);
                        class_name = fields.get(10).map(|v| str_of(heap, v)).unwrap_or_default();
                    }
                }
                if class_name.is_empty() {
                    return Outcome::ErrWin(87);
                }
                let class_w = wide(&class_name);
                let menu = ptr::null();
                let mut wc: WNDCLASSEXW = unsafe { std::mem::zeroed() };
                wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
                wc.style = 0;
                wc.lpfnWndProc = Some(penumbra_wndproc);
                wc.cbClsExtra = 0;
                wc.cbWndExtra = 0;
                wc.hInstance = if instance == 0 {
                    unsafe { GetModuleHandleW(ptr::null()) as HINSTANCE }
                } else {
                    instance as HINSTANCE
                };
                wc.hIcon = ptr::null_mut();
                wc.hCursor = ptr::null_mut();
                wc.hbrBackground = ptr::null_mut();
                wc.lpszMenuName = menu;
                wc.lpszClassName = class_w.as_ptr();
                wc.hIconSm = ptr::null_mut();
                // 类图标必须在这里给：窗口建出来之后再 `WM_SETICON` 也能补，
                // 但一帧之内任务栏已经按空图标画过一次，切换动画会闪一下白纸。
                let (hicon, hicon_sm) = class_icons(wc.hInstance);
                wc.hIcon = hicon as *mut std::ffi::c_void;
                wc.hIconSm = hicon_sm as *mut std::ffi::c_void;
                let atom = unsafe { RegisterClassExW(&wc) };
                if atom == 0 {
                    let e = self.last_error_or(0);
                    if e == 1410 {
                        self.classes.insert(class_name.clone(), Some(proc));
                        self.log
                            .push(format!("register class {class_name} already exists"));
                        return Outcome::Unit;
                    }
                    return Outcome::ErrWin(e);
                }
                self.classes.insert(class_name.clone(), Some(proc));
                self.log
                    .push(format!("register class {class_name} atom=0x{atom:04X}"));
                Outcome::Unit
            }
            ("user32", "HandleValue") | ("user32", "ModuleValue") => Outcome::Value(Val::I(
                handle_native(heap, args.first().copied().unwrap_or(Val::Unit)) as i64,
            )),
            ("user32", "RegisterCommand") => {
                let hwnd = val_i(args, 0) as isize;
                let id = val_u32(args, 1);
                let notify = val_u32(args, 2);
                let handler = val_u32(args, 3);
                self.command_handlers.insert((hwnd, id, notify), handler);
                Outcome::Unit
            }
            ("user32", "LookupCommand") => {
                let hwnd = val_i(args, 0) as isize;
                let id = val_u32(args, 1);
                let notify = val_u32(args, 2);
                let handler = self
                    .command_handlers
                    .get(&(hwnd, id, notify))
                    .copied()
                    .or_else(|| self.command_handlers.get(&(hwnd, id, 0)).copied())
                    .unwrap_or(u32::MAX);
                Outcome::Value(Val::I(handler as i64))
            }
            ("user32", "InvokeHandler") => {
                let handler = val_u32(args, 0);
                if handler == u32::MAX {
                    Outcome::Unit
                } else {
                    let sender = args.get(1).copied().unwrap_or(Val::Unit);
                    let notify = args.get(2).copied().unwrap_or(Val::Unit);
                    Outcome::CallFn(handler, vec![sender, notify])
                }
            }
            ("user32", "ApplyThemeForm") => {
                let hwnd = val_i(args, 0) as isize;
                let surface = val_u32(args, 1);
                let _text = val_u32(args, 2);
                let _accent = val_u32(args, 3);
                self.apply_theme_form(hwnd, surface);
                Outcome::Unit
            }
            ("user32", "ApplyThemeControl") => {
                let hwnd = val_i(args, 0) as isize;
                let kind = val_i(args, 1) as i32;
                let surface = val_u32(args, 2);
                let text = val_u32(args, 3);
                let accent = val_u32(args, 4);
                let font_size = val_i(args, 5) as i32;
                self.apply_theme_control(hwnd, kind, surface, text, accent, font_size);
                Outcome::Unit
            }
            ("user32", "SetControlFont") => {
                let hwnd = val_i(args, 0) as isize;
                let pt = val_i(args, 1) as i32;
                self.set_control_font(hwnd, pt);
                Outcome::Unit
            }
            ("user32", "PaintControlColor") => {
                let hdc = val_i(args, 0) as usize as HDC;
                let hwnd = val_i(args, 1) as isize;
                let brush = self.paint_control_color(hdc, hwnd);
                Outcome::Value(Val::I(brush as i64))
            }
            ("user32", "SetControlColor") => {
                // 单个控件的文字色：界面需要“提示文字浅灰、正文深灰”这一层区分，
                // 而主题是整窗一套的。背景与透明位保持 ApplyThemeControl 时的值。
                let hwnd = val_i(args, 0) as isize;
                let fg = val_u32(args, 1);
                let mut style = ui_style_of(hwnd).unwrap_or(UiStyle {
                    foreground: 0x1F2328,
                    background: 0xF7F8FA,
                    transparent: true,
                });
                style.foreground = fg;
                set_ui_style(hwnd, style);
                unsafe {
                    InvalidateRect(hwnd as HWND, ptr::null(), 1);
                }
                Outcome::Unit
            }
            ("user32", "SetControlFill") => {
                // 单个控件的填充色：左栏、状态栏、提示条各要各的底色，
                // 而主题是整窗一套的。文字色与透明位保持原值。
                let hwnd = val_i(args, 0) as isize;
                let bg = val_u32(args, 1);
                let mut style = ui_style_of(hwnd).unwrap_or(UiStyle {
                    foreground: 0x1F2328,
                    background: 0xF7F8FA,
                    transparent: false,
                });
                style.background = bg;
                style.transparent = false;
                set_ui_style(hwnd, style);
                unsafe {
                    InvalidateRect(hwnd as HWND, ptr::null(), 1);
                }
                Outcome::Unit
            }
            ("user32", "EraseBackground") => {
                let hwnd = val_i(args, 0) as isize;
                let hdc = val_i(args, 1) as usize as HDC;
                self.erase_background(hwnd, hdc);
                Outcome::Value(Val::I(1))
            }
            ("user32", "ReadWindowText") => {
                let hwnd = val_i(args, 0);
                let mut buf = vec![0u16; 8192];
                let n = unsafe { GetWindowTextW(hwnd as HWND, buf.as_mut_ptr(), buf.len() as i32) };
                buf.truncate(n.max(0) as usize);
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(buf))))
            }
            ("user32", "InitAllCommonControls") => {
                if let Ok(module) = self.load_dll("comctl32.dll") {
                    let p = unsafe {
                        GetProcAddress(module as *mut c_void, c"InitCommonControlsEx".as_ptr() as *const u8)
                    };
                    if let Some(p) = p {
                        #[repr(C)]
                        struct InitCommonControlsEx {
                            size: u32,
                            classes: u32,
                        }
                        type Fn = unsafe extern "system" fn(*const InitCommonControlsEx) -> i32;
                        let f: Fn = unsafe { std::mem::transmute(p) };
                        // ICC_WIN95 | DATE | USEREX | COOL | STANDARD | LINK
                        let icc = InitCommonControlsEx {
                            size: std::mem::size_of::<InitCommonControlsEx>() as u32,
                            classes: 0x0000_C7FF,
                        };
                        unsafe {
                            f(&icc);
                        }
                    }
                }
                Outcome::Unit
            }
            ("user32", "EnableDpiAwareness") => {
                unsafe {
                    SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
                }
                Outcome::Unit
            }
            ("user32", "DetachWindow") => {
                // 所有权移交：关闭标记置位，作用域退出时不再 DestroyWindow。
                let raw = if matches!(args.first().copied().unwrap_or(Val::Unit), Val::O(_)) {
                    handle_native(heap, args[0])
                } else {
                    0
                };
                if let Some(Val::O(id)) = args.first().copied() {
                    if let Some(HeapObj::Handle { closed, .. }) = heap.get_mut(id) {
                        *closed = true;
                    }
                }
                if raw != 0 {
                    // 所有权已交给外部：不能再由 Native 的 Drop 收尾。
                    self.windows.retain(|w| *w != raw);
                    self.hdc_by_window.remove(&raw);
                    self.paint_by_window.remove(&raw);
                    drop_ui_style(raw);
                    drop_form_bg(raw);
                    // 但 hwnd → handle 的映射要留着：消息里的 `hwnd` 字段靠它复用同一个
                    // heap 值。映射一删，`window_val` 就会为同一个窗口再建一个“拥有关闭权”
                    // 的 handle，MSG 结构体一回收就把活着的窗口 DestroyWindow 掉。
                }
                self.log.push(format!("detach window {raw}"));
                Outcome::Value(Val::I(raw as i64))
            }
            ("user32", "CreateWindowExW") => {
                let ex = val_u32(args, 0);
                let class = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let title = str_of(heap, args.get(2).unwrap_or(&Val::Unit));
                let style = val_u32(args, 3);
                let x = val_i(args, 4) as i32;
                let y = val_i(args, 5) as i32;
                let w = val_i(args, 6) as i32;
                let h = val_i(args, 7) as i32;
                let parent = args.get(8).copied().unwrap_or(Val::Unit);
                let menu = args.get(9).copied().unwrap_or(Val::Unit);
                let inst = args.get(10).copied().unwrap_or(Val::Unit);
                let parent_h = if matches!(parent, Val::O(_)) {
                    let raw = handle_native(heap, parent);
                    if raw <= 0 {
                        ptr::null_mut()
                    } else {
                        raw as HWND
                    }
                } else {
                    ptr::null_mut()
                };
                let menu_h = if matches!(menu, Val::O(_)) {
                    let raw = handle_native(heap, menu);
                    if raw <= 0 {
                        0isize as HMENU
                    } else {
                        raw as HMENU
                    }
                } else {
                    0isize as HMENU
                };
                let inst_h = if matches!(inst, Val::O(_)) {
                    let raw = handle_native(heap, inst);
                    if raw <= 0 {
                        unsafe { GetModuleHandleW(ptr::null()) as HINSTANCE }
                    } else {
                        raw as HINSTANCE
                    }
                } else {
                    unsafe { GetModuleHandleW(ptr::null()) as HINSTANCE }
                };
                let class_w = wide(&class);
                let title_w = wide(&title);
                let raw = unsafe {
                    CreateWindowExW(
                        ex,
                        class_w.as_ptr(),
                        title_w.as_ptr(),
                        style,
                        x,
                        y,
                        w,
                        h,
                        parent_h,
                        menu_h,
                        inst_h,
                        ptr::null(),
                    )
                };
                if raw.is_null() {
                    return Outcome::ErrWin(self.last_error_or(0));
                }
                let hid = self.new_handle(heap, "Window", "user32", raw as isize);
                if let Val::O(id) = hid {
                    if let Some(HeapObj::Handle { native, .. }) = heap.get_mut(id) {
                        *native = raw as isize as i64;
                    }
                }
                // 0 是合法函数下标，不能拿它当「没有回调」的哨兵：
                // classes 存 Option，只有真的取到 Some(f) 才登记窗口过程。
                if let Some(func) = self.classes.get(&class).copied().flatten() {
                    WND_CALLBACKS.with(|m| {
                        m.borrow_mut().insert(raw as isize, func);
                    });
                }
                self.windows.push(raw as isize);
                // 窗口自己的 ICON_BIG 也要设上，别只靠类图标兜底。
                // 任务栏、Alt+Tab 的取图顺序是「窗口图标 → 类图标 → exe 图标」，
                // 前两档都空的时候有些外壳（含部分第三方任务栏替换）就直接画白纸。
                // 类上已经有图标，这里是从类里读回来再显式写给窗口，代价是两次
                // 消息调用，换来“任何取图路径都有图”。
                unsafe {
                    let big = GetClassLongPtrW(raw, GCLP_HICON);
                    if big != 0 {
                        SendMessageW(raw, WM_SETICON, ICON_BIG as usize, big as LPARAM);
                    }
                    let small = GetClassLongPtrW(raw, GCLP_HICONSM);
                    if small != 0 {
                        SendMessageW(raw, WM_SETICON, ICON_SMALL as usize, small as LPARAM);
                        SendMessageW(raw, WM_SETICON, ICON_SMALL2 as usize, small as LPARAM);
                    }
                }
                if parent_h.is_null() {
                    if let Ok(ms) = std::env::var("PNB_TEST_WINDOW_MS") {
                        if let Ok(ms) = ms.parse::<u64>() {
                            let h = raw as isize;
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(ms));
                                unsafe {
                                    PostMessageW(h as HWND, WM_CLOSE, 0, 0);
                                }
                            });
                        }
                    }
                }
                self.log
                    .push(format!("create window {title} #{}", raw as isize));
                Outcome::Value(hid)
            }
            ("user32", "ShowWindow") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                let cmd = val_i(args, 1) as i32;
                let r = unsafe { ShowWindow(hwnd, cmd) };
                Outcome::Value(Val::I(r as i64))
            }
            ("user32", "UpdateWindow") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                let r = unsafe { UpdateWindow(hwnd) };
                Outcome::Value(Val::I(r as i64))
            }
            ("user32", "InvalidateRect") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                let erase = val_i(args, 2) != 0;
                let r = unsafe { InvalidateRect(hwnd, std::ptr::null(), erase as i32) };
                Outcome::Value(Val::I(r as i64))
            }
            ("user32", "GetMessageW") => {
                let msg_val = args.first().copied().unwrap_or(Val::Unit);
                let hwnd = if matches!(args.get(1).copied().unwrap_or(Val::Unit), Val::O(_)) {
                    handle_hwnd(heap, args[1])
                } else {
                    ptr::null_mut()
                };
                let min = val_u32(args, 2);
                let max = val_u32(args, 3);
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                let r = unsafe { GetMessageW(&mut msg, hwnd, min, max) };
                if r == -1 {
                    return Outcome::ErrWin(self.last_error_or(0));
                }
                if r == 0 {
                    self.quit = true;
                    return Outcome::Value(Val::I(0));
                }
                if let Val::O(id) = msg_val {
                    let hval = self.window_val(msg.hwnd, heap);
                    if let Some(HeapObj::Struct { fields, .. }) = heap.get_mut(id) {
                        if fields.len() >= 7 {
                            fields[0] = hval;
                            fields[1] = Val::I(msg.message as i64);
                            fields[2] = Val::I(msg.wParam as i64);
                            fields[3] = Val::I(msg.lParam as i64);
                            fields[4] = Val::I(msg.time as i64);
                            fields[5] = Val::I(msg.pt.x as i64);
                            fields[6] = Val::I(msg.pt.y as i64);
                        }
                    }
                }
                Outcome::Value(Val::I(1))
            }
            ("user32", "TranslateMessage") => {
                let msg_val = args.first().copied().unwrap_or(Val::Unit);
                if let Val::O(id) = msg_val {
                    if let Some(HeapObj::Struct { fields, .. }) = heap.get(id) {
                        if fields.len() >= 4 {
                            let msg = MSG {
                                hwnd: self.val_hwnd(fields[0], heap),
                                message: match fields[1] {
                                    Val::I(v) => v as u32,
                                    _ => 0,
                                },
                                wParam: match fields[2] {
                                    Val::I(v) => v as usize,
                                    _ => 0,
                                },
                                lParam: match fields[3] {
                                    Val::I(v) => v as isize,
                                    _ => 0,
                                },
                                time: 0,
                                pt: Default::default(),
                            };
                            let r = unsafe { TranslateMessage(&msg) };
                            return Outcome::Value(Val::I(r as i64));
                        }
                    }
                }
                Outcome::Value(Val::I(0))
            }
            ("user32", "DispatchMessageW") => {
                let msg_val = args.first().copied().unwrap_or(Val::Unit);
                let mut raw: MSG = unsafe { std::mem::zeroed() };
                if let Val::O(id) = msg_val {
                    if let Some(HeapObj::Struct { fields, .. }) = heap.get(id) {
                        if fields.len() >= 4 {
                            raw.hwnd = self.val_hwnd(fields[0], heap);
                            raw.message = match fields[1] {
                                Val::I(v) => v as u32,
                                _ => 0,
                            };
                            raw.wParam = match fields[2] {
                                Val::I(v) => v as usize,
                                _ => 0,
                            };
                            raw.lParam = match fields[3] {
                                Val::I(v) => v as isize,
                                _ => 0,
                            };
                        }
                    }
                }
                PENDING_MESSAGES.with(|q| q.borrow_mut().clear());
                let r = unsafe { DispatchMessageW(&raw) };
                self.log
                    .push(format!("dispatch message 0x{:04X}", raw.message));
                let pending = PENDING_MESSAGES.with(|q| {
                    let mut q = q.borrow_mut();
                    if let Some(pos) = q.iter().position(|p| p.msg == raw.message) {
                        Some(q.remove(pos))
                    } else {
                        q.pop()
                    }
                });
                if let Some(p) = pending {
                    // 函数下标 0 是合法入口，不能当哨兵跳过：能进队列就说明登记过窗口过程。
                    let h = self.window_val(p.hwnd, heap);
                    return Outcome::CallFn(
                        p.func,
                        vec![
                            h,
                            Val::I(p.msg as i64),
                            Val::I(p.wp as i64),
                            Val::I(p.lp as i64),
                        ],
                    );
                }
                Outcome::Value(Val::I(r as i64))
            }
            ("user32", "DefWindowProcW") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                let msg = val_u32(args, 1);
                let wp = val_u32(args, 2) as WPARAM;
                let lp = val_i(args, 3) as LPARAM;
                let r = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
                Outcome::Value(Val::I(r as i64))
            }
            ("user32", "PostQuitMessage") => {
                unsafe { PostQuitMessage(val_i(args, 0) as i32) };
                self.quit = true;
                Outcome::Unit
            }
            ("user32", "BeginPaint") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                let ps_val = args.get(1).copied().unwrap_or(Val::Unit);
                let mut ps: PAINTSTRUCT = unsafe { std::mem::zeroed() };
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if hdc.is_null() {
                    return Outcome::ErrWin(self.last_error_or(0));
                }
                self.hdc_by_window.insert(hwnd as isize, hdc);
                self.paint_by_window.insert(hwnd as isize, ps);
                if let Val::O(id) = ps_val {
                    if let Some(HeapObj::Struct { fields, .. }) = heap.get_mut(id) {
                        if fields.len() >= 6 {
                            fields[0] = Val::I(hdc as isize as i64);
                            fields[1] = Val::I(ps.fErase as i64);
                            fields[2] = Val::I(ps.rcPaint.left as i64);
                            fields[3] = Val::I(ps.rcPaint.top as i64);
                            fields[4] = Val::I(ps.rcPaint.right as i64);
                            fields[5] = Val::I(ps.rcPaint.bottom as i64);
                        }
                    }
                }
                Outcome::Value(Val::I(1))
            }
            ("user32", "EndPaint") => {
                let hwnd = handle_hwnd(heap, args.first().copied().unwrap_or(Val::Unit));
                if let Some(ps) = self.paint_by_window.remove(&(hwnd as isize)) {
                    let r = unsafe { EndPaint(hwnd, &ps) };
                    self.hdc_by_window.remove(&(hwnd as isize));
                    Outcome::Value(Val::I(r as i64))
                } else {
                    Outcome::ErrWin(87)
                }
            }
            ("penumbra.diag", "trace") => {
                let m = str_of(heap, args.first().unwrap_or(&Val::Unit));
                self.stdout.push(m.clone());
                let w = wide(&m);
                unsafe { OutputDebugStringW(w.as_ptr()) };
                Outcome::Value(Val::I(0))
            }
            ("penumbra.diag", "fault") => {
                let code = val_u32(args, 0);
                // 0xE06D7363 是 MSVC 给 C++ 异常固定的 SEH 码；区分出来才能把
                // “C++ 侧抛出”和普通 Win32 结构化异常分别提示。
                let f = if code == 0xE06D_7363 {
                    FaultVal::Cxx("MSVC C++ 异常".into())
                } else {
                    FaultVal::Seh(code)
                };
                Outcome::Fault(f)
            }
            ("penumbra.text", "IntToWStr") => {
                let v = val_i(args, 0);
                let units: Vec<u16> = v.to_string().encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.text", "UIntToWStr") => {
                let v = val_i(args, 0) as u64;
                let units: Vec<u16> = v.to_string().encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.text", "DecodeUtf8") => {
                let data = match args.first().copied() {
                    Some(Val::O(id)) => match heap.get(id) {
                        Some(HeapObj::Buffer { data }) => data.clone(),
                        _ => Vec::new(),
                    },
                    _ => Vec::new(),
                };
                let n = val_u32(args, 1) as usize;
                let take = data.len().min(n);
                let s = String::from_utf8_lossy(&data[..take]).into_owned();
                let units: Vec<u16> = s.encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.text", "EncodeUtf8") => {
                let s = str_of(heap, args.first().unwrap_or(&Val::Unit));
                Outcome::Value(Val::O(heap.alloc(HeapObj::Buffer {
                    data: s.into_bytes(),
                })))
            }
            ("penumbra.text", "WStrToString") => {
                let s = str_of(heap, args.first().unwrap_or(&Val::Unit));
                Outcome::Value(Val::O(heap.alloc(HeapObj::Str(s))))
            }
            ("penumbra.text", "ParseInt") => {
                let s = str_of(heap, args.first().unwrap_or(&Val::Unit));
                match s.trim().parse::<i32>() {
                    Ok(v) => Outcome::Value(Val::I(v as i64)),
                    Err(_) => Outcome::ErrWin(87),
                }
            }
            ("penumbra.text", "WStrLen") => {
                let n = match args.first() {
                    Some(Val::O(id)) => match heap.get(*id) {
                        Some(HeapObj::WStr(u)) => u.len() as i64,
                        Some(HeapObj::Str(s)) => s.chars().count() as i64,
                        _ => 0,
                    },
                    _ => 0,
                };
                Outcome::Value(Val::I(n))
            }
            ("penumbra.text", "Concat") => {
                let a = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let b = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let units: Vec<u16> = (a + &b).encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.text", "BufferLen") => {
                let n = match args.first() {
                    Some(Val::O(id)) => match heap.get(*id) {
                        Some(HeapObj::Buffer { data }) => data.len() as i64,
                        _ => 0,
                    },
                    _ => 0,
                };
                Outcome::Value(Val::I(n))
            }
            ("penumbra.text", "GetTempPath") => {
                let p = std::env::temp_dir();
                let s = p.to_string_lossy().into_owned();
                let units: Vec<u16> = s.encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.net", "HttpGetString") => self.http_get_string(args, heap),
            ("penumbra.bytes", _) => match crate::native_crypto::bytes_call(name, args, heap) {
                Some(Val::Unit) => Outcome::Unit,
                Some(v) => Outcome::Value(v),
                None => Outcome::ErrWin(87),
            },
            ("penumbra.app", _) => {
                match crate::native_app::app_call(&mut self.app, name, args, heap) {
                    Some(crate::native_app::AppOut::Value(v)) => Outcome::Value(v),
                    Some(crate::native_app::AppOut::Unit) => Outcome::Unit,
                    None => Outcome::ErrWin(87),
                }
            }
            ("penumbra.jobs", _) => {
                match crate::native_jobs::jobs_call(&mut self.jobs, name, args, heap) {
                    Some(crate::native_jobs::FsOut::Value(v)) => Outcome::Value(v),
                    Some(crate::native_jobs::FsOut::Unit) => Outcome::Unit,
                    Some(crate::native_jobs::FsOut::Bad(code)) => Outcome::ErrWin(code),
                    None => Outcome::ErrWin(87),
                }
            }
            ("penumbra.crypto", _) => {
                match crate::native_crypto::crypto_call(&mut self.crypto, name, args, heap) {
                    Some(crate::native_crypto::CryptoOut::Value(v)) => Outcome::Value(v),
                    Some(crate::native_crypto::CryptoOut::Unit) => Outcome::Unit,
                    Some(crate::native_crypto::CryptoOut::Bad(code)) => Outcome::ErrWin(code),
                    None => Outcome::ErrWin(87),
                }
            }
            ("com", "CoInitializeEx") => self.com_initialize(),
            ("com", "CoUninitialize") => self.com_uninitialize(),
            ("com", "CoCreateInstance") => self.com_create(args, heap),
            ("com", "CoCreateInstanceFromProgID") => self.com_create_progid(args, heap),
            ("com", "QueryInterface") => self.com_query_interface(args, heap),
            ("com", "RefCount") => self.com_refcount(args, heap),
            ("com", "Invoke") => self.com_invoke(args, heap),
            ("com", "Invoke4") => self.com_invoke4(args, heap),
            ("com", "InvokeWStr") => self.com_invoke_wstr(args, heap),
            ("com", "InvokeBool") => self.com_invoke_bool(args, heap),
            ("penumbra.data", "JsonGet") => {
                let json = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let path = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                match crate::data::json_get(&json, &path) {
                    Ok(s) => {
                        let units: Vec<u16> = s.encode_utf16().collect();
                        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                    }
                    Err(e) => {
                        self.log.push(format!("JsonGet({path})：{e}"));
                        Outcome::ErrWin(87)
                    }
                }
            }
            ("penumbra.data", "JsonCount") => {
                let json = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let path = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                match crate::data::json_count(&json, &path) {
                    Ok(n) => Outcome::Value(Val::I(n as i64)),
                    Err(e) => {
                        self.log.push(format!("JsonCount({path})：{e}"));
                        Outcome::ErrWin(87)
                    }
                }
            }
            ("penumbra.data", "JsonValid") => {
                let json = str_of(heap, args.first().unwrap_or(&Val::Unit));
                Outcome::Value(Val::I(if crate::data::json_valid(&json) { 1 } else { 0 }))
            }
            ("penumbra.data", "JsonEscape") => {
                let s = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let units: Vec<u16> = crate::data::json_escape(&s).encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.regex", "IsMatch") => {
                let pat = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let text = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                match crate::data::regex_is_match(&pat, &text) {
                    Ok(b) => Outcome::Value(Val::I(if b { 1 } else { 0 })),
                    Err(e) => {
                        self.log
                            .push(format!("正则 {} 无效：{e}", preview(&pat, 80)));
                        // IsMatch 的签名是 bool；模式非法时按“不匹配”处理，
                        // 不能把错误码塞进 bool 上转换成 true。
                        Outcome::Value(Val::I(0))
                    }
                }
            }
            ("penumbra.regex", "Replace") => {
                let pat = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let text = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let with = str_of(heap, args.get(2).unwrap_or(&Val::Unit));
                match crate::data::regex_replace(&pat, &text, &with) {
                    Ok(s) => {
                        let units: Vec<u16> = s.encode_utf16().collect();
                        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                    }
                    Err(e) => {
                        self.log
                            .push(format!("正则 {} 无效：{e}", preview(&pat, 80)));
                        Outcome::ErrWin(87)
                    }
                }
            }
            ("penumbra.regex", "FirstMatch") => {
                let pat = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let text = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                match crate::data::regex_first(&pat, &text) {
                    Ok(Some(s)) => {
                        let units: Vec<u16> = s.encode_utf16().collect();
                        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                    }
                    Ok(None) => Outcome::Unit,
                    Err(e) => {
                        self.log
                            .push(format!("正则 {} 无效：{e}", preview(&pat, 80)));
                        Outcome::Unit
                    }
                }
            }
            ("penumbra.path", "DirName")
            | ("penumbra.path", "BaseName")
            | ("penumbra.path", "Ext")
            | ("penumbra.path", "Stem") => {
                let p = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let s = match name {
                    "DirName" => crate::data::path_dirname(&p),
                    "BaseName" => crate::data::path_basename(&p),
                    "Ext" => crate::data::path_ext(&p),
                    _ => crate::data::path_stem(&p),
                };
                let units: Vec<u16> = s.encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.path", "ChangeExt") => {
                let p = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let e = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let units: Vec<u16> = crate::data::path_change_ext(&p, &e)
                    .encode_utf16()
                    .collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.path", "Combine") => {
                let a = str_of(heap, args.first().unwrap_or(&Val::Unit));
                let b = str_of(heap, args.get(1).unwrap_or(&Val::Unit));
                let units: Vec<u16> = crate::data::path_combine(&a, &b).encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.path", "IsAbsolute") => {
                let p = str_of(heap, args.first().unwrap_or(&Val::Unit));
                Outcome::Value(Val::I(if crate::data::path_is_absolute(&p) {
                    1
                } else {
                    0
                }))
            }
            ("penumbra.os", "Env") => {
                let key = str_of(heap, args.first().unwrap_or(&Val::Unit));
                match std::env::var(&key) {
                    Ok(v) if !v.is_empty() => {
                        let units: Vec<u16> = v.encode_utf16().collect();
                        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                    }
                    _ => Outcome::Unit,
                }
            }
            ("penumbra.os", "ArgCount") => {
                Outcome::Value(Val::I(prog_args().len() as i64))
            }
            ("penumbra.os", "Arg") => {
                let i = val_u32(args, 0) as usize;
                match prog_args().get(i).cloned() {
                    Some(a) => {
                        let units: Vec<u16> = a.encode_utf16().collect();
                        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                    }
                    None => Outcome::ErrWin(87),
                }
            }
            ("penumbra.os", "ExePath") => {
                let s = std::env::current_exe()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let units: Vec<u16> = s.encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.os", "Cwd") => {
                let s = std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                let units: Vec<u16> = s.encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.os", "NowMs") => {
                let d = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                Outcome::Value(Val::I(d.as_millis() as i64))
            }
            ("penumbra.os", "NowText") => {
                let units: Vec<u16> = crate::data::utc_now_text().encode_utf16().collect();
                Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
            }
            ("penumbra.os", "SleepMs") => {
                // Windows 的 Sleep 接受 DWORD；负数不能被解释成“约 49 天”。
                let ms = val_i(args, 0).max(0) as u64;
                std::thread::sleep(std::time::Duration::from_millis(ms));
                Outcome::Value(Val::Unit)
            }
            ("penumbra.os", "Exit") => {
                let code = val_u32(args, 0);
                std::process::exit(code as i32);
            }
            _ => {
                if let Some(dll) = abi.strip_prefix("dll:") {
                    return self.call_dll(
                        dll,
                        name,
                        CallSpec {
                            args,
                            ret_kind,
                            conv,
                            ret_conv,
                        },
                        heap,
                    );
                }
                self.log
                    .push(format!("unimplemented projection {abi}!{name}"));
                Outcome::ErrWin(120)
            }
        }
    }

    fn load_dll(&mut self, dll: &str) -> Result<usize, u32> {
        if let Some(h) = self.dll_cache.get(dll) {
            return Ok(*h);
        }
        let name_w = wide(dll);
        let h = unsafe { LoadLibraryW(name_w.as_ptr()) };
        if h.is_null() {
            return Err(self.last_error_or(126));
        }
        let key = dll.to_ascii_lowercase();
        self.dll_cache.insert(key, h as usize);
        Ok(h as usize)
    }

    fn brush_for(&mut self, color: u32) -> isize {
        brush_for_color(color)
    }

    fn apply_theme_form(&mut self, hwnd: isize, surface: u32) {
        if hwnd == 0 {
            return;
        }
        let brush = self.brush_for(surface);
        set_form_bg(hwnd, surface);
        unsafe {
            SetClassLongPtrW(hwnd as HWND, GCLP_HBRBACKGROUND, brush);
            InvalidateRect(hwnd as HWND, ptr::null(), 1);
        }
        let dark = {
            let r = surface & 0xFF;
            let g = (surface >> 8) & 0xFF;
            let b = (surface >> 16) & 0xFF;
            (r + g + b) / 3 < 100
        };
        self.apply_dwm_frame(hwnd, dark);
    }

    /// Windows 11 的圆角与深色标题栏；旧系统上调用失败会被静默忽略。
    fn apply_dwm_frame(&mut self, hwnd: isize, dark: bool) {
        if self.dwm.is_none() {
            let dll = wide("dwmapi.dll");
            let h = unsafe { LoadLibraryW(dll.as_ptr()) };
            if !h.is_null() {
                let p = unsafe {
                    GetProcAddress(h, c"DwmSetWindowAttribute".as_ptr() as *const u8)
                };
                self.dwm = p.map(|p| p as usize);
            }
        }
        let Some(proc) = self.dwm else { return };
        type DwmSetWindowAttribute =
            unsafe extern "system" fn(HWND, u32, *const c_void, u32) -> i32;
        let f: DwmSetWindowAttribute = unsafe { std::mem::transmute(proc) };
        // DWMWA_WINDOW_CORNER_PREFERENCE = 33, DWMWCP_ROUND = 2。
        let corner: u32 = 2;
        // DWMWA_USE_IMMERSIVE_DARK_MODE = 20。
        let mode: u32 = dark as u32;
        unsafe {
            f(hwnd as HWND, 33, &corner as *const u32 as *const c_void, 4);
            f(hwnd as HWND, 20, &mode as *const u32 as *const c_void, 4);
        }
    }

    /// 摘掉视觉样式，让自绘颜色的控件（进度条）真正用上我们给的色值。
    fn clear_window_theme(&mut self, hwnd: isize) {
        if self.uxtheme.is_none() {
            let dll = wide("uxtheme.dll");
            let h = unsafe { LoadLibraryW(dll.as_ptr()) };
            if !h.is_null() {
                let p = unsafe { GetProcAddress(h, c"SetWindowTheme".as_ptr() as *const u8) };
                self.uxtheme = p.map(|p| p as usize);
            }
        }
        let Some(proc) = self.uxtheme else { return };
        type SetWindowTheme = unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;
        let f: SetWindowTheme = unsafe { std::mem::transmute(proc) };
        let empty = wide("");
        unsafe {
            f(hwnd as HWND, empty.as_ptr(), empty.as_ptr());
        }
    }

    fn set_window_theme(&mut self, hwnd: isize) {
        if self.uxtheme.is_none() {
            let dll = wide("uxtheme.dll");
            let h = unsafe { LoadLibraryW(dll.as_ptr()) };
            if !h.is_null() {
                let p = unsafe { GetProcAddress(h, c"SetWindowTheme".as_ptr() as *const u8) };
                self.uxtheme = p.map(|p| p as usize);
            }
        }
        let Some(proc) = self.uxtheme else { return };
        type SetWindowTheme = unsafe extern "system" fn(HWND, *const u16, *const u16) -> i32;
        let f: SetWindowTheme = unsafe { std::mem::transmute(proc) };
        let explorer = wide("Explorer");
        unsafe {
            f(hwnd as HWND, explorer.as_ptr(), ptr::null());
        }
    }

    fn apply_theme_control(
        &mut self,
        hwnd: isize,
        kind: i32,
        surface: u32,
        text: u32,
        accent: u32,
        font_size: i32,
    ) {
        if hwnd == 0 {
            return;
        }
        let font = font_for(font_size);
        let transparent = matches!(kind, 1 | 6 | 7 | 13 | 14);
        // 输入类控件一律白底：主题底色是窗口的，套在编辑框上会变成灰底，
        // 与任何一套桌面版式都不像。ComboBox / DateTimePicker 同属“输入面”。
        let background = if matches!(kind, 2 | 5 | 9 | 12) {
            0xFFFFFF
        } else {
            surface
        };
        set_ui_style(
            hwnd,
            UiStyle {
                foreground: text,
                background,
                transparent,
            },
        );
        unsafe {
            // WM_SETFONT = 0x0030；第二个参数让控件立即用新字体重绘。
            SendMessageW(hwnd as HWND, 0x0030, font as usize, 1);
            InvalidateRect(hwnd as HWND, ptr::null(), 1);
        }
        if matches!(kind, 0 | 2 | 3 | 4 | 5 | 8 | 9 | 10 | 11 | 12) {
            self.set_window_theme(hwnd);
        }
        // 单行 EDIT 的文字默认贴着 1px 边框，加一点左右内边距才不显得“挤在格子里”。
        // EM_SETMARGINS = 0x00D3，EC_LEFTMARGIN|EC_RIGHTMARGIN = 0x0003。
        if matches!(kind, 2 | 5) {
            let pad = 8u32;
            let margins = (pad & 0xFFFF) | ((pad & 0xFFFF) << 16);
            unsafe {
                SendMessageW(hwnd as HWND, 0x00D3, 0x0003, margins as isize);
            }
        }
        // 进度条：视觉样式开着的时候 PBM_SETBARCOLOR 直接被忽略，必须先摘掉主题再上色，
        // 否则永远是那条 1995 年配色表的亮绿。
        if kind == 10 {
            self.clear_window_theme(hwnd);
            // PBM_SETBARCOLOR = 0x0409，PBM_SETBKCOLOR = 0x2001。
            unsafe {
                SendMessageW(hwnd as HWND, 0x2001, 0, 0xE8EDF3isize);
                SendMessageW(hwnd as HWND, 0x0409, 0, accent as isize);
            }
        }
    }

    /// 只改字号，不动配色：界面上总有那么一个控件（图标、大标题）
    /// 需要和正文不一样的字号，而主题色仍是整套统一的。
    fn set_control_font(&mut self, hwnd: isize, font_size: i32) {
        if hwnd == 0 {
            return;
        }
        let font = font_for(font_size);
        unsafe {
            SendMessageW(hwnd as HWND, 0x0030, font as usize, 1);
            InvalidateRect(hwnd as HWND, ptr::null(), 1);
        }
    }

    fn paint_control_color(&mut self, hdc: HDC, hwnd: isize) -> isize {
        let style = ui_style_of(hwnd).unwrap_or(UiStyle {
            foreground: 0x1F2328,
            background: 0xF7F8FA,
            transparent: false,
        });
        unsafe {
            SetBkMode(hdc, if style.transparent { 1 } else { 2 });
            SetTextColor(hdc, style.foreground);
            SetBkColor(hdc, style.background);
        }
        if style.transparent {
            // 透明控件必须回 HOLLOW_BRUSH。回一个实色画刷时，控件会老老实实把那块
            // 颜色刷出来——界面上每行文字都顶着一块灰方块，正是“上世纪的灰盒子”。
            // GDI 的 HOLLOW_BRUSH 序号是 5（与 WHITE_BRUSH=0 同一套 stock object）。
            return unsafe { GetStockObject(5) } as isize;
        }
        self.brush_for(style.background)
    }

    fn erase_background(&mut self, hwnd: isize, hdc: HDC) {
        let color = form_bg_of(hwnd)
            .or_else(|| ui_style_of(hwnd).map(|s| s.background))
            .unwrap_or(0xF7F8FA);
        let brush = self.brush_for(color);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        unsafe {
            GetClientRect(hwnd as HWND, &mut rect);
            FillRect(hdc, &rect, brush as *mut c_void);
        }
    }

    /// `[DllImport]` 的动态入口：LoadLibrary + GetProcAddress + Windows x64 ABI。
    /// 整数/指针走 RCX/RDX/R8/R9，浮点走 XMM0–XMM3，第 5 个起的实参走影子空间后的栈槽；
    /// 指针型对象在调用期间保持存活，缓冲区调用后回写。
    fn call_dll(&mut self, dll: &str, entry: &str, spec: CallSpec<'_>, heap: &mut Heap) -> Outcome {
        let CallSpec {
            args,
            ret_kind,
            conv,
            ret_conv,
        } = spec;
        let module = match self.load_dll(dll) {
            Ok(h) => h,
            Err(e) => {
                self.log
                    .push(format!("dll:{dll}!{entry} 加载模块失败（WinError {e}）"));
                return Outcome::ErrWin(e);
            }
        };
        let proc_name: Vec<u8> = entry.bytes().chain(std::iter::once(0)).collect();
        let proc = unsafe { GetProcAddress(module as *mut c_void, proc_name.as_ptr()) };
        let proc = match proc {
            Some(p) => p as usize,
            None => {
                let e = self.last_error_or(127);
                self.log
                    .push(format!("dll:{dll}!{entry} 找不到导出入口（WinError {e}）"));
                return Outcome::ErrWin(e);
            }
        };
        let mut int_regs = [0u64; 4];
        let mut float_regs = [0u64; 4];
        let mut stack_args: Vec<u64> = Vec::new();
        let mut keep_wide: Vec<Vec<u16>> = Vec::new();
        let mut keep_narrow: Vec<Vec<u8>> = Vec::new();
        let mut buffers: Vec<(u32, *mut u8, usize)> = Vec::new();
        for (i, v) in args.iter().enumerate() {
            let abi = conv.get(i).map(|s| s.as_str()).unwrap_or("");
            let is_float = matches!(abi, "float32" | "float64");
            let slot = match (abi, v) {
                // 任务句柄不是可封送的值：投影边界上一律按 0 传，避免把调度器编号漏给系统 API。
                (_, Val::Task(_)) => 0u64,
                // 类型转换要求说这里是窄字符串：按 UTF-8 落地，指针在调用期间有效。
                ("lpstr", Val::O(id)) => {
                    let s = str_of(heap, v);
                    let _ = id;
                    let mut b: Vec<u8> = s.into_bytes();
                    b.push(0);
                    let p = b.as_ptr() as u64;
                    keep_narrow.push(b);
                    p
                }
                // 宽字符串：UTF-16 + 终止符。
                ("lpcwstr", Val::O(_)) | ("", Val::O(_)) => match heap.get(match v {
                    Val::O(id) => *id,
                    _ => 0,
                }) {
                    Some(HeapObj::WStr(u)) => {
                        let mut w = u.clone();
                        w.push(0);
                        let p = w.as_ptr() as u64;
                        keep_wide.push(w);
                        p
                    }
                    Some(HeapObj::Str(s)) => {
                        let w = wide(s);
                        let p = w.as_ptr() as u64;
                        keep_wide.push(w);
                        p
                    }
                    Some(HeapObj::Buffer { data }) => {
                        let p = data.as_ptr() as *mut u8;
                        buffers.push((
                            match v {
                                Val::O(id) => *id,
                                _ => 0,
                            },
                            p,
                            data.len(),
                        ));
                        p as u64
                    }
                    Some(HeapObj::Handle { native, .. }) => *native as u64,
                    Some(HeapObj::ComObject { ptr, .. }) => *ptr as u64,
                    _ => {
                        self.log
                            .push(format!("dll:{dll}!{entry} 参数 {i} 不支持按值传递该堆对象"));
                        return Outcome::ErrWin(87);
                    }
                },
                // 缓冲区：调用后把机器写入的内容回写到语言侧对象。
                ("buffer", Val::O(id)) => match heap.get(*id) {
                    Some(HeapObj::Buffer { data }) => {
                        let p = data.as_ptr() as *mut u8;
                        buffers.push((*id, p, data.len()));
                        p as u64
                    }
                    _ => 0,
                },
                ("float32", Val::F(f)) => (*f as f32).to_bits() as u64,
                ("float32", Val::I(n)) => (*n as f32).to_bits() as u64,
                ("float64", Val::F(f)) => f.to_bits(),
                ("float64", Val::I(n)) => (*n as f64).to_bits(),
                ("bool32", Val::I(n)) => u64::from(*n != 0),
                ("bool32", Val::Unit) => 0,
                (_, Val::Unit) => 0,
                (_, Val::I(n)) => *n as u64,
                (_, Val::F(_)) if is_float => 0,
                (_, Val::F(_)) => {
                    self.log.push(format!(
                        "dll:{dll}!{entry} 参数 {i} 是浮点但 ABI 要求 `{abi}`；请把转换要求写成 float32/float64"
                    ));
                    return Outcome::ErrWin(87);
                }
                (_, Val::O(_)) => match heap.get(match v {
                    Val::O(id) => *id,
                    _ => 0,
                }) {
                    Some(HeapObj::WStr(u)) => {
                        let mut w = u.clone();
                        w.push(0);
                        let p = w.as_ptr() as u64;
                        keep_wide.push(w);
                        p
                    }
                    Some(HeapObj::Str(s)) => {
                        let w = wide(s);
                        let p = w.as_ptr() as u64;
                        keep_wide.push(w);
                        p
                    }
                    Some(HeapObj::Handle { native, .. }) => *native as u64,
                    Some(HeapObj::ComObject { ptr, .. }) => *ptr as u64,
                    _ => {
                        self.log
                            .push(format!("dll:{dll}!{entry} 参数 {i} 不支持按值传递该堆对象"));
                        return Outcome::ErrWin(87);
                    }
                },
            };
            if i < 4 {
                if is_float {
                    float_regs[i] = slot;
                } else {
                    int_regs[i] = slot;
                }
            } else {
                stack_args.push(slot);
            }
        }
        if std::env::var_os("PNB_TRACE_DLL").is_some() {
            eprintln!(
                "dll call {dll}!{entry} args={} stack={}",
                args.len(),
                stack_args.len()
            );
        }
        let (r, xmm0) = unsafe { win64_call(proc, int_regs, float_regs, &stack_args) };
        if std::env::var_os("PNB_TRACE_DLL").is_some() {
            eprintln!("dll return {dll}!{entry} rax={r} xmm0={xmm0}");
        }
        for (id, ptr, len) in buffers {
            if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
                unsafe {
                    data.clear();
                    data.extend_from_slice(std::slice::from_raw_parts(ptr, len));
                }
            }
        }
        if ret_kind == 3 {
            return Outcome::Unit;
        }
        if ret_conv == "lpcwstr" || ret_conv == "lpstr" {
            if r == 0 {
                return Outcome::Value(Val::Unit);
            }
            let text = unsafe {
                if ret_conv == "lpcwstr" {
                    let mut len = 0usize;
                    let p = r as *const u16;
                    while *p.add(len) != 0 {
                        len += 1;
                        if len > 64 * 1024 {
                            break;
                        }
                    }
                    std::slice::from_raw_parts(p, len).to_vec()
                } else {
                    let mut len = 0usize;
                    let p = r as *const u8;
                    while *p.add(len) != 0 {
                        len += 1;
                        if len > 64 * 1024 {
                            break;
                        }
                    }
                    let bytes = std::slice::from_raw_parts(p, len);
                    let s = String::from_utf8_lossy(bytes).into_owned();
                    return Outcome::Value(Val::O(heap.alloc(HeapObj::Str(s))));
                }
            };
            return Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(text))));
        }
        if ret_conv == "float32" {
            return Outcome::Value(Val::F(f32::from_bits(xmm0 as u32) as f64));
        }
        if ret_conv == "float64" {
            return Outcome::Value(Val::F(f64::from_bits(xmm0)));
        }
        if ret_conv == "bool32" || ret_conv == "bool" {
            return Outcome::Value(Val::I(i64::from((r as u32) != 0)));
        }
        if ret_kind == 4 {
            return Outcome::Value(self.new_handle(heap, "Dll", dll, r as isize));
        }
        Outcome::Value(Val::I(r as i64))
    }

    fn val_hwnd(&self, v: Val, heap: &Heap) -> HWND {
        let _ = self;
        handle_hwnd(heap, v)
    }

    fn window_val(&mut self, hwnd: HWND, heap: &mut Heap) -> Val {
        if hwnd.is_null() {
            return Val::Unit;
        }
        if let Some(id) = self.window_handles.get(&(hwnd as isize)).copied() {
            return Val::O(id);
        }
        let id = self.new_handle(heap, "Window", "user32", hwnd as isize);
        if let Val::O(id) = id {
            if let Some(HeapObj::Handle { native, closed, .. }) = heap.get_mut(id) {
                *native = hwnd as isize as i64;
                // 这是“某个已存在窗口的引用”（消息里的 hwnd、GetParent 之类），不是创建者。
                // VM 回收这个值时不能 DestroyWindow——否则第一条消息一处理完，窗口就没了。
                *closed = true;
            }
        }
        id
    }

    fn http_get_string(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let url = str_of(heap, args.first().unwrap_or(&Val::Unit));
        let parsed = match parse_http_url(&url) {
            Some(p) => p,
            None => return Outcome::ErrWin(0x800C_0005),
        };
        let agent = wide("Penumbra/1.0");
        let session = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                ptr::null(),
                ptr::null(),
                0,
            )
        };
        if session.is_null() {
            return Outcome::ErrWin(self.last_error_or(12029));
        }
        let host = wide(&parsed.host);
        let connect = unsafe { WinHttpConnect(session, host.as_ptr(), parsed.port, 0) };
        if connect.is_null() {
            unsafe { WinHttpCloseHandle(session) };
            return Outcome::ErrWin(self.last_error_or(12029));
        }
        let path = wide(&parsed.path);
        let verb = wide("GET");
        let flags = if parsed.secure {
            WINHTTP_FLAG_SECURE
        } else {
            0
        };
        let request = unsafe {
            WinHttpOpenRequest(
                connect,
                verb.as_ptr(),
                path.as_ptr(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                flags,
            )
        };
        if request.is_null() {
            unsafe {
                WinHttpCloseHandle(connect);
                WinHttpCloseHandle(session);
            }
            return Outcome::ErrWin(self.last_error_or(12029));
        }
        let mut ok = unsafe { WinHttpSendRequest(request, ptr::null(), 0, ptr::null(), 0, 0, 0) };
        if ok != 0 {
            ok = unsafe { WinHttpReceiveResponse(request, ptr::null_mut()) };
        }
        if ok == 0 {
            let err = self.last_error_or(12029);
            unsafe {
                WinHttpCloseHandle(request);
                WinHttpCloseHandle(connect);
                WinHttpCloseHandle(session);
            }
            return Outcome::ErrWin(err);
        }
        let mut body = Vec::new();
        loop {
            let mut buf = [0u8; 8192];
            let mut got = 0u32;
            let r = unsafe {
                WinHttpReadData(
                    request,
                    buf.as_mut_ptr() as *mut c_void,
                    buf.len() as u32,
                    &mut got,
                )
            };
            if r == 0 {
                break;
            }
            if got == 0 {
                break;
            }
            body.extend_from_slice(&buf[..got as usize]);
        }
        unsafe {
            WinHttpCloseHandle(request);
            WinHttpCloseHandle(connect);
            WinHttpCloseHandle(session);
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        let units: Vec<u16> = text.encode_utf16().collect();
        self.log
            .push(format!("http GET {url} {} bytes", body.len()));
        Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
    }

    fn com_initialize(&mut self) -> Outcome {
        if !self.com_initialized {
            unsafe { windows_sys::Win32::System::Com::CoInitializeEx(ptr::null(), 2) };
            // The class factory is created lazily by com_create; COM itself is now real.
            self.com_initialized = true;
        }
        self.log.push("com CoInitializeEx".into());
        Outcome::Unit
    }

    fn com_uninitialize(&mut self) -> Outcome {
        if let Some(cookie) = self.com_cookie.take() {
            unsafe { windows_sys::Win32::System::Com::CoRevokeClassObject(cookie) };
        }
        if self.com_initialized {
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() };
            self.com_initialized = false;
        }
        self.log.push("com CoUninitialize".into());
        Outcome::Unit
    }

    fn com_create(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let _ = args;
        self.ensure_com_factory();
        let clsid = demo_clsid();
        let iid = if val_u32(args, 1) == 2 {
            IID_IUNKNOWN
        } else {
            IID_IDISPATCH
        };
        let mut ptr: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            windows_sys::Win32::System::Com::CoCreateInstance(
                &clsid,
                ptr::null_mut(),
                1,
                &iid,
                &mut ptr,
            )
        };
        if hr < 0 || ptr.is_null() {
            return Outcome::ErrWin(hr as u32);
        }
        let id = heap.alloc(HeapObj::ComObject {
            iid: 2,
            refs: 1,
            released: false,
            ptr: ptr as usize,
        });
        self.log.push(format!("com CoCreateInstance -> #{id}"));
        Outcome::Value(Val::O(id))
    }

    fn com_create_progid(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let id = match args.first().copied() {
            Some(Val::O(id)) => id,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let units = match heap.get(id) {
            Some(HeapObj::WStr(units)) => {
                let mut text = units.clone();
                if text.last().copied() != Some(0) {
                    text.push(0);
                }
                text
            }
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let _ = self.com_initialize();
        let mut clsid = windows_sys::core::GUID {
            data1: 0,
            data2: 0,
            data3: 0,
            data4: [0; 8],
        };
        let hr =
            unsafe { windows_sys::Win32::System::Com::CLSIDFromProgID(units.as_ptr(), &mut clsid) };
        if hr < 0 {
            self.log
                .push(format!("com CLSIDFromProgID failed 0x{:08X}", hr as u32));
            return Outcome::ErrWin(hr as u32);
        }
        let mut ptr: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            windows_sys::Win32::System::Com::CoCreateInstance(
                &clsid,
                ptr::null_mut(),
                1, // CLSCTX_INPROC_SERVER
                &IID_IDISPATCH,
                &mut ptr,
            )
        };
        if hr < 0 || ptr.is_null() {
            self.log.push(format!(
                "com CoCreateInstance(ProgID) failed 0x{:08X}",
                hr as u32
            ));
            return Outcome::ErrWin(hr as u32);
        }
        let id = heap.alloc(HeapObj::ComObject {
            iid: 3,
            refs: 1,
            released: false,
            ptr: ptr as usize,
        });
        self.log
            .push(format!("com CoCreateInstance(ProgID) -> #{id}"));
        Outcome::Value(Val::O(id))
    }

    fn ensure_com_factory(&mut self) {
        if self.com_cookie.is_some() {
            return;
        }
        let factory = create_class_factory();
        let clsid = demo_clsid();
        let mut cookie = 0u32;
        let hr = unsafe {
            windows_sys::Win32::System::Com::CoRegisterClassObject(
                &clsid,
                factory,
                1,
                1,
                &mut cookie,
            )
        };
        if hr >= 0 {
            self.com_cookie = Some(cookie);
            self.com_factory = Some(factory);
        }
    }

    fn com_query_interface(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let id = match args.first().copied() {
            Some(Val::O(id)) => id,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let (ptr, iid) = match heap.get(id) {
            Some(HeapObj::ComObject { ptr, .. }) => (
                *ptr,
                if val_u32(args, 1) == 2 {
                    IID_IUNKNOWN
                } else {
                    IID_IDISPATCH
                },
            ),
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let mut out: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            ((*vtbl).QueryInterface)(ptr as *mut c_void, &iid, &mut out)
        };
        if hr < 0 || out.is_null() {
            return Outcome::ErrWin(hr as u32);
        }
        let nid = heap.alloc(HeapObj::ComObject {
            iid: val_u32(args, 1),
            refs: 1,
            released: false,
            ptr: out as usize,
        });
        self.log.push(format!("com QueryInterface -> #{nid}"));
        Outcome::Value(Val::O(nid))
    }

    fn com_refcount(&mut self, args: &[Val], heap: &Heap) -> Outcome {
        let ptr = match args.first().copied() {
            Some(Val::O(id)) => match heap.get(id) {
                Some(HeapObj::ComObject { ptr, .. }) => *ptr,
                _ => return Outcome::ErrWin(0x8000_4002),
            },
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let n = unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            let n = ((*vtbl).AddRef)(ptr as *mut c_void);
            ((*vtbl).Release)(ptr as *mut c_void);
            n as i64
        };
        Outcome::Value(Val::I(n.saturating_sub(1)))
    }

    fn com_invoke4(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let values: Vec<Val> = args.iter().skip(2).take(4).copied().collect();
        self.com_invoke_values(args, heap, &values, CallResult::U32, false)
    }

    fn com_invoke_wstr(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let values: Vec<Val> = args.iter().skip(2).take(1).copied().collect();
        self.com_invoke_values(args, heap, &values, CallResult::WStr, false)
    }

    fn com_invoke_bool(&mut self, args: &[Val], heap: &mut Heap) -> Outcome {
        let values: Vec<Val> = args.iter().skip(2).take(1).copied().collect();
        self.com_invoke_values(args, heap, &values, CallResult::Bool, true)
    }

    fn com_invoke_values(
        &mut self,
        args: &[Val],
        heap: &mut Heap,
        values: &[Val],
        result_kind: CallResult,
        bool_args: bool,
    ) -> Outcome {
        let id = match args.first().copied() {
            Some(Val::O(id)) => id,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let ptr = match heap.get(id) {
            Some(HeapObj::ComObject { ptr, .. }) => *ptr,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let slot = val_u32(args, 1) as i32;
        let mut bstrs: Vec<*const u16> = Vec::new();
        // Dispparams 的参数顺序是逆序：最后一个实参在 rgvarg[0]。
        let mut variants: Vec<Variant> = Vec::with_capacity(values.len());
        for value in values.iter().rev() {
            let mut variant = Variant {
                vt: VT_EMPTY,
                r1: 0,
                r2: 0,
                r3: 0,
                data: 0,
                pad: 0,
            };
            match value {
                Val::I(v) => {
                    if bool_args {
                        variant.vt = VT_BOOL;
                        variant.data = if *v != 0 { 0xFFFF } else { 0 };
                    } else {
                        variant.vt = VT_I4;
                        variant.data = *v as u32 as u64;
                    }
                }
                Val::F(v) => {
                    variant.vt = VT_R8;
                    variant.data = v.to_bits();
                }
                Val::O(obj) => match heap.get(*obj) {
                    Some(HeapObj::WStr(units)) => {
                        let mut text = units.clone();
                        if text.last().copied() != Some(0) {
                            text.push(0);
                        }
                        let bstr = unsafe { SysAllocString(text.as_ptr()) };
                        if bstr.is_null() {
                            for b in &bstrs {
                                unsafe { SysFreeString(*b) };
                            }
                            return Outcome::ErrWin(0x8007_0008);
                        }
                        bstrs.push(bstr);
                        variant.vt = VT_BSTR;
                        variant.data = bstr as usize as u64;
                    }
                    Some(HeapObj::Str(text)) => {
                        let units: Vec<u16> =
                            text.encode_utf16().chain(std::iter::once(0)).collect();
                        let bstr = unsafe { SysAllocString(units.as_ptr()) };
                        if bstr.is_null() {
                            for b in &bstrs {
                                unsafe { SysFreeString(*b) };
                            }
                            return Outcome::ErrWin(0x8007_0008);
                        }
                        bstrs.push(bstr);
                        variant.vt = VT_BSTR;
                        variant.data = bstr as usize as u64;
                    }
                    _ => {
                        variant.vt = VT_EMPTY;
                    }
                },
                Val::Unit => {}
                // 任务句柄不能变成 Variant：按空值封送，不把调度器编号泄漏给 COM 对端。
                Val::Task(_) => {
                    variant.vt = VT_EMPTY;
                }
            }
            variants.push(variant);
        }
        let mut params = Dispparams {
            rgvarg: variants.as_mut_ptr(),
            rgdispidNamedArgs: ptr::null_mut(),
            cArgs: variants.len() as u32,
            cNamedArgs: 0,
        };
        let mut result = Variant {
            vt: VT_EMPTY,
            r1: 0,
            r2: 0,
            r3: 0,
            data: 0,
            pad: 0,
        };
        let hr = unsafe {
            let vtbl = *(ptr as *const *const IDispatchVtbl);
            ((*vtbl).Invoke)(
                ptr as *mut c_void,
                slot,
                &IID_NULL,
                0,
                1,
                &mut params,
                &mut result,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        for b in &bstrs {
            unsafe { SysFreeString(*b) };
        }
        if hr < 0 {
            return Outcome::ErrWin(hr as u32);
        }
        let outcome = match result_kind {
            CallResult::WStr => {
                if result.vt != VT_BSTR {
                    Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(Vec::new()))))
                } else {
                    let bstr = result.data as *const u16;
                    let mut units = Vec::new();
                    if !bstr.is_null() {
                        let mut i = 0usize;
                        unsafe {
                            while i < 1_000_000 && *bstr.add(i) != 0 {
                                units.push(*bstr.add(i));
                                i += 1;
                            }
                            SysFreeString(bstr);
                        }
                    }
                    Outcome::Value(Val::O(heap.alloc(HeapObj::WStr(units))))
                }
            }
            CallResult::Bool => Outcome::Value(Val::I(if result.data != 0 { 1 } else { 0 })),
            CallResult::U32 => Outcome::Value(Val::I(result.data as u32 as i64)),
        };
        self.log.push(format!(
            "com Invoke slot={slot} args={} vt={} -> {}",
            values.len(),
            result.vt,
            result.data
        ));
        outcome
    }

    fn com_invoke(&mut self, args: &[Val], heap: &Heap) -> Outcome {
        let id = match args.first().copied() {
            Some(Val::O(id)) => id,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let ptr = match heap.get(id) {
            Some(HeapObj::ComObject { ptr, .. }) => *ptr,
            _ => return Outcome::ErrWin(0x8000_4002),
        };
        let slot = val_u32(args, 1) as i32;
        let arg = val_u32(args, 2);
        let mut variant = Variant {
            vt: VT_I4,
            r1: 0,
            r2: 0,
            r3: 0,
            data: arg as u64,
            pad: 0,
        };
        let mut params = Dispparams {
            rgvarg: &mut variant,
            rgdispidNamedArgs: ptr::null_mut(),
            cArgs: 1,
            cNamedArgs: 0,
        };
        let mut result = Variant {
            vt: 0,
            r1: 0,
            r2: 0,
            r3: 0,
            data: 0,
            pad: 0,
        };
        let hr = unsafe {
            let vtbl = *(ptr as *const *const IDispatchVtbl);
            ((*vtbl).Invoke)(
                ptr as *mut c_void,
                slot,
                &IID_NULL,
                0,
                1, // DISPATCH_METHOD
                &mut params,
                &mut result,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if hr < 0 {
            return Outcome::ErrWin(hr as u32);
        }
        self.log.push(format!(
            "com Invoke slot={slot} arg={arg} -> {}",
            result.data
        ));
        Outcome::Value(Val::I(result.data as i64))
    }

/// COM 对象加引用（`IUnknown::AddRef`）。`ptr` 为 0 时直接返回。
    pub fn com_addref(&mut self, ptr: usize) {
        if ptr == 0 {
            return;
        }
        unsafe {
            let vtbl = *(ptr as *const *const IUnknownVtbl);
            ((*vtbl).AddRef)(ptr as *mut c_void);
        }
    }

/// 释放堆上的 COM 对象：引用计数减一，归零时调 `Release` 并标记已释放。
///
/// 标记 `released` 而不是立刻删对象，是为了让后续误用能报“已释放”而不是读到野指针。
    pub fn release_com(&mut self, heap: &mut Heap, id: u32) {
        let (ptr, refs, released) = match heap.get(id) {
            Some(HeapObj::ComObject {
                ptr,
                refs,
                released,
                ..
            }) => (*ptr, *refs, *released),
            _ => return,
        };
        if released {
            return;
        }
        if refs > 0 {
            if let Some(HeapObj::ComObject { refs, released, .. }) = heap.get_mut(id) {
                *refs -= 1;
                if *refs == 0 {
                    *released = true;
                }
            }
        }
        if ptr != 0 {
            unsafe {
                let vtbl = *(ptr as *const *const IUnknownVtbl);
                let remaining = ((*vtbl).Release)(ptr as *mut c_void);
                self.log.push(format!("com Release #{id} -> {remaining}"));
                if remaining == 0 {
                    self.log.push(format!("com destroy #{id}"));
                }
                return;
            }
        }
        let n = refs.saturating_sub(1);
        self.log.push(format!("com Release #{id} -> {n}"));
        if n == 0 {
            self.log.push(format!("com destroy #{id}"));
        }
    }
}

#[repr(C)]
#[allow(non_snake_case)]
struct IUnknownVtbl {
    QueryInterface: unsafe extern "system" fn(
        *mut c_void,
        *const windows_sys::core::GUID,
        *mut *mut c_void,
    ) -> i32,
    AddRef: unsafe extern "system" fn(*mut c_void) -> u32,
    Release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct IDispatchVtbl {
    QueryInterface: unsafe extern "system" fn(
        *mut c_void,
        *const windows_sys::core::GUID,
        *mut *mut c_void,
    ) -> i32,
    AddRef: unsafe extern "system" fn(*mut c_void) -> u32,
    Release: unsafe extern "system" fn(*mut c_void) -> u32,
    GetTypeInfoCount: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    GetTypeInfo: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32,
    GetIDsOfNames: unsafe extern "system" fn(
        *mut c_void,
        *const windows_sys::core::GUID,
        *const *const u16,
        u32,
        u32,
        *mut i32,
    ) -> i32,
    Invoke: unsafe extern "system" fn(
        *mut c_void,
        i32,
        *const windows_sys::core::GUID,
        u32,
        u16,
        *const Dispparams,
        *mut Variant,
        *mut c_void,
        *mut u32,
    ) -> i32,
}

#[repr(C)]
struct DemoObject {
    vtbl: *const IDispatchVtbl,
    refs: u32,
}

#[repr(C)]
struct ClassFactory {
    vtbl: *const IClassFactoryVtbl,
    refs: u32,
}

#[repr(C)]
#[allow(non_snake_case)]
struct IClassFactoryVtbl {
    QueryInterface: unsafe extern "system" fn(
        *mut c_void,
        *const windows_sys::core::GUID,
        *mut *mut c_void,
    ) -> i32,
    AddRef: unsafe extern "system" fn(*mut c_void) -> u32,
    Release: unsafe extern "system" fn(*mut c_void) -> u32,
    CreateInstance: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const windows_sys::core::GUID,
        *mut *mut c_void,
    ) -> i32,
    LockServer: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

#[repr(C)]
struct Variant {
    vt: u16,
    r1: u16,
    r2: u16,
    r3: u16,
    data: u64,
    pad: u64,
}

#[repr(C)]
#[allow(non_snake_case)]
struct Dispparams {
    rgvarg: *mut Variant,
    rgdispidNamedArgs: *mut i32,
    cArgs: u32,
    cNamedArgs: u32,
}

const S_OK: i32 = 0;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110u32 as i32;
const VT_EMPTY: u16 = 0;
const VT_I4: u16 = 3;
const VT_R8: u16 = 5;
const VT_BSTR: u16 = 8;
const VT_BOOL: u16 = 11;

#[derive(Clone, Copy)]
enum CallResult {
    U32,
    WStr,
    Bool,
}

const IID_IUNKNOWN: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDISPATCH: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x0002_0400,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_ICLASSFACTORY: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0x0000_0001,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_NULL: windows_sys::core::GUID = windows_sys::core::GUID {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0; 8],
};

fn demo_clsid() -> windows_sys::core::GUID {
    windows_sys::core::GUID {
        data1: 0x504E_4243,
        data2: 0x0001,
        data3: 0x0000,
        data4: [0x50, 0x45, 0x4E, 0x55, 0x4D, 0x42, 0x52, 0x41],
    }
}

fn iid_is(iid: *const windows_sys::core::GUID, want: windows_sys::core::GUID) -> bool {
    if iid.is_null() {
        return false;
    }
    let got = unsafe { *iid };
    got.data1 == want.data1
        && got.data2 == want.data2
        && got.data3 == want.data3
        && got.data4 == want.data4
}

unsafe extern "system" fn demo_query_interface(
    this: *mut c_void,
    iid: *const windows_sys::core::GUID,
    out: *mut *mut c_void,
) -> i32 {
    if iid_is(iid, IID_IUNKNOWN) || iid_is(iid, IID_IDISPATCH) {
        *out = this;
        demo_add_ref(this);
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn demo_add_ref(this: *mut c_void) -> u32 {
    let obj = &mut *(this as *mut DemoObject);
    obj.refs += 1;
    obj.refs
}

unsafe extern "system" fn demo_release(this: *mut c_void) -> u32 {
    let obj = &mut *(this as *mut DemoObject);
    if obj.refs > 0 {
        obj.refs -= 1;
    }
    if obj.refs == 0 {
        drop(Box::from_raw(this as *mut DemoObject));
        0
    } else {
        obj.refs
    }
}

unsafe extern "system" fn demo_get_type_info_count(_this: *mut c_void, out: *mut u32) -> i32 {
    if !out.is_null() {
        *out = 0;
    }
    S_OK
}

unsafe extern "system" fn demo_get_type_info(
    _this: *mut c_void,
    _ti: u32,
    _lcid: u32,
    out: *mut *mut c_void,
) -> i32 {
    if !out.is_null() {
        *out = std::ptr::null_mut();
    }
    E_NOTIMPL
}

unsafe extern "system" fn demo_get_ids_of_names(
    _this: *mut c_void,
    _riid: *const windows_sys::core::GUID,
    _names: *const *const u16,
    _count: u32,
    _lcid: u32,
    _dispids: *mut i32,
) -> i32 {
    E_NOTIMPL
}

unsafe extern "system" fn demo_invoke(
    _this: *mut c_void,
    dispid: i32,
    _riid: *const windows_sys::core::GUID,
    _lcid: u32,
    _flags: u16,
    params: *const Dispparams,
    result: *mut Variant,
    _excep: *mut c_void,
    _arg_err: *mut u32,
) -> i32 {
    if params.is_null() || (*params).rgvarg.is_null() || (*params).cArgs == 0 {
        return 0x8002_0005u32 as i32; // DISP_E_BADPARAMCOUNT
    }
    if dispid != 3 {
        return 0x8002_0006u32 as i32; // DISP_E_MEMBERNOTFOUND
    }
    let count = (*params).cArgs as usize;
    let args = std::slice::from_raw_parts((*params).rgvarg, count);
    let first = &args[0];
    let value = match first.vt {
        VT_BSTR => {
            if result.is_null() {
                return S_OK;
            }
            let copy = SysAllocString(first.data as *const u16);
            if copy.is_null() {
                return 0x8007_0008u32 as i32;
            }
            (*result).vt = VT_BSTR;
            (*result).data = copy as usize as u64;
            return S_OK;
        }
        VT_BOOL => {
            let v = args
                .iter()
                .filter(|a| a.vt == VT_BOOL && a.data != 0)
                .count() as u64;
            v
        }
        _ => {
            let sum: i64 = args
                .iter()
                .filter(|a| a.vt == VT_I4)
                .map(|a| a.data as u32 as i64)
                .sum();
            if count == 1 {
                (sum as u64).saturating_mul(2)
            } else {
                sum as u64
            }
        }
    };
    if !result.is_null() {
        (*result).vt = if first.vt == VT_BOOL { VT_BOOL } else { VT_I4 };
        (*result).data = value;
    }
    S_OK
}

static DEMO_VTBL: IDispatchVtbl = IDispatchVtbl {
    QueryInterface: demo_query_interface,
    AddRef: demo_add_ref,
    Release: demo_release,
    GetTypeInfoCount: demo_get_type_info_count,
    GetTypeInfo: demo_get_type_info,
    GetIDsOfNames: demo_get_ids_of_names,
    Invoke: demo_invoke,
};

unsafe extern "system" fn factory_query_interface(
    this: *mut c_void,
    iid: *const windows_sys::core::GUID,
    out: *mut *mut c_void,
) -> i32 {
    if iid_is(iid, IID_IUNKNOWN) || iid_is(iid, IID_ICLASSFACTORY) {
        *out = this;
        factory_add_ref(this);
        S_OK
    } else {
        *out = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    let obj = &mut *(this as *mut ClassFactory);
    obj.refs += 1;
    obj.refs
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    let obj = &mut *(this as *mut ClassFactory);
    if obj.refs > 0 {
        obj.refs -= 1;
    }
    if obj.refs == 0 {
        drop(Box::from_raw(this as *mut ClassFactory));
        0
    } else {
        obj.refs
    }
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut c_void,
    outer: *mut c_void,
    iid: *const windows_sys::core::GUID,
    out: *mut *mut c_void,
) -> i32 {
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    let obj = Box::new(DemoObject {
        vtbl: &DEMO_VTBL,
        refs: 1,
    });
    let ptr = Box::into_raw(obj) as *mut c_void;
    let hr = demo_query_interface(ptr, iid, out);
    demo_release(ptr);
    hr
}

unsafe extern "system" fn factory_lock_server(_this: *mut c_void, _lock: i32) -> i32 {
    S_OK
}

static FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    QueryInterface: factory_query_interface,
    AddRef: factory_add_ref,
    Release: factory_release,
    CreateInstance: factory_create_instance,
    LockServer: factory_lock_server,
};

fn create_class_factory() -> *mut c_void {
    Box::into_raw(Box::new(ClassFactory {
        vtbl: &FACTORY_VTBL,
        refs: 1,
    })) as *mut c_void
}

unsafe extern "system" fn penumbra_wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let func = WND_CALLBACKS.with(|m| m.borrow().get(&(hwnd_key(hwnd))).copied());

    if std::env::var("PNB_WND_TRACE").is_ok() {
        eprintln!(
            "wndproc msg=0x{msg:04X} hwnd={} callback={}",
            hwnd as isize,
            func.is_some()
        );
    }

    // 绘制类查询必须在这里同步回答：它们的返回值就是系统要的画刷/是否已擦除，
    // 走“排队给 VM”的路只会把返回值交给 `DispatchMessageW` 的调用者，系统永远看不到。
    // 这两类消息没有业务语义（不需要跑用户代码），放在窗口过程里处理既正确也更快。
    match msg {
        // WM_ERASEBKGND：用窗口自己的底色填充，返回 1 表示“已擦除”。
        0x0014 => {
            if let Some(color) = form_bg_of(hwnd_key(hwnd)) {
                let brush = brush_for_color(color);
                let mut rect: RECT = std::mem::zeroed();
                GetClientRect(hwnd, &mut rect);
                FillRect(wp as HDC, &rect, brush as *mut c_void);
                return 1;
            }
        }
        // WM_CTLCOLORSTATIC / EDIT / LISTBOX / BTN(0135)：给子控件配文字色与背景 brush。
        0x0138 | 0x0133 | 0x0134 | 0x0135 => {
            let child = lp as isize;
            if let Some(style) = ui_style_of(child) {
                let hdc = wp as HDC;
                SetBkMode(hdc, if style.transparent { 1 } else { 2 });
                SetTextColor(hdc, style.foreground);
                SetBkColor(hdc, style.background);
                if style.transparent {
                    // 透明控件必须回 HOLLOW_BRUSH。回实色画刷时，控件会老老实实把那块
                    // 颜色刷出来——界面上每行文字顶着一块灰方块，正是“上世纪的灰盒子”。
                    // GDI 的 HOLLOW_BRUSH 序号是 5（与 WHITE_BRUSH=0 同一套 stock object）。
                    return GetStockObject(5) as LRESULT;
                }
                return brush_for_color(style.background) as LRESULT;
            }
        }
        _ => {}
    }

    if let Some(func) = func {
        PENDING_MESSAGES.with(|q| {
            q.borrow_mut().push(PendingMessage {
                hwnd,
                msg,
                wp,
                lp,
                func,
            })
        });
        // WM_PAINT / WM_DESTROY are handled by the language-level window
        // procedure. Calling DefWindowProcW here would validate the paint
        // region (or destroy the window) before the VM callback runs.
        if msg == 0x000F {
            return 0;
        }
        if msg == 0x0002 {
            unsafe { PostQuitMessage(0) };
            return 0;
        }
    }
    if msg == 0x0002 {
        // WM_DESTROY without a VM callback: guarantee the message loop terminates.
        unsafe { PostQuitMessage(0) };
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

fn hwnd_key(hwnd: HWND) -> isize {
    hwnd as isize
}

struct ParsedUrl {
    host: String,
    port: u16,
    path: String,
    secure: bool,
}

fn parse_http_url(url: &str) -> Option<ParsedUrl> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        let r = url.strip_prefix("http://")?;
        (false, r)
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(i) = authority.rfind(':') {
        let p = authority[i + 1..].parse::<u16>().ok()?;
        (&authority[..i], p)
    } else {
        (authority, if secure { 443 } else { 80 })
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedUrl {
        host: host.to_string(),
        port,
        path: if path.is_empty() {
            "/".into()
        } else {
            path.to_string()
        },
        secure,
    })
}

fn system_time_to_unix_ms(st: &SYSTEMTIME) -> i64 {
    // days_from_civil：把年/月/日折算成 1970-01-01 起的天数。
    let (y, m, d) = (st.wYear as i64, st.wMonth as i64, st.wDay as i64);
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    ((days * 86400)
        + (st.wHour as i64) * 3600
        + (st.wMinute as i64) * 60
        + st.wSecond as i64)
        * 1000
        + st.wMilliseconds as i64
}

fn unix_ms_to_system_time(ms: i64) -> SYSTEMTIME {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000) as u16;
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    SYSTEMTIME {
        wYear: year as u16,
        wMonth: m as u16,
        wDayOfWeek: 0,
        wDay: d as u16,
        wHour: (rem / 3600) as u16,
        wMinute: ((rem % 3600) / 60) as u16,
        wSecond: (rem % 60) as u16,
        wMilliseconds: millis,
    }
}

