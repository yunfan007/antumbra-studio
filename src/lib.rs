//! Penumbra 的 C ABI 运行库。
//!
//! `pnb_runtime.dll` 把 `.pnbx` 整图包装成普通 C 函数调用面：C/C++ 侧只需要
//! `LoadLibrary` + `pnb_invoke`，不必理解 VM 的字节码或堆。这个库与 `pnb` 编译器
//! 共用同一套前端产物和 VM，避免出现“编译器能跑、导出 DLL 行为不同”的第二套实现。

#![allow(dead_code, non_snake_case)]

mod ast;
mod builtin;
mod builtin_types;
mod bytecode;
mod codegen;
mod cpp;
mod data;
mod diag;
mod form_design;
mod format;
mod lexer;
mod library;
mod lifetime;
mod link;
mod native;
mod native_asm;
mod native_crypto;
mod native_app;
mod native_jobs;
mod native_zip;
mod parser;
mod pkg;
mod pnbi;
mod project;
mod sema;
mod ty;
mod vm;

use std::cell::RefCell;
use std::ffi::CString;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

pub use vm::Val;

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
}

/// 传给 C/C++ 的一个值。`kind` 决定 `bits` 的解释：
/// 0 = 空，1 = int64，2 = float64，3 = UTF-16 字符串，4 = UTF-8 字符串。
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct PnbValue {
    pub kind: u32,
    pub length: u32,
    pub bits: u64,
}

fn set_last_error(msg: impl Into<String>) {
    let msg = msg.into();
    LAST_ERROR.with(|e| *e.borrow_mut() = msg);
}

/// 读取最近一次 `pnb_invoke` 的错误文本（UTF-8，以 NUL 结尾）。
/// 返回的指针在下一次错误或进程结束时失效，不要 free。
#[no_mangle]
pub extern "C" fn pnb_last_error() -> *const u8 {
    thread_local! {
        static CACHE: RefCell<Option<CString>> = const { RefCell::new(None) };
    }
    CACHE.with(|cache| {
        let text = LAST_ERROR.with(|e| e.borrow().clone());
        let c = CString::new(text.replace('\0', " ")).unwrap_or_default();
        let ptr = c.as_ptr() as *const u8;
        *cache.borrow_mut() = Some(c);
        ptr
    })
}

fn read_utf8<'a>(p: *const u8) -> Result<&'a str, String> {
    if p.is_null() {
        return Err("字符串指针为空".into());
    }
    let mut len = 0usize;
    unsafe {
        while *p.add(len) != 0 {
            len += 1;
            if len > 64 * 1024 * 1024 {
                return Err("字符串过长（超过 64 MiB）".into());
            }
        }
        std::str::from_utf8(std::slice::from_raw_parts(p, len))
            .map_err(|e| format!("路径/函数名不是 UTF-8：{e}"))
    }
}

fn value_to_vm(v: PnbValue, heap: &mut vm::Heap) -> Result<Val, String> {
    match v.kind {
        0 => Ok(Val::Unit),
        1 => Ok(Val::I(v.bits as i64)),
        2 => Ok(Val::F(f64::from_bits(v.bits))),
        3 => {
            if v.bits == 0 {
                return Err("kind=3 的 bits 必须是 UTF-16 指针".into());
            }
            let p = v.bits as *const u16;
            let mut len = v.length as usize;
            if len == 0 {
                let mut n = 0usize;
                unsafe {
                    while *p.add(n) != 0 {
                        n += 1;
                        if n > 1024 * 1024 {
                            break;
                        }
                    }
                }
                len = n;
            }
            let units = unsafe { std::slice::from_raw_parts(p, len).to_vec() };
            Ok(Val::O(heap.alloc(vm::HeapObj::WStr(units))))
        }
        4 => {
            let s = read_utf8(v.bits as *const u8)?.to_string();
            Ok(Val::O(heap.alloc(vm::HeapObj::Str(s))))
        }
        other => Err(format!("未知 PnbValue.kind={other}")),
    }
}

fn leak_wstr(units: Vec<u16>, value: &mut PnbValue) {
    let len = units.len();
    let boxed: Box<[u16]> = units.into_boxed_slice();
    value.kind = 3;
    value.length = len as u32;
    value.bits = Box::into_raw(boxed) as *mut u16 as u64;
}

