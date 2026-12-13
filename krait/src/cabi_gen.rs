//! `kc cabi`：把一份 Krait 程序包成普通 Windows DLL。
//!
//! 形态与 Penumbra 侧完全对称：DLL 里只有一层薄 C 转发层，执行仍在 VM（
//! `krait_runtime.dll`）。UMBX 整图追加在 DLL 尾部（`KRADLL01` + u64 长度），
//! 转发层启动时读自身文件、解析尾部、调 `krait_vm_load_memory`。
//!
//! 只导出 C 能表达的签名：`void`、各宽度整数、`float`/`double`、`bool`、`str`
//! （UTF-8 `char*`）。结构体、句柄、`decimal`、异步函数一律跳过并说明原因。

use crate::ast::{Item, Type};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const TRAILER: &[u8; 8] = b"KRADLL01";

/// 一个导出函数：C 符号名 + 形参（名字、C 类型）+ 返回类型。
pub struct Export {
    pub symbol: String,
    pub params: Vec<(String, CType)>,
    pub ret: CType,
}

/// 生成 C 头文件用的类型集合。只覆盖能安全跨边界的那些（整数/浮点/布尔/字符串）。
#[derive(Clone, PartialEq)]
pub enum CType {
    Void,
    Int(&'static str),
    Bool,
    F32,
    F64,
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
            CType::Str => format!("const char* {name}"),
        }
    }

    fn ret_decl(&self) -> String {
        match self {
            CType::Void => "void".into(),
            CType::Int(kind) => (*kind).to_string(),
            CType::Bool => "int32_t".into(),
            CType::F32 => "float".into(),
            CType::F64 => "double".into(),
            CType::Str => "char*".into(),
        }
    }

    fn zero(&self) -> &'static str {
        match self {
            CType::Void => "",
            CType::F32 | CType::F64 => "0.0",
            CType::Str => "NULL",
            _ => "0",
        }
    }
}

fn c_type(ty: &Type) -> Result<CType, String> {
    if ty.nullable || !ty.union.is_empty() || !ty.args.is_empty() {
        return Err(format!("`{}` 不是 C ABI 可表达的类型", ty.name));
    }
    Ok(match ty.name.as_str() {
        "void" => CType::Void,
        "bool" => CType::Bool,
        "int8" => CType::Int("int8_t"),
        "int16" => CType::Int("int16_t"),
        "int32" => CType::Int("int32_t"),
        "int" | "int64" => CType::Int("int64_t"),
        "uint8" => CType::Int("uint8_t"),
        "uint16" => CType::Int("uint16_t"),
        "uint32" => CType::Int("uint32_t"),
        "uint" | "uint64" => CType::Int("uint64_t"),
        "float32" => CType::F32,
        "float" | "float64" | "double" => CType::F64,
        "str" => CType::Str,
        other => return Err(format!("`{other}` 不是 C ABI 可表达的类型")),
    })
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
        "auto", "break", "case", "char", "const", "continue", "default", "do", "double", "else",
        "enum", "extern", "float", "for", "goto", "if", "inline", "int", "long", "register",
        "restrict", "return", "short", "signed", "sizeof", "static", "struct", "switch", "typedef",
        "union", "unsigned", "void", "volatile", "while", "bool", "true", "false",
    ];
    KEYWORDS.contains(&name)
}

