//! UMBX 的执行器。
//!
//! 值模型是动态的：静态类型在 sema 里已经查过，运行期只需要能算对。
//! 指令集里没有算术和取下标，这两类都落到 `call.ext`，符号来自常量池。

use crate::gc::{Heap, Policy};
use crate::umbx::{FuncEntry, Instr, Module, CMP_EQ, CMP_GE, CMP_GT, CMP_LE, CMP_LT, CMP_NE};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 9.5：`--async-threads N` 落在进程级，run_with 每次按它决定要不要起线程池。
/// 默认 1 = 原来的单线程协作式调度，语义一点不改。
static ASYNC_THREADS: AtomicUsize = AtomicUsize::new(1);

/// 16.2 `kc run --async-threads N` 用它；N 小于 1 按 1 收。
pub fn set_async_threads(n: usize) {
    ASYNC_THREADS.store(n.max(1), Ordering::Relaxed);
}

/// 运行期值。
///
/// 容器与对象用 `Rc<RefCell<…>>` 共享：ARC-GC 下靠引用计数释放，
/// VERDICT 下靠簇裁决；两种策略共用同一套值表示，切换策略不用改 VM。
#[derive(Clone)]
pub enum V {
    Null,
    Int(i64),
    /// 4.2：decimal 落地为 128 位定点整数，值是"未缩放的整数"，小数点固定在第
    /// DEC_SCALE 位（4 位）。加减法直接算，乘法除一次 10^4，除法先乘 10^4，
    /// 都按四舍五入（远离 0）收敛到 scale=4——金额场景要的是这个，而不是 f64。
    Dec(i128),
    Float(f64),
    Bool(bool),
    Str(Rc<String>),
    Bytes(Rc<Vec<u8>>),
    List(Rc<RefCell<Vec<V>>>),
    Dict(Rc<RefCell<Vec<(V, V)>>>),
    Obj(Rc<RefCell<Obj>>),
    /// 11.3：wstr.view / cstr.view 的零拷贝视图，直接借用 bytes 的缓冲区
    View(Rc<Vec<u8>>),
    /// 还没接成真并发：现在是一个"已经算完的句柄"（M5 换线程池）。
    Task(Rc<RefCell<TaskState>>),
    /// 函数值（BCL 回调）：模块函数表下标
    Func(u32),
    /// 5.5：带捕获的 lambda —— 目标函数下标 + 创建时复制下来的捕获值（按值）或盒子（按引用）
    Closure(u32, Rc<Vec<V>>),
    /// 运行时句柄：套接字、通道、互斥、原子量（12 章 concurrency / net）
    Handle(Rc<RefCell<H>>),
}

/// 句柄背后的真东西。都是标准库对象，不引第三方。
pub enum H {
    Tcp(std::net::TcpStream),
    Listen(std::net::TcpListener),
    Chan(Rc<RefCell<std::collections::VecDeque<V>>>),
    Mutex(bool),
    Atomic(i64),
    /// 9.3：取消源。只有持有它的人能取消（9.8）
    Cancel(Rc<std::cell::Cell<bool>>),
    /// 11.2：直接交给 C 的指针（Handle ↔ void*）
    Raw(usize),
    /// 6.5：已经 close 过的句柄。close 之后资源当场放掉、只剩这个标记，
    /// 再对它做任何事都在运行期报错，而不是拿着一个已释放的描述符继续跑。
    Closed,
}

/// 堆上的对象：类型名 + 按槽号存的字段 + 按名字存的字段。
///
/// 按名字那份是给“编译期算不出偏移”的场景用的（错误对象、外部对象）；
/// 正常字段走槽号，快且省。
pub struct Obj {
    /// 堆里的对象 id（规范 10.2：释放按 id 升序摘边）。
    pub id: std::cell::Cell<usize>,
    /// 6.5：析构最多跑一次（返回边界按"最后一个持有者"触发，回收路径也可能碰它）
    pub deinit_done: std::cell::Cell<bool>,
    pub kind: String,
    pub fields: HashMap<u16, V>,
    /// 按名字取的字段：错误对象、外部对象这类编译期算不出偏移的用它。
    pub named: HashMap<String, V>,
}

/// 10.2.1（TRYREAP）：对象真的没人持有了。
/// 这是节拍器的免费探针——不必扫堆就知道"这一拍有没有新垃圾"，
/// 计数器由 `Obj` 的 Drop 累加。
impl Drop for Obj {
    fn drop(&mut self) {
        crate::gc::obj_died(self.id.get());
    }
}

/// 可跨线程复制的值（提交给后台任务的参数、任务的返回值）。
///
/// 和 `V` 分开：`Rc` 不能跨线程，复制一份纯数据过去最省事，也避免共享可变状态。
#[derive(Clone, Debug)]
pub enum CopyV {
    Null,
    Int(i64),
    Dec(i128),
    Float(f64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<CopyV>),
    Dict(Vec<(CopyV, CopyV)>),
}

fn to_copy(v: &V) -> Result<CopyV, String> {
    fn go(v: &V, depth: u32) -> Result<CopyV, String> {
        if depth > 64 {
            return Err("值嵌套超过 64 层".into());
        }
        Ok(match v {
            V::Null => CopyV::Null,
            V::Int(i) => CopyV::Int(*i),
            V::Dec(d) => CopyV::Dec(*d),
            V::Float(x) => CopyV::Float(*x),
            V::Bool(b) => CopyV::Bool(*b),
            V::Str(s) => CopyV::Str((**s).clone()),
            V::Bytes(b) => CopyV::Bytes((**b).clone()),
            V::View(b) => CopyV::Bytes((**b).clone()),
            V::List(l) => {
                let l = l.borrow();
                let mut out = Vec::with_capacity(l.len());
                for x in l.iter() {
                    out.push(go(x, depth + 1)?);
                }
                CopyV::List(out)
            }
            V::Dict(d) => {
                let d = d.borrow();
                let mut out = Vec::with_capacity(d.len());
                for (k, x) in d.iter() {
                    out.push((go(k, depth + 1)?, go(x, depth + 1)?));
                }
                CopyV::Dict(out)
            }
            V::Obj(_) => return Err("对象".into()),
            V::Task(_) => return Err("任务".into()),
            V::Func(_) => return Err("函数值".into()),
            V::Closure(..) => return Err("闭包".into()),
            V::Handle(_) => return Err("运行时句柄".into()),
        })
    }
    go(v, 0)
}

fn from_copy(c: CopyV) -> V {
    match c {
        CopyV::Null => V::Null,
        CopyV::Int(i) => V::Int(i),
        CopyV::Dec(d) => V::Dec(d),
        CopyV::Float(x) => V::Float(x),
        CopyV::Bool(b) => V::Bool(b),
        CopyV::Str(s) => V::Str(Rc::new(s)),
        CopyV::Bytes(b) => V::Bytes(Rc::new(b)),
        CopyV::List(l) => V::List(Rc::new(RefCell::new(l.into_iter().map(from_copy).collect()))),
        CopyV::Dict(d) => V::Dict(Rc::new(RefCell::new(
            d.into_iter().map(|(k, v)| (from_copy(k), from_copy(v))).collect(),
        ))),
    }
}

/// 9.5：worker 交回来的东西。错误分两种：程序里 throw 的值、VM 的致命错误字符串。
pub enum JobErr {
    Thrown(CopyV),
    Fatal(String),
}

/// 后台任务的一次产出：标准输出 + 结果（值或异常）。
///
/// 输出跟着结果一起回传，保证“任务里 print 的东西”出现在正确的位置。
pub struct JobOut {
    pub out: String,
    pub result: Result<CopyV, JobErr>,
}

struct Job {
    fi: u32,
    args: Vec<CopyV>,
    cancel: Arc<AtomicBool>,
    reply: Sender<JobOut>,
}

/// 9.5 的线程池：N 个常驻 worker，每个 worker 自己一份 Module 克隆与独立 Vm。
/// 任务体之间只能通过参数/返回值交换可搬的值；共享内存（对象、句柄）不跨线程。
pub struct Pool {
    queue: Arc<(Mutex<std::collections::VecDeque<Job>>, std::sync::Condvar)>,
    stop: Arc<AtomicBool>,
    handles: Vec<std::thread::JoinHandle<()>>,
    live: Arc<Mutex<Vec<Arc<AtomicBool>>>>,
}

impl Pool {
    fn submit(&self, fi: u32, args: Vec<CopyV>, cancel: Arc<AtomicBool>) -> Receiver<JobOut> {
        let (tx, rx) = mpsc::channel();
        self.live.lock().unwrap().push(cancel.clone());
        let (lock, cv) = &*self.queue;
        lock.lock().unwrap().push_back(Job {
            fi,
            args,
            cancel,
            reply: tx,
        });
        cv.notify_one();
        rx
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // 程序结束时还没 await 的任务也要能停下来，否则 join 会把进程挂住
        for f in self.live.lock().unwrap().iter() {
            f.store(true, Ordering::Relaxed);
        }
        self.stop.store(true, Ordering::Relaxed);
        {
            let (lock, cv) = &*self.queue;
            lock.lock().unwrap().clear();
            cv.notify_all();
        }
        for h in self.handles.drain(..) {
            let _ = h.join();
        }
    }
}

/// 一个异步任务的调度状态：是否跑完、结果、是否取消、异常、还没跑时要跑什么。
///
/// 单线程协作式调度：只有 `await` 与返回会让出执行权，所以这份状态不需要锁。
pub struct TaskState {
    pub done: bool,
    pub value: Option<V>,
    pub cancelled: bool,
    /// 9.2：spawn 出来的异常在 await 或 group 结束时才暴露
    pub error: Option<V>,
    /// 还没跑的任务记下要跑什么（9.5 单线程事件循环）
    pub func: u32,
    pub args: Vec<V>,
    pub started: bool,
    /// 所属 group（9.2 结构化并发）
    pub group: Option<u64>,
    pub name: String,
    /// 9.5：跑在线程池里的任务——结果从这里取，不再就地跑
    pub remote: Option<Receiver<JobOut>>,
    /// 9.5：让 worker 停下来的旗子（取消时置位）
    pub cancel_flag: Option<Arc<AtomicBool>>,
}

/// 9.2 / 9.3 / 9.4：一个作用域。group、cancel、timeout 都会压一层。
enum Scope {
    Group,
    Cancel(Rc<std::cell::Cell<bool>>),
    Timeout(u64),
}

/// 一个 group 的记账：子任务、第一个错误、其余错误、被压掉的条数（9.6）。
struct GroupCtx {
    id: u64,
    tasks: Vec<Rc<RefCell<TaskState>>>,
    cancelled: Rc<std::cell::Cell<bool>>,
}

impl fmt::Display for V {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            V::Null => write!(f, "null"),
            V::Int(i) => write!(f, "{i}"),
            V::Dec(d) => write!(f, "{}", fmt_dec(*d)),
            V::Float(x) => {
                if x.fract() == 0.0 {
                    write!(f, "{x:.0}")
                } else {
                    write!(f, "{x}")
                }
            }
            V::Bool(b) => write!(f, "{}", if *b { "true" } else { "false" }),
            V::Str(s) => write!(f, "{s}"),
            V::Bytes(b) => write!(f, "bytes({})", b.len()),
            V::View(b) => write!(f, "{}", decode_view(b)),
            V::List(l) => {
                let items: Vec<String> = l.borrow().iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", items.join(", "))
            }
            V::Dict(d) => {
                let items: Vec<String> = d
                    .borrow()
                    .iter()
                    .map(|(k, v)| format!("{k}: {v}"))
                    .collect();
                write!(f, "{{{}}}", items.join(", "))
            }
            V::Obj(o) => write!(f, "<{}>", o.borrow().kind),
            V::Task(_) => write!(f, "<task>"),
            V::Func(fi) => write!(f, "<func {fi}>"),
            V::Closure(fi, n) => write!(f, "<closure {fi} caps={}>", n.len()),
            V::Handle(h) => write!(
                f,
                "<{}>",
                match &*h.borrow() {
                    H::Tcp(_) => "TcpStream",
                    H::Listen(_) => "TcpListener",
                    H::Chan(_) => "Channel",
                    H::Mutex(_) => "Mutex",
                    H::Atomic(_) => "Atomic",
                    H::Cancel(_) => "CancelSource",
                    H::Raw(_) => "Opaque",
                    H::Closed => "Handle(closed)",
                }
            ),
        }
    }
}

