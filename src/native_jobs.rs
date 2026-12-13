//! 后台作业与文件系统原语。
//!
//! 为什么作业在 host 侧：Penumbra 的 VM 是单线程解释器，堆与栈都不是线程安全的，
//! 把 VM 回调搬到工作线程上执行会同时破坏 VERDICT 的账本与帧。所以分工和 C# 侧
//! 一样清楚——界面线程只跑 VM，字节搬运与密码学在一条独立的工作线程上，
//! 双方只通过窗口消息交接进度与结果。
//!
//! 作业类型与 Coffer 的 JobQueue 一一对应：加密、解密、打包、解包；进度按
//! 0–100 的百分比回发，取消用每作业一个原子标志，检查点落在每 1 MiB 块之前。

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
};
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::vm::{Heap, HeapObj, Val};

/// 作业消息号：与 .pnb 侧约定，落在 WM_APP 区段。
pub const WM_JOB_PROGRESS: u32 = 0x8001;
/// 后台任务向窗口投递的“进度”消息号（`WM_APP+n`，与用户消息不冲突）。
pub const WM_JOB_PHASE: u32 = 0x8002;
/// 后台任务向窗口投递的“完成”消息号。
pub const WM_JOB_DONE: u32 = 0x8003;

/// 阶段：准备中（校验路径、算大小）。
pub const PHASE_PROCESSING: isize = 1;
/// 阶段：处理中。
pub const PHASE_VERIFYING: isize = 2;
/// 阶段：收尾（刷盘、改时间戳、删临时文件）。
pub const PHASE_FINALIZING: isize = 3;

/// 任务状态：排队。
pub const S_OK: isize = 0;
/// 任务状态：运行中。
pub const S_IO: isize = 1;
/// 任务状态：已完成。
pub const S_CRYPTO: isize = 2;
/// 任务状态：已取消（用户点了取消，或窗口关了）。
pub const S_CORRUPT: isize = 4;
/// 任务状态：失败（错误码在任务表里）。
pub const S_CANCELLED: isize = 5;
/// 任务状态：暂停。
pub const S_UNSAFE: isize = 8;
/// 任务状态：已销毁，可以回收槽位。
pub const S_EXPIRED: isize = 9;

const CHUNK: usize = 1024 * 1024;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn post(hwnd: isize, msg: u32, wp: usize, lp: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        PostMessageW(hwnd as _, msg, wp, lp);
    }
}

/// 原子替换：目标已存在时覆盖，写穿到磁盘。
pub fn replace_file(from: &str, to: &str) -> bool {
    let f = wide(from);
    let t = wide(to);
    unsafe {
        MoveFileExW(
            f.as_ptr(),
            t.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        ) != 0
    }
}

/// 查询路径所在卷的可用空间（字节）。取不到时返回 0，调用方据此决定是否跳过检查。
pub fn disk_free(dir: &str) -> u64 {
    let mut free: u64 = 0;
    let d = wide(dir);
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            d.as_ptr(),
            &mut free as *mut u64,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        0
    } else {
        free
    }
}

// ── 作业定义 ────────────────────────────────────────────────────────────────

struct VaultJob {
    encrypt: bool,
    hwnd: isize,
    id: u64,
    header: Vec<u8>,
    key: Vec<u8>,
    mac_key: Vec<u8>,
    iv: Vec<u8>,
    src: String,
    tmp: String,
    fin: String,
    /// 加密：明文长度；解密：密文长度。
    span: u64,
    tag: Vec<u8>,
    /// 许可到期（Unix 毫秒）。`has_expiry` 为假时忽略。
    expiry_ms: i64,
    has_expiry: bool,
}

struct ZipJob {
    pack: bool,
    hwnd: isize,
    id: u64,
    from: String,
    to: String,
    /// 解包时是否覆盖同名文件；假则自动改名（`a (1).txt`）。
    overwrite: bool,
}

enum Job {
    Vault(VaultJob),
    Zip(ZipJob),
}

impl Job {
    fn set_id(&mut self, id: u64) {
        match self {
            Job::Vault(j) => j.id = id,
            Job::Zip(j) => j.id = id,
        }
    }

    fn id(&self) -> u64 {
        match self {
            Job::Vault(j) => j.id,
            Job::Zip(j) => j.id,
        }
    }
}

