//! VM 程序的 C ABI 导出：把 Penumbra 整图包成一个普通 Windows DLL。
//!
//! 和原生后端（`--backend native`）的区别是这里**不生成机器码**：DLL 里只有一层
//! 很薄的 C 转发函数，真正的执行仍走 `pnb_runtime.dll` 的 VM。对 C/C++ 调用方来
//! 说，看到的是一样的东西——`LoadLibrary` 之后 `GetProcAddress("add")` 就能调。
//!
//! 产物（都在同一目录）：
//! * `<stem>.dll`：导出函数 + 末尾追加的整图（`PNBDLL01` + u64 长度）；
//! * `<stem>.h`：函数声明，可直接 `#include`；
//! * `<stem>.c`：转发层源码，留着给人看，也方便改；
//! * `pnb_runtime.dll`：运行库，和 DLL 放一起即可，不需要装别的东西。
//!
//! 这一层只接 C 能表达的签名：整数、浮点、`bool`、`WStr`（`wchar_t*`）、
//! `String`（UTF-8 `char*`）。结构体、句柄、`Option`、聚合返回一律跳过并在
//! 输出里写明原因，不生成“看起来能调、其实读错内存”的桩。

use crate::sema::World;
use crate::toolchain;
use crate::ty::{Prim, Ty};
use crate::vm;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// 追加在 DLL 末尾的整图标记；读取方从文件尾部反查。
const TRAILER: &[u8; 8] = b"PNBDLL01";

/// 一个导出函数的 C 侧形状。
struct Export {
    /// C 符号名（也是整图里查函数用的名字）。
    symbol: String,
    params: Vec<(String, CType)>,
    ret: CType,
}

#[derive(Clone, PartialEq)]
enum CType {
    Void,
    Int(&'static str),
    Bool,
    F32,
    F64,
    WStr,
    Str,
}

impl CType {
    fn decl(&self, name: &str) -> String {
        match self {
            CType::Void => format!("void {name}"),
            CType::Int(kind) => format!("{kind} {name}"),
            CType::Bool => format!("int32_t {name}"),
            CType::F32 => format!("float {name}"),
            CType::F64 => format!("double {name}"),
            CType::WStr => format!("const wchar_t* {name}"),
            CType::Str => format!("const char* {name}"),
        }
    }

    /// 返回值写法（不带名字）。
    fn ret_decl(&self) -> String {
        match self {
            CType::Void => "void".into(),
            CType::Int(kind) => (*kind).to_string(),
            CType::Bool => "int32_t".into(),
            CType::F32 => "float".into(),
            CType::F64 => "double".into(),
            CType::WStr => "wchar_t*".into(),
            CType::Str => "char*".into(),
        }
    }

    /// 失败时给调用方的占位返回值。
    fn zero(&self) -> &'static str {
        match self {
            CType::Void => "",
            CType::F32 | CType::F64 => "0.0",
            CType::WStr | CType::Str => "NULL",
            _ => "0",
        }
    }
}

/// 把语言类型折成 C 能表达的类型；不能表达就返回原因。
fn c_type(ty: &Ty) -> Result<CType, String> {
    match ty {
        Ty::Unit => Ok(CType::Void),
        Ty::Prim(p) => Ok(match p {
            Prim::Bool => CType::Bool,
            Prim::I8 => CType::Int("int8_t"),
            Prim::I16 => CType::Int("int16_t"),
            Prim::I32 => CType::Int("int32_t"),
            Prim::I64 => CType::Int("int64_t"),
            Prim::U8 => CType::Int("uint8_t"),
            Prim::U16 => CType::Int("uint16_t"),
            Prim::U32 => CType::Int("uint32_t"),
            Prim::U64 => CType::Int("uint64_t"),
            Prim::F32 => CType::F32,
            Prim::F64 => CType::F64,
            Prim::IntPtr => CType::Int("intptr_t"),
            Prim::UIntPtr => CType::Int("uintptr_t"),
        }),
        Ty::Named(name, _) if name == "WStr" || name == "wstr" => Ok(CType::WStr),
        Ty::Named(name, _) if name == "String" || name == "string" => Ok(CType::Str),
        // `Result<T, E>`：C 侧就是 T；`Err` 变成“返回 0 并置错误文本”。
        Ty::Named(name, args) if name == "Result" && args.len() == 2 => c_type(&args[0]),
        other => Err(format!("`{}` 不是 C ABI 可表达的类型", other.display())),
    }
}

