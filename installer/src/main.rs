// Antumbra Studio 单文件安装器。
//
// 一个 exe 干三件事：把内嵌载荷装到当前用户目录、把自己当打包器用、以及卸载。
// 不用 Inno / WiX / NSIS：载荷直接贴在 exe 尾部，格式是
//   [stub.exe][条目…][footer: u64 载荷起点][u64 载荷长度]["PNBSETUP-PAYLOAD"]
// 条目格式：u32 路径长度 + UTF-8 路径（'/' 分隔）+ u64 字节数 + 原始字节。
//
// 用法：
//   AntumbraStudio-1.0.0-Setup.exe                 装到 %LOCALAPPDATA%\Programs\AntumbraStudio
//   AntumbraStudio-1.0.0-Setup.exe --dir=<路径>     装到指定目录
//   AntumbraStudio-1.0.0-Setup.exe --silent        不打印进度、不等待按键
//   AntumbraStudio-1.0.0-Setup.exe --no-path       不把 bin 目录加进用户 PATH
//   AntumbraStudio-1.0.0-Setup.exe --no-shortcuts  不建快捷方式
//   AntumbraStudio-1.0.0-Setup.exe --uninstall     卸载
//   AntumbraStudio-1.0.0-Setup.exe --pack <目录> <输出.exe>   重新打包（构建用）
//   AntumbraStudio-1.0.0-Setup.exe --version

use std::env;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const VERSION: &str = "1.0.0";
/// 显示名（开始菜单、应用列表里看到的）。
const PRODUCT: &str = "Antumbra Studio";
/// 目录名（不带空格，安装路径与注册表键都用它）。
const DIR_NAME: &str = "AntumbraStudio";
const MAGIC: &[u8; 16] = b"PNBSETUP-PAYLOAD";
const FOOTER_LEN: u64 = 32;

struct Options {
    dir: Option<PathBuf>,
    silent: bool,
    no_path: bool,
    no_shortcuts: bool,
    uninstall: bool,
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("安装失败：{e}");
            if !is_silent_arg() {
                pause();
            }
            ExitCode::from(1)
        }
    }
}

fn is_silent_arg() -> bool {
    env::args().any(|a| a == "--silent" || a == "/S")
}

fn run() -> Result<(), String> {
    let args: Vec<String> = env::args().skip(1).collect();

    if args.iter().any(|a| a == "--version" || a == "/V") {
        println!("{PRODUCT} Setup {VERSION}");
        return Ok(());
    }

    if let Some(pos) = args.iter().position(|a| a == "--pack") {
        let src = args.get(pos + 1).ok_or("--pack 需要源目录")?;
        let out = args.get(pos + 2).ok_or("--pack 需要输出路径")?;
        return pack(Path::new(src), Path::new(out));
    }

    let opts = parse(&args)?;

    if opts.uninstall {
        return uninstall(&opts);
    }
    install(&opts)
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        dir: None,
        silent: false,
        no_path: false,
        no_shortcuts: false,
        uninstall: false,
    };
    for a in args {
        match a.as_str() {
            "--silent" | "/S" => o.silent = true,
            "--no-path" => o.no_path = true,
            "--no-shortcuts" => o.no_shortcuts = true,
            "--uninstall" => o.uninstall = true,
            s if s.starts_with("--dir=") => o.dir = Some(PathBuf::from(&s[6..])),
            s if s.starts_with("/D=") => o.dir = Some(PathBuf::from(&s[3..])),
            s => return Err(format!("不认识的参数：{s}")),
        }
    }
    Ok(o)
}

fn default_dir() -> PathBuf {
    let local = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("C:\\Users\\Public"));
    local.join("Programs").join(DIR_NAME)
}

// ---------- 装载 / 卸载 ----------

fn install(o: &Options) -> Result<(), String> {
    let dir = o.dir.clone().unwrap_or_else(default_dir);
    let exe = env::current_exe().map_err(|e| format!("找不到自身路径：{e}"))?;

    say(o, &format!("{PRODUCT} {VERSION} 安装程序"));
    say(o, &format!("安装位置：{}", dir.display()));

    let count = extract(&exe, &dir, o)?;
    say(o, &format!("已释放 {count} 个文件"));

    let script = dir.join("post-install.ps1");
    if script.exists() {
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .arg("-InstallDir")
            .arg(&dir);
        if o.no_path {
            cmd.arg("-NoPath");
        }
        if o.no_shortcuts {
            cmd.arg("-NoShortcuts");
        }
        let status = cmd
            .status()
            .map_err(|e| format!("调用 PowerShell 失败：{e}"))?;
        if !status.success() {
            return Err(format!("后置配置失败（退出码 {:?}）", status.code()));
        }
    }

    println!();
    println!("{PRODUCT} {VERSION} 已安装到：{}", dir.display());
    println!("  命令行：pnb --help");
    println!("  IDE   ：开始菜单 → {PRODUCT}");
    println!("  卸载  ：设置 → 应用 → {PRODUCT}，或 {}",
        dir.join("uninstall.ps1").display());
    println!();

    if !o.silent {
        pause();
    }
    Ok(())
}

fn uninstall(o: &Options) -> Result<(), String> {
    let dir = o.dir.clone().unwrap_or_else(default_dir);
    let script = dir.join("uninstall.ps1");
    if !script.exists() {
        return Err(format!("{} 下没有 uninstall.ps1，可能已经卸载过了", dir.display()));
    }
    say(o, &format!("卸载：{}", dir.display()));
    let status = Command::new("powershell")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg("-InstallDir")
        .arg(&dir)
        .status()
        .map_err(|e| format!("调用 PowerShell 失败：{e}"))?;
    if !status.success() {
        return Err("卸载脚本返回失败".into());
    }
    Ok(())
}

