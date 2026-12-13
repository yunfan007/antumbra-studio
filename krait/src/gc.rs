//! 内存模型（规范第 10 章）。
//!
//! 两套机制都在这里：
//! - VERDICT（10.2 / 10.2.1）：按 *簇*（分配站点）记账，判据是**按成员的试删除**——
//!   从栈与帧出发求一次强引用闭包，成员在闭包里就留着、不在就摘掉；三值裁决
//!   RECLAIM / RETAIN / ESCROW，释放按对象 id 升序，每个安全点最多析构
//!   `RING_DROP_BUDGET = 8` 个载荷。复判在指令节拍上跑（10.2.2 TRYREAP，见 `vm.rs`），
//!   不只挂在返回边界。Rc 自己释放掉的对象由 `Obj::Drop` 把 id 送进死队列，
//!   再由 `reap_dead` 从账本里摘干净——否则存活计数与成员表只涨不落。
//! - ARC-GC（10.3）：计数归零不立即释放，对象进灰队列；只在三种时机扫描
//!   （灰队列 > 4096、空闲 > 200ms、显式 `collect()`），扫描只碰灰区。
//!
//! 两套都不移动、不压缩对象（10.6），所以对象 id 与 Rc 指针在存活期内稳定。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

use crate::vm::{Obj, V};
use crate::vm::H;

/// 10.2：每个安全点最多析构的载荷数。
pub const RING_DROP_BUDGET: usize = 8;
/// 10.2.1（CORONA）：单个安全点最多检查的簇数。超出的簇留到下一次安全点，
/// 游标轮转，保证每个簇都能被轮到，而不是让排在前面的簇吃掉全部预算。
pub const CORONA_CLUSTERS_PER_PASS: usize = 32;
/// 10.3：灰队列上限。
pub const GRAY_LIMIT: usize = 4096;
/// 10.3：空闲多久触发扫描（毫秒）。
pub const IDLE_MS: u128 = 200;
/// 10.2.1（TRYREAP）：每多少条指令给托管区一次复判机会。
/// 取 4096 与 Penumbra 的 REAP_INTERVAL 同一个量级：热路径上只有一次减法，
/// 而一个几百万条指令都不返回一次的函数照样能被复判到。
pub const REAP_INTERVAL: u32 = 4096;
/// 10.2.1：上一拍把预算用光了（还有死成员没收拾）时，下一次复判的间隔。
/// 不缩短的话，几千个死成员会按"每拍 8 个"排到几十万条指令之后，账面一直是涨的。
pub const REAP_CATCHUP: u32 = 64;

thread_local! {
    /// 累计"对象真的死了多少次"（`Obj` 的 Drop 计数）。
    /// 这是 TRYREAP 的免费探针：对象被最后一个持有者放掉时必然经过 Drop，
    /// 不必扫堆就能知道"这一拍有没有新垃圾"。
    static OBJ_DEATHS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// 死掉的 id 队列（`Obj::Drop` 推入，账本在下一个安全点取走）。
    /// 有了它就不必扫堆找尸体：Drop 是必经之路，谁死了它一定知道。
    static DEAD_IDS: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 由 `Obj` 的 Drop 调用：一个对象彻底没人持有了。
pub fn obj_died(id: usize) {
    OBJ_DEATHS.with(|c| c.set(c.get() + 1));
    if id != 0 {
        DEAD_IDS.with(|q| q.borrow_mut().push(id));
    }
}

/// 至今为止的对象死亡计数。
pub fn deaths() -> u64 {
    OBJ_DEATHS.with(|c| c.get())
}

/// 取走死 id 队列（调用方负责从账本里摘掉）。
pub fn take_dead() -> Vec<usize> {
    DEAD_IDS.with(|q| std::mem::take(&mut *q.borrow_mut()))
}

/// 回收策略。模块级声明，编译期就定死，运行期不再切换。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Policy {
    Verdict,
    ArcGc,
}