impl PartialEq for V {
    fn eq(&self, other: &V) -> bool {
        match (self, other) {
            (V::Null, V::Null) => true,
            (V::Int(a), V::Int(b)) => a == b,
            (V::Dec(a), V::Dec(b)) => a == b,
            (V::Float(a), V::Float(b)) => a == b,
            (V::Int(a), V::Float(b)) => *a as f64 == *b,
            (V::Float(a), V::Int(b)) => *a == *b as f64,
            (V::Bool(a), V::Bool(b)) => a == b,
            (V::Str(a), V::Str(b)) => a == b,
            (V::List(a), V::List(b)) => *a.borrow() == *b.borrow(),
            (V::Obj(a), V::Obj(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

/// VM 的两种“往上跳”：用户异常（可被 `try` 捕获）与致命错误（不可捕获）。
///
/// 分开是为了让 `catch` 不会误吞“栈溢出”“指令非法”这类必须让进程停下的问题。
pub enum Trap {
    Throw(V),
    Fatal(String),
}

/// 指令执行的统一返回类型：`Ok` 继续，`Err(Trap)` 往上跳。
pub type R<T> = Result<T, Trap>;
/// BCL 里 dict 的统一表示：有序 (键, 值) 向量，靠 Rc<RefCell> 共享。
type DictRef = Rc<RefCell<Vec<(V, V)>>>;

/// try 的一个待命处理器。
#[derive(Clone, Copy)]
struct CatchHandler {
    target: usize,
    stack: usize,
    scopes: usize,
    groups: usize,
}

struct Frame {
    /// 帧身份。异常跨帧投递时靠它判断"处理器到底属于谁的 exec 循环"
    id: u64,
    func: usize,
    pc: usize,
    locals: Vec<V>,
    args: Vec<V>,
    /// 处理器表：入口 / 栈深 / 处理器深 / 作用域深 / 并发组深
    handlers: Vec<CatchHandler>,
    stack_base: usize,
    /// 进帧时的作用域与并发组深度，异常丢帧时按它回退
    scopes: usize,
    groups: usize,
    /// 这一帧是自己带 exec 循环进来的（call / call_into_value）
    owns_loop: bool,
    /// 本函数指令段的右边界（下一个函数起点 / 代码段末尾）。
    /// 缺 ret 的函数跑到这里就按 null 返回，绝不顺着掉进下一个函数。
    code_end: usize,
}

/// 单步的方向。和 Penumbra 的 CLI 调试器同一套语义：
/// Into 进函数、Over 只在同一调用深度上换行、Out 等当前函数返回。
#[derive(Clone, Copy, PartialEq, Eq)]
enum StepMode {
    Into,
    Over(usize),
    Out(usize),
}

/// 交互式调试的状态。`kc run --debug` 时挂在 Vm 上，
/// 断点/单步命中就停下来读一条 stdin 命令，而不是一次性退出。
pub(crate) struct DebugCtl {
    breaks: std::collections::BTreeSet<u32>,
    watches: std::collections::BTreeSet<usize>,
    step: Option<StepMode>,
    /// 刚从一个暂停里恢复：放过眼前这条指令，别立刻又停在原地。
    skip_next: bool,
    /// 上一次停下的位置，单步用它判断"进入下一行"
    stop_line: u32,
    stop_depth: usize,
    /// 刚从这个断点行恢复：本行不再重复命中，等执行到别的行再解除。
    /// 没有它，"在断点行上按 next"会一步都走不动。
    bp_skip: Option<u32>,
    /// `vm.out` 里哪些已经当作 @@OUT 发出去了，剩下的下次暂停再发
    out_pos: usize,
}

/// 调试器退出（用户 q 或 IDE 关会话）用的内部 Trap 文案，不当错误报。
const DBG_ABORT: &str = "\u{0}dbg-abort";

/// 协议字段不能带换行和制表符，否则 IDE 那一行就断了。
fn dbg_field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

/// 解释器实例。一个 `Vm` 对应一次执行：栈、帧、作用域、全局、堆都随它生灭。
///
/// 复用 `Vm` 跑第二个模块是不允许的：类型表与堆里的对象都绑在这次执行上。
pub struct Vm<'m> {
    m: &'m Module,
    stack: Vec<V>,
    frames: Vec<Frame>,
    out: String,
    pub steps: u64,
    /// 第 10 章的内存模型状态（VERDICT 簇表 / ARC 灰队列）
    pub heap: Heap,
    /// 防止析构里再触发裁决
    in_sweep: bool,
    /// 9.2–9.4：作用域栈（group / cancel / timeout）
    scopes: Vec<Scope>,
    /// 5.4：模块级可变全局。`__globals_init` 在 main 之前把它们填好，
    /// 之后 `global.get.<名>` / `global.set.<名>` 读写这张表。
    globals: HashMap<String, V>,
    /// 16.2：`kc run x.krt -- a b` 之后交给程序的参数。
    /// `Env.args` / `Cli.args` 读它——程序 argv 不能去翻 kc 自己的命令行。
    argv: Vec<String>,
    /// 未结束的 group，按栈对齐
    groups: Vec<GroupCtx>,
    next_group: u64,
    /// 帧身份发号器
    next_frame: u64,
    /// 16.1：断点行与"已经停下过"的标记
    bp: Option<u32>,
    bp_done: bool,
    /// 16.1：单步 —— 再执行 N 条指令就停（沿途逐条打印位置）
    step: Option<u32>,
    step_n: u32,
    /// 交互式调试（`kc run --debug`）。None 时就是普通一次性运行。
    debug: Option<DebugCtl>,
    /// 6.5：返回边界上"最后一个持有者刚消失"的对象，等 exec 循环安全点上调 deinit
    pending_deinit: Vec<V>,
    /// 10.2.1（TRYREAP）：还有多少条指令到下一次复判
    reap_left: u32,
    /// 上次复判时的账本大小。没涨说明这一拍连新对象都没分配，不必再走一遍闭包
    reap_mark: usize,
    /// 上次复判时的对象死亡计数（`Obj::Drop` 累加）。对象死了账本却不变，
    /// 只有这个计数能看见——这也是"没人持有了"唯一的免费信号。
    reap_deaths: u64,
    /// 9.5：只有主 Vm 持线程池；worker 自己的 Vm 是 None，spawn 就地跑。
    pool: Option<Rc<Pool>>,
    /// 9.5：worker 的停机旗子，取消时置位；每轮指令检查一次
    abort: Option<Arc<AtomicBool>>,
}

/// 16.1 的断点停机信号：不是错误，run_debug 会把它翻译成"停在断点"。
const BP_STOP: &str = "\u{0}bp-stop";

impl<'m> Vm<'m> {
    /// 16.1：pc → 源码行（行号表里最后一个 pc' ≤ pc 的行）
    fn line_of(&self, pc: u32) -> Option<u32> {
        let t = &self.m.lines;
        if t.is_empty() {
            return None;
        }
        let i = match t.binary_search_by_key(&pc, |(p, _)| *p) {
            Ok(i) => i,
            Err(0) => return None,
            Err(i) => i - 1,
        };
        Some(t[i].1)
    }

    /// 16.1：当前位置（行号 + 函数名），单步打印与停下面板都用它。
    fn here(&self) -> (u32, String) {
        let (pc, fi) = match self.frames.last() {
            Some(fr) => (fr.pc, fr.func),
            None => return (0, "?".into()),
        };
        let fname = self
            .m
            .funcs
            .get(fi)
            .and_then(|fe| self.m.consts.get(fe.name as usize))
            .cloned()
            .unwrap_or_else(|| "?".into());
        (self.line_of(pc as u32).unwrap_or(0), fname)
    }

    fn func_name(&self, fi: usize) -> String {
        self.m
            .funcs
            .get(fi)
            .and_then(|fe| self.m.consts.get(fe.name as usize))
            .cloned()
            .unwrap_or_else(|| "?".into())
    }

    fn local_name(&self, fi: usize, slot: usize) -> Option<&str> {
        self.m
            .local_names
            .iter()
            .find(|(f, s, _)| *f as usize == fi && *s as usize == slot)
            .map(|(_, _, n)| n.as_str())
    }

    /// 程序输出还没走 @@OUT 的那一段，按完整行发出去；半行留着等下次。
    fn debug_flush_out(&mut self, d: &mut DebugCtl) {
        if d.out_pos >= self.out.len() {
            return;
        }
        let tail = self.out[d.out_pos..].to_string();
        let mut consumed = 0usize;
        for part in tail.split_inclusive('\n') {
            if !part.ends_with('\n') {
                break;
            }
            consumed += part.len();
            println!("@@OUT\t{}", dbg_field(part.trim_end_matches(['\n', '\r'])));
        }
        d.out_pos += consumed;
    }

    /// 这一条指令该不该停：先看过不过单步条件，再看断点。
    fn debug_should_stop(&mut self, pc: usize) -> bool {
        let depth = self.frames.len();
        let line = self.line_of(pc as u32).unwrap_or(0);
        let Some(d) = self.debug.as_mut() else {
            return false;
        };
        if d.skip_next {
            d.skip_next = false;
            return false;
        }
        // 断点行恢复后先放过本行；执行到别的行说明真的走开了，解除屏蔽。
        if let Some(skip) = d.bp_skip {
            if line != skip {
                d.bp_skip = None;
            }
        }
        if let Some(mode) = d.step {
            let hit = match mode {
                StepMode::Into => line != d.stop_line || depth != d.stop_depth,
                StepMode::Over(at) => depth <= at && line != d.stop_line,
                StepMode::Out(at) => depth < at,
            };
            if hit {
                return true;
            }
        }
        d.bp_skip.is_none() && d.breaks.contains(&line)
    }

    /// 停下来，把 @@STOP/@@FRAME/@@LOCAL/@@WATCH 打给 IDE，然后读一条命令。
    /// 读完只更新断点表和单步方向，继续在原来的循环里跑，不重建 VM。
    fn debug_pause(&mut self) -> Result<(), Trap> {
        let mut d = self.debug.take().expect("debug_pause 在没有会话时被调用");
        self.debug_print_snapshot(&mut d);
        let depth = self.frames.len();
        let (line, _) = self.here();
        let mut next_step: Option<StepMode> = None;
        let mut quit = false;
        loop {
            let mut cmd = String::new();
            match std::io::stdin().read_line(&mut cmd) {
                Ok(0) => {
                    quit = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => {
                    quit = true;
                    break;
                }
            }
            let mut parts = cmd.split_whitespace();
            let Some(head) = parts.next() else { continue };
            match head.to_ascii_lowercase().as_str() {
                "c" | "continue" | "cont" => break,
                "n" | "next" => {
                    next_step = Some(StepMode::Over(depth));
                    break;
                }
                "s" | "step" => {
                    next_step = Some(StepMode::Into);
                    break;
                }
                "f" | "finish" | "out" => {
                    next_step = Some(StepMode::Out(depth));
                    break;
                }
                "q" | "quit" | "exit" => {
                    quit = true;
                    break;
                }
                "b" | "break" => match parts.next().and_then(|s| s.parse::<u32>().ok()) {
                    Some(n) => {
                        d.breaks.insert(n);
                        println!("@@OK\tbreak {n}");
                    }
                    None => println!("@@ERROR\tbreak 需要行号"),
                },
                "d" | "delete" | "del" => match parts.next().and_then(|s| s.parse::<u32>().ok()) {
                    Some(n) => {
                        d.breaks.remove(&n);
                        println!("@@OK\tdelete {n}");
                    }
                    None => println!("@@ERROR\tdelete 需要行号"),
                },
                "p" | "print" => match parts.next().and_then(|s| s.parse::<usize>().ok()) {
                    Some(slot) => {
                        let text = self
                            .frames
                            .last()
                            .and_then(|fr| fr.locals.get(slot).map(|v| (fr.func, format!("{v}"))))
                            .map(|(fi, v)| match self.local_name(fi, slot) {
                                Some(n) => format!("{n} = {v}"),
                                None => format!("[{slot}] = {v}"),
                            });
                        match text {
                            Some(t) => println!("@@LOCAL\t{}\t{slot}\t{}", depth.saturating_sub(1), dbg_field(&t)),
                            None => println!("@@ERROR\t当前帧没有 slot {slot}"),
                        }
                    }
                    None => println!("@@ERROR\tp 需要槽号"),
                },
                "watch" => match parts.next().and_then(|s| s.parse::<usize>().ok()) {
                    Some(slot) => {
                        d.watches.insert(slot);
                        println!("@@OK\twatch {slot}");
                    }
                    None => println!("@@ERROR\twatch 需要槽号"),
                },
                "unwatch" => {
                    if let Some(slot) = parts.next().and_then(|s| s.parse::<usize>().ok()) {
                        d.watches.remove(&slot);
                    }
                }
                "info" => self.debug_print_snapshot(&mut d),
                other => println!("@@ERROR\t未知命令 {other}"),
            }
        }
        d.step = next_step;
        d.skip_next = true;
        d.stop_line = line;
        d.stop_depth = depth;
        d.bp_skip = Some(line);
        self.debug = Some(d);
        if quit {
            return Err(Trap::Fatal(DBG_ABORT.into()));
        }
        Ok(())
    }

    fn debug_print_snapshot(&mut self, d: &mut DebugCtl) {
        self.debug_flush_out(d);
        let (line, fname) = self.here();
        println!("@@STOP\t{}\t{}", line, dbg_field(&fname));
        let depth = self.frames.len();
        for i in 0..depth {
            let (fline, fi) = {
                let fr = &self.frames[i];
                (self.line_of(fr.pc as u32).unwrap_or(0), fr.func)
            };
            println!(
                "@@FRAME\t{i}\t{fline}\t{}\t{fi}",
                dbg_field(&self.func_name(fi))
            );
        }
        if let Some(fr) = self.frames.last() {
            let fi = fr.func;
            for (slot, v) in fr.locals.iter().enumerate().take(96) {
                let text = match self.local_name(fi, slot) {
                    Some(n) => format!("{n} = {v}"),
                    None => format!("[{slot}] = {v}"),
                };
                println!(
                    "@@LOCAL\t{}\t{slot}\t{}",
                    depth.saturating_sub(1),
                    dbg_field(&text)
                );
            }
            // 形参不在 local_names 里（模块只存了 argc），但值是有的。
            // 用 9000+ 的假槽号单独列出来，免得和真局部抢号。
            for (i, v) in fr.args.iter().enumerate().take(24) {
                println!(
                    "@@LOCAL\t{}\t{}\targ{i} = {}",
                    depth.saturating_sub(1),
                    9000 + i,
                    dbg_field(&format!("{v}"))
                );
            }
        }
        let slots: Vec<usize> = d.watches.iter().copied().collect();
        for slot in slots {
            if let Some(v) = self
                .frames
                .last()
                .and_then(|fr| fr.locals.get(slot).map(|v| format!("{v}")))
            {
                println!("@@WATCH\t{slot}\t{}", dbg_field(&v));
            }
        }
        println!(
            "@@HINT\t(c)ontinue (n)ext (s)tep (f)inish b <line> d <line> p <slot> watch <slot> info q"
        );
    }

    /// 运行结束（正常/异常/用户退出都走这里）：把剩余输出发完，再报 @@END。
    fn debug_finish(&mut self, result: &str) {
        if let Some(mut d) = self.debug.take() {
            self.debug_flush_out(&mut d);
            // 最后一行可能没有换行（`Console.print`），收尾时补发，别丢输出。
            if d.out_pos < self.out.len() {
                let tail = self.out[d.out_pos..].trim_end_matches(['\r', '\n']).to_string();
                if !tail.is_empty() {
                    println!("@@OUT\t{}", dbg_field(&tail));
                }
            }
            println!("@@END\t{}\t{}", self.steps, dbg_field(result));
        }
    }

    /// 16.1 的"查看"面板：位置、局部、external_in、对象 id、簇的 external_in 计数。
    /// 断点命中与单步停止共用；只读，不改变执行状态。
    fn dbg_panel(&mut self, why: &str) {
        let (line, fname) = self.here();
        let (slots, args) = match self.frames.last() {
            Some(fr) => (fr.locals.clone(), fr.args.clone()),
            None => return,
        };
        self.out
            .push_str(&format!("{why}：第 {line} 行（函数 {fname}）\n"));
        // 14.4 的局部变量名表：有名就按名打，没有就退回槽号
        let fi = self.frames.last().map(|f| f.func).unwrap_or(0);
        for (i, v) in slots.iter().enumerate().take(12) {
            let nm = self
                .m
                .local_names
                .iter()
                .find(|(f, s, _)| *f as usize == fi && *s as usize == i)
                .map(|(_, _, n)| n.as_str());
            match nm {
                Some(n) => self.out.push_str(&format!("  局部 {n}[{i}] = {v}\n")),
                None => self.out.push_str(&format!("  局部[{i}] = {v}\n")),
            }
        }
        if args.is_empty() {
            self.out.push_str("  external_in：0 个\n");
        } else {
            self.out
                .push_str(&format!("  external_in（{} 个）\n", args.len()));
            for (i, v) in args.iter().enumerate().take(8) {
                self.out.push_str(&format!("    参数[{i}] = {v}\n"));
            }
        }
        let mut ids: Vec<usize> = self.heap.objs.keys().copied().collect();
        ids.sort_unstable();
        if ids.is_empty() {
            self.out.push_str("  对象 id：（堆为空）\n");
        } else {
            let shown: Vec<String> = ids
                .iter()
                .take(12)
                .map(|i| {
                    let k = self
                        .heap
                        .objs
                        .get(i)
                        .map(|m| m.kind.clone())
                        .unwrap_or_default();
                    format!("{i}:{k}")
                })
                .collect();
            self.out.push_str(&format!(
                "  对象 id（共 {} 个）：{}\n",
                ids.len(),
                shown.join(", ")
            ));
        }
        let mut cl: Vec<(u32, i64)> = self
            .heap
            .clusters
            .iter()
            .map(|(k, c)| (*k, c.ext_in))
            .filter(|(_, n)| *n != 0)
            .collect();
        cl.sort_unstable();
        if !cl.is_empty() {
            let s: Vec<String> = cl.iter().map(|(k, n)| format!("site {k}={n}")).collect();
            self.out
                .push_str(&format!("  簇 external_in：{}\n", s.join(", ")));
        }
    }
}

/// `--gc-trace` 用：返回值里带上回收日志（规范 10.4 的验收证据）。
pub fn run_traced(m: &Module, argv: &[String], trace: bool) -> Result<(String, String), String> {
    run_with(m, argv, trace, None, None, None).map(|r| (r.out, r.log))
}

/// 10.4：`--gc-stats` 用——跑一遍，把堆快照一起带回来。
pub fn run_stats(m: &Module, argv: &[String]) -> Result<RunOut, String> {
    run_with(m, argv, false, None, None, None)
}

/// 16.1：断点 + 单步。`step = Some(n)` 表示再执行 n 条指令就停，沿途逐条打印位置。
pub fn run_debug_full(
    m: &Module,
    argv: &[String],
    bp: Option<u32>,
    step: Option<u32>,
) -> Result<(String, String, bool), String> {
    run_with(m, argv, false, bp, step, None).map(|r| (r.out, r.log, r.stopped))
}

/// 16.2：交互式调试。停在入口/断点/单步位置，读 stdin 的一条命令再继续。
/// 协议与 Penumbra 的 `pnb debug` 同一套 @@STOP/@@FRAME/@@LOCAL/@@END，IDE 不必分叉。
pub fn run_debug_repl(
    m: &Module,
    argv: &[String],
    breaks: &[u32],
) -> Result<(String, String), String> {
    let ctl = DebugCtl {
        breaks: breaks.iter().copied().collect(),
        watches: std::collections::BTreeSet::new(),
        // 入口就停一次：IDE 打开会话先看到 main 的第一行，和 Penumbra 一致
        step: Some(StepMode::Into),
        skip_next: false,
        stop_line: 0,
        stop_depth: 0,
        bp_skip: None,
        out_pos: 0,
    };
    run_with(m, argv, false, None, None, Some(ctl)).map(|r| (String::new(), r.log))
}

/// 一次运行的产物：程序输出、回收日志、是否停在断点、堆快照。
pub struct RunOut {
    pub out: String,
    pub log: String,
    pub stopped: bool,
    pub stats: crate::gc::Stats,
    /// 运行结束时仍存活的对象数
    pub live: usize,
    /// `--gc-stats` 的完整快照（10.4）
    pub heap_text: String,
}

fn run_with(
    m: &Module,
    argv: &[String],
    trace: bool,
    bp: Option<u32>,
    step: Option<u32>,
    debug: Option<DebugCtl>,
) -> Result<RunOut, String> {
    let parallel = ASYNC_THREADS.load(Ordering::Relaxed);
    if parallel > 1 {
        // K-A010：线程池里的任务各自一份 VM，没有共享堆。全局变量是跨任务共享的
        // 可变状态，本轮不给它假装同步——直接拒绝，让人显式选单线程或去掉全局。
        if crate::vm::uses_globals(m) {
            return Err(
                "K-A010 程序里有可变全局，`--async-threads` 不支持跨线程共享全局；\
                 去掉 `--async-threads` 或把状态改成参数传递"
                    .into(),
            );
        }
    }
    let policy = match m.gc {
        crate::umbx::Gc::Verdict => Policy::Verdict,
        crate::umbx::Gc::ArcGc => Policy::ArcGc,
    };
    let mut vm = Vm::bare(m, policy, trace, bp, step, None);
    vm.debug = debug;
    vm.argv = argv.to_vec();
    if parallel > 1 {
        let module = Arc::new(m.clone());
        vm.pool = Some(Rc::new(Pool::new(parallel, module)));
    }
    let args: Vec<V> = argv.iter().map(|a| V::Str(Rc::new(a.clone()))).collect();
    // 11.4：回调要能从 C 回到这个 Vm 里执行
    set_current_vm(&mut vm as *mut Vm as usize);
    // 5.4：全局初始化在 main 之前跑一次
    let init_idx = m
        .funcs
        .iter()
        .position(|f| m.consts.get(f.name as usize).map(|s| s == "__globals_init").unwrap_or(false));
    if let Some(i) = init_idx {
        match vm.call(i, Vec::new()) {
            Ok(_) => {}
            Err(Trap::Fatal(s)) => return Err(format!("全局初始化失败：{s}")),
            Err(Trap::Throw(v)) => {
            return Err(format!("全局初始化失败：未捕获的异常 {}", throw_text(&v)))
        }
        }
    }
    let r0 = vm.call(m.entry as usize, args);
    // 6.5：main 返回后还有没跑的析构，在这里补完（安全点之外没有 exec 循环了）
    while let Some(v) = vm.pending_deinit.pop() {
        vm.run_deinit(v);
    }
    let r = match r0 {
        // 9.1：入口本身也可能是 async；runner 充当顶层 await
        Ok(V::Task(t)) => {
            let _ = vm.run_task(&t);
            let st = t.borrow();
            match st.error.clone() {
                Some(e) => Err(format!("未捕获的异常：{}", throw_text(&e))),
                None => Ok((vm.out.clone(), false)),
            }
        }
        Ok(_) => Ok((vm.out.clone(), false)),
        Err(Trap::Throw(v)) => Err(format!("未捕获的异常：{}", throw_text(&v))),
        // 16.1：断点停机不是错误
        Err(Trap::Fatal(s)) if s == BP_STOP => Ok((vm.out.clone(), true)),
        // 16.2：用户在暂停里 q 了，按正常结束处理
        Err(Trap::Fatal(s)) if s == DBG_ABORT => Ok((vm.out.clone(), false)),
        Err(Trap::Fatal(s)) => Err(s),
    };
    // 交互式调试：把最后的输出与 @@END 补上，IDE 才知道会话结束
    if vm.debug.is_some() {
        let msg = match &r {
            Ok(_) => "ok".to_string(),
            Err(e) => e.clone(),
        };
        vm.debug_finish(&msg);
    }
    // 10.4：快照要在 heap 还活着的时候取
    // 10.2.1：进程结束前把待复判的簇收尾——推迟只是"这一次不处理"，不是判决。
    // 每轮最多 64 次返回边界，够把任何被预算拆散的簇收干净；没进展就停，不会空转。
    vm.drain_verdict(64);
    let stats = vm.heap.stats;
    let live = vm.heap.objs.len();
    let heap_text = vm.heap.summary();
    // 日志要在收尾之后取，否则收尾那一轮的裁决记不进 --gc-trace
    let log = vm.heap.log.join("\n");
    set_current_vm(0);
    r.map(|(out, stopped)| RunOut {
        out,
        log,
        stopped,
        stats,
        live,
        heap_text,
    })
}

/// 16.3：一个 `@test` 函数的执行结果。
pub struct TestResult {
    pub name: String,
    pub err: Option<String>,
}

/// 16.1 / 14.2：测试模式才允许覆盖回收策略（命令行不得覆盖模块头）。
/// 覆盖与否由调用方打日志留痕，这里只管用哪个策略。
pub fn run_tests_with(
    m: &Module,
    filter: &str,
    gc_override: Option<Policy>,
) -> (Vec<TestResult>, String) {
    let policy = gc_override.unwrap_or(match m.gc {
        crate::umbx::Gc::Verdict => Policy::Verdict,
        crate::umbx::Gc::ArcGc => Policy::ArcGc,
    });
    let mut vm = Vm::bare(m, policy, false, None, None, None);
    set_current_vm(&mut vm as *mut Vm as usize);
    let mut results = Vec::new();
    for (name, id) in &m.tests {
        let short = name.rsplit('.').next().unwrap_or(name).to_string();
        if !filter.is_empty() && !short.contains(filter) && !name.contains(filter) {
            continue;
        }
        vm.frames.clear();
        vm.stack.clear();
        let err = match vm.call(*id as usize, Vec::new()) {
            Ok(v) => match v {
                // 9.1：async 测试返回 Task；runner 充当 await，把 Task 跑完
                V::Task(t) => match vm.run_task(&t) {
                    Ok(()) => {
                        let st = t.borrow();
                        st.error.clone().map(|e| format!("{e}"))
                    }
                    Err(Trap::Throw(e)) => Some(format!("{e}")),
                    Err(Trap::Fatal(s)) => Some(s),
                },
                _ => None,
            },
            Err(Trap::Throw(v)) => Some(format!("{v}")),
            Err(Trap::Fatal(s)) => Some(s),
        };
        vm.frames.clear();
        vm.stack.clear();
        results.push(TestResult { name: short, err });
    }
    set_current_vm(0);
    (results, vm.out.clone())
}

/// 5.4 的全局变量与 9.5 的线程池不共存：worker 各有各的 Vm，没有共享堆。
fn uses_globals(m: &Module) -> bool {
    m.consts.iter().any(|c| {
        c.starts_with("global.get.") || c.starts_with("global.set.") || c == "__globals_init"
    })
}

impl Pool {
    fn new(n: usize, module: Arc<Module>) -> Pool {
        let queue: Arc<(Mutex<std::collections::VecDeque<Job>>, std::sync::Condvar)> =
            Arc::new((Mutex::new(std::collections::VecDeque::new()), std::sync::Condvar::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let live = Arc::new(Mutex::new(Vec::new()));
        let policy = match module.gc {
            crate::umbx::Gc::Verdict => Policy::Verdict,
            crate::umbx::Gc::ArcGc => Policy::ArcGc,
        };
        let mut handles = Vec::new();
        for i in 0..n {
            let q = Arc::clone(&queue);
            let m = Arc::clone(&module);
            let st = Arc::clone(&stop);
            handles.push(
                std::thread::Builder::new()
                    .name(format!("krait-worker-{i}"))
                    .spawn(move || loop {
                        let job = {
                            let (lock, cv) = &*q;
                            let mut g = lock.lock().unwrap();
                            while g.is_empty() && !st.load(Ordering::Relaxed) {
                                g = cv.wait_timeout(g, Duration::from_millis(20)).unwrap().0;
                            }
                            if st.load(Ordering::Relaxed) {
                                return;
                            }
                            g.pop_front()
                        };
                        let Some(job) = job else { return };
                        let mut vm = Vm::bare(&m, policy, false, None, None, Some(job.cancel));
                        // 11.4：worker 线程的 FFI 回调也要回到本线程这具 Vm
                        set_current_vm(&mut vm as *mut Vm as usize);
                        let args: Vec<V> = job.args.into_iter().map(from_copy).collect();
                        let r = vm.call(job.fi as usize, args);
                        while let Some(v) = vm.pending_deinit.pop() {
                            vm.run_deinit(v);
                        }
                        let out = std::mem::take(&mut vm.out);
                        let result = match r {
                            Ok(v) => to_copy(&v).map_err(|e| {
                                JobErr::Fatal(format!("K-A010 任务返回值不能跨线程（{e}）"))
                            }),
                            Err(Trap::Throw(v)) => match to_copy(&v) {
                                Ok(c) => Err(JobErr::Thrown(c)),
                                Err(e) => Err(JobErr::Fatal(format!(
                                    "K-A010 任务抛出的值不能跨线程（{e}）"
                                ))),
                            },
                            Err(Trap::Fatal(s)) => Err(JobErr::Fatal(s)),
                        };
                        let _ = job.reply.send(JobOut { out, result });
                    })
                    .expect("起不了线程池的 worker"),
            );
        }
        Pool {
            queue,
            stop,
            handles,
            live,
        }
    }
}

impl<'m> Vm<'m> {
    /// 9.5：一具空 Vm。run_with 与 worker 都用它，省得字段列表两处漂移。
    pub(crate) fn bare(
        m: &'m Module,
        policy: Policy,
        trace: bool,
        bp: Option<u32>,
        step: Option<u32>,
        abort: Option<Arc<AtomicBool>>,
    ) -> Vm<'m> {
        Vm {
            m,
            stack: Vec::new(),
            frames: Vec::new(),
            out: String::new(),
            steps: 0,
            heap: Heap::new(policy, trace),
            in_sweep: false,
            scopes: Vec::new(),
            globals: HashMap::new(),
            argv: Vec::new(),
            groups: Vec::new(),
            next_group: 0,
            next_frame: 0,
            bp,
            bp_done: false,
            step,
            step_n: 0,
            debug: None,
            pending_deinit: Vec::new(),
            reap_left: crate::gc::REAP_INTERVAL,
            reap_mark: 0,
            reap_deaths: 0,
            pool: None,
            abort,
        }
    }
}

impl<'m> Vm<'m> {
    /// 9.7 的顺序固定：先让 finally 跑完（unwind 走处理器与 finally 展开），再抛 CancelError。
    fn cancel_trap(&self) -> Option<V> {
        for s in self.scopes.iter().rev() {
            match s {
                Scope::Cancel(f) if f.get() => return Some(cancel_error()),
                Scope::Timeout(d) if now_ms() > *d => return Some(timeout_error()),
                _ => {}
            }
        }
        None
    }

    /// 9.2：跑到完成（单线程事件循环里就是就地跑）。错误留在任务里，不就地抛。
    fn run_task(&mut self, t: &Rc<RefCell<TaskState>>) -> R<()> {
        if t.borrow().done {
            return Ok(());
        }
        // 9.5：提交给线程池的任务只等结果，不在本线程跑函数体
        if t.borrow().remote.is_some() {
            return self.join_remote(t);
        }
        let (fi, args, cancelled, group) = {
            let st = t.borrow();
            (st.func, st.args.clone(), st.cancelled, st.group)
        };
        // 所属 group 已被取消：直接以 CancelError 结束，不跑函数体
        let group_cancelled = match group {
            Some(g) => self
                .groups
                .iter()
                .find(|c| c.id == g)
                .map(|c| c.cancelled.get())
                .unwrap_or(false),
            None => false,
        };
        if cancelled || group_cancelled {
            let mut st = t.borrow_mut();
            st.cancelled = true;
            st.error = Some(cancel_error());
            st.done = true;
            return Ok(());
        }
        t.borrow_mut().started = true;
        let r = self.call_into_value(fi as usize, args);
        let mut st = t.borrow_mut();
        match r {
            Ok(v) => st.value = Some(v),
            Err(Trap::Throw(e)) => st.error = Some(e),
            Err(Trap::Fatal(s)) => {
                st.error = Some(err_obj("Error", s));
            }
        }
        st.done = true;
        Ok(())
    }

    /// 9.5：等一个线程池任务。取消点在等待期间也要能生效——每 50 ms 看一眼作用域，
    /// 触发就置位 worker 的旗子、按 CancelError 收口（与就地取消同口径）。
    fn join_remote(&mut self, t: &Rc<RefCell<TaskState>>) -> R<()> {
        let (rx, flag) = {
            let mut st = t.borrow_mut();
            let Some(rx) = st.remote.take() else {
                return Ok(());
            };
            (rx, st.cancel_flag.clone())
        };
        loop {
            if let Some(v) = self.cancel_trap() {
                if let Some(f) = &flag {
                    f.store(true, Ordering::Relaxed);
                }
                let mut st = t.borrow_mut();
                st.cancelled = true;
                if st.error.is_none() {
                    st.error = Some(v);
                }
                st.done = true;
                return Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(JobOut { out, result }) => {
                    self.out.push_str(&out);
                    let mut st = t.borrow_mut();
                    match result {
                        Ok(c) => st.value = Some(from_copy(c)),
                        Err(JobErr::Thrown(c)) => st.error = Some(from_copy(c)),
                        Err(JobErr::Fatal(s)) => st.error = Some(err_obj("Error", s)),
                    }
                    st.done = true;
                    return Ok(());
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let mut st = t.borrow_mut();
                    st.error = Some(err_obj("Error", String::from("K-A001 线程池任务没有回音")));
                    st.done = true;
                    return Ok(());
                }
            }
        }
    }

    fn func(&self, i: usize) -> Result<&FuncEntry, Trap> {
        self.m
            .funcs
            .get(i)
            .ok_or_else(|| Trap::Fatal(format!("函数索引 {i} 越界")))
    }

    /// 指令段的右边界：所有比 `off` 更靠后的函数起点里最小的那个，没有就是代码段末尾。
    fn code_end_of(&self, off: usize) -> usize {
        self.m
            .funcs
            .iter()
            .map(|x| x.off as usize)
            .filter(|o| *o > off)
            .min()
            .unwrap_or(self.m.code.len())
    }

    pub(crate) fn call(&mut self, fi: usize, args: Vec<V>) -> R<V> {
        let f = self.func(fi)?.clone();
        let base = self.stack.len();
        let id = {
            self.next_frame += 1;
            self.next_frame
        };
        let code_end = self.code_end_of(f.off as usize);
        self.frames.push(Frame {
            id,
            func: fi,
            pc: f.off as usize,
            locals: vec![V::Null; f.locals as usize],
            args,
            handlers: Vec::new(),
            stack_base: base,
            scopes: self.scopes.len(),
            groups: self.groups.len(),
            owns_loop: true,
            code_end,
        });
        self.exec()
    }

    /// 帧循环外壳：把"异常被投递到更外层的帧"这种情况交还给对应的 exec 循环，
    /// 而不是让内层循环跑去执行外层帧的处理器（老实现的真 bug）。
    fn exec(&mut self) -> R<V> {
        let my = self.frames.last().map(|f| f.id);
        loop {
            match self.exec_body() {
                Err(Trap::Throw(v)) => {
                    if self.unwind(v.clone(), my)? {
                        continue;
                    }
                    return Err(Trap::Throw(v));
                }
                other => return other,
            }
        }
    }

    fn exec_body(&mut self) -> R<V> {
        let my = self.frames.last().map(|f| f.id);
        loop {
            let (pc, fi, code_end) = {
                let fr = self.frames.last().unwrap();
                (fr.pc, fr.func, fr.code_end)
            };
            if pc >= code_end {
                // 函数末尾没有 ret：按 null 返回
                match self.do_ret(V::Null)? {
                    Some(v) => return Ok(v),
                    None => continue,
                }
            }
            // 6.5：析构调用排在安全点上，别在 do_ret 里递归进 exec
            if let Some(v) = self.pending_deinit.pop() {
                self.run_deinit(v);
                continue;
            }
            self.steps += 1;
            if self.steps > 200_000_000 {
                return Err(Trap::Fatal("执行步数超过 2 亿，疑似死循环".into()));
            }
            // 9.5：worker 的停机旗子。取消/池关闭时最多再跑一条指令就退。
            if let Some(a) = &self.abort {
                if a.load(Ordering::Relaxed) {
                    return Err(Trap::Fatal("K-A001 线程池任务被取消".into()));
                }
            }
            // 10.2.1（TRYREAP）：每 REAP_INTERVAL 条指令给托管区一次复判机会。
            // 挂在"函数返回边界"上是不够的：事件循环、服务主循环可以几百万条指令
            // 不返回一次，那样环永远不会被收。热路径上这里只有一次减法。
            //
            // 跳过条件是免费的：`deaths()` 是 `Obj::Drop` 累加的计数器，账本大小看分配。
            // 两者都没有变化，说明这一拍既没有新对象也没有新垃圾，连闭包都不用算。
            self.reap_left = self.reap_left.saturating_sub(1);
            if self.reap_left == 0 {
                self.reap_left = crate::gc::REAP_INTERVAL;
                let deaths = crate::gc::deaths();
                let grew = self.heap.objs.len() > self.reap_mark;
                if deaths != self.reap_deaths || grew {
                    self.reap_deaths = deaths;
                    self.reap_mark = self.heap.objs.len();
                    let freed = self.tail_sweep(false);
                    // 本拍把预算用光了：缩短下次间隔接着收。
                    // 不缩短的话，几千个死成员要按"每拍 8 个"排到几十万条指令之后，
                    // 账本一路往上涨，长跑程序看着就像泄漏。
                    if freed >= crate::gc::RING_DROP_BUDGET {
                        self.reap_left = crate::gc::REAP_CATCHUP;
                    }
                }
            }
            // 交互式调试：断点/单步命中就地停下来，读一条 stdin 命令再决定去留。
            // 一次性调试（--break/--step）走的还是下面那套"停完就退"的老路。
            if self.debug.is_some() && self.debug_should_stop(pc) {
                self.debug_pause()?;
            }
            // 16.1：断点 —— 行号表命中就停下（`kc run --break N`）
            if let Some(want) = self.bp {
                if !self.bp_done && self.line_of(pc as u32) == Some(want) {
                    self.bp_done = true;
                    let slots = self.frames.last().map(|fr| fr.locals.len()).unwrap_or(0);
                    // 先在面板前说清命中了哪一行，再给"查看"面板
                    let (line, fname) = self.here();
                    self.out.push_str(&format!(
                        "断点命中：第 {line} 行（函数 {fname}，局部槽 {slots} 个）\n"
                    ));
                    self.dbg_panel("断点状态");
                    return Err(Trap::Fatal(BP_STOP.into()));
                }
            }
            // 16.1：单步 —— 执行满 N 条就停，沿途逐条打印位置（前 200 条免得刷屏）
            if let Some(limit) = self.step {
                if self.step_n >= limit {
                    self.dbg_panel("单步停止");
                    return Err(Trap::Fatal(BP_STOP.into()));
                }
                self.step_n += 1;
                if self.step_n <= 200 {
                    let (line, fname) = self.here();
                    self.out
                        .push_str(&format!("步 {}：第 {line} 行（{fname}）\n", self.step_n));
                }
            }
            let ins = self.m.code[pc].clone();
            let fr = self.frames.last_mut().unwrap();
            fr.pc = pc + 1;
            match ins {
                Instr::Nop => {}
                Instr::ExternCall(x) => {
                    let sym = self
                        .m
                        .externs
                        .get(x as usize)
                        .cloned()
                        .ok_or_else(|| Trap::Fatal(format!("外部符号 {x} 不在表里")))?;
                    self.ffi_call(&sym)?;
                }
                Instr::ConstI(v) => self.stack.push(V::Int(v)),
                Instr::ConstF(v) => self.stack.push(V::Float(v)),
                Instr::ConstS(i) => {
                    let s = self
                        .m
                        .consts
                        .get(i as usize)
                        .cloned()
                        .ok_or_else(|| Trap::Fatal(format!("常量 {i} 越界")))?;
                    self.stack.push(V::Str(Rc::new(s)));
                }
                // 2.3：字节串常量按"一字节一字符"的映射还原（codegen::kbytes）
                Instr::ConstBytes(i) => {
                    let s = self
                        .m
                        .consts
                        .get(i as usize)
                        .cloned()
                        .ok_or_else(|| Trap::Fatal(format!("常量 {i} 越界")))?;
                    let b: Vec<u8> = s.chars().map(|c| c as u32 as u8).collect();
                    self.stack.push(V::Bytes(Rc::new(b)));
                }
                Instr::ConstNull => self.stack.push(V::Null),
                Instr::ConstB(b) => self.stack.push(V::Bool(b)),
                // 4.7：窄整数按声明宽度回绕（int8 127+1 -> -128，uint8 255+1 -> 0）
                Instr::Narrow(w) => {
                    let v = self.pop()?;
                    self.stack.push(match v {
                        V::Int(i) => V::Int(crate::umbx::narrow_value(i, w)),
                        other => other,
                    });
                }
                Instr::ConstFunc(f) => self.stack.push(V::Func(f)),
                Instr::Load(s) => {
                    let v = self
                        .frames
                        .last()
                        .unwrap()
                        .locals
                        .get(s as usize)
                        .cloned()
                        .ok_or_else(|| Trap::Fatal(format!("槽位 {s} 越界")))?;
                    self.stack.push(v);
                }
                Instr::Store(s) => {
                    let v = self.pop()?;
                    let fr = self.frames.last_mut().unwrap();
                    if s as usize >= fr.locals.len() {
                        fr.locals.resize(s as usize + 1, V::Null);
                    }
                    // ARC 写屏障：被覆盖掉的旧对象进灰队列（10.3）
                    if let V::Obj(old) = std::mem::replace(&mut fr.locals[s as usize], v) {
                        let id = old.borrow().id.get();
                        self.heap.touch(id, old);
                    }
                }
                Instr::LoadArg(i) => {
                    let v = self
                        .frames
                        .last()
                        .unwrap()
                        .args
                        .get(i as usize)
                        .cloned()
                        .unwrap_or(V::Null);
                    self.stack.push(v);
                }
                Instr::New(t) => {
                    let kind = self.const_str(t as usize)?;
                    let o = Obj {
                        id: std::cell::Cell::new(0),
                        deinit_done: std::cell::Cell::new(false),
                        kind,
                        fields: HashMap::new(),
                        named: HashMap::new(),
                    };
                    let rc = Rc::new(RefCell::new(o));
                    let kind = rc.borrow().kind.clone();
                    self.heap.alloc(&kind, None, &rc);
                    self.stack.push(V::Obj(rc));
                }
                Instr::NewEscrow(t, site) => {
                    let kind = self.const_str(t as usize)?;
                    let o = Obj {
                        id: std::cell::Cell::new(0),
                        deinit_done: std::cell::Cell::new(false),
                        kind,
                        fields: HashMap::new(),
                        named: HashMap::new(),
                    };
                    let rc = Rc::new(RefCell::new(o));
                    let kind = rc.borrow().kind.clone();
                    // 10.2：CYCLE 类型的分配带站点号，同一个站点就是一个簇
                    self.heap.alloc(&kind, Some(site), &rc);
                    self.stack.push(V::Obj(rc));
                }
                Instr::FieldGet(f) => {
                    let v = self.pop()?;
                    match v {
                        V::Obj(o) => {
                            let got = o.borrow().fields.get(&f).cloned().unwrap_or(V::Null);
                            self.stack.push(got);
                        }
                        other => {
                            return Err(Trap::Fatal(format!("对 {other} 取字段")));
                        }
                    }
                }
                Instr::FieldSet(f) => {
                    let v = self.pop()?;
                    let o = self.pop()?;
                    match o {
                        V::Obj(obj) => {
                            let old = obj.borrow_mut().fields.insert(f, v);
                            if let Some(V::Obj(old)) = old {
                                let id = old.borrow().id.get();
                                self.heap.touch(id, old);
                            }
                        }
                        other => return Err(Trap::Fatal(format!("给 {other} 写字段"))),
                    }
                }
                Instr::Call(fi) => {
                    let argc = self.func(fi as usize)?.argc as usize;
                    let args = self.pop_n(argc)?;
                    self.call_into(fi as usize, args)?;
                }
                Instr::CallVirt(mid, argc) => {
                    let args = self.pop_n(argc as usize)?;
                    let recv = self.pop()?;
                    self.call_method(recv, mid, args)?;
                }
                Instr::CallExt(sym) => {
                    let name = self.const_str(sym as usize)?;
                    // 内建函数抛出的错误也要走 try/catch，不能直接冒泡出 exec
                    match self.ext(&name) {
                        Ok(()) => {}
                        Err(Trap::Throw(v)) => {
                            if !self.unwind(v.clone(), my)? {
                                return Err(Trap::Throw(v));
                            }
                        }
                        Err(e) => return Err(e),
                    }
                }
                Instr::Ret => {
                    let v = self.pop()?;
                    match self.do_ret(v)? {
                        Some(v) => return Ok(v),
                        None => continue,
                    }
                }
                Instr::Jmp(d) => {
                    let fr = self.frames.last_mut().unwrap();
                    fr.pc = (fr.pc as i64 + d as i64) as usize;
                }
                Instr::Jz(d) => {
                    let v = self.pop()?;
                    if !truthy(&v) {
                        let fr = self.frames.last_mut().unwrap();
                        fr.pc = (fr.pc as i64 + d as i64) as usize;
                    }
                }
                Instr::Jnz(d) => {
                    let v = self.pop()?;
                    if truthy(&v) {
                        let fr = self.frames.last_mut().unwrap();
                        fr.pc = (fr.pc as i64 + d as i64) as usize;
                    }
                }
                Instr::Cmp(k) => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    let r = self.compare(a, b, k)?;
                    self.stack.push(V::Bool(r));
                }
                // 4.7：无符号比较。uint 的位模式和有符号一样，只是解释不同，
                // 所以 2^63 以上必须按 u64 比，否则 `uint64 > 0` 会判错。
                Instr::CmpU(k) => {
                    let b = self.pop()?;
                    let a = self.pop()?;
                    let r = match (a, b) {
                        (V::Int(x), V::Int(y)) => {
                            let (x, y) = (x as u64, y as u64);
                            match k {
                                crate::umbx::CMP_EQ => x == y,
                                crate::umbx::CMP_NE => x != y,
                                crate::umbx::CMP_LT => x < y,
                                crate::umbx::CMP_LE => x <= y,
                                crate::umbx::CMP_GT => x > y,
                                _ => x >= y,
                            }
                        }
                        (a, b) => self.compare(a, b, k)?,
                    };
                    self.stack.push(V::Bool(r));
                }
                Instr::Await => {
                    // 9.3：取消只在 await 点生效；9.2：await 拿到的是子任务的异常本身
                    if let Some(t) = self.cancel_trap() {
                        if !self.unwind(t.clone(), my)? {
                            return Err(Trap::Throw(t));
                        }
                        continue;
                    }
                    let v = self.pop()?;
                    let val = match v {
                        V::Task(t) => {
                            self.run_task(&t)?;
                            {
                                let st = t.borrow();
                                if let Some(e) = st.error.clone() {
                                    drop(st);
                                    if !self.unwind(e.clone(), my)? {
                                        return Err(Trap::Throw(e));
                                    }
                                    continue;
                                }
                            }
                            // 9.3/9.4：这次 await 跨过了 dead-line / 取消点，
                            // 结果作废，按取消处理（finally 与外层 catch 照常跑）
                            if let Some(t2) = self.cancel_trap() {
                                if !self.unwind(t2.clone(), my)? {
                                    return Err(Trap::Throw(t2));
                                }
                                continue;
                            }
                            let val = t.borrow().value.clone().unwrap_or(V::Null);
                            val
                        }
                        other => other,
                    };
                    self.stack.push(val);
                }
                Instr::CancelCheck => {
                    if let Some(t) = self.cancel_trap() {
                        if !self.unwind(t.clone(), my)? {
                            return Err(Trap::Throw(t));
                        }
                    }
                }
                Instr::GroupEnter(_) => {
                    self.next_group += 1;
                    let id = self.next_group;
                    self.groups.push(GroupCtx {
                        id,
                        tasks: Vec::new(),
                        cancelled: Rc::new(std::cell::Cell::new(false)),
                    });
                    self.scopes.push(Scope::Group);
                }
                Instr::GroupExit => {
                    let ctx = match self.groups.pop() {
                        Some(c) => c,
                        None => {
                            return Err(Trap::Fatal("group.exit 没有对应的 group.enter".into()))
                        }
                    };
                    self.scopes.pop();
                    let mut first: Option<V> = None;
                    let mut causes: Vec<V> = Vec::new();
                    let mut suppressed = 0usize;
                    // 9.2/9.6：group 里排队的子任务全部跑完再收口。单线程模型下一开始
                    // 就失败的那个任务不代表别的任务没同时失败——取消只发生在
                    // "父（块体）自己失败" 那条路上（见 restore_scope）。
                    for t in &ctx.tasks {
                        self.run_task(t)?;
                        let st = t.borrow();
                        let err = st.error.clone();
                        let was_cancelled = st.cancelled;
                        drop(st);
                        match err {
                            // 9.7：父任务失败取消子任务，取消不算未处理拒绝
                            Some(e) if was_cancelled && is_cancel_error(&e) => {}
                            Some(e) => match &first {
                                None => {
                                    first = Some(e);
                                }
                                Some(_) => {
                                    if causes.len() < 8 {
                                        causes.push(e);
                                    } else {
                                        suppressed += 1;
                                    }
                                }
                            },
                            None => {}
                        }
                    }
                    if let Some(mut e) = first {
                        // 9.6：其余错误挂到 causes，上限 8，超出进 suppressed_count
                        if !causes.is_empty() || suppressed > 0 {
                            attach_causes(&mut e, causes, suppressed);
                        }
                        if !self.unwind(e.clone(), my)? {
                            return Err(Trap::Throw(e));
                        }
                    }
                }
                Instr::CancelEnter => {
                    let v = self.pop()?;
                    if let V::Handle(h) = v {
                        if let H::Cancel(flag) = &*h.borrow() {
                            self.scopes.push(Scope::Cancel(flag.clone()));
                        }
                    }
                }
                Instr::CancelExit => {
                    self.scopes.pop();
                }
                Instr::TimeoutEnter => {
                    let ms = as_int(&self.pop()?)?;
                    // 9.4：嵌套超时取最小值
                    let mut deadline = now_ms().saturating_add(ms.max(0) as u64);
                    for s in &self.scopes {
                        if let Scope::Timeout(d) = s {
                            deadline = deadline.min(*d);
                        }
                    }
                    self.scopes.push(Scope::Timeout(deadline));
                }
                Instr::TimeoutExit => {
                    self.scopes.pop();
                }
                Instr::PinArc => {
                    // 10.4：VERDICT 引用 ARC → ARC 对象被钉成根（不弹栈）
                    if let Some(V::Obj(o)) = self.stack.last() {
                        let id = o.borrow().id.get();
                        self.heap.pin(id);
                    }
                }
                Instr::UnpinArc => {
                    if let Some(V::Obj(o)) = self.stack.last() {
                        let id = o.borrow().id.get();
                        self.heap.unpin(id);
                    }
                }
                Instr::ExtIn(site) => self.heap.ext_in(site as u32, 1),
                Instr::ExtOut(site) => self.heap.ext_in(site as u32, -1),
                Instr::Collect(_mode) => {
                    self.tail_sweep(true);
                }
                Instr::TaskNew(fi) => {
                    // 9.2：spawn 只登记，不执行；异常留到 await 或 group 结束
                    let argc = self.func(fi as usize)?.argc as usize;
                    let args = self.pop_n(argc)?;
                    let name = self.m.funcs[fi as usize].name;
                    let fname = self
                        .m
                        .consts
                        .get(name as usize)
                        .cloned()
                        .unwrap_or_else(|| format!("task{fi}"));
                    let g = self.groups.last().map(|g| g.id);
                    // 9.5：主 Vm 有线程池就当场提交，任务真并发；worker 里 pool 是 None，
                    // 嵌套 spawn 仍按原来的协作式就地跑（避免池被等待自己占满）。
                    let mut remote = None;
                    let mut cancel_flag = None;
                    if let Some(pool) = &self.pool {
                        let mut cargs = Vec::with_capacity(args.len());
                        for a in &args {
                            cargs.push(to_copy(a).map_err(|e| {
                                Trap::Fatal(format!(
                                    "K-A010 spawn 的参数不能跨线程（{e}）：线程池只搬可复制的值"
                                ))
                            })?);
                        }
                        let flag = Arc::new(AtomicBool::new(false));
                        let rx = pool.submit(fi, cargs, flag.clone());
                        remote = Some(rx);
                        cancel_flag = Some(flag);
                    }
                    let t = Rc::new(RefCell::new(TaskState {
                        done: false,
                        value: None,
                        cancelled: false,
                        error: None,
                        func: fi,
                        args,
                        started: false,
                        group: g,
                        name: fname,
                        remote,
                        cancel_flag,
                    }));
                    if let Some(ctx) = self.groups.last_mut() {
                        ctx.tasks.push(t.clone());
                    }
                    self.stack.push(V::Task(t));
                }
                Instr::Throw => {
                    let v = self.pop()?;
                    if !self.unwind(v.clone(), my)? {
                        return Err(Trap::Throw(v));
                    }
                }
                Instr::CatchEnter(h) => {
                    let target = self
                        .m
                        .handlers
                        .get(h as usize)
                        .copied()
                        .ok_or_else(|| Trap::Fatal(format!("异常处理器 {h} 不在表里")))?
                        as usize;
                    let stack = self.stack.len();
                    let (scopes, groups) = (self.scopes.len(), self.groups.len());
                    let fr = self.frames.last_mut().unwrap();
                    fr.handlers.push(CatchHandler {
                        target,
                        stack,
                        scopes,
                        groups,
                    });
                }
                Instr::CatchExit => {
                    let fr = self.frames.last_mut().unwrap();
                    fr.handlers.pop();
                }
            }
            let _ = fi;
        }
    }

    /// 把攒起来的输出推给 stdout 并清空。
    ///
    /// `self.out` 是"全部输出攒到最后一次性打印"的缓冲，适合批处理和逐字符比对；
    /// 但交互程序在**阻塞读输入之前**必须把提示语刷出去，否则输出接到管道/文件时
    /// 全程全缓冲，用户对着空白等、测试脚本也看不见提示。
    fn flush_out(&mut self) {
        use std::io::Write;
        if self.out.is_empty() {
            return;
        }
        let mut so = std::io::stdout();
        let _ = so.write_all(self.out.as_bytes());
        let _ = so.flush();
        self.out.clear();
    }

    fn pop(&mut self) -> R<V> {
        self.stack.pop().ok_or_else(|| Trap::Fatal("栈下溢".into()))
    }

    fn pop_n(&mut self, n: usize) -> R<Vec<V>> {
        if self.stack.len() < n {
            return Err(Trap::Fatal(format!("取 {n} 个参数时栈不够")));
        }
        let at = self.stack.len() - n;
        Ok(self.stack.split_off(at))
    }

    fn do_ret(&mut self, v: V) -> R<Option<V>> {
        let fr = self.frames.pop().unwrap();
        // 6.5：先摘掉这一帧的求值栈，再看"谁只剩这一份引用"——它就是要析构的对象
        let tail: Vec<V> = self.stack.split_off(fr.stack_base.min(self.stack.len()));
        for cand in fr.locals.iter().chain(fr.args.iter()).chain(tail.iter()) {
            if let V::Obj(o) = cand {
                if Rc::strong_count(o) == 1 {
                    self.pending_deinit.push(cand.clone());
                }
            }
        }
        // 这一帧是自己带 exec 循环进来的（call / call_into_value）：返回给调用者，
        // 不能再递归进 exec —— 递归会踩坏被挂起那一帧的求值栈
        if fr.owns_loop || self.frames.is_empty() {
            self.tail_sweep(false);
            return Ok(Some(v));
        }
        self.stack.push(v);
        self.tail_sweep(false);
        Ok(None)
    }

    /// 帧里与栈上还活着的对象 id（试删除法的根集，10.2 / 10.3）。
    ///
    /// 必须走 `Heap::push_ids`：一个对象可能只被某个 `list` / `dict` / 闭包捕获
    /// 拿着，直接看 `V::Obj` 会把它漏在根集外，试删除就把活对象判成死的。
    fn live_roots(&self) -> Vec<usize> {
        let mut out = Vec::new();
        for v in &self.stack {
            Heap::push_ids(v, &mut out);
        }
        for fr in &self.frames {
            for v in fr.locals.iter().chain(fr.args.iter()) {
                Heap::push_ids(v, &mut out);
            }
        }
        out
    }

    /// 调一次 `Kind.deinit`（6.5：析构由内存模型决定时机）。
    fn run_deinit(&mut self, v: V) -> bool {
        let kind = match &v {
            V::Obj(o) => {
                if o.borrow().deinit_done.get() {
                    return false;
                }
                o.borrow().deinit_done.set(true);
                o.borrow().kind.clone()
            }
            _ => return false,
        };
        let want = format!("{kind}.deinit");
        let fi = self.m.funcs.iter().position(|f| {
            self.m
                .consts
                .get(f.name as usize)
                .map(|n| *n == want)
                .unwrap_or(false)
        });
        let Some(fi) = fi else { return false };
        let _ = self.call(fi, vec![v]);
        true
    }

    /// 10.2.1：进程收尾时的全量收尾。反复走安全点直到没有回收进展，
    /// 把被"每轮 8 个载荷"预算拆散的簇收干净——推迟不是判决，只是这一次不处理。
    fn drain_verdict(&mut self, rounds: usize) {
        if self.heap.policy != Policy::Verdict {
            return;
        }
        for _ in 0..rounds {
            let before = self.heap.stats.reclaimed;
            self.tail_sweep(false);
            if self.heap.stats.reclaimed == before {
                break;
            }
        }
    }

    /// 返回边界的裁决。`full` 为真表示这是显式 `collect()`，ARC 侧走全量灰区扫描。
    /// 返回本次真正回收的载荷数（节拍器用它判断"预算有没有用光"）。
    fn tail_sweep(&mut self, full: bool) -> usize {
        if self.in_sweep {
            return 0;
        }
        self.in_sweep = true;
        let policy = self.heap.policy;
        // heap 先搬出来：析构要回调进 self，不能同时借两份
        let mut heap = std::mem::replace(&mut self.heap, Heap::new(policy, false));
        // 先把"Rc 自己已经释放掉"的 id 从账本里摘干净：账本不摘，存活数就只涨不落，
        // 簇成员表也会一直变长（这正是"Rc 管内存、账本管不动"的漏洞）。
        let dead = crate::gc::take_dead();
        heap.reap_dead(&dead);
        let roots = self.live_roots();
        let freed = match policy {
            Policy::Verdict => {
                // 只有 CYCLE 簇（new.escrow 的站点）需要裁决，别的对象走引用计数
                let mut d = |v: V| self.run_deinit(v);
                heap.collect_verdict(&roots, &mut d)
            }
            Policy::ArcGc => {
                // 时机一：灰队列超限；时机二：空闲 200ms；时机三：显式 collect
                if full || heap.gray.len() > crate::gc::GRAY_LIMIT || heap.idle_expired() {
                    let mut d = |v: V| self.run_deinit(v);
                    heap.collect_arc(&roots, &mut d, full)
                } else {
                    0
                }
            }
        };
        self.heap = heap;
        self.in_sweep = false;
        freed
    }

    /// 调用后不立即执行（沿用当前 exec 循环）。
    fn call_into(&mut self, fi: usize, args: Vec<V>) -> R<()> {
        self.call_into_flags(fi, args, false)
    }

    fn call_into_flags(&mut self, fi: usize, args: Vec<V>, owns_loop: bool) -> R<()> {
        let f = self.func(fi)?.clone();
        let base = self.stack.len();
        let id = {
            self.next_frame += 1;
            self.next_frame
        };
        // 本函数指令段的右边界：所有比它更靠后的函数起点里最小的那个
        let off = f.off as usize;
        let code_end = self.code_end_of(off);
        self.frames.push(Frame {
            id,
            func: fi,
            pc: off,
            locals: vec![V::Null; f.locals as usize],
            args,
            handlers: Vec::new(),
            stack_base: base,
            scopes: self.scopes.len(),
            groups: self.groups.len(),
            owns_loop,
            code_end,
        });
        Ok(())
    }

    /// 11 章：一次外部调用。参数按宽度表转换，`[errno]` 非零直接抛 OSError。
    fn ffi_call(&mut self, sym: &crate::umbx::ExternSym) -> R<()> {
        use crate::umbx::*;
        let nslots: usize = sym.params.iter().map(|w| crate::umbx::slots_of(*w)).sum();
        let args = self.pop_n(nslots)?;
        // 11.7：手动释放类调用一律置空。实参已经按宽度弹掉了，栈是平的；
        // 这里在解析符号**之前**返回，连"库里有没有这个符号"都不问——
        // 存量 C 库的 free 可能在 ucrtbase、msvcrt 或 ntdll，名字对不上不是错误。
        if crate::ffi::is_manual_release(&sym.name) {
            if self.heap.trace {
                self.heap.log.push(format!(
                    "[ffi] {}.{} 置空（11.7 手动释放）",
                    sym.lib, sym.name
                ));
            }
            // 返回值按声明宽度给"零值"：整数 0、浮点 0.0、其余（void/指针/句柄/字符串）null。
            // 置空的函数不是"什么都没发生"就是"还回去了"，绝不能返回一个随手编造的非零值。
            let out = match sym.ret {
                W_F32 | W_F64 => V::Float(0.0),
                w if crate::ffi::is_int_width(w) => V::Int(0),
                _ => V::Null,
            };
            self.stack.push(out);
            return Ok(());
        }
        let addr = crate::ffi::symbol(&sym.lib, &sym.name).map_err(Trap::Fatal)?;
        // 11.2：sret —— 第 0 个实参是 caller 分配的缓冲区，callee 填完后要把它交回去
        let sret_buf = if sym.params.first() == Some(&W_PTRBUF) {
            args.first().cloned()
        } else {
            None
        };
        let mut keep = crate::ffi::Keep::default();
        let mut ints: Vec<u64> = Vec::new();
        let mut floats: Vec<f64> = Vec::new();
        let mut k = 0usize;
        for w in sym.params.iter() {
            let v = &args[k];
            k += crate::umbx::slots_of(*w);
            match *w {
                W_STRUCT1 => ints.push(raw_word(v)?),
                // 11.2：>8 字节的结构体按 MS x64 ABI 传"指向副本的指针"，副本保活到调用结束
                W_STRUCT2 => match v {
                    V::Bytes(b) | V::View(b) => ints.push(keep.buf(b.clone())),
                    _ => {
                        return Err(Trap::Fatal(format!(
                            "按值传结构体时槽里应当是打包字节，得到 {v}"
                        )))
                    }
                },
                W_WSTR => {
                    // 11.3：wstr.view(buf) 直接把缓冲区地址交出去，零拷贝；
                    // 普通 str 才走宽字符转换（默认路径，一次拷贝）。
                    match v {
                        V::View(b) => ints.push(b.as_ptr() as u64),
                        _ => {
                            let s = as_str(v);
                            ints.push(keep.wide(&s));
                        }
                    }
                }
                W_CSTR => match v {
                    V::View(b) => ints.push(b.as_ptr() as u64),
                    _ => {
                        let s = as_str(v);
                        ints.push(keep.narrow(&s));
                    }
                },
                W_F32 | W_F64 => floats.push(as_f64(v)),
                // 11.4：delegate 参数拿的是 thunk 地址；null 表示没有回调
                W_FUNC => match v {
                    V::Func(fi) => {
                        let argc = self.func(*fi as usize)?.argc as usize;
                        ints.push(register_callback(*fi, argc));
                    }
                    _ => ints.push(0),
                },
                W_HANDLE => ints.push(handle_ptr(v)?),
                // 11.2：结构体返回值的隐藏缓冲区（caller 分配、callee 填）
                W_PTRBUF => match v {
                    V::Bytes(b) | V::View(b) => ints.push(keep.buf(b.clone())),
                    _ => {
                        return Err(Trap::Fatal(format!(
                            "结构体返回缓冲区应当是打包字节，得到 {v}"
                        )))
                    }
                },
                _ => ints.push(as_int(v)? as u64),
            }
        }
        let float_ret = crate::ffi::is_float(sym.ret);
        let use_float = float_ret || !floats.is_empty();
        if use_float && !ints.is_empty() {
            return Err(Trap::Fatal(format!(
                "`{}.{}` 把浮点与整数参数混在一起：按 11.2 改成传结构体指针",
                sym.lib, sym.name
            )));
        }
        let raw: u64 = unsafe {
            if use_float {
                let mut a = floats.clone();
                while a.len() < 4 {
                    a.push(0.0);
                }
                crate::ffi::call_float(addr, &a).to_bits()
            } else {
                crate::ffi::call_int(addr, &ints)
            }
        };
        // 11.5：标了 [errno] 的函数非零即失败，原码进 e.code
        if sym.errno && raw != 0 {
            let code = raw as i64;
            let v = os_error_code(
                format!("`{}.{}` 返回错误码 {code}", sym.lib, sym.name),
                code,
            );
            if !self.unwind(v.clone(), self.frames.last().map(|f| f.id))? {
                return Err(Trap::Throw(v));
            }
            return Ok(());
        }
        let out = match sym.ret {
            // 11.2：sret 调用返回的是填好的缓冲区，不是 void
            W_VOID => sret_buf.clone().unwrap_or(V::Null),
            W_I8 => V::Int(raw as u8 as i8 as i64),
            W_I16 => V::Int(raw as u16 as i16 as i64),
            W_I32 => V::Int(raw as u32 as i32 as i64),
            W_I64 => V::Int(raw as i64),
            W_U8 => V::Int(raw as u8 as i64),
            W_U16 => V::Int(raw as u16 as i64),
            W_U32 => V::Int(raw as u32 as i64),
            W_U64 => V::Int(raw as i64),
            W_F32 => V::Float(f32::from_bits(raw as u32) as f64),
            W_F64 => V::Float(f64::from_bits(raw)),
            W_HANDLE => V::Handle(Rc::new(RefCell::new(H::Raw(raw as usize)))),
            W_WSTR => V::Str(Rc::new(unsafe { crate::ffi::read_wstr(raw as usize) })),
            W_CSTR => V::Str(Rc::new(unsafe { crate::ffi::read_cstr(raw as usize) })),
            // 11.2：≤8 字节的结构体返回值在 RAX 里，包成 8 字节缓冲区交给拆包
            W_STRUCT1 => V::Bytes(Rc::new(raw.to_le_bytes().to_vec())),
            _ => V::Null,
        };
        self.stack.push(out);
        Ok(())
    }

    fn call_into_value(&mut self, fi: usize, args: Vec<V>) -> R<V> {
        self.call_into_flags(fi, args, true)?;
        self.exec()
    }

    fn call_method(&mut self, recv: V, mid: u16, args: Vec<V>) -> R<()> {
        let name = self.const_str(mid as usize)?;
        let mname = name.trim_start_matches("#m:").to_string();
        if let Some(v) = builtin_method(&recv, &mname, &args)? {
            self.stack.push(v);
            return Ok(());
        }
        let kind = match &recv {
            V::Obj(o) => o.borrow().kind.clone(),
            V::List(_) => "list".into(),
            V::Dict(_) => "dict".into(),
            V::Str(_) => "str".into(),
            other => {
                return Err(Trap::Fatal(format!("{other} 没有方法 {mname}")));
            }
        };
        // 先找 Kind.name，再按后缀找
        let mut fi = None;
        for (i, f) in self.m.funcs.iter().enumerate() {
            let fname = &self.m.consts[f.name as usize];
            if *fname == format!("{kind}.{mname}") {
                fi = Some(i);
                break;
            }
        }
        if fi.is_none() && mname != "__init" {
            // 构造函数不许按后缀兜底：那会把别的类的构造跑到这个对象上
            for (i, f) in self.m.funcs.iter().enumerate() {
                let fname = &self.m.consts[f.name as usize];
                if fname.ends_with(&format!(".{mname}")) {
                    fi = Some(i);
                    break;
                }
            }
        }
        let Some(fi) = fi else {
            return Err(Trap::Fatal(format!("找不到方法 {kind}.{mname}")));
        };
        let mut all = Vec::with_capacity(args.len() + 1);
        all.push(recv);
        all.extend(args);
        self.call_into(fi, all)
    }

    fn const_str(&self, i: usize) -> R<String> {
        self.m
            .consts
            .get(i)
            .cloned()
            .ok_or_else(|| Trap::Fatal(format!("常量 {i} 越界")))
    }

    /// 抛出一个异常值。一个 exec 循环可能压好几帧（Call 是平铺调用），
    /// 用 `my`（进入循环时那一帧的 id）划出本循环能处理的帧范围：
    /// 范围内的帧就地跳处理器并返回 true；范围外的帧归外层循环，
    /// 返回 false 让 Err 沿 Rust 栈冒上去（否则内层循环会跑去执行外层帧的处理器代码）。
    fn unwind(&mut self, v: V, my: Option<u64>) -> R<bool> {
        loop {
            let Some(fr) = self.frames.last() else {
                return Ok(false);
            };
            if let Some(m) = my {
                if fr.id < m {
                    return Ok(false);
                }
            }
            let (cur_func, base, own_scopes, own_groups, found) = (
                fr.func,
                fr.stack_base,
                fr.scopes,
                fr.groups,
                fr.handlers.last().copied(),
            );
            if let Some(ch) = found {
                if self.owner_of(ch.target) == Some(cur_func) {
                    self.frames.last_mut().unwrap().handlers.pop();
                    self.stack.truncate(ch.stack);
                    self.stack.push(v);
                    // 跳进 catch 时，把它之外的作用域 / 并发组一起收掉（9.4 块内子任务全取消）
                    self.restore_scope(ch.scopes, ch.groups);
                    self.frames.last_mut().unwrap().pc = ch.target;
                    return Ok(true);
                }
            }
            // 这一帧没人接：连同它的作用域、并发组、栈上一并扔掉
            self.restore_scope(own_scopes, own_groups);
            self.stack.truncate(base);
            self.frames.pop();
        }
    }

    /// 把作用域栈与并发组栈回退到指定深度：被丢掉的那些 with / group 要把
    /// 子任务取消掉（9.4），并把任务里握着的句柄关掉（9.7 第四个用例）。
    fn restore_scope(&mut self, scopes: usize, groups: usize) {
        while self.scopes.len() > scopes {
            self.scopes.pop();
        }
        while self.groups.len() > groups {
            let ctx = match self.groups.pop() {
                Some(c) => c,
                None => break,
            };
            for t in &ctx.tasks {
                let mut st = t.borrow_mut();
                if !st.done {
                    st.cancelled = true;
                    // 9.5：跑在线程池里的任务要真的叫停，不然它会一直占着 worker
                    if let Some(f) = &st.cancel_flag {
                        f.store(true, Ordering::Relaxed);
                    }
                    if st.error.is_none() {
                        st.error = Some(cancel_error());
                    }
                    st.done = true;
                    if let Some(v) = &st.value {
                        close_handles(v);
                    }
                    let args = st.args.clone();
                    drop(st);
                    for a in &args {
                        close_handles(a);
                    }
                }
            }
        }
    }

    /// 模块内绝对指令下标属于哪个函数（异常处理器归属判定）。
    fn owner_of(&self, addr: usize) -> Option<usize> {
        let mut owner = None;
        for (i, f) in self.m.funcs.iter().enumerate() {
            if (f.off as usize) <= addr {
                owner = Some(i);
            } else {
                break;
            }
        }
        owner
    }

    fn compare(&self, a: V, b: V, k: u8) -> R<bool> {
        let ord = match (&a, &b) {
            (V::Int(x), V::Int(y)) => x.partial_cmp(y),
            (V::Dec(x), V::Dec(y)) => x.partial_cmp(y),
            (V::Float(x), V::Float(y)) => x.partial_cmp(y),
            (V::Int(x), V::Float(y)) => (*x as f64).partial_cmp(y),
            (V::Float(x), V::Int(y)) => x.partial_cmp(&(*y as f64)),
            (V::Str(x), V::Str(y)) => x.partial_cmp(y),
            _ => None,
        };
        Ok(match k {
            CMP_EQ => a == b,
            CMP_NE => !(a == b),
            CMP_LT => ord == Some(std::cmp::Ordering::Less),
            CMP_LE => matches!(
                ord,
                Some(std::cmp::Ordering::Less) | Some(std::cmp::Ordering::Equal)
            ),
            CMP_GT => ord == Some(std::cmp::Ordering::Greater),
            CMP_GE => matches!(
                ord,
                Some(std::cmp::Ordering::Greater) | Some(std::cmp::Ordering::Equal)
            ),
            _ => false,
        })
    }

    // ---------- 内建 ----------
    fn ext(&mut self, name: &str) -> R<()> {
        let name = name.strip_prefix('@').unwrap_or(name);
        let (name, argc) = match name.rsplit_once('/') {
            Some((b, n)) => (b, n.parse::<usize>().unwrap_or(0)),
            None => (name, 0),
        };
        match name {
            // 内建错误构造：`err.init/OSError/2`（规范 8.2 的字段口径）
            n if n.starts_with("err.init/") => {
                let kind = n["err.init/".len()..].to_string();
                let args = self.pop_n(argc)?;
                let obj = self.pop()?;
                let V::Obj(o) = &obj else {
                    return Err(Trap::Fatal("错误构造缺少对象".into()));
                };
                let mut named = HashMap::new();
                match kind.as_str() {
                    "OSError" => {
                        let code = args.first().map(|v| as_int(v).unwrap_or(0)).unwrap_or(0);
                        let path = args.get(1).map(as_str).unwrap_or_default();
                        named.insert("code".to_string(), V::Int(code));
                        named.insert("path".to_string(), V::Str(Rc::new(path.clone())));
                        named.insert("message".to_string(), V::Str(Rc::new(path)));
                    }
                    _ => {
                        let msg = args.first().map(as_str).unwrap_or_default();
                        named.insert("message".to_string(), V::Str(Rc::new(msg)));
                    }
                }
                {
                    let mut b = o.borrow_mut();
                    b.kind = kind;
                    b.named = named;
                }
                self.stack.push(obj);
            }
            // 按名字取字段：错误对象的 code/path/message 以及 dict 的动态键都走这里
            "field.named" => {
                let key = as_str(&self.pop()?);
                let obj = self.pop()?;
                let v = match &obj {
                    V::Obj(o) => {
                        let b = o.borrow();
                        match b.named.get(&key).cloned() {
                            Some(v) => v,
                            None if !b.fields.is_empty() => {
                                // 普通对象有字段却没有这个名字的"按名索引"：
                                // 说明编译器没能静态定位到字段下标。返回 null 会变成
                                // "写进去有值、读出来是 null"的静默错，宁可当场报错。
                                drop(b);
                                return Err(Trap::Throw(err(
                                    "TypeError",
                                    format!(
                                        "对象 {} 没有可按名字访问的字段 `{key}`（字段只能按静态类型定位）",
                                        o.borrow().kind
                                    ),
                                )));
                            }
                            None => V::Null,
                        }
                    }
                    V::Dict(d) => {
                        let b = d.borrow();
                        let mut found = V::Null;
                        for (k, val) in b.iter() {
                            if as_str(k) == key {
                                found = val.clone();
                                break;
                            }
                        }
                        found
                    }
                    _ => V::Null,
                };
                self.stack.push(v);
            }
            // 9.3：取消源。持有者调用 cancel() 置位，所有 await 点生效
            "cancel.new" => {
                self.stack
                    .push(V::Handle(Rc::new(RefCell::new(H::Cancel(Rc::new(
                        std::cell::Cell::new(false),
                    ))))));
            }
            "num.add" => self.binop(|a, b| arith(a, b, '+'))?,
            "num.sub" => self.binop(|a, b| arith(a, b, '-'))?,
            "num.mul" => self.binop(|a, b| arith(a, b, '*'))?,
            "num.div" => self.binop(|a, b| arith(a, b, '/'))?,
            "num.mod" => self.binop(|a, b| arith(a, b, '%'))?,
            "num.pow" => self.binop(|a, b| arith(a, b, '^'))?,
            // 2.6 的位运算：<< >> & | ^ 一直有 codegen，运行期却只有算术分支，
            // 于是运行到这儿会掉进「内建还没实现」。移位按 64 位取模（与 x86 一致），
            // >> 是算术右移（有符号），负数补 1。
            "num.shl" => self.binop(|a, b| bitop(a, b, "<<"))?,
            "num.shr" => self.binop(|a, b| bitop(a, b, ">>"))?,
            "num.and" => self.binop(|a, b| bitop(a, b, "&"))?,
            "num.or" => self.binop(|a, b| bitop(a, b, "|"))?,
            "num.xor" => self.binop(|a, b| bitop(a, b, "^"))?,
            "num.not" => {
                let a = self.pop()?;
                match a {
                    V::Int(i) => self.stack.push(V::Int(!i)),
                    other => return Err(Trap::Fatal(format!("{other} 不能按位取反"))),
                }
            }
            "num.neg" => {
                let a = self.pop()?;
                let v = match a {
                    V::Int(i) => V::Int(i.wrapping_neg()),
                    V::Dec(d) => V::Dec(d.wrapping_neg()),
                    V::Float(f) => V::Float(-f),
                    other => return Err(Trap::Fatal(format!("{other} 不能取负"))),
                };
                self.stack.push(v);
            }
            "num.identity" => {}
            "bool.not" => {
                let a = self.pop()?;
                self.stack.push(V::Bool(!truthy(&a)));
            }
            // 真值归一：任何值 → bool。`&&` / `||` / 条件位置都用它。
            "bool.of" => {
                let a = self.pop()?;
                self.stack.push(V::Bool(truthy(&a)));
            }
            "len" => {
                let a = self.pop()?;
                let n = match &a {
                    V::Str(s) => s.chars().count() as i64,
                    V::Bytes(b) => b.len() as i64,
                    V::List(l) => l.borrow().len() as i64,
                    V::Dict(d) => d.borrow().len() as i64,
                    other => return Err(Trap::Fatal(format!("{other} 没有长度"))),
                };
                self.stack.push(V::Int(n));
            }
            "idx.get" => {
                let i = self.pop()?;
                let o = self.pop()?;
                let v = index_get(&o, &i)?;
                self.stack.push(v);
            }
            // 7.2：dict 的迭代元素是键。字典按插入顺序存，所以"第 i 个键"是确定的。
            "dict.key_at" => {
                let i = self.pop()?;
                let o = self.pop()?;
                let idx = as_int(&i)?;
                match &o {
                    V::Dict(d) => {
                        let d = d.borrow();
                        if idx < 0 || idx as usize >= d.len() {
                            return Err(Trap::Throw(err(
                                "IndexError",
                                format!("dict 迭代越界：{idx}"),
                            )));
                        }
                        let k = d[idx as usize].0.clone();
                        self.stack.push(k);
                    }
                    other => {
                        return Err(Trap::Fatal(format!("dict.key_at 需要 dict，拿到 {other}")));
                    }
                }
            }
            "idx.set" => {
                let v = self.pop()?;
                let i = self.pop()?;
                let o = self.pop()?;
                index_set(&o, &i, v.clone())?;
            }
            "list.new" => {
                let n = self.pop()?;
                let n = as_int(&n)? as usize;
                let items = self.pop_n(n)?;
                self.stack.push(V::List(Rc::new(RefCell::new(items))));
            }
            "dict.new" => {
                let n = self.pop()?;
                let n = as_int(&n)? as usize;
                let flat = self.pop_n(n * 2)?;
                let mut pairs = Vec::with_capacity(n);
                let mut it = flat.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    pairs.push((k, v));
                }
                self.stack.push(V::Dict(Rc::new(RefCell::new(pairs))));
            }
            "contains" => {
                let hay = self.pop()?;
                let needle = self.pop()?;
                let r = match &hay {
                    V::List(l) => l.borrow().contains(&needle),
                    V::Str(s) => match &needle {
                        V::Str(n) => s.contains(n.as_str()),
                        _ => false,
                    },
                    V::Dict(d) => d.borrow().iter().any(|(k, _)| *k == needle),
                    _ => false,
                };
                self.stack.push(V::Bool(r));
            }
            "assert.fail" => {
                let m = self.pop()?;
                return Err(Trap::Throw(err("AssertError", format!("{m}"))));
            }
            "unwrap" => {
                let a = self.pop()?;
                if matches!(a, V::Null) {
                    return Err(Trap::Throw(err("NullAssertError", "对 null 解包")));
                }
                self.stack.push(a);
            }
            "type.is" => {
                let t = self.pop()?;
                let x = self.pop()?;
                let tn = as_str(&t);
                // 编译器把 catch 的类型摊平成 `type:A|B|C`（运行期没有类型表）
                let alts = tn.strip_prefix("type:").unwrap_or(&tn);
                let r = match &x {
                    V::Obj(o) => {
                        let kind = o.borrow().kind.clone();
                        alts.split('|').any(|a| a == kind)
                    }
                    V::Null => alts.split('|').any(|a| a == "null"),
                    V::Int(_) => alts.split('|').any(|a| a == "int" || a == "int64"),
                    V::Float(_) => alts.contains("float"),
                    V::Str(_) => alts.contains("str"),
                    V::Bool(_) => alts.contains("bool"),
                    V::List(_) => alts.contains("list"),
                    V::Dict(_) => alts.contains("dict"),
                    _ => false,
                };
                self.stack.push(V::Bool(r));
            }
            "cast" => {
                let t = self.pop()?;
                let x = self.pop()?;
                let spec = as_str(&t);
                let mut parts = spec.split(':');
                let _ = parts.next();
                let tn = parts.next().unwrap_or("var");
                let soft = parts.next().unwrap_or("0") == "1";
                let v = match cast_to(x, tn) {
                    Some(v) => v,
                    // 4.6：`as?` 失败给 null，`as` 失败抛 FormatError
                    None if soft => V::Null,
                    None => return Err(Trap::Throw(err("FormatError", format!("不能转成 {tn}")))),
                };
                self.stack.push(v);
            }
            "print" => {
                let v = self.pop()?;
                self.out.push_str(&format!("{v}"));
                self.stack.push(V::Null);
            }
            "builtin.print" => {
                let args = self.pop_n(argc)?;
                let line: Vec<String> = args.iter().map(|v| v.to_string()).collect();
                self.out.push_str(&line.join(" "));
                self.out.push('\n');
                self.stack.push(V::Null);
            }
            // 10.3 的第三种时机：显式 collect()
            "builtin.collect" => {
                let _ = self.pop_n(argc)?;
                self.tail_sweep(true);
                self.stack.push(V::Null);
            }
            "builtin.ignore" => {
                let _ = self.pop_n(argc)?;
                self.stack.push(V::Null);
            }
            "builtin.str" => {
                let a = self.pop()?;
                let v = cast_to(a, "str")
                    .ok_or_else(|| Trap::Throw(err("FormatError", "不能转成 str")))?;
                self.stack.push(v);
            }
            // 4.6：uint 的文本化按 u64 打，2^64-1 才不会印成 -1
            "builtin.uint_str" => {
                let a = self.pop()?;
                let v = match a {
                    V::Int(i) => V::Str(Rc::new((i as u64).to_string())),
                    other => cast_to(other, "str")
                        .ok_or_else(|| Trap::Throw(err("FormatError", "不能转成 str")))?,
                };
                self.stack.push(v);
            }
            // 4.2：char(x) —— 单字符 str 或标量值，落成"长度 1 的 str"
            "builtin.char" => {
                let a = self.pop()?;
                let v = cast_to(a, "char")
                    .ok_or_else(|| Trap::Throw(err("FormatError", "不能转成 char")))?;
                self.stack.push(v);
            }
            // 4.2：decimal 字面量与 decimal(x) 走同一条通道
            "builtin.dec" | "builtin.decimal" => {
                let a = self.pop()?;
                let v = to_decimal(a)
                    .ok_or_else(|| Trap::Throw(err("FormatError", "不能转成 decimal")))?;
                self.stack.push(v);
            }
            "builtin.bytes" => {
                let a = self.pop()?;
                let v = cast_to(a, "bytes")
                    .ok_or_else(|| Trap::Throw(err("FormatError", "不能转成 bytes")))?;
                self.stack.push(v);
            }
            // 4.6：整数显式转换。宽度按位截断（`int8(300)` 得 44），无符号只看位模式，
            // 值域由编译期对字面量的检查兜住，运行期不再额外拒绝——与 `as int8` 同口径。
            n if n.starts_with("builtin.int") || n.starts_with("builtin.uint") => {
                let a = self.pop()?;
                let bits = match n {
                    "builtin.int8" | "builtin.uint8" => 8,
                    "builtin.int16" | "builtin.uint16" => 16,
                    "builtin.int32" | "builtin.uint32" => 32,
                    _ => 64,
                };
                let v = cast_to(a, "int").ok_or_else(|| {
                    Trap::Throw(err("FormatError", format!("{n} 不能接受这个值")))
                })?;
                let V::Int(i) = v else {
                    return Err(Trap::Fatal("整数转换没有产出整数".into()));
                };
                let t = match bits {
                    8 => i as u8 as i8 as i64,
                    16 => i as u16 as i16 as i64,
                    32 => i as u32 as i32 as i64,
                    _ => i,
                };
                self.stack.push(V::Int(t));
            }
            "builtin.float" | "builtin.float32" | "builtin.float64" => {
                let a = self.pop()?;
                let f = match &a {
                    V::Int(i) => *i as f64,
                    V::Dec(d) => *d as f64 / DEC_ONE as f64,
                    V::Float(f) => *f,
                    V::Str(s) => s.trim().parse().unwrap_or(0.0),
                    _ => 0.0,
                };
                self.stack.push(V::Float(f));
            }
            "builtin.len" => {
                let a = self.pop()?;
                let n = match &a {
                    V::Str(s) => s.chars().count() as i64,
                    V::List(l) => l.borrow().len() as i64,
                    V::Dict(d) => d.borrow().len() as i64,
                    _ => 0,
                };
                self.stack.push(V::Int(n));
            }
            // BCL 主体在 fn bcl 里（12.4 那 40 个），这里只剩日志。
            "Log.info" | "Log.warn" | "Log.error" | "Log.debug" => {
                let m = self.pop()?;
                eprintln!("{m}");
                self.stack.push(V::Null);
            }
            // 5.4：可变全局的读写。名字在符号里，值存在 Vm::globals。
            n if n.starts_with("global.get.") => {
                let key = &n["global.get.".len()..];
                let v = self.globals.get(key).cloned().unwrap_or(V::Null);
                self.stack.push(v);
            }
            n if n.starts_with("global.set.") => {
                let key = n["global.set.".len()..].to_string();
                let v = self.pop()?;
                self.globals.insert(key, v);
                self.stack.push(V::Null);
            }
            // Console 家族与 Print 同义：一行一条记录。写 `Console.WriteLine` 的人
            // 是 Python/C# 语感，语言不该逼他换写法；`Console.print` 不换行。
            "Console.println" | "Console.WriteLine" | "Console.write_line" | "Console.Print" => {
                let args = self.pop_n(argc)?;
                let line: Vec<String> = args.iter().map(|v| v.to_string()).collect();
                self.out.push_str(&line.join(" "));
                self.out.push('\n');
                self.stack.push(V::Null);
            }
            "Console.print" | "Console.Write" => {
                let args = self.pop_n(argc)?;
                let line: Vec<String> = args.iter().map(|v| v.to_string()).collect();
                self.out.push_str(&line.join(" "));
                self.stack.push(V::Null);
            }
            other => {
                if self.bcl(other, argc)?.is_some() {
                    return Ok(());
                }
                // 第二批：数学、路径、集合、JSON、CLI、字节……与 Penumbra 的非 GUI BCL 同级。
                if self.bcl2(other, argc)?.is_some() {
                    return Ok(());
                }
                // 走到这里说明名字既不在 bcl() 也不在 bcl2() 的分支里：
                // 要么根本没这条 BCL（比如很多人以为有 `List.new`），要么是登记了还没做。
                // "还没实现"单说会把人引到错误的方向，所以把两种可能和正解一起说清。
                return Err(Trap::Fatal(format!(
                    "没有可用的内建 `{other}`：先查 bcl.yaml 的清单（列表用 `[1, 2]` 字面量，字典用 `{{ }}`）；清单里有却说没实现的，是清单与实现脱节，跑 `kc bcl` 核对"
                )));
            }
        }
        Ok(())
    }

    /// 规范 12.4 那 40 个 BCL 的真实现。返回 None 表示名字不属于 BCL。
    fn bcl(&mut self, name: &str, argc: usize) -> R<Option<()>> {
        match name {
            // ---------------- Io / Fs / Path
            "Io.read_all" => {
                let p = as_str(&self.pop()?);
                match std::fs::read(&p) {
                    Ok(bytes) => self
                        .stack
                        .push(V::Str(Rc::new(String::from_utf8_lossy(&bytes).to_string()))),
                    Err(e) => return Err(io_trap(&p, e)),
                }
            }
            // 二进制文件不能过 lossy UTF-8：给一条原样出口。
            "Io.read_bytes" => {
                let p = as_str(&self.pop()?);
                match std::fs::read(&p) {
                    Ok(bytes) => self.stack.push(V::Bytes(Rc::new(bytes))),
                    Err(e) => return Err(io_trap(&p, e)),
                }
            }
            "Io.write_all" => {
                let body = self.pop()?;
                let p = as_str(&self.pop()?);
                let bytes = arg_bytes(&body)?;
                if let Err(e) = std::fs::write(&p, bytes) {
                    return Err(io_trap(&p, e));
                }
                self.stack.push(V::Null);
            }
            "Io.copy" => {
                let dst = as_str(&self.pop()?);
                let src = as_str(&self.pop()?);
                if let Err(e) = std::fs::copy(&src, &dst) {
                    return Err(io_trap(&src, e));
                }
                self.stack.push(V::Null);
            }
            // 11.3：零拷贝视图。view 借的是源 bytes 的缓冲区（Rc 共享，比裸指针安全），
            // 跨 await 传递按 K-F020 在编译期报警。
            "wstr.view" | "cstr.view" => {
                let b = self.pop()?;
                let rc = match b {
                    V::Bytes(b) => b,
                    V::View(b) => b,
                    other => {
                        return Err(Trap::Fatal(format!(
                            "{}.view 要 bytes，得到 {other}",
                            if name == "wstr.view" { "wstr" } else { "cstr" }
                        )))
                    }
                };
                self.stack.push(V::View(rc));
            }
            "Fs.list" => {
                let dir = as_str(&self.pop()?);
                let rd = match std::fs::read_dir(&dir) {
                    Ok(rd) => rd,
                    Err(e) => return Err(io_trap(&dir, e)),
                };
                let mut names: Vec<String> = rd
                    .flatten()
                    .map(|e| e.file_name().to_string_lossy().to_string())
                    .collect();
                names.sort();
                self.stack.push(V::List(Rc::new(RefCell::new(
                    names.into_iter().map(|s| V::Str(Rc::new(s))).collect(),
                ))));
            }
            "Fs.walk" => {
                let root = as_str(&self.pop()?);
                let mut out = Vec::new();
                walk(&root, &mut out);
                out.sort();
                self.stack.push(V::List(Rc::new(RefCell::new(
                    out.into_iter().map(|s| V::Str(Rc::new(s))).collect(),
                ))));
            }
            "Path.join" => {
                let b = as_str(&self.pop()?);
                let a = as_str(&self.pop()?);
                let mut pb = std::path::PathBuf::from(&a);
                pb.push(&b);
                self.stack
                    .push(V::Str(Rc::new(pb.to_string_lossy().to_string())));
            }
            "Path.normalize" => {
                let p = as_str(&self.pop()?);
                self.stack.push(V::Str(Rc::new(normalize_path(&p))));
            }
            // ---------------- Str
            "Str.split" => {
                let sep = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                let parts: Vec<V> = if sep.is_empty() {
                    s.chars().map(|c| V::Str(Rc::new(c.to_string()))).collect()
                } else {
                    s.split(sep.as_str())
                        .map(|x| V::Str(Rc::new(x.to_string())))
                        .collect()
                };
                self.stack.push(V::List(Rc::new(RefCell::new(parts))));
            }
            "Str.replace" => {
                let to = as_str(&self.pop()?);
                let from = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                self.stack
                    .push(V::Str(Rc::new(s.replace(from.as_str(), to.as_str()))));
            }
            "Str.find" => {
                let needle = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                // 下标一律按字符算：`text.length` 和 `text[i]` 都是字符语义，
                // 这里返回字节偏移的话，中文串上会得到"找不到却又能切"的怪坐标。
                let i = s
                    .find(needle.as_str())
                    .map(|b| s[..b].chars().count() as i64)
                    .unwrap_or(-1);
                self.stack.push(V::Int(i));
            }
            "Str.trim" => {
                let s = as_str(&self.pop()?);
                self.stack.push(V::Str(Rc::new(s.trim().to_string())));
            }
            "Str.format" => {
                let vals = self.pop_n(argc.saturating_sub(1))?;
                let tpl = as_str(&self.pop()?);
                let mut seq = 0usize;
                let mut out = String::new();
                let mut chars = tpl.chars().peekable();
                while let Some(c) = chars.next() {
                    if c != '{' {
                        out.push(c);
                        continue;
                    }
                    // `{}` 按出现顺序取；`{0}` `{1}` 按下标取
                    let mut idx = String::new();
                    while let Some(d) = chars.peek() {
                        if d.is_ascii_digit() {
                            idx.push(*d);
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    if chars.peek() == Some(&'}') {
                        chars.next();
                        let at = if idx.is_empty() {
                            let n = seq;
                            seq += 1;
                            n
                        } else {
                            idx.parse::<usize>().unwrap_or(usize::MAX)
                        };
                        match vals.get(at) {
                            Some(v) => out.push_str(&v.to_string()),
                            None => {
                                out.push('{');
                                out.push_str(&idx);
                                out.push('}');
                            }
                        }
                    } else {
                        out.push('{');
                        out.push_str(&idx);
                    }
                }
                self.stack.push(V::Str(Rc::new(out)));
            }
            // ---------------- List / Map / Set
            "List.sort" => {
                let xs = self.pop()?;
                let V::List(l) = &xs else {
                    return Err(Trap::Throw(err("FormatError", "List.sort 要一个 list")));
                };
                let mut v = l.borrow().clone();
                sort_values(&mut v);
                self.stack.push(V::List(Rc::new(RefCell::new(v))));
            }
            "List.map" => {
                let f = self.pop()?;
                let xs = self.pop()?;
                let fi = as_func(&f)?;
                let items = list_items(&xs)?;
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.call_into_value(fi, vec![it])?);
                }
                self.stack.push(V::List(Rc::new(RefCell::new(out))));
            }
            "List.filter" => {
                let f = self.pop()?;
                let xs = self.pop()?;
                let fi = as_func(&f)?;
                let items = list_items(&xs)?;
                let mut out = Vec::new();
                for it in items {
                    let keep = self.call_into_value(fi, vec![it.clone()])?;
                    if truthy(&keep) {
                        out.push(it);
                    }
                }
                self.stack.push(V::List(Rc::new(RefCell::new(out))));
            }
            "List.fold" => {
                let f = self.pop()?;
                let mut acc = self.pop()?;
                let xs = self.pop()?;
                let fi = as_func(&f)?;
                for it in list_items(&xs)? {
                    acc = self.call_into_value(fi, vec![acc, it])?;
                }
                self.stack.push(acc);
            }
            "Map.get" => {
                let k = self.pop()?;
                let d = self.pop()?;
                let v = match &d {
                    V::Dict(d) => d
                        .borrow()
                        .iter()
                        .find(|(kk, _)| *kk == k)
                        .map(|(_, v)| v.clone())
                        .unwrap_or(V::Null),
                    other => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("Map.get 要 dict，得到 {other}"),
                        )))
                    }
                };
                self.stack.push(v);
            }
            "Map.put" => {
                let v = self.pop()?;
                let k = self.pop()?;
                let d = self.pop()?;
                let V::Dict(d) = &d else {
                    return Err(Trap::Throw(err("FormatError", "Map.put 要 dict")));
                };
                let mut m = d.borrow_mut();
                if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == k) {
                    slot.1 = v;
                } else {
                    m.push((k, v));
                }
                self.stack.push(V::Null);
            }
            "Map.remove" => {
                let k = self.pop()?;
                let d = self.pop()?;
                let V::Dict(d) = &d else {
                    return Err(Trap::Throw(err("FormatError", "Map.remove 要 dict")));
                };
                let mut m = d.borrow_mut();
                let pos = m.iter().position(|(kk, _)| *kk == k);
                let out = match pos {
                    Some(p) => m.remove(p).1,
                    None => V::Null,
                };
                self.stack.push(out);
            }
            "Map.keys" => {
                let d = self.pop()?;
                let V::Dict(d) = &d else {
                    return Err(Trap::Throw(err("FormatError", "Map.keys 要 dict")));
                };
                let ks: Vec<V> = d.borrow().iter().map(|(k, _)| k.clone()).collect();
                self.stack.push(V::List(Rc::new(RefCell::new(ks))));
            }
            "Set.union" => {
                let b = self.pop()?;
                let a = self.pop()?;
                let mut out = Vec::new();
                for v in list_items(&a)?
                    .into_iter()
                    .chain(list_items(&b)?)
                {
                    if !out.contains(&v) {
                        out.push(v);
                    }
                }
                self.stack.push(V::List(Rc::new(RefCell::new(out))));
            }
            // ---------------- Json / Regex
            "Json.parse" => {
                let s = as_str(&self.pop()?);
                match crate::bcl::json::parse(&s) {
                    Ok(j) => {
                        let v = j_to_v(j);
                        self.stack.push(v);
                    }
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("JSON 解析失败: {e}"),
                        )))
                    }
                }
            }
            "Json.stringify" => {
                let v = self.pop()?;
                self.stack.push(V::Str(Rc::new(v_to_j(&v)?.to_json())));
            }
            "Regex.match" => {
                let pat = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                let re = crate::bcl::regex::Regex::new(&pat)
                    .map_err(|e| Trap::Throw(err("FormatError", format!("正则写错: {e}"))))?;
                self.stack.push(V::Bool(re.is_match(&s)));
            }
            "Regex.replace" => {
                let rep = as_str(&self.pop()?);
                let pat = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                let re = crate::bcl::regex::Regex::new(&pat)
                    .map_err(|e| Trap::Throw(err("FormatError", format!("正则写错: {e}"))))?;
                self.stack.push(V::Str(Rc::new(re.replace_all(&s, &rep))));
            }
            // ---------------- Time / Hash / Crypto
            "Time.now" => {
                self.stack.push(V::Int(crate::bcl::timefmt::now_ms()));
            }
            "Time.parse" => {
                let fmt = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                match crate::bcl::timefmt::parse_ms(&s, &fmt) {
                    Ok(ms) => self.stack.push(V::Int(ms)),
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("时间解析失败: {e}"),
                        )))
                    }
                }
            }
            "Time.format" => {
                let fmt = as_str(&self.pop()?);
                let ms = as_int(&self.pop()?)?;
                self.stack
                    .push(V::Str(Rc::new(crate::bcl::timefmt::format_ms(ms, &fmt))));
            }
            "Time.format_utc" => {
                let fmt = as_str(&self.pop()?);
                let ms = as_int(&self.pop()?)?;
                self.stack
                    .push(V::Str(Rc::new(crate::bcl::timefmt::format_ms_utc(
                        ms, &fmt,
                    ))));
            }
            "Time.parse_utc" => {
                let fmt = as_str(&self.pop()?);
                let s = as_str(&self.pop()?);
                match crate::bcl::timefmt::parse_ms_utc(&s, &fmt) {
                    Ok(ms) => self.stack.push(V::Int(ms)),
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("时间解析失败: {e}"),
                        )))
                    }
                }
            }
            "Time.offset" => {
                self.stack
                    .push(V::Int(crate::bcl::timefmt::local_offset_minutes()));
            }
            "Hash.sha256" => {
                let v = self.pop()?;
                let bytes = match &v {
                    V::Bytes(b) => (**b).clone(),
                    other => as_str(other).into_bytes(),
                };
                let h = crate::bcl::hash::sha256(&bytes);
                self.stack.push(V::Str(Rc::new(crate::bcl::hash::hex(&h))));
            }
            "Crypto.aes_cbc" => {
                // 参数：key, iv, data, encrypt(bool)；结果一律十六进制串。
                // key/iv 是 UTF-8 字节，只有写 "hex:…" 前缀才按十六进制解。
                // 不做"看着像 hex 就自动解"的猜测——那会让 32 位十六进制密码
                // 悄悄变成 16 字节密钥，加密还"成功"了，密钥对不上才发现。
                let enc = truthy(&self.pop()?);
                let data = self.pop()?;
                let iv = self.pop()?;
                let key = self.pop()?;
                let k = arg_bytes(&key)?;
                let ivb = arg_bytes(&iv)?;
                let pt_or_ct = arg_bytes(&data)?;
                aes_check(&k, &ivb)?;
                if enc {
                    match crate::bcl::hash::aes_cbc_encrypt(&k, &ivb, &pt_or_ct, true) {
                        Some(ct) => self.stack.push(V::Str(Rc::new(crate::bcl::hash::hex(&ct)))),
                        None => return Err(Trap::Throw(err("FormatError", "AES 加密失败"))),
                    }
                } else {
                    match crate::bcl::hash::aes_cbc_decrypt(&k, &ivb, &pt_or_ct) {
                        Some(pt) => self.stack.push(V::Str(Rc::new(crate::bcl::hash::hex(&pt)))),
                        None => {
                            return Err(Trap::Throw(err(
                                "FormatError",
                                "AES 解密失败（填充或密钥不对）",
                            )))
                        }
                    }
                }
            }
            // 二进制进出：文件 → 加密 → 文件这条链路不该被迫过十六进制
            // 再把体积翻一倍。
            "Crypto.aes_cbc_raw" => {
                let enc = truthy(&self.pop()?);
                let data = self.pop()?;
                let iv = self.pop()?;
                let key = self.pop()?;
                let k = arg_bytes(&key)?;
                let ivb = arg_bytes(&iv)?;
                let body = arg_bytes(&data)?;
                aes_check(&k, &ivb)?;
                let out = if enc {
                    crate::bcl::hash::aes_cbc_encrypt(&k, &ivb, &body, true)
                } else {
                    crate::bcl::hash::aes_cbc_decrypt(&k, &ivb, &body)
                };
                match out {
                    Some(b) => self.stack.push(V::Bytes(Rc::new(b))),
                    None => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            "AES 失败（填充或密钥不对）",
                        )))
                    }
                }
            }
            // 顺手可用的程度决定一个语言会不会被用。旧程序走的是
            // "32 字节密钥 + base64 文本"，这两个包装直接对上那条路径。
            "Crypto.aes_cbc_b64" => {
                let enc = truthy(&self.pop()?);
                let data = self.pop()?;
                let iv = self.pop()?;
                let key = self.pop()?;
                let k = arg_bytes(&key)?;
                let ivb = arg_bytes(&iv)?;
                aes_check(&k, &ivb)?;
                let body = match &data {
                    V::Bytes(b) => (**b).clone(),
                    other => as_str(other).into_bytes(),
                };
                if enc {
                    let ct = crate::bcl::hash::aes_cbc_encrypt(&k, &ivb, &body, true)
                        .ok_or_else(|| Trap::Throw(err("FormatError", "AES 加密失败")))?;
                    self.stack
                        .push(V::Str(Rc::new(crate::bcl::hash::base64_encode(&ct))));
                } else {
                    let ct = crate::bcl::hash::base64_decode(&as_str(&data))
                        .ok_or_else(|| Trap::Throw(err("FormatError", "密文不是合法 base64")))?;
                    let pt = crate::bcl::hash::aes_cbc_decrypt(&k, &ivb, &ct).ok_or_else(|| {
                        Trap::Throw(err("FormatError", "AES 解密失败（填充或密钥不对）"))
                    })?;
                    let text = String::from_utf8(pt)
                        .map_err(|_| Trap::Throw(err("FormatError", "明文不是 UTF-8")))?;
                    self.stack.push(V::Str(Rc::new(text)));
                }
            }
            "Hash.md5" => {
                let v = self.pop()?;
                let h = crate::bcl::hash::md5(&arg_bytes(&v)?);
                self.stack.push(V::Str(Rc::new(crate::bcl::hash::hex(&h))));
            }
            "Codec.base64_enc" => {
                let v = self.pop()?;
                let b = arg_bytes(&v)?;
                self.stack
                    .push(V::Str(Rc::new(crate::bcl::hash::base64_encode(&b))));
            }
            "Codec.base64_dec" => {
                let s = as_str(&self.pop()?);
                let bytes = crate::bcl::hash::base64_decode(&s)
                    .ok_or_else(|| Trap::Throw(err("FormatError", "不是合法的 base64 文本")))?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    Trap::Throw(err(
                        "FormatError",
                        "解出来的不是 UTF-8，用 base64_dec_bytes",
                    ))
                })?;
                self.stack.push(V::Str(Rc::new(text)));
            }
            "Codec.base64_dec_bytes" => {
                let s = as_str(&self.pop()?);
                match crate::bcl::hash::base64_decode(&s) {
                    Some(bytes) => self.stack.push(V::Bytes(Rc::new(bytes))),
                    None => return Err(Trap::Throw(err("FormatError", "不是合法的 base64 文本"))),
                }
            }
            "Io.append" => {
                use std::io::Write;
                let body = self.pop()?;
                let p = as_str(&self.pop()?);
                let bytes = arg_bytes(&body)?;
                let mut f = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&p)
                    .map_err(|e| io_trap(&p, e))?;
                if let Err(e) = f.write_all(&bytes) {
                    return Err(io_trap(&p, e));
                }
                self.stack.push(V::Null);
            }
            "Io.exists" => {
                let p = as_str(&self.pop()?);
                self.stack.push(V::Bool(std::path::Path::new(&p).exists()));
            }
            // sema 的返回类型表里一直挂着 Console.println / write_line / read_line，
            // 但运行时没实现，写进去就是"编译过、运行崩"。这里补齐，别留空壳。
            "Console.println" => {
                let v = self.pop()?;
                self.out.push_str(&format!("{v}"));
                self.out.push('\n');
                self.stack.push(V::Null);
            }
            "Console.write_line" => {
                let v = self.pop()?;
                self.out.push_str(&format!("{v}"));
                self.out.push('\n');
                self.stack.push(V::Null);
            }
            "Console.read" => {
                // 读到 EOF 给 null，不是空串：输入流关了还给空串的话，
                // 任何"读到合法值为止"的重问循环都会变成死循环。
                let prompt = as_str(&self.pop()?);
                if !prompt.is_empty() {
                    self.out.push_str(&prompt);
                }
                self.flush_out();
                match read_plain_line() {
                    None => self.stack.push(V::Null),
                    Some(line) => self.stack.push(V::Str(Rc::new(line))),
                }
            }
            "Console.read_password" => {
                let prompt = as_str(&self.pop()?);
                if !prompt.is_empty() {
                    self.out.push_str(&prompt);
                }
                self.flush_out();
                match read_password_line()? {
                    None => self.stack.push(V::Null),
                    Some(line) => self.stack.push(V::Str(Rc::new(line))),
                }
            }
            "Console.read_line" => {
                // 老名字，语义同 Console.read
                self.flush_out();
                match read_plain_line() {
                    None => self.stack.push(V::Null),
                    Some(line) => self.stack.push(V::Str(Rc::new(line))),
                }
            }
            "Console.clear" => {
                // 虚拟机不直接操纵控制台：清屏交给宿主决定（kc run 走 ANSI）
                self.out.push_str("\u{1b}[2J\u{1b}[H");
                self.stack.push(V::Null);
            }
            "Process.exit" => {
                let code = as_int(&self.pop()?)?;
                // 退出前把缓冲的输出吐出去。std::process::exit 不跑析构，
                // 直接把 out 丢掉的话，程序最后几行提示就永远看不到。
                use std::io::Write;
                let mut so = std::io::stdout();
                let _ = so.write_all(self.out.as_bytes());
                let _ = so.flush();
                self.out.clear();
                std::process::exit(code as i32);
            }
            // ---------------- Http / Url / Tcp
            "Http.get" => {
                let url = as_str(&self.pop()?);
                match crate::bcl::net::http_request("GET", &url, None, &[]) {
                    Ok(r) => self.stack.push(V::Str(Rc::new(r.body))),
                    Err(e) => {
                        return Err(Trap::Throw(err("OSError", format!("Http.get 失败: {e}"))))
                    }
                }
            }
            "Http.post" => {
                let body = as_str(&self.pop()?);
                let url = as_str(&self.pop()?);
                let headers = vec![(
                    "Content-Type".to_string(),
                    "text/plain; charset=utf-8".to_string(),
                )];
                match crate::bcl::net::http_request("POST", &url, Some(&body), &headers) {
                    Ok(r) => self.stack.push(V::Str(Rc::new(r.body))),
                    Err(e) => {
                        return Err(Trap::Throw(err("OSError", format!("Http.post 失败: {e}"))))
                    }
                }
            }
            "Url.parse" => {
                let u = as_str(&self.pop()?);
                match crate::bcl::net::parse_url(&u) {
                    Ok(u) => {
                        let d = vec![
                            (
                                V::Str(Rc::new("scheme".to_string())),
                                V::Str(Rc::new(u.scheme.clone())),
                            ),
                            (
                                V::Str(Rc::new("host".to_string())),
                                V::Str(Rc::new(u.host.clone())),
                            ),
                            (V::Str(Rc::new("port".to_string())), V::Int(u.port as i64)),
                            (
                                V::Str(Rc::new("path".to_string())),
                                V::Str(Rc::new(u.path.clone())),
                            ),
                            (
                                V::Str(Rc::new("query".to_string())),
                                V::Str(Rc::new(u.query.clone())),
                            ),
                        ];
                        self.stack.push(V::Dict(Rc::new(RefCell::new(d))));
                    }
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("URL 解析失败: {e}"),
                        )))
                    }
                }
            }
            "Tcp.listen" => {
                let port = as_int(&self.pop()?)?;
                let addr = format!("127.0.0.1:{port}");
                match std::net::TcpListener::bind(&addr) {
                    Ok(l) => self
                        .stack
                        .push(V::Handle(Rc::new(RefCell::new(H::Listen(l))))),
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "OSError",
                            format!("监听 {addr} 失败: {e}"),
                        )))
                    }
                }
            }
            "Tcp.connect" => {
                let port = as_int(&self.pop()?)?;
                let host = as_str(&self.pop()?);
                let addr = format!("{host}:{port}");
                match std::net::TcpStream::connect(&addr) {
                    Ok(s) => self.stack.push(V::Handle(Rc::new(RefCell::new(H::Tcp(s))))),
                    Err(e) => {
                        return Err(Trap::Throw(err(
                            "OSError",
                            format!("连接 {addr} 失败: {e}"),
                        )))
                    }
                }
            }
            // ---------------- 并发原语
            "Channel.new" => {
                self.stack
                    .push(V::Handle(Rc::new(RefCell::new(H::Chan(Rc::new(
                        RefCell::new(std::collections::VecDeque::new()),
                    ))))));
            }
            "Channel.send" => {
                let v = self.pop()?;
                let h = self.pop()?;
                need_open(&h, "Channel.send")?;
                match &h {
                    V::Handle(h) => match &mut *h.borrow_mut() {
                        H::Chan(q) => q.borrow_mut().push_back(v),
                        _ => {
                            return Err(Trap::Throw(err(
                                "FormatError",
                                "Channel.send 要 Channel 句柄",
                            )))
                        }
                    },
                    _ => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            "Channel.send 要 Channel 句柄",
                        )))
                    }
                }
                self.stack.push(V::Null);
            }
            "Channel.recv" => {
                let h = self.pop()?;
                need_open(&h, "Channel.recv")?;
                let out = match &h {
                    V::Handle(h) => match &*h.borrow() {
                        H::Chan(q) => q.borrow_mut().pop_front().unwrap_or(V::Null),
                        _ => {
                            return Err(Trap::Throw(err(
                                "FormatError",
                                "Channel.recv 要 Channel 句柄",
                            )))
                        }
                    },
                    _ => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            "Channel.recv 要 Channel 句柄",
                        )))
                    }
                };
                self.stack.push(out);
            }
            "Mutex.new" => {
                self.stack
                    .push(V::Handle(Rc::new(RefCell::new(H::Mutex(false)))));
            }
            "Mutex.lock" => {
                let h = self.pop()?;
                need_open(&h, "Mutex.lock")?;
                let got = match &h {
                    V::Handle(h) => match &mut *h.borrow_mut() {
                        H::Mutex(held) => {
                            let was = *held;
                            *held = true;
                            !was
                        }
                        _ => {
                            return Err(Trap::Throw(err("FormatError", "Mutex.lock 要 Mutex 句柄")))
                        }
                    },
                    _ => return Err(Trap::Throw(err("FormatError", "Mutex.lock 要 Mutex 句柄"))),
                };
                self.stack.push(V::Bool(got));
            }
            "Mutex.unlock" => {
                let h = self.pop()?;
                need_open(&h, "Mutex.unlock")?;
                if let V::Handle(h) = &h {
                    if let H::Mutex(held) = &mut *h.borrow_mut() {
                        *held = false;
                    }
                }
                self.stack.push(V::Null);
            }
            "Atomic.new" => {
                let v = as_int(&self.pop()?)?;
                self.stack
                    .push(V::Handle(Rc::new(RefCell::new(H::Atomic(v)))));
            }
            "Atomic.add" => {
                let n = as_int(&self.pop()?)?;
                let h = self.pop()?;
                need_open(&h, "Atomic.add")?;
                let out = match &h {
                    V::Handle(h) => match &mut *h.borrow_mut() {
                        H::Atomic(v) => {
                            *v += n;
                            *v
                        }
                        _ => {
                            return Err(Trap::Throw(err(
                                "FormatError",
                                "Atomic.add 要 Atomic 句柄",
                            )))
                        }
                    },
                    _ => return Err(Trap::Throw(err("FormatError", "Atomic.add 要 Atomic 句柄"))),
                };
                self.stack.push(V::Int(out));
            }
            "Atomic.get" => {
                let h = self.pop()?;
                need_open(&h, "Atomic.get")?;
                let out = match &h {
                    V::Handle(h) => match &*h.borrow() {
                        H::Atomic(v) => *v,
                        _ => {
                            return Err(Trap::Throw(err(
                                "FormatError",
                                "Atomic.get 要 Atomic 句柄",
                            )))
                        }
                    },
                    _ => return Err(Trap::Throw(err("FormatError", "Atomic.get 要 Atomic 句柄"))),
                };
                self.stack.push(V::Int(out));
            }
            "Task.sleep" => {
                let ms = as_int(&self.pop()?)?;
                if ms > 0 {
                    std::thread::sleep(std::time::Duration::from_millis(ms as u64));
                }
                self.stack.push(V::Null);
            }
            // 5.5：带捕获的 lambda —— 第 0 个是函数值，其余是捕获值（按值复制 / 盒子共享）
            "closure.new" => {
                let args = self.pop_n(argc)?;
                let fi = match args.first() {
                    Some(V::Func(fi)) => *fi,
                    other => {
                        let o = other.cloned().unwrap_or(V::Null);
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("closure.new 的第 0 个应当是函数，得到 {o}"),
                        )));
                    }
                };
                let caps: Vec<V> = args.into_iter().skip(1).collect();
                self.stack.push(V::Closure(fi, Rc::new(caps)));
            }
            // 5.5：函数值调用 —— 变量里的 `def(...)`（可能带捕获）
            "call.value" => {
                let args = self.pop_n(argc)?;
                let callee = args.first().cloned().unwrap_or(V::Null);
                let rest: Vec<V> = args.into_iter().skip(1).collect();
                match callee {
                    V::Func(fi) => {
                        let out = self.call_into_value(fi as usize, rest)?;
                        self.stack.push(out);
                    }
                    V::Closure(fi, caps) => {
                        let mut all: Vec<V> = (*caps).clone();
                        all.extend(rest);
                        let out = self.call_into_value(fi as usize, all)?;
                        self.stack.push(out);
                    }
                    other => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            format!("`{other}` 不是函数，不能这样调用"),
                        )))
                    }
                }
            }
            // 11.2：按值传结构体返回值的拆包（字节 → 字段值）
            "ffi.buf" => {
                let args = self.pop_n(argc)?;
                let n = args.first().map(|v| as_int(v).unwrap_or(0)).unwrap_or(0) as usize;
                self.stack.push(V::Bytes(Rc::new(vec![0u8; n.max(1)])));
            }
            "ffi.unpack_field" => {
                let args = self.pop_n(argc)?;
                let buf = args.first().cloned().unwrap_or(V::Null);
                let off = args.get(1).map(|v| as_int(v).unwrap_or(0)).unwrap_or(0) as usize;
                let tag = args.get(2).map(as_str).unwrap_or_else(|| "b8".to_string());
                let bytes: Rc<Vec<u8>> = match &buf {
                    V::Bytes(b) | V::View(b) => b.clone(),
                    _ => {
                        return Err(Trap::Throw(err(
                            "FormatError",
                            "ffi.unpack_field 要打包字节",
                        )))
                    }
                };
                let width: usize = tag.trim_start_matches('b').parse().unwrap_or(8);
                let mut w = [0u8; 8];
                for (dst, src) in w
                    .iter_mut()
                    .zip(bytes.iter().skip(off))
                    .take(width.min(8))
                {
                    *dst = *src;
                }
                let out = match width {
                    1 => V::Int(w[0] as i8 as i64),
                    2 => V::Int(i16::from_le_bytes([w[0], w[1]]) as i64),
                    4 => V::Int(i32::from_le_bytes([w[0], w[1], w[2], w[3]]) as i64),
                    _ => V::Int(i64::from_le_bytes(w)),
                };
                self.stack.push(out);
            }
            "Env.get" => {
                let k = as_str(&self.pop()?);
                let v = std::env::var(&k).unwrap_or_default();
                self.stack.push(V::Str(Rc::new(v)));
            }
            // 11.2：把结构体按 C 布局打成一段字节（`值, 宽度标签` 交替入栈）
            "ffi.packbuf" => {
                let args = self.pop_n(argc)?;
                let mut out: Vec<u8> = Vec::new();
                let mut i = 0;
                while i + 1 < args.len() {
                    let v = args[i].clone();
                    let tag = as_str(&args[i + 1]);
                    i += 2;
                    let width: usize = tag.trim_start_matches('b').parse().unwrap_or(8);
                    while !out.len().is_multiple_of(width) {
                        out.push(0);
                    }
                    match width {
                        1 => out.push(as_int(&v)? as u8),
                        2 => out.extend((as_int(&v)? as u16).to_le_bytes()),
                        4 => match &v {
                            V::Float(f) => out.extend((*f as f32).to_le_bytes()),
                            _ => out.extend((as_int(&v)? as u32).to_le_bytes()),
                        },
                        _ => match &v {
                            V::Float(f) => out.extend(f.to_le_bytes()),
                            _ => out.extend((as_int(&v)? as u64).to_le_bytes()),
                        },
                    }
                }
                self.stack.push(V::Bytes(Rc::new(out)));
            }
            // 11.2：从打包好的字节里取第 off 个 8 字节（末尾不足补零）
            "ffi.word" => {
                let args = self.pop_n(argc)?;
                let buf = args.first().cloned().unwrap_or(V::Null);
                let off = args.get(1).map(|v| as_int(v).unwrap_or(0)).unwrap_or(0) as usize;
                let bytes: Rc<Vec<u8>> = match &buf {
                    V::Bytes(b) | V::View(b) => b.clone(),
                    _ => return Err(Trap::Throw(err("FormatError", "ffi.word 要打包字节"))),
                };
                let mut w = [0u8; 8];
                for (dst, src) in w.iter_mut().zip(bytes.iter().skip(off)) {
                    *dst = *src;
                }
                self.stack.push(V::Int(u64::from_le_bytes(w) as i64));
            }
            _ => return Ok(None),
        }
        Ok(Some(()))
    }

    fn binop(&mut self, f: impl Fn(V, V) -> R<V>) -> R<()> {
        let b = self.pop()?;
        let a = self.pop()?;
        let v = f(a, b)?;
        self.stack.push(v);
        Ok(())
    }
}