struct Request {
    job: Job,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
/// 后台任务管理器：一条工作线程 + 任务表。
///
/// 只有一个工作线程，任务按提交顺序串行执行：加解密本来就是 IO 密集，
/// 多线程只会让磁盘更颠簸，还会让“取消”的语义变复杂。
pub struct Jobs {
    tx: Option<Sender<Request>>,
    cancel: HashMap<u64, Arc<AtomicBool>>,
    state: Arc<std::sync::Mutex<HashMap<u64, isize>>>,
    next: Arc<AtomicU64>,
}

impl Jobs {
    fn ensure_worker(&mut self) {
        if self.tx.is_some() {
            return;
        }
        let (tx, rx): (Sender<Request>, Receiver<Request>) = mpsc::channel();
        let state = self.state.clone();
        std::thread::Builder::new()
            .name("pnb-vault-worker".into())
            .spawn(move || worker(rx, state))
            .expect("worker thread");
        self.tx = Some(tx);
    }

    fn submit(&mut self, mut job: Job) -> u64 {
        self.ensure_worker();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        job.set_id(id);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel.insert(id, cancel.clone());
        if let Ok(mut map) = self.state.lock() {
            map.insert(id, -1);
        }
        let req = Request { job, cancel };
        if let Some(tx) = &self.tx {
            if tx.send(req).is_err() {
                return 0;
            }
        }
        id
    }

    fn status(&self, id: u64) -> isize {
        match self.state.lock() {
            Ok(map) => map.get(&id).copied().unwrap_or(S_IO),
            Err(_) => S_IO,
        }
    }

