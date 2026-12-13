//! `pnb abi`：把 C ABI 运行库、头文件和 C++ 示例整理成可直接使用的开发包。
//! 运行库与编译器共用同一份 VM，不生成第二套“导出 DLL”实现。

use std::fs;
use std::path::Path;

/// 生成的 `pnb_runtime.h`：C/C++ 侧调用 Penumbra 导出函数的声明面。
///
/// 只有类型与 `extern "C"` 原型，没有实现——实现在 `pnb_runtime.dll` 里，
/// 与解释器共用同一份 VM，避免“两套语义各走各的”。
pub const HEADER: &str = r#"#pragma once
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 一个参数或返回值。kind 决定 bits 的解释。 */
typedef struct PnbValue {
    uint32_t kind;
    uint32_t length;
    uint64_t bits;
} PnbValue;

enum PnbValueKind {
    PNB_KIND_UNIT = 0,
    PNB_KIND_INT = 1,
    PNB_KIND_FLOAT = 2,
    PNB_KIND_WSTR = 3,   /* bits = const uint16_t*，length = UTF-16 码元数 */
    PNB_KIND_STR = 4,    /* bits = const char*，length = UTF-8 字节数 */
    PNB_KIND_OTHER = 5
};

/*
 * 调用 .pnbx 里的一个函数。
 * image 是以 NUL 结尾的 UTF-8 字符串；function 为空指针或空串时调用整图入口。
 * argv 可以为 NULL（argc=0）；out 可以为 NULL。
 * 成功返回 0；失败返回 1/2/3/4/5，用 pnb_last_error() 取原因。
 */
int32_t pnb_invoke(const char* image,
                   const char* function,
                   uint32_t argc,
                   const PnbValue* argv,
                   PnbValue* out);

const char* pnb_last_error(void);

/* 释放 pnb_invoke 返回的字符串；out.kind 是 PNB_KIND_WSTR / PNB_KIND_STR 时调用。 */
void pnb_free_wstr(uint16_t* ptr, uint32_t length);
void pnb_free_str(char* ptr);

/*
 * 句柄式调用面：整图只解析一次，宿主可反复调用。
 * 句柄不含运行期状态，每次 pnb_vm_call 都是一台新 VM（各自的堆与全局），
 * 因此调用之间互不影响；同一句柄的并发调用需要宿主加锁。
 */
typedef struct PnbVm PnbVm;

/* 头文件与运行库是否配套：当前为 2。 */
uint32_t pnb_abi_version(void);

/* 加载 .pnbx；失败返回 NULL，原因见 pnb_last_error()。 */
PnbVm* pnb_vm_load(const char* image);

/*
 * 加载“当前进程自己”附带的整图，供 pnb pack 出来的单文件 EXE 使用：
 * 宿主 LoadLibrary 该 EXE 后不必知道镜像路径。不是打包产物时返回 NULL。
 */
PnbVm* pnb_vm_load_self(void);

/* 参数与返回约定同 pnb_invoke；function 为 NULL/空串时走入口。 */
int32_t pnb_vm_call(PnbVm* vm,
                    const char* function,
                    uint32_t argc,
                    const PnbValue* argv,
                    PnbValue* out);

void pnb_vm_free(PnbVm* vm);

/* 导出函数名，'\n' 分隔、NUL 结尾；指针归句柄所有，不要 free。 */
const char* pnb_vm_functions(const PnbVm* vm);
uint32_t pnb_vm_function_count(const PnbVm* vm);

#ifdef __cplusplus
}
#endif
"#;

/// 生成的 `pnb_call.cpp`：最小可编译示例（加载运行库、调一个导出函数）。
pub const SAMPLE: &str = r#"// 最小 C++ 调用面：不需要 import library，运行时 LoadLibrary 即可。
#include "pnb_runtime.h"
#include <windows.h>
#include <iostream>
#include <string>

