//! MSVC 工具链定位：不依赖调用方预先打开 Developer Command Prompt。
//!
//! 通过 `vswhere.exe` 找到 Visual Studio 安装目录，再选择版本号最高的 MSVC
//! 工具集与 Windows 10/11 SDK，拼出 `PATH` / `INCLUDE` / `LIB`。所有路径都来自
//! 本机实际安装，找不到就明确报错，不猜测盘符或版本号。

use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
/// 探测到的 MSVC 工具链：VS 安装目录、MSVC 版本、SDK 版本。
///
/// 只有走 `native` 后端（生成汇编再交给 cl / link）时才需要它；VM 后端不需要。
pub struct Toolchain {
    pub vs_install: PathBuf,
    pub msvc_version: String,
    pub cl: PathBuf,
    pub link: PathBuf,
    pub lib: PathBuf,
    pub ml64: PathBuf,
    pub bin_dir: PathBuf,
    pub include_dirs: Vec<PathBuf>,
    pub lib_dirs: Vec<PathBuf>,
}

impl Toolchain {
    /// 给子进程注入 MSVC 环境；已有的 PATH/INCLUDE/LIB 拼在后面，不覆盖调用方设置。
    pub fn apply(&self, cmd: &mut Command) {
        let path = prepend_path(&self.bin_dir, "PATH");
        cmd.env("PATH", path);
        let include = join_dirs(&self.include_dirs, "INCLUDE");
        cmd.env("INCLUDE", include);
        let lib = join_dirs(&self.lib_dirs, "LIB");
        cmd.env("LIB", lib);
    }

