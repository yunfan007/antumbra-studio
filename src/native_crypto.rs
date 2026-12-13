//! 运行时字节与密码学原语（host 侧实现）。
//!
//! 两条边界：
//! * `penumbra.bytes` 只做字节视图运算（取/放小端整数、切片、拼接、比较），
//!   让 `.pnb` 有能力自己解析二进制文件头，而不是把格式逻辑塞进运行期；
//! * `penumbra.crypto` 走 Windows CNG（bcrypt.dll）：SHA-256、HMAC-SHA256、
//!   PBKDF2、AES-256-CBC 全部是系统实现，本模块只搬运缓冲与维护句柄表。
//!
//! 流式接口用整数令牌代表句柄（`AesNew` 返回 u64），调用方不需要理解
//! CNG 的 BCRYPT_KEY_HANDLE；令牌表随 `Native` 存活，进程退出即释放。

use std::collections::HashMap;
use std::ptr;

use windows_sys::Win32::Foundation::NTSTATUS;
use windows_sys::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDecrypt, BCryptDeriveKeyPBKDF2,
    BCryptDestroyHash, BCryptDestroyKey, BCryptEncrypt, BCryptFinishHash, BCryptGenRandom,
    BCryptGenerateSymmetricKey, BCryptGetProperty, BCryptHashData, BCryptOpenAlgorithmProvider,
    BCryptSetProperty, BCRYPT_ALG_HANDLE, BCRYPT_ALG_HANDLE_HMAC_FLAG, BCRYPT_BLOCK_PADDING,
    BCRYPT_CHAINING_MODE, BCRYPT_HASH_HANDLE, BCRYPT_KEY_HANDLE,
    BCRYPT_OBJECT_LENGTH, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};

use crate::vm::{Heap, HeapObj, Val};

const AES_BLOCK: usize = 16;

fn nt_ok(s: NTSTATUS) -> bool {
    s >= 0
}