/// 容器与字符串上的内建方法。返回 `None` 表示不是内建，交回函数表去找。
/// 11.3：wstr.view 的缓冲区是 UTF-16LE，cstr.view 是 UTF-8；这里按"偶数长度且高位多为 0"
/// 猜宽窄不靠谱，统一按 UTF-16LE 解码不可行——所以 View 记宽窄由调用点决定，
/// 显示时先试 UTF-8，失败再按 UTF-16LE。
fn decode_view(b: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(b) {
        return s.to_string();
    }
    let units: Vec<u16> = b
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16_lossy(&units)
}

fn builtin_method(recv: &V, name: &str, args: &[V]) -> R<Option<V>> {
    // 6.5 / K-B020：关闭之后再碰同一个句柄，是运行期错误而不是未定义行为。
    // close 本身幂等（重复关不掉东西，也不报错），别的动作一律拦住。
    if let V::Handle(h) = recv {
        if name != "close" && matches!(&*h.borrow(), H::Closed) {
            return Err(Trap::Throw(err(
                "OSError",
                format!("句柄已经关闭，不能再调用 {name}()"),
            )));
        }
    }
    let one = |i: usize| args.get(i).cloned().unwrap_or(V::Null);
    Ok(Some(match (recv, name) {
        (V::List(l), "count") | (V::List(l), "length") => V::Int(l.borrow().len() as i64),
        // sema 一直允许 bytes.count，运行时却没实现——二进制路径上第一个
        // 属性就崩。补上，并顺手给字节串几个真正会用到的取值方法。
        (V::Bytes(b), "count") | (V::Bytes(b), "length") => V::Int(b.len() as i64),
        (V::Bytes(b), "get") => {
            let idx = as_int(&one(0))?;
            let n = b.len() as i64;
            let at = if idx < 0 { n + idx } else { idx };
            if at < 0 || at >= n {
                V::Int(-1)
            } else {
                V::Int(b[at as usize] as i64)
            }
        }
        (V::Bytes(b), "concat") => {
            let mut v = (**b).clone();
            v.extend(arg_bytes(&one(0))?);
            V::Bytes(Rc::new(v))
        }
        (V::List(l), "add") | (V::List(l), "push") => {
            l.borrow_mut().push(one(0));
            V::Null
        }
        (V::List(l), "pop") => l.borrow_mut().pop().unwrap_or(V::Null),
        (V::List(l), "get") => {
            let idx = as_int(&one(0))?;
            let l = l.borrow();
            let n = l.len() as i64;
            let at = if idx < 0 { n + idx } else { idx };
            if at < 0 || at >= n {
                V::Null
            } else {
                l[at as usize].clone()
            }
        }
        (V::List(l), "sort") => {
            let mut v = l.borrow().clone();
            v.sort_by_key(|a| a.to_string());
            *l.borrow_mut() = v;
            V::Null
        }
        (V::List(l), "clear") => {
            l.borrow_mut().clear();
            V::Null
        }
        (V::List(l), "join") => {
            let sep = as_str(&one(0));
            let parts: Vec<String> = l.borrow().iter().map(|v| v.to_string()).collect();
            V::Str(Rc::new(parts.join(&sep)))
        }
        (V::Dict(d), "count") | (V::Dict(d), "length") => V::Int(d.borrow().len() as i64),
        // 8.2：Error 的 message() 是方法；错误对象在运行时是带 message 字段的 dict
        (V::Dict(d), "message") => {
            let d = d.borrow();
            d.iter()
                .find(|(kk, _)| *kk == V::Str(Rc::new("message".to_string())))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| V::Str(Rc::new(String::new())))
        }
        // 错误对象是 V::Obj（kind 为 Error 子类），message 存在 named 里
        (V::Obj(o), "message")
            if matches!(
                o.borrow().kind.as_str(),
                "Error"
                    | "OSError"
                    | "TimeoutError"
                    | "CancelError"
                    | "NullAssertError"
                    | "AssertError"
                    | "FormatError"
            ) =>
        {
            let o = o.borrow();
            let by_name = o
                .named
                .get("message")
                .or_else(|| o.named.get("msg"))
                .cloned();
            // 子句 8.2：new FormatError("...") 把实参写进字段槽，槽 id 由 codegen 分配；
            // 这里没有签名信息，退化为「只有 str 值时才取第一个 str 字段」。
            by_name
                .or_else(|| o.fields.values().find(|v| matches!(v, V::Str(_))).cloned())
                .unwrap_or_else(|| V::Str(Rc::new(String::new())))
        }
        (V::Dict(d), "get") => {
            let k = one(0);
            let d = d.borrow();
            d.iter()
                .find(|(kk, _)| *kk == k)
                .map(|(_, v)| v.clone())
                .unwrap_or(V::Null)
        }
        (V::Dict(d), "put") | (V::Dict(d), "set") => {
            let (k, v) = (one(0), one(1));
            let mut d = d.borrow_mut();
            if let Some(slot) = d.iter_mut().find(|(kk, _)| *kk == k) {
                slot.1 = v;
            } else {
                d.push((k, v));
            }
            V::Null
        }
        (V::Dict(d), "remove") => {
            let k = one(0);
            let mut d = d.borrow_mut();
            let pos = d.iter().position(|(kk, _)| *kk == k);
            match pos {
                Some(p) => d.remove(p).1,
                None => V::Null,
            }
        }
        (V::Dict(d), "keys") => {
            let ks: Vec<V> = d.borrow().iter().map(|(k, _)| k.clone()).collect();
            V::List(Rc::new(RefCell::new(ks)))
        }
        (V::Dict(d), "values") => {
            let vs: Vec<V> = d.borrow().iter().map(|(_, v)| v.clone()).collect();
            V::List(Rc::new(RefCell::new(vs)))
        }
        (V::Str(s), "length") | (V::Str(s), "count") => V::Int(s.chars().count() as i64),
        (V::Str(s), "contains") => V::Bool(s.contains(&as_str(&one(0)))),
        (V::Str(s), "starts_with") => V::Bool(s.starts_with(&as_str(&one(0)))),
        (V::Str(s), "ends_with") => V::Bool(s.ends_with(&as_str(&one(0)))),
        (V::Str(s), "upper") => V::Str(Rc::new(s.to_uppercase())),
        (V::Str(s), "lower") => V::Str(Rc::new(s.to_lowercase())),
        (V::Str(s), "trim") => V::Str(Rc::new(s.trim().to_string())),
        (V::Str(s), "split") => {
            let sep = as_str(&one(0));
            let parts: Vec<V> = s
                .split(sep.as_str())
                .map(|x| V::Str(Rc::new(x.to_string())))
                .collect();
            V::List(Rc::new(RefCell::new(parts)))
        }
        (V::Str(s), "replace") => V::Str(Rc::new(s.replace(&as_str(&one(0)), &as_str(&one(1))))),
        (V::Str(s), "find") => V::Int(s.find(&as_str(&one(0))).map(|x| x as i64).unwrap_or(-1)),
        // toString 对所有值都有（规范 4.8：Var 至少能判类型、取类型名、toString）
        (_, "toString") | (_, "to_string") => V::Str(Rc::new(recv.to_string())),
        // 4.7：无符号类型的 toString —— 同一个位模式按 u64 打，
        // 否则 uint64 的最大值会印成 -1（编译器知道静态类型，这里只差一个入口）
        (V::Int(i), "to_string_u") => V::Str(Rc::new((*i as u64).to_string())),
        (_, "typeName") | (_, "type_name") => V::Str(Rc::new(match recv {
            V::Null => "null".to_string(),
            V::Int(_) => "int".to_string(),
            V::Dec(_) => "decimal".to_string(),
            V::Float(_) => "float".to_string(),
            V::Bool(_) => "bool".to_string(),
            V::Str(_) => "str".to_string(),
            V::Bytes(_) => "bytes".to_string(),
            V::View(_) => "wstr".to_string(),
            V::List(_) => "list".to_string(),
            V::Dict(_) => "dict".to_string(),
            V::Obj(o) => o.borrow().kind.clone(),
            V::Task(_) => "Task".to_string(),
            V::Func(_) | V::Closure(_, _) => "delegate".to_string(),
            V::Handle(h) => match &*h.borrow() {
                H::Tcp(_) => "TcpStream".to_string(),
                H::Listen(_) => "TcpListener".to_string(),
                H::Chan(_) => "Channel".to_string(),
                H::Mutex(_) => "Mutex".to_string(),
                H::Atomic(_) => "Atomic".to_string(),
                H::Cancel(_) => "CancelSource".to_string(),
                H::Raw(_) => "Opaque".to_string(),
                H::Closed => "Handle(closed)".to_string(),
            },
        })),
        // 句柄上的方法：套接字读写、监听接受、通道收发、互斥与原子量
        (V::Handle(h), "cancel") => {
            match &*h.borrow() {
                H::Cancel(flag) => flag.set(true),
                _ => return Err(Trap::Throw(err("FormatError", "cancel() 要取消源"))),
            }
            V::Null
        }
        (V::Handle(h), "close") => {
            let mut b = h.borrow_mut();
            match &mut *b {
                H::Tcp(s) => {
                    use std::io::Write;
                    let _ = s.flush();
                }
                H::Listen(_) => {}
                H::Chan(_) => {}
                H::Mutex(held) => *held = false,
                H::Atomic(_) => {}
                H::Cancel(_) => {}
                H::Raw(_) => {}
                // 重复 close 幂等：析构里兜底关一次是常规写法，不该炸
                H::Closed => return Ok(Some(V::Null)),
            }
            // 资源在这里当场放掉（Tcp/Listen 的 drop 就是关闭），只留"已关闭"标记
            *b = H::Closed;
            V::Null
        }
        (V::Handle(h), "write") => {
            use std::io::Write;
            let text = as_str(&one(0));
            let mut b = h.borrow_mut();
            match &mut *b {
                H::Tcp(s) => {
                    s.write_all(text.as_bytes())
                        .map_err(|e| Trap::Throw(err("OSError", format!("写套接字失败: {e}"))))?;
                    s.flush()
                        .map_err(|e| Trap::Throw(err("OSError", format!("刷套接字失败: {e}"))))?;
                    V::Int(text.len() as i64)
                }
                _ => return Err(Trap::Throw(err("FormatError", "write 要 TcpStream"))),
            }
        }
        (V::Handle(h), "read_line") => {
            use std::io::Read;
            let mut b = h.borrow_mut();
            let H::Tcp(s) = &mut *b else {
                return Err(Trap::Throw(err("FormatError", "read_line 要 TcpStream")));
            };
            let mut out = Vec::new();
            let mut byte = [0u8; 1];
            loop {
                match s.read(&mut byte) {
                    Ok(0) => break,
                    Ok(_) => {
                        if byte[0] == b'\n' {
                            break;
                        }
                        if byte[0] != b'\r' {
                            out.push(byte[0]);
                        }
                    }
                    Err(e) => {
                        return Err(Trap::Throw(err("OSError", format!("读套接字失败: {e}"))))
                    }
                }
            }
            V::Str(Rc::new(String::from_utf8_lossy(&out).to_string()))
        }
        (V::Handle(h), "read_all") => {
            use std::io::Read;
            let mut b = h.borrow_mut();
            let H::Tcp(s) = &mut *b else {
                return Err(Trap::Throw(err("FormatError", "read_all 要 TcpStream")));
            };
            let mut out = String::new();
            s.read_to_string(&mut out)
                .map_err(|e| Trap::Throw(err("OSError", format!("读套接字失败: {e}"))))?;
            V::Str(Rc::new(out))
        }
        (V::Handle(h), "accept") => {
            let mut b = h.borrow_mut();
            let H::Listen(l) = &mut *b else {
                return Err(Trap::Throw(err("FormatError", "accept 要 TcpListener")));
            };
            match l.accept() {
                Ok((s, _)) => V::Handle(Rc::new(RefCell::new(H::Tcp(s)))),
                Err(e) => return Err(Trap::Throw(err("OSError", format!("accept 失败: {e}")))),
            }
        }
        (V::Handle(h), "port") => {
            let b = h.borrow();
            match &*b {
                H::Listen(l) => V::Int(l.local_addr().map(|a| a.port() as i64).unwrap_or(0)),
                H::Tcp(s) => V::Int(s.local_addr().map(|a| a.port() as i64).unwrap_or(0)),
                _ => V::Int(0),
            }
        }
        (V::Handle(h), "send") => {
            let v = one(0);
            match &mut *h.borrow_mut() {
                H::Chan(q) => q.borrow_mut().push_back(v),
                _ => return Err(Trap::Throw(err("FormatError", "send 要 Channel"))),
            }
            V::Null
        }
        (V::Handle(h), "recv") => match &*h.borrow() {
            H::Chan(q) => q.borrow_mut().pop_front().unwrap_or(V::Null),
            _ => return Err(Trap::Throw(err("FormatError", "recv 要 Channel"))),
        },
        (V::Handle(h), "lock") => {
            let got = match &mut *h.borrow_mut() {
                H::Mutex(held) => {
                    let was = *held;
                    *held = true;
                    !was
                }
                _ => return Err(Trap::Throw(err("FormatError", "lock 要 Mutex"))),
            };
            V::Bool(got)
        }
        (V::Handle(h), "unlock") => {
            if let H::Mutex(held) = &mut *h.borrow_mut() {
                *held = false;
            }
            V::Null
        }
        (V::Handle(h), "add") => {
            let n = as_int(&one(0))?;
            match &mut *h.borrow_mut() {
                H::Atomic(v) => {
                    *v += n;
                    V::Int(*v)
                }
                _ => return Err(Trap::Throw(err("FormatError", "add 要 Atomic"))),
            }
        }
        (V::Handle(h), "get") => match &*h.borrow() {
            H::Atomic(v) => V::Int(*v),
            _ => return Err(Trap::Throw(err("FormatError", "get 要 Atomic"))),
        },
        _ => return Ok(None),
    }))
}