/// 选导出函数：只认本次编译的用户模块；名字是合法 C 标识符、签名可表达、
/// 整图里没有同名歧义。
fn collect(w: &World, image: &vm::Image, modules: &[String]) -> (Vec<Export>, Vec<String>) {
    let mut notes = Vec::new();
    let mut exports: Vec<Export> = Vec::new();
    for meta in &w.fns {
        if !modules.iter().any(|m| m == &meta.module) {
            continue;
        }
        // BCL 随源码一起进 `programs`，但它不是“这个程序的接口”；按命名空间排掉。
        if meta.module.starts_with("System.")
            || meta.module.starts_with("penumbra.")
            || meta.module.starts_with("win.")
        {
            continue;
        }
        if meta.short == "main" || meta.short == "Main" || meta.short.ends_with("::deinit") {
            continue;
        }
        // `async fn` 一调用就 spawn，真正的取值在 `await` 时刻——C 调用方
        // 没有 await，跨 CABI 拿到的只会是"还没跑"的半成品（隐式挂起）。
        // 这是编译期就拒绝的事，不是运行期警告。
        if meta.is_async {
            notes.push(format!(
                "错误 {}：`{}` 是 async 函数，跨 C ABI 会发生隐式挂起；\
                 改成同步函数，或让同步包装函数内部 await 完再返回",
                // 码单独成串：诊断目录的静态扫描要能看见 "PN-W805" 这个字面量。
                "PN-W805",
                meta.short
            ));
            continue;
        }
        if !is_c_ident(&meta.short)
            || is_c_keyword(&meta.short)
            || meta.short.starts_with("penumbra_cabi_")
        {
            continue;
        }
        if exports.iter().any(|e| e.symbol == meta.short) {
            continue;
        }
        // 同名判定只看用户模块：BCL 里也有 `Fail`/`WriteLine` 这类短名，
        // 而 `modules` 里混着随源码一起编译的 BCL 模块（System.Diagnostics 等）。
        // 把它们算进来会把用户自己的同名导出误判成“歧义”而整条跳过。
        let is_user_module = |m: &str| {
            !(m.starts_with("System.") || m.starts_with("penumbra.") || m.starts_with("win."))
        };
        let same = image
            .funcs
            .iter()
            .filter(|f| f.name == meta.short && is_user_module(&f.module))
            .count();
        if same == 0 {
            notes.push(format!("跳过 `{}`：整图里没有同名函数", meta.short));
            continue;
        }
        if same > 1 {
            let where_: Vec<String> = image
                .funcs
                .iter()
                .filter(|f| f.name == meta.short)
                .map(|f| f.module.clone())
                .collect();
            notes.push(format!(
                "跳过 `{}`：整图里有 {} 个同名函数（{}），C 符号无法区分",
                meta.short,
                same,
                where_.join(", ")
            ));
            continue;
        }
        let mut params = Vec::new();
        let mut bad = None;
        for p in &meta.params {
            match c_type(&p.ty) {
                Ok(kind) => params.push((p.name.clone(), kind)),
                Err(e) => {
                    bad = Some(format!("参数 `{}`：{e}", p.name));
                    break;
                }
            }
        }
        if let Some(reason) = bad {
            notes.push(format!("跳过 `{}`：{reason}", meta.short));
            continue;
        }
        let ret = match c_type(&meta.ret) {
            Ok(kind) => kind,
            Err(e) => {
                notes.push(format!("跳过 `{}`：返回值 {e}", meta.short));
                continue;
            }
        };
        exports.push(Export {
            symbol: meta.short.clone(),
            params,
            ret,
        });
    }
    exports.sort_by(|left, right| left.symbol.cmp(&right.symbol));
    (exports, notes)
}