fn leak_str(text: String, value: &mut PnbValue) -> Result<(), String> {
    // C 字符串不能含内部 NUL；以前 `unwrap_or_default` 会把这种返回值
    // 悄悄换成空串，宿主看到“成功但内容为空”。宁可报错。
    let c = CString::new(text)
        .map_err(|_| "返回的 String 含有内部 NUL，无法编组成 C 字符串".to_string())?;
    let len = c.as_bytes().len();
    value.kind = 4;
    value.length = len as u32;
    value.bits = c.into_raw() as *mut u8 as u64;
    Ok(())
}

fn result_to_value(v: Val, heap: &vm::Heap, out: &mut PnbValue) -> Result<(), String> {
    match v {
        Val::Unit => Ok(()),
        Val::I(n) => {
            out.kind = 1;
            out.bits = n as u64;
            Ok(())
        }
        Val::F(n) => {
            out.kind = 2;
            out.bits = n.to_bits();
            Ok(())
        }
        Val::O(id) => match heap.get(id) {
            Some(vm::HeapObj::WStr(units)) => {
                leak_wstr(units.clone(), out);
                Ok(())
            }
            Some(vm::HeapObj::Str(s)) => {
                leak_str(s.clone(), out)?;
                Ok(())
            }
            Some(vm::HeapObj::Enum { tag, fields, .. }) => {
                // 导出函数约定返回 Result：Ok 解包成值，Err 变成调用失败。
                if *tag == 0 {
                    result_to_value(fields.first().copied().unwrap_or(Val::Unit), heap, out)
                } else {
                    Err("PNB 函数返回 Err".into())
                }
            }
            _ => {
                out.kind = 5;
                out.bits = 0;
                Ok(())
            }
        },
        // 任务句柄跨不出运行期：宿主侧只得到 0。
        Val::Task(_) => {
            out.kind = 5;
            out.bits = 0;
            Ok(())
        }
    }
}

/// 调用 `.pnbx` 中的一个导出函数。
///
/// * `image` / `function` 是以 NUL 结尾的 UTF-8 字符串；`function` 为空时走整图入口；
/// * `argv` 可空（`argc == 0`）；
/// * `out` 可空，非空时接收返回值；
/// * 返回 0 表示成功，非 0 时用 `pnb_last_error` 取原因。
///
/// # Safety
///
/// * `image`、`function` 必须是长度未知的以 NUL 结尾的 UTF-8 C 字符串，调用期间保持有效；
/// * `argv` 在 `argc > 0` 时必须指向至少 `argc` 个可读的 `PnbValue`；
/// * `out` 为空或指向可写的 `PnbValue`；
/// * 返回值的字符串成员仅可通过 `pnb_free_wstr` / `pnb_free_str` 释放。
#[no_mangle]
pub unsafe extern "C" fn pnb_invoke(
    image: *const u8,
    function: *const u8,
    argc: u32,
    argv: *const PnbValue,
    out: *mut PnbValue,
) -> i32 {
    let path = match read_utf8(image) {
        Ok(s) => s.to_string(),
        Err(e) => {
            set_last_error(e);
            return 1;
        }
    };
    let func_name = if function.is_null() {
        String::new()
    } else {
        match read_utf8(function) {
            Ok(s) => s.to_string(),
            Err(e) => {
                set_last_error(e);
                return 1;
            }
        }
    };
    let bytes = match std::fs::read(PathBuf::from(&path)) {
        Ok(b) => b,
        Err(e) => {
            set_last_error(format!("读取整图 {path} 失败：{e}"));
            return 1;
        }
    };
    let img = match format::read_pnbx(&bytes) {
        Ok(i) => i,
        Err(e) => {
            set_last_error(format!("解析整图失败：{e}"));
            return 2;
        }
    };
    invoke_on_image(&img, &func_name, argc, argv, out)
}

fn is_runtime_module(module: &str) -> bool {
    module.starts_with("System.")
        || module.starts_with("penumbra.")
        || module.starts_with("win.")
}

/// 按 C 符号名找函数。整图里 BCL 与用户代码可能短名相同
/// （例如 `Fail`、`WriteLine`），必须优先用户模块：否则 C 侧调用
/// `Fail` 会静默执行 BCL 里那个同名函数，参数含义完全不同。
fn lookup_export(image: &vm::Image, name: &str) -> Option<usize> {
    let mut fallback = None;
    for (i, f) in image.funcs.iter().enumerate() {
        if !(f.name == name || f.name.eq_ignore_ascii_case(name)) {
            continue;
        }
        if is_runtime_module(&f.module) {
            fallback.get_or_insert(i);
        } else {
            return Some(i);
        }
    }
    fallback
}