    fn cancel(&mut self, id: u64) {
        if let Some(flag) = self.cancel.get(&id) {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

fn worker(rx: Receiver<Request>, state: Arc<std::sync::Mutex<HashMap<u64, isize>>>) {
    while let Ok(req) = rx.recv() {
        let id = req.job.id();
        let status = match req.job {
            Job::Vault(job) => {
                let hwnd = job.hwnd;
                let status = run_vault(job, &req.cancel);
                post(hwnd, WM_JOB_DONE, id as usize, status);
                status
            }
            Job::Zip(job) => {
                let hwnd = job.hwnd;
                let status = run_zip(job, &req.cancel);
                post(hwnd, WM_JOB_DONE, id as usize, status);
                status
            }
        };
        // 无窗口的批处理靠状态表轮询，窗口程序可以完全只看消息。
        if let Ok(mut map) = state.lock() {
            map.insert(id, status);
        }
    }
}

fn report(hwnd: isize, id: u64, done: u64, total: u64) {
    let pct = if total == 0 {
        100
    } else {
        ((done as u128 * 100) / total as u128) as isize
    };
    post(hwnd, WM_JOB_PROGRESS, id as usize, pct);
}

fn run_vault(job: VaultJob, cancel: &AtomicBool) -> isize {
    let mut ctx = match crate::native_crypto::VaultCipher::new(
        &job.key,
        &job.mac_key,
        &job.iv,
        !job.encrypt,
    ) {
        Some(c) => c,
        None => return S_CRYPTO,
    };

    let mut input = match File::open(&job.src) {
        Ok(f) => f,
        Err(_) => return S_IO,
    };
    if !job.encrypt
        && input.seek(SeekFrom::Start(job.header.len() as u64)).is_err() {
            return S_IO;
        }
    // 目标目录不存在就先建出来：调用方只该关心“写到哪个文件”，
    // 目录层级属于作业自己的落盘细节（原版 Coffer 同样在写盘前 EnsureDirectory）。
    if let Some(parent) = Path::new(&job.tmp).parent() {
        if !parent.as_os_str().is_empty() {
            let _ = fs::create_dir_all(parent);
        }
    }
    let mut output = match File::create(&job.tmp) {
        Ok(f) => f,
        Err(_) => return S_IO,
    };

    post(job.hwnd, WM_JOB_PHASE, job.id as usize, PHASE_PROCESSING);
    if job.encrypt
        && output.write_all(&job.header).is_err() {
            return S_IO;
        }
    // HMAC 覆盖文件头 + 全部密文：两侧都先把头部喂进去。
    ctx.mac_update(&job.header);

    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;
    while done < job.span {
        if cancel.load(Ordering::Relaxed) {
            let _ = fs::remove_file(&job.tmp);
            return S_CANCELLED;
        }
        let want = ((job.span - done) as usize).min(CHUNK);
        let got = match input.read(&mut buf[..want]) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return S_IO,
        };
        done += got as u64;
        let out = if job.encrypt {
            // 先加密再喂 HMAC：与 Coffer 的“先加密后校验”一致。
            let enc = ctx.encrypt(&buf[..got]);
            ctx.mac_update(&enc);
            enc
        } else {
            ctx.mac_update(&buf[..got]);
            ctx.decrypt(&buf[..got])
        };
        if output.write_all(&out).is_err() {
            return S_IO;
        }
        report(job.hwnd, job.id, done, job.span);
    }

    if done != job.span {
        let _ = fs::remove_file(&job.tmp);
        return S_CORRUPT;
    }

    if job.encrypt {
        // 空尾巴是合法的：明文长度是 16 的整数倍时，收尾输出就是整块填充。
        let tail = match ctx.encrypt_final() {
            Some(t) => t,
            None => return S_CRYPTO,
        };
        ctx.mac_update(&tail);
        if output.write_all(&tail).is_err() {
            return S_IO;
        }
        post(job.hwnd, WM_JOB_PHASE, job.id as usize, PHASE_FINALIZING);
        let tag = ctx.mac_final();
        if tag.len() != 32 || output.write_all(&tag).is_err() {
            return S_CRYPTO;
        }
    } else {
        // 同理：去填充后可以是 0 字节，只有当密钥/IV 或密文本身出错时才是 None。
        let tail = match ctx.decrypt_final() {
            Some(t) => t,
            None => {
                let _ = fs::remove_file(&job.tmp);
                return S_CORRUPT;
            }
        };
        if output.write_all(&tail).is_err() {
            return S_IO;
        }
        post(job.hwnd, WM_JOB_PHASE, job.id as usize, PHASE_VERIFYING);
        let tag = ctx.mac_final();
        if std::env::var("PNB_JOB_DEBUG").is_ok() {
            eprintln!(
                "decrypt mac: computed_len={} stored_len={} span={} header={}",
                tag.len(),
                job.tag.len(),
                job.span,
                job.header.len()
            );
        }
        if tag.len() != job.tag.len() || !crate::native_crypto::fixed_eq(&tag, &job.tag) {
            let _ = fs::remove_file(&job.tmp);
            return S_CORRUPT;
        }
        // 完整性过了才判许可时间：密码错的人不该从提示里看出文件是否过期。
        if job.has_expiry {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            if now > job.expiry_ms {
                let _ = fs::remove_file(&job.tmp);
                return S_EXPIRED;
            }
        }
    }

    if output.flush().is_err() {
        return S_IO;
    }
    drop(output);
    if !replace_file(&job.tmp, &job.fin) {
        let _ = fs::remove_file(&job.tmp);
        return S_IO;
    }
    post(job.hwnd, WM_JOB_PROGRESS, job.id as usize, 100);
    S_OK
}

fn run_zip(job: ZipJob, cancel: &AtomicBool) -> isize {
    let hwnd = job.hwnd;
    let id = job.id;
    let mut cb = |done: u64, total: u64| report(hwnd, id, done, total);
    let result = if job.pack {
        crate::native_zip::pack(&job.from, &job.to, cancel, &mut cb)
    } else {
        crate::native_zip::unpack(&job.from, &job.to, job.overwrite, cancel, &mut cb)
    };
    match result {
        Ok(()) => {
            post(hwnd, WM_JOB_PROGRESS, id as usize, 100);
            S_OK
        }
        Err(code) => match code {
            crate::native_zip::E_IO => S_IO,
            crate::native_zip::E_FORMAT => S_CORRUPT,
            crate::native_zip::E_CANCELLED => S_CANCELLED,
            crate::native_zip::E_UNSAFE => S_UNSAFE,
            _ => S_IO,
        },
    }
}

// ── 投影入口 ────────────────────────────────────────────────────────────────

fn bytes_arg(heap: &Heap, args: &[Val], i: usize) -> Vec<u8> {
    crate::native_crypto::bytes_arg(heap, args, i)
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

fn put_str(heap: &mut Heap, s: &str) -> Val {
    Val::O(heap.alloc(HeapObj::WStr(s.encode_utf16().collect())))
}

/// `jobs.*` 内建调用的结果。
pub enum FsOut {
    Value(Val),
    Unit,
    Bad(u32),
}

/// `jobs.*` 内建方法分派。未知名字返回 `None`。
pub fn jobs_call(jobs: &mut Jobs, name: &str, args: &[Val], heap: &mut Heap) -> Option<FsOut> {
    let out = match name {
        "Encrypt" => {
            let job = VaultJob {
                encrypt: true,
                hwnd: num_arg(args, 0) as isize,
                id: 0,
                header: bytes_arg(heap, args, 1),
                key: bytes_arg(heap, args, 2),
                mac_key: bytes_arg(heap, args, 3),
                iv: bytes_arg(heap, args, 4),
                src: str_arg(heap, args, 5),
                tmp: str_arg(heap, args, 6),
                fin: str_arg(heap, args, 7),
                span: num_arg(args, 8) as u64,
                tag: Vec::new(),
                expiry_ms: 0,
                has_expiry: false,
            };
            let id = jobs.submit(Job::Vault(job));
            FsOut::Value(Val::I(id as i64))
        }
        "Decrypt" => {
            let job = VaultJob {
                encrypt: false,
                hwnd: num_arg(args, 0) as isize,
                id: 0,
                header: bytes_arg(heap, args, 1),
                key: bytes_arg(heap, args, 2),
                mac_key: bytes_arg(heap, args, 3),
                iv: bytes_arg(heap, args, 4),
                src: str_arg(heap, args, 5),
                tmp: str_arg(heap, args, 6),
                fin: str_arg(heap, args, 7),
                span: num_arg(args, 8) as u64,
                tag: bytes_arg(heap, args, 9),
                expiry_ms: num_arg(args, 10),
                has_expiry: num_arg(args, 11) != 0,
            };
            let id = jobs.submit(Job::Vault(job));
            FsOut::Value(Val::I(id as i64))
        }
        "ZipPack" => {
            let job = ZipJob {
                pack: true,
                hwnd: num_arg(args, 0) as isize,
                id: 0,
                from: str_arg(heap, args, 1),
                to: str_arg(heap, args, 2),
                overwrite: false,
            };
            FsOut::Value(Val::I(jobs.submit(Job::Zip(job)) as i64))
        }
        "ZipUnpack" => {
            let job = ZipJob {
                pack: false,
                hwnd: num_arg(args, 0) as isize,
                id: 0,
                from: str_arg(heap, args, 1),
                to: str_arg(heap, args, 2),
                overwrite: num_arg(args, 3) != 0,
            };
            FsOut::Value(Val::I(jobs.submit(Job::Zip(job)) as i64))
        }
        "Cancel" => {
            jobs.cancel(num_arg(args, 0) as u64);
            FsOut::Unit
        }
        "Status" => FsOut::Value(Val::I(jobs.status(num_arg(args, 0) as u64) as i64)),
        "DiskFree" => {
            let dir = str_arg(heap, args, 0);
            FsOut::Value(Val::I(disk_free(&dir) as i64))
        }
        "Replace" => {
            let from = str_arg(heap, args, 0);
            let to = str_arg(heap, args, 1);
            FsOut::Value(Val::I(if replace_file(&from, &to) {
                S_OK as i64
            } else {
                S_IO as i64
            }))
        }
        "MakeDir" => {
            let dir = str_arg(heap, args, 0);
            let ok = fs::create_dir_all(Path::new(&dir)).is_ok();
            FsOut::Value(Val::I(if ok { 0 } else { S_IO as i64 }))
        }
        "RemoveTree" => {
            let dir = str_arg(heap, args, 0);
            let p = Path::new(&dir);
            let ok = if p.is_dir() {
                fs::remove_dir_all(p).is_ok()
            } else if p.exists() {
                fs::remove_file(p).is_ok()
            } else {
                true
            };
            FsOut::Value(Val::I(if ok { 0 } else { S_IO as i64 }))
        }
        "ListFiles" => {
            let dir = str_arg(heap, args, 0);
            let mut names: Vec<String> = Vec::new();
            if let Ok(rd) = fs::read_dir(&dir) {
                for item in rd.flatten() {
                    if let Some(name) = item.file_name().to_str() {
                        names.push(name.to_string());
                    }
                }
            }
            names.sort();
            FsOut::Value(put_str(heap, &names.join("\n")))
        }
        "ZipList" => {
            let zip = str_arg(heap, args, 0);
            match crate::native_zip::list(&zip) {
                Ok(names) => FsOut::Value(put_str(heap, &names.join("\n"))),
                Err(_) => FsOut::Bad(87),
            }
        }
        "Stat" => {
            // 0 = 不存在，1 = 文件，2 = 目录
            let path = str_arg(heap, args, 0);
            let p = Path::new(&path);
            let kind = if p.is_dir() {
                2
            } else if p.is_file() {
                1
            } else {
                0
            };
            FsOut::Value(Val::I(kind))
        }
        "Size" => {
            let path = str_arg(heap, args, 0);
            let n = fs::metadata(&path).map(|m| m.len()).unwrap_or(0) as i64;
            FsOut::Value(Val::I(n))
        }
        "Delete" => {
            let path = str_arg(heap, args, 0);
            let ok = fs::remove_file(&path).is_ok() || !Path::new(&path).exists();
            FsOut::Value(Val::I(if ok { 0 } else { S_IO as i64 }))
        }
        _ => return None,
    };
    Some(out)
}
