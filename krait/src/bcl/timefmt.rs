//! BCL 的时间（`Time.now`、`Time.parse`、`Time.format`）。
//!
//! 时间值统一是「Unix 毫秒」。`parse`/`format` 用 `%Y %m %d %H %M %S %L` 这几个占位，
//! 不认识的占位原样输出。
//!
//! 格式化和解析都按**本地时区**算：这两个函数存在的意义就是给人看/给人填，
//! 8 小时差的时间戳在记账、日志、单据上都是错的。要 UTC 用 `Time.format_utc`。

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 本地时区相对 UTC 的偏移（分钟）。拿不到就按 0（UTC）算，不假装知道。
#[cfg(windows)]
pub fn local_offset_minutes() -> i64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetTimeZoneInformation(info: *mut u8) -> u32;
    }
    // TIME_ZONE_INFORMATION 是 172 字节：Bias(4) 标准名(64) 标准日期(16)
    // 标准偏移(4) 夏令名(64) 夏令日期(16) 夏令偏移(4)。
    let mut buf = [0u8; 172];
    let id = unsafe { GetTimeZoneInformation(buf.as_mut_ptr()) };
    let rd = |o: usize| -> i64 {
        i32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) as i64
    };
    let bias = rd(0);
    let std_bias = rd(84);
    let dst_bias = rd(168);
    // 接口约定：UTC = 本地 + bias，所以本地偏移是 -bias。
    let extra = if id == 2 { dst_bias } else { std_bias };
    -(bias + extra)
}

#[cfg(not(windows))]
pub fn local_offset_minutes() -> i64 {
    0
}

/// 1970-01-01 起的天数 → (年, 月, 日)。Howard Hinnant 的 civil_from_days。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}

pub fn format_ms(ms: i64, fmt: &str) -> String {
    format_ms_offset(ms, fmt, local_offset_minutes())
}

/// 按 UTC 格式化（要"全世界同一把尺子"的日志就用这个）。
pub fn format_ms_utc(ms: i64, fmt: &str) -> String {
    format_ms_offset(ms, fmt, 0)
}

fn format_ms_offset(ms: i64, fmt: &str, offset_min: i64) -> String {
    let ms = ms + offset_min * 60_000;
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000) as u32;
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    let mut out = String::new();
    let mut it = fmt.chars().peekable();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('Y') => out.push_str(&format!("{y:04}")),
            Some('m') => out.push_str(&format!("{mo:02}")),
            Some('d') => out.push_str(&format!("{d:02}")),
            Some('H') => out.push_str(&format!("{h:02}")),
            Some('M') => out.push_str(&format!("{mi:02}")),
            Some('S') => out.push_str(&format!("{s:02}")),
            Some('L') => out.push_str(&format!("{millis:03}")),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// `Time.parts`：本地时区的 (年, 月, 日, 时, 分, 秒, 星期)。
/// 星期按 ISO 口径：1 = 周一 …… 7 = 周日。1970-01-01 是周四，拿它校准。
pub fn parts(ms: i64) -> (i64, u32, u32, i64, i64, i64, i64) {
    let ms = ms + local_offset_minutes() * 60_000;
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86400);
    let sod = secs.rem_euclid(86400);
    let (y, mo, d) = civil_from_days(days);
    let weekday = (days + 3).rem_euclid(7) + 1;
    (y, mo, d, sod / 3600, (sod % 3600) / 60, sod % 60, weekday)
}

pub fn parse_ms(text: &str, fmt: &str) -> Result<i64, String> {    parse_ms_offset(text, fmt, local_offset_minutes())
}

pub fn parse_ms_utc(text: &str, fmt: &str) -> Result<i64, String> {
    parse_ms_offset(text, fmt, 0)
}