/// 在已解析的整图上调用一个函数。`function` 为空表示走入口。
///
/// 这是 `pnb_invoke` 与句柄式 API（`pnb_vm_call`）共用的唯一实现，
/// 避免“一次性调用”和“常驻句柄”两套行为漂移。
fn invoke_on_image(
    image: &vm::Image,
    function: &str,
    argc: u32,
    argv: *const PnbValue,
    out: *mut PnbValue,
) -> i32 {
    let entry = if function.is_empty() {
        image.entry
    } else {
        match lookup_export(image, function) {
            Some(i) => i as u32,
            None => {
                set_last_error(format!("整图里没有函数 `{function}`"));
                return 3;
            }
        }
    };
    if argc > 0 && argv.is_null() {
        set_last_error("argc > 0 但 argv 为空");
        return 5;
    }
    let raw_args = if argc == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(argv, argc as usize).to_vec() }
    };
    let outcome = catch_unwind(AssertUnwindSafe(|| -> Result<PnbValue, String> {
        let mut machine = vm::Vm::new(image);
        let mut args = Vec::with_capacity(raw_args.len());
        for (index, raw) in raw_args.into_iter().enumerate() {
            args.push(value_to_vm(raw, &mut machine.heap).map_err(|e| format!("参数 {index}：{e}"))?);
        }
        let report = machine
            .run_with_args(entry, args)
            .map_err(|e| format!("PNB 运行期错误：{e}"))?;
        let mut value = PnbValue::default();
        result_to_value(report.result, &machine.heap, &mut value)?;
        Ok(value)
    }));
    match outcome {
        Ok(Ok(value)) => {
            if !out.is_null() {
                unsafe {
                    *out = value;
                }
            } else if value.kind == 3 {
                // 没有 out 时立即释放字符串，避免调用方泄漏。
                unsafe {
                    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                        value.bits as *mut u16,
                        value.length as usize,
                    )));
                }
            } else if value.kind == 4 {
                unsafe {
                    drop(std::ffi::CString::from_raw(value.bits as *mut i8));
                }
            }
            0
        }
        Ok(Err(e)) => {
            set_last_error(e);
            4
        }
        Err(_) => {
            set_last_error("PNB 运行库捕获到 panic（通常是非法参数或内部错误）");
            4
        }
    }
}

/// 释放 `pnb_invoke` 返回的 UTF-16 字符串。
///
/// # Safety
///
/// `ptr` 必须是 `pnb_invoke` 返回且尚未释放的 `kind == 3` 缓冲区，`len` 与之配套；
/// 空指针直接返回。
#[no_mangle]
pub unsafe extern "C" fn pnb_free_wstr(ptr: *mut u16, len: u32) {
    if ptr.is_null() {
        return;
    }
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
        ptr,
        len as usize,
    )));
}

/// 释放 `pnb_invoke` 返回的 UTF-8 字符串。
///
/// # Safety
///
/// `ptr` 必须是 `pnb_invoke` 返回且尚未释放的 `kind == 4` 缓冲区；空指针直接返回。
#[no_mangle]
pub unsafe extern "C" fn pnb_free_str(ptr: *mut u8) {
    if ptr.is_null() {
        return;
    }
    drop(CString::from_raw(ptr as *mut i8));
}

// ---------------------------------------------------------------- 句柄式调用面
//
// `pnb_invoke` 每次调用都要重新读盘、重新解析整图。宿主长期驻留（比如把 VM 挂进
// 一个原生程序当插件）时这层开销白扔；下面这组函数把“已加载的整图”包成一个不透明
// 句柄，宿主只解析一次，之后按 C ABI 反复调用。跑一次代码仍然是新建一台 VM——
// 每台 VM 有自己的堆与全局，句柄本身不持有运行期状态，因此调用之间互不污染。

/// 已加载的整图。宿主把它当 `void*` 用，不要自己解引用。
pub struct PnbVmHandle {
    image: vm::Image,
    /// 导出函数名，`\n` 分隔，供宿主枚举。
    names: CString,
    count: u32,
}

