//! 内部调试模式的启动鉴权、审计与临时控制台输出。
//!
//! 这里只做 Authorization 文件的格式校验，不是权限系统：能改程序目录的人
//! 就能改这份文件。真正的边界是“对外不发布、不写进公开手册、界面持续标识”。

use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

pub struct Auth {
    pub user: String,
    pub role: String,
    pub session: String,
    pub permissions: Vec<String>,
    auth_path: PathBuf,
    audit_path: PathBuf,
}

impl Auth {
    pub fn audit(&self, action: &str) {
        let stamp = utc_now();
        if let Ok(mut file) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.audit_path)
        {
            let _ = writeln!(
                file,
                "{stamp}  user={}  role={}  session={}  action={action}",
                self.user, self.role, self.session
            );
        }
    }

    pub fn auth_path(&self) -> &Path {
        &self.auth_path
    }

    pub fn audit_path(&self) -> &Path {
        &self.audit_path
    }

    pub fn can(&self, permission: &str) -> bool {
        self.role.eq_ignore_ascii_case("architect")
            || self.permissions.iter().any(|p| {
                p == "*" || p.eq_ignore_ascii_case(permission)
            })
    }

    /// 只有 `perm.grant` 权限可以给当前会话追加临时能力；授权本身仍以文件为准。
    pub fn grant(&mut self, permission: &str) -> Result<(), String> {
        if !self.can("perm.grant") {
            return Err(format!(
                "当前角色 {} 没有 perm.grant 权限",
                self.role
            ));
        }
        let permission = permission.trim();
        if permission.is_empty() {
            return Err("权限名不能为空".into());
        }
        if !self.permissions.iter().any(|p| p.eq_ignore_ascii_case(permission)) {
            self.permissions.push(permission.to_string());
            self.permissions.sort();
            self.audit(&format!("授予临时权限 {permission}"));
        }
        Ok(())
    }

    pub fn permission_line(&self) -> String {
        if self.role.eq_ignore_ascii_case("architect") {
            return "architect / 全权限".into();
        }
        if self.permissions.is_empty() {
            return "无显式权限".into();
        }
        self.permissions.join(" · ")
    }

    pub fn audit_tail(&self, max_lines: usize) -> Vec<String> {
        let text = fs::read_to_string(&self.audit_path).unwrap_or_default();
        let mut lines: Vec<String> = text.lines().rev().take(max_lines).map(str::to_string).collect();
        lines.reverse();
        lines
    }
}

/// `None` 表示没有请求调试模式；`Some(Err(..))` 表示请求了但鉴权失败。
pub fn detect() -> Option<Result<Auth, String>> {
    if !env::args().skip(1).any(|arg| is_debug_flag(&arg)) {
        return None;
    }
    Some(verify())
}

/// 不看命令行，只看授权文件是否有效。
///
/// 命令总线用它开口子：没有 Authorization 就没有总线，有就说明这台机器本来就
/// 处在内部调试环境里。不加开关、不加环境变量——凭据文件本身就是那道门。
pub fn probe() -> Option<Auth> {
    verify().ok()
}

fn is_debug_flag(arg: &str) -> bool {
    arg.eq_ignore_ascii_case("/TestMode")
        || arg.eq_ignore_ascii_case("-TestMode")
        || arg.eq_ignore_ascii_case("-Debug")
}

