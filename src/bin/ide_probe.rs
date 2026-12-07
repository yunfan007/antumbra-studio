//! IDE 自身诊断的数据采集：帧时序、进程占用、配色对比度与检查行。
//!
//! 这里不碰任何被编辑的源码，也不运行编译器；采集对象只有 IDE 这个进程
//! 自己的渲染节奏、内存与句柄，以及界面配色、字体、布局这些内部事实。

use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Pass,
    Warn,
    Fail,
}

impl Level {
    pub fn tag(self) -> &'static str {
        match self {
            Level::Pass => "PASS",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        }
    }
}

pub struct CheckRow {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
}

impl CheckRow {
    pub fn new(name: &'static str, level: Level, detail: String) -> Self {
        Self { name, level, detail }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Footprint {
    pub working_set: u64,
    pub peak_working_set: u64,
    pub handles: u32,
    pub gdi: u32,
    pub user: u32,
}

#[cfg(windows)]
pub fn footprint() -> Footprint {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetGuiResources, GetProcessHandleCount, GR_GDIOBJECTS, GR_USEROBJECTS,
    };

    unsafe {
        let process = GetCurrentProcess();
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        let ok = GetProcessMemoryInfo(process, &mut counters, counters.cb);
        let mut handles = 0u32;
        let _ = GetProcessHandleCount(process, &mut handles);
        Footprint {
            working_set: if ok != 0 { counters.WorkingSetSize as u64 } else { 0 },
            peak_working_set: if ok != 0 { counters.PeakWorkingSetSize as u64 } else { 0 },
            handles,
            gdi: GetGuiResources(process, GR_GDIOBJECTS),
            user: GetGuiResources(process, GR_USEROBJECTS),
        }
    }
}

#[cfg(not(windows))]
pub fn footprint() -> Footprint {
    Footprint::default()
}

/// WCAG 2.x 相对对比度，返回 1.0–21.0。
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f32 {
    let la = luminance(a);
    let lb = luminance(b);
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

fn luminance(rgb: (u8, u8, u8)) -> f32 {
    fn channel(c: u8) -> f32 {
        let s = c as f32 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(rgb.0) + 0.7152 * channel(rgb.1) + 0.0722 * channel(rgb.2)
}

/// 渲染循环采样：帧间隔、长帧计数、压力测试。
pub struct FrameMonitor {
    last: Instant,
    samples: Vec<f32>,
    total: u64,
    jank: u64,
    stress_left: u32,
    stress_taken: Vec<f32>,
    stress_text: Option<String>,
}

impl FrameMonitor {
    pub fn new() -> Self {
        Self {
            last: Instant::now(),
            samples: Vec::with_capacity(240),
            total: 0,
            jank: 0,
            stress_left: 0,
            stress_taken: Vec::new(),
            stress_text: None,
        }
    }

    /// 记录一帧；返回 `true` 表示压力测试还在进行，需要继续请求重绘。
    pub fn sample(&mut self) -> bool {
        let dt = self.last.elapsed().as_secs_f32() * 1000.0;
        self.last = Instant::now();
        if dt > 0.05 && dt < 500.0 {
            self.total += 1;
            if dt > 33.4 {
                self.jank += 1;
            }
            if self.samples.len() >= 240 {
                self.samples.remove(0);
            }
            self.samples.push(dt);
        }
        if self.stress_left > 0 {
            self.stress_left -= 1;
            if dt > 0.05 && dt < 500.0 {
                self.stress_taken.push(dt);
            }
            if self.stress_left == 0 {
                let mut taken = self.stress_taken.clone();
                taken.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
                let avg = taken.iter().sum::<f32>() / taken.len().max(1) as f32;
                let p95 = taken
                    .get((taken.len() as f32 * 0.95) as usize)
                    .copied()
                    .unwrap_or(0.0);
                let max = taken.last().copied().unwrap_or(0.0);
                self.stress_text = Some(format!(
                    "{} 帧 · 均值 {:.2} ms · P95 {:.2} ms · 峰值 {:.2} ms",
                    taken.len(),
                    avg,
                    p95,
                    max
                ));
            }
            return true;
        }
        false
    }

    pub fn begin_stress(&mut self, frames: u32) {
        self.stress_left = frames;
        self.stress_taken.clear();
        self.stress_text = Some(format!("进行中（{frames} 帧）"));
    }

    pub fn stress_text(&self) -> Option<&str> {
        self.stress_text.as_deref()
    }

    pub fn stress_running(&self) -> bool {
        self.stress_left > 0
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn jank(&self) -> u64 {
        self.jank
    }

    pub fn avg(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        self.samples.iter().sum::<f32>() / self.samples.len() as f32
    }

    pub fn p95(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((sorted.len() as f32 * 0.95) as usize).min(sorted.len() - 1);
        sorted[idx]
    }

    pub fn max(&self) -> f32 {
        self.samples
            .iter()
            .copied()
            .fold(0.0_f32, |a, b| a.max(b))
    }

    pub fn fps(&self) -> f32 {
        let avg = self.avg();
        if avg > 0.0 {
            1000.0 / avg
        } else {
            0.0
        }
    }
}