fn truthy(v: &V) -> bool {
    match v {
        V::Null => false,
        V::Bool(b) => *b,
        V::Int(i) => *i != 0,
        V::Float(f) => *f != 0.0,
        V::Str(s) => !s.is_empty(),
        V::List(l) => !l.borrow().is_empty(),
        V::Dict(d) => !d.borrow().is_empty(),
        _ => true,
    }
}

fn as_int(v: &V) -> R<i64> {
    match v {
        V::Int(i) => Ok(*i),
        V::Float(f) => Ok(*f as i64),
        other => Err(Trap::Fatal(format!("{other} 不是整数"))),
    }
}

fn as_str(v: &V) -> String {
    match v {
        V::Str(s) => (**s).clone(),
        other => other.to_string(),
    }
}

/// 6.5 / K-B020：句柄 close 过就别再喂给任何原语，直接抛 OSError。
/// `builtin_method` 里有一道同样的闸，这里是给 `Atomic.get(h)` 这类静态写法的。
fn need_open(v: &V, what: &str) -> R<()> {
    if let V::Handle(h) = v {
        if matches!(&*h.borrow(), H::Closed) {
            return Err(Trap::Throw(err(
                "OSError",
                format!("句柄已经关闭：{what} 不能再用"),
            )));
        }
    }
    Ok(())
}