fn is_c_ident(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first == '_' || first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

fn is_c_keyword(name: &str) -> bool {
    const KEYWORDS: &[&str] = &[
        "auto", "break", "case", "char", "const", "continue", "default", "do", "double",
        "else", "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long",
        "register", "restrict", "return", "short", "signed", "sizeof", "static", "struct",
        "switch", "typedef", "union", "unsigned", "void", "volatile", "while", "bool",
        "true", "false",
    ];
    KEYWORDS.contains(&name)
}

/// 生成并编译一个 C ABI DLL。
pub fn build(
    w: &World,
    image: &vm::Image,
    image_bytes: &[u8],
    out_dir: &Path,
    stem: &str,
    modules: &[String],
) -> Result<(PathBuf, PathBuf, usize), String> {
    let (exports, notes) = collect(w, image, modules);
    let mut fatal = Vec::new();
    for note in &notes {
        if note.starts_with("错误") {
            fatal.push(note.clone());
        } else {
            println!("C ABI 提示：{note}");
        }
    }
    if !fatal.is_empty() {
        return Err(fatal.join("；"));
    }
    if exports.is_empty() {
        return Err("没有可导出的 C ABI 函数；需要无结构体/句柄参数的顶层函数".into());
    }
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_dir.display()))?;
    // cl 以 `current_dir(out_dir)` 启动；如果这里留着相对路径，
    // 源文件参数会被再拼一次 out_dir（`.ops\tmp\out\.ops\tmp\out\x.c`），
    // cl 直接报 C1083。用 `absolute` 而不是 `canonicalize`：
    // 后者在 Windows 上返回 `\\?\F:\…` 前缀，MSVC 会把它当成 UNC 路径解析。
    let out_dir = std::path::absolute(out_dir)
        .map_err(|e| format!("输出目录 {} 无法解析成绝对路径：{e}", out_dir.display()))?;
    let source_path = out_dir.join(format!("{stem}.c"));
    let header_path = out_dir.join(format!("{stem}.h"));
    let dll_path = out_dir.join(format!("{stem}.dll"));

    let source = render_source(&exports);
    let header = render_header(&exports);
    std::fs::write(&source_path, source.as_bytes())
        .map_err(|e| format!("写入 {} 失败：{e}", source_path.display()))?;
    std::fs::write(&header_path, header.as_bytes())
        .map_err(|e| format!("写入 {} 失败：{e}", header_path.display()))?;

    let tc =
        toolchain::discover().map_err(|e| format!("找不到 MSVC（.c/.h 已写出，可手工编译）：{e}"))?;
    let mut command = std::process::Command::new(&tc.cl);
    tc.apply(&mut command);
    let output = command
        .current_dir(&out_dir)
        .arg("/nologo")
        .arg("/LD")
        .arg("/O2")
        .arg("/W4")
        .arg("/utf-8")
        .arg("/D_CRT_SECURE_NO_WARNINGS")
        .arg(&source_path)
        .arg(format!("/Fe:{}", dll_path.display()))
        .output()
        .map_err(|e| format!("启动 cl.exe 失败：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cl.exe 退出码 {}：\n{}{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    append_image(&dll_path, image_bytes)?;
    copy_runtime(&out_dir)?;
    Ok((dll_path, header_path, exports.len()))
}

/// 整图追加在 PE 末尾；Windows 加载器允许尾部有多余字节，PE 头与节表都不受影响。
fn append_image(dll: &Path, image: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(dll)
        .map_err(|e| format!("打开 {} 失败：{e}", dll.display()))?;
    file.write_all(image)
        .and_then(|_| file.write_all(TRAILER))
        .and_then(|_| file.write_all(&(image.len() as u64).to_le_bytes()))
        .map_err(|e| format!("追加整图失败：{e}"))
}

/// 把 `pnb_runtime.dll` 放到 DLL 旁边：C 侧只需要“拷贝一个目录”，不用配 PATH。
fn copy_runtime(out_dir: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("拿不到编译器路径：{e}"))?;
    let mut candidates = Vec::new();
    if let Some(dir) = current.parent() {
        candidates.push(dir.join("pnb_runtime.dll"));
        if let Some(up) = dir.parent() {
            candidates.push(up.join("pnb_runtime.dll"));
        }
    }
    candidates.push(PathBuf::from("pnb_runtime.dll"));
    for candidate in candidates {
        if candidate.is_file() {
            let target = out_dir.join("pnb_runtime.dll");
            // 必须覆盖旧 runtime：编译器新增/调整字节码后，旧 runtime 的
            // 解码表可能不认识新指令，表现为 DLL 加载成功、`ensure` 却失败。
            // 目标被正在运行的宿主占用时无法覆盖，保留旧文件并明确提示。
            if let Err(e) = std::fs::copy(&candidate, &target) {
                if target.is_file() {
                    println!(
                        "C ABI 警告：{} 被占用，保留旧 runtime（{e}）；关闭宿主后重跑 pnb cabi",
                        target.display()
                    );
                    return Ok(());
                }
                return Err(format!(
                    "复制 {} 到 {} 失败：{e}",
                    candidate.display(),
                    target.display()
                ));
            }
            return Ok(());
        }
    }
    println!("C ABI 提示：没找到 pnb_runtime.dll；调用前请把它放到 DLL 同目录");
    Ok(())
}