/// 从 exe 尾部解出载荷，写到 dir。返回文件数。
fn extract(exe: &Path, dir: &Path, o: &Options) -> Result<usize, String> {
    let mut f = File::open(exe).map_err(|e| format!("打开 {} 失败：{e}", exe.display()))?;
    let total = f.metadata().map_err(|e| e.to_string())?.len();
    if total < FOOTER_LEN {
        return Err("这不是一个完整的安装包（文件太小）".into());
    }

    f.seek(SeekFrom::End(-(FOOTER_LEN as i64)))
        .map_err(|e| e.to_string())?;
    let mut footer = [0u8; 32];
    f.read_exact(&mut footer).map_err(|e| e.to_string())?;
    if &footer[16..32] != MAGIC {
        return Err("这不是一个完整的安装包（缺少载荷标记）".into());
    }
    let start = u64::from_le_bytes(footer[0..8].try_into().unwrap());
    let plen = u64::from_le_bytes(footer[8..16].try_into().unwrap());
    if start == 0 || start + plen > total {
        return Err("载荷偏移越界，安装包可能被截断".into());
    }

    f.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut reader = f.take(plen);
    let mut buf = vec![0u8; 64 * 1024];
    let mut count = 0usize;

    loop {
        let mut len4 = [0u8; 4];
        match reader.read_exact(&mut len4) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(format!("读条目失败：{e}")),
        }
        let name_len = u32::from_le_bytes(len4) as usize;
        if name_len == 0 || name_len > 4096 {
            return Err("载荷条目路径异常".into());
        }
        let mut name = vec![0u8; name_len];
        reader.read_exact(&mut name).map_err(|e| e.to_string())?;
        let rel = String::from_utf8(name).map_err(|_| "载荷里的路径不是 UTF-8")?;

        let mut size8 = [0u8; 8];
        reader.read_exact(&mut size8).map_err(|e| e.to_string())?;
        let size = u64::from_le_bytes(size8);

        let target = dir.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("创建目录 {} 失败：{e}", parent.display()))?;
        }
        let mut out =
            File::create(&target).map_err(|e| format!("写入 {} 失败：{e}", target.display()))?;
        let mut left = size;
        while left > 0 {
            let want = left.min(buf.len() as u64) as usize;
            reader.read_exact(&mut buf[..want]).map_err(|e| e.to_string())?;
            out.write_all(&buf[..want]).map_err(|e| e.to_string())?;
            left -= want as u64;
        }
        count += 1;
        if !o.silent && count % 40 == 0 {
            print!(".");
            let _ = std::io::stdout().flush();
        }
    }
    println!();
    Ok(count)
}

// ---------- 打包 ----------

fn pack(src: &Path, out: &Path) -> Result<(), String> {
    if !src.is_dir() {
        return Err(format!("{} 不是目录", src.display()));
    }
    let me = env::current_exe().map_err(|e| e.to_string())?;
    let mut stub = fs::read(&me).map_err(|e| format!("读取自身失败：{e}"))?;

    // 如果打包器本身带着旧载荷，先切掉，否则会一份套一份。
    if let Some(payload_start) = existing_payload_start(&stub) {
        stub.truncate(payload_start as usize);
    }

    let mut files = Vec::new();
    collect(src, src, &mut files)?;
    files.sort();

    let mut w = File::create(out).map_err(|e| format!("创建 {} 失败：{e}", out.display()))?;
    w.write_all(&stub).map_err(|e| e.to_string())?;
    let start = stub.len() as u64;
    let mut written = 0u64;

    for rel in &files {
        let abs = rel_path(src, rel);
        let data = fs::read(&abs).map_err(|e| format!("读取 {} 失败：{e}", abs.display()))?;
        let name = rel.as_bytes();
        w.write_all(&(name.len() as u32).to_le_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(name).map_err(|e| e.to_string())?;
        w.write_all(&(data.len() as u64).to_le_bytes())
            .map_err(|e| e.to_string())?;
        w.write_all(&data).map_err(|e| e.to_string())?;
        written += 4 + name.len() as u64 + 8 + data.len() as u64;
    }

    w.write_all(&start.to_le_bytes()).map_err(|e| e.to_string())?;
    w.write_all(&written.to_le_bytes())
        .map_err(|e| e.to_string())?;
    w.write_all(MAGIC).map_err(|e| e.to_string())?;
    w.flush().map_err(|e| e.to_string())?;

    let size = fs::metadata(out).map_err(|e| e.to_string())?.len();
    println!(
        "打包完成：{}  （{} 个文件，载荷 {:.1} MB，总计 {:.1} MB）",
        out.display(),
        files.len(),
        written as f64 / 1048576.0,
        size as f64 / 1048576.0
    );
    Ok(())
}

fn existing_payload_start(bin: &[u8]) -> Option<u64> {
    if bin.len() < FOOTER_LEN as usize {
        return None;
    }
    let f = &bin[bin.len() - 32..];
    if &f[16..32] != MAGIC {
        return None;
    }
    let start = u64::from_le_bytes(f[0..8].try_into().ok()?);
    if start < bin.len() as u64 {
        Some(start)
    } else {
        None
    }
}

fn rel_path(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in rel.split('/') {
        p.push(seg);
    }
    p
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("读目录 {} 失败：{e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            collect(root, &path, out)?;
        } else if ft.is_file() {
            let rel = path
                .strip_prefix(root)
                .map_err(|_| "路径不在根目录下".to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
    Ok(())
}

// ---------- 杂项 ----------

fn say(o: &Options, msg: &str) {
    if !o.silent {
        println!("{msg}");
    }
}

fn pause() {
    println!("按回车键退出…");
    let mut s = String::new();
    let _ = std::io::stdin().read_line(&mut s);
}