/// 收集导出：递归 space，只认 `pub def`，签名必须全程可表达。
pub fn collect(items: &[Item], into: &mut Vec<Export>, notes: &mut Vec<String>) {
    for item in items {
        match item {
            Item::Space { items, .. } => collect(items, into, notes),
            Item::Func(func) => {
                if !func.is_pub {
                    continue;
                }
                if func.name == "main" || func.attrs.iter().any(|a| a == "test") {
                    continue;
                }
                if func.is_async {
                    notes.push(format!("跳过 `{}`：异步函数要等顶层 await，C 侧没有", func.name));
                    continue;
                }
                if !func.type_params.is_empty() {
                    notes.push(format!("跳过 `{}`：泛型函数没有单一定义", func.name));
                    continue;
                }
                if !is_c_ident(&func.name) || is_c_keyword(&func.name) {
                    notes.push(format!("跳过 `{}`：不是合法的 C 符号名", func.name));
                    continue;
                }
                if into.iter().any(|e| e.symbol == func.name) {
                    continue;
                }
                let mut params = Vec::new();
                let mut bad = None;
                for p in &func.params {
                    if p.variadic || p.default.is_some() {
                        bad = Some(format!("参数 `{}`：变参或默认值 C 侧无法对应", p.name));
                        break;
                    }
                    match c_type(&p.ty) {
                        Ok(kind) => params.push((p.name.clone(), kind)),
                        Err(e) => {
                            bad = Some(format!("参数 `{}`：{e}", p.name));
                            break;
                        }
                    }
                }
                if let Some(reason) = bad {
                    notes.push(format!("跳过 `{}`：{reason}", func.name));
                    continue;
                }
                let ret = match &func.ret {
                    None => CType::Void,
                    Some(ty) => match c_type(ty) {
                        Ok(kind) => kind,
                        Err(e) => {
                            notes.push(format!("跳过 `{}`：返回值 {e}", func.name));
                            continue;
                        }
                    },
                };
                into.push(Export {
                    symbol: func.name.clone(),
                    params,
                    ret,
                });
            }
            _ => {}
        }
    }
    into.sort_by(|left, right| left.symbol.cmp(&right.symbol));
}

/// 写出 `.c`/`.h`，用 cl 编成 `<stem>.dll`，再追加整图、拷贝运行库。
pub fn build(
    exports: &[Export],
    image: &[u8],
    out_dir: &Path,
    stem: &str,
) -> Result<(PathBuf, PathBuf, usize), String> {
    if exports.is_empty() {
        return Err("没有可导出的 C ABI 函数；需要无结构体参数的 `pub def`".into());
    }
    std::fs::create_dir_all(out_dir)
        .map_err(|e| format!("创建输出目录 {} 失败：{e}", out_dir.display()))?;
    let source_path = out_dir.join(format!("{stem}.c"));
    let header_path = out_dir.join(format!("{stem}.h"));
    let dll_path = out_dir.join(format!("{stem}.dll"));
    std::fs::write(&source_path, render_source(exports))
        .map_err(|e| format!("写入 {} 失败：{e}", source_path.display()))?;
    std::fs::write(&header_path, render_header(exports))
        .map_err(|e| format!("写入 {} 失败：{e}", header_path.display()))?;
    compile_with_cl(&source_path, &dll_path, out_dir)?;
    append_image(&dll_path, image)?;
    copy_runtime(out_dir)?;
    Ok((dll_path, header_path, exports.len()))
}

fn compile_with_cl(source: &Path, dll: &Path, out_dir: &Path) -> Result<(), String> {
    let vcvars = find_vcvars()?;
    // 路径里有空格、也有中文：与其和 cmd 的引号规则较劲，不如落一个批处理再执行。
    let batch = out_dir.join("build-cabi.bat");
    let script = format!(
        "@echo off\r\ncall \"{}\" >nul\r\nif errorlevel 1 exit /b 1\r\ncd /d \"{}\"\r\ncl /nologo /LD /O2 /W4 /utf-8 /D_CRT_SECURE_NO_WARNINGS \"{}\" /Fe:\"{}\"\r\n",
        vcvars.display(),
        out_dir.display(),
        source.display(),
        dll.display()
    );
    std::fs::write(&batch, script).map_err(|e| format!("写入 {} 失败：{e}", batch.display()))?;
    let output = std::process::Command::new("cmd")
        .arg("/c")
        .arg(&batch)
        .output()
        .map_err(|e| format!("启动 cmd/cl 失败：{e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cl.exe 退出码 {}：\n{}{}",
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

/// 找 VS 的 `vcvars64.bat`：先问 vswhere，再退回常见安装目录。
fn find_vcvars() -> Result<PathBuf, String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let vswhere = std::env::var_os("ProgramFiles(x86)")
        .map(|p| PathBuf::from(p).join("Microsoft Visual Studio\\Installer\\vswhere.exe"));
    if let Some(vswhere) = vswhere.filter(|p| p.is_file()) {
        if let Ok(out) = std::process::Command::new(&vswhere)
            .args([
                "-latest",
                "-products",
                "*",
                "-requires",
                "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
                "-property",
                "installationPath",
            ])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                roots.push(PathBuf::from(text));
            }
        }
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(base) = std::env::var_os(var) {
            let vs = PathBuf::from(base).join("Microsoft Visual Studio");
            for year in ["2022", "2019", "2017"] {
                for edition in ["Enterprise", "Professional", "Community", "BuildTools"] {
                    roots.push(vs.join(year).join(edition));
                }
            }
        }
    }
    for root in roots {
        let bat = root.join("VC\\Auxiliary\\Build\\vcvars64.bat");
        if bat.is_file() {
            return Ok(bat);
        }
    }
    Err("找不到 Visual Studio 的 vcvars64.bat（需要 MSVC C++ 生成工具）".into())
}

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

