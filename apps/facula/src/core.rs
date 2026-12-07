//! Facula 核心：一个刻意做小的版本管理模型。
//!
//! 只有四样东西：内容寻址的对象库、按时间编号的快照、快照之间的差异、
//! 以及一条线性历史。没有暂存区、没有索引、没有引用图——`save` 就是把工作区
//! 现在的样子拍一张照，`restore` 就是把某张照片贴回去。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DIR: &str = ".facula";
const SKIP_DIRS: &[&str] = &[
    ".facula",
    ".git",
    ".svn",
    "target",
    "node_modules",
    "__pycache__",
    ".venv",
    ".idea",
    ".vs",
    "build",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Added,
    Modified,
    Deleted,
}

impl Kind {
    pub fn tag(self) -> &'static str {
        match self {
            Kind::Added => "A",
            Kind::Modified => "M",
            Kind::Deleted => "D",
        }
    }
    pub fn zh(self) -> &'static str {
        match self {
            Kind::Added => "新增",
            Kind::Modified => "修改",
            Kind::Deleted => "删除",
        }
    }
}

/// 快照里的一行：路径 → 内容哈希 + 字节数
#[derive(Clone)]
pub struct Entry {
    pub hash: String,
    pub size: u64,
}

#[derive(Clone)]
pub struct Snapshot {
    pub id: String,
    pub time: u64,
    pub parent: Option<String>,
    pub label: Option<String>,
    pub msg: String,
    /// 是不是 restore 之前那张保护性快照。老快照没有这行，按 false 读。
    pub auto: bool,
    pub entries: BTreeMap<String, Entry>,
}

/// 一次扫描的结果：读到的文件，以及读不了的（被占用、没权限）。
pub struct Scan {
    pub files: BTreeMap<String, (Vec<u8>, String)>,
    pub unreadable: Vec<String>,
}

/// 拍快照的结果：新快照本身，外加这次没读进去的文件。
pub struct SaveReport {
    pub snap: Snapshot,
    pub unreadable: Vec<String>,
}

/// 工作区相对最新快照的变更清单：(路径, 变更类型)
pub type StatusList = Vec<(String, Kind)>;

pub struct Repo {
    pub root: PathBuf,
}

/// restore 的结果：保护性快照 id、实际写回的文件数、想删却删不掉的文件。
pub struct RestoreReport {
    pub guard: String,
    pub written: usize,
    pub stuck: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// FNV-1a 64：够快，且我们只用它给内容起名，不做安全承诺
fn hash_bytes(b: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x1000_0000_01b3);
    }
    // 混进长度，避免同前缀的截断碰撞在直觉上难查
    h ^= b.len() as u64;
    h = h.wrapping_mul(0x1000_0000_01b3);
    format!("{h:016x}")
}

/// 本机相对 UTC 的秒偏移（不引时区库：问一次系统，缓存住）。
pub fn local_offset_secs() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(query_offset)
}

#[cfg(windows)]
fn query_offset() -> i64 {
    #[repr(C)]
    struct SysTime {
        year: u16,
        month: u16,
        dow: u16,
        day: u16,
        hour: u16,
        min: u16,
        sec: u16,
        ms: u16,
    }
    #[repr(C)]
    struct TzInfo {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: SysTime,
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: SysTime,
        daylight_bias: i32,
    }
    extern "system" {
        fn GetTimeZoneInformation(tz: *mut TzInfo) -> u32;
    }
    unsafe {
        let mut tz: TzInfo = std::mem::zeroed();
        let state = GetTimeZoneInformation(&mut tz);
        let extra = if state == 2 {
            tz.daylight_bias
        } else {
            tz.standard_bias
        };
        -((tz.bias + extra) as i64) * 60
    }
}

#[cfg(not(windows))]
fn query_offset() -> i64 {
    0
}