fn render_header(exports: &[Export]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "/* Penumbra C ABI（由 `pnb cabi` 生成）。把本文件与同名 DLL 一起交给 C/C++ 调用方。 */"
    );
    let _ = writeln!(out, "#ifndef PENUMBRA_CABI_H");
    let _ = writeln!(out, "#define PENUMBRA_CABI_H");
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out, "#include <wchar.h>");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "extern \"C\" {{");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/* 首次调用前可先调一次；返回 0 表示 VM 与整图都已就绪，非 0 见 penumbra_cabi_error。 */"
    );
    let _ = writeln!(out, "__declspec(dllimport) int penumbra_cabi_load(void);");
    let _ = writeln!(out, "/* 最近一次失败的文本（UTF-8，随线程；不要 free）。 */");
    let _ = writeln!(
        out,
        "__declspec(dllimport) const char* penumbra_cabi_error(void);"
    );
    let _ = writeln!(out, "/* 释放本库返回的字符串；返回 NULL 的调用不必释放。 */");
    let _ = writeln!(
        out,
        "__declspec(dllimport) void penumbra_cabi_free_wstr(wchar_t* text);"
    );
    let _ = writeln!(
        out,
        "__declspec(dllimport) void penumbra_cabi_free_str(char* text);"
    );
    let _ = writeln!(out);
    for export in exports {
        let params: Vec<String> = export
            .params
            .iter()
            .map(|(name, kind)| kind.decl(name))
            .collect();
        let params = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };
        let _ = writeln!(
            out,
            "__declspec(dllimport) {} {}({});",
            export.ret.ret_decl(),
            export.symbol,
            params
        );
    }
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out, "#endif");
    out
}