/// 簇的裁决状态（10.2 的三值）。`Escrow` **不是终态**：它只表示"本轮没处理完，
/// 下一次安全点接着看"（10.2.1），因此永远不会把簇钉死在托管里。
/// 簇的裁决结果。`Escrow` 不是终态：只表示“本轮没处理完，下个安全点接着看”。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Verdict {
    /// 还没裁决过
    Live,
    Reclaim,
    Retain,
    /// 本轮推迟：预算用完或簇太大，下一次安全点重试
    Escrow,
}

/// 一个环簇：成员对象 id、外部入边计数、裁决结果、已跑析构数。
///
/// `ext_in` 归零才允许整簇回收——只要还有簇外的强引用，簇就是活的。
#[derive(Default)]
pub struct Cluster {
    pub ext_in: i64,
    pub objs: Vec<usize>,
    pub verdict: Option<Verdict>,
    pub drops: u64,
}

/// 堆里一个对象的元信息。`obj` 是弱引用：元信息表不该让对象活着。
///
/// `pinned` 表示被 `Root::pin` 钉住，`arc` 表示走引用计数，`cycle_candidate`
/// 是试删除法的输入集。
pub struct ObjMeta {
    pub kind: String,
    pub site: Option<u32>,
    pub obj: Weak<RefCell<Obj>>,
    pub pinned: bool,
    pub arc: bool,
    /// 环候选（10.3 试删除法的输入集）
    pub cycle_candidate: bool,
}

/// 回收统计。测试断言与 `kc run --gc-stats` 都读它。
///
/// 这些计数是“环真的被回收了”的唯一证据：只看程序输出区分不了
/// “回收了”和“一直攒到退出”。
#[derive(Default, Clone, Copy)]
pub struct Stats {
    pub reclaimed: u64,
    pub retained: u64,
    pub escrowed: u64,
    pub deinits: u64,
    pub collections: u64,
    pub gray_touches: u64,
    pub pins: i64,
    pub cycle_clusters: u64,
    /// 分配过的对象总数（当前实现不复用槽位，所以也是堆槽峰值）
    pub peak_objs: usize,
}

/// 堆：对象元信息表 + 簇表 + 灰队列 + 统计。
///
/// VERDICT 走“簇裁决”，ARC-GC 走“灰队列扫描环”；两条路径共用这张表，
/// 差别只在安全点上先跑哪一段。
pub struct Heap {
    pub policy: Policy,
    pub trace: bool,
    pub log: Vec<String>,
    pub objs: HashMap<usize, ObjMeta>,
    pub clusters: HashMap<u32, Cluster>,
    /// 灰队列：持强引用，计数只看还有没有别人拿着（==1 就是只剩灰队列自己）
    pub gray: VecDeque<(usize, Rc<RefCell<Obj>>)>,
    pub stats: Stats,
    next_id: usize,
    /// CORONA 游标：下一次安全点从第几个簇开始看（10.2.1）
    cursor: usize,
    /// 上一次扫描的时间，用于"空闲超过 200ms"这个时机
    pub last_collect: std::time::Instant,
}

impl Heap {
    /// 建堆。`trace` 打开时把每次裁决写进 `log`，排查“为什么这个对象没被回收”用。
    pub fn new(policy: Policy, trace: bool) -> Heap {
        Heap {
            policy,
            trace,
            log: Vec::new(),
            objs: HashMap::new(),
            clusters: HashMap::new(),
            gray: VecDeque::new(),
            stats: Stats::default(),
            next_id: 1,
            cursor: 0,
            last_collect: std::time::Instant::now(),
        }
    }

    fn note(&mut self, s: String) {
        if self.trace {
            self.log.push(s);
        }
    }

