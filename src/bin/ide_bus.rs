//! IDE 命令总线（只在带 Authorization 的内部调试环境里可用）。
//!
//! 目的是让 IDE 能被脚本驱动，而不是靠模拟键鼠：`%LOCALAPPDATA%\Penumbra\bus`
//! 下每来一个 `req-<编号>.json`，IDE 在下一帧执行并写回 `res-<编号>.json`，
//! 响应固定四个字段 `ok` / `data` / `diag` / `elapsed_ms`，与规范里的命令面一致。
//!
//! 没有鉴权文件时整套逻辑不开机：不建目录、不读文件，正常用户拿不到这条口子。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::*;

/// 轮询间隔：每 100 毫秒看一次目录，跟规范里的口径一致。
const POLL_EVERY: Duration = Duration::from_millis(100);

/// 等一个编译/运行任务落地时用的凭据，任务结束时拿它组装响应。
pub(crate) struct BusWait {
    pub id: String,
    pub kind: JobKind,
    pub started: Instant,
    pub timeout: Duration,
}

// ---------------------------------------------------------------- 极简 JSON

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn obj() -> Self {
        Json::Obj(Vec::new())
    }

    pub(crate) fn put(mut self, key: &str, value: impl Into<Json>) -> Self {
        if let Json::Obj(items) = &mut self {
            items.push((key.to_string(), value.into()));
        }
        self
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn as_num(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }

    pub(crate) fn dump(&self) -> String {
        let mut out = String::new();
        write_json(self, 0, &mut out);
        out
    }
}

impl From<bool> for Json {
    fn from(v: bool) -> Self {
        Json::Bool(v)
    }
}

impl From<usize> for Json {
    fn from(v: usize) -> Self {
        Json::Num(v as f64)
    }
}

impl From<u64> for Json {
    fn from(v: u64) -> Self {
        Json::Num(v as f64)
    }
}

impl From<&str> for Json {
    fn from(v: &str) -> Self {
        Json::Str(v.to_string())
    }
}

impl From<String> for Json {
    fn from(v: String) -> Self {
        Json::Str(v)
    }
}

impl From<Vec<Json>> for Json {
    fn from(v: Vec<Json>) -> Self {
        Json::Arr(v)
    }
}

fn write_json(value: &Json, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth + 1);
    let close = "  ".repeat(depth);
    match value {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Num(n) => {
            if n.fract() == 0.0 && n.abs() < 1e15 {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{n}"));
            }
        }
        Json::Str(s) => write_json_str(s, out),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                out.push_str(&pad);
                write_json(item, depth + 1, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push(']');
        }
        Json::Obj(items) => {
            if items.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push_str("{\n");
            for (i, (k, v)) in items.iter().enumerate() {
                out.push_str(&pad);
                write_json_str(k, out);
                out.push_str(": ");
                write_json(v, depth + 1, out);
                if i + 1 < items.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str(&close);
            out.push('}');
        }
    }
}

fn write_json_str(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(crate) fn parse_json(text: &str) -> Result<Json, String> {
    let bytes: Vec<char> = text.chars().collect();
    let mut at = 0usize;
    let value = parse_value(&bytes, &mut at)?;
    skip_ws(&bytes, &mut at);
    if at != bytes.len() {
        return Err(format!("第 {at} 个字符之后还有内容"));
    }
    Ok(value)
}

fn skip_ws(chars: &[char], at: &mut usize) {
    while *at < chars.len() && chars[*at].is_whitespace() {
        *at += 1;
    }
}

fn parse_value(chars: &[char], at: &mut usize) -> Result<Json, String> {
    skip_ws(chars, at);
    let Some(&c) = chars.get(*at) else {
        return Err("意外结束".into());
    };
    match c {
        '{' => parse_object(chars, at),
        '[' => parse_array(chars, at),
        '"' => parse_string(chars, at).map(Json::Str),
        't' | 'f' | 'n' => parse_literal(chars, at),
        '-' | '0'..='9' => parse_number(chars, at),
        other => Err(format!("不认识的字符 `{other}`")),
    }
}

fn parse_literal(chars: &[char], at: &mut usize) -> Result<Json, String> {
    let rest: String = chars[*at..].iter().take(5).collect();
    for (word, value) in [
        ("true", Json::Bool(true)),
        ("false", Json::Bool(false)),
        ("null", Json::Null),
    ] {
        if rest.starts_with(word) {
            *at += word.len();
            return Ok(value);
        }
    }
    Err("字面量不认识".into())
}

fn parse_number(chars: &[char], at: &mut usize) -> Result<Json, String> {
    let start = *at;
    if chars.get(*at) == Some(&'-') {
        *at += 1;
    }
    while let Some(c) = chars.get(*at) {
        if c.is_ascii_digit() || *c == '.' || *c == 'e' || *c == 'E' || *c == '+' || *c == '-' {
            *at += 1;
        } else {
            break;
        }
    }
    let text: String = chars[start..*at].iter().collect();
    text.parse::<f64>()
        .map(Json::Num)
        .map_err(|_| format!("数字 `{text}` 写坏了"))
}

fn parse_string(chars: &[char], at: &mut usize) -> Result<String, String> {
    if chars.get(*at) != Some(&'"') {
        return Err("字符串没有开引号".into());
    }
    *at += 1;
    let mut out = String::new();
    while let Some(&c) = chars.get(*at) {
        *at += 1;
        match c {
            '"' => return Ok(out),
            '\\' => {
                let Some(&esc) = chars.get(*at) else {
                    return Err("转义没写完".into());
                };
                *at += 1;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{8}'),
                    'f' => out.push('\u{c}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'u' => {
                        let hex: String = chars.get(*at..*at + 4).unwrap_or(&[]).iter().collect();
                        *at += 4;
                        let code = u32::from_str_radix(&hex, 16)
                            .map_err(|_| format!("\\u{hex} 不是十六进制"))?;
                        out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                    }
                    other => return Err(format!("不认识的转义 \\{other}")),
                }
            }
            c => out.push(c),
        }
    }
    Err("字符串没有收尾".into())
}