fn verify() -> Result<Auth, String> {
    let exe_dir = env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or_else(|| "E7001 未找到 Authorization 文件".to_string())?;
    let auth_path = exe_dir.join("Authorization");
    let audit_path = exe_dir.join("audit.log");

    let bytes = match fs::read(&auth_path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err("E7001 未找到 Authorization 文件".into());
        }
        Err(_) => return Err("E7001 无法读取 Authorization 文件".into()),
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| "Authorization 文件不是有效的 UTF-8".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    let mut auth = None;
    let mut test_mode = None;
    let mut salt = None;
    let mut user = None;
    let mut key = None;
    let mut role = None;
    let mut permissions = None;
    let mut session = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim().to_string();
        match name.as_str() {
            "authorization" => auth = Some(value),
            "testmode" => test_mode = Some(value),
            "salt" => salt = Some(value),
            "user" => user = Some(value),
            "key" => key = Some(value),
            "role" => role = Some(value),
            "permissions" | "perms" => permissions = Some(value),
            "session" => session = Some(value),
            _ => {}
        }
    }

    let auth = auth.ok_or_else(|| "缺少 Authorization 行".to_string())?;
    if !is_true(&auth) {
        return Err("Authorization 不是 True".into());
    }
    let test_mode = test_mode.ok_or_else(|| "缺少 TestMode 行".to_string())?;
    if !is_true(&test_mode) {
        return Err("TestMode 不是 True".into());
    }
    let salt = salt.ok_or_else(|| "缺少 Salt 行".to_string())?;
    if salt.len() != 16 || !salt.bytes().all(|b| b == b'0' || b == b'1') {
        return Err("Salt 必须是 16 位二进制数字（0/1）".into());
    }
    let user = user.ok_or_else(|| "缺少 User 行".to_string())?;
    let count = user.chars().count();
    if count == 0 {
        return Err("User 不能为空".into());
    }
    if count > 10 {
        return Err("User 不能超过 10 个字符".into());
    }
    let key = key.ok_or_else(|| "缺少 Key 行".to_string())?;

    let expected = compute_key(&user, &salt);
    let Some(decoded) = decode_base64(&key) else {
        return Err("Key 与 User/Salt 不匹配".into());
    };
    if decoded.as_slice() != expected.as_slice() {
        return Err("Key 与 User/Salt 不匹配".into());
    }

    let role = role.unwrap_or_else(|| "operator".into());
    if !matches!(
        role.to_ascii_lowercase().as_str(),
        "architect" | "operator" | "observer"
    ) {
        return Err(format!("未知 Role `{role}`；可用 architect / operator / observer"));
    }
    let mut permissions: Vec<String> = permissions
        .unwrap_or_else(|| {
            if role.eq_ignore_ascii_case("observer") {
                String::new()
            } else {
                "debug, audit, ui, reload, selftest, ide.inspect, ide.snapshot, ide.reload, ide.selftest, ide.stress, ide.overlay, audit.read".into()
            }
        })
        .split([',', ';'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| p.to_ascii_lowercase())
        .collect();
    permissions.sort();
    permissions.dedup();
    let session = session.unwrap_or_else(|| {
        format!("{}-{}", user, utc_now().replace([' ', ':'], "-"))
    });

    Ok(Auth {
        user,
        role,
        session,
        permissions,
        auth_path,
        audit_path,
    })
}

fn is_true(value: &str) -> bool {
    value.eq_ignore_ascii_case("true") || value == "1"
}

fn compute_key(user: &str, salt: &str) -> [u8; 32] {
    let digest = sha256(user.as_bytes());
    let mask = salt_mask(salt);
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = digest[i] ^ mask[i];
    }
    out
}

pub fn salt_mask(salt: &str) -> [u8; 32] {
    let bits: Vec<u8> = salt
        .bytes()
        .filter(|b| *b == b'0' || *b == b'1')
        .map(|b| b - b'0')
        .collect();
    let mut mask = [0u8; 32];
    if bits.is_empty() {
        return mask;
    }
    for (i, slot) in mask.iter_mut().enumerate() {
        let mut byte = 0u8;
        for j in 0..8 {
            let bit = bits.get((i * 8 + j) % bits.len()).copied().unwrap_or(0);
            byte = (byte << 1) | bit;
        }
        *slot = byte;
    }
    mask
}

#[cfg(test)]
pub fn compute_key_base64(user: &str, salt: &str) -> String {
    encode_base64(&compute_key(user, salt))
}

/// 失败时只输出原因，退出码 3。
pub fn fail(reason: &str) -> ! {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{
            AttachConsole, ATTACH_PARENT_PROCESS,
        };
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
    eprintln!("{reason}");
    std::process::exit(3);
}

