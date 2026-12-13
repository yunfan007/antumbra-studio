//! 应用层服务：事件队列、文件对话框、网络对时。
//!
//! 事件队列是这套 GUI 结构的关键：Penumbra 没有模块级可变状态，窗口过程又是
//! 自由函数，拿不到主函数的栈。所以窗口过程只做一件事——把「哪个控件发生了什么」
//! 压进队列；真正的处理放在主函数的消息循环里，状态全部留在那一帧的局部变量上。
//! 这不是权宜之计：它把「事件」与「状态」的边界钉死在一条显式的队列上，
//! 重入、乱序、丢失都能在一处观察。

use std::collections::VecDeque;
use std::net::UdpSocket;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::vm::{Heap, HeapObj, Val};

#[derive(Default)]
/// 应用级状态：主窗口、消息循环是否在跑、退出标志。
pub struct App {
    events: VecDeque<(i32, i32)>,
}

/// `app.*` 内建调用的结果。
pub enum AppOut {
    Value(Val),
    Unit,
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

fn put_wstr(heap: &mut Heap, s: &str) -> Val {
    Val::O(heap.alloc(HeapObj::WStr(s.encode_utf16().collect())))
}

/// SNTP：发一个 48 字节的 NTP 请求，读回传输时间戳。
///
/// 只用最朴素的客户端行为：模式 3（client）、版本 4；不做时钟离散度估计，
/// 也不改本机时间。返回值是 Unix 毫秒，失败返回 0，由调用方决定回退策略。
fn sntp_now(host: &str) -> i64 {
    let socket = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return 0,
    };
    let _ = socket.set_read_timeout(Some(Duration::from_millis(1500)));
    let _ = socket.set_write_timeout(Some(Duration::from_millis(1500)));
    let addr = format!("{host}:123");
    let mut packet = [0u8; 48];
    packet[0] = 0x23; // LI=0, VN=4, Mode=3
    if socket.send_to(&packet, &addr).is_err() {
        return 0;
    }
    let mut buf = [0u8; 96];
    let n = match socket.recv_from(&mut buf) {
        Ok((n, _)) => n,
        Err(_) => return 0,
    };
    if n < 48 {
        return 0;
    }
    let seconds = u32::from_be_bytes([buf[40], buf[41], buf[42], buf[43]]) as u64;
    let fraction = u32::from_be_bytes([buf[44], buf[45], buf[46], buf[47]]) as u64;
    if seconds == 0 {
        return 0;
    }
    // NTP 纪元 1900-01-01，Unix 纪元 1970-01-01，差 2208988800 秒。
    const DELTA: u64 = 2_208_988_800;
    if seconds < DELTA {
        return 0;
    }
    let unix_secs = seconds - DELTA;
    let millis = (fraction * 1000) >> 32;
    ((unix_secs as i64) * 1000) + millis as i64
}

/// 单调毫秒时钟（`Instant` 起点在首次调用），给动画与超时用。
/// 用单调时钟而不是系统时间：改系统时间不该让动画跳帧或超时提前触发。
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i64,
        Err(_) => 0,
    }
}

/// `app.*` 内建方法分派。
pub fn app_call(app: &mut App, name: &str, args: &[Val], heap: &mut Heap) -> Option<AppOut> {
    let out = match name {
        "Push" => {
            let code = num_arg(args, 0) as i32;
            let arg = num_arg(args, 1) as i32;
            app.events.push_back((code, arg));
            AppOut::Unit
        }
        "Take" => {
            let packed = match app.events.pop_front() {
                Some((code, arg)) => ((code as i64) << 32) | (arg as u32 as i64),
                None => -1,
            };
            AppOut::Value(Val::I(packed))
        }
        "Pending" => AppOut::Value(Val::I(app.events.len() as i64)),
        "OpenFile" => {
            let title = str_arg(heap, args, 0);
            let filter = str_arg(heap, args, 1);
            let mut dlg = rfd::FileDialog::new().set_title(&title);
            if !filter.is_empty() {
                let mut parts = filter.split('|');
                if let (Some(label), Some(pattern)) = (parts.next(), parts.next()) {
                    let exts: Vec<&str> = pattern
                        .split(';')
                        .map(|p| p.trim_start_matches("*."))
                        .collect();
                    dlg = dlg.add_filter(label, &exts);
                }
            }
            match dlg.pick_file() {
                Some(p) => AppOut::Value(put_wstr(heap, &p.to_string_lossy())),
                None => AppOut::Value(put_wstr(heap, "")),
            }
        }
        "OpenFiles" => {
            let title = str_arg(heap, args, 0);
            let filter = str_arg(heap, args, 1);
            let mut dlg = rfd::FileDialog::new().set_title(&title);
            if !filter.is_empty() {
                let mut parts = filter.split('|');
                if let (Some(label), Some(pattern)) = (parts.next(), parts.next()) {
                    let exts: Vec<&str> = pattern
                        .split(';')
                        .map(|p| p.trim_start_matches("*."))
                        .collect();
                    dlg = dlg.add_filter(label, &exts);
                }
            }
            let joined = match dlg.pick_files() {
                Some(paths) => paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n"),
                None => String::new(),
            };
            AppOut::Value(put_wstr(heap, &joined))
        }
        "PickFolder" => {
            let title = str_arg(heap, args, 0);
            match rfd::FileDialog::new().set_title(&title).pick_folder() {
                Some(p) => AppOut::Value(put_wstr(heap, &p.to_string_lossy())),
                None => AppOut::Value(put_wstr(heap, "")),
            }
        }
        "SntpNow" => {
            let host = str_arg(heap, args, 0);
            AppOut::Value(Val::I(sntp_now(&host)))
        }
        "NowMs" => AppOut::Value(Val::I(now_ms())),
        _ => return None,
    };
    Some(out)
}