fn parse_array(chars: &[char], at: &mut usize) -> Result<Json, String> {
    *at += 1;
    let mut items = Vec::new();
    loop {
        skip_ws(chars, at);
        match chars.get(*at) {
            Some(']') => {
                *at += 1;
                return Ok(Json::Arr(items));
            }
            None => return Err("数组没有收尾".into()),
            _ => {}
        }
        items.push(parse_value(chars, at)?);
        skip_ws(chars, at);
        match chars.get(*at) {
            Some(',') => *at += 1,
            Some(']') => {
                *at += 1;
                return Ok(Json::Arr(items));
            }
            _ => return Err("数组里少了逗号".into()),
        }
    }
}

fn parse_object(chars: &[char], at: &mut usize) -> Result<Json, String> {
    *at += 1;
    let mut items: Vec<(String, Json)> = Vec::new();
    loop {
        skip_ws(chars, at);
        match chars.get(*at) {
            Some('}') => {
                *at += 1;
                return Ok(Json::Obj(items));
            }
            Some('"') => {}
            None => return Err("对象没有收尾".into()),
            Some(other) => return Err(format!("对象的键要从引号开始，见到 `{other}`")),
        }
        let key = parse_string(chars, at)?;
        skip_ws(chars, at);
        if chars.get(*at) != Some(&':') {
            return Err("键后面少了冒号".into());
        }
        *at += 1;
        let value = parse_value(chars, at)?;
        items.push((key, value));
        skip_ws(chars, at);
        match chars.get(*at) {
            Some(',') => *at += 1,
            Some('}') => {
                *at += 1;
                return Ok(Json::Obj(items));
            }
            _ => return Err("对象里少了逗号".into()),
        }
    }
}

// ---------------------------------------------------------------- PNG 截图

/// 把 `ColorImage` 写成 PNG。不引第三方库：zlib 用不压缩块，PNG 本体照规范拼，
/// 生成的文件比压缩版大几倍，但图是真的，任何看图软件都能开。
pub(crate) fn png_bytes(width: usize, height: usize, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for y in 0..height {
        raw.push(0);
        let start = y * width * 4;
        raw.extend_from_slice(&rgba[start..start + width * 4]);
    }

    let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_chunk(&mut out, b"IHDR", &ihdr);
    push_chunk(&mut out, b"IDAT", &zlib);
    push_chunk(&mut out, b"IEND", &[]);
    out
}

