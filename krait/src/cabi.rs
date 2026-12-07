//! Krait 程序的 C ABI 运行库：`krait_runtime.dll` 的导出实现。
//!
//! 定位与 Penumbra 的 `pnb_runtime.dll` 一致——**不是**通用托管接口，而是给
//! `kc cabi` 生成的薄转发层用：转发层把参数打包成 [`KraitValue`]，这里查函数、
//! 进 VM 执行、把结果写回同一个结构。C 调用方看到的只有语言函数本身。
//!
//! 约定（与 Penumbra 侧对齐，`kind` 编号相同）：
//! * 0：无返回值；
//! * 1：`bits` 是 int64 位型（bool 用 0/1）；
//! * 2：`bits` 是 f64 的位型；
//! * 3：`bits` 指向 UTF-16 缓冲区，`length` 是单元数（不含结尾 0）；
//! * 4：`bits` 指向 UTF-8 缓冲区，`length` 是字节数（不含结尾 0）。
//!
//! 字符串返回值由本库分配、调用方用 `krait_free_str` / `krait_free_wstr` 归还。

use crate::gc::Policy;
use crate::umbx::{self, Module};
use crate::vm::{self, Trap, Vm, V};
use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::rc::Rc;

/// C 侧看到的实参/返回值。字段布局固定为 16 字节，转发层按同样布局写。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KraitValue {
    pub kind: u32,
    pub length: u32,
    pub bits: u64,
}

const KIND_UNIT: u32 = 0;
const KIND_INT: u32 = 1;
const KIND_FLOAT: u32 = 2;
#[allow(dead_code)]
const KIND_WSTR: u32 = 3;
const KIND_STR: u32 = 4;

/// 一个已装载的模块：模块本体与它上面那具 VM。
///
/// `Vm` 借的是 `module` 里的 `Module`；盒子一旦建好地址就不动，所以这里把
/// 生命周期收敛成 `'static`。字段顺序有意义：Drop 里先拆 VM 再放模块。
pub struct KraitHandle {
    module: Box<Module>,
    vm: Option<Vm<'static>>,
}

impl Drop for KraitHandle {
    fn drop(&mut self) {
        // VM 里存着 &Module，必须先于模块本体消失。
        self.vm = None;
    }
}

thread_local! {
    static LAST_ERROR: RefCell<Option<CString>> = const { RefCell::new(None) };
}

fn set_error(text: &str) {
    let cleaned = text.replace('\0', " ");
    LAST_ERROR.with(|slot| {
        *slot.borrow_mut() = CString::new(cleaned).ok();
    });
}

fn find_function(module: &Module, name: &str) -> Option<usize> {
    let suffix = format!(".{name}");
    module.funcs.iter().position(|f| {
        module
            .consts
            .get(f.name as usize)
            .map(|n| n == name || n.ends_with(&suffix))
            .unwrap_or(false)
    })
}

fn value_from_c(raw: &KraitValue) -> Result<V, String> {
    match raw.kind {
        KIND_UNIT => Ok(V::Null),
        KIND_INT => Ok(V::Int(raw.bits as i64)),
        KIND_FLOAT => Ok(V::Float(f64::from_bits(raw.bits))),
        KIND_WSTR => {
            if raw.bits == 0 {
                return Err("UTF-16 参数是空指针".into());
            }
            let units =
                unsafe { std::slice::from_raw_parts(raw.bits as *const u16, raw.length as usize) };
            String::from_utf16(units)
                .map(|s| V::Str(Rc::new(s)))
                .map_err(|e| format!("UTF-16 参数不是合法文本：{e}"))
        }
        KIND_STR => {
            if raw.bits == 0 {
                return Err("UTF-8 参数是空指针".into());
            }
            let bytes =
                unsafe { std::slice::from_raw_parts(raw.bits as *const u8, raw.length as usize) };
            std::str::from_utf8(bytes)
                .map(|s| V::Str(Rc::new(s.to_string())))
                .map_err(|e| format!("UTF-8 参数不是合法文本：{e}"))
        }
        other => Err(format!("不认识的参数 kind={other}")),
    }
}