fn parse_ms_offset(text: &str, fmt: &str, offset_min: i64) -> Result<i64, String> {
    let tc: Vec<char> = text.chars().collect();
    let fc: Vec<char> = fmt.chars().collect();
    let mut ti = 0usize;
    let mut fi = 0usize;
    let (mut y, mut mo, mut d, mut h, mut mi, mut s, mut ms) = (1970i64, 1u32, 1u32, 0i64, 0i64, 0i64, 0i64);
    let mut seen_date = false;
    while fi < fc.len() {
        let c = fc[fi];
        fi += 1;
        if c != '%' {
            if tc.get(ti) == Some(&c) {
                ti += 1;
                continue;
            }
            return Err(format!("时间文本在第 {ti} 个字符处与格式不符（要 `{c}`）"));
        }
        let spec = *fc.get(fi).ok_or_else(|| "格式以 `%` 结尾".to_string())?;
        fi += 1;
        let take = |n: usize, ti: &mut usize| -> Result<String, String> {
            if *ti + n > tc.len() {
                return Err("时间文本太短".into());
            }
            let s: String = tc[*ti..*ti + n].iter().collect();
            *ti += n;
            Ok(s)
        };
        match spec {
            'Y' => {
                y = take(4, &mut ti)?.parse().map_err(|_| "年份不是数字".to_string())?;
                seen_date = true;
            }
            'm' => {
                mo = take(2, &mut ti)?.parse().map_err(|_| "月份不是数字".to_string())?;
                seen_date = true;
            }
            'd' => {
                d = take(2, &mut ti)?.parse().map_err(|_| "日不是数字".to_string())?;
                seen_date = true;
            }
            'H' => h = take(2, &mut ti)?.parse().map_err(|_| "小时不是数字".to_string())?,
            'M' => mi = take(2, &mut ti)?.parse().map_err(|_| "分钟不是数字".to_string())?,
            'S' => s = take(2, &mut ti)?.parse().map_err(|_| "秒不是数字".to_string())?,
            'L' => ms = take(3, &mut ti)?.parse().map_err(|_| "毫秒不是数字".to_string())?,
            '%' => {
                if tc.get(ti) == Some(&'%') {
                    ti += 1;
                } else {
                    return Err("要一个 `%`".into());
                }
            }
            other => return Err(format!("不认识的格式占位 %{other}")),
        }
    }
    if !seen_date {
        // 只给时间：按 1970-01-01 当天算
    }
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return Err(format!("日期越界: {y}-{mo}-{d}"));
    }
    if !(0..24).contains(&h) || !(0..60).contains(&mi) || !(0..=60).contains(&s) {
        return Err(format!("时间越界: {h}:{mi}:{s}"));
    }
    let days = days_from_civil(y, mo, d);
    Ok(days * 86_400_000 + h * 3_600_000 + mi * 60_000 + s * 1000 + ms - offset_min * 60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_and_roundtrip() {
        // 本地时区下 epoch 0 不一定是 1970-01-01 00:00，用 UTC 入口钉住
        assert_eq!(format_ms_utc(0, "%Y-%m-%d %H:%M:%S"), "1970-01-01 00:00:00");
        // 本地解析 → 本地格式化必须原样回来（这是记账时间戳的用法）
        let t = parse_ms("2026-12-06 08:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!(format_ms(t, "%Y-%m-%d %H:%M:%S"), "2026-12-06 08:30:00");
        // UTC 通道自成闭环：出来什么、解析回去还是同一个时刻
        let u = format_ms_utc(t, "%Y-%m-%d %H:%M:%S %L");
        assert_eq!(parse_ms_utc(&u, "%Y-%m-%d %H:%M:%S %L").unwrap(), t);
        // 两个通道相差的正好是时区偏移
        let off = local_offset_minutes();
        let a = parse_ms("2026-12-06 08:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let b = parse_ms_utc("2026-12-06 08:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        assert_eq!((b - a) / 60_000, off);
    }

    #[test]
    fn errors() {
        assert!(parse_ms("2026-13-01", "%Y-%m-%d").is_err());
        assert!(parse_ms("2026-12-01", "%Y/%m/%d").is_err());
    }
}