pub fn fmt_time(t: u64) -> String {
    // 显示成本地钟点。时间戳本身存 UTC 秒，只在显示时加本机时区偏移。
    let secs = t as i64 + local_offset_secs();
    let secs = if secs < 0 { 0 } else { secs as u64 };
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let (h, mi, s) = (rem / 3600, (rem % 3600) / 60, rem % 60);
    // 从 1970-01-01 起算的民用历
    let mut y = 1970i64;
    let mut d = days as i64;
    loop {
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let len = if leap { 366 } else { 365 };
        if d < len {
            break;
        }
        d -= len;
        y += 1;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let mlen = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let mut m = 0usize;
    while m < 12 && d >= mlen[m] {
        d -= mlen[m];
        m += 1;
    }
    format!(
        "{y:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        m + 1,
        d + 1,
        h,
        mi,
        s
    )
}

impl Repo {
    pub fn at(root: impl Into<PathBuf>) -> Repo {
        Repo { root: root.into() }
    }

    /// 从任意子目录向上找 .facula
    pub fn find(start: &Path) -> Option<Repo> {
        let mut cur = Some(start.to_path_buf());
        while let Some(p) = cur {
            if p.join(DIR).is_dir() {
                return Some(Repo { root: p });
            }
            cur = p.parent().map(|x| x.to_path_buf());
        }
        None
    }

    pub fn meta(&self) -> PathBuf {
        self.root.join(DIR)
    }

    pub fn exists(&self) -> bool {
        self.meta().is_dir()
    }

    pub fn init(&self) -> Result<(), String> {
        let m = self.meta();
        for d in ["objects", "snapshots"] {
            fs::create_dir_all(m.join(d)).map_err(|e| format!("建目录失败：{e}"))?;
        }
        let log = m.join("log");
        if !log.exists() {
            fs::write(&log, "# facula 历史：id|parent|time|label|msg|count\n")
                .map_err(|e| format!("写日志失败：{e}"))?;
        }
        let ignore = self.root.join(".faculaignore");
        if !ignore.exists() {
            let _ = fs::write(
                &ignore,
                "# 每行一个规则：以 / 结尾表示目录前缀，其余按路径子串匹配\n*.log\n",
            );
        }
        Ok(())
    }

    fn ignore_rules(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Ok(txt) = fs::read_to_string(self.root.join(".faculaignore")) {
            for line in txt.lines() {
                let l = line.trim();
                if l.is_empty() || l.starts_with('#') {
                    continue;
                }
                out.push(l.to_string());
            }
        }
        out
    }

    fn ignored(&self, rel: &str, rules: &[String]) -> bool {
        for r in rules {
            if let Some(dir) = r.strip_suffix('/') {
                if rel == dir
                    || rel.starts_with(&format!("{dir}/"))
                    || rel.contains(&format!("/{dir}/"))
                {
                    return true;
                }
            } else if let Some(suffix) = r.strip_prefix("*.") {
                if rel.ends_with(&format!(".{suffix}")) {
                    return true;
                }
            } else if rel.contains(r.as_str()) {
                return true;
            }
        }
        false
    }

    /// 扫工作区，返回 路径 → (字节, 哈希)。路径一律用 / 分隔，跨平台一致。
    /// 读不了的文件（被别的程序独占、没权限）单独列在 unreadable 里，
    /// 不许悄悄当它不存在：那样 save 会少收一个文件，status 还会说它被删了。
    pub fn scan(&self) -> Result<Scan, String> {
        let rules = self.ignore_rules();
        let mut out = BTreeMap::new();
        let mut unreadable = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            let rd = match fs::read_dir(&dir) {
                Ok(r) => r,
                Err(_) => continue,
            };
            for ent in rd.flatten() {
                let p = ent.path();
                let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
                if name.is_empty() {
                    continue;
                }
                let rel = p
                    .strip_prefix(&self.root)
                    .map(|x| x.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                if SKIP_DIRS.contains(&name) || rel == ".faculaignore" || self.ignored(&rel, &rules)
                {
                    continue;
                }
                // DirEntry::metadata 不跟随链接：符号链接与目录联接在这里就是"既不是目录也不是文件"，
                // 直接跳过，不会顺着联接把仓库自己扫进坑里。
                let meta = match ent.metadata() {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if meta.is_dir() {
                    stack.push(p);
                } else if meta.is_file() {
                    let mut buf = Vec::new();
                    match fs::File::open(&p).and_then(|mut f| f.read_to_end(&mut buf)) {
                        Ok(_) => {
                            let h = hash_bytes(&buf);
                            out.insert(rel, (buf, h));
                        }
                        Err(_) => unreadable.push(rel),
                    }
                }
            }
        }
        Ok(Scan {
            files: out,
            unreadable,
        })
    }

    fn obj_path(&self, hash: &str) -> PathBuf {
        let (a, b) = hash.split_at(2);
        self.meta().join("objects").join(a).join(b)
    }

    fn put_object(&self, hash: &str, data: &[u8]) -> Result<(), String> {
        let p = self.obj_path(hash);
        if p.exists() {
            return Ok(());
        }
        if let Some(par) = p.parent() {
            fs::create_dir_all(par).map_err(|e| format!("建对象目录失败：{e}"))?;
        }
        fs::write(&p, data).map_err(|e| format!("写对象失败：{e}"))
    }

    pub fn get_object(&self, hash: &str) -> Result<Vec<u8>, String> {
        if hash.len() < 3 {
            return Err("对象名不合法".into());
        }
        fs::read(self.obj_path(hash)).map_err(|e| format!("读对象 {hash} 失败：{e}"))
    }

    fn snap_path(&self, id: &str) -> PathBuf {
        self.meta().join("snapshots").join(format!("{id}.snap"))
    }

    pub fn head_id(&self) -> Option<String> {
        let p = self.meta().join("HEAD");
        fs::read_to_string(p)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn set_head(&self, id: &str) -> Result<(), String> {
        fs::write(self.meta().join("HEAD"), id).map_err(|e| format!("写 HEAD 失败：{e}"))
    }

    pub fn read_snapshot(&self, id: &str) -> Result<Snapshot, String> {
        let txt =
            fs::read_to_string(self.snap_path(id)).map_err(|e| format!("读快照 {id} 失败：{e}"))?;
        let mut snap = Snapshot {
            id: id.to_string(),
            time: 0,
            parent: None,
            label: None,
            msg: String::new(),
            auto: false,
            entries: BTreeMap::new(),
        };
        let mut in_body = false;
        for line in txt.lines() {
            if in_body {
                let mut it = line.splitn(3, '\t');
                let (h, s, p) = (it.next(), it.next(), it.next());
                if let (Some(h), Some(s), Some(p)) = (h, s, p) {
                    snap.entries.insert(
                        p.to_string(),
                        Entry {
                            hash: h.to_string(),
                            size: s.parse().unwrap_or(0),
                        },
                    );
                }
                continue;
            }
            if line == "--" {
                in_body = true;
                continue;
            }
            if let Some(v) = line.strip_prefix("time ") {
                snap.time = v.trim().parse().unwrap_or(0);
            } else if let Some(v) = line.strip_prefix("parent ") {
                let v = v.trim();
                if v != "-" {
                    snap.parent = Some(v.to_string());
                }
            } else if let Some(v) = line.strip_prefix("label ") {
                let v = v.trim();
                if v != "-" {
                    snap.label = Some(v.to_string());
                }
            } else if let Some(v) = line.strip_prefix("msg ") {
                snap.msg = v.trim().to_string();
            } else if let Some(v) = line.strip_prefix("auto ") {
                snap.auto = v.trim() == "1";
            }
        }
        Ok(snap)
    }

    pub fn head(&self) -> Option<Snapshot> {
        self.head_id().and_then(|id| self.read_snapshot(&id).ok())
    }

    pub fn history(&self) -> Vec<Snapshot> {
        let dir = self.meta().join("snapshots");
        let mut ids: Vec<String> = fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .filter_map(|e| {
                        let n = e.file_name().to_string_lossy().to_string();
                        n.strip_suffix(".snap").map(|s| s.to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        ids.sort();
        ids.iter()
            .filter_map(|id| self.read_snapshot(id).ok())
            .collect()
    }

    fn next_id(&self) -> String {
        // 序号取"已有最大值 + 1"，不是"文件个数 + 1"。删过快照之后个数会小于最大序号，
        // 同一秒里再存一张就会生成一个已存在的 id，fs::write 直接把那张旧快照覆盖掉——
        // 说明、标签、父指针全丢，log 里还留着它的记录，verify 也查不出来。
        let mut max = 0u32;
        if let Ok(rd) = fs::read_dir(self.meta().join("snapshots")) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if let Some((_, seq)) = n.strip_suffix(".snap").and_then(|s| s.rsplit_once('-')) {
                    if let Ok(v) = seq.parse::<u32>() {
                        max = max.max(v);
                    }
                }
            }
        }
        format!(
            "{}-{:04}",
            fmt_time(now()).replace(['-', ' ', ':'], ""),
            max + 1
        )
    }

    /// 拍一张快照。`auto` 为真时用于 restore 前的保护性保存。
    pub fn save(&self, msg: &str, auto: bool) -> Result<SaveReport, String> {
        let scan = self.scan()?;
        let files = &scan.files;
        let id = self.next_id();
        let prev = self.head_id();
        let mut body = String::new();
        for (rel, (data, hash)) in files {
            self.put_object(hash, data)?;
            body.push_str(&format!("{hash}\t{}\t{rel}\n", data.len()));
        }
        let head = format!(
            "facula 1\ntime {}\nparent {}\nlabel -\nauto {}\nmsg {}\n--\n{}",
            now(),
            prev.clone().unwrap_or_else(|| "-".into()),
            if auto { 1 } else { 0 },
            if msg.is_empty() {
                "（无说明）"
            } else {
                msg
            },
            body
        );
        fs::write(self.snap_path(&id), head).map_err(|e| format!("写快照失败：{e}"))?;
        self.set_head(&id)?;
        self.append_log(&id, prev.as_deref(), msg, files.len())?;
        let snap = self.read_snapshot(&id)?;
        Ok(SaveReport {
            snap,
            unreadable: scan.unreadable,
        })
    }

    fn append_log(
        &self,
        id: &str,
        parent: Option<&str>,
        msg: &str,
        count: usize,
    ) -> Result<(), String> {
        use std::io::Write;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.meta().join("log"))
            .map_err(|e| format!("打开日志失败：{e}"))?;
        writeln!(
            f,
            "{}|{}|{}|-|{}|{}",
            id,
            parent.unwrap_or("-"),
            now(),
            msg,
            count
        )
        .map_err(|e| format!("写日志失败：{e}"))
    }

    /// 给任意一张快照贴标签（空串等于撕掉）。标签在 restore 时可以当 id 用。
    pub fn set_label_at(&self, id: &str, label: &str) -> Result<(), String> {
        // 一个标签只指向一张快照：贴之前先把同名的从别处撕掉，免得 restore 撞车
        if !label.is_empty() {
            for s in self.history() {
                if s.label.as_deref() == Some(label) && s.id != id {
                    self.rewrite_header(&s.id, Some("-"), None)?;
                }
            }
        }
        self.rewrite_header(id, Some(if label.is_empty() { "-" } else { label }), None)
    }

    /// 改某张快照的说明（GUI 里直接编辑那一行就落到这里）
    pub fn set_msg_at(&self, id: &str, msg: &str) -> Result<(), String> {
        let msg = if msg.trim().is_empty() {
            "（无说明）"
        } else {
            msg.trim()
        };
        self.rewrite_header(id, None, Some(msg))
    }

    /// 只重写快照的文件头，正文原样搬过去
    fn rewrite_header(
        &self,
        id: &str,
        label: Option<&str>,
        msg: Option<&str>,
    ) -> Result<(), String> {
        let p = self.snap_path(id);
        let txt = fs::read_to_string(&p).map_err(|e| format!("读快照 {id} 失败：{e}"))?;
        let mut out = String::new();
        for line in txt.lines() {
            if line.starts_with("label ") {
                match label {
                    Some(l) => out.push_str(&format!("label {l}\n")),
                    None => {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            } else if line.starts_with("msg ") {
                match msg {
                    Some(m) => out.push_str(&format!("msg {m}\n")),
                    None => {
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            } else {
                out.push_str(line);
                out.push('\n');
            }
        }
        fs::write(&p, out).map_err(|e| format!("写快照 {id} 失败：{e}"))
    }

    /// 快照里某个文件的原始内容（给 GUI 的"看原文"和 CLI 的 cat 用）
    pub fn read_file(&self, snap: &Snapshot, path: &str) -> Option<Vec<u8>> {
        let e = snap.entries.get(path)?;
        self.get_object(&e.hash).ok()
    }

    /// 对象库的家底：多少个对象、占多少字节
    pub fn object_stats(&self) -> (usize, u64) {
        let mut n = 0usize;
        let mut bytes = 0u64;
        let root = self.meta().join("objects");
        let mut stack = vec![root];
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    stack.push(e.path());
                } else if m.is_file() {
                    n += 1;
                    bytes += m.len();
                }
            }
        }
        (n, bytes)
    }

    /// 回收没有任何快照引用的对象。`dry` 为真时只算不删。
    pub fn gc(&self, dry: bool) -> Result<(usize, u64), String> {
        let history = self.history();
        let mut live = BTreeSet::new();
        for s in &history {
            for e in s.entries.values() {
                live.insert(e.hash.clone());
            }
        }
        let root = self.meta().join("objects");
        let mut stack = vec![root];
        let mut files = Vec::new();
        while let Some(d) = stack.pop() {
            let Ok(rd) = fs::read_dir(&d) else { continue };
            for e in rd.flatten() {
                let Ok(m) = e.metadata() else { continue };
                if m.is_dir() {
                    stack.push(e.path());
                } else if m.is_file() {
                    files.push((e.path(), m.len()));
                }
            }
        }
        let (mut n, mut bytes) = (0usize, 0u64);
        for (p, size) in files {
            // 对象名 = 上一级目录名（两位）+ 文件名（十四位），拼回来才是完整哈希
            let name = p
                .file_name()
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            let head = p
                .parent()
                .and_then(|d| d.file_name())
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            let hash = format!("{head}{name}");
            if live.contains(&hash) {
                continue;
            }
            if !dry && fs::remove_file(&p).is_err() {
                continue;
            }
            n += 1;
            bytes += size;
        }
        Ok((n, bytes))
    }

    /// 自检：快照引用的对象是否都在、内容哈希是否还对得上
    pub fn verify(&self) -> Vec<String> {
        let mut bad = Vec::new();
        let mut cache: BTreeMap<String, bool> = BTreeMap::new();
        for s in self.history() {
            for (p, e) in &s.entries {
                // 同一个对象常被多张快照引用：查过一次就记下来，坏也只报第一条
                if cache.contains_key(&e.hash) {
                    continue;
                }
                let ok = match self.get_object(&e.hash) {
                    Err(_) => {
                        bad.push(format!("{}：{} 的对象 {} 丢了", s.id, p, e.hash));
                        false
                    }
                    Ok(data) => {
                        if hash_bytes(&data) != e.hash {
                            bad.push(format!("{}：{} 的内容和名字对不上", s.id, p));
                            false
                        } else if data.len() as u64 != e.size {
                            bad.push(format!("{}：{} 记的大小和实际不一致", s.id, p));
                            false
                        } else {
                            true
                        }
                    }
                };
                cache.insert(e.hash.clone(), ok);
            }
        }
        bad
    }

    /// 把一张快照摊进一个空目录（导出给别人看，不带走 .facula）
    pub fn export(&self, id: &str, dir: &Path) -> Result<usize, String> {
        let snap = self.read_snapshot(id)?;
        let mut n = 0usize;
        for (rel, e) in &snap.entries {
            let data = self.get_object(&e.hash)?;
            let p = dir.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par).map_err(|e| format!("建目录失败：{e}"))?;
            }
            fs::write(&p, &data).map_err(|e| format!("写 {rel} 失败：{e}"))?;
            n += 1;
        }
        Ok(n)
    }

    /// 历史里出现过的全部标签，按字母序（GUI 的筛选条用）
    pub fn labels(&self) -> Vec<String> {
        let mut set = BTreeSet::new();
        for s in self.history() {
            if let Some(l) = s.label {
                if !l.is_empty() {
                    set.insert(l);
                }
            }
        }
        set.into_iter().collect()
    }

    /// 工作区相对 HEAD 的变更
    pub fn status(&self) -> Result<StatusList, String> {
        self.status_detail().map(|(list, _)| list)
    }

    /// 同上，另外把"读不了所以没参与比较"的文件带出来。
    /// 不说出来的话，被占用的文件会显示成"删除"，而 save 会悄悄少收一个。
    pub fn status_detail(&self) -> Result<(StatusList, Vec<String>), String> {
        let scan = self.scan()?;
        let files = &scan.files;
        let head = self.head().map(|s| s.entries).unwrap_or_default();
        let mut out = Vec::new();
        for (rel, (_, hash)) in files {
            match head.get(rel) {
                None => out.push((rel.clone(), Kind::Added)),
                Some(e) if &e.hash != hash => out.push((rel.clone(), Kind::Modified)),
                _ => {}
            }
        }
        for rel in head.keys() {
            if !files.contains_key(rel) && !scan.unreadable.contains(rel) {
                out.push((rel.clone(), Kind::Deleted));
            }
        }
        Ok((out, scan.unreadable))
    }

    /// 两个快照之间（b 相对 a）的差异；a 为 None 表示从空开始
    pub fn diff(&self, a: Option<&Snapshot>, b: &Snapshot) -> Vec<(String, Kind)> {
        let empty = BTreeMap::new();
        let old = a.map(|s| &s.entries).unwrap_or(&empty);
        let mut out = Vec::new();
        for (rel, e) in &b.entries {
            match old.get(rel) {
                None => out.push((rel.clone(), Kind::Added)),
                Some(o) if o.hash != e.hash => out.push((rel.clone(), Kind::Modified)),
                _ => {}
            }
        }
        for rel in old.keys() {
            if !b.entries.contains_key(rel) {
                out.push((rel.clone(), Kind::Deleted));
            }
        }
        out
    }

    /// 把某快照恢复到工作区。会先把当前状态另存一份，绝不静默丢改动。
    pub fn restore(&self, id: &str) -> Result<RestoreReport, String> {
        let target = self.read_snapshot(id)?;
        // 先记下要离开的那一版：guard 快照是照着工作区扫的，被占用的文件扫不进去，
        // 拿它当"上一个快照"就永远删不掉那些文件，也报不出来。
        let cur_head = self.head().map(|s| s.entries).unwrap_or_default();
        let guard = self.save("（还原前自动保存）", true)?.snap.id;
        let mut written = 0usize;
        for (rel, e) in &target.entries {
            let data = self.get_object(&e.hash)?;
            let p = self.root.join(rel);
            if let Some(par) = p.parent() {
                fs::create_dir_all(par).map_err(|e| format!("建目录失败：{e}"))?;
            }
            // 内容相同就不写，省得动时间戳骗过别人的增量工具
            let same = fs::read(&p).map(|old| old == data).unwrap_or(false);
            if !same {
                fs::write(&p, &data).map_err(|e| format!("写 {rel} 失败：{e}"))?;
                written += 1;
            }
        }
        // 只删"上一个快照管过的、目标里没有的"文件，别碰未跟踪的东西。
        // 删不掉的（正被别的程序占用）要如实报出来：悄悄留下会让下次 save 当新增收进去。
        let mut stuck = Vec::new();
        for rel in cur_head.keys() {
            if !target.entries.contains_key(rel) {
                let p = self.root.join(rel);
                if fs::remove_file(&p).is_err() && p.exists() {
                    stuck.push(rel.clone());
                }
            }
        }
        self.set_head(id)?;
        Ok(RestoreReport {
            guard,
            written,
            stuck,
        })
    }

    pub fn undo(&self) -> Result<String, String> {
        let head = self.head().ok_or_else(|| "还没有任何快照".to_string())?;
        // 第一张再撤销是"事没做成"，按 README 的约定走退出码 1：
        // 脚本里 `facula undo && …` 不该在什么都没发生的下一步继续往下走。
        let Some(parent) = head.parent else {
            return Err("已经是最早的快照，没有可撤销的上一版".to_string());
        };
        let rep = self.restore(&parent)?;
        let mut out = format!("回到 {parent}（写了 {} 个文件）", rep.written);
        if !rep.stuck.is_empty() {
            out.push_str(&format!("；{} 个文件没删掉", rep.stuck.len()));
        }
        Ok(out)
    }

    /// 行级 diff：只给"改动的行 + 少量上下文"，读得懂就行
    pub fn line_diff(&self, old_hash: Option<&str>, new_hash: Option<&str>) -> Vec<String> {
        let old = old_hash
            .and_then(|h| self.get_object(h).ok())
            .unwrap_or_default();
        let new = new_hash
            .and_then(|h| self.get_object(h).ok())
            .unwrap_or_default();
        self.diff_lines(&old, &new)
    }

    /// 工作区那边的比较：磁盘上的文件还没有对象哈希（save 才写对象库），
    /// 直接拿字节来比。以前这里传的是 scan 出来的哈希去查对象库，查不到就当成空文件，
    /// 于是"改了一行"会被显示成"整篇都删掉了"。
    pub fn line_diff_bytes(&self, old_hash: Option<&str>, new: &[u8]) -> Vec<String> {
        let old = old_hash
            .and_then(|h| self.get_object(h).ok())
            .unwrap_or_default();
        self.diff_lines(&old, new)
    }

    fn diff_lines(&self, old: &[u8], new: &[u8]) -> Vec<String> {
        let a = String::from_utf8_lossy(old).to_string();
        let b = String::from_utf8_lossy(new).to_string();
        if a.contains('\0') || b.contains('\0') {
            return vec!["（二进制文件，不做行级比较）".to_string()];
        }
        let al: Vec<&str> = a.lines().collect();
        let bl: Vec<&str> = b.lines().collect();
        // 逐行看没有差别（哪怕行尾换行写法不同），就别摆一堆上下文糊弄人
        if al == bl {
            return vec!["（内容相同）".to_string()];
        }
        if al.len() > 4000 || bl.len() > 4000 {
            return vec![format!(
                "（文件较大：{} 行 → {} 行，只给统计）",
                al.len(),
                bl.len()
            )];
        }
        // 公共前缀 / 后缀先切掉，中间再找最长公共子序列
        let mut pre = 0;
        while pre < al.len() && pre < bl.len() && al[pre] == bl[pre] {
            pre += 1;
        }
        let mut suf = 0;
        while suf < al.len() - pre
            && suf < bl.len() - pre
            && al[al.len() - 1 - suf] == bl[bl.len() - 1 - suf]
        {
            suf += 1;
        }
        let am = &al[pre..al.len() - suf];
        let bm = &bl[pre..bl.len() - suf];
        let mut out = Vec::new();
        let ctx = 1usize;
        for line in al.iter().take(pre).skip(pre.saturating_sub(ctx)) {
            out.push(format!("  {line}"));
        }
        // LCS 表（中间段通常很短）
        let (n, m) = (am.len(), bm.len());
        let mut dp = vec![vec![0u32; m + 1]; n + 1];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                dp[i][j] = if am[i] == bm[j] {
                    dp[i + 1][j + 1] + 1
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < n || j < m {
            if i < n && j < m && am[i] == bm[j] {
                out.push(format!("  {}", am[i]));
                i += 1;
                j += 1;
            } else if j < m && (i == n || dp[i][j + 1] > dp[i + 1][j]) {
                out.push(format!("+ {}", bm[j]));
                j += 1;
            } else {
                out.push(format!("- {}", am[i]));
                i += 1;
            }
        }
        let end = (al.len() - suf + ctx).min(al.len());
        for line in al.iter().take(end).skip(al.len() - suf) {
            out.push(format!("  {line}"));
        }
        if out.is_empty() {
            out.push("（内容相同）".to_string());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(old: &str, new: &str) -> Vec<String> {
        Repo::at(".").diff_lines(old.as_bytes(), new.as_bytes())
    }

    #[test]
    fn 改一行同时给减号和加号() {
        let out = d("alpha\nbeta\n", "alpha\nBETA\n");
        assert!(out.iter().any(|l| l == "  alpha"), "{out:?}");
        assert!(out.iter().any(|l| l == "- beta"), "{out:?}");
        assert!(out.iter().any(|l| l == "+ BETA"), "{out:?}");
        // 习惯上先给旧行再给新行
        let minus = out.iter().position(|l| l == "- beta").unwrap();
        let plus = out.iter().position(|l| l == "+ BETA").unwrap();
        assert!(minus < plus, "{out:?}");
    }

    #[test]
    fn 新增文件全是加号() {
        let out = d("", "a\nb\n");
        assert_eq!(out, vec!["+ a", "+ b"]);
    }

    #[test]
    fn 删除文件全是减号() {
        let out = d("a\nb\n", "");
        assert_eq!(out, vec!["- a", "- b"]);
    }

    #[test]
    fn 没改动就说内容相同() {
        assert_eq!(d("same\n", "same\n"), vec!["（内容相同）"]);
    }

    #[test]
    fn 二进制不拆行() {
        let out = Repo::at(".").diff_lines(b"a\0b", b"c\n");
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("二进制"), "{out:?}");
    }

    #[test]
    fn 改动前后各留一行上下文() {
        let old = "1\n2\n3\n4\n5\n";
        let new = "1\n2\nTHREE\n4\n5\n";
        let out = d(old, new);
        assert_eq!(out, vec!["  2", "- 3", "+ THREE", "  4"]);
    }

    #[test]
    fn 行尾换行不同不算改动() {
        assert_eq!(d("a\n", "a"), vec!["（内容相同）"]);
    }

    #[test]
    fn 只在末尾追加时前面保持上下文() {
        let out = d("a\nb\n", "a\nb\nc\n");
        assert!(out.contains(&"+ c".to_string()), "{out:?}");
        assert!(!out.iter().any(|l| l.starts_with('-')), "{out:?}");
    }

    /// 造一个空的临时仓库，测完删掉
    fn 临时仓库(标记: &str) -> (PathBuf, Repo) {
        let dir = std::env::temp_dir().join(format!("facula-unit-{标记}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let r = Repo::at(dir.clone());
        r.init().unwrap();
        (dir, r)
    }

    #[test]
    fn 新快照序号取已有最大值加一() {
        // 删过中间那张之后，个数(2)小于最大序号(7)：新序号必须是 0008，不能是 0003
        let (dir, r) = 临时仓库("id");
        let snaps = dir.join(".facula").join("snapshots");
        for s in ["20260101000000-0001.snap", "20260101000000-0007.snap"] {
            fs::write(
                snaps.join(s),
                "facula 1\ntime 0\nparent -\nlabel -\nmsg x\n--\n",
            )
            .unwrap();
        }
        let id = r.next_id();
        assert!(id.ends_with("-0008"), "{id}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 自动快照标记能存能读() {
        let (dir, r) = 临时仓库("auto");
        fs::write(dir.join("a.txt"), b"hi").unwrap();
        let plain = r.save("手写的一句", false).unwrap().snap;
        assert!(!plain.auto, "{}", plain.id);
        let guard = r.save("（还原前自动保存）", true).unwrap().snap;
        assert!(guard.auto, "{}", guard.id);
        assert_ne!(plain.id, guard.id);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn 删不掉的文件要报出来() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, r) = 临时仓库("ro");
        fs::write(dir.join("a.txt"), b"v1").unwrap();
        fs::write(dir.join("ro.txt"), b"x").unwrap();
        let first = r.save("有 ro", false).unwrap().snap;
        fs::remove_file(dir.join("ro.txt")).unwrap();
        let second = r.save("没有 ro", false).unwrap().snap;
        r.restore(&first.id).unwrap();
        let p = dir.join("ro.txt");
        assert!(p.exists());
        // 只读属性拦不住 Rust 的删除（走 POSIX 语义），要真"删不掉"只能搞共享冲突：
        // 独占打开它，等价于别的程序正占着。
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&p)
            .unwrap();
        let rep = r.restore(&second.id).unwrap();
        assert_eq!(rep.stuck, vec!["ro.txt".to_string()]);
        assert!(p.exists());
        drop(held);
        // 删不掉也不耽误 HEAD 前移，那个文件就成了"未跟踪的新增"——CLI 那句提示说的就是这件事
        let rep = r.restore(&second.id).unwrap();
        assert!(rep.stuck.is_empty());
        assert!(p.exists());
        let (list, bad) = r.status_detail().unwrap();
        assert_eq!(list, vec![("ro.txt".to_string(), Kind::Added)]);
        assert!(bad.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    #[cfg(windows)]
    fn 读不了的文件会进警告而不是被当成删除() {
        use std::os::windows::fs::OpenOptionsExt;
        let (dir, r) = 临时仓库("scan");
        fs::write(dir.join("a.txt"), b"v1").unwrap();
        fs::write(dir.join("lock.txt"), b"v1").unwrap();
        r.save("两张都在", false).unwrap();
        // 独占打开（share_mode 0）：相当于别的程序正占着它，我们读不了
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(dir.join("lock.txt"))
            .unwrap();
        let s = r.scan().unwrap();
        assert_eq!(s.files.len(), 1);
        assert_eq!(s.unreadable, vec!["lock.txt".to_string()]);
        let (list, bad) = r.status_detail().unwrap();
        assert!(list.is_empty(), "锁着的文件被当成改动了");
        assert_eq!(bad, vec!["lock.txt".to_string()]);
        let rep = r.save("锁着的时候存", false).unwrap();
        assert_eq!(rep.unreadable, vec!["lock.txt".to_string()]);
        assert_eq!(rep.snap.entries.len(), 1);
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn 老快照缺auto行也读得出来() {
        // 兼容：auto 字段是后加的，老仓库里没有这一行，按 false 读、不报错
        let (dir, r) = 临时仓库("legacy");
        let snaps = dir.join(".facula").join("snapshots");
        fs::write(
            snaps.join("20260101000000-0001.snap"),
            "facula 1\ntime 0\nparent -\nlabel -\nmsg 老格式\n--\n",
        )
        .unwrap();
        let s = r.read_snapshot("20260101000000-0001").unwrap();
        assert!(!s.auto);
        assert_eq!(s.msg, "老格式");
        let _ = fs::remove_dir_all(&dir);
    }
}