fn push_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let mut crc_input = Vec::with_capacity(4 + body.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(body);
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *slot = c;
    }
    let mut crc = 0xffff_ffffu32;
    for b in bytes {
        crc = table[((crc ^ *b as u32) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

#[cfg(test)]
fn png_idat(bytes: &[u8]) -> &[u8] {
    // 第二个块就是 IDAT：8 字节签名 + 4 长度 + 4 类型 + 数据
    let mut at = 8;
    while at + 8 <= bytes.len() {
        let len = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let kind = &bytes[at + 4..at + 8];
        if kind == b"IDAT" {
            return &bytes[at + 8..at + 8 + len];
        }
        at += 12 + len;
    }
    &[]
}

// ---------------------------------------------------------------- 目录与响应

pub(crate) fn bus_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("PNB_BUS_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    penumbra_home().join("bus")
}

fn penumbra_home() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("Penumbra"))
        .unwrap_or_else(|_| std::env::temp_dir().join("Penumbra"))
}

struct Reply {
    ok: bool,
    data: Json,
    diag: Vec<Json>,
}

impl Reply {
    fn ok(data: Json) -> Self {
        Reply {
            ok: true,
            data,
            diag: Vec::new(),
        }
    }

    fn fail(code: &str, message: &str) -> Self {
        Reply {
            ok: false,
            data: Json::obj().put("code", code).put("message", message),
            diag: Vec::new(),
        }
    }

    fn finish(self, elapsed: Duration) -> String {
        Json::obj()
            .put("ok", self.ok)
            .put("data", self.data)
            .put("diag", Json::Arr(self.diag))
            .put("elapsed_ms", elapsed.as_millis() as u64)
            .dump()
    }
}

fn safe_id(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if cleaned.is_empty() {
        "0000".into()
    } else {
        cleaned
    }
}

fn read_dir_requests(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fs::read_dir(dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("req-") && n.ends_with(".json"))
                })
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