struct Runtime {
    HMODULE dll = nullptr;
    decltype(&pnb_abi_version) abi_version = nullptr;
    decltype(&pnb_vm_load) vm_load = nullptr;
    decltype(&pnb_vm_call) vm_call = nullptr;
    decltype(&pnb_vm_free) vm_free = nullptr;
    decltype(&pnb_vm_functions) vm_functions = nullptr;
    decltype(&pnb_vm_function_count) vm_function_count = nullptr;
    decltype(&pnb_last_error) last_error = nullptr;
    decltype(&pnb_free_wstr) free_wstr = nullptr;

    template <typename Fn>
    Fn pick(const char* name) {
        return reinterpret_cast<Fn>(GetProcAddress(dll, name));
    }

    bool load(const wchar_t* path) {
        dll = LoadLibraryW(path);
        if (!dll) return false;
        abi_version = pick<decltype(abi_version)>("pnb_abi_version");
        vm_load = pick<decltype(vm_load)>("pnb_vm_load");
        vm_call = pick<decltype(vm_call)>("pnb_vm_call");
        vm_free = pick<decltype(vm_free)>("pnb_vm_free");
        vm_functions = pick<decltype(vm_functions)>("pnb_vm_functions");
        vm_function_count = pick<decltype(vm_function_count)>("pnb_vm_function_count");
        last_error = pick<decltype(last_error)>("pnb_last_error");
        free_wstr = pick<decltype(free_wstr)>("pnb_free_wstr");
        return abi_version && vm_load && vm_call && vm_free && last_error && free_wstr;
    }
};

int wmain() {
    Runtime runtime;
    if (!runtime.load(L"pnb_runtime.dll")) {
        std::wcerr << L"无法加载 pnb_runtime.dll\n";
        return 1;
    }
    std::cout << "ABI 版本 " << runtime.abi_version() << "\n";

    // 整图只加载一次，之后反复调用；每次调用仍是独立的 VM，互不污染。
    PnbVm* machine = runtime.vm_load("app.pnbx");
    if (!machine) {
        std::cerr << "加载失败: " << runtime.last_error() << "\n";
        return 2;
    }
    std::cout << "导出函数 " << runtime.vm_function_count(machine) << " 个: "
              << runtime.vm_functions(machine) << "\n";

    PnbValue operands[2] = {
        {PNB_KIND_INT, 0, 19},
        {PNB_KIND_INT, 0, 23},
    };
    PnbValue sum{};
    int rc = runtime.vm_call(machine, "Add", 2, operands, &sum);
    if (rc != 0) {
        std::cerr << "调用失败: " << runtime.last_error() << "\n";
        return rc;
    }
    std::cout << "Add = " << static_cast<int64_t>(sum.bits) << "\n";

    const wchar_t* greeting_arg = L"Penumbra";
    PnbValue name_value{PNB_KIND_WSTR, 8, reinterpret_cast<uint64_t>(greeting_arg)};
    PnbValue greeting{};
    rc = runtime.vm_call(machine, "Greet", 1, &name_value, &greeting);
    if (rc == 0 && greeting.kind == PNB_KIND_WSTR) {
        std::wstring text(reinterpret_cast<const wchar_t*>(greeting.bits), greeting.length);
        std::wcout << L"Greet = " << text << L"\n";
        runtime.free_wstr(reinterpret_cast<uint16_t*>(greeting.bits), greeting.length);
    }
    runtime.vm_free(machine);
    return 0;
}
"#;

/// 生成的 `README.md`：开发包怎么用、ABI 约定、类型映射表。
pub const README: &str = r##"# Penumbra C/C++ ABI

这个目录是 `pnb abi` 生成的开发包：

- `pnb_runtime.dll`：与编译器共用同一套 VM 的 C ABI 运行库（一次性 `pnb_invoke` + 句柄式 `pnb_vm_*`）；
- `pnb_runtime.lib`：MSVC 导入库（存在时可用静态导入方式链接）；
- `pnb_runtime.h`：C/C++ 头文件；
- `pnb_call.cpp`：LoadLibrary + `pnb_vm_load` / `pnb_vm_call` 的最小示例。

## 两种调用方式