impl PnbVmHandle {
    fn from_image(image: vm::Image) -> Self {
        // 只列用户模块里的函数。把 BCL 的 `WriteLine`/`Fail` 也列给宿主，
        // 等于邀请它调一个签名完全不同的内部函数。
        let names = image
            .funcs
            .iter()
            .filter(|f| !is_runtime_module(&f.module))
            .map(|f| f.name.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let count = image
            .funcs
            .iter()
            .filter(|f| !is_runtime_module(&f.module))
            .count() as u32;
        Self {
            image,
            names: CString::new(names).unwrap_or_default(),
            count,
        }
    }
}

fn load_handle(bytes: &[u8]) -> *mut PnbVmHandle {
    match format::read_pnbx(bytes) {
        Ok(image) => Box::into_raw(Box::new(PnbVmHandle::from_image(image))),
        Err(e) => {
            set_last_error(format!("解析整图失败：{e}"));
            std::ptr::null_mut()
        }
    }
}

/// 加载一个 `.pnbx`，返回句柄（失败返回空指针，原因见 `pnb_last_error`）。
///
/// 句柄可跨线程传递，但同一句柄上的并发调用需要宿主自己加锁。
///
/// # Safety
///
/// `image_path` 必须以 NUL 结尾、是有效 UTF-8，且调用期间保持有效。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_load(image_path: *const u8) -> *mut PnbVmHandle {
    let path = match read_utf8(image_path) {
        Ok(text) => text.to_string(),
        Err(e) => {
            set_last_error(e);
            return std::ptr::null_mut();
        }
    };
    let bytes = match std::fs::read(PathBuf::from(&path)) {
        Ok(bytes) => bytes,
        Err(e) => {
            set_last_error(format!("读取整图 {path} 失败：{e}"));
            return std::ptr::null_mut();
        }
    };
    load_handle(&bytes)
}

/// 从内存加载一份 `.pnbx` 整图（C ABI 转发层把自己文件尾部的整图交给这里）。
///
/// 返回句柄（失败返回空指针，原因见 `pnb_last_error`），`data` 在调用返回后即可释放。
///
/// # Safety
///
/// `data` 必须指向至少 `len` 字节的可读内存。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_load_memory(data: *const u8, len: usize) -> *mut PnbVmHandle {
    if data.is_null() || len == 0 {
        set_last_error("整图数据为空");
        return std::ptr::null_mut();
    }
    let bytes = std::slice::from_raw_parts(data, len);
    load_handle(bytes)
}

/// 加载“本进程自己”的整图：用于 `pnb pack` 出来的单文件 EXE 或自带中间码的 DLL，
/// 宿主 `LoadLibrary` 它之后不必再知道镜像路径。
///
/// 非打包产物调用会失败（句柄为空，原因见 `pnb_last_error`）。
///
/// # Safety
///
/// 无指针参数；返回的句柄必须用 `pnb_vm_free` 释放。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_load_self() -> *mut PnbVmHandle {
    // DLL 被别的进程加载时 `current_exe` 是宿主的路径，必须取“本模块”的文件名。
    let Some(path) = module_file() else {
        set_last_error("拿不到当前模块路径");
        return std::ptr::null_mut();
    };
    match read_packed_image(&path) {
        Some(bytes) => load_handle(&bytes),
        None => {
            set_last_error("当前模块里没有附带整图（不是 pnb pack 的产物）");
            std::ptr::null_mut()
        }
    }
}

/// 本模块（DLL/EXE）在磁盘上的路径。Windows 上按函数地址反查模块，其他平台退化为当前进程。
fn module_file() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::LibraryLoader::{
            GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        };
        let address = pnb_vm_load_self as *const u16;
        let mut module = std::ptr::null_mut();
        let flags = GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if unsafe { GetModuleHandleExW(flags, address, &mut module) } == 0 {
            return None;
        }
        let mut buffer = vec![0u16; 1024];
        let length = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
        if length == 0 {
            return None;
        }
        buffer.truncate(length as usize);
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buffer)))
    }
    #[cfg(not(windows))]
    {
        std::env::current_exe().ok()
    }
}