impl IdeApp {
    /// 每帧调一次：有请求就做，没有就几乎不花钱（100 毫秒才碰一次磁盘）。
    pub(crate) fn bus_tick(&mut self, ctx: &egui::Context) {
        if self.bus_auth.is_none() {
            return;
        }
        // 空闲时 eframe 会停帧，总线就没人看了；有总线时按轮询节奏续帧。
        ctx.request_repaint_after(POLL_EVERY);
        if self.bus_wait.is_some() {
            let (id, kind, started, timed_out) = {
                let wait = self.bus_wait.as_ref().unwrap();
                (
                    wait.id.clone(),
                    wait.kind,
                    wait.started,
                    wait.started.elapsed() > wait.timeout,
                )
            };
            if self.busy {
                if timed_out {
                    self.bus_wait = None;
                    self.reply_bus(
                        &id,
                        Reply::fail("BUS_TIMEOUT", "任务超时，编译可能还在跑；用 cancel 停掉"),
                        started.elapsed(),
                    );
                }
                return;
            }
            self.bus_wait = None;
            let reply = self.job_reply(kind);
            self.reply_bus(&id, reply, started.elapsed());
        }
        if self.bus_last_poll.elapsed() < POLL_EVERY {
            return;
        }
        self.bus_last_poll = Instant::now();
        let dir = bus_dir();
        if !dir.is_dir() {
            return;
        }
        let Some(path) = read_dir_requests(&dir).into_iter().next() else {
            return;
        };
        let started = Instant::now();
        let text = match fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                let _ = fs::remove_file(&path);
                self.reply_bus(
                    &path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    Reply::fail("BUS_UNREADABLE", &format!("请求读不出来：{e}")),
                    started.elapsed(),
                );
                return;
            }
        };
        let _ = fs::remove_file(&path);
        if let Ok(meta) = fs::metadata(&path) {
            let _ = meta;
        }
        let request = match parse_json(&text) {
            Ok(v) => v,
            Err(e) => {
                self.reply_bus(
                    &path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    Reply::fail("BUS_BAD_JSON", &format!("请求不是合法 JSON：{e}")),
                    started.elapsed(),
                );
                return;
            }
        };
        let id = safe_id(
            request
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("0000")
                }),
        );
        let cmd = request
            .get("cmd")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let args = request.get("args").cloned().unwrap_or(Json::obj());
        if let Some(auth) = &self.bus_auth {
            auth.audit(&format!("bus {cmd}"));
        }
        match self.bus_dispatch(&cmd, &args) {
            BusOutcome::Done(reply) => self.reply_bus(&id, reply, started.elapsed()),
            BusOutcome::Job(kind) => {
                self.start_job_inner(kind, false);
                if self.busy {
                    let timeout = args
                        .get("timeout_ms")
                        .and_then(|v| v.as_num())
                        .map(|n| Duration::from_millis(n.max(1000.0) as u64))
                        .unwrap_or(Duration::from_secs(180));
                    self.bus_wait = Some(BusWait {
                        id,
                        kind,
                        started,
                        timeout,
                    });
                } else {
                    // 起点就没跑起来（没有打开文件、后端不支持等），照着状态栏回话。
                    let status = self.status.clone();
                    self.reply_bus(
                        &id,
                        Reply::fail("BUS_JOB_NOT_STARTED", &status),
                        started.elapsed(),
                    );
                }
            }
            BusOutcome::Screenshot(path) => {
                self.bus_shot = Some((id, path));
                self.request_bus_shot(ctx);
            }
        }
    }

    /// 截图落地后回话。由 `update()` 在收到像素时调用。
    pub(crate) fn request_bus_shot(&self, ctx: &egui::Context) {
        let tx = self.bus_shot_tx.clone();
        ctx.request_screenshot(move |image| {
            let _ = tx.send(image);
        });
    }

    pub(crate) fn bus_screenshot_ready(&mut self) -> bool {
        let image = match self.bus_shot_rx.try_recv() {
            Ok(image) => image,
            Err(_) => return false,
        };
        let Some((id, path)) = self.bus_shot.take() else {
            return false;
        };
        let (w, h) = (image.size[0], image.size[1]);
        let mut rgba = Vec::with_capacity(w * h * 4);
        for pixel in &image.pixels {
            rgba.extend_from_slice(&[pixel.r(), pixel.g(), pixel.b(), pixel.a()]);
        }
        let bytes = png_bytes(w, h, &rgba);
        // 截图可能覆盖用户已有文件；和源码一样走原子写，
        // 别在崩溃时留下半张 PNG。
        let reply = match crate::ide_fs::write_atomic_bytes(&path, &bytes) {
            Ok(()) => Reply::ok(
                Json::obj()
                    .put("path", path.display().to_string())
                    .put("width", w)
                    .put("height", h)
                    .put("bytes", bytes.len()),
            ),
            Err(e) => Reply::fail("BUS_WRITE_FAILED", &format!("截图写不出去：{e}")),
        };
        self.reply_bus(&id, reply, Duration::from_millis(0));
        true
    }

    fn reply_bus(&self, id: &str, reply: Reply, elapsed: Duration) {
        let dir = bus_dir();
        if fs::create_dir_all(&dir).is_err() {
            return;
        }
        let text = reply.finish(elapsed);
        let _ = fs::write(dir.join(format!("res-{id}.json")), text);
    }

    fn job_reply(&self, kind: JobKind) -> Reply {
        let diags: Vec<Json> = self
            .diagnostics
            .iter()
            .map(|d| {
                Json::obj()
                    .put("file", d.file.clone())
                    .put("line", d.line)
                    .put("severity", if d.error { "error" } else { "warning" })
                    .put("message", d.message.clone())
            })
            .collect();
        let output = if kind == JobKind::Disassemble {
            self.disasm.clone()
        } else {
            self.output.clone()
        };
        let mut reply = Reply::ok(
            Json::obj()
                .put("job", kind.label())
                .put("ok", self.output_ok)
                .put("status", self.status.clone())
                .put("output", output.clone())
                .put("output_tail", tail(&output, 40)),
        );
        reply.ok = self.output_ok;
        reply.diag = diags;
        reply
    }

    fn bus_dispatch(&mut self, cmd: &str, args: &Json) -> BusOutcome {
        let text = |key: &str| args.get(key).and_then(|v| v.as_str()).map(str::to_string);
        let flag = |key: &str| args.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
        match cmd {
            "ping" => BusOutcome::Done(Reply::ok(
                Json::obj()
                    .put("pong", true)
                    .put("exe", std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default())
                    .put("version", env!("CARGO_PKG_VERSION")),
            )),
            "ui.state" => BusOutcome::Done(Reply::ok(self.bus_state())),
            "ui.set" => {
                if let Some(v) = args.get("autosave").and_then(|v| v.as_bool()) {
                    self.autosave = v;
                }
                if let Some(v) = args.get("auto_check").and_then(|v| v.as_bool()) {
                    self.auto_check = v;
                }
                BusOutcome::Done(Reply::ok(self.bus_state()))
            }
            "ui.tree" => BusOutcome::Done(Reply::ok(self.bus_tree())),
            "ui.screenshot" => {
                let Some(path) = text("path") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 path"));
                };
                BusOutcome::Screenshot(PathBuf::from(path))
            }
            "project.open" => {
                let Some(path) = text("path") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 path"));
                };
                let path = PathBuf::from(path);
                if !path.exists() {
                    return BusOutcome::Done(Reply::fail(
                        "BUS_NOT_FOUND",
                        &format!("路径不存在：{}", path.display()),
                    ));
                }
                let ext = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if ext == "kproj" || ext == "pnbproj" {
                    self.request_project(path);
                } else if path.is_dir() {
                    // 和菜单“打开文件夹”同一条路径：目录里的 .pnbproj / .kproj 都认。
                    self.open_folder(&path);
                } else {
                    self.open_document(path);
                }
                if let Some(err) = self.dialog_error.clone() {
                    self.dialog_error = None;
                    return BusOutcome::Done(Reply::fail("BUS_PROJECT", &err));
                }
                BusOutcome::Done(Reply::ok(self.bus_state()))
            }
            "project.save" => {
                let saved = self
                    .documents
                    .iter()
                    .enumerate()
                    .filter(|(_, d)| d.dirty)
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .filter(|i| self.save_doc(*i))
                    .count();
                BusOutcome::Done(Reply::ok(Json::obj().put("saved", saved)))
            }
            "project.close" => {
                let _ = self.save_all();
                self.close_project();
                BusOutcome::Done(Reply::ok(self.bus_state()))
            }
            "project.props.get" => BusOutcome::Done(Reply::ok(self.bus_props())),
            "project.props.set" => {
                let Some(key) = text("key") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 key"));
                };
                let Some(value) = text("value") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 value"));
                };
                match self.bus_set_prop(&key, &value) {
                    Ok(()) => BusOutcome::Done(Reply::ok(self.bus_props())),
                    Err(e) => BusOutcome::Done(Reply::fail("BUS_PROPS", &e)),
                }
            }
            "file.list" => {
                let dir = text("dir").map(PathBuf::from).unwrap_or_else(|| self.root.clone());
                let mut files: Vec<Json> = Vec::new();
                let mut stack = vec![dir.clone()];
                while let Some(dir) = stack.pop() {
                    let Ok(entries) = fs::read_dir(&dir) else {
                        continue;
                    };
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            if path.file_name().is_some_and(|n| n == "build" || n == ".git" || n == "target") {
                                continue;
                            }
                            stack.push(path);
                        } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                            if is_text_doc_name(name) {
                                files.push(Json::from(path.display().to_string()));
                            }
                        }
                    }
                }
                files.sort_by_key(|v| v.as_str().unwrap_or("").to_string());
                BusOutcome::Done(Reply::ok(Json::obj().put("files", Json::Arr(files))))
            }
            "file.read" => {
                let Some(path) = text("path") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 path"));
                };
                if let Some(idx) = self.doc_index(&PathBuf::from(&path)) {
                    let doc = &self.documents[idx];
                    return BusOutcome::Done(Reply::ok(
                        Json::obj()
                            .put("path", path)
                            .put("code", doc.code.clone())
                            .put("dirty", doc.dirty),
                    ));
                }
                match fs::read_to_string(&path) {
                    Ok(code) => BusOutcome::Done(Reply::ok(
                        Json::obj().put("path", path).put("code", code).put("dirty", false),
                    )),
                    Err(e) => BusOutcome::Done(Reply::fail(
                        "BUS_READ",
                        &format!("读不了 {path}：{e}"),
                    )),
                }
            }
            "file.write" => {
                let Some(path) = text("path") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 path"));
                };
                let Some(code) = text("code") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 code"));
                };
                let path = PathBuf::from(path);
                let idx = match self.doc_index(&path) {
                    Some(idx) => idx,
                    None => {
                        self.open_document(path.clone());
                        match self.doc_index(&path) {
                            Some(idx) => idx,
                            None => {
                                return BusOutcome::Done(Reply::fail(
                                    "BUS_OPEN",
                                    "文件打不开，可能是二进制或编码不支持",
                                ))
                            }
                        }
                    }
                };
                self.documents[idx].code = code.clone();
                self.documents[idx].dirty = true;
                self.last_edit = Instant::now();
                let saved = if flag("save") {
                    self.save_doc(idx)
                } else {
                    false
                };
                BusOutcome::Done(Reply::ok(
                    Json::obj()
                        .put("path", path.display().to_string())
                        .put("bytes", code.len())
                        .put("saved", saved),
                ))
            }
            "file.edit" => {
                let Some(path) = text("path") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 path"));
                };
                let Some(find) = text("find") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 find"));
                };
                let replace = text("replace").unwrap_or_default();
                let path = PathBuf::from(path);
                let Some(idx) = self.doc_index(&path) else {
                    return BusOutcome::Done(Reply::fail(
                        "BUS_NOT_OPEN",
                        "文件没打开；先 file.read 或 file.write",
                    ));
                };
                let code = self.documents[idx].code.clone();
                let hits = code.matches(&find).count();
                if hits == 0 {
                    return BusOutcome::Done(Reply::fail(
                        "BUS_NO_MATCH",
                        &format!("没找到 `{find}`"),
                    ));
                }
                let replaced = if flag("first_only") {
                    code.replacen(&find, &replace, 1)
                } else {
                    code.replace(&find, &replace)
                };
                self.documents[idx].code = replaced;
                self.documents[idx].dirty = true;
                self.last_edit = Instant::now();
                BusOutcome::Done(Reply::ok(Json::obj().put("replaced", hits)))
            }
            "build" => self.bus_job(JobKind::Build, &text, args),
            "run" => self.bus_job(JobKind::Run, &text, args),
            "symbol.rename" => {
                let Some(from) = text("from") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 from"));
                };
                let Some(to) = text("to") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 to"));
                };
                if flag("dry_run") {
                    let targets = self.rename_targets();
                    return match ide_rename::plan(&targets, &from) {
                        Ok(hits) => {
                            let list: Vec<Json> = hits
                                .iter()
                                .map(|h| {
                                    Json::obj()
                                        .put("path", h.path.display().to_string())
                                        .put("line", h.line as u64)
                                        .put("col", h.col as u64)
                                })
                                .collect();
                            BusOutcome::Done(Reply::ok(
                                Json::obj()
                                    .put("hits", Json::Arr(list))
                                    .put("count", hits.len() as u64),
                            ))
                        }
                        Err(e) => BusOutcome::Done(Reply::fail("BUS_RENAME", &e.to_string())),
                    };
                }
                match self.rename_apply_to(&from, &to) {
                    Ok((files, hits)) => BusOutcome::Done(Reply::ok(
                        Json::obj()
                            .put("files", files as u64)
                            .put("hits", hits as u64),
                    )),
                    Err(e) => BusOutcome::Done(Reply::fail("BUS_RENAME", &e)),
                }
            }
            "symbol.definition" => {
                let Some(word) = text("word") else {
                    return BusOutcome::Done(Reply::fail("BUS_ARGS", "需要 word"));
                };
                let targets = self.rename_targets();
                match ide_rename::definitions(&targets, &word) {
                    Ok(hits) => {
                        let list: Vec<Json> = hits
                            .iter()
                            .map(|h| {
                                Json::obj()
                                    .put("path", h.path.display().to_string())
                                    .put("line", h.line as u64)
                                    .put("col", h.col as u64)
                            })
                            .collect();
                        BusOutcome::Done(Reply::ok(
                            Json::obj()
                                .put("hits", Json::Arr(list))
                                .put("count", hits.len() as u64),
                        ))
                    }
                    Err(e) => BusOutcome::Done(Reply::fail("BUS_DEFINE", &e.to_string())),
                }
            }
            "check" => self.bus_job(JobKind::Check, &text, args),
            "disasm" => self.bus_job(JobKind::Disassemble, &text, args),
            "cancel" => {
                // 编译是独立进程，IDE 只在收结果；这里把等待撤掉，任务自己跑完丢弃。
                self.bus_wait = None;
                BusOutcome::Done(Reply::ok(Json::obj().put("cancelled", true)))
            }
            "diag.list" => {
                let diags: Vec<Json> = self
                    .diagnostics
                    .iter()
                    .map(|d| {
                        Json::obj()
                            .put("file", d.file.clone())
                            .put("line", d.line)
                            .put("severity", if d.error { "error" } else { "warning" })
                            .put("message", d.message.clone())
                    })
                    .collect();
                BusOutcome::Done(Reply::ok(Json::obj().put("diagnostics", Json::Arr(diags))))
            }
            "diag.at" => {
                let line = args.get("line").and_then(|v| v.as_num()).unwrap_or(0.0) as usize;
                let diags: Vec<Json> = self
                    .diagnostics
                    .iter()
                    .filter(|d| d.line == line)
                    .map(|d| {
                        Json::obj()
                            .put("file", d.file.clone())
                            .put("line", d.line)
                            .put("severity", if d.error { "error" } else { "warning" })
                            .put("message", d.message.clone())
                    })
                    .collect();
                BusOutcome::Done(Reply::ok(Json::obj().put("line", line).put("diagnostics", Json::Arr(diags))))
            }
            "symbol.at" => {
                let line = args.get("line").and_then(|v| v.as_num()).unwrap_or(0.0) as usize;
                let items = match self.documents.get(self.active) {
                    Some(doc) if ide_krait::is_krait_ext(doc.ext()) => ide_krait::outline(&doc.code),
                    Some(doc) => outline_items(&doc.code),
                    None => Vec::new(),
                };
                let symbols: Vec<Json> = items
                    .into_iter()
                    .filter(|item| item.line <= line)
                    .map(|item| {
                        Json::obj()
                            .put("line", item.line)
                            .put("kind", item.kind)
                            .put("name", item.name)
                    })
                    .collect();
                BusOutcome::Done(Reply::ok(Json::obj().put("line", line).put("symbols", Json::Arr(symbols))))
            }
            "debug.start" | "debug.step" | "debug.stack" | "debug.locals" | "debug.eval" => {
                BusOutcome::Done(Reply::fail(
                    "BUS_UNSUPPORTED",
                    "IDE 内断点调试还没接总线；界面里 F5 直接起会话，命令行可用 pnb debug / kc run --debug",
                ))
            }
            "designer.add" | "designer.set" | "designer.gen" => BusOutcome::Done(Reply::fail(
                "BUS_UNSUPPORTED",
                "设计器命令面还没接上；当前只开放工程/文件/编译/诊断/界面截图",
            )),
            "" => BusOutcome::Done(Reply::fail("BUS_ARGS", "缺少 cmd")),
            other => BusOutcome::Done(Reply::fail(
                "BUS_UNKNOWN_CMD",
                &format!("没有这条命令：{other}"),
            )),
        }
    }

    fn bus_job(
        &mut self,
        kind: JobKind,
        text: &impl Fn(&str) -> Option<String>,
        _args: &Json,
    ) -> BusOutcome {
        // 反汇编按源文件走：IDE 自己找 <工作区>\\build\\<名字>.umbx 再交给 kc。
        // 直接传镜像会当成二进制文本打开，这里先把话说清楚。
        if kind == JobKind::Disassemble {
            if let Some(path) = text("path") {
                if path.to_ascii_lowercase().ends_with(".umbx") {
                    return BusOutcome::Done(Reply::fail(
                        "BUS_ARGS",
                        "反汇编按源文件来：传 .krt / .pnb，镜像由 IDE 自己找",
                    ));
                }
            }
        }
        if let Some(path) = text("path") {
            let path = PathBuf::from(path);
            match self.doc_index(&path) {
                // 文件已经开着也要切过去：编译/运行跟着“当前文件”走，
                // 不切的话命令会打到上一个还在前台的文件上。
                Some(idx) => self.active = idx,
                None => self.open_document(path),
            }
        }
        if self.active_path().is_none() {
            return BusOutcome::Done(Reply::fail("BUS_NO_FILE", "没有打开的文件，先 project.open 或 file.read"));
        }
        // 别让“自动分析”在半路插一脚：把当前内容标记成已分析，
        // 这样总线拿到的 output/status 一定属于自己这条命令。
        if let Some(doc) = self.documents.get(self.active) {
            self.checked = Some(code_stamp(doc.id, &doc.code));
        }
        BusOutcome::Job(kind)
    }

    fn bus_state(&self) -> Json {
        let kind = if self.workspace.krait().is_some() {
            "krait"
        } else if self.workspace.penumbra().is_some() {
            "penumbra"
        } else {
            "none"
        };
        let active = self.documents.get(self.active);
        let docs: Vec<Json> = self
            .documents
            .iter()
            .map(|d| {
                Json::obj()
                    .put("title", d.title())
                    .put("path", d.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default())
                    .put("dirty", d.dirty)
            })
            .collect();
        Json::obj()
            .put("start_page", self.start_page)
            .put("status", self.status.clone())
            .put("busy", self.busy)
            .put(
                "project",
                Json::obj()
                    .put("kind", kind)
                    .put("name", self.project_name())
                    .put("path", self.project_path().map(|p| p.display().to_string()).unwrap_or_default())
                    .put("root", self.root.display().to_string()),
            )
            .put(
                "active",
                Json::obj()
                    .put("title", active.map(|d| d.title()).unwrap_or_default())
                    .put(
                        "path",
                        active
                            .and_then(|d| d.path.as_ref())
                            .map(|p| p.display().to_string())
                            .unwrap_or_default(),
                    )
                    .put("dirty", active.map(|d| d.dirty).unwrap_or(false))
                    .put("line", active.map(|d| d.cursor_line).unwrap_or(0)),
            )
            .put("docs", Json::Arr(docs))
            .put(
                "autosave",
                Json::obj()
                    .put("enabled", self.autosave)
                    .put(
                        "last_saved_secs_ago",
                        match self.autosaved_at {
                            Some(t) => Json::Num(t.elapsed().as_secs() as f64),
                            None => Json::Null,
                        },
                    ),
            )
            .put(
                "recent",
                Json::Arr(
                    self.recent
                        .iter()
                        .map(|p| Json::from(p.display().to_string()))
                        .collect(),
                ),
            )
            .put(
                "compiler",
                Json::obj()
                    .put("pnb", self.compiler.display().to_string())
                    .put("kc", self.krait.display().to_string()),
            )
    }

    fn bus_tree(&self) -> Json {
        let tabs: Vec<Json> = self
            .documents
            .iter()
            .map(|d| Json::obj().put("title", d.title()).put("dirty", d.dirty))
            .collect();
        Json::obj()
            .put("start_page", self.start_page)
            .put("tabs", Json::Arr(tabs))
            .put(
                "panels",
                Json::obj()
                    .put("explorer", true)
                    .put("inspector", self.show_inspector)
                    .put("output", self.show_output)
                    .put(
                        "bottom_tab",
                        match self.bottom_tab {
                            BottomTab::Output => "output",
                            BottomTab::Errors => "errors",
                            BottomTab::Intermediate => "intermediate",
                        },
                    ),
            )
            .put(
                "dialogs",
                Json::obj()
                    .put("new_project", self.show_new_project)
                    .put("palette", self.palette_open)
                    .put("find", self.find_open)
                    .put("goto", self.show_goto)
                    .put("global_search", self.show_global_search),
            )
    }

    fn bus_props(&self) -> Json {
        if let Some(p) = self.workspace.krait() {
            return Json::obj()
                .put("kind", "krait")
                .put("name", p.name.clone())
                .put("path", p.path.display().to_string())
                .put("src", p.src.display().to_string())
                .put("out", p.out_dir.display().to_string());
        }
        if let Some(p) = self.workspace.penumbra() {
            return Json::obj()
                .put("kind", "penumbra")
                .put("name", p.name.clone())
                .put("path", p.file.display().to_string())
                .put("entry", p.entry.clone())
                .put("output", p.output.clone())
                .put("backend", p.backend.clone())
                .put("config", self.config.clone());
        }
        Json::obj().put("kind", "none").put("root", self.root.display().to_string())
    }

    /// 工程属性改动写回 `.kproj`：只换目标字段，别的行原样保留。
    fn bus_set_prop(&mut self, key: &str, value: &str) -> Result<(), String> {
        let Some(p) = self.workspace.krait().cloned() else {
            return Err("当前不是 Krait 工程".into());
        };
        let field = match key {
            "name" => "name",
            "src" => "src",
            "out" | "outDir" => "outDir",
            other => return Err(format!("不认识的字段 {other}")),
        };
        let text = fs::read_to_string(&p.path).map_err(|e| format!("读不了工程文件：{e}"))?;
        let updated = ide_krait::set_json_str(&text, field, value);
        crate::ide_fs::write_atomic(&p.path, &updated)
            .map_err(|e| format!("写不了工程文件：{e}"))?;
        self.load_krait_project(&p.path);
        Ok(())
    }

    fn doc_index(&self, path: &Path) -> Option<usize> {
        self.documents.iter().position(|d| {
            d.path
                .as_ref()
                .is_some_and(|p| same_path(p, path))
        })
    }
}