    /// 分配登记：`site` 是 new.escrow 的站点号（VERDICT 的簇），ARC 对象 site 为 None。
    pub fn alloc(&mut self, kind: &str, site: Option<u32>, obj: &Rc<RefCell<Obj>>) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        if self.objs.len() + 1 > self.stats.peak_objs {
            self.stats.peak_objs = self.objs.len() + 1;
        }
        obj.borrow().id.set(id);
        let arc = self.policy == Policy::ArcGc;
        self.objs.insert(
            id,
            ObjMeta {
                kind: kind.to_string(),
                site,
                obj: Rc::downgrade(obj),
                pinned: false,
                arc,
                cycle_candidate: false,
            },
        );
        if let Some(s) = site {
            let c = self.clusters.entry(s).or_default();
            c.objs.push(id);
            c.verdict = None;
        }
        id
    }

    /// 10.4：ARC 对象被 VERDICT 一侧引用 → 钉成根。
    pub fn pin(&mut self, id: usize) {
        if let Some(m) = self.objs.get_mut(&id) {
            m.pinned = true;
            self.stats.pins += 1;
        }
    }

    /// 解除钉住。钉住期间对象一律保留，解钉后下一轮才可能被回收。
    pub fn unpin(&mut self, id: usize) {
        if let Some(m) = self.objs.get_mut(&id) {
            if m.pinned {
                m.pinned = false;
                self.stats.pins -= 1;
            }
        }
    }

    /// 10.4：ARC 对象引用 VERDICT 对象 → 簇的 `external_in` 加一。
    pub fn ext_in(&mut self, site: u32, delta: i64) {
        let c = self.clusters.entry(site).or_default();
        c.ext_in += delta;
        if c.ext_in < 0 {
            c.ext_in = 0;
        }
        let now = c.ext_in;
        self.note(format!("[gc] site={site} external_in={now}"));
    }

    /// ARC 的写屏障：一个对象刚被覆盖/出栈时进灰队列。
    pub fn touch(&mut self, id: usize, rc: Rc<RefCell<Obj>>) {
        if self.policy != Policy::ArcGc {
            return;
        }
        if !self.objs.contains_key(&id) {
            return;
        }
        // 同一个对象只留一条灰记录：重复入队会让它自己的计数虚高，永远达不到归零
        if self.gray.iter().any(|(gid, _)| *gid == id) {
            return;
        }
        self.gray.push_back((id, rc));
        self.stats.gray_touches += 1;
        // 时机一：灰队列超过 4096
        if self.gray.len() > GRAY_LIMIT {
            self.note(format!("[gc] gray overflow {} > {}", self.gray.len(), GRAY_LIMIT));
        }
    }

    /// 时机二：空闲超过 200ms。
    pub fn idle_expired(&self) -> bool {
        self.last_collect.elapsed().as_millis() >= IDLE_MS && !self.gray.is_empty()
    }

    /// 把 `Obj::drop` 记下的死 id 从账本里摘掉，返回摘掉的条数。
    ///
    /// Rc 对象自己会把内存还掉，但账本（`objs` 与 `clusters[site].objs`）里还留着它的
    /// id——不摘就是纯记账泄漏：存活数单调增长、簇成员表越来越长、每轮复判越来越慢。
    /// 这条通道既精确又便宜：Drop 是必经之路，谁死了它一定知道。
    pub fn reap_dead(&mut self, dead: &[usize]) -> usize {
        if dead.is_empty() {
            return 0;
        }
        let mut sites: HashSet<u32> = HashSet::new();
        let mut n = 0usize;
        for id in dead {
            if let Some(meta) = self.objs.remove(id) {
                if let Some(s) = meta.site {
                    sites.insert(s);
                }
                n += 1;
            }
        }
        if sites.is_empty() {
            self.note(format!("[gc] reaped-dead n={n}"));
            return n;
        }
        let gone: HashSet<usize> = dead.iter().copied().collect();
        for s in sites {
            let mut empty = false;
            if let Some(c) = self.clusters.get_mut(&s) {
                c.objs.retain(|x| !gone.contains(x));
                empty = c.objs.is_empty();
            }
            if empty {
                self.clusters.remove(&s);
            }
        }
        self.note(format!("[gc] reaped-dead n={n}"));
        n
    }

    /// VERDICT 的裁决（10.2 / 10.2.1）。返回本次真正析构的载荷数。
    ///
    /// 判据是试删除：从栈/帧出发算一次强引用闭包 `reach`，簇里**逐个成员**看它
    /// 在不在闭包里。在就留着，不在就当场摘掉——这和"没有任何活对象指向簇内"
    /// 是同一件事，区别只是不必数入边（入边账本会滞后，持有者自己死了它也未必同步）。
    ///
    /// 按成员判而不是整簇判，是因为簇的粒度是分配站点：同一个 `new N()` 站点上
    /// 反复造环，就是一个簇里堆着几十个孤儿环。整簇判的话只要还有一个活成员，
    /// 死掉的那些就永远轮不到回收，账本随循环次数单调增长。
    ///
    /// 三条预算保证单个安全点有界：一次最多看 `CORONA_CLUSTERS_PER_PASS` 个簇
    /// （游标轮转，下轮接着看）、一次最多析构 `RING_DROP_BUDGET` 个对象、没处理完
    /// 的成员记 `Escrow`——这不是判决，只是"本轮推迟"，下一次安全点必然重试。
    ///
    /// `deinit` 由 VM 提供：它知道怎么按 kind 找到 `Kind.deinit` 并发一次调用。
    pub fn collect_verdict(&mut self, roots: &[usize], deinit: &mut dyn FnMut(V) -> bool) -> usize {
        self.stats.collections += 1;
        let mut sites: Vec<u32> = self.clusters.keys().copied().collect();
        sites.sort_unstable();
        if sites.is_empty() {
            self.cursor = 0;
            self.last_collect = std::time::Instant::now();
            return 0;
        }
        // 根可达集一次算清，本拍所有簇共用
        let reach = self.reachable(roots);
        let n = sites.len();
        let start = self.cursor % n;
        let budget = n.min(CORONA_CLUSTERS_PER_PASS);
        let mut dropped = 0usize;
        let mut visited = 0usize;
        while visited < budget {
            let site = sites[(start + visited) % n];
            visited += 1;
            // 账本说还有外部入口：保守保留。账本滞后只会漏收，不会错删。
            let ext = self.clusters.get(&site).map(|c| c.ext_in).unwrap_or(0);
            if ext > 0 {
                if let Some(c) = self.clusters.get_mut(&site) {
                    c.verdict = Some(Verdict::Retain);
                }
                self.stats.retained += 1;
                self.note(format!("[gc] site={site} external_in={ext} RETAIN"));
                continue;
            }
            let ids: Vec<usize> = match self.clusters.get(&site) {
                Some(c) if !c.objs.is_empty() => c.objs.clone(),
                _ => continue,
            };
            // 试删除：成员逐个判，死的摘掉，活的原样留着
            let (mut dead, mut alive) = (Vec::new(), 0usize);
            for id in &ids {
                if reach.contains(id) {
                    alive += 1;
                } else {
                    dead.push(*id);
                }
            }
            if dead.is_empty() {
                if let Some(c) = self.clusters.get_mut(&site) {
                    c.verdict = Some(Verdict::Retain);
                }
                self.stats.retained += 1;
                self.note(format!(
                    "[gc] site={site} external_in=0 RETAIN reachable={alive}"
                ));
                continue;
            }
            dead.sort_unstable();
            let before = dropped;
            for id in &dead {
                if dropped >= RING_DROP_BUDGET {
                    break;
                }
                // 先析构再断边：deinit 还可能读字段
                let v = self.objs.get(id).and_then(|m| m.obj.upgrade()).map(V::Obj);
                if let Some(v) = v {
                    if deinit(v) {
                        self.stats.deinits += 1;
                    }
                }
                // 断边：字段里留着的是 Rc，不清掉的话环自己吊着自己，
                // 账本记得再干净，内存也永远要不回来。
                if let Some(rc) = self.objs.get(id).and_then(|m| m.obj.upgrade()) {
                    let mut o = rc.borrow_mut();
                    o.fields.clear();
                    o.named.clear();
                }
                self.objs.remove(id);
                dropped += 1;
            }
            let took = dropped - before;
            self.stats.reclaimed += took as u64;
            // 还在账上的成员（活的 + 本轮预算没轮到的死成员）
            let remaining: Vec<usize> = ids
                .iter()
                .copied()
                .filter(|id| self.objs.contains_key(id))
                .collect();
            if remaining.is_empty() {
                // 整簇清空：连站点一起摘掉，账本不用再为它滚动
                self.clusters.remove(&site);
                self.note(format!("[gc] site={site} external_in=0 RECLAIM drops={took}"));
                continue;
            }
            let left = remaining.iter().filter(|id| !reach.contains(id)).count();
            if let Some(c) = self.clusters.get_mut(&site) {
                c.objs = remaining;
                c.drops += took as u64;
                c.verdict = Some(if left > 0 {
                    Verdict::Escrow
                } else {
                    Verdict::Retain
                });
            }
            if left > 0 {
                // 预算用完了：剩下的死成员留到下一拍，推迟不是判决
                self.stats.escrowed += 1;
                self.note(format!(
                    "[gc] site={site} external_in=0 ESCROW drops={took} left={left}"
                ));
            } else {
                // 半拆：死的那半已经收掉，活的那半留着——这条日志是按成员判的分水岭
                self.stats.retained += 1;
                self.note(format!(
                    "[gc] site={site} external_in=0 RECLAIM partial drops={took} alive={alive}"
                ));
            }
        }
        self.cursor = (start + visited) % n;
        self.last_collect = std::time::Instant::now();
        dropped
    }

    /// ARC-GC 的扫描（10.3）：只遍历灰区。
    ///
    /// `roots` 是栈帧里还持有引用的对象 id（试删除法的根集）。
    /// `full` 为真时（显式 `collect()`）额外跑一次环判定：沿候选子图做试删除法，
    /// 归零且从根不可达的整簇按 deinit 拓扑逆序释放。
    pub fn collect_arc(&mut self, roots: &[usize], deinit: &mut dyn FnMut(V) -> bool, full: bool) -> usize {
        self.stats.collections += 1;
        let mut freed = 0usize;
        let mut kept = 0usize;
        let mut batch: Vec<(usize, Rc<RefCell<Obj>>)> = Vec::new();
        while let Some(pair) = self.gray.pop_front() {
            batch.push(pair);
            if batch.len() >= RING_DROP_BUDGET * 64 {
                break;
            }
        }
        let mut keep: Vec<(usize, Rc<RefCell<Obj>>)> = Vec::new();
        for (id, rc) in batch {
            let Some(meta) = self.objs.get(&id) else { continue };
            if meta.pinned || roots.contains(&id) {
                kept += 1;
                keep.push((id, rc));
                continue;
            }
            if Rc::strong_count(&rc) == 1 {
                // 只剩灰队列这一份：计数归零，可释放
                if deinit(V::Obj(rc.clone())) {
                    self.stats.deinits += 1;
                }
                self.objs.remove(&id);
                freed += 1;
            } else {
                // 计数不为零：可能是环，记成环候选，留给下一次显式 collect()
                if let Some(m) = self.objs.get_mut(&id) {
                    m.cycle_candidate = true;
                }
                self.note(format!(
                    "[gc] arc keep id={id} rc={} kind={}",
                    Rc::strong_count(&rc),
                    rc.borrow().kind
                ));
                kept += 1;
                keep.push((id, rc));
            }
        }
        for pair in keep {
            self.gray.push_back(pair);
        }
        self.stats.reclaimed += freed as u64;
        self.stats.retained += kept as u64;
        self.note(format!(
            "[gc] arc gray-reclaimed={freed} retained={kept} collections={}",
            self.stats.collections
        ));
        self.last_collect = std::time::Instant::now();
        if full {
            freed += self.sweep_cycles(roots, deinit);
        }
        freed
    }

    /// 10.3 试删除法：沿环候选子图模拟递减，再从根集做簇可达性分析，
    /// 不可达的整簇按 deinit 拓扑逆序释放。返回释放的对象数。
    fn sweep_cycles(&mut self, roots: &[usize], deinit: &mut dyn FnMut(V) -> bool) -> usize {
        // 根集先扩到"根可达"，这些一律不参与
        let mut seeds: Vec<usize> = roots.to_vec();
        for (id, m) in self.objs.iter() {
            if m.pinned {
                seeds.push(*id);
            }
        }
        let root_reach = self.reachable(&seeds);
        let mut cands: Vec<usize> = self
            .objs
            .iter()
            .filter(|(id, m)| m.arc && m.cycle_candidate && !root_reach.contains(id))
            .map(|(id, _)| *id)
            .collect();
        if cands.is_empty() {
            return 0;
        }
        cands.sort_unstable();
        let in_cands: HashSet<usize> = cands.iter().copied().collect();

        // 试删除法不数 Rc 强引用（运行时的临时克隆会干扰），只数真实的边：
        // 来自候选集之外的边、以及来自根/被钉住对象的边，都算"有人在用"。
        let all_ids: Vec<usize> = self.objs.keys().copied().collect();
        let mut external: HashMap<usize, usize> = HashMap::new();
        for id in all_ids {
            if in_cands.contains(&id) {
                continue;
            }
            for c in self.children(id) {
                if in_cands.contains(&c) {
                    *external.entry(c).or_insert(0) += 1;
                }
            }
        }
        for r in &seeds {
            for c in self.children(*r) {
                if in_cands.contains(&c) {
                    *external.entry(c).or_insert(0) += 1;
                }
            }
        }
        // 活集 = 有活外部入口的候选 + 根直接持有的候选，再沿候选内部的边单向扩张
        // （父活则子活：父还被人拿着，它手里那个孩子自然也还活着）
        let mut alive: HashSet<usize> = HashSet::new();
        let mut queue: VecDeque<usize> = VecDeque::new();
        for id in &cands {
            if (external.get(id).copied().unwrap_or(0) > 0 || roots.contains(id))
                && alive.insert(*id) {
                    queue.push_back(*id);
                }
        }
        while let Some(cur) = queue.pop_front() {
            for c in self.children(cur) {
                if in_cands.contains(&c) && alive.insert(c) {
                    queue.push_back(c);
                }
            }
        }
        let mut dead: Vec<usize> = cands
            .iter()
            .copied()
            .filter(|id| !alive.contains(id))
            .collect();
        if dead.is_empty() {
            return 0;
        }
        // 按 deinit 拓扑逆序释放：先子后父
        dead.sort_unstable();
        let dead_set: HashSet<usize> = dead.iter().copied().collect();
        let mut order: Vec<usize> = Vec::new();
        let mut mark: HashSet<usize> = HashSet::new();
        for id in dead {
            self.post_order(id, &dead_set, &mut mark, &mut order);
        }
        let mut freed = 0usize;
        for id in order {
            if let Some(rc) = self.objs.get(&id).and_then(|m| m.obj.upgrade()) {
                if deinit(V::Obj(rc.clone())) {
                    self.stats.deinits += 1;
                }
            }
            self.objs.remove(&id);
            self.gray.retain(|(gid, _)| *gid != id);
            freed += 1;
        }
        self.stats.reclaimed += freed as u64;
        self.stats.cycle_clusters += 1;
        self.note(format!("[gc] arc cycle-cluster freed={freed}"));
        freed
    }

    fn children(&self, id: usize) -> Vec<usize> {
        let Some(rc) = self.objs.get(&id).and_then(|m| m.obj.upgrade()) else {
            return Vec::new();
        };
        let o = rc.borrow();
        let mut out = Vec::new();
        for v in o.fields.values().chain(o.named.values()) {
            if let V::Obj(c) = v {
                out.push(c.borrow().id.get());
            }
        }
        out
    }

    fn post_order(
        &self,
        id: usize,
        dead: &HashSet<usize>,
        mark: &mut HashSet<usize>,
        order: &mut Vec<usize>,
    ) {
        if !mark.insert(id) {
            return;
        }
        for c in self.children(id) {
            if dead.contains(&c) {
                self.post_order(c, dead, mark, order);
            }
        }
        order.push(id);
    }

    /// 试删除法的输入：一个值里挂着的堆对象 id 全收出来。
    ///
    /// 只看 `V::Obj` 是不够的——对象完全可以只被一个 `list` / `dict` / 闭包捕获 /
    /// 任务结果 / 通道队列拿着。这些路径漏一条，判据就会把它当成"不可达"，
    /// 于是活对象被提前拆掉，那就是 UAF。
    pub fn push_ids(v: &V, out: &mut Vec<usize>) {
        // 快路径：标量与对象直接落地，不建工作表。这一层每个返回边界都要跑，
        // 给它分配一个 Vec 就等于每次返回都多一次 malloc。
        match v {
            V::Obj(o) => {
                out.push(o.borrow().id.get());
                return;
            }
            V::List(_) | V::Dict(_) | V::Task(_) | V::Closure(..) | V::Handle(_) => {}
            _ => return,
        }
        let mut work: Vec<V> = vec![v.clone()];
        let mut guard = 0usize;
        while let Some(v) = work.pop() {
            guard += 1;
            if guard > 1_000_000 {
                // 病态嵌套：宁可漏收，也不把宿主机的内存吃穿
                break;
            }
            match v {
                V::Obj(o) => out.push(o.borrow().id.get()),
                V::List(l) => {
                    let items: Vec<V> = l.borrow().clone();
                    work.extend(items);
                }
                V::Dict(d) => {
                    let items: Vec<V> = d
                        .borrow()
                        .iter()
                        .flat_map(|(k, v)| [k.clone(), v.clone()])
                        .collect();
                    work.extend(items);
                }
                V::Task(t) => {
                    let val = t.borrow().value.clone();
                    if let Some(val) = val {
                        work.push(val);
                    }
                }
                V::Closure(_, caps) => {
                    let items: Vec<V> = caps.as_ref().clone();
                    work.extend(items);
                }
                V::Handle(h) => {
                    let chan = match &*h.borrow() {
                        H::Chan(c) => Some(c.clone()),
                        _ => None,
                    };
                    if let Some(c) = chan {
                        let items: Vec<V> = c.borrow().iter().cloned().collect();
                        work.extend(items);
                    }
                }
                _ => {}
            }
        }
    }

    /// 从根集出发沿对象字段走一遍，返回所有可达对象 id。
    /// 字段里的容器/闭包捕获由 `push_ids` 摊平——只看 `V::Obj` 会把"只被 list 拿着"
    /// 的对象判成不可达，然后拆掉它。
    pub fn reachable(&self, roots: &[usize]) -> HashSet<usize> {
        let mut seen: HashSet<usize> = HashSet::new();
        let mut stack: Vec<usize> = roots.to_vec();
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            let Some(meta) = self.objs.get(&id) else { continue };
            let Some(rc) = meta.obj.upgrade() else { continue };
            let o = rc.borrow();
            let mut next: Vec<usize> = Vec::new();
            for v in o.fields.values() {
                Self::push_ids(v, &mut next);
            }
            for v in o.named.values() {
                Self::push_ids(v, &mut next);
            }
            drop(o);
            stack.extend(next);
        }
        seen
    }

    /// 给 `--gc-stats` 用的快照。
    pub fn summary(&self) -> String {
        let mut sites: Vec<u32> = self.clusters.keys().copied().collect();
        sites.sort_unstable();
        let mut s = String::new();
        for site in sites {
            let c = &self.clusters[&site];
            s.push_str(&format!(
                "site={site} ext_in={} objs={} verdict={:?}\n",
                c.ext_in,
                c.objs.len(),
                c.verdict.unwrap_or(Verdict::Live)
            ));
        }
        s.push_str(&format!(
            "reclaimed={} retained={} escrowed={} deinits={} collections={} gray={} pins={}\n",
            self.stats.reclaimed,
            self.stats.retained,
            self.stats.escrowed,
            self.stats.deinits,
            self.stats.collections,
            self.gray.len(),
            self.stats.pins
        ));
        s.push_str(&format!(
            "堆槽 峰值 {} / 存活 {}；CORONA 推迟 {} 次",
            self.stats.peak_objs,
            self.objs.len(),
            self.stats.escrowed
        ));
        s
    }
}







