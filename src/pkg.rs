//! 安装包（A6）：`.pnbpack` 容器与 `pnb pkg` 子命令。
//!
//! 一个包是一个自描述归档：`pack.json` 声明名字、版本、依赖与模块清单，
//! 其余条目按相对路径原样安装到 `<项目>/.pnb/packs/<名字>/`。
//! 归档格式刻意做成十行就能讲清的样子，便于没有 zip 依赖也能读写：
//!
//! ```text
//! 魔数 "PNBPACK1" | 条目数 u32 | 每项：名字长度 u32 + 名字 + 数据长度 u32 + 数据
//! ```

use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"PNBPACK1";

#[derive(Debug, Clone, Default)]
/// `pnb.toml` 里的包声明：名字、版本、依赖、要安装的产物。
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub modules: Vec<String>,
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "归档被截断".to_string())
}

/// 写归档。
pub fn build(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(entries.len() as u32).to_le_bytes());
    for (name, data) in entries {
        let n = name.as_bytes();
        out.extend_from_slice(&(n.len() as u32).to_le_bytes());
        out.extend_from_slice(n);
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

/// 读归档：返回全部条目，名字按写入顺序。
pub fn read(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    if bytes.len() < 12 || &bytes[..8] != MAGIC {
        return Err("不是 PNBPACK 归档（魔数不符）".into());
    }
    let count = u32_at(bytes, 8)? as usize;
    let mut at = 12usize;
    let mut out = Vec::with_capacity(count.min(4096));
    for _ in 0..count {
        let nlen = u32_at(bytes, at)? as usize;
        at += 4;
        let name = std::str::from_utf8(
            bytes
                .get(at..at + nlen)
                .ok_or_else(|| "归档条目名被截断".to_string())?,
        )
        .map_err(|_| "归档条目名不是 UTF-8".to_string())?
        .to_string();
        at += nlen;
        let dlen = u32_at(bytes, at)? as usize;
        at += 4;
        let data = bytes
            .get(at..at + dlen)
            .ok_or_else(|| format!("归档条目 `{name}` 数据被截断"))?
            .to_vec();
        at += dlen;
        out.push((name, data));
    }
    Ok(out)
}

/// 从 `pack.json` 里取几个字段。故意不引 serde：清单格式固定，手写解析足够，
/// 且坏清单要能给出一句人话。
pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    fn field(text: &str, key: &str) -> Option<String> {
        let pat = format!("\"{key}\"");
        let start = text.find(&pat)? + pat.len();
        let rest = &text[start..];
        let colon = rest.find(':')?;
        let rest = rest[colon + 1..].trim_start();
        if let Some(stripped) = rest.strip_prefix('"') {
            let end = stripped.find('"')?;
            Some(stripped[..end].to_string())
        } else {
            None
        }
    }
    let mut m = Manifest {
        name: field(text, "name").ok_or("pack.json 缺少 name")?,
        version: field(text, "version").unwrap_or_else(|| "0.0.0".into()),
        description: field(text, "description").unwrap_or_default(),
        ..Manifest::default()
    };
    if let Some(list_start) = text.find("\"modules\"") {
        let rest = &text[list_start..];
        if let (Some(open), Some(close)) = (rest.find('['), rest.find(']')) {
            let body = &rest[open + 1..close];
            for piece in body.split(',') {
                let p = piece.trim().trim_matches('"').trim();
                if !p.is_empty() {
                    m.modules.push(p.to_string());
                }
            }
        }
    }
    // 名字只允许标识符与点号：它会变成目录名。
    if m.name.is_empty()
        || !m
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err(format!("包名 `{}` 只允许字母、数字、点、下划线、连字符", m.name));
    }
    Ok(m)
}

fn safe_rel(name: &str) -> Result<&str, String> {
    if name.starts_with('/')
        || name.contains(':')
        || name.split(['/', '\\']).any(|c| c == ".." || c.is_empty())
    {
        return Err(format!("归档条目 `{name}` 不是安全的相对路径"));
    }
    Ok(name)
}

/// 打包一个目录：目录里必须有 `pack.json`。
pub fn pack_dir(dir: &Path) -> Result<Vec<u8>, String> {
    let manifest_path = dir.join("pack.json");
    let manifest_text = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("读取 {} 失败：{e}", manifest_path.display()))?;
    // 先校验清单，坏包不要产出。
    parse_manifest(&manifest_text)?;
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in std::fs::read_dir(&cur).map_err(|e| format!("读取目录失败：{e}"))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let rel = path
                .strip_prefix(dir)
                .map_err(|_| "路径不在包目录内".to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let data = std::fs::read(&path).map_err(|e| format!("读取 {rel} 失败：{e}"))?;
            entries.push((rel, data));
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(build(&entries))
}

/// 安装：解到 `<root>/.pnb/packs/<name>/`，返回 (名字, 版本, 条目数)。
pub fn install(archive: &Path, root: &Path) -> Result<(String, String, usize), String> {
    let bytes = std::fs::read(archive).map_err(|e| format!("读取 {} 失败：{e}", archive.display()))?;
    let entries = read(&bytes)?;
    let manifest_entry = entries
        .iter()
        .find(|(n, _)| n == "pack.json")
        .ok_or("包内缺少 pack.json")?;
    let text = std::str::from_utf8(&manifest_entry.1).map_err(|_| "pack.json 不是 UTF-8")?;
    let m = parse_manifest(text)?;
    let dest = root.join(".pnb").join("packs").join(&m.name);
    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| format!("覆盖旧版本失败：{e}"))?;
    }
    for (name, data) in &entries {
        let rel = safe_rel(name)?;
        let target = dest.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("建目录失败：{e}"))?;
        }
        std::fs::write(&target, data).map_err(|e| format!("写入 {rel} 失败：{e}"))?;
    }
    Ok((m.name, m.version, entries.len()))
}

/// 已安装的包：名字、版本、条目数、描述（`pack.json` 里有就带上，没有就空串）。
pub fn list(root: &Path) -> Vec<(String, String, usize, String)> {
    let dir = root.join(".pnb").join("packs");
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return out;
    };
    for entry in rd.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let text = std::fs::read_to_string(entry.path().join("pack.json")).unwrap_or_default();
        let m = parse_manifest(&text).unwrap_or_default();
        let count = walk_count(&entry.path());
        out.push((
            if m.name.is_empty() {
                entry.file_name().to_string_lossy().to_string()
            } else {
                m.name
            },
            m.version,
            count,
            m.description,
        ));
    }
    out.sort();
    out
}

fn walk_count(dir: &Path) -> usize {
    let mut n = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if let Ok(rd) = std::fs::read_dir(&cur) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    stack.push(e.path());
                } else {
                    n += 1;
                }
            }
        }
    }
    n
}

/// 卸载一个包：删 `.pnb/packs/<名字>`。不存在就报错，避免“以为卸了其实没卸”。
pub fn remove(name: &str, root: &Path) -> Result<(), String> {
    let dest = root.join(".pnb").join("packs").join(name);
    if !dest.is_dir() {
        return Err(format!("没有安装名为 `{name}` 的包"));
    }
    std::fs::remove_dir_all(&dest).map_err(|e| format!("删除失败：{e}"))
}

/// `.pnb/packs` 下的模块投影目录：供编译器 `--proj` 一起带上。
pub fn pack_proj_dirs(root: &Path) -> Vec<PathBuf> {
    let dir = root.join(".pnb").join("packs");
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path().join("proj");
            if p.is_dir() {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}