- `pnb_invoke(image, function, argc, argv, out)`：每次调用都读盘解析整图，适合一次性调用；
- `pnb_vm_load` → `pnb_vm_call` → `pnb_vm_free`：整图只解析一次，适合宿主常驻。
  句柄不持有运行期状态，每次 `pnb_vm_call` 都是独立 VM，调用之间互不影响。

`pnb pack --image app.pnbx -o app.exe` 出来的单文件程序同样能被 `LoadLibrary`
加载（Windows 允许 EXE 导出符号），此时用 `pnb_vm_load_self()` 取自身附带的整图。

## 链接方式

### 方式一：显式 LoadLibrary（推荐，无需 MSVC 工具链）

把 `pnb_runtime.dll` 放在程序目录，按 `pnb_call.cpp` 用 `GetProcAddress` 取
`pnb_vm_load` / `pnb_vm_call` / `pnb_vm_free`。

### 方式二：MSVC 导入库

```bat
cl /EHsc /I. pnb_call.cpp pnb_runtime.lib
```

`PnbValue.kind` 为 `PNB_KIND_WSTR` 时，`length` 是 UTF-16 码元数；如果传 0，
运行库会把 `bits` 当成以 NUL 结尾的 UTF-16 字符串扫描。返回值中的字符串由调用方
用 `pnb_free_wstr` / `pnb_free_str` 释放。

## 生成整图

```bat
pnb build app.pnb --proj . -o app.pnbx
pnb abi -o build/abi
```
"##;

fn copy_if_exists(from: &Path, to: &Path) -> Result<bool, String> {
    if !from.exists() {
        return Ok(false);
    }
    fs::copy(from, to).map_err(|e| format!("复制 {} 失败：{e}", from.display()))?;
    Ok(true)
}

/// 把开发包写到 `out_dir`：头文件、示例、说明，再加同目录的 `pnb_runtime.dll` 与导入库。
///
/// 返回实际写出的文件清单供 CLI 打印。运行库文件不在时跳过而不报错：
/// 只装了 `pnb.exe` 的机器也能先拿头文件去对接别处的运行库。
pub fn write_bundle(out_dir: &Path) -> Result<Vec<String>, String> {
    fs::create_dir_all(out_dir).map_err(|e| format!("创建 {} 失败：{e}", out_dir.display()))?;
    let header_path = out_dir.join("pnb_runtime.h");
    let sample_path = out_dir.join("pnb_call.cpp");
    let readme_path = out_dir.join("README.md");
    fs::write(&header_path, HEADER).map_err(|e| format!("写入头文件失败：{e}"))?;
    fs::write(&sample_path, SAMPLE).map_err(|e| format!("写入示例失败：{e}"))?;
    fs::write(&readme_path, README).map_err(|e| format!("写入说明失败：{e}"))?;

    let exe = std::env::current_exe().map_err(|e| format!("定位 pnb.exe 失败：{e}"))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "pnb.exe 没有父目录".to_string())?;
    let dll_src = dir.join("pnb_runtime.dll");
    let lib_src = dir.join("pnb_runtime.dll.lib");
    let dll_dst = out_dir.join("pnb_runtime.dll");
    let lib_dst = out_dir.join("pnb_runtime.lib");
    let dll_copied = copy_if_exists(&dll_src, &dll_dst)?;
    let lib_copied = copy_if_exists(&lib_src, &lib_dst)?;

    let mut lines = vec![
        format!("C ABI 开发包 → {}", out_dir.display()),
        format!("  头文件 {}", header_path.display()),
        format!("  C++ 示例 {}", sample_path.display()),
    ];
    if dll_copied {
        lines.push(format!("  运行库 {}", dll_dst.display()));
    } else {
        lines.push(format!(
            "  运行库缺失：{}；先执行 `cargo build --lib` 或 `cargo build --release --lib`",
            dll_src.display()
        ));
    }
    if lib_copied {
        lines.push(format!("  MSVC 导入库 {}", lib_dst.display()));
    }
    Ok(lines)
}
