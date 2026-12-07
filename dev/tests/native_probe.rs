// 动态 DLL ABI 回归夹具：用 Rust 的 extern "C" 生成与 C/C++ 相同的
// Windows x64 标量 ABI，验证整数、浮点、混合参数、栈参数与宽字符串返回。
#![allow(non_snake_case)]

use std::ffi::c_void;

#[no_mangle]
pub extern "C" fn probe_add_i(a: i32, b: i32) -> i32 {
    a + b
}

#[no_mangle]
pub extern "C" fn probe_mul_f(a: f64, b: f64) -> f64 {
    a * b
}

#[no_mangle]
pub extern "C" fn probe_mixed(a: i32, b: f64, c: i32, d: f64, e: i64, f: f32) -> f64 {
    a as f64 + b + c as f64 * d + e as f64 + f as f64
}

#[no_mangle]
pub extern "C" fn probe_stack(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64, h: i64) -> i64 {
    a + b + c + d + e + f + g + h
}

#[no_mangle]
pub extern "C" fn probe_bool(a: i32) -> i32 {
    i32::from(a != 0)
}

static GREET: [u16; 6] = [b'H' as u16, b'e' as u16, b'l' as u16, b'l' as u16, b'o' as u16, 0];

#[no_mangle]
pub extern "C" fn probe_greet() -> *const u16 {
    GREET.as_ptr()
}

#[no_mangle]
pub extern "C" fn probe_echo(text: *const u16, out: *mut u16, cap: u32) -> u32 {
    if text.is_null() || out.is_null() || cap == 0 {
        return 0;
    }
    let mut n = 0usize;
    unsafe {
        while *text.add(n) != 0 && n + 1 < cap as usize {
            *out.add(n) = *text.add(n);
            n += 1;
        }
        *out.add(n) = 0;
    }
    n as u32
}

#[no_mangle]
pub extern "C" fn probe_alloc() -> *mut c_void {
    Box::into_raw(Box::new(42u64)) as *mut c_void
}