/// 11.2：Handle 交给 C 时就是 void*（H::Raw 装着外部指针）。
fn handle_ptr(v: &V) -> R<u64> {    match v {
        V::Handle(h) => match &*h.borrow() {
            H::Raw(p) => Ok(*p as u64),
            _ => Ok(0),
        },
        V::Null => Ok(0),
        other => as_int(other).map(|x| x as u64),
    }
}

fn as_f64(v: &V) -> f64 {
    match v {
        V::Float(f) => *f,
        V::Int(i) => *i as f64,
        _ => 0.0,
    }
}

/// 11.2：结构体按值传时，槽里放的是原始 8 字节（不是普通整数语义），按位取。
fn raw_word(v: &V) -> R<u64> {
    match v {
        V::Int(i) => Ok(*i as u64),
        _ => Err(Trap::Fatal(format!(
            "结构体按值传的槽里应当是 8 字节原始值，得到 {v}"
        ))),
    }
}

/// 11.5：带原码的 OSError。
fn os_error_code(msg: impl Into<String>, code: i64) -> V {
    let mut named = HashMap::new();
    named.insert("code".to_string(), V::Int(code));
    named.insert("message".to_string(), V::Str(Rc::new(msg.into())));
    V::Obj(Rc::new(RefCell::new(Obj {
        id: std::cell::Cell::new(0),
        deinit_done: std::cell::Cell::new(false),
        kind: "OSError".to_string(),
        fields: HashMap::new(),
        named,
    })))
}

