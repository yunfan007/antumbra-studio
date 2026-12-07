// 11.2 的探针 DLL：用 rusc 编成 cdylib，验证"≤16 字节的结构体按值传"。
// 只在 Windows 上有意义；编译：rustc --crate-type=cdylib -O probe.rs -o kraitprobe.dll
#[repr(C)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
pub struct Line {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

/// 8 字节：一个寄存器。返回 x*100 + y。
#[no_mangle]
pub extern "system" fn krait_probe_point(p: Point) -> i32 {
    p.x * 100 + p.y
}

/// 16 字节：两个寄存器。返回 x1*1000 + y1*100 + x2*10 + y2。
#[no_mangle]
pub extern "system" fn krait_probe_line(l: Line) -> i32 {
    l.x1 * 1000 + l.y1 * 100 + l.x2 * 10 + l.y2
}

/// 11.2 返回值：8 字节结构体在 RAX 里返回。
#[no_mangle]
pub extern "system" fn krait_make_point(x: i32, y: i32) -> Point {
    Point { x, y }
}

/// 11.2 返回值：16 字节结构体走 sret（caller 传隐藏缓冲区指针，返回的也是它）。
#[no_mangle]
pub extern "system" fn krait_make_line(a: i32, b: i32, c: i32, d: i32) -> Line {
    Line {
        x1: a,
        y1: b,
        x2: c,
        y2: d,
    }
}