fn copy_runtime(out_dir: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("拿不到编译器路径：{e}"))?;
    let mut candidates = Vec::new();
    if let Some(dir) = current.parent() {
        candidates.push(dir.join("krait.dll"));
        if let Some(up) = dir.parent() {
            candidates.push(up.join("krait.dll"));
        }
    }
    candidates.push(PathBuf::from("krait.dll"));
    for candidate in candidates {
        if candidate.is_file() {
            let target = out_dir.join("krait_runtime.dll");
            if !target.is_file() {
                std::fs::copy(&candidate, &target)
                    .map_err(|e| format!("复制 {} 失败：{e}", candidate.display()))?;
            }
            return Ok(());
        }
    }
    println!("C ABI 提示：没找到 krait.dll；调用前请把它改名 krait_runtime.dll 放到 DLL 同目录");
    Ok(())
}

fn render_header(exports: &[Export]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "/* Krait C ABI（由 `kc cabi` 生成）。把本文件与同名 DLL 一起交给 C/C++ 调用方。 */"
    );
    let _ = writeln!(out, "#ifndef KRAIT_CABI_H");
    let _ = writeln!(out, "#define KRAIT_CABI_H");
    let _ = writeln!(out);
    let _ = writeln!(out, "#include <stdint.h>");
    let _ = writeln!(out);
    let _ = writeln!(out, "#ifdef __cplusplus");
    let _ = writeln!(out, "extern \"C\" {{");
    let _ = writeln!(out, "#endif");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "/* 首次调用前可先调一次；返回 0 表示 VM 与整图都已就绪，非 0 见 krait_cabi_error。 */"
    );
    let _ = writeln!(out, "__declspec(dllimport) int krait_cabi_load(void);");
    let _ = writeln!(out, "/* 最近一次失败的文本（UTF-8，随线程；不要 free）。 */");
    let _ = writeln!(
        out,
        "__declspec(dllimport) const char* krait_cabi_error(void);"
    );
    let _ = writeln!(out, "/* 释放本库返回的字符串；返回 NULL 的调用不必释放。 */");
    let _ = writeln!(out, "__declspec(dllimport) void krait_cabi_free_str(char* text);");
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
        "/* 由 `kc cabi` 生成：Krait 整图的 C ABI 转发层。改这个文件不如改语言源码。 */"
    );
    for line in [
        "#include <windows.h>",
        "#include <stdint.h>",
        "#include <stdlib.h>",
        "#include <string.h>",
        "#include <stdio.h>",
    ] {
        let _ = writeln!(out, "{line}");
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "typedef struct {{ uint32_t kind; uint32_t length; uint64_t bits; }} KraitValue;"
    );
    let _ = writeln!(
        out,
        "typedef void* (*KraitLoadImage)(const uint8_t*, size_t);"
    );
    let _ = writeln!(
        out,
        "typedef int (*KraitCall)(void*, const char*, uint32_t, const KraitValue*, KraitValue*);"
    );
    let _ = writeln!(out, "typedef void (*KraitFreeStr)(uint8_t*);");
    let _ = writeln!(out, "typedef const char* (*KraitLastError)(void);");
    let _ = writeln!(out);
    let _ = writeln!(out, "static INIT_ONCE g_once = INIT_ONCE_STATIC_INIT;");
    let _ = writeln!(out, "static int g_status = -1;");
    let _ = writeln!(out, "static char g_error[512];");
    let _ = writeln!(out, "static void* g_vm;");
    let _ = writeln!(out, "static KraitCall g_call;");
    let _ = writeln!(out, "static KraitFreeStr g_free_str;");
    let _ = writeln!(out, "static KraitLastError g_last_error;");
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
    let _ = writeln!(out, "    wchar_t dir[1024];");
    let _ = writeln!(
        out,
        "    wcsncpy(dir, self_path, 1024); dir[1023] = 0; wchar_t* slash = wcsrchr(dir, L'\\\\'); if (slash) *slash = 0;"
    );
    let _ = writeln!(out, "    wchar_t runtime_path[1200];");
    let _ = writeln!(
        out,
        "    _snwprintf_s(runtime_path, 1200, _TRUNCATE, L\"%s\\\\krait_runtime.dll\", dir);"
    );
    let _ = writeln!(out, "    HMODULE runtime = LoadLibraryW(runtime_path);");
    let _ = writeln!(
        out,
        "    if (runtime == NULL) runtime = LoadLibraryW(L\"krait_runtime.dll\");"
    );
    let _ = writeln!(
        out,
        "    if (runtime == NULL) {{ set_error(\"加载 krait_runtime.dll 失败：请把它放到本 DLL 同目录\"); return 11; }}"
    );
    let _ = writeln!(
        out,
        "    KraitLoadImage load = (KraitLoadImage)(void*)GetProcAddress(runtime, \"krait_vm_load_memory\");"
    );
    let _ = writeln!(
        out,
        "    g_call = (KraitCall)(void*)GetProcAddress(runtime, \"krait_vm_call\");"
    );
    let _ = writeln!(
        out,
        "    g_free_str = (KraitFreeStr)(void*)GetProcAddress(runtime, \"krait_free_str\");"
    );
    let _ = writeln!(
        out,
        "    g_last_error = (KraitLastError)(void*)GetProcAddress(runtime, \"krait_last_error\");"
    );
    let _ = writeln!(
        out,
        "    if (load == NULL || g_call == NULL) {{ set_error(\"krait_runtime.dll 版本过旧：缺少 krait_vm_load_memory\"); return 12; }}"
    );
    let _ = writeln!(out, "    uint8_t* bytes = NULL; size_t length = 0;");
    let _ = writeln!(
        out,
        "    if (read_all(self_path, &bytes, &length) != 0) {{ set_error(\"读不到本 DLL 的字节\"); return 13; }}"
    );
    let _ = writeln!(
        out,
        "    if (length < 16 || memcmp(bytes + length - 16, \"KRADLL01\", 8) != 0) {{ free(bytes); set_error(\"本 DLL 里没有附带整图\"); return 14; }}"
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
        "__declspec(dllexport) int krait_cabi_load(void) {{ return ensure(); }}"
    );
    let _ = writeln!(
        out,
        "__declspec(dllexport) const char* krait_cabi_error(void) {{ return g_error; }}"
    );
    let _ = writeln!(
        out,
        "__declspec(dllexport) void krait_cabi_free_str(char* text) {{ free(text); }}"
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "static int call_vm(const char* name, uint32_t argc, const KraitValue* argv, KraitValue* result) {{"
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
        let _ = writeln!(out, "    KraitValue args[1]; args[0].kind = 0; args[0].length = 0; args[0].bits = 0;");
    } else {
        let _ = writeln!(out, "    KraitValue args[{}];", export.params.len());
    }
    for (index, (name, kind)) in export.params.iter().enumerate() {
        match kind {
            CType::Str => {
                let _ = writeln!(
                    out,
                    "    args[{index}].kind = 4; args[{index}].length = (uint32_t)strlen({name}); args[{index}].bits = (uint64_t)(uintptr_t){name};"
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
    let _ = writeln!(out, "    KraitValue result; memset(&result, 0, sizeof(result));");
    let args = if export.params.is_empty() {
        "NULL"
    } else {
        "args"
    };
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