enum BusOutcome {
    Done(Reply),
    Job(JobKind),
    Screenshot(PathBuf),
}

pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    let norm = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
    norm(a) == norm(b)
}

fn is_text_doc_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".pnb", ".pnbi", ".krt", ".pnbproj", ".kproj", ".viproj", ".pnbform"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn tail(text: &str, lines: usize) -> String {
    let all: Vec<&str> = text.lines().collect();
    let start = all.len().saturating_sub(lines);
    all[start..].join("\n")
}

#[cfg(test)]
mod bus_tests {
    use super::*;

    #[test]
    fn json_round_trips_nested_values() {
        let text = r#"{"id":"7","cmd":"file.write","args":{"path":"F:\\a\\b.krt","code":"space A {\n}\n","save":true,"n":3}}"#;
        let value = parse_json(text).expect("应当解析成功");
        assert_eq!(value.get("cmd").and_then(|v| v.as_str()), Some("file.write"));
        let args = value.get("args").unwrap();
        assert_eq!(args.get("path").and_then(|v| v.as_str()), Some("F:\\a\\b.krt"));
        assert_eq!(args.get("code").and_then(|v| v.as_str()), Some("space A {\n}\n"));
        assert_eq!(args.get("save").and_then(|v| v.as_bool()), Some(true));
        assert_eq!(args.get("n").and_then(|v| v.as_num()), Some(3.0));

        let again = parse_json(&value.dump()).expect("自己吐的也要能读回来");
        assert_eq!(again, value);
    }

    #[test]
    fn json_rejects_broken_input() {
        assert!(parse_json("{\"a\": }").is_err());
        assert!(parse_json("{\"a\": 1} trailing").is_err());
        assert!(parse_json("[1, 2").is_err());
    }

    #[test]
    fn png_header_and_chunk_layout() {
        let bytes = png_bytes(2, 1, &[255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(&bytes[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert_eq!(&bytes[12..16], b"IHDR");
        assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
        // IHDR 里写的宽高要跟传进来的一致
        assert_eq!(u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]), 2);
        assert_eq!(u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]), 1);
        // 压进去的扫描行要能原样解回来：每行开头一个 filter 字节 0，然后 RGBA
        let raw = miniz_oxide::inflate::decompress_to_vec_zlib(png_idat(&bytes)).expect("IDAT 要能解压");
        assert_eq!(raw, vec![0, 255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn bus_ids_are_sanitized() {
        assert_eq!(safe_id("req-12"), "req-12");
        assert_eq!(safe_id("../evil"), "evil");
        assert_eq!(safe_id(""), "0000");
    }
}
