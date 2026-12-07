// 以 C ABI 方式调用 pnb_runtime.dll，验证 C/C++ 侧可以链接的调用面。
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PnbValue {
    kind: u32,
    length: u32,
    bits: u64,
}

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(name: *const u8) -> *mut core::ffi::c_void;
    fn GetProcAddress(h: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
}

type Invoke = unsafe extern "C" fn(
    image: *const u8,
    function: *const u8,
    argc: u32,
    argv: *const PnbValue,
    out: *mut PnbValue,
) -> i32;
type LastError = unsafe extern "C" fn() -> *const u8;

fn main() {
    unsafe {
        let dll = LoadLibraryA(b"..\\target\\debug\\pnb_runtime.dll\0".as_ptr());
        assert!(!dll.is_null(), "load pnb_runtime.dll");
        let invoke: Invoke = std::mem::transmute(GetProcAddress(dll, b"pnb_invoke\0".as_ptr()));
        let last: LastError = std::mem::transmute(GetProcAddress(dll, b"pnb_last_error\0".as_ptr()));
        let image = b"build/abi_export.pnbx\0";
        let mut out = PnbValue::default();
        let args = [
            PnbValue { kind: 1, length: 0, bits: 19 },
            PnbValue { kind: 1, length: 0, bits: 23 },
        ];
        let code = invoke(image.as_ptr(), b"Add\0".as_ptr(), 2, args.as_ptr(), &mut out);
        assert_eq!(code, 0, "Add failed: {:?}", *last());
        println!("Add = {} (kind {})", out.bits as i64, out.kind);
        assert_eq!(out.kind, 1);
        assert_eq!(out.bits as i64, 42);

        let args = [
            PnbValue { kind: 2, length: 0, bits: 2.5f64.to_bits() },
            PnbValue { kind: 2, length: 0, bits: 4.0f64.to_bits() },
        ];
        let mut out = PnbValue::default();
        let code = invoke(image.as_ptr(), b"Mul\0".as_ptr(), 2, args.as_ptr(), &mut out);
        assert_eq!(code, 0, "Mul failed: {:?}", *last());
        assert_eq!(f64::from_bits(out.bits), 10.0);

        let name: Vec<u16> = "Penumbra".encode_utf16().collect();
        let args = [PnbValue { kind: 3, length: name.len() as u32, bits: name.as_ptr() as u64 }];
        let mut out = PnbValue::default();
        let code = invoke(image.as_ptr(), b"Greet\0".as_ptr(), 1, args.as_ptr(), &mut out);
        assert_eq!(code, 0, "Greet failed: {:?}", *last());
        println!("len={} bits={}", out.length, out.bits); let text = std::slice::from_raw_parts(out.bits as *const u16, out.length as usize);
        let text: String = String::from_utf16_lossy(text);
        println!("Greet = {text}");
        assert_eq!(text, "Penumbra");
        let free: unsafe extern "C" fn(*mut u16, u32) =
            std::mem::transmute(GetProcAddress(dll, b"pnb_free_wstr\0".as_ptr()));
        free(out.bits as *mut u16, out.length);
    }
}





