#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryA(name: *const u8) -> *mut core::ffi::c_void;
    fn GetProcAddress(h: *mut core::ffi::c_void, name: *const u8) -> *mut core::ffi::c_void;
}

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
        int_regs[0], int_regs[1], int_regs[2], int_regs[3],
        float_regs[0], float_regs[1], float_regs[2], float_regs[3],
    ];
    let regs_ptr = regs.as_ptr();
    let mut rax_out: u64;
    let mut xmm_out: u64;
    std::arch::asm!(
        "sub rsp, {frame}",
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
        "add rsp, {frame}",
        frame = in(reg) frame,
        proc = in(reg) proc,
        src = in(reg) src,
        count = in(reg) count,
        regs = in(reg) regs_ptr,
        lateout("rax") rax_out,
        xmm_out = out(reg) xmm_out,
        out("rcx") _, out("rdx") _, out("r8") _, out("r9") _,
        out("rsi") _, out("rdi") _, out("r10") _, out("r11") _,
        out("xmm0") _, out("xmm1") _, out("xmm2") _, out("xmm3") _,
    );
    (rax_out, xmm_out)
}

fn main() {
    unsafe {
        let dll = b"tests/native_probe.dll\0";
        let h = LoadLibraryA(dll.as_ptr());
        assert!(!h.is_null(), "load");
        let p = GetProcAddress(h, b"probe_add_i\0".as_ptr());
        assert!(!p.is_null(), "proc");
        let regs = [19u64, 23, 0, 0, 0, 0, 0, 0];
        let (r, _) = win64_call(p as usize, [regs[0], regs[1], 0, 0], [0.0f64.to_bits(); 4], &[]);
        println!("add={r}");
        let p = GetProcAddress(h, b"probe_mul_f\0".as_ptr());
        let (r, x) = win64_call(p as usize, [0; 4], [2.5f64.to_bits(), 4.0f64.to_bits(), 0, 0], &[]);
        println!("mul={} {x}", f64::from_bits(x));
    }
}