/// 把 IO 的 std 错误包成 OSError（12.2：可能失败的操作一律抛，不返回 null）。
/// 读一行，去掉行尾换行；EOF 返回 None（调用方给 null，别给空串）。
///
/// 阻塞读之前必须先把 stdout 刷出去：输出接到管道/文件时（`kc run x.krt > log`
/// 或测试脚本喂输入）stdio 是全缓冲的，不刷就是"提示语卡在缓冲区里，
/// 用户对着空白等"。任何交互式命令行程序都得这么干。
fn flush_prompt() {
    use std::io::Write;
    let _ = std::io::stdout().flush();
}

fn read_plain_line() -> Option<String> {
    flush_prompt();
    let mut line = String::new();
    use std::io::BufRead;
    let stdin = std::io::stdin();
    match stdin.lock().read_line(&mut line) {
        Ok(0) => return None,
        Ok(_) => {}
        Err(_) => return None,
    }
    while line.ends_with('\n') || line.ends_with('\r') {
        line.pop();
    }
    Some(line)
}

/// 读一行不回显。Windows 上走控制台模式位（ENABLE_ECHO_INPUT），
/// 非 Windows 或拿不到句柄时退回普通读取（宁可回显，也不要卡住）。
fn read_password_line() -> R<Option<String>> {
    flush_prompt();
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetStdHandle(which: u32) -> *mut core::ffi::c_void;
            fn GetConsoleMode(h: *mut core::ffi::c_void, mode: *mut u32) -> i32;
            fn SetConsoleMode(h: *mut core::ffi::c_void, mode: u32) -> i32;
        }
        const STD_INPUT_HANDLE: u32 = -10i32 as u32;
        const ENABLE_ECHO_INPUT: u32 = 0x0004;
        let h = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
        let mut mode = 0u32;
        let ok = unsafe { GetConsoleMode(h, &mut mode) } != 0;
        if ok {
            let _ = unsafe { SetConsoleMode(h, mode & !ENABLE_ECHO_INPUT) };
        }
        let line = read_plain_line();
        if ok {
            let _ = unsafe { SetConsoleMode(h, mode) };
        }
        // 用户看不见自己敲了什么，回车后补一个换行，后面的输出才不会粘在一行。
        if line.is_some() {
            eprintln!();
        }
        Ok(line)
    }
    #[cfg(not(windows))]
    {
        Ok(read_plain_line())
    }
}

/// 把 str / bytes 统一看成字节串。`hex:` 前缀显式声明十六进制，
/// 不做"看着像 hex 就自动解"的猜测；写了 `hex:` 却不是合法十六进制
/// 就直接报错，不退回字面字节——那种"看着成功其实换了语义"最难查。
fn arg_bytes(v: &V) -> R<Vec<u8>> {
    match v {
        V::Bytes(b) => Ok((**b).clone()),
        other => {
            let s = as_str(other);
            if let Some(rest) = s.strip_prefix("hex:") {
                match crate::bcl::hash::unhex(rest) {
                    Some(b) => Ok(b),
                    None => Err(Trap::Throw(err(
                        "FormatError",
                        format!("`hex:` 后面不是合法十六进制：{rest}"),
                    ))),
                }
            } else {
                Ok(s.into_bytes())
            }
        }
    }
}

fn aes_check(k: &[u8], iv: &[u8]) -> R<()> {
    if !matches!(k.len(), 16 | 24 | 32) {
        return Err(Trap::Throw(err(
            "FormatError",
            format!("AES 的 key 要 16/24/32 字节，得到 {} 字节", k.len()),
        )));
    }
    if iv.len() != 16 {
        return Err(Trap::Throw(err(
            "FormatError",
            format!("AES 的 iv 要 16 字节，得到 {} 字节", iv.len()),
        )));
    }
    Ok(())
}

fn io_trap(path: &str, e: std::io::Error) -> Trap {
    let mut named = HashMap::new();
    named.insert(
        "code".to_string(),
        V::Int(e.raw_os_error().unwrap_or(0) as i64),
    );
    named.insert("path".to_string(), V::Str(Rc::new(path.to_string())));
    named.insert("message".to_string(), V::Str(Rc::new(e.to_string())));
    Trap::Throw(V::Obj(Rc::new(RefCell::new(Obj {
        id: std::cell::Cell::new(0),
        deinit_done: std::cell::Cell::new(false),
        kind: "OSError".to_string(),
        fields: HashMap::new(),
        named,
    }))))
}

/// 纯词法路径归一化：去掉 `.`、折叠 `..`，分隔符统一成平台分隔符。
fn normalize_path(p: &str) -> String {
    use std::path::{Component, Path, PathBuf};
    let mut out = PathBuf::new();
    for c in Path::new(p).components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        ".".to_string()
    } else {
        out.to_string_lossy().to_string()
    }
}

/// List.sort 的排序口径：都是数就按数，否则按字符串。
fn sort_values(v: &mut [V]) {
    let all_num = v.iter().all(|x| matches!(x, V::Int(_) | V::Float(_)));
    if all_num {
        v.sort_by(|a, b| {
            let x = match a {
                V::Int(i) => *i as f64,
                V::Float(f) => *f,
                _ => 0.0,
            };
            let y = match b {
                V::Int(i) => *i as f64,
                V::Float(f) => *f,
                _ => 0.0,
            };
            x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal)
        });
    } else {
        v.sort_by_key(|a| a.to_string());
    }
}

fn list_items(v: &V) -> R<Vec<V>> {
    match v {
        V::List(l) => Ok(l.borrow().clone()),
        other => Err(Trap::Throw(err(
            "FormatError",
            format!("要一个 list，得到 {other}"),
        ))),
    }
}

fn as_func(v: &V) -> R<usize> {
    match v {
        V::Func(fi) => Ok(*fi as usize),
        other => Err(Trap::Throw(err(
            "FormatError",
            format!("要一个函数（delegate），得到 {other}"),
        ))),
    }
}

fn j_to_v(j: crate::bcl::json::J) -> V {
    use crate::bcl::json::J;
    match j {
        J::Null => V::Null,
        J::Bool(b) => V::Bool(b),
        J::Int(i) => V::Int(i),
        J::Float(f) => V::Float(f),
        J::Str(s) => V::Str(Rc::new(s)),
        J::Arr(items) => V::List(Rc::new(RefCell::new(
            items.into_iter().map(j_to_v).collect(),
        ))),
        J::Obj(items) => V::Dict(Rc::new(RefCell::new(
            items
                .into_iter()
                .map(|(k, v)| (V::Str(Rc::new(k)), j_to_v(v)))
                .collect(),
        ))),
    }
}

fn v_to_j(v: &V) -> R<crate::bcl::json::J> {
    use crate::bcl::json::J;
    Ok(match v {
        V::Null => J::Null,
        V::Bool(b) => J::Bool(*b),
        V::Int(i) => J::Int(*i),
        V::Float(f) => J::Float(*f),
        V::Str(s) => J::Str((**s).clone()),
        V::Bytes(b) => J::Str(String::from_utf8_lossy(b).to_string()),
        V::List(l) => J::Arr(l.borrow().iter().map(v_to_j).collect::<R<Vec<J>>>()?),
        V::Dict(d) => {
            let mut items = Vec::new();
            for (k, val) in d.borrow().iter() {
                items.push((as_str(k), v_to_j(val)?));
            }
            J::Obj(items)
        }
        V::Obj(o) => {
            let o = o.borrow();
            let mut items = Vec::new();
            for (k, val) in o.named.iter() {
                items.push((k.clone(), v_to_j(val)?));
            }
            J::Obj(items)
        }
        other => {
            return Err(Trap::Throw(err(
                "FormatError",
                format!("{other} 不能写成 JSON"),
            )))
        }
    })
}

/// 未捕获异常落到终端时的写法：`Kind: 说明`。
/// 原来直接 `{v}`，而对象的 Display 只印 `<Kind>`，于是 `10/0` 只显示
/// `<FormatError>`，用户看不到"整数除零"这句真正有用的说明。
pub fn throw_text(v: &V) -> String {
    if let V::Obj(o) = v {
        let o = o.borrow();
        if let Some(V::Str(m)) = o.named.get("message") {
            return format!("{}: {}", o.kind, m);
        }
        return o.kind.clone();
    }
    format!("{v}")
}

fn err(kind: &str, msg: impl Into<String>) -> V {
    let mut named = HashMap::new();
    named.insert("message".to_string(), V::Str(Rc::new(msg.into())));
    V::Obj(Rc::new(RefCell::new(Obj {
        id: std::cell::Cell::new(0),
        deinit_done: std::cell::Cell::new(false),
        kind: kind.to_string(),
        fields: HashMap::new(),
        named,
    })))
}

fn err_obj(kind: &str, msg: impl Into<String>) -> V {
    err(kind, msg)
}

fn cancel_error() -> V {
    err("CancelError", "任务已被取消")
}

fn timeout_error() -> V {
    err("TimeoutError", "超时")
}

fn is_cancel_error(v: &V) -> bool {
    matches!(v, V::Obj(o) if o.borrow().kind == "CancelError")
}

/// 9.6：把其余错误挂到第一个错误的 causes 上，最多 8 条，其余只计数。
fn attach_causes(e: &mut V, causes: Vec<V>, suppressed: usize) {
    if let V::Obj(o) = e {
        let mut b = o.borrow_mut();
        let list: Vec<V> = causes;
        b.named
            .insert("causes".to_string(), V::List(Rc::new(RefCell::new(list))));
        b.named
            .insert("suppressed_count".to_string(), V::Int(suppressed as i64));
    }
}

