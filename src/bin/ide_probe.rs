//! IDE 自身诊断的数据采集：帧时序、进程占用、配色对比度与检查行。
//!
//! 这里不碰任何被编辑的源码，也不运行编译器；采集对象只有 IDE 这个进程
//! 自己的渲染节奏、内存与句柄，以及界面配色、字体、布局这些内部事实。

use std::time::Instant;

/// 一条自检的结论级别。
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Pass,
    Warn,
    Fail,
}

impl Level {
    /// 英文标签（`PASS`/`WARN`/`FAIL`），自检面板左边那一列。
    pub fn tag(self) -> &'static str {
        match self {
            Level::Pass => "PASS",
            Level::Warn => "WARN",
            Level::Fail => "FAIL",
        }
    }
}

/// 自检面板的一行：检查项名、结论、细节文本。
pub struct CheckRow {
    pub name: &'static str,
    pub level: Level,
    pub detail: String,
}

impl CheckRow {
    /// 造一行检查结果。
    pub fn new(name: &'static str, level: Level, detail: String) -> Self {
        Self { name, level, detail }
    }
}

/// 进程占用快照：工作集、峰值工作集、句柄数、GDI/USER 对象数。
///
/// GDI/USER 计数是 Windows 特有的资源泄漏指标：句柄不涨但 GDI 涨，
/// 说明画刷/字体/位图没释放。
/// 采集当前进程的占用（Windows 实现）。
#[derive(Clone, Copy, Default)]
pub struct Footprint {
    pub working_set: u64,
    pub peak_working_set: u64,
    pub handles: u32,
    pub gdi: u32,
    pub user: u32,
}

/// 非 Windows：没有这些计数器，返回全 0，自检面板显示“不适用”。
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
    /// 采到的帧数。
    total: u64,
    /// 卡顿帧数（超过一帧预算的帧）。
    jank: u64,
    stress_left: u32,
    stress_taken: Vec<f32>,
    /// 压力测试的当前状态文本（“进行中 120/300 帧”），没有在跑时返回 None。
    stress_text: Option<String>,
}

impl FrameMonitor {
    /// 建一个采集器：记录起始时刻，清空帧样本。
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

    /// 开始一段合成压力测试（连续重绘 N 帧），用于在没有用户输入时测帧率。
    pub fn begin_stress(&mut self, frames: u32) {
        self.stress_left = frames;
        self.stress_taken.clear();
        self.stress_text = Some(format!("进行中（{frames} 帧）"));
    }

    /// 压力测试的状态文本（“进行中（120 帧）”）；没在跑时返回 None。
    pub fn stress_text(&self) -> Option<&str> {
        self.stress_text.as_deref()
    }

    /// 压力测试是否还在跑。
    pub fn stress_running(&self) -> bool {
        self.stress_left > 0
    }

    /// 采到的帧数。
    pub fn total(&self) -> u64 {
        self.total
    }

    /// 卡顿帧数（超过一帧预算的帧）。
    pub fn jank(&self) -> u64 {
        self.jank
    }

    /// 平均帧时间（毫秒）。
    pub fn avg(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        self.samples.iter().sum::<f32>() / self.samples.len() as f32
    }

    /// 95 分位帧时间：比平均值更能说明“偶尔卡一下”。
    pub fn p95(&self) -> f32 {
        if self.samples.is_empty() {
            return 0.0;
        }
        let mut sorted = self.samples.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((sorted.len() as f32 * 0.95) as usize).min(sorted.len() - 1);
        sorted[idx]
    }

    /// 最慢一帧的时间。
    pub fn max(&self) -> f32 {
        self.samples
            .iter()
            .copied()
            .fold(0.0_f32, |a, b| a.max(b))
    }

    /// 由平均值折算的帧率。
    pub fn fps(&self) -> f32 {
        let avg = self.avg();
        if avg > 0.0 {
            1000.0 / avg
        } else {
            0.0
        }
    }
}
