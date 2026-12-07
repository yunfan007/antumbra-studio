//! 包管理与锁文件（规范 16.4）。
//!
//! `krait.toml` 只允许四种东西：名字、版本、依赖、Cbyte 依赖。依赖解析只支持
//! 精确版本（`1.2.3`）与 `^` 主版本范围（`^1.2.3`），出现 `*` 直接报 K-P001。
//! `krait.lock` 必须入库，CI 用锁文件构建：`kc pkg verify` 核锁与清单是否一致。
//!
//! 版本来源：本轮不接远端仓库，依赖按 `path` 指到本地包目录读它的 krait.toml；
//! 只写版本号而没有 path 的依赖，按"未解析"报 K-P002，不假装解析成功。
//! 校验和用 SHA-256（覆盖包清单原文），不引入第三方 crate。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Dep {
    /// `^` 前缀在这里以 bool 记
    pub caret: bool,
    pub version: String,
    pub path: Option<PathBuf>,
    pub cbyte: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub deps: BTreeMap<String, Dep>,
}

#[derive(Debug)]
pub struct PkgError {
    pub code: &'static str,
    pub msg: String,
}

impl PkgError {
    fn new(code: &'static str, msg: impl Into<String>) -> PkgError {
        PkgError {
            code,
            msg: msg.into(),
        }
    }
}

/// 极简 TOML：只认 `[section]`、`key = "str"`、`key = { k = "v", ... }`、`key = ["a"]`。
/// 注释 `#` 到行尾。
pub fn parse_manifest(text: &str, file: &str) -> Result<Manifest, PkgError> {
    let mut m = Manifest::default();
    let mut section = String::new();
    for (ln, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            if section != "package"
                && section != "dependencies"
                && section != "cbyte"
                && section != "cbyte-dependencies"
            {
                return Err(PkgError::new(
                    "K-P003",
                    format!("{file}:{}: 不认识的段 [{section}]", ln + 1),
                ));
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(PkgError::new(
                "K-P003",
                format!("{file}:{}: 不是 `键 = 值`", ln + 1),
            ));
        };
        let key = k.trim().trim_matches('"').to_string();
        let val = v.trim();
        match section.as_str() {
            "package" => match key.as_str() {
                "name" => m.name = unquote(val),
                "version" => m.version = unquote(val),
                other => {
                    return Err(PkgError::new(
                        "K-P003",
                        format!("{file}:{}: package 里没有 {other}", ln + 1),
                    ))
                }
            },
            "dependencies" | "cbyte" | "cbyte-dependencies" => {
                let cbyte = section != "dependencies";
                let mut dep = parse_dep(val, file, ln + 1)?;
                dep.cbyte = cbyte;
                m.deps.insert(key, dep);
            }
            _ => {
                return Err(PkgError::new(
                    "K-P003",
                    format!("{file}:{}: 不认识的段", ln + 1),
                ))
            }
        }
    }
    if m.name.is_empty() || m.version.is_empty() {
        return Err(PkgError::new(
            "K-P003",
            format!("{file}: [package] 缺 name 或 version"),
        ));
    }
    Ok(m)
}

fn parse_dep(v: &str, file: &str, ln: usize) -> Result<Dep, PkgError> {
    let v = v.trim();
    if v.starts_with('"') {
        return version_of(&unquote(v), None, file, ln);
    }
    if v.starts_with('{') && v.ends_with('}') {
        let inner = &v[1..v.len() - 1];
        let mut path = None;
        let mut ver = String::new();
        for part in inner.split(',') {
            let Some((k, val)) = part.split_once('=') else {
                continue;
            };
            let k = k.trim();
            let val = val.trim();
            match k {
                "path" => path = Some(PathBuf::from(unquote(val))),
                "version" => ver = unquote(val),
                _ => {}
            }
        }
        if ver.is_empty() {
            return Err(PkgError::new(
                "K-P001",
                format!("{file}:{ln}: 依赖必须写 version（精确或 ^主版本），不接受 `*`"),
            ));
        }
        return version_of(&ver, path, file, ln);
    }
    Err(PkgError::new(
        "K-P003",
        format!("{file}:{ln}: 依赖写法不认识：{v}"),
    ))
}

fn version_of(v: &str, path: Option<PathBuf>, file: &str, ln: usize) -> Result<Dep, PkgError> {
    let v = v.trim();
    if v == "*" || v.is_empty() {
        return Err(PkgError::new(
            "K-P001",
            format!("{file}:{ln}: 不支持 `*`；写精确版本或 ^主版本"),
        ));
    }
    let (caret, rest) = match v.strip_prefix('^') {
        Some(r) => (true, r.trim()),
        None => (false, v),
    };
    if !is_semver(rest) {
        return Err(PkgError::new(
            "K-P001",
            format!("{file}:{ln}: 版本 `{v}` 不是 x.y.z"),
        ));
    }
    Ok(Dep {
        caret,
        version: rest.to_string(),
        path,
        cbyte: false,
    })
}

fn is_semver(v: &str) -> bool {
    let p: Vec<&str> = v.split('.').collect();
    p.len() == 3 && p.iter().all(|x| !x.is_empty() && x.chars().all(|c| c.is_ascii_digit()))
}

fn strip_comment(s: &str) -> &str {
    let mut in_str = false;
    for (i, c) in s.char_indices() {
        if c == '"' {
            in_str = !in_str;
        }
        if c == '#' && !in_str {
            return &s[..i];
        }
    }
    s
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches('"').to_string()
}

/// 主版本相等——`^1.2.3` 接受 1.x.y。
pub fn caret_ok(range: &str, got: &str) -> bool {
    let a: Vec<&str> = range.split('.').collect();
    let b: Vec<&str> = got.split('.').collect();
    if a.len() != 3 || b.len() != 3 {
        return false;
    }
    a[0] == b[0]
}