/// 9.7：块被取消时，任务手里握着的套接字句柄必须关掉（不留半死连接）。
fn close_handles(v: &V) {
    match v {
        V::Handle(h) => {
            let mut b = h.borrow_mut();
            if let H::Tcp(s) = &mut *b {
                use std::io::Write;
                let _ = s.flush();
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
        V::List(l) => {
            for x in l.borrow().iter() {
                close_handles(x);
            }
        }
        V::Dict(d) => {
            for (k, x) in d.borrow().iter() {
                close_handles(k);
                close_handles(x);
            }
        }
        V::Obj(o) => {
            for x in o.borrow().named.values() {
                close_handles(x);
            }
        }
        _ => {}
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn bitop(a: V, b: V, op: &str) -> R<V> {
    let i = match &a {
        V::Int(x) => *x,
        V::Bool(x) => *x as i64,
        _ => num(&a)? as i64,
    };
    let j = match &b {
        V::Int(x) => *x,
        V::Bool(x) => *x as i64,
        _ => num(&b)? as i64,
    };
    // 移位量按 64 取模：`x << 64` 不 panic，也不静默清零
    let s = (j as u32) & 63;
    Ok(V::Int(match op {
        "<<" => i.wrapping_shl(s),
        ">>" => i.wrapping_shr(s),
        "&" => i & j,
        "|" => i | j,
        "^" => i ^ j,
        _ => 0,
    }))
}

fn arith(a: V, b: V, op: char) -> R<V> {
    match (&a, &b) {
        (V::Str(x), _) | (_, V::Str(x)) if op == '+' => {
            let _ = x;
            Ok(V::Str(Rc::new(format!("{a}{b}"))))
        }
        (V::Int(x), V::Int(y)) => Ok(match op {
            '+' => V::Int(x.wrapping_add(*y)),
            '-' => V::Int(x.wrapping_sub(*y)),
            '*' => V::Int(x.wrapping_mul(*y)),
            '/' => {
                if *y == 0 {
                    return Err(Trap::Throw(err("FormatError", "整数除零")));
                }
                V::Int(x.wrapping_div(*y))
            }
            '%' => {
                if *y == 0 {
                    return Err(Trap::Throw(err("FormatError", "整数取模零")));
                }
                V::Int(x.wrapping_rem(*y))
            }
            '^' => V::Int(if *y < 0 { 0 } else { x.wrapping_pow(*y as u32) }),
            _ => V::Null,
        }),
        (V::Dec(x), V::Dec(y)) => Ok(match op {
            '+' => match x.checked_add(*y) {
                Some(v) => V::Dec(v),
                None => return Err(Trap::Throw(err("FormatError", "decimal 加法溢出（超出 128 位）"))),
            },
            '-' => match x.checked_sub(*y) {
                Some(v) => V::Dec(v),
                None => return Err(Trap::Throw(err("FormatError", "decimal 减法溢出（超出 128 位）"))),
            },
            '*' => match dec_mul(*x, *y) {
                Some(v) => V::Dec(v),
                None => return Err(Trap::Throw(err("FormatError", "decimal 乘法溢出（超出 128 位）"))),
            },
            '/' => {
                if *y == 0 {
                    return Err(Trap::Throw(err("FormatError", "decimal 除零")));
                }
                match x.checked_mul(DEC_ONE).and_then(|n| dec_div_exact(n, *y)) {
                    Some(v) => V::Dec(v),
                    None => return Err(Trap::Throw(err("FormatError", "decimal 除法溢出（超出 128 位）"))),
                }
            }
            _ => {
                return Err(Trap::Throw(err(
                    "FormatError",
                    "decimal 只支持 + - * /，取模与幂请先转成 int 或 float",
                )))
            }
        }),
        (V::Dec(_), _) | (_, V::Dec(_)) => {
            Err(Trap::Throw(err(
                "FormatError",
                "decimal 不和其它数值类型直接运算，先显式转换",
            )))
        }
        _ => {
            let x = num(&a)?;
            let y = num(&b)?;
            Ok(V::Float(match op {
                '+' => x + y,
                '-' => x - y,
                '*' => x * y,
                '/' => {
                    if y == 0.0 {
                        return Err(Trap::Throw(err("FormatError", "浮点除零")));
                    }
                    x / y
                }
                '%' => x % y,
                '^' => x.powf(y),
                _ => 0.0,
            }))
        }
    }
}

fn num(v: &V) -> R<f64> {
    match v {
        V::Int(i) => Ok(*i as f64),
        V::Float(f) => Ok(*f),
        other => Err(Trap::Fatal(format!("{other} 不是数"))),
    }
}

/// 4.2：decimal 的小数位数与"1"的未缩放值。
pub const DEC_SCALE: u32 = 4;
/// decimal 的 1 个整数单位：定点小数固定 4 位，所以 1 = 10^4。
pub const DEC_ONE: i128 = 10_000;

/// 未缩放的 decimal → 文本：整数部分 + 最多 4 位小数，末尾 0 去掉；
/// 小数部分全 0 时不写小数点（12.0000 打 12，12.5000 打 12.5）。
pub fn fmt_dec(d: i128) -> String {
    let neg = d < 0;
    let a = d.unsigned_abs();
    let one = DEC_ONE as u128;
    let (ip, fp) = (a / one, a % one);
    let sign = if neg { "-" } else { "" };
    if fp == 0 {
        return format!("{sign}{ip}");
    }
    let mut frac = format!("{fp:04}");
    while frac.ends_with('0') {
        frac.pop();
    }
    format!("{sign}{ip}.{frac}")
}

/// 两个 scale=4 的数相乘：结果再除回 10^4，四舍五入（远离 0）。
fn dec_mul(a: i128, b: i128) -> Option<i128> {
    a.checked_mul(b).and_then(|p| dec_div_exact(p, DEC_ONE))
}

/// n / d 四舍五入（远离 0）。d 不能为 0（调用方先判）。
fn dec_div_exact(n: i128, d: i128) -> Option<i128> {
    let q = n / d;
    let r = n % d;
    if r == 0 {
        return Some(q);
    }
    let twice = r.checked_abs()?.checked_mul(2)?;
    if twice >= d.checked_abs()? {
        Some(if (n < 0) == (d < 0) { q + 1 } else { q - 1 })
    } else {
        Some(q)
    }
}

/// 把任意值转成 decimal：文本按十进制解析（多余小数位四舍五入），
/// 整数与浮点按 scale 缩放。
pub fn to_decimal(x: V) -> Option<V> {
    match x {
        V::Dec(_) => Some(x),
        V::Int(i) => (i as i128).checked_mul(DEC_ONE).map(V::Dec),
        V::Float(f) => {
            let scaled = f * DEC_ONE as f64;
            if !scaled.is_finite() {
                return None;
            }
            Some(V::Dec(scaled.round() as i128))
        }
        V::Bool(b) => Some(V::Dec(if b { DEC_ONE } else { 0 })),
        V::Str(s) => parse_decimal(&s).map(V::Dec),
        _ => None,
    }
}

/// 十进制文本 → 未缩放整数。接受前导 +/-、下划线、指数写法（12.5e-2）。
/// 超过 DEC_SCALE 位的小数按四舍五入收掉，不静默截断。
pub fn parse_decimal(src: &str) -> Option<i128> {
    let t: String = src.trim().replace('_', "");
    let (mant, exp) = match t.find(['e', 'E']) {
        Some(i) => (t[..i].to_string(), t[i + 1..].parse::<i32>().ok()?),
        None => (t.clone(), 0),
    };
    let (neg, body) = match mant.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, mant.strip_prefix('+').unwrap_or(&mant).to_string()),
    };
    let (ip, fp) = match body.find('.') {
        Some(i) => (body[..i].to_string(), body[i + 1..].to_string()),
        None => (body.clone(), String::new()),
    };
    if ip.is_empty() && fp.is_empty() {
        return None;
    }
    let mut digits = String::new();
    digits.push_str(if ip.is_empty() { "0" } else { &ip });
    let mut frac = fp;
    // 指数右移时补 0 到整数部分，左移时借小数位
    let want = DEC_SCALE as i32 + exp;
    while (frac.len() as i32) < want {
        frac.push('0');
    }
    let keep = want.max(0) as usize;
    let (head, tail) = frac.split_at(keep.min(frac.len()));
    digits.push_str(head);
    let mut v: i128 = digits.parse().ok()?;
    if neg {
        v = -v;
    }
    // 被切掉的第一位 >= 5 就进位（远离 0）
    if let Some(c) = tail.chars().next() {
        if c.to_digit(10)? >= 5 {
            v += if neg { -1 } else { 1 };
        }
    }
    Some(v)
}

fn index_get(o: &V, i: &V) -> R<V> {
    match (o, i) {
        (V::List(l), _) => {
            let idx = as_int(i)?;
            let l = l.borrow();
            let n = l.len() as i64;
            let at = if idx < 0 { n + idx } else { idx };
            if at < 0 || at >= n {
                return Err(Trap::Throw(err(
                    "IndexError",
                    format!("下标 {idx} 越界（长度 {n}）"),
                )));
            }
            Ok(l[at as usize].clone())
        }
        (V::Dict(d), k) => {
            let d = d.borrow();
            for (kk, vv) in d.iter() {
                if kk == k {
                    return Ok(vv.clone());
                }
            }
            Err(Trap::Throw(err("KeyError", format!("没有键 {k}"))))
        }
        (V::Str(s), _) => {
            let idx = as_int(i)?;
            let chars: Vec<char> = s.chars().collect();
            let n = chars.len() as i64;
            let at = if idx < 0 { n + idx } else { idx };
            if at < 0 || at >= n {
                return Err(Trap::Throw(err(
                    "IndexError",
                    format!("字符下标 {idx} 越界"),
                )));
            }
            Ok(V::Str(Rc::new(chars[at as usize].to_string())))
        }
        (other, _) => Err(Trap::Fatal(format!("{other} 不能取下标"))),
    }
}

fn index_set(o: &V, i: &V, v: V) -> R<()> {
    match o {
        V::List(l) => {
            let idx = as_int(i)?;
            let mut l = l.borrow_mut();
            if idx < 0 || idx as usize >= l.len() {
                l.push(v);
            } else {
                l[idx as usize] = v;
            }
            Ok(())
        }
        V::Dict(d) => {
            let mut d = d.borrow_mut();
            if let Some(slot) = d.iter_mut().find(|(k, _)| k == i) {
                slot.1 = v;
            } else {
                d.push((i.clone(), v));
            }
            Ok(())
        }
        other => Err(Trap::Fatal(format!("{other} 不能写下标"))),
    }
}

fn cast_to(x: V, tn: &str) -> Option<V> {
    Some(match tn {
        "int" | "int64" => match &x {
            V::Int(_) => x,
            V::Dec(d) => V::Int((*d / DEC_ONE) as i64),
            V::Float(f) => V::Int(*f as i64),
            V::Bool(b) => V::Int(*b as i64),
            V::Str(s) => match s.trim().parse::<i64>() {
                Ok(i) => V::Int(i),
                // 单字符按标量值转（`"A" as int` 得 65）
                Err(_) => {
                    let mut it = s.chars();
                    let c = it.next()?;
                    if it.next().is_some() {
                        return None;
                    }
                    V::Int(c as i64)
                }
            },
            _ => return None,
        },
        // char 用单字符 str 表示：4 字节 Unicode 标量值
        "char" => match &x {
            V::Str(s) => {
                let mut it = s.chars();
                let c = it.next()?;
                if it.next().is_some() {
                    return None;
                }
                V::Str(Rc::new(c.to_string()))
            }
            V::Int(i) => V::Str(Rc::new(
                char::try_from(u32::try_from(*i).ok()?).ok()?.to_string(),
            )),
            _ => return None,
        },
        // 4.6：decimal 与整数/浮点/文本之间走显式转换；文本转换按 DEC_SCALE 收敛
        "decimal" => match &x {
            V::Dec(_) => x,
            V::Int(i) => V::Dec(*i as i128 * DEC_ONE),
            V::Float(f) => V::Dec((f * DEC_ONE as f64).round() as i128),
            V::Str(s) => V::Dec(parse_decimal(s)?),
            _ => return None,
        },
        "float" => match &x {
            V::Float(_) => x,
            V::Int(i) => V::Float(*i as f64),
            V::Dec(d) => V::Float(*d as f64 / DEC_ONE as f64),
            V::Str(s) => V::Float(s.trim().parse().ok()?),
            _ => return None,
        },
        // 4.6：bytes ↔ str 是"位不动、看法变"。str→bytes 取 UTF-8；
        // bytes→str 用 UTF-8 有损解码（非法序列变 U+FFFD），不抛错——字节串本来就可以不是文本。
        "bytes" => match &x {
            V::Bytes(_) => x,
            V::View(b) => V::Bytes(b.clone()),
            V::Str(s) => V::Bytes(Rc::new(s.as_bytes().to_vec())),
            V::List(l) => V::Bytes(Rc::new(
                l.borrow()
                    .iter()
                    .map(|e| as_int(e).unwrap_or(0) as u8)
                    .collect::<Vec<u8>>(),
            )),
            _ => return None,
        },
        "str" => match &x {
            V::Bytes(b) | V::View(b) => V::Str(Rc::new(String::from_utf8_lossy(b).to_string())),
            _ => V::Str(Rc::new(x.to_string())),
        },
        _ => x,
    })
}

fn walk(root: &str, out: &mut Vec<String>) {
    let p = std::path::Path::new(root);
    if p.is_file() {
        out.push(root.to_string());
        return;
    }
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let path = e.path();
            if path.is_dir() {
                walk(&path.to_string_lossy(), out);
            } else {
                out.push(path.to_string_lossy().to_string());
            }
        }
    }
}

// ---------- 11.4 回调：把 Krait 函数交给 C ----------
//
// C 只能拿一个函数指针，而我们的函数在模块函数表里，所以用固定几个
// 编译器生成的小入口（thunk）做主调：thunk 只做一件事，把槽位号带回来，
// 真正的函数号在槽位表里。单线程事件循环下没有并发问题。

type Thunk = extern "system" fn(u64, u64, u64, u64) -> u64;

const CB_SLOTS: usize = 8;

static CB_FUNC: [std::sync::atomic::AtomicU64; CB_SLOTS] = [
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(u64::MAX),
];

static CB_NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 每个槽位回调的形参个数：thunk 一律按 4 个收，交回 Vm 前按真个数截断。
static CB_ARGC: [std::sync::atomic::AtomicU64; CB_SLOTS] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