pub fn utc_now() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let today = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let h = today / 3600;
    let mi = (today % 3600) / 60;
    let s = today % 60;
    format!("{y:04}-{m:02}-{d:02} {h:02}:{mi:02}:{s:02} UTC")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
    0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
    0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
    0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
    0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
    0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
    0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
    0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

pub fn sha256(input: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut data = input.to_vec();
    let len = data.len() as u64;
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&len.wrapping_mul(8).to_be_bytes());

    for chunk in data.as_chunks::<64>().0 {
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
            let s0 = w[i - 15].rotate_right(7)
                ^ w[i - 15].rotate_right(18)
                ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17)
                ^ w[i - 2].rotate_right(19)
                ^ (w[i - 2] >> 10);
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

    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

#[cfg(test)]
pub fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[(b0 >> 2) as usize] as char);
        out.push(ALPHABET[((b0 & 0x03) << 4 | b1 >> 4) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((b1 & 0x0f) << 2 | b2 >> 6) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(b2 & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = input.trim().to_string();
    let pad = (4 - text.len() % 4) % 4;
    text.extend(std::iter::repeat_n('=', pad));
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for quad in text.as_bytes().chunks(4) {
        let mut vals = [0u8; 4];
        let mut pads = 0;
        for (i, byte) in quad.iter().enumerate() {
            if *byte == b'=' {
                vals[i] = 0;
                pads += 1;
            } else {
                vals[i] = ALPHABET.iter().position(|c| c == byte)? as u8;
            }
        }
        if pads > 2 {
            return None;
        }
        out.push(vals[0] << 2 | vals[1] >> 4);
        if pads < 2 {
            out.push(vals[1] << 4 | vals[2] >> 2);
        }
        if pads < 1 {
            out.push(vals[2] << 6 | vals[3]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn base64_roundtrip() {
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(decode_base64("Zm9vYmFy").unwrap(), b"foobar");
        assert_eq!(decode_base64("Zg").unwrap(), b"f");
        assert_eq!(decode_base64("Zm8").unwrap(), b"fo");
        assert_eq!(
            decode_base64("zu8JBvUBC1nVTR7BNAacoNbStuhIG7YCFafPl7JN5Uw").unwrap(),
            compute_key("tester", "0101010101010101").to_vec()
        );
    }

    #[test]
    fn true_spellings() {
        assert!(is_true("True"));
        assert!(is_true("true"));
        assert!(is_true("1"));
        assert!(!is_true("False"));
        assert!(!is_true("0"));
    }

    #[test]
    fn mask_layout() {
        assert_eq!(salt_mask("0101010101010101")[0], 0x55);
        assert_eq!(salt_mask("1010101010101010")[0], 0xaa);
    }

    #[test]
    fn key_sample() {
        assert_eq!(
            compute_key_base64("tester", "0101010101010101"),
            "zu8JBvUBC1nVTR7BNAacoNbStuhIG7YCFafPl7JN5Uw="
        );
    }

    fn auth_for(role: &str, permissions: &[&str]) -> Auth {
        let dir = std::env::temp_dir();
        Auth {
            user: "tester".into(),
            role: role.into(),
            session: "test-session".into(),
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
            auth_path: dir.join("pnb_test_authorization"),
            audit_path: dir.join("pnb_test_audit.log"),
        }
    }

    #[test]
    fn permissions_are_role_aware_and_grant_is_guarded() {
        let architect = auth_for("architect", &[]);
        assert!(architect.can("code.debug"));
        assert!(architect.can("perm.grant"));

        let operator = auth_for("operator", &["debug", "code.debug"]);
        assert!(operator.can("code.debug"));
        assert!(!operator.can("perm.grant"));

        let mut observer = auth_for("observer", &["debug"]);
        assert!(observer.grant("code.debug").is_err());
        assert!(!observer.can("code.debug"));

        let mut owner = auth_for("operator", &["perm.grant"]);
        owner.grant("code.debug").unwrap();
        assert!(owner.can("code.debug"));
    }
}