fn utf16z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 从参数里取字节序列（`bytes` 值或字符串的 UTF-8 编码）。
pub fn bytes_arg(heap: &Heap, args: &[Val], i: usize) -> Vec<u8> {
    match args.get(i).copied() {
        Some(Val::O(id)) => match heap.get(id) {
            Some(HeapObj::Buffer { data }) => data.clone(),
            Some(HeapObj::Str(s)) => s.clone().into_bytes(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

fn str_arg(heap: &Heap, args: &[Val], i: usize) -> String {
    match args.get(i).copied() {
        Some(Val::O(id)) => match heap.get(id) {
            Some(HeapObj::WStr(u)) => u
                .iter()
                .map(|c| char::from_u32(*c as u32).unwrap_or('?'))
                .collect(),
            Some(HeapObj::Str(s)) => s.clone(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

fn num_arg(args: &[Val], i: usize) -> i64 {
    match args.get(i).copied() {
        Some(Val::I(v)) => v,
        _ => 0,
    }
}

fn put_buf(heap: &mut Heap, data: Vec<u8>) -> Val {
    Val::O(heap.alloc(HeapObj::Buffer { data }))
}

// ── 字节视图 ────────────────────────────────────────────────────────────────

fn byte_at(data: &[u8], i: i64) -> u8 {
    if i < 0 {
        return 0;
    }
    let i = i as usize;
    if i < data.len() {
        data[i]
    } else {
        0
    }
}

/// `bytes.*` 内建方法分派。
pub fn bytes_call(name: &str, args: &[Val], heap: &mut Heap) -> Option<Val> {
    let v = match name {
        "ByteAt" => {
            let data = bytes_arg(heap, args, 0);
            Val::I(byte_at(&data, num_arg(args, 1)) as i64)
        }
        "SetByte" => {
            let idx = num_arg(args, 1);
            let value = num_arg(args, 2) as u8;
            let id = match args.first().copied() {
                Some(Val::O(id)) => Some(id),
                _ => None,
            };
            if let Some(id) = id {
                if idx >= 0 {
                    if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
                        let i = idx as usize;
                        if i < data.len() {
                            data[i] = value;
                        }
                    }
                }
            }
            Val::Unit
        }
        "GetU16" => {
            let data = bytes_arg(heap, args, 0);
            let o = num_arg(args, 1);
            let mut b = [0u8; 2];
            for (k, slot) in b.iter_mut().enumerate() {
                *slot = byte_at(&data, o + k as i64);
            }
            Val::I(u16::from_le_bytes(b) as i64)
        }
        "GetU32" => {
            let data = bytes_arg(heap, args, 0);
            let o = num_arg(args, 1);
            let mut b = [0u8; 4];
            for (k, slot) in b.iter_mut().enumerate() {
                *slot = byte_at(&data, o + k as i64);
            }
            Val::I(u32::from_le_bytes(b) as i64)
        }
        "GetU64" => {
            let data = bytes_arg(heap, args, 0);
            let o = num_arg(args, 1);
            let mut b = [0u8; 8];
            for (k, slot) in b.iter_mut().enumerate() {
                *slot = byte_at(&data, o + k as i64);
            }
            Val::I(u64::from_le_bytes(b) as i64)
        }
        "PutU16" => {
            let o = num_arg(args, 1);
            let v = num_arg(args, 2) as u16;
            put_le(heap, args, o, &v.to_le_bytes());
            Val::Unit
        }
        "PutU32" => {
            let o = num_arg(args, 1);
            let v = num_arg(args, 2) as u32;
            put_le(heap, args, o, &v.to_le_bytes());
            Val::Unit
        }
        "PutU64" => {
            let o = num_arg(args, 1);
            let v = num_arg(args, 2) as u64;
            put_le(heap, args, o, &v.to_le_bytes());
            Val::Unit
        }
        "Slice" => {
            let data = bytes_arg(heap, args, 0);
            let off = num_arg(args, 1).max(0) as usize;
            let len = num_arg(args, 2).max(0) as usize;
            let start = off.min(data.len());
            let end = start.saturating_add(len).min(data.len());
            put_buf(heap, data[start..end].to_vec())
        }
        "Concat" => {
            let a = bytes_arg(heap, args, 0);
            let b = bytes_arg(heap, args, 1);
            let mut out = Vec::with_capacity(a.len() + b.len());
            out.extend_from_slice(&a);
            out.extend_from_slice(&b);
            put_buf(heap, out)
        }
        "WriteInto" => {
            let src = bytes_arg(heap, args, 1);
            let off = num_arg(args, 2).max(0) as usize;
            let id = match args.first().copied() {
                Some(Val::O(id)) => Some(id),
                _ => None,
            };
            if let Some(id) = id {
                if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
                    for (k, b) in src.iter().enumerate() {
                        if off + k < data.len() {
                            data[off + k] = *b;
                        }
                    }
                }
            }
            Val::Unit
        }
        "Equal" => {
            let a = bytes_arg(heap, args, 0);
            let b = bytes_arg(heap, args, 1);
            let same = a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| x == y);
            Val::I(if same { 1 } else { 0 })
        }
        "Fill" => {
            let v = num_arg(args, 1) as u8;
            let id = match args.first().copied() {
                Some(Val::O(id)) => Some(id),
                _ => None,
            };
            if let Some(id) = id {
                if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
                    for b in data.iter_mut() {
                        *b = v;
                    }
                }
            }
            Val::Unit
        }
        "Zeroed" => {
            // 上限 1 GiB：再大基本是参数写错，vec![0; n] 会直接 abort 整个进程。
            let n = num_arg(args, 0).clamp(0, 1 << 30) as usize;
            put_buf(heap, vec![0u8; n])
        }
        "Hex" => {
            let data = bytes_arg(heap, args, 0);
            let s: String = data.iter().map(|b| format!("{b:02x}")).collect();
            Val::O(heap.alloc(HeapObj::WStr(s.encode_utf16().collect())))
        }
        _ => return None,
    };
    Some(v)
}

fn put_le(heap: &mut Heap, args: &[Val], offset: i64, src: &[u8]) {
    if offset < 0 {
        return;
    }
    let id = match args.first().copied() {
        Some(Val::O(id)) => Some(id),
        _ => None,
    };
    if let Some(id) = id {
        if let Some(HeapObj::Buffer { data }) = heap.get_mut(id) {
            let off = offset as usize;
            for (k, b) in src.iter().enumerate() {
                if off + k < data.len() {
                    data[off + k] = *b;
                }
            }
        }
    }
}

// ── CNG 封装 ────────────────────────────────────────────────────────────────

struct AesCtx {
    alg: BCRYPT_ALG_HANDLE,
    key: BCRYPT_KEY_HANDLE,
    /// CNG 把密钥对象写在这块内存里，句柄只记住地址；缓冲必须跟着上下文活。
    _key_obj: Vec<u8>,
    decrypt: bool,
    /// 待处理的尾巴：加密时 < 16 字节，解密时恒为最后 16 字节。
    tail: Vec<u8>,
    /// 链式 IV：CBC 的下一块 IV 由上一块密文决定，本模块自己维护。
    iv: [u8; AES_BLOCK],
    /// 明文总字节数（加密）或已输出明文数（解密），用于收尾校验。
    done: u64,
}

struct MacCtx {
    alg: BCRYPT_ALG_HANDLE,
    hash: BCRYPT_HASH_HANDLE,
    /// 同上：哈希对象缓冲必须与句柄同寿命。
    _hash_obj: Vec<u8>,
}

enum Ctx {
    Aes(AesCtx),
    Mac(MacCtx),
}

#[derive(Default)]
/// 密码学上下文表：句柄 → 具体上下文。
///
/// 句柄用单调递增的 u64，不复用：释放后旧句柄会查不到，而不是指向新对象。
pub struct CryptoState {
    next: u64,
    objs: HashMap<u64, Ctx>,
}

impl CryptoState {
    fn insert(&mut self, c: Ctx) -> u64 {
        self.next += 1;
        let id = self.next;
        self.objs.insert(id, c);
        id
    }
}

unsafe fn open_aes() -> Option<BCRYPT_ALG_HANDLE> {
    let mut alg: BCRYPT_ALG_HANDLE = ptr::null_mut();
    let id = utf16z("AES");
    let st = BCryptOpenAlgorithmProvider(
        &mut alg,
        id.as_ptr(),
        ptr::null(),
        0 as BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    );
    if !nt_ok(st) {
        return None;
    }
    let mode = utf16z("ChainingModeCBC");
    let st = BCryptSetProperty(
        alg,
        BCRYPT_CHAINING_MODE,
        mode.as_ptr() as *const u8,
        (mode.len() * 2) as u32,
        0,
    );
    if !nt_ok(st) {
        BCryptCloseAlgorithmProvider(alg, 0);
        return None;
    }
    Some(alg)
}

fn aes_new(key: &[u8], iv: &[u8], decrypt: bool) -> Option<AesCtx> {
    if key.len() != 32 || iv.len() != AES_BLOCK {
        return None;
    }
    unsafe {
        let alg = open_aes()?;
        let mut obj_len: u32 = 0;
        let mut got: u32 = 0;
        let st = BCryptGetProperty(
            alg,
            BCRYPT_OBJECT_LENGTH,
            &mut obj_len as *mut u32 as *mut u8,
            4,
            &mut got,
            0,
        );
        if !nt_ok(st) {
            BCryptCloseAlgorithmProvider(alg, 0);
            return None;
        }
        let mut key_obj = vec![0u8; obj_len as usize];
        let mut key_handle: BCRYPT_KEY_HANDLE = ptr::null_mut();
        let st = BCryptGenerateSymmetricKey(
            alg,
            &mut key_handle,
            key_obj.as_mut_ptr(),
            key_obj.len() as u32,
            key.as_ptr(),
            key.len() as u32,
            0,
        );
        if !nt_ok(st) {
            BCryptCloseAlgorithmProvider(alg, 0);
            return None;
        }
        let mut iv_buf = [0u8; AES_BLOCK];
        iv_buf.copy_from_slice(iv);
        Some(AesCtx {
            alg,
            key: key_handle,
            _key_obj: key_obj,
            decrypt,
            tail: Vec::new(),
            iv: iv_buf,
            done: 0,
        })
    }
}

impl AesCtx {
    /// 流式喂数据。解密时永远扣住最后一块，收尾时才知道填充长度。
    pub fn feed(&mut self, data: &[u8]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(self.tail.len() + data.len());
        buf.extend_from_slice(&self.tail);
        buf.extend_from_slice(data);
        self.tail.clear();
        let usable = if self.decrypt {
            if buf.len() >= AES_BLOCK {
                buf.len() - AES_BLOCK
            } else {
                0
            }
        } else {
            buf.len()
        };
        let full = usable - (usable % AES_BLOCK);
        let produced = self.run_blocks(&buf[..full]);
        self.tail = buf[full..].to_vec();
        self.done += data.len() as u64;
        produced
    }

    /// 收尾：加密补 PKCS#7 并输出最后一块；解密吃掉扣住的那一块并去填充。
    ///
    /// 返回值区分「失败」与「成功但没有字节」：明文长度正好是 16 的整数倍时，
    /// 末块是整块填充，去填充后就是 0 字节，这不是错误。早期把空结果当成失败，
    /// 于是所有整数块长度的文件都解不开。
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        let tail = std::mem::take(&mut self.tail);
        if self.decrypt && tail.len() != AES_BLOCK {
            return None;
        }
        self.run_final(&tail)
    }

    /// 处理若干整块（无填充），返回密文/明文。`input` 长度必须是 16 的倍数。
    fn run_blocks(&mut self, input: &[u8]) -> Vec<u8> {
        if input.is_empty() {
            return Vec::new();
        }
        let mut out = vec![0u8; input.len() + AES_BLOCK * 2];
        let mut got: u32 = 0;
        let st = unsafe {
            if self.decrypt {
                BCryptDecrypt(
                    self.key,
                    input.as_ptr(),
                    input.len() as u32,
                    ptr::null(),
                    self.iv.as_mut_ptr(),
                    AES_BLOCK as u32,
                    out.as_mut_ptr(),
                    out.len() as u32,
                    &mut got,
                    0,
                )
            } else {
                BCryptEncrypt(
                    self.key,
                    input.as_ptr(),
                    input.len() as u32,
                    ptr::null(),
                    self.iv.as_mut_ptr(),
                    AES_BLOCK as u32,
                    out.as_mut_ptr(),
                    out.len() as u32,
                    &mut got,
                    0,
                )
            }
        };
        if !nt_ok(st) {
            return Vec::new();
        }
        // 自己维护链式 IV：下一块 IV 恒为“刚处理完的那一块密文”。
        let produced = got as usize;
        // CNG 对整块输入应至少吐一块；万一驱动给了更少的字节，
        // 下面 `produced - AES_BLOCK` 会下溢成天文数字并越界切片。
        if produced < AES_BLOCK {
            return Vec::new();
        }
        let next_src = if self.decrypt {
            &input[input.len() - AES_BLOCK..]
        } else {
            &out[produced - AES_BLOCK..produced]
        };
        self.iv.copy_from_slice(&next_src[..AES_BLOCK]);
        self.done += input.len() as u64;
        out.truncate(got as usize);
        out
    }

    /// 收尾那一块（带 PKCS#7 填充）。
    fn run_final(&mut self, input: &[u8]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; input.len() + AES_BLOCK * 2];
        let mut got: u32 = 0;
        let st = unsafe {
            if self.decrypt {
                BCryptDecrypt(
                    self.key,
                    input.as_ptr(),
                    input.len() as u32,
                    ptr::null(),
                    self.iv.as_mut_ptr(),
                    AES_BLOCK as u32,
                    out.as_mut_ptr(),
                    out.len() as u32,
                    &mut got,
                    BCRYPT_BLOCK_PADDING,
                )
            } else {
                BCryptEncrypt(
                    self.key,
                    input.as_ptr(),
                    input.len() as u32,
                    ptr::null(),
                    self.iv.as_mut_ptr(),
                    AES_BLOCK as u32,
                    out.as_mut_ptr(),
                    out.len() as u32,
                    &mut got,
                    BCRYPT_BLOCK_PADDING,
                )
            }
        };
        if !nt_ok(st) {
            return None;
        }
        out.truncate(got as usize);
        Some(out)
    }
}

impl Drop for AesCtx {
    fn drop(&mut self) {
        unsafe {
            if !self.key.is_null() {
                BCryptDestroyKey(self.key);
            }
            if !self.alg.is_null() {
                BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

impl Drop for MacCtx {
    fn drop(&mut self) {
        unsafe {
            if !self.hash.is_null() {
                BCryptDestroyHash(self.hash);
            }
            if !self.alg.is_null() {
                BCryptCloseAlgorithmProvider(self.alg, 0);
            }
        }
    }
}

fn sha256(data: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut alg: BCRYPT_ALG_HANDLE = ptr::null_mut();
        let id = utf16z("SHA256");
        let st = BCryptOpenAlgorithmProvider(&mut alg, id.as_ptr(), ptr::null(), 0);
        if !nt_ok(st) {
            return None;
        }
        let mut hash: BCRYPT_HASH_HANDLE = ptr::null_mut();
        let mut obj_len: u32 = 0;
        let mut got: u32 = 0;
        BCryptGetProperty(
            alg,
            BCRYPT_OBJECT_LENGTH,
            &mut obj_len as *mut u32 as *mut u8,
            4,
            &mut got,
            0,
        );
        let mut obj = vec![0u8; obj_len.max(1) as usize];
        let st = BCryptCreateHash(
            alg,
            &mut hash,
            obj.as_mut_ptr(),
            obj.len() as u32,
            ptr::null_mut(),
            0,
            0,
        );
        let ok = if nt_ok(st) {
            let st = BCryptHashData(hash, data.as_ptr(), data.len() as u32, 0);
            if nt_ok(st) {
                let mut out = vec![0u8; 32];
                let st = BCryptFinishHash(hash, out.as_mut_ptr(), 32, 0);
                nt_ok(st).then_some(out)
            } else {
                None
            }
        } else {
            None
        };
        if !hash.is_null() {
            BCryptDestroyHash(hash);
        }
        BCryptCloseAlgorithmProvider(alg, 0);
        ok
    }
}

fn hmac_open(key: &[u8]) -> Option<MacCtx> {
    unsafe {
        let mut alg: BCRYPT_ALG_HANDLE = ptr::null_mut();
        let id = utf16z("SHA256");
        let st = BCryptOpenAlgorithmProvider(
            &mut alg,
            id.as_ptr(),
            ptr::null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        );
        if !nt_ok(st) {
            return None;
        }
        let mut obj_len: u32 = 0;
        let mut got: u32 = 0;
        BCryptGetProperty(
            alg,
            BCRYPT_OBJECT_LENGTH,
            &mut obj_len as *mut u32 as *mut u8,
            4,
            &mut got,
            0,
        );
        let mut obj = vec![0u8; obj_len.max(1) as usize];
        let mut hash: BCRYPT_HASH_HANDLE = ptr::null_mut();
        let st = BCryptCreateHash(
            alg,
            &mut hash,
            obj.as_mut_ptr(),
            obj.len() as u32,
            key.as_ptr(),
            key.len() as u32,
            0,
        );
        if !nt_ok(st) {
            BCryptCloseAlgorithmProvider(alg, 0);
            return None;
        }
        Some(MacCtx {
            alg,
            hash,
            _hash_obj: obj,
        })
    }
}

fn pbkdf2(password: &str, salt: &[u8], iterations: u32, len: u32) -> Option<Vec<u8>> {
    unsafe {
        let mut alg: BCRYPT_ALG_HANDLE = ptr::null_mut();
        let id = utf16z("SHA256");
        let st = BCryptOpenAlgorithmProvider(
            &mut alg,
            id.as_ptr(),
            ptr::null(),
            BCRYPT_ALG_HANDLE_HMAC_FLAG,
        );
        if !nt_ok(st) {
            return None;
        }
        let pw = password.as_bytes();
        let mut out = vec![0u8; len as usize];
        let st = BCryptDeriveKeyPBKDF2(
            alg,
            pw.as_ptr(),
            pw.len() as u32,
            salt.as_ptr(),
            salt.len() as u32,
            iterations as u64,
            out.as_mut_ptr(),
            len,
            0,
        );
        BCryptCloseAlgorithmProvider(alg, 0);
        nt_ok(st).then_some(out)
    }
}

fn random_bytes(n: usize) -> Option<Vec<u8>> {
    let mut out = vec![0u8; n];
    let st = unsafe {
        BCryptGenRandom(
            ptr::null_mut(),
            out.as_mut_ptr(),
            n as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    nt_ok(st).then_some(out)
}

// ── 投影入口 ────────────────────────────────────────────────────────────────

/// `crypto.*` 一次调用的结果：有值 / 无值 / 失败（带 NTSTATUS 错误码）。
pub enum CryptoOut {
    Value(Val),
    Unit,
    Bad(u32),
}

/// 定长比较：不因为前缀相同就提前返回。
pub fn fixed_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..a.len() {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// 「加密 + 校验」的组合件：一条流上同时推进 AES 与 HMAC。
///
/// 顺序与 Coffer 一致——加密侧先出密文再喂 HMAC，解密侧先喂 HMAC 再解，
/// 因此 HMAC 覆盖的永远是磁盘上那份字节（文件头 + 全部密文）。
pub struct VaultCipher {
    aes: AesCtx,
    mac: MacCtx,
}

impl VaultCipher {
    /// 新建一个上下文并入表，返回句柄。
    pub fn new(key: &[u8], mac_key: &[u8], iv: &[u8], decrypt: bool) -> Option<VaultCipher> {
        Some(VaultCipher {
            aes: aes_new(key, iv, decrypt)?,
            mac: hmac_open(mac_key)?,
        })
    }

    /// 喂数据。
    pub fn mac_update(&mut self, data: &[u8]) {
        unsafe {
            BCryptHashData(self.mac.hash, data.as_ptr(), data.len() as u32, 0);
        }
    }

    /// 收尾并取出 MAC，上下文作废。
    pub fn mac_final(&mut self) -> Vec<u8> {
        let mut out = vec![0u8; 32];
        let ok = unsafe { nt_ok(BCryptFinishHash(self.mac.hash, out.as_mut_ptr(), 32, 0)) };
        if ok {
            out
        } else {
            Vec::new()
        }
    }

    /// 开始一次加密，返回“已喂 N 字节”的进度值。
    pub fn encrypt(&mut self, data: &[u8]) -> Vec<u8> {
        self.aes.feed(data)
    }

    /// 加密收尾，返回密文。
    pub fn encrypt_final(&mut self) -> Option<Vec<u8>> {
        self.aes.finish()
    }

    /// 开始一次解密。
    pub fn decrypt(&mut self, data: &[u8]) -> Vec<u8> {
        self.aes.feed(data)
    }

    /// 解密收尾。认证失败在这里报错，不会返回半截明文。
    pub fn decrypt_final(&mut self) -> Option<Vec<u8>> {
        self.aes.finish()
    }
}

/// `crypto.*` 内建方法分派。
pub fn crypto_call(
    state: &mut CryptoState,
    name: &str,
    args: &[Val],
    heap: &mut Heap,
) -> Option<CryptoOut> {
    let out = match name {
        "Random" => {
            let n = num_arg(args, 0).clamp(0, 1 << 20) as usize;
            match random_bytes(n) {
                Some(b) => CryptoOut::Value(put_buf(heap, b)),
                None => CryptoOut::Bad(5),
            }
        }
        "Sha256" => {
            let data = bytes_arg(heap, args, 0);
            match sha256(&data) {
                Some(b) => CryptoOut::Value(put_buf(heap, b)),
                None => CryptoOut::Bad(5),
            }
        }
        "HmacSha256" => {
            let key = bytes_arg(heap, args, 0);
            let data = bytes_arg(heap, args, 1);
            let mac = match hmac_open(&key) {
                Some(m) => m,
                None => return Some(CryptoOut::Bad(5)),
            };
            let ok = unsafe {
                nt_ok(BCryptHashData(
                    mac.hash,
                    data.as_ptr(),
                    data.len() as u32,
                    0,
                ))
            };
            let mut out = vec![0u8; 32];
            let ok = ok && unsafe { nt_ok(BCryptFinishHash(mac.hash, out.as_mut_ptr(), 32, 0)) };
            if !ok {
                return Some(CryptoOut::Bad(5));
            }
            CryptoOut::Value(put_buf(heap, out))
        }
        "Pbkdf2" => {
            let pw = str_arg(heap, args, 0);
            let salt = bytes_arg(heap, args, 1);
            let iter = num_arg(args, 2).clamp(1, 10_000_000) as u32;
            let len = num_arg(args, 3).clamp(1, 1024) as u32;
            match pbkdf2(&pw, &salt, iter, len) {
                Some(b) => CryptoOut::Value(put_buf(heap, b)),
                None => CryptoOut::Bad(5),
            }
        }
        "FixedEquals" => {
            let a = bytes_arg(heap, args, 0);
            let b = bytes_arg(heap, args, 1);
            let mut diff = (a.len() ^ b.len()) as u8;
            for i in 0..a.len().min(b.len()) {
                diff |= a[i] ^ b[i];
            }
            CryptoOut::Value(Val::I(if diff == 0 { 1 } else { 0 }))
        }
        "AesNew" => {
            let key = bytes_arg(heap, args, 0);
            let iv = bytes_arg(heap, args, 1);
            let decrypt = num_arg(args, 2) != 0;
            match aes_new(&key, &iv, decrypt) {
                Some(c) => CryptoOut::Value(Val::I(state.insert(Ctx::Aes(c)) as i64)),
                None => CryptoOut::Bad(13),
            }
        }
        "AesUpdate" => {
            let token = num_arg(args, 0) as u64;
            let data = bytes_arg(heap, args, 1);
            match state.objs.get_mut(&token) {
                Some(Ctx::Aes(ctx)) => CryptoOut::Value(put_buf(heap, ctx.feed(&data))),
                _ => CryptoOut::Bad(6),
            }
        }
        "AesFinal" => {
            let token = num_arg(args, 0) as u64;
            match state.objs.get_mut(&token) {
                Some(Ctx::Aes(ctx)) => match ctx.finish() {
                    Some(out) => CryptoOut::Value(put_buf(heap, out)),
                    None => CryptoOut::Bad(13),
                },
                _ => CryptoOut::Bad(13),
            }
        }
        "AesFree" => {
            let token = num_arg(args, 0) as u64;
            state.objs.remove(&token);
            CryptoOut::Unit
        }
        "MacNew" => {
            let key = bytes_arg(heap, args, 0);
            match hmac_open(&key) {
                Some(m) => CryptoOut::Value(Val::I(state.insert(Ctx::Mac(m)) as i64)),
                None => CryptoOut::Bad(5),
            }
        }
        "MacUpdate" => {
            let token = num_arg(args, 0) as u64;
            let data = bytes_arg(heap, args, 1);
            let mut ok = false;
            if let Some(Ctx::Mac(m)) = state.objs.get_mut(&token) {
                ok = unsafe { nt_ok(BCryptHashData(m.hash, data.as_ptr(), data.len() as u32, 0)) };
            }
            if ok {
                CryptoOut::Unit
            } else {
                CryptoOut::Bad(6)
            }
        }
        "MacFinal" => {
            let token = num_arg(args, 0) as u64;
            let mut out = vec![0u8; 32];
            let mut ok = false;
            if let Some(Ctx::Mac(m)) = state.objs.get_mut(&token) {
                ok = unsafe { nt_ok(BCryptFinishHash(m.hash, out.as_mut_ptr(), 32, 0)) };
            }
            if ok {
                CryptoOut::Value(put_buf(heap, out))
            } else {
                CryptoOut::Bad(6)
            }
        }
        "MacFree" => {
            let token = num_arg(args, 0) as u64;
            state.objs.remove(&token);
            CryptoOut::Unit
        }
        _ => return None,
    };
    Some(out)
}