thread_local! {
    /// 当前正在跑的 Vm（回调要回到它里面执行）。单线程，所以是线程局部。
    static CURRENT_VM: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(crate) fn set_current_vm(p: usize) {
    CURRENT_VM.with(|c| c.set(p));
}

fn cb_dispatch(slot: usize, a: [u64; 4]) -> u64 {
    use std::sync::atomic::Ordering;
    let fi = CB_FUNC[slot].load(Ordering::Relaxed);
    if fi == u64::MAX {
        return 0;
    }
    let p = CURRENT_VM.with(|c| c.get());
    if p == 0 {
        return 0;
    }
    let vm = unsafe { &mut *(p as *mut Vm) };
    let n = (CB_ARGC[slot].load(Ordering::Relaxed) as usize).min(4);
    let args: Vec<V> = a[..n].iter().map(|x| V::Int(*x as i64)).collect();
    match vm.call_into_value(fi as usize, args) {
        Ok(V::Int(i)) => i as u64,
        Ok(V::Bool(b)) => b as u64,
        Ok(V::Float(f)) => f.to_bits(),
        Ok(V::Null) => 0,
        _ => 0,
    }
}

macro_rules! make_thunk {
    ($name:ident, $slot:expr) => {
        extern "system" fn $name(a: u64, b: u64, c: u64, d: u64) -> u64 {
            cb_dispatch($slot, [a, b, c, d])
        }
    };
}

make_thunk!(cb0, 0);
make_thunk!(cb1, 1);
make_thunk!(cb2, 2);
make_thunk!(cb3, 3);
make_thunk!(cb4, 4);
make_thunk!(cb5, 5);
make_thunk!(cb6, 6);
make_thunk!(cb7, 7);

static CB_THUNKS: [Thunk; CB_SLOTS] = [cb0, cb1, cb2, cb3, cb4, cb5, cb6, cb7];

/// 注册一个回调函数，返回可以交给 C 的地址。
fn register_callback(fi: u32, argc: usize) -> u64 {
    use std::sync::atomic::Ordering;
    let slot = (CB_NEXT.fetch_add(1, Ordering::Relaxed) as usize) % CB_SLOTS;
    CB_FUNC[slot].store(fi as u64, Ordering::Relaxed);
    CB_ARGC[slot].store(argc as u64, Ordering::Relaxed);
    CB_THUNKS[slot] as usize as u64
}

// ═══════════════════════════════════════════════════════════════════════════
// BCL 第二批：把 Krait 的标准库做到和 Penumbra 的非 GUI BCL 同一水平
//
// 口径（用户 2026-12-07 的原话）：Krait 与 Penumbra 是一个级别的事情，
// 只是 Krait 不搞 GUI。所以 Penumbra 有的非 GUI 能力——数学、路径、集合、
// JSON、编码、进程与环境、CLI 解析——这里必须也有，而且是真的算，
// 不是"有签名、调用打警告"的占位。每条都在 bcl.yaml 里记 impl，
// 在 dev\bcl\*.test.krt 里有正常/边界/异常断言。
//
// 参数按调用顺序取（pop_n），名字不在本表里就原样放回栈上交回上层。
// ═══════════════════════════════════════════════════════════════════════════

fn b2s(a: &[V], i: usize) -> String {
    a.get(i).map(as_str).unwrap_or_default()
}

fn b2i(a: &[V], i: usize) -> R<i64> {
    match a.get(i) {
        Some(v) => as_int(v),
        None => Ok(0),
    }
}

fn b2f(a: &[V], i: usize) -> f64 {
    a.get(i).map(as_f64).unwrap_or(0.0)
}

/// 取"可选的第 i 个整数参数"：真正缺参时才用默认值。
/// 不能写 `b2i(a, i).unwrap_or(d)`——b2i 缺参给 0，永远不会落到默认值。
fn b2i_opt(a: &[V], i: usize, d: i64) -> R<i64> {
    if i < a.len() {
        b2i(a, i)
    } else {
        Ok(d)
    }
}

fn b2bool(a: &[V], i: usize) -> R<bool> {
    match a.get(i) {
        Some(V::Bool(b)) => Ok(*b),
        Some(other) => Err(b2err(format!("这里要一个 bool，得到 {other}"))),
        None => Ok(false),
    }
}

fn b2err(msg: impl Into<String>) -> Trap {
    Trap::Throw(err("FormatError", msg.into()))
}

fn b2list(v: &V, who: &str) -> R<Rc<RefCell<Vec<V>>>> {
    match v {
        V::List(l) => Ok(l.clone()),
        other => Err(b2err(format!("{who} 要一个 list，得到 {other}"))),
    }
}

fn b2dict(v: &V, who: &str) -> R<DictRef> {
    match v {
        V::Dict(d) => Ok(d.clone()),
        other => Err(b2err(format!("{who} 要一个 dict，得到 {other}"))),
    }
}

fn b2strs(xs: Vec<String>) -> V {
    V::List(Rc::new(RefCell::new(
        xs.into_iter().map(|s| V::Str(Rc::new(s))).collect(),
    )))
}

fn b2ints(xs: Vec<i64>) -> V {
    V::List(Rc::new(RefCell::new(xs.into_iter().map(V::Int).collect())))
}

/// 按字符下标切一段。`start` 为负从尾部数，`n` 为负取到末尾。
fn b2sub(s: &str, start: i64, n: i64) -> String {
    let cs: Vec<char> = s.chars().collect();
    let len = cs.len() as i64;
    let mut a = if start < 0 { len + start } else { start };
    if a < 0 {
        a = 0;
    }
    if a > len {
        a = len;
    }
    let mut b = if n < 0 { len } else { a + n };
    if b > len {
        b = len;
    }
    if b < a {
        b = a;
    }
    cs[a as usize..b as usize].iter().collect()
}

fn b2num(v: &V) -> Option<f64> {
    match v {
        V::Int(i) => Some(*i as f64),
        V::Float(f) => Some(*f),
        V::Dec(d) => Some(*d as f64 / crate::vm::DEC_ONE as f64),
        _ => None,
    }
}

/// 数值优先、非数值退回文本序：和 List.sort 的口径一致。
fn b2lt(a: &V, b: &V) -> bool {
    match (b2num(a), b2num(b)) {
        (Some(x), Some(y)) => x < y,
        _ => a.to_string() < b.to_string(),
    }
}

fn b2hash_input(v: &V) -> Vec<u8> {
    match v {
        V::Bytes(b) => (**b).clone(),
        other => as_str(other).into_bytes(),
    }
}

impl<'m> Vm<'m> {
    /// 第二批 BCL。返回 None 表示这个名字不属于这一批（参数原样放回）。
    fn bcl2(&mut self, name: &str, argc: usize) -> R<Option<()>> {
        let a = self.pop_n(argc)?;
        match bcl2_eval(name, &a, &self.argv) {
            Ok(Some(v)) => {
                self.stack.push(v);
                Ok(Some(()))
            }
            Ok(None) => {
                // 不是这一批：参数按原顺序放回去，交回调用点报错
                self.stack.extend(a);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}

fn bcl2_eval(name: &str, a: &[V], argv: &[String]) -> R<Option<V>> {
    let v = match name {
        // ─────────────────────────────── Str
        "Str.upper" => V::Str(Rc::new(b2s(a, 0).to_uppercase())),
        "Str.lower" => V::Str(Rc::new(b2s(a, 0).to_lowercase())),
        "Str.len" => V::Int(b2s(a, 0).chars().count() as i64),
        "Str.byte_len" => V::Int(b2s(a, 0).len() as i64),
        "Str.substring" => {
            let s = b2s(a, 0);
            let start = b2i(a, 1)?;
            let n = b2i_opt(a, 2, -1)?;
            V::Str(Rc::new(b2sub(&s, start, n)))
        }
        "Str.char_at" => {
            let s = b2s(a, 0);
            let i = b2i(a, 1)?;
            let cs: Vec<char> = s.chars().collect();
            let len = cs.len() as i64;
            let at = if i < 0 { len + i } else { i };
            if at < 0 || at >= len {
                V::Str(Rc::new(String::new()))
            } else {
                V::Str(Rc::new(cs[at as usize].to_string()))
            }
        }
        "Str.index_of" => {
            let s = b2s(a, 0);
            let sub = b2s(a, 1);
            V::Int(
                s.find(sub.as_str())
                    .map(|b| s[..b].chars().count() as i64)
                    .unwrap_or(-1),
            )
        }
        "Str.last_index_of" => {
            let s = b2s(a, 0);
            let sub = b2s(a, 1);
            V::Int(
                s.rfind(sub.as_str())
                    .map(|b| s[..b].chars().count() as i64)
                    .unwrap_or(-1),
            )
        }
        "Str.contains" => V::Bool(b2s(a, 0).contains(&b2s(a, 1))),
        "Str.starts_with" => V::Bool(b2s(a, 0).starts_with(&b2s(a, 1))),
        "Str.ends_with" => V::Bool(b2s(a, 0).ends_with(&b2s(a, 1))),
        "Str.repeat" => {
            let s = b2s(a, 0);
            let n = b2i(a, 1)?;
            if n < 0 {
                return Err(b2err(format!("Str.repeat 的次数不能是负数：{n}")));
            }
            V::Str(Rc::new(s.repeat(n as usize)))
        }
        "Str.pad_start" | "Str.pad_end" => {
            let s = b2s(a, 0);
            let n = b2i(a, 1)?;
            let fill = if a.len() > 2 { b2s(a, 2) } else { " ".to_string() };
            let fill = if fill.is_empty() { " ".to_string() } else { fill };
            let cur = s.chars().count() as i64;
            if n <= cur {
                V::Str(Rc::new(s))
            } else {
                let need = (n - cur) as usize;
                let pad: String = fill.chars().cycle().take(need).collect();
                V::Str(Rc::new(if name == "Str.pad_start" {
                    format!("{pad}{s}")
                } else {
                    format!("{s}{pad}")
                }))
            }
        }
        "Str.split_lines" => {
            let s = b2s(a, 0);
            if s.is_empty() {
                b2strs(Vec::new())
            } else {
                let mut out: Vec<String> = s
                    .split('\n')
                    .map(|x| x.strip_suffix('\r').unwrap_or(x).to_string())
                    .collect();
                // 末尾换行不算多一行空行
                if let Some(last) = out.last() {
                    if last.is_empty() && s.ends_with('\n') {
                        out.pop();
                    }
                }
                b2strs(out)
            }
        }
        "Str.join" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Str.join")?;
            let sep = b2s(a, 1);
            let parts: Vec<String> = xs.borrow().iter().map(|v| v.to_string()).collect();
            V::Str(Rc::new(parts.join(&sep)))
        }
        "Str.trim_start" => V::Str(Rc::new(b2s(a, 0).trim_start().to_string())),
        "Str.trim_end" => V::Str(Rc::new(b2s(a, 0).trim_end().to_string())),
        "Str.reverse" => V::Str(Rc::new(b2s(a, 0).chars().rev().collect::<String>())),
        "Str.is_digit" => {
            let s = b2s(a, 0);
            V::Bool(!s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
        }
        "Str.is_alpha" => {
            let s = b2s(a, 0);
            V::Bool(!s.is_empty() && s.chars().all(|c| c.is_alphabetic()))
        }
        "Str.count" => {
            let s = b2s(a, 0);
            let sub = b2s(a, 1);
            if sub.is_empty() {
                V::Int(0)
            } else {
                V::Int(s.matches(sub.as_str()).count() as i64)
            }
        }
        "Str.replace_first" => {
            let s = b2s(a, 0);
            let from = b2s(a, 1);
            let to = b2s(a, 2);
            V::Str(Rc::new(s.replacen(from.as_str(), to.as_str(), 1)))
        }
        "Str.from_int" => V::Str(Rc::new(b2i(a, 0)?.to_string())),
        "Str.from_float" => {
            let f = b2f(a, 0);
            let s = if f.fract() == 0.0 && f.abs() < 1e16 {
                format!("{:.1}", f)
            } else {
                format!("{}", f)
            };
            V::Str(Rc::new(s))
        }
        "Str.from_bool" => V::Str(Rc::new(if b2bool(a, 0)? { "true" } else { "false" }.to_string())),
        "Str.parse_int" => {
            let s = b2s(a, 0);
            match s.trim().parse::<i64>() {
                Ok(v) => V::Int(v),
                Err(_) => return Err(b2err(format!("`{s}` 不是整数"))),
            }
        }
        "Str.parse_float" => {
            let s = b2s(a, 0);
            match s.trim().parse::<f64>() {
                Ok(v) => V::Float(v),
                Err(_) => return Err(b2err(format!("`{s}` 不是浮点数"))),
            }
        }
        "Str.char_code" => {
            let s = b2s(a, 0);
            match s.chars().next() {
                Some(c) => V::Int(c as u32 as i64),
                None => return Err(b2err("Str.char_code 要一个非空串")),
            }
        }
        "Str.from_char_code" => {
            let i = b2i(a, 0)?;
            match u32::try_from(i).ok().and_then(char::from_u32) {
                Some(c) => V::Str(Rc::new(c.to_string())),
                None => return Err(b2err(format!("{i} 不是合法字符码"))),
            }
        }
        // ─────────────────────────────── Math
        "Math.abs" => match a.first() {
            Some(V::Int(i)) => V::Int(i.abs()),
            Some(V::Float(f)) => V::Float(f.abs()),
            Some(V::Dec(d)) => V::Dec(d.abs()),
            Some(other) => return Err(b2err(format!("Math.abs 要数字，得到 {other}"))),
            None => V::Null,
        },
        "Math.min" | "Math.max" => {
            let x = a.first().cloned().unwrap_or(V::Null);
            let y = a.get(1).cloned().unwrap_or(V::Null);
            let take_x = if name == "Math.min" {
                // x 更小（y 不小于 x）才留 x；相等也留 x，避免换手
                !b2lt(&y, &x)
            } else {
                // max 反过来：y 比 x 小才留 x
                !b2lt(&x, &y)
            };
            if take_x {
                x
            } else {
                y
            }
        }
        "Math.clamp" => {
            let x = a.first().cloned().unwrap_or(V::Null);
            let lo = a.get(1).cloned().unwrap_or(V::Null);
            let hi = a.get(2).cloned().unwrap_or(V::Null);
            if b2lt(&hi, &lo) {
                return Err(b2err(format!("Math.clamp 的下界 {lo} 大于上界 {hi}")));
            }
            if b2lt(&x, &lo) {
                lo
            } else if b2lt(&hi, &x) {
                hi
            } else {
                x
            }
        }
        "Math.sign" => match a.first() {
            Some(V::Int(i)) => V::Int(if *i > 0 { 1 } else if *i < 0 { -1 } else { 0 }),
            Some(V::Float(f)) => V::Float(if *f > 0.0 { 1.0 } else if *f < 0.0 { -1.0 } else { 0.0 }),
            Some(other) => return Err(b2err(format!("Math.sign 要数字，得到 {other}"))),
            None => V::Null,
        },
        "Math.floor" => V::Int(b2f(a, 0).floor() as i64),
        "Math.ceil" => V::Int(b2f(a, 0).ceil() as i64),
        "Math.round" => V::Int(b2f(a, 0).round() as i64),
        "Math.trunc" => V::Int(b2f(a, 0).trunc() as i64),
        "Math.sqrt" => {
            let x = b2f(a, 0);
            if x < 0.0 {
                return Err(b2err(format!("Math.sqrt 的负数没有实数平方根：{x}")));
            }
            V::Float(x.sqrt())
        }
        "Math.pow" => {
            // 两个整数且指数非负就走整数幂：2^10 该是精确的 1024，不是 1024.0
            match (a.first(), a.get(1)) {
                (Some(V::Int(b)), Some(V::Int(e))) if *e >= 0 => {
                    let mut acc: i64 = 1;
                    let mut k = 0i64;
                    while k < *e {
                        acc = acc.wrapping_mul(*b);
                        k += 1;
                    }
                    V::Int(acc)
                }
                _ => V::Float(b2f(a, 0).powf(b2f(a, 1))),
            }
        }
        "Math.gcd" => {
            let mut x = b2i(a, 0)?.abs();
            let mut y = b2i(a, 1)?.abs();
            while y != 0 {
                let t = x % y;
                x = y;
                y = t;
            }
            V::Int(x)
        }
        "Math.log" | "Math.log10" => {
            let x = b2f(a, 0);
            if x <= 0.0 {
                return Err(b2err(format!("对数要正数，得到 {x}")));
            }
            V::Float(if name == "Math.log" { x.ln() } else { x.log10() })
        }
        "Math.exp" => V::Float(b2f(a, 0).exp()),
        "Math.sin" => V::Float(b2f(a, 0).sin()),
        "Math.cos" => V::Float(b2f(a, 0).cos()),
        "Math.tan" => V::Float(b2f(a, 0).tan()),
        "Math.pi" => V::Float(std::f64::consts::PI),
        "Math.e" => V::Float(std::f64::consts::E),
        // ─────────────────────────────── List
        "List.append" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.append")?;
            let mut out = xs.borrow().clone();
            out.push(a.get(1).cloned().unwrap_or(V::Null));
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.push" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.push")?;
            xs.borrow_mut().push(a.get(1).cloned().unwrap_or(V::Null));
            V::Null
        }
        "List.concat" => {
            let x = b2list(&a.first().cloned().unwrap_or(V::Null), "List.concat")?;
            let y = b2list(&a.get(1).cloned().unwrap_or(V::Null), "List.concat")?;
            let mut out = x.borrow().clone();
            out.extend(y.borrow().iter().cloned());
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.slice" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.slice")?;
            let start = b2i(a, 1)?;
            let n = b2i_opt(a, 2, -1)?;
            let src = xs.borrow();
            let len = src.len() as i64;
            let mut s0 = if start < 0 { len + start } else { start };
            if s0 < 0 {
                s0 = 0;
            }
            if s0 > len {
                s0 = len;
            }
            let mut e = if n < 0 { len } else { s0 + n };
            if e > len {
                e = len;
            }
            if e < s0 {
                e = s0;
            }
            V::List(Rc::new(RefCell::new(src[s0 as usize..e as usize].to_vec())))
        }
        "List.reverse" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.reverse")?;
            let mut out = xs.borrow().clone();
            out.reverse();
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.remove_at" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.remove_at")?;
            let i = b2i(a, 1)?;
            let mut out = xs.borrow().clone();
            let len = out.len() as i64;
            let at = if i < 0 { len + i } else { i };
            if at < 0 || at >= len {
                return Err(b2err(format!("List.remove_at 越界：{i}（长度 {len}）")));
            }
            out.remove(at as usize);
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.insert" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.insert")?;
            let i = b2i(a, 1)?;
            let mut out = xs.borrow().clone();
            let len = out.len() as i64;
            let at = if i < 0 { len + i + 1 } else { i };
            if at < 0 || at > len {
                return Err(b2err(format!("List.insert 越界：{i}（长度 {len}）")));
            }
            out.insert(at as usize, a.get(2).cloned().unwrap_or(V::Null));
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.index_of" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.index_of")?;
            let needle = a.get(1).cloned().unwrap_or(V::Null);
            let idx = xs.borrow().iter().position(|x| *x == needle);
            V::Int(idx.map(|i| i as i64).unwrap_or(-1))
        }
        "List.contains" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.contains")?;
            let needle = a.get(1).cloned().unwrap_or(V::Null);
            let hit = xs.borrow().contains(&needle);
            V::Bool(hit)
        }
        "List.len" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.len")?;
            let n = xs.borrow().len() as i64;
            V::Int(n)
        }
        "List.sum" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.sum")?;
            let src = xs.borrow();
            let any_float = src.iter().any(|x| matches!(x, V::Float(_)));
            if any_float {
                V::Float(src.iter().map(|x| b2num(x).unwrap_or(0.0)).sum())
            } else {
                let mut total: i64 = 0;
                for x in src.iter() {
                    total = total.wrapping_add(as_int(x)?);
                }
                V::Int(total)
            }
        }
        "List.min" | "List.max" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.min/max")?;
            let src = xs.borrow();
            let mut best: Option<V> = None;
            for x in src.iter() {
                best = Some(match best {
                    None => x.clone(),
                    Some(b) => {
                        if (name == "List.min" && b2lt(x, &b)) || (name == "List.max" && b2lt(&b, x)) {
                            x.clone()
                        } else {
                            b
                        }
                    }
                });
            }
            best.unwrap_or(V::Null)
        }
        "List.unique" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.unique")?;
            let mut out: Vec<V> = Vec::new();
            for x in xs.borrow().iter() {
                if !out.iter().any(|y| y == x) {
                    out.push(x.clone());
                }
            }
            V::List(Rc::new(RefCell::new(out)))
        }
        "List.join" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "List.join")?;
            let sep = b2s(a, 1);
            let parts: Vec<String> = xs.borrow().iter().map(|v| v.to_string()).collect();
            V::Str(Rc::new(parts.join(&sep)))
        }
        "List.range" => {
            let (lo, hi, step) = if a.len() >= 2 {
                // 步长缺省是 1：不能直接写 b2i(a, 2)，它缺参时给 0，会被当成非法步长
                let st = b2i_opt(a, 2, 1)?;
                (b2i(a, 0)?, b2i(a, 1)?, st)
            } else {
                (0, b2i(a, 0)?, 1)
            };
            if step == 0 {
                return Err(b2err("List.range 的步长不能是 0"));
            }
            let mut out = Vec::new();
            let mut x = lo;
            if step > 0 {
                while x < hi {
                    out.push(x);
                    x += step;
                }
            } else {
                while x > hi {
                    out.push(x);
                    x += step;
                }
            }
            b2ints(out)
        }
        // ─────────────────────────────── Map
        "Map.new" => V::Dict(Rc::new(RefCell::new(Vec::new()))),
        "Map.contains" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.contains")?;
            let k = a.get(1).cloned().unwrap_or(V::Null);
            let hit = m.borrow().iter().any(|(kk, _)| *kk == k);
            V::Bool(hit)
        }
        "Map.values" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.values")?;
            let vs: Vec<V> = m.borrow().iter().map(|(_, v)| v.clone()).collect();
            V::List(Rc::new(RefCell::new(vs)))
        }
        "Map.entries" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.entries")?;
            let rows: Vec<V> = m
                .borrow()
                .iter()
                .map(|(k, v)| {
                    V::List(Rc::new(RefCell::new(vec![k.clone(), v.clone()])))
                })
                .collect();
            V::List(Rc::new(RefCell::new(rows)))
        }
        "Map.clear" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.clear")?;
            m.borrow_mut().clear();
            V::Null
        }
        "Map.len" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.len")?;
            let n = m.borrow().len() as i64;
            V::Int(n)
        }
        "Map.get_or" => {
            let m = b2dict(&a.first().cloned().unwrap_or(V::Null), "Map.get_or")?;
            let k = a.get(1).cloned().unwrap_or(V::Null);
            let found = m
                .borrow()
                .iter()
                .find(|(kk, _)| *kk == k)
                .map(|(_, v)| v.clone());
            found.unwrap_or_else(|| a.get(2).cloned().unwrap_or(V::Null))
        }
        // ─────────────────────────────── Set（用 list 承载，保持可比较、可序列化）
        "Set.of" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.of")?;
            let mut out: Vec<V> = Vec::new();
            for x in xs.borrow().iter() {
                if !out.iter().any(|y| y == x) {
                    out.push(x.clone());
                }
            }
            V::List(Rc::new(RefCell::new(out)))
        }
        "Set.add" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.add")?;
            let mut out = xs.borrow().clone();
            let x = a.get(1).cloned().unwrap_or(V::Null);
            if !out.contains(&x) {
                out.push(x);
            }
            V::List(Rc::new(RefCell::new(out)))
        }
        "Set.remove" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.remove")?;
            let x = a.get(1).cloned().unwrap_or(V::Null);
            let out: Vec<V> = xs.borrow().iter().filter(|y| **y != x).cloned().collect();
            V::List(Rc::new(RefCell::new(out)))
        }
        "Set.contains" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.contains")?;
            let x = a.get(1).cloned().unwrap_or(V::Null);
            let hit = xs.borrow().contains(&x);
            V::Bool(hit)
        }
        "Set.len" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.len")?;
            let n = xs.borrow().len() as i64;
            V::Int(n)
        }
        "Set.intersect" => {
            let x = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.intersect")?;
            let y = b2list(&a.get(1).cloned().unwrap_or(V::Null), "Set.intersect")?;
            let out: Vec<V> = x
                .borrow()
                .iter()
                .filter(|e| y.borrow().iter().any(|o| o == *e))
                .cloned()
                .collect();
            V::List(Rc::new(RefCell::new(out)))
        }
        "Set.difference" => {
            let x = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.difference")?;
            let y = b2list(&a.get(1).cloned().unwrap_or(V::Null), "Set.difference")?;
            let out: Vec<V> = x
                .borrow()
                .iter()
                .filter(|e| !y.borrow().iter().any(|o| o == *e))
                .cloned()
                .collect();
            V::List(Rc::new(RefCell::new(out)))
        }
        "Set.is_subset" => {
            let x = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.is_subset")?;
            let y = b2list(&a.get(1).cloned().unwrap_or(V::Null), "Set.is_subset")?;
            let ok = x
                .borrow()
                .iter()
                .all(|e| y.borrow().iter().any(|o| o == e));
            V::Bool(ok)
        }
        "Set.to_list" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Set.to_list")?;
            let out = xs.borrow().clone();
            V::List(Rc::new(RefCell::new(out)))
        }
        // ─────────────────────────────── Fs
        "Fs.exists" => {
            let p = b2s(a, 0);
            V::Bool(std::path::Path::new(&p).exists())
        }
        "Fs.is_file" => {
            let p = b2s(a, 0);
            V::Bool(std::path::Path::new(&p).is_file())
        }
        "Fs.is_dir" => {
            let p = b2s(a, 0);
            V::Bool(std::path::Path::new(&p).is_dir())
        }
        "Fs.mkdir" => {
            let p = b2s(a, 0);
            if let Err(e) = std::fs::create_dir(&p) {
                return Err(io_trap(&p, e));
            }
            V::Null
        }
        "Fs.mkdir_all" => {
            let p = b2s(a, 0);
            if let Err(e) = std::fs::create_dir_all(&p) {
                return Err(io_trap(&p, e));
            }
            V::Null
        }
        "Fs.remove" | "Io.delete" => {
            let p = b2s(a, 0);
            if let Err(e) = std::fs::remove_file(&p) {
                return Err(io_trap(&p, e));
            }
            V::Null
        }
        "Fs.remove_dir_all" => {
            let p = b2s(a, 0);
            if let Err(e) = std::fs::remove_dir_all(&p) {
                return Err(io_trap(&p, e));
            }
            V::Null
        }
        "Fs.copy" => {
            let dst = b2s(a, 1);
            let src = b2s(a, 0);
            if let Err(e) = std::fs::copy(&src, &dst) {
                return Err(io_trap(&src, e));
            }
            V::Null
        }
        "Fs.rename" => {
            let dst = b2s(a, 1);
            let src = b2s(a, 0);
            if let Err(e) = std::fs::rename(&src, &dst) {
                return Err(io_trap(&src, e));
            }
            V::Null
        }
        "Fs.size" | "Io.size" => {
            let p = b2s(a, 0);
            match std::fs::metadata(&p) {
                Ok(md) => V::Int(md.len() as i64),
                Err(e) => return Err(io_trap(&p, e)),
            }
        }
        "Fs.modified" => {
            let p = b2s(a, 0);
            match std::fs::metadata(&p).and_then(|md| md.modified()) {
                Ok(t) => {
                    let ms = t
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis() as i64)
                        .unwrap_or(0);
                    V::Int(ms)
                }
                Err(e) => return Err(io_trap(&p, e)),
            }
        }
        "Fs.temp_dir" => V::Str(Rc::new(
            std::env::temp_dir().to_string_lossy().to_string(),
        )),
        "Fs.cwd" => match std::env::current_dir() {
            Ok(p) => V::Str(Rc::new(p.to_string_lossy().to_string())),
            Err(e) => return Err(io_trap(".", e)),
        },
        // ─────────────────────────────── Path
        "Path.dirname" => {
            let raw = b2s(a, 0);
            let p = std::path::Path::new(&raw);
            V::Str(Rc::new(
                p.parent()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ))
        }
        "Path.basename" => {
            let raw = b2s(a, 0);
            let p = std::path::Path::new(&raw);
            V::Str(Rc::new(
                p.file_name()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ))
        }
        "Path.ext" => {
            let raw = b2s(a, 0);
            let p = std::path::Path::new(&raw);
            V::Str(Rc::new(
                p.extension()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ))
        }
        "Path.stem" => {
            let raw = b2s(a, 0);
            let p = std::path::Path::new(&raw);
            V::Str(Rc::new(
                p.file_stem()
                    .map(|x| x.to_string_lossy().to_string())
                    .unwrap_or_default(),
            ))
        }
        "Path.is_abs" => {
            let raw = b2s(a, 0);
            V::Bool(std::path::Path::new(&raw).is_absolute())
        }
        "Path.absolute" => {
            let raw = b2s(a, 0);
            let p = std::path::Path::new(&raw);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                let cwd = std::env::current_dir().unwrap_or_default();
                cwd.join(p)
            };
            V::Str(Rc::new(normalize_path(&abs.to_string_lossy())))
        }
        "Path.with_ext" => {
            let raw = b2s(a, 0);
            let ext = b2s(a, 1);
            let mut p = std::path::PathBuf::from(&raw);
            let ext = ext.trim_start_matches('.');
            if ext.is_empty() {
                p.set_extension("");
            } else {
                p.set_extension(ext);
            }
            V::Str(Rc::new(p.to_string_lossy().to_string()))
        }
        "Path.sep" => V::Str(Rc::new(
            if cfg!(windows) { "\\" } else { "/" }.to_string(),
        )),
        // ─────────────────────────────── Io
        "Io.read_lines" => {
            let p = b2s(a, 0);
            let text = match std::fs::read(&p) {
                Ok(b) => String::from_utf8_lossy(&b).to_string(),
                Err(e) => return Err(io_trap(&p, e)),
            };
            if text.is_empty() {
                b2strs(Vec::new())
            } else {
                let mut out: Vec<String> = text
                    .split('\n')
                    .map(|x| x.strip_suffix('\r').unwrap_or(x).to_string())
                    .collect();
                if text.ends_with('\n') {
                    out.pop();
                }
                b2strs(out)
            }
        }
        "Io.write_lines" => {
            let xs = b2list(&a.get(1).cloned().unwrap_or(V::Null), "Io.write_lines")?;
            let p = b2s(a, 0);
            let parts: Vec<String> = xs.borrow().iter().map(|v| v.to_string()).collect();
            let mut body = parts.join("\n");
            if !body.is_empty() {
                body.push('\n');
            }
            if let Err(e) = std::fs::write(&p, body.as_bytes()) {
                return Err(io_trap(&p, e));
            }
            V::Null
        }
        // ─────────────────────────────── Json
        "Json.is_valid" => V::Bool(crate::bcl::json::parse(&b2s(a, 0)).is_ok()),
        "Json.pretty" => {
            let s = b2s(a, 0);
            match crate::bcl::json::parse(&s) {
                Ok(j) => V::Str(Rc::new(crate::bcl::json::pretty(&j))),
                Err(e) => return Err(b2err(format!("JSON 解析失败: {e}"))),
            }
        }
        "Json.get" => {
            let s = b2s(a, 0);
            let path = b2s(a, 1);
            let j = match crate::bcl::json::parse(&s) {
                Ok(j) => j,
                Err(e) => return Err(b2err(format!("JSON 解析失败: {e}"))),
            };
            match json_path(&j, &path) {
                Some(x) => j_to_v(x.clone()),
                None => V::Null,
            }
        }
        // ─────────────────────────────── Time
        "Time.epoch" => V::Int(crate::bcl::timefmt::now_ms() / 1000),
        "Time.from_epoch" => V::Int(b2i(a, 0)?.saturating_mul(1000)),
        "Time.add_seconds" => V::Int(b2i(a, 0)?.saturating_add(b2i(a, 1)?.saturating_mul(1000))),
        "Time.diff_seconds" => V::Int((b2i(a, 0)? - b2i(a, 1)?) / 1000),
        "Time.parts" => {
            let (y, mo, d, h, mi, s, wd) = crate::bcl::timefmt::parts(b2i(a, 0)?);
            let mut pairs = Vec::new();
            for (k, v) in [
                ("year", y),
                ("month", mo as i64),
                ("day", d as i64),
                ("hour", h),
                ("minute", mi),
                ("second", s),
                ("weekday", wd),
            ] {
                pairs.push((V::Str(Rc::new(k.to_string())), V::Int(v)));
            }
            V::Dict(Rc::new(RefCell::new(pairs)))
        }
        // ─────────────────────────────── Codec
        "Codec.hex_enc" => {
            let b = b2hash_input(&a.first().cloned().unwrap_or(V::Null));
            V::Str(Rc::new(crate::bcl::hash::hex(&b)))
        }
        "Codec.hex_dec" => {
            let s = b2s(a, 0);
            match crate::bcl::hash::unhex(s.trim()) {
                Some(b) => V::Bytes(Rc::new(b)),
                None => return Err(b2err(format!("`{s}` 不是合法十六进制"))),
            }
        }
        "Codec.url_enc" => {
            let s = b2s(a, 0);
            let mut out = String::new();
            for byte in s.as_bytes() {
                let c = *byte as char;
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                    out.push(c);
                } else {
                    out.push_str(&format!("%{byte:02X}"));
                }
            }
            V::Str(Rc::new(out))
        }
        "Codec.url_dec" => {
            let s = b2s(a, 0);
            match url_decode(&s) {
                Some(t) => V::Str(Rc::new(t)),
                None => return Err(b2err(format!("`{s}` 里有不完整的百分号转义"))),
            }
        }
        // ─────────────────────────────── Hash / Crypto
        "Hash.sha1" => {
            let b = b2hash_input(&a.first().cloned().unwrap_or(V::Null));
            V::Str(Rc::new(crate::bcl::hash::hex(&crate::bcl::hash::sha1(&b))))
        }
        "Hash.crc32" => {
            let b = b2hash_input(&a.first().cloned().unwrap_or(V::Null));
            V::Int(crate::bcl::hash::crc32(&b) as i64)
        }
        "Crypto.random_bytes" => {
            let n = b2i(a, 0)?;
            if n < 0 {
                return Err(b2err(format!("字节数不能是负数：{n}")));
            }
            V::Bytes(Rc::new(random_bytes(n as usize)))
        }
        // ─────────────────────────────── Bytes
        "Bytes.of" => V::Bytes(Rc::new(arg_bytes(&a.first().cloned().unwrap_or(V::Null))?)),
        "Bytes.to_str" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            V::Str(Rc::new(String::from_utf8_lossy(&b).to_string()))
        }
        "Bytes.len" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            V::Int(b.len() as i64)
        }
        "Bytes.get" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            let i = b2i(a, 1)?;
            let n = b.len() as i64;
            let at = if i < 0 { n + i } else { i };
            if at < 0 || at >= n {
                V::Int(-1)
            } else {
                V::Int(b[at as usize] as i64)
            }
        }
        "Bytes.slice" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            let start = b2i(a, 1)?;
            let n = b2i_opt(a, 2, -1)?;
            let len = b.len() as i64;
            let mut s0 = if start < 0 { len + start } else { start };
            if s0 < 0 {
                s0 = 0;
            }
            if s0 > len {
                s0 = len;
            }
            let mut e = if n < 0 { len } else { s0 + n };
            if e > len {
                e = len;
            }
            if e < s0 {
                e = s0;
            }
            V::Bytes(Rc::new(b[s0 as usize..e as usize].to_vec()))
        }
        "Bytes.concat" => {
            let mut x = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            x.extend(arg_bytes(&a.get(1).cloned().unwrap_or(V::Null))?);
            V::Bytes(Rc::new(x))
        }
        "Bytes.from_list" => {
            let xs = b2list(&a.first().cloned().unwrap_or(V::Null), "Bytes.from_list")?;
            let mut out = Vec::with_capacity(xs.borrow().len());
            for x in xs.borrow().iter() {
                out.push((as_int(x)? & 0xFF) as u8);
            }
            V::Bytes(Rc::new(out))
        }
        "Bytes.to_list" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            b2ints(b.iter().map(|x| *x as i64).collect())
        }
        "Bytes.hex" => {
            let b = arg_bytes(&a.first().cloned().unwrap_or(V::Null))?;
            V::Str(Rc::new(crate::bcl::hash::hex(&b)))
        }
        // ─────────────────────────────── Env / Os / Process / Cli
        "Env.set" => {
            let k = b2s(a, 0);
            let val = b2s(a, 1);
            std::env::set_var(k, val);
            V::Null
        }
        "Env.args" | "Cli.args" | "Process.args" => {
            b2strs(argv.to_vec())
        }
        "Env.cwd" => match std::env::current_dir() {
            Ok(p) => V::Str(Rc::new(p.to_string_lossy().to_string())),
            Err(_) => V::Str(Rc::new(String::new())),
        },
        "Env.home" => {
            let h = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_default();
            V::Str(Rc::new(h))
        }
        "Os.platform" => V::Str(Rc::new(
            if cfg!(windows) {
                "windows"
            } else if cfg!(target_os = "macos") {
                "macos"
            } else {
                "linux"
            }
            .to_string(),
        )),
        "Os.arch" => V::Str(Rc::new(std::env::consts::ARCH.to_string())),
        "Os.pid" => V::Int(std::process::id() as i64),
        "Os.exit" => {
            std::process::exit(b2i(a, 0).unwrap_or(0) as i32);
        }
        "Process.run" | "Process.output" => {
            let line = b2s(a, 0);
            #[cfg(windows)]
            let mut cmd = {
                let mut c = std::process::Command::new("cmd");
                c.arg("/C").arg(&line);
                c
            };
            #[cfg(not(windows))]
            let mut cmd = {
                let mut c = std::process::Command::new("sh");
                c.arg("-c").arg(&line);
                c
            };
            if name == "Process.run" {
                match cmd.status() {
                    Ok(st) => V::Int(st.code().unwrap_or(-1) as i64),
                    Err(e) => return Err(b2err(format!("起不了进程 `{line}`：{e}"))),
                }
            } else {
                match cmd.output() {
                    Ok(o) => V::Str(Rc::new(String::from_utf8_lossy(&o.stdout).to_string())),
                    Err(e) => return Err(b2err(format!("起不了进程 `{line}`：{e}"))),
                }
            }
        }
        "Cli.has_flag" => {
            let flag = b2s(a, 0);
            let want: String = if flag.starts_with('-') {
                flag.clone()
            } else {
                format!("--{flag}")
            };
            let has = argv.iter().any(|x| *x == want || x.starts_with(&format!("{want}=")));
            V::Bool(has)
        }
        "Cli.option" => {
            let flag = b2s(a, 0);
            let want: String = if flag.starts_with('-') {
                flag.clone()
            } else {
                format!("--{flag}")
            };
            let mut out = String::new();
            let mut i = 0usize;
            while i < argv.len() {
                let cur = &argv[i];
                if *cur == want {
                    if let Some(v) = argv.get(i + 1) {
                        out = v.clone();
                    }
                    break;
                }
                if let Some(rest) = cur.strip_prefix(&format!("{want}=")) {
                    out = rest.to_string();
                    break;
                }
                i += 1;
            }
            V::Str(Rc::new(out))
        }
        // ─────────────────────────────── Regex / Num / Assert
        "Regex.is_match" => {
            let pat = b2s(a, 1);
            let s = b2s(a, 0);
            match crate::bcl::regex::Regex::new(&pat) {
                Ok(re) => V::Bool(re.is_match(&s)),
                Err(e) => return Err(b2err(format!("正则写错: {e}"))),
            }
        }
        "Regex.is_valid" => V::Bool(crate::bcl::regex::Regex::new(&b2s(a, 0)).is_ok()),
        "Regex.find_all" => {
            let pat = b2s(a, 1);
            let s = b2s(a, 0);
            let re = match crate::bcl::regex::Regex::new(&pat) {
                Ok(re) => re,
                Err(e) => return Err(b2err(format!("正则写错: {e}"))),
            };
            let cs: Vec<char> = s.chars().collect();
            let mut out = Vec::new();
            let mut pos = 0usize;
            while pos <= cs.len() {
                match re.find_at(&cs, pos) {
                    Some((st, en, _)) => {
                        out.push(cs[st..en].iter().collect::<String>());
                        pos = if en > st { en } else { st + 1 };
                    }
                    None => break,
                }
            }
            b2strs(out)
        }
        "Num.parse" | "Str.to_int" => {
            let s = b2s(a, 0);
            match s.trim().parse::<i64>() {
                Ok(v) => V::Int(v),
                Err(_) => return Err(b2err(format!("`{s}` 不是整数"))),
            }
        }
        "Num.parse_float" => {
            let s = b2s(a, 0);
            match s.trim().parse::<f64>() {
                Ok(v) => V::Float(v),
                Err(_) => return Err(b2err(format!("`{s}` 不是浮点数"))),
            }
        }
        "Assert.equal" => {
            let x = a.first().cloned().unwrap_or(V::Null);
            let y = a.get(1).cloned().unwrap_or(V::Null);
            if x == y {
                V::Null
            } else {
                return Err(Trap::Throw(err(
                    "AssertError",
                    format!("断言失败：{x} 不等于 {y}"),
                )));
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(v))
}

/// `a.b[2].c` 形式的 JSON 路径。缺键/越界给 None（调用方给 null）。
fn json_path<'a>(j: &'a crate::bcl::json::J, path: &str) -> Option<&'a crate::bcl::json::J> {
    use crate::bcl::json::J;
    let mut cur = j;
    for seg in path.split('.').filter(|s| !s.is_empty()) {
        let (key, mut idxs) = match seg.find('[') {
            Some(k) => (&seg[..k], &seg[k..]),
            None => (seg, ""),
        };
        if !key.is_empty() {
            match cur {
                J::Obj(ps) => {
                    cur = &ps.iter().find(|(k, _)| k == key)?.1;
                }
                _ => return None,
            }
        }
        while let Some(rest) = idxs.strip_prefix('[') {
            let close = rest.find(']')?;
            let n: usize = rest[..close].parse().ok()?;
            match cur {
                J::Arr(items) => cur = items.get(n)?,
                _ => return None,
            }
            idxs = &rest[close + 1..];
        }
    }
    Some(cur)
}

/// percent 解码：只认 %XX，不把 `+` 当空格（那是表单编码，URL 里 `+` 是字面量）。
fn url_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while i < b.len() {
        if b[i] == b'%' {
            if i + 2 >= b.len() {
                return None;
            }
            let hi = (b[i + 1] as char).to_digit(16)?;
            let lo = (b[i + 2] as char).to_digit(16)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `Crypto.random_bytes`：没有第三方 crate，用 SplitMix64 从一个时间种子起跑。
/// 用途是"临时密钥/盐"，不是密码学级 CSPRNG——注释写清楚，别让人拿它当 KDF。
fn random_bytes(n: usize) -> Vec<u8> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static CTR: AtomicU64 = AtomicU64::new(0x9E3779B97F4A7C15);
    let mut x = crate::bcl::timefmt::now_ms() as u64
        ^ (CTR.fetch_add(0x9E3779B97F4A7C15, Ordering::Relaxed))
        ^ (std::process::id() as u64) << 32;
    let mut out = Vec::with_capacity(n);
    while out.len() < n {
        x = x.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^= z >> 31;
        for k in 0..8 {
            if out.len() < n {
                out.push((z >> (k * 8)) as u8);
            }
        }
    }
    out
}