pub struct LockEntry {
    pub name: String,
    pub version: String,
    pub checksum: String,
    pub path: String,
    pub cbyte: bool,
}

/// 解析依赖：读每个 path 依赖的 krait.toml，核版本，算校验和。
pub fn resolve(root: &Path) -> Result<(Manifest, Vec<LockEntry>), PkgError> {
    let file = root.join("krait.toml");
    let text = std::fs::read_to_string(&file)
        .map_err(|e| PkgError::new("K-P002", format!("读不到 {}：{e}", file.display())))?;
    let m = parse_manifest(&text, &file.display().to_string())?;
    let mut out = Vec::new();
    for (name, dep) in &m.deps {
        let Some(p) = &dep.path else {
            return Err(PkgError::new(
                "K-P002",
                format!(
                    "依赖 {name} 只有版本没有 path：本轮不接远端仓库，解析不了就报错，不假装成功"
                ),
            ));
        };
        let dir = root.join(p);
        let mf = dir.join("krait.toml");
        let body = std::fs::read_to_string(&mf).map_err(|e| {
            PkgError::new("K-P002", format!("依赖 {name}：读不到 {}：{e}", mf.display()))
        })?;
        let sub = parse_manifest(&body, &mf.display().to_string())?;
        if sub.name != *name {
            return Err(PkgError::new(
                "K-P002",
                format!("依赖 {name} 的清单里写的是 {}，名字对不上", sub.name),
            ));
        }
        let ok = if dep.caret {
            caret_ok(&dep.version, &sub.version)
        } else {
            dep.version == sub.version
        };
        if !ok {
            return Err(PkgError::new(
                "K-P002",
                format!(
                    "依赖 {name} 要 {}，实际是 {}",
                    if dep.caret {
                        format!("^{}", dep.version)
                    } else {
                        dep.version.clone()
                    },
                    sub.version
                ),
            ));
        }
        out.push(LockEntry {
            name: name.clone(),
            version: sub.version.clone(),
            checksum: sha256_hex(body.as_bytes()),
            path: p.display().to_string(),
            cbyte: dep.cbyte,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok((m, out))
}

pub fn lock_text(m: &Manifest, entries: &[LockEntry]) -> String {
    let mut s = String::new();
    s.push_str("# krait.lock —— 由 `kc pkg lock` 生成，必须入库；CI 用 `kc pkg verify` 核\n");
    s.push_str("version = 1\n\n");
    s.push_str(&format!("[[package]]\nname = \"{}\"\nversion = \"{}\"\n\n", m.name, m.version));
    for e in entries {
        s.push_str(&format!(
            "[[package]]\nname = \"{}\"\nversion = \"{}\"\npath = \"{}\"\nchecksum = \"{}\"\nkind = \"{}\"\n\n",
            e.name,
            e.version,
            e.path,
            e.checksum,
            if e.cbyte { "cbyte" } else { "krait" }
        ));
    }
    s
}

pub fn cmd(args: &[String]) -> i32 {
    let Some(sub) = args.first().map(|s| s.as_str()) else {
        eprintln!("用法：kc pkg lock|verify [目录]");
        return 2;
    };
    let root = PathBuf::from(
        args.get(1)
            .cloned()
            .unwrap_or_else(|| ".".to_string()),
    );
    match sub {
        "lock" => match resolve(&root) {
            Ok((m, entries)) => {
                let text = lock_text(&m, &entries);
                let p = root.join("krait.lock");
                match std::fs::write(&p, &text) {
                    Ok(()) => {
                        println!(
                            "已写 {}：{} 个依赖（{}）",
                            p.display(),
                            entries.len(),
                            entries
                                .iter()
                                .map(|e| format!("{} {}", e.name, e.version))
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                        0
                    }
                    Err(e) => {
                        eprintln!("写不进去 {}：{e}", p.display());
                        2
                    }
                }
            }
            Err(e) => {
                eprintln!("{} {}", e.code, e.msg);
                1
            }
        },
        "verify" => {
            let (m, entries) = match resolve(&root) {
                Ok(x) => x,
                Err(e) => {
                    eprintln!("{} {}", e.code, e.msg);
                    return 1;
                }
            };
            let p = root.join("krait.lock");
            let want = lock_text(&m, &entries);
            match std::fs::read_to_string(&p) {
                Ok(got) if got.replace("\r\n", "\n") == want => {
                    println!("krait.lock 与 krait.toml 一致（{} 个依赖）", entries.len());
                    0
                }
                Ok(_) => {
                    eprintln!("K-P004 krait.lock 过期：跑 `kc pkg lock`");
                    1
                }
                Err(e) => {
                    eprintln!("K-P002 读不到 {}：{e}", p.display());
                    1
                }
            }
        }
        other => {
            eprintln!("未知 pkg 子命令 {other}");
            2
        }
    }
}

// ---- SHA-256（FIPS 180-4），只为锁文件校验和，不引第三方依赖 ----

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bits = (data.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bits.to_be_bytes());
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut s = String::new();
    for v in h {
        s.push_str(&format!("{v:08x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn star_version_rejected() {
        let t = "[package]\nname = \"x\"\nversion = \"0.1.0\"\n[dependencies]\na = \"*\"\n";
        let e = parse_manifest(t, "t").unwrap_err();
        assert_eq!(e.code, "K-P001");
    }

    #[test]
    fn caret_range() {
        assert!(caret_ok("1.2.3", "1.9.0"));
        assert!(!caret_ok("1.2.3", "2.0.0"));
    }
}