/// 在已加载的整图上调用函数。参数与返回约定同 `pnb_invoke`。
///
/// # Safety
///
/// `handle` 必须来自 `pnb_vm_load` / `pnb_vm_load_self` 且尚未 `pnb_vm_free`；
/// `function` 可为空（走入口）；`argv` / `out` 规则同 `pnb_invoke`。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_call(
    handle: *mut PnbVmHandle,
    function: *const u8,
    argc: u32,
    argv: *const PnbValue,
    out: *mut PnbValue,
) -> i32 {
    if handle.is_null() {
        set_last_error("句柄为空");
        return 5;
    }
    let name = if function.is_null() {
        String::new()
    } else {
        match read_utf8(function) {
            Ok(text) => text.to_string(),
            Err(e) => {
                set_last_error(e);
                return 5;
            }
        }
    };
    let machine = &(*handle).image;
    invoke_on_image(machine, &name, argc, argv, out)
}

/// 释放句柄。空指针直接返回。
///
/// # Safety
///
/// `handle` 必须来自 `pnb_vm_load` / `pnb_vm_load_self` 且尚未释放。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_free(handle: *mut PnbVmHandle) {
    if handle.is_null() {
        return;
    }
    drop(Box::from_raw(handle));
}

/// 导出函数名（`\n` 分隔，UTF-8、NUL 结尾）。指针归句柄所有，不要 free。
///
/// # Safety
///
/// `handle` 必须是有效句柄。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_functions(handle: *const PnbVmHandle) -> *const u8 {
    if handle.is_null() {
        return std::ptr::null();
    }
    (*handle).names.as_ptr() as *const u8
}

/// 导出函数个数。
///
/// # Safety
///
/// `handle` 必须是有效句柄；空指针返回 0。
#[no_mangle]
pub unsafe extern "C" fn pnb_vm_function_count(handle: *const PnbVmHandle) -> u32 {
    if handle.is_null() {
        return 0;
    }
    (*handle).count
}

/// C ABI 版本：宿主可以据此判断头文件与 DLL 是否配套。当前为 2。
#[no_mangle]
pub extern "C" fn pnb_abi_version() -> u32 {
    2
}

/// 从可执行文件尾部取出 `pnb pack` 附带的整图。
pub fn read_packed_image(exe: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    const MAGIC: &[u8; 8] = b"PNBEXE01";
    const TRAILER: u64 = 16;
    let mut file = std::fs::File::open(exe).ok()?;
    let total = file.metadata().ok()?.len();
    if total < TRAILER {
        return None;
    }
    file.seek(SeekFrom::End(-(TRAILER as i64))).ok()?;
    let mut tail = [0u8; 16];
    file.read_exact(&mut tail).ok()?;
    if &tail[..8] != MAGIC {
        return None;
    }
    let length = u64::from_le_bytes(tail[8..].try_into().ok()?);
    if length == 0 || length + TRAILER > total {
        return None;
    }
    file.seek(SeekFrom::Start(total - TRAILER - length)).ok()?;
    let mut bytes = vec![0u8; length as usize];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;
    use std::fs;

    /// 句柄为空时每个入口都要安全退场，并把原因写进 pnb_last_error。
    #[test]
    fn empty_handle_is_rejected_with_a_reason() {
        assert_eq!(pnb_abi_version(), 2);
        unsafe {
            pnb_vm_free(std::ptr::null_mut());
            assert!(pnb_vm_functions(std::ptr::null()).is_null());
            assert_eq!(pnb_vm_function_count(std::ptr::null()), 0);
            let mut out = PnbValue::default();
            assert_eq!(
                pnb_vm_call(std::ptr::null_mut(), std::ptr::null(), 0, std::ptr::null(), &mut out),
                5
            );
            let message = CStr::from_ptr(pnb_last_error() as *const i8)
                .to_string_lossy()
                .to_string();
            assert!(message.contains("句柄"), "错误文本要说明是句柄：{message}");
        }
    }

    /// 尾部附加的整图能被原样取回，且没有 trailer 的文件返回 None。
    #[test]
    fn reads_packed_image_from_trailer() {
        let dir = std::env::temp_dir().join(format!("pnb-pack-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let packed = dir.join("packed.bin");
        let plain = dir.join("plain.bin");
        let image = b"PNBX-fake-image-bytes";
        let mut bytes = b"host-program".to_vec();
        bytes.extend_from_slice(image);
        bytes.extend_from_slice(b"PNBEXE01");
        bytes.extend_from_slice(&(image.len() as u64).to_le_bytes());
        std::fs::write(&packed, &bytes).unwrap();
        std::fs::write(&plain, b"host-program").unwrap();

        assert_eq!(read_packed_image(&packed).as_deref(), Some(&image[..]));
        assert!(read_packed_image(&plain).is_none());
        fs::remove_dir_all(&dir).ok();
    }
}