fn render_source(exports: &[Export]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "/* 由 `pnb cabi` 生成：Penumbra 整图的 C ABI 转发层。改这个文件不如改语言源码。 */"
    );
    let _ = writeln!(out, "#include <windows.h>");
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out, "#include <stdlib.h>");
    let _ = writeln!(out, "#include <string.h>");
    let _ = writeln!(out, "#include <wchar.h>");
    let _ = writeln!(out, "#include <stdio.h>");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "typedef struct {{ uint32_t kind; uint32_t length; uint64_t bits; }} PnbValue;"
    );
    let _ = writeln!(
        out,
        "typedef void* (*PnbLoadImage)(const uint8_t*, size_t);"
    );
    let _ = writeln!(
        out,
        "typedef int (*PnbCall)(void*, const char*, uint32_t, const PnbValue*, PnbValue*);"
    );
    let _ = writeln!(out, "typedef void (*PnbFreeWStr)(uint16_t*, uint32_t);");
    let _ = writeln!(out, "typedef void (*PnbFreeStr)(uint8_t*);");
    let _ = writeln!(out, "typedef const char* (*PnbLastError)(void);");
    let _ = writeln!(out);
    let _ = writeln!(out, "static INIT_ONCE g_once = INIT_ONCE_STATIC_INIT;");
    let _ = writeln!(out, "static int g_status = -1;");
    // 错误文本按线程存：宿主可能多线程并发调用导出函数，
    // 一个进程级 static 缓冲会被另一个线程的错误覆盖（甚至半截字符串）。
    let _ = writeln!(out, "__declspec(thread) static char g_error[512];");
    let _ = writeln!(out, "static void* g_vm;");
    let _ = writeln!(out, "static PnbCall g_call;");
    let _ = writeln!(out, "static PnbFreeWStr g_free_wstr;");
    let _ = writeln!(out, "static PnbFreeStr g_free_str;");
    let _ = writeln!(out, "static PnbLastError g_last_error;");
    let _ = writeln!(out);
    let _ = writeln!(out, "static void set_error(const char* text) {{");
    let _ = writeln!(
        out,
        "    if (text == NULL) text = \"(运行库没有给出原因)\";"
    );
    let _ = writeln!(out, "    strncpy(g_error, text, sizeof(g_error) - 1);");
    let _ = writeln!(out, "    g_error[sizeof(g_error) - 1] = 0;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "static int read_all(const wchar_t* path, uint8_t** data, size_t* length) {{");
    let _ = writeln!(
        out,
        "    HANDLE file = CreateFileW(path, GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE, NULL, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);"
    );
    let _ = writeln!(out, "    if (file == INVALID_HANDLE_VALUE) return 1;");
    let _ = writeln!(out, "    LARGE_INTEGER size;");
    let _ = writeln!(
        out,
        "    if (!GetFileSizeEx(file, &size) || size.QuadPart <= 0) {{ CloseHandle(file); return 2; }}"
    );
    let _ = writeln!(
        out,
        "    uint8_t* buffer = (uint8_t*)malloc((size_t)size.QuadPart);"
    );
    let _ = writeln!(
        out,
        "    if (buffer == NULL) {{ CloseHandle(file); return 3; }}"
    );
    let _ = writeln!(out, "    DWORD got = 0;");
    let _ = writeln!(
        out,
        "    BOOL ok = ReadFile(file, buffer, (DWORD)size.QuadPart, &got, NULL);"
    );
    let _ = writeln!(out, "    CloseHandle(file);");
    let _ = writeln!(
        out,
        "    if (!ok || got != (DWORD)size.QuadPart) {{ free(buffer); return 4; }}"
    );
    let _ = writeln!(out, "    *data = buffer; *length = (size_t)size.QuadPart;");
    let _ = writeln!(out, "    return 0;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "static int boot(void) {{");
    let _ = writeln!(
        out,
        "    HMODULE self = NULL;\n    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, (LPCWSTR)(void*)&boot, &self)) return 10;"
    );
    let _ = writeln!(out, "    wchar_t self_path[1024];");
    let _ = writeln!(
        out,
        "    DWORD n = GetModuleFileNameW(self, self_path, 1024);\n    if (n == 0 || n >= 1024) return 10;"
    );
    // 运行库先解析：同一目录找不到再退回 PATH。
    let _ = writeln!(out, "    wchar_t runtime_path[1200];");
    let _ = writeln!(out, "    wchar_t dir[1024];");
    let _ = writeln!(
        out,
        "    wcsncpy(dir, self_path, 1024); dir[1023] = 0; wchar_t* slash = wcsrchr(dir, L'\\\\'); if (slash) *slash = 0;"
    );
    let _ = writeln!(
        out,
        "    _snwprintf_s(runtime_path, 1200, _TRUNCATE, L\"%s\\\\pnb_runtime.dll\", dir);"
    );
    let _ = writeln!(out, "    HMODULE runtime = LoadLibraryW(runtime_path);");
    let _ = writeln!(
        out,
        "    if (runtime == NULL) runtime = LoadLibraryW(L\"pnb_runtime.dll\");"
    );
    let _ = writeln!(
        out,
        "    if (runtime == NULL) {{ set_error(\"加载 pnb_runtime.dll 失败：请把它放到本 DLL 同目录\"); return 11; }}"
    );
    let _ = writeln!(
        out,
        "    PnbLoadImage load = (PnbLoadImage)(void*)GetProcAddress(runtime, \"pnb_vm_load_memory\");"
    );
    let _ = writeln!(
        out,
        "    g_call = (PnbCall)(void*)GetProcAddress(runtime, \"pnb_vm_call\");"
    );
    let _ = writeln!(
        out,
        "    g_free_wstr = (PnbFreeWStr)(void*)GetProcAddress(runtime, \"pnb_free_wstr\");"
    );
    let _ = writeln!(
        out,
        "    g_free_str = (PnbFreeStr)(void*)GetProcAddress(runtime, \"pnb_free_str\");"
    );
    let _ = writeln!(
        out,
        "    g_last_error = (PnbLastError)(void*)GetProcAddress(runtime, \"pnb_last_error\");"
    );
    let _ = writeln!(
        out,
        "    if (load == NULL || g_call == NULL) {{ set_error(\"pnb_runtime.dll 版本过旧：缺少 pnb_vm_load_memory\"); return 12; }}"
    );
    // 整图在自身文件尾部：PNBDLL01 + u64 长度。
    let _ = writeln!(out, "    uint8_t* bytes = NULL; size_t length = 0;");
    let _ = writeln!(
        out,
        "    if (read_all(self_path, &bytes, &length) != 0) {{ set_error(\"读不到本 DLL 的字节\"); return 13; }}"
    );
    let _ = writeln!(
        out,
        "    if (length < 16 || memcmp(bytes + length - 16, \"PNBDLL01\", 8) != 0) {{ free(bytes); set_error(\"本 DLL 里没有附带整图\"); return 14; }}"
    );
    let _ = writeln!(out, "    uint64_t image_length = 0;");
    let _ = writeln!(out, "    memcpy(&image_length, bytes + length - 8, 8);");
    let _ = writeln!(
        out,
        "    if (image_length == 0 || image_length > length - 16) {{ free(bytes); set_error(\"整图长度不合理\"); return 14; }}"
    );
    let _ = writeln!(
        out,
        "    g_vm = load(bytes + length - 16 - (size_t)image_length, (size_t)image_length);"
    );
    let _ = writeln!(out, "    if (g_vm == NULL) {{");
    let _ = writeln!(
        out,
        "        if (g_last_error != NULL) set_error(g_last_error());\n        free(bytes);\n        return 15;"
    );
    let _ = writeln!(out, "    }}");
    // 整图已经拷进 VM；这份 DLL 文件缓冲不再需要。以前成功路径直接 return，
    // 等于每加载一个 CABI 程序就泄漏一份 DLL 大小（几十 MB）。
    let _ = writeln!(out, "    free(bytes);");
    let _ = writeln!(out, "    return 0;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "static BOOL CALLBACK boot_once(PINIT_ONCE once, PVOID param, PVOID* context) {{"
    );
    let _ = writeln!(out, "    (void)once; (void)param; (void)context;");
    let _ = writeln!(out, "    g_status = boot();");
    let _ = writeln!(out, "    return TRUE;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "static int ensure(void) {{");
    let _ = writeln!(
        out,
        "    InitOnceExecuteOnce(&g_once, boot_once, NULL, NULL);"
    );
    let _ = writeln!(out, "    if (g_status != 0 && g_error[0] == 0) {{");
    let _ = writeln!(out, "        _snprintf_s(g_error, sizeof(g_error), _TRUNCATE, \"初始化失败（代码 %d）\", g_status);");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    return g_status;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "__declspec(dllexport) int penumbra_cabi_load(void) {{ return ensure(); }}"
    );
    let _ = writeln!(
        out,
        "__declspec(dllexport) const char* penumbra_cabi_error(void) {{ return g_error; }}"
    );
    let _ = writeln!(
        out,
        "__declspec(dllexport) void penumbra_cabi_free_wstr(wchar_t* text) {{ free(text); }}"
    );
    let _ = writeln!(
        out,
        "__declspec(dllexport) void penumbra_cabi_free_str(char* text) {{ free(text); }}"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "static int call_vm(const char* name, uint32_t argc, const PnbValue* argv, PnbValue* result) {{"
    );
    let _ = writeln!(out, "    if (ensure() != 0) return 1;");
    let _ = writeln!(out, "    int rc = g_call(g_vm, name, argc, argv, result);");
    let _ = writeln!(out, "    if (rc != 0) {{");
    let _ = writeln!(
        out,
        "        if (g_last_error != NULL) set_error(g_last_error());"
    );
    let _ = writeln!(out, "        return rc;");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "    return 0;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    for export in exports {
        render_thunk(&mut out, export);
    }
    out
}

/// 生成单个导出函数的转发体。
fn render_thunk(out: &mut String, export: &Export) {
    let params: Vec<String> = export
        .params
        .iter()
        .map(|(name, kind)| kind.decl(name))
        .collect();
    let params = if params.is_empty() {
        "void".to_string()
    } else {
        params.join(", ")
    };
    let _ = writeln!(
        out,
        "__declspec(dllexport) {} {}({}) {{",
        export.ret.ret_decl(),
        export.symbol,
        params
    );
    if export.params.is_empty() {
        let _ = writeln!(out, "    PnbValue args[1]; args[0].kind = 0; args[0].length = 0; args[0].bits = 0;");
    } else {
        let _ = writeln!(out, "    PnbValue args[{}];", export.params.len());
    }
    for (index, (name, kind)) in export.params.iter().enumerate() {
        match kind {
            CType::WStr => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 3; args[{index}].length = 0; args[{index}].bits = (uint64_t)(uintptr_t){name};"
                );
            }
            CType::Str => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 4; args[{index}].length = 0; args[{index}].bits = (uint64_t)(uintptr_t){name};"
                );
            }
            CType::F32 => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 2; args[{index}].length = 0; {{ double widened = (double){name}; memcpy(&args[{index}].bits, &widened, 8); }}"
                );
            }
            CType::F64 => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 2; args[{index}].length = 0; {{ double widened = {name}; memcpy(&args[{index}].bits, &widened, 8); }}"
                );
            }
            CType::Bool => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 1; args[{index}].length = 0; args[{index}].bits = {name} ? 1 : 0;"
                );
            }
            CType::Int(_) => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 1; args[{index}].length = 0; args[{index}].bits = (uint64_t)(int64_t){name};"
                );
            }
            CType::Void => {}
        }
    }
    let _ = writeln!(
        out,
        "    PnbValue result; memset(&result, 0, sizeof(result));"
    );
    let args = if export.params.is_empty() { "NULL" } else { "args" };
    match &export.ret {
        CType::Void => {
            let _ = writeln!(
                out,
                "    if (call_vm(\"{}\", {}, {args}, &result) != 0) return;",
                export.symbol,
                export.params.len()
            );
        }
        _ => {
            let _ = writeln!(
                out,
                "    if (call_vm(\"{}\", {}, {args}, &result) != 0) return {};",
                export.symbol,
                export.params.len(),
                export.ret.zero()
            );
        }
    }
    match &export.ret {
        CType::Void => {}
        CType::Bool => {
            let _ = writeln!(out, "    return result.bits != 0 ? 1 : 0;");
        }
        CType::Int(kind) => {
            let _ = writeln!(out, "    return ({kind})result.bits;");
        }
        CType::F32 => {
            let _ = writeln!(
                out,
                "    {{ double value; memcpy(&value, &result.bits, 8); return (float)value; }}"
            );
        }
        CType::F64 => {
            let _ = writeln!(
                out,
                "    {{ double value; memcpy(&value, &result.bits, 8); return value; }}"
            );
        }
        CType::WStr => {
            let _ = writeln!(
                out,
                "    if (result.kind != 3 || result.bits == 0) return NULL;"
            );
            let _ = writeln!(out, "    size_t units = (size_t)result.length;");
            let _ = writeln!(
                out,
                "    wchar_t* copy = (wchar_t*)malloc((units + 1) * sizeof(wchar_t));"
            );
            let _ = writeln!(
                out,
                "    if (copy == NULL) {{ if (g_free_wstr) g_free_wstr((uint16_t*)(uintptr_t)result.bits, result.length); return NULL; }}"
            );
            let _ = writeln!(
                out,
                "    memcpy(copy, (const void*)(uintptr_t)result.bits, units * sizeof(wchar_t));"
            );
            let _ = writeln!(out, "    copy[units] = 0;");
            let _ = writeln!(
                out,
                "    if (g_free_wstr) g_free_wstr((uint16_t*)(uintptr_t)result.bits, result.length);"
            );
            let _ = writeln!(out, "    return copy;");
        }
        CType::Str => {
            let _ = writeln!(
                out,
                "    if (result.kind != 4 || result.bits == 0) return NULL;"
            );
            let _ = writeln!(
                out,
                "    const char* source_text = (const char*)(uintptr_t)result.bits;"
            );
            let _ = writeln!(out, "    size_t length = strlen(source_text);");
            let _ = writeln!(out, "    char* copy = (char*)malloc(length + 1);");
            let _ = writeln!(
                out,
                "    if (copy == NULL) {{ if (g_free_str) g_free_str((uint8_t*)(uintptr_t)result.bits); return NULL; }}"
            );
            let _ = writeln!(out, "    memcpy(copy, source_text, length + 1);");
            let _ = writeln!(
                out,
                "    if (g_free_str) g_free_str((uint8_t*)(uintptr_t)result.bits);"
            );
            let _ = writeln!(out, "    return copy;");
        }
    }
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
}