fn value_to_c(value: V) -> Result<KraitValue, String> {
    let unit = KraitValue {
        kind: KIND_UNIT,
        length: 0,
        bits: 0,
    };
    Ok(match value {
        V::Null => unit,
        V::Int(i) => KraitValue {
            kind: KIND_INT,
            length: 0,
            bits: i as u64,
        },
        V::Bool(b) => KraitValue {
            kind: KIND_INT,
            length: 0,
            bits: u64::from(b),
        },
        V::Float(f) => KraitValue {
            kind: KIND_FLOAT,
            length: 0,
            bits: f.to_bits(),
        },
        V::Str(text) => {
            let bytes = text.as_bytes();
            let owned = CString::new(bytes)
                .map_err(|_| "返回值里有 NUL，无法交给 C".to_string())?;
            KraitValue {
                kind: KIND_STR,
                length: bytes.len() as u32,
                bits: owned.into_raw() as u64,
            }
        }
        other => return Err(format!("返回值 `{}` 没有 C 表达", value_text(&other))),
    })
}

fn policy_of(module: &Module) -> Policy {
    match module.gc {
        umbx::Gc::Verdict => Policy::Verdict,
        umbx::Gc::ArcGc => Policy::ArcGc,
    }
}

/// 从内存里的 UMBX 字节建一个可调用的句柄。失败返回 NULL，原因见 `krait_last_error`。
///
/// # Safety
///
/// `data` 必须指向至少 `len` 字节的可读内存，且这块内存要覆盖一次完整的 UMBX。
#[no_mangle]
pub unsafe extern "C" fn krait_vm_load_memory(data: *const u8, len: usize) -> *mut KraitHandle {
    if data.is_null() || len == 0 {
        set_error("整图是空的");
        return std::ptr::null_mut();
    }
    let bytes = std::slice::from_raw_parts(data, len);
    let module = match umbx::decode(bytes) {
        Ok(m) => m,
        Err(e) => {
            set_error(&format!("整图解析失败：{e}"));
            return std::ptr::null_mut();
        }
    };
    let module = Box::new(module);
    // 盒子地址稳定：借出 'static，交给句柄统一管理。
    let borrowed: &'static Module = unsafe { &*(&*module as *const Module) };
    let mut vm = Vm::bare(borrowed, policy_of(borrowed), false, None, None, None);
    vm::set_current_vm(&mut vm as *mut Vm<'static> as usize);
    let init = borrowed.funcs.iter().position(|f| {
        borrowed
            .consts
            .get(f.name as usize)
            .map(|n| n.as_str() == "__globals_init")
            .unwrap_or(false)
    });
    if let Some(index) = init {
        if let Err(trap) = vm.call(index, Vec::new()) {
            set_error(&format!("全局初始化失败：{}", trap_text(trap)));
            return std::ptr::null_mut();
        }
    }
    let handle = Box::new(KraitHandle {
        module,
        vm: Some(vm),
    });
    Box::into_raw(handle)
}

fn trap_text(trap: Trap) -> String {
    match trap {
        Trap::Fatal(text) => text,
        Trap::Throw(value) => {
            format!("未捕获的异常 {}", crate::vm::throw_text(&value))
        }
    }
}

/// VM 值的人话摘要：只用于错误文本，不追求完整。
fn value_text(value: &V) -> String {
    match value {
        V::Null => "null".into(),
        V::Int(i) => format!("int {i}"),
        V::Dec(d) => format!("decimal {d}"),
        V::Float(f) => format!("float {f}"),
        V::Bool(b) => format!("bool {b}"),
        V::Str(s) => format!("str {:?}", s.as_str()),
        V::Bytes(b) => format!("bytes（{} 字节）", b.len()),
        V::List(items) => format!("list（{} 项）", items.borrow().len()),
        V::Dict(items) => format!("dict（{} 项）", items.borrow().len()),
        V::Obj(_) => "对象".into(),
        V::View(b) => format!("view（{} 字节）", b.len()),
        V::Task(_) => "task".into(),
        V::Func(index) => format!("func #{index}"),
        _ => "其它值".into(),
    }
}

/// 按名字调一次。返回 0 表示成功；非 0 时 `out` 不变，原因见 `krait_last_error`。
///
/// # Safety
///
/// `handle` 必须是 `krait_vm_load_memory` 给出的、还没释放的句柄；`name` 是 NUL
/// 结尾的 UTF-8；`argv` 指向 `argc` 个可读的 [`KraitValue`]；`out` 可写。
#[no_mangle]
pub unsafe extern "C" fn krait_vm_call(
    handle: *mut KraitHandle,
    name: *const c_char,
    argc: u32,
    argv: *const KraitValue,
    out: *mut KraitValue,
) -> i32 {
    if handle.is_null() || name.is_null() || out.is_null() {
        set_error("句柄、函数名或返回值指针是空的");
        return 1;
    }
    let handle = &mut *handle;
    let name = match CStr::from_ptr(name).to_str() {
        Ok(text) => text,
        Err(_) => {
            set_error("函数名不是 UTF-8");
            return 1;
        }
    };
    let Some(index) = find_function(&handle.module, name) else {
        set_error(&format!("模块里没有函数 `{name}`"));
        return 2;
    };
    let mut args = Vec::with_capacity(argc as usize);
    if argc > 0 {
        if argv.is_null() {
            set_error("说明有参数，但参数数组是空指针");
            return 1;
        }
        let raw = std::slice::from_raw_parts(argv, argc as usize);
        for item in raw {
            match value_from_c(item) {
                Ok(value) => args.push(value),
                Err(e) => {
                    set_error(&e);
                    return 3;
                }
            }
        }
    }
    let Some(vm) = handle.vm.as_mut() else {
        set_error("句柄已释放");
        return 4;
    };
    vm::set_current_vm(vm as *mut Vm<'static> as usize);
    match vm.call(index, args) {
        Ok(value) => match value_to_c(value) {
            Ok(converted) => {
                *out = converted;
                0
            }
            Err(e) => {
                set_error(&e);
                5
            }
        },
        Err(trap) => {
            set_error(&trap_text(trap));
            6
        }
    }
}

/// 释放句柄；传 NULL 是空操作。
///
/// # Safety
///
/// `handle` 必须来自 `krait_vm_load_memory`，且只能释放一次。
#[no_mangle]
pub unsafe extern "C" fn krait_vm_free(handle: *mut KraitHandle) {
    if !handle.is_null() {
        drop(Box::from_raw(handle));
    }
}

/// 归还本库给出的 UTF-8 字符串。
///
/// # Safety
///
/// `text` 必须来自本库的返回值（`kind = 4` 的 `bits`），且只能归还一次。
#[no_mangle]
pub unsafe extern "C" fn krait_free_str(text: *mut u8) {
    if !text.is_null() {
        drop(CString::from_raw(text as *mut c_char));
    }
}

/// 归还本库给出的 UTF-16 字符串（当前导出路径不产生，保留给对称性）。
///
/// # Safety
///
/// `text` 必须是按本库约定分配、`length` 与之匹配的缓冲区，且只能归还一次。
#[no_mangle]
pub unsafe extern "C" fn krait_free_wstr(text: *mut u16, length: u32) {
    if !text.is_null() {
        let units = length as usize + 1;
        drop(Vec::from_raw_parts(text, units, units));
    }
}

/// 最近一次失败的原因（UTF-8，随线程；不要 free）。
#[no_mangle]
pub extern "C" fn krait_last_error() -> *const c_char {
    LAST_ERROR.with(|slot| match slot.borrow().as_ref() {
        Some(text) => text.as_ptr(),
        None => c"没有错误".as_ptr(),
    })
}

/// 本运行库的 ABI 版本。转发层启动时校验，避免新旧二进制错配。
#[no_mangle]
pub extern "C" fn krait_abi_version() -> u32 {
    1
}