    /// 用 cl.exe 编译并运行一个最小 C++ 程序，验证 cl / link / CRT / SDK 全链路。
    pub fn probe(&self, work_dir: &Path) -> Result<String, String> {
        std::fs::create_dir_all(work_dir)
            .map_err(|e| format!("创建探针目录 {} 失败：{e}", work_dir.display()))?;
        let work_dir = work_dir
            .canonicalize()
            .map_err(|e| format!("解析探针目录 {} 失败：{e}", work_dir.display()))?;
        // cl.exe 不认 Rust canonicalize 返回的 `\\?\` 前缀，去掉后再传给子进程。
        let work_dir = match work_dir.display().to_string().strip_prefix(r"\\?\") {
            Some(rest) => PathBuf::from(rest),
            None => work_dir,
        };
        let source = work_dir.join("msvc_probe.cpp");
        let exe = work_dir.join("msvc_probe.exe");
        std::fs::write(
            &source,
            "#include <iostream>\n#include <string>\nint wmain() { std::wcout << L\"MSVC probe ok\" << std::endl; return 0; }\n",
        )
        .map_err(|e| format!("写入探针源失败：{e}"))?;
        let mut cmd = Command::new(&self.cl);
        self.apply(&mut cmd);
        let out = cmd
            .current_dir(&work_dir)
            .arg("/nologo")
            .arg("/EHsc")
            .arg("/std:c++17")
            .arg(&source)
            .arg(format!("/Fe:{}", exe.display()))
            .output()
            .map_err(|e| format!("启动 cl.exe 失败：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "cl.exe 退出码 {}：\n{}{}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let out = Command::new(&exe)
            .current_dir(&work_dir)
            .output()
            .map_err(|e| format!("运行探针失败：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "探针退出码 {}：\n{}{}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    /// 用 ml64.exe 把原生 `.asm` 汇编成 COFF `.obj`，返回 `.obj` 路径。
    /// 不链接：入口与运行库由宿主的 C/C++ 程序提供。
    pub fn assemble_asm(&self, asm: &Path) -> Result<PathBuf, String> {
        if !self.ml64.is_file() {
            return Err(format!("找不到 ml64.exe：{}", self.ml64.display()));
        }
        let asm = strip_verbatim(asm);
        let dir = asm.parent().map(Path::to_path_buf).unwrap_or_default();
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("创建汇编输出目录 {} 失败：{e}", dir.display()))?;
        let dir = dir
            .canonicalize()
            .map_err(|e| format!("解析汇编输出目录 {} 失败：{e}", dir.display()))?;
        let dir = strip_verbatim(&dir);
        let asm = dir.join(
            asm.file_name()
                .ok_or_else(|| "汇编路径没有文件名".to_string())?,
        );
        let obj = asm.with_extension("obj");
        let mut cmd = Command::new(&self.ml64);
        self.apply(&mut cmd);
        let out = cmd
            .current_dir(&dir)
            .arg("/c")
            .arg("/nologo")
            .arg(format!("/Fo{}", obj.display()))
            .arg(&asm)
            .output()
            .map_err(|e| format!("启动 ml64.exe 失败：{e}"))?;
        if !out.status.success() {
            return Err(format!(
                "ml64.exe 退出码 {}：\n{}{}",
                out.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        if !obj.is_file() {
            return Err(format!("ml64.exe 未产出 {}", obj.display()));
        }
        Ok(obj)
    }
}

/// cl.exe / ml64.exe 不认 `\\?\` 前缀，传给子进程前统一剥掉。
fn strip_verbatim(p: &Path) -> PathBuf {
    match p.display().to_string().strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => p.to_path_buf(),
    }
}

fn prepend_path(dir: &Path, key: &str) -> String {
    let old = std::env::var(key).unwrap_or_default();
    if old.is_empty() {
        dir.display().to_string()
    } else {
        format!("{};{old}", dir.display())
    }
}

fn join_dirs(dirs: &[PathBuf], key: &str) -> String {
    let mut all: Vec<String> = dirs.iter().map(|p| p.display().to_string()).collect();
    if let Ok(old) = std::env::var(key) {
        if !old.is_empty() {
            all.push(old);
        }
    }
    all.join(";")
}

/// vswhere.exe 的位置：按 `ProgramFiles(x86)` / `ProgramFiles` / `ProgramW6432`
/// 拼出来，不写死盘符。三个环境变量都读不到（极简环境）时才退回系统盘的默认位置。
fn locate_vswhere() -> Option<PathBuf> {
    const TAIL: &str = r"Microsoft Visual Studio\Installer\vswhere.exe";
    for key in ["ProgramFiles(x86)", "ProgramFiles", "ProgramW6432"] {
        if let Ok(root) = std::env::var(key) {
            if root.trim().is_empty() {
                continue;
            }
            let cand = PathBuf::from(root).join(TAIL);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let drive = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    let cand = PathBuf::from(drive)
        .join("Program Files (x86)")
        .join(TAIL);
    cand.is_file().then_some(cand)
}

/// 探测本机 MSVC。找不到 vswhere、VC 工具集或 Windows SDK 时返回可读错误。
pub fn discover() -> Result<Toolchain, String> {
    let vswhere = locate_vswhere().ok_or_else(|| {
        "找不到 vswhere.exe；请安装 Visual Studio 2022 的“使用 C++ 的桌面开发”工作负载".to_string()
    })?;
    let out = Command::new(&vswhere)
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
        .map_err(|e| format!("运行 vswhere.exe 失败：{e}"))?;
    if !out.status.success() {
        return Err(format!(
            "vswhere.exe 退出码 {}：{}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let vs_install = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    if !vs_install.is_dir() {
        return Err("vswhere 没有返回 Visual Studio 安装路径；请检查 VC++ 工作负载".into());
    }

    let msvc_root = vs_install.join("VC").join("Tools").join("MSVC");
    let msvc_version = newest_version_dir(&msvc_root)
        .ok_or_else(|| format!("{} 下没有 MSVC 工具集", msvc_root.display()))?;
    let bin_dir = msvc_root
        .join(&msvc_version)
        .join("bin")
        .join("HostX64")
        .join("x64");
    let cl = bin_dir.join("cl.exe");
    let link = bin_dir.join("link.exe");
    let lib = bin_dir.join("lib.exe");
    let ml64 = bin_dir.join("ml64.exe");
    for (name, path) in [
        ("cl.exe", &cl),
        ("link.exe", &link),
        ("lib.exe", &lib),
        ("ml64.exe", &ml64),
    ] {
        if !path.is_file() {
            return Err(format!("MSVC 工具集 {} 缺少 {}", msvc_version, name));
        }
    }

    let (include_dirs, lib_dirs) = windows_sdk_dirs()?;
    let mut includes = vec![msvc_root.join(&msvc_version).join("include")];
    includes.extend(include_dirs);
    let mut libs = vec![
        msvc_root.join(&msvc_version).join("lib").join("x64"),
        msvc_root
            .join(&msvc_version)
            .join("lib")
            .join("x64")
            .join("store"),
    ];
    libs.extend(lib_dirs);

    Ok(Toolchain {
        vs_install,
        msvc_version,
        cl,
        link,
        lib,
        ml64,
        bin_dir,
        include_dirs: includes,
        lib_dirs: libs,
    })
}

fn newest_version_dir(root: &Path) -> Option<String> {
    let mut versions: Vec<(Vec<u64>, String)> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let nums = name
                .split('.')
                .map(|s| s.parse::<u64>().ok())
                .collect::<Option<Vec<_>>>()?;
            Some((nums, name))
        })
        .collect();
    versions.sort();
    versions.pop().map(|(_, name)| name)
}

fn windows_sdk_dirs() -> Result<(Vec<PathBuf>, Vec<PathBuf>), String> {
    let root = std::env::var("WindowsSdkDir")
        .ok()
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .or_else(|| {
            let p = PathBuf::from(r"C:\Program Files (x86)\Windows Kits\10");
            p.is_dir().then_some(p)
        })
        .ok_or_else(|| "找不到 Windows SDK（WindowsSdkDir 未设置，且默认路径不存在）".to_string())?;
    let include_root = root.join("Include");
    let version = newest_version_dir(&include_root)
        .ok_or_else(|| format!("{} 下没有 SDK 版本", include_root.display()))?;
    let inc = include_root.join(&version);
    let includes = vec![
        inc.join("ucrt"),
        inc.join("shared"),
        inc.join("um"),
        inc.join("winrt"),
        inc.join("cppwinrt"),
    ];
    let lib_root = root.join("Lib").join(&version);
    let libs = vec![lib_root.join("ucrt").join("x64"), lib_root.join("um").join("x64")];
    for dir in includes.iter().chain(libs.iter()) {
        if !dir.is_dir() {
            return Err(format!("Windows SDK {} 缺少目录 {}", version, dir.display()));
        }
    }
    Ok((includes, libs))
}
