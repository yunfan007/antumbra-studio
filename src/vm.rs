//! 字节码运行器：堆、帧、解释循环，以及 guard 的展开机制。
//!
//! 设计边界（也是本版与“真后端”的差别）：
//! * 值只有四种形态：Unit / 整数（含指针、句柄数值）/ 浮点 / 堆对象引用；
//! * 聚合与字符串一律在堆上，因此“取引用”对聚合就是取同一个对象；
//! * 释放以编译期定点为主：`drop.slot` 在函数出口、`return`、赋值处释放线性值；
//!   运行期只在可能共享的聚合上做“最后持有者”可达性核对，不维护全局计数。
//! * 真正的引用计数只出现在边界：COM 的 AddRef/Release（`refs` 镜像）、Root 的
//!   `rooted`、Retained 的 `count`；内部对象由线性/单所有者规则保证唯一所有者。
//! * 对象带 dropped 标记，重复释放幂等；句柄的关闭是显式 `close.slot`，
//!   `native.close` 幂等，重复关闭不会伪装成错误。

use crate::bytecode::{BinOp, BuiltinOp, Instr, ProjInfo, TypeInfo, UnOp};
use crate::codegen::FuncCode;
use crate::native::{Native, Outcome};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Clone, Copy, Debug, PartialEq)]
/// 运行期值。句柄型对象一律是 `O(堆下标)`，栈上永远只放定长值。
pub enum Val {
    Unit,
    I(i64),
    F(f64),
    O(u32),
    /// 异步任务句柄：载荷是调度器里的任务编号。
    Task(u32),
}

/// 环核每次释放/返回边界最多推进的析构载荷数。剩余部分排队到下一安全点。
const RING_DROP_BUDGET: usize = 8;
/// 深链待释放值的单次推进预算；剩下的留到下一个释放边界。
const DEFERRED_DROP_BUDGET: usize = 256;

#[derive(Clone, Debug)]
/// 运行期故障值：`panic!` / 除零 / 越界之类没法继续执行时，
/// 沿调用栈往上传播的载荷。它不是用户能构造的类型，只在 VM 内部流转。
pub enum FaultVal {
    Seh(u32),
    Cxx(String),
    Aborted,
}

impl FaultVal {
    /// 故障的可读形式：SEH 码按 Windows 习惯写成 8 位十六进制。
    pub fn text(&self) -> String {
        match self {
            FaultVal::Seh(code) => format!("SEH 0x{code:08X}"),
            FaultVal::Cxx(msg) => format!("C++ 异常：{msg}"),
            FaultVal::Aborted => "aborted".into(),
        }
    }
}

fn fault_text(f: &FaultVal) -> String {
    f.text()
}

#[derive(Clone, Debug)]
/// 堆对象。所有需要跨语句存活的东西都在这里，`Val` 里只留索引。
///
/// 分成这么多变体而不是一个通用 map：每个变体的回收语义不同
/// （字符串可 COW、容器有元素类型、闭包捕获环境、COM 有引用计数）。
pub enum HeapObj {
    Struct {
        ty: u32,
        fields: Vec<Val>,
        dropped: bool,
        rooted: u32,
        deferred: bool,
    },
    Enum {
        ty: u32,
        tag: u32,
        fields: Vec<Val>,
        dropped: bool,
        rooted: u32,
        deferred: bool,
    },
    WStr(Vec<u16>),
    Str(String),
    Buffer {
        data: Vec<u8>,
    },
    Handle {
        native: i64,
        kind: String,
        abi: String,
        closed: bool,
        /// 持有者计数。`Clone` 出来的句柄与原件指向同一个 `native`，
        /// 只有最后一个持有者离开作用域时才真正调 CloseHandle——
        /// 否则副本一关，原件就变成悬空句柄。
        refs: u32,
    },
    Cell(Val),
    Fault(FaultVal),
    /// 真实 COM 对象：`ptr` 是 IUnknown/IDispatch vtable 指针，
    /// `refs` 是 VM 侧保留的计数镜像；AddRef/Release 仍走真实 vtable。
    ComObject {
        iid: u32,
        refs: u32,
        released: bool,
        ptr: usize,
    },
    /// Root 令牌：登记表代替外部世界持有 target。
    Root {
        target: Val,
        released: bool,
    },
    /// Pinned<T>：地址稳定的线性包装；运行器堆本来不搬，raw() 返回对象 id。
    Pinned {
        target: Val,
        released: bool,
    },
    /// 弱引用：记下目标槽位 id 与它的代数。代数不符说明槽位已经换过人，
    /// 那个值必须当"目标已死"处理，不能拿去当对象用。
    Weak {
        id: u32,
        gen: u32,
    },
    /// 内建泛型序列。运行器堆不回收内存，但 clear/drop 仍会递归释放元素。
    List {
        items: Vec<Val>,
        dropped: bool,
    },
    /// 内建泛型映射；当前实现用线性查找，键按值/文本比较。
    Dict {
        entries: Vec<(Val, Val)>,
        /// int / WStr 键的加速索引；其他键仍走线性扫描。
        index: HashMap<DictKey, usize>,
        dropped: bool,
    },
    /// `Ptr<T>` 背后的连续缓冲：VM 没有裸地址，用受管槽位数组表达
    /// “指向 T 的数组”。`add` 出来的子指针共享同一份 cells。
    PtrBuf {
        cells: Vec<Val>,
        /// 指向本缓冲的视图数（`add` 产生的子指针各算一个）。
        views: u32,
    },
    /// 指向 `PtrBuf` 的偏移视图：`Ptr<T>` 的值就是这个对象。
    PtrView {
        buf: u32,
        off: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum DictKey {
    Int(i64),
    Str(Vec<u16>),
}

/// 环核按预算析构时，先把对象的强边摘下来暂存；`deinit` 看到的是已断边的空壳。
enum DropPayload {
    Struct { ty: u32, fields: Vec<Val> },
    Enum { ty: u32, fields: Vec<Val> },
    List(Vec<Val>),
    Dict(Vec<(Val, Val)>),
}

/// 载荷里还攥着的值。根集必须包含它们（见 `root_values`），
/// 否则槽位会被字符串清扫回收，载荷执行时就会释放错对象。
fn payload_vals(p: &DropPayload, out: &mut Vec<Val>) {
    match p {
        DropPayload::Struct { fields, .. } | DropPayload::Enum { fields, .. } => {
            out.extend(fields.iter().copied())
        }
        DropPayload::List(items) => out.extend(items.iter().copied()),
        DropPayload::Dict(entries) => {
            for (k, v) in entries {
                out.push(*k);
                out.push(*v);
            }
        }
    }
}

/// VERDICT 的三值裁决；证据不足只能托管，不能猜测回收。
enum Verdict {
    Reclaim,
    Retain,
    Escrow(&'static str),
}

/// 收集堆对象的强引用目标；弱引用不进入环簇入口账本。
fn strong_refs(o: &HeapObj, out: &mut Vec<u32>) {
    match o {
        HeapObj::Struct { fields, .. } | HeapObj::Enum { fields, .. } => {
            for v in fields {
                if let Val::O(id) = v {
                    out.push(*id);
                }
            }
        }
        HeapObj::List { items, .. } => {
            for v in items {
                if let Val::O(id) = v {
                    out.push(*id);
                }
            }
        }
        HeapObj::Dict { entries, .. } => {
            for (k, v) in entries {
                if let Val::O(id) = k {
                    out.push(*id);
                }
                if let Val::O(id) = v {
                    out.push(*id);
                }
            }
        }
        HeapObj::Cell(Val::O(id)) => out.push(*id),
        HeapObj::Cell(_) => {}
        HeapObj::Root { target, .. } | HeapObj::Pinned { target, .. } => {
            if let Val::O(id) = target {
                out.push(*id);
            }
        }
        _ => {}
    }
}

/// 对象堆：对象表 + 环回收（CORONA）所需的全部簿记。
///
/// 堆只增不减地拿槽位，但空槽会被 `free_slots` 复用；对象身份用
/// “槽位下标 + 代数”表示（见 `Val`），所以槽位复用不会让旧引用误命中新对象。
pub struct Heap {
    pub objs: Vec<HeapObj>,
    /// 已回收的字符串槽位在堆里留下的空洞数（供基准报告观察）。
    pub str_freed: u64,
    /// 当前仍在堆里的字符串对象数（WStr/Str）。字符串既是值语义又是共享的，
    /// 只能靠标记清扫回收；这个计数决定何时值得做一次清扫。
    pub str_live: usize,
    /// VERDICT 托管簇的并查集：对象 id -> 父 id；`size` 做按大小合并，`cyclic` 标记簇内已出现回边。
    parent: Vec<u32>,
    size: Vec<u32>,
    cyclic: Vec<bool>,
    /// 每个簇根维护自己的成员表；合并时把小表并进大表，避免释放时扫全堆找成员。
    members: Vec<Vec<u32>>,
    /// 该对象是否可能参与强引用环：线性/唯一类型为 false，共享聚合为 true。
    cycle_capable: Vec<bool>,
    /// 回边登记：只有“刚刚出现回边”的簇根进这张候选表。
    /// 运行期不再遍历堆槽位；候选为空时所有回收路径都是零成本。
    cyclic_seeds: Vec<u32>,
    /// 惰性合并：入簇边先排队，到安全点（释放/清扫）才真正 union。
    pending_links: Vec<(u32, u32)>,
    /// 别名/逃逸前置过滤：对象还没有任何出向堆边时，入边只登记为其
    /// `deferred_in`，不进入并查集。它一旦获得出向边（被“提升”），
    /// 才把此前积累的入边一次性补成交边。纯标量叶子因此永远不进环检测。
    out_edges: Vec<u32>,
    promoted: Vec<bool>,
    deferred_in: Vec<Vec<u32>>,
    /// 删除内部边后待重建的簇种子；只在安全点重建，不逐条重算。
    split_dirty: Vec<u32>,
    /// `cycle(external, …)` 登记的外部回指对象：显式泄漏，不做孤儿清算。
    external: HashSet<u32>,
    /// VERDICT 环根站点：对象 id -> 编译期分配点行号；`u32::MAX` 表示非 escrow 分配。
    escrow_sites: Vec<u32>,
    /// 每个对象的强入边计数（只含堆边）；簇外部入口 = 成员入度和 - 簇内边数。
    in_count: Vec<u32>,
    /// 已转为托管、不再自动回收的簇根。
    escrowed_clusters: HashSet<u32>,
    /// 每个对象自己的托管标记；拆簇/换根后仍保持终态，不依赖当前并查集根。
    escrowed: Vec<bool>,
    /// 统计：被别名过滤跳过的入边、延迟到安全点的合并次数。
    pub link_skips: u64,
    pub lazy_unions: u64,
    /// 类型调试元数据：名称 + struct 字段名。只用于 `text()` 的可读展示。
    type_meta: Vec<(String, Vec<String>)>,
    /// 字符串 COW：该对象的缓冲**是否还有别的持有者**。
    /// `true` 表示栈/槽/字段里可能存在第二份引用，任何原地改写都会破坏值语义。
    /// 只在“读一位”时置位（load/dup/get.field/list.get/dict.get），分配时为 `false`。
    /// 只有 `false` 且是唯一的槽内值时，`+=` 才走原地追加。
    str_alias: Vec<bool>,
    /// 每个槽的"代数"。槽被回收后会被下一次分配复用，光看 id 分不清
    /// "我指的那个对象"和"后来住进同一格子的新对象"——弱引用必须带上代数，
    /// 复用一次代数 +1，代数对不上就当目标已死（2026-12-13 修）。
    gens: Vec<u32>,
    /// 统计：字符串拼接时发生的整串拷贝次数。
    pub str_copies: u64,
    /// 统计：字符串拼接时直接复用左侧缓冲（原地 extend）的次数。
    pub str_inplace: u64,
    /// 堆上对象数的历史峰值。用来验证“环在运行期就被回收”，而不是等进程退出。
    pub peak_objs: usize,
    /// CORONA 回收的簇数与成员数。
    pub corona_clusters: u64,
    pub corona_members: u64,
    /// TRYREAP 节拍：还有多少个指令才做下一次运行期试删。
    reap_tick: u32,
    /// TRYREAP 一共在运行期（不是返回边界）跑过几次。
    pub reap_passes: u64,
    /// 判过 RETAIN 的环簇：不是“放过”，是“下几轮再看”。
    /// 外部持有者可能下一秒就死了，但那一刻没有任何事件通知到这个簇，
    /// 只能靠重投种子把它拎回来复判。
    retry_seeds: Vec<u32>,
    /// 重投退避计数：RETAIN 之后隔几轮再看一次，避免活环每拍都全量复判。
    retry_round: u32,
    /// 已报过“托管观察中”的簇根 -> (成员数, 活外部入口数)：日志只报一次。
    corona_watch: HashMap<u32, (u32, u32)>,
    /// 槽位复用：对象确认死亡后把下标还回这里，下一次分配先取回收位。
    /// 没有这张表，长跑程序会一直往上要新槽位——对象早析构了，
    /// 地址空间却只增不减；工控程序跑几个月，这就是硬伤。
    free_slots: Vec<u32>,
    /// 每个槽位是否在回收表里，防止重复归还。
    freed: Vec<bool>,
    /// 当前存活对象数（不含已归还槽位）。
    pub live_objs: usize,
    /// 槽位复用次数。
    pub slot_reuses: u64,
}

/// 单个安全点内联裁决的簇规模上界；超过就托管给下一轮 CORONA。
/// 这是“边界代价有上界”的那条线，不是性能调参项。
const CORONA_MAX_INLINE: usize = 32;
/// 一次 CORONA 复判最多处理的托管簇数，防止冷路径把返回边界拖长。
const CORONA_CLUSTERS_PER_PASS: usize = 32;
/// TRYREAP 的运行期节拍：每执行这么多指令就试删一次。
/// 工控、服务、事件循环这类程序可以几年不返回一次，把环回收只挂在 Ret 上
/// 等于永不回收；这个常数就是“最长多久能回收一个已成垃圾的环”。
const REAP_INTERVAL: u32 = 4096;
/// RETAIN 过的环簇隔几拍再看一次。活环不该每拍都全量复判，
/// 但也不能一拍之后再也不看——那就是又一次“等进程退出”。
const REAP_RETRY_ROUNDS: u32 = 4;

/// 字符串清扫的门槛：活着的字符串对象到这个数才值得做一次全可达标记。
/// 低于它时白跑一趟标记比漏着更亏；高于它说明确实攒起来了。
const STR_SWEEP_MIN: usize = 256;

impl Heap {
    /// 新建一个空堆。容量按预估对象数给，避免一上来就扩容。
    pub fn new() -> Heap {
        Heap {
            objs: Vec::new(),
            parent: Vec::new(),
            size: Vec::new(),
            cyclic: Vec::new(),
            members: Vec::new(),
            cycle_capable: Vec::new(),
            cyclic_seeds: Vec::new(),
            pending_links: Vec::new(),
            out_edges: Vec::new(),
            promoted: Vec::new(),
            deferred_in: Vec::new(),
            split_dirty: Vec::new(),
            external: HashSet::new(),
            escrow_sites: Vec::new(),
            in_count: Vec::new(),
            escrowed_clusters: HashSet::new(),
            escrowed: Vec::new(),
            link_skips: 0,
            lazy_unions: 0,
            type_meta: Vec::new(),
            str_alias: Vec::new(),
            gens: Vec::new(),
            str_copies: 0,
            str_inplace: 0,
            peak_objs: 0,
            corona_clusters: 0,
            corona_members: 0,
            reap_tick: REAP_INTERVAL,
            reap_passes: 0,
            retry_seeds: Vec::new(),
            retry_round: 0,
            corona_watch: HashMap::new(),
            free_slots: Vec::new(),
            freed: Vec::new(),
            live_objs: 0,
            slot_reuses: 0,
            str_freed: 0,
            str_live: 0,
        }
    }

    /// 归还一个槽位。只在对象已经确认死亡后调用；重复归还被吞掉。
    pub fn free_slot(&mut self, id: u32) {
        let i = id as usize;
        if i >= self.objs.len() || self.freed[i] || !self.slot_dead(i) {
            return;
        }
        self.freed[i] = true;
        self.live_objs = self.live_objs.saturating_sub(1);
        // 先从原簇的成员表里摘掉：槽位马上会被新对象占用，留着旧成员关系
        // 会让重建把新对象算进一个它从没属于过的簇。
        let r = self.cluster_root(id);
        if let Some(v) = self.members.get_mut(r as usize) {
            if let Some(pos) = v.iter().position(|m| *m == id) {
                v.swap_remove(pos);
            }
            let n = v.len() as u32;
            if let Some(s) = self.size.get_mut(r as usize) {
                *s = n.max(1);
            }
        }
        if let Some(p) = self.parent.get_mut(i) {
            *p = id;
        }
        // 把这个号从所有“按 id 记账”的集合里摘干净：它马上会被新对象占用，
        // 留着旧记录等于给新对象背上一份不属于它的候选/托管身份。
        self.cyclic_seeds.retain(|x| *x != id);
        self.retry_seeds.retain(|x| *x != id);
        self.split_dirty.retain(|x| *x != id);
        self.escrowed_clusters.remove(&id);
        self.corona_watch.remove(&id);
        self.external.remove(&id);
        self.free_slots.push(id);
    }

    fn slot_dead(&self, i: usize) -> bool {
        matches!(
            self.objs.get(i),
            Some(HeapObj::Struct { dropped: true, .. })
                | Some(HeapObj::Enum { dropped: true, .. })
                | Some(HeapObj::List { dropped: true, .. })
                | Some(HeapObj::Dict { dropped: true, .. })
                | Some(HeapObj::ComObject { released: true, .. })
                | Some(HeapObj::Root { released: true, .. })
                | Some(HeapObj::Pinned { released: true, .. })
                | Some(HeapObj::Handle { closed: true, .. })
        )
    }

    /// 环回收监视：判断一个簇是否需要进 CORONA 队列。
    pub fn corona_watch_contains(&self, root: u32) -> bool {
        self.corona_watch.contains_key(&root)
    }

    /// 环回收监视（按簇根）：`corona_watch` 的簇级版本。
    pub fn corona_watch_insert(&mut self, root: u32, members: u32, live_in: u32) {
        self.corona_watch.insert(root, (members, live_in));
    }

    /// 判过 RETAIN 的簇重新排队；同一簇只排一次。
    pub fn requeue_seed(&mut self, root: u32) {
        if !self.retry_seeds.contains(&root) {
            self.retry_seeds.push(root);
        }
    }

    /// 把退避到期的重投种子并进候选表；没到期就空手而归。
    fn take_retry_seeds(&mut self) -> Vec<u32> {
        if self.retry_seeds.is_empty() {
            return Vec::new();
        }
        self.retry_round += 1;
        if self.retry_round < REAP_RETRY_ROUNDS {
            return Vec::new();
        }
        self.retry_round = 0;
        std::mem::take(&mut self.retry_seeds)
    }

    /// TRYREAP 的节拍器：空闲时零成本（只看一个常数），有候选才计数。
    /// 名字沿用“试删”而不是 CLA-SCC：算法本身是试删除，
    /// 但这里只在托管区里跑、只在运行期按指令节拍跑、且有明确预算。
    pub fn reap_due(&mut self) -> bool {
        // 待合并的入簇边、待重建的簇也算“有活要干”：只看 seeds 会漏掉
        // “回边还没 flush 成候选”的那一小段时间，节拍器就永远醒不过来。
        if self.escrowed_clusters.is_empty()
            && self.cyclic_seeds.is_empty()
            && self.pending_links.is_empty()
            && self.split_dirty.is_empty()
            && self.retry_seeds.is_empty()
        {
            self.reap_tick = REAP_INTERVAL;
            return false;
        }
        if self.reap_tick > 0 {
            self.reap_tick -= 1;
            return false;
        }
        self.reap_tick = REAP_INTERVAL;
        self.reap_passes += 1;
        true
    }

    /// 装类型表：把字节码里的 `TypeInfo` 转成堆认识的形式（字段名、是否可成环）。
    pub fn install_types(&mut self, types: &[TypeInfo]) {
        self.type_meta = types
            .iter()
            .map(|t| (t.name.clone(), t.field_names.clone()))
            .collect();
    }

    /// 分配一个对象，返回槽位下标。回收站里有空槽就复用，没有才追加。
    /// 读某个槽位当前的代数；槽位不存在时回 0（与"从未分配"一致，
    /// 这样 `u32::MAX` 之类的哨兵值不会误判成"代数相符"）。
    pub fn gen_of(&self, id: u32) -> u32 {
        self.gens.get(id as usize).copied().unwrap_or(0)
    }

    pub fn alloc(&mut self, o: HeapObj) -> u32 {
        let is_str = matches!(o, HeapObj::WStr(_) | HeapObj::Str(_));
        if let Some(id) = self.free_slots.pop() {
            let i = id as usize;
            self.objs[i] = o;
            self.freed[i] = false;
            // 槽位里的一切残留都要归零：并查集、簇成员、入边账、托管标记……
            self.parent[i] = id;
            self.size[i] = 1;
            self.cyclic[i] = false;
            self.members[i] = vec![id];
            self.cycle_capable[i] = false;
            self.out_edges[i] = 0;
            self.promoted[i] = false;
            self.deferred_in[i] = Vec::new();
            self.escrow_sites[i] = u32::MAX;
            self.in_count[i] = 0;
            self.escrowed[i] = false;
            self.str_alias[i] = false;
            // 复用槽位：代数 +1，让所有指向"上一任住户"的弱引用自动作废。
            self.gens[i] = self.gens[i].wrapping_add(1);
            self.live_objs += 1;
            self.slot_reuses += 1;
            if is_str {
                self.str_live += 1;
            }
            return id;
        }
        let id = self.objs.len() as u32;
        self.objs.push(o);
        self.parent.push(id);
        self.size.push(1);
        self.cyclic.push(false);
        self.members.push(vec![id]);
        self.cycle_capable.push(false);
        self.out_edges.push(0);
        self.promoted.push(false);
        self.deferred_in.push(Vec::new());
        self.escrow_sites.push(u32::MAX);
        self.in_count.push(0);
        self.escrowed.push(false);
        self.str_alias.push(false);
        self.gens.push(0);
        self.freed.push(false);
        self.live_objs += 1;
        if is_str {
            self.str_live += 1;
        }
        if self.objs.len() > self.peak_objs {
            self.peak_objs = self.objs.len();
        }
        id
    }

    /// 标记“这个字符串对象已经不止栈顶一份引用”，此后不许原地改写。
    /// 字符串对象（`WStr`/`Str`）是按值语义共享的不可变堆对象：没有唯一所有者，
    /// 覆盖槽位时不会被 drop，也没有引用计数。因此不专门清扫就必然漏——
    /// 实测在循环里调 100 次 `Concat` 会留下 301 个堆槽，长跑程序无界增长。
    ///
    /// 这里做一次标记清扫：从 roots（帧槽位、操作数栈、任务载荷）出发求强引用闭包，
    /// 闭包之外、且不在 `keep`（常量池缓存）里的字符串归还 free-list。
    /// 字符串是叶子、不可变，所以不需要写屏障，也不会产生悬挂引用；
    /// 唯一要求是 roots 必须覆盖所有活引用位置——漏一个根就会提前释放。
    pub fn sweep_strings(&mut self, roots: &[u32], keep: &HashSet<u32>) -> usize {
        let n = self.objs.len();
        let mut live = vec![false; n];
        let mut work: Vec<u32> = Vec::new();
        for r in roots {
            if (*r as usize) < n && !self.freed[*r as usize] {
                work.push(*r);
            }
        }
        while let Some(id) = work.pop() {
            let i = id as usize;
            if i >= n || live[i] || self.freed[i] {
                continue;
            }
            live[i] = true;
            let push = |v: &Val, work: &mut Vec<u32>| {
                if let Val::O(x) = v {
                    work.push(*x);
                }
            };
            match &self.objs[i] {
                HeapObj::Struct { fields, dropped, .. } | HeapObj::Enum { fields, dropped, .. } => {
                    if !*dropped {
                        for f in fields {
                            push(f, &mut work);
                        }
                    }
                }
                HeapObj::List { items, dropped } => {
                    if !*dropped {
                        for v in items {
                            push(v, &mut work);
                        }
                    }
                }
                HeapObj::Dict {
                    entries, dropped, ..
                } => {
                    if !*dropped {
                        for (k, v) in entries {
                            push(k, &mut work);
                            push(v, &mut work);
                        }
                    }
                }
                HeapObj::Cell(inner) => push(inner, &mut work),
                HeapObj::Root { target, released } | HeapObj::Pinned { target, released }
                    if !*released => {
                        push(target, &mut work);
                    }
                _ => {}
            }
        }
        let mut freed = 0;
        // 先算出可回收的槽位，再逐个改状态：过滤阶段只读 self，修改阶段只写 self。
        let victims: Vec<usize> = (0..n)
            .filter(|&i| !live[i] && !self.freed[i] && !keep.contains(&(i as u32)))
            .filter(|&i| matches!(self.objs[i], HeapObj::WStr(_) | HeapObj::Str(_)))
            .collect();
        for i in victims {
            self.objs[i] = HeapObj::Cell(Val::Unit);
            self.freed[i] = true;
            self.str_alias[i] = false;
            self.live_objs = self.live_objs.saturating_sub(1);
            self.str_live = self.str_live.saturating_sub(1);
            self.str_freed += 1;
            self.free_slots.push(i as u32);
            freed += 1;
        }
        if freed > 0 {
            self.peak_objs = self.peak_objs.max(self.objs.len());
        }
        freed
    }

    /// 只对 WStr/Str 生效；其他对象无缓冲可共享，标记是空操作。
    pub fn mark_str_alias(&mut self, v: Val) {
        if let Val::O(id) = v {
            if matches!(
                self.objs.get(id as usize),
                Some(HeapObj::WStr(_)) | Some(HeapObj::Str(_))
            ) {
                if let Some(f) = self.str_alias.get_mut(id as usize) {
                    *f = true;
                }
            }
        }
    }

    /// 是否独占：没有第二份引用。
    fn str_sole_owner(&self, v: Val) -> Option<u32> {
        let Val::O(id) = v else { return None };
        let is_str = matches!(
            self.objs.get(id as usize),
            Some(HeapObj::WStr(_)) | Some(HeapObj::Str(_))
        );
        if !is_str {
            return None;
        }
        if self.str_alias.get(id as usize).copied().unwrap_or(true) {
            None
        } else {
            Some(id)
        }
    }

    /// 编译期 `CYCLE` 类型在分配点登记环根站点；运行期不推断“这里可能成环”。
    pub fn open_escrow(&mut self, id: u32, site: u32) {
        if let Some(s) = self.escrow_sites.get_mut(id as usize) {
            *s = site;
        }
        if let Some(c) = self.cycle_capable.get_mut(id as usize) {
            *c = true;
        }
    }

    /// 登记一个“托管点”（escrow）：把值暂存到堆外，等这一帧结束再决定放还是还。
    ///
    /// 托管点存在的意义是让“返回值已经算出来、但局部变量还没析构完”这段
    /// 中间状态不会把对象提前回收。
    pub fn escrow_site(&self, id: u32) -> Option<u32> {
        self.escrow_sites
            .get(id as usize)
            .copied()
            .filter(|s| *s != u32::MAX)
    }

    /// 只读查根，不做路径压缩：`has_live_ref` 是只读遍历，压缩会引入可变借用。
    /// 合并按大小进行，树高保持在 O(log n)。
    pub fn cluster_root(&self, id: u32) -> u32 {
        let mut x = id;
        loop {
            match self.parent.get(x as usize) {
                Some(p) if *p != x => x = *p,
                _ => return x,
            }
        }
    }

    /// 入簇边只入队，不在热路径合并。目标对象若还没有任何出向堆边，
    /// 它不可能位于环上，先把入边挂到 `deferred_in`，等它“提升”时补交。
    pub fn cluster_link(&mut self, a: u32, b: u32) {
        if (a as usize) >= self.objs.len() || (b as usize) >= self.objs.len() {
            return;
        }
        if let Some(n) = self.in_count.get_mut(b as usize) {
            *n = n.saturating_add(1);
        }
        if let Some(n) = self.out_edges.get_mut(a as usize) {
            *n = n.saturating_add(1);
        }
        if !self.promoted.get(a as usize).copied().unwrap_or(false) {
            if let Some(p) = self.promoted.get_mut(a as usize) {
                *p = true;
            }
            let deferred = std::mem::take(&mut self.deferred_in[a as usize]);
            for parent in deferred {
                self.pending_links.push((parent, a));
            }
        }
        if !self.promoted.get(b as usize).copied().unwrap_or(false) {
            self.deferred_in[b as usize].push(a);
            self.link_skips += 1;
            return;
        }
        self.pending_links.push((a, b));
    }

    /// 删除一条内部边：只把所属簇记为待重建，真正拆簇推迟到安全点。
    /// 同时撤掉尚未合并的入边（排队边或挂起入边），避免删边后又被惰性补交回来。
    pub fn note_edge_removed(&mut self, a: u32, b: u32) {
        if (b as usize) < self.in_count.len() {
            self.in_count[b as usize] = self.in_count[b as usize].saturating_sub(1);
        }
        if (a as usize) < self.out_edges.len() {
            self.out_edges[a as usize] = self.out_edges[a as usize].saturating_sub(1);
        }
        if let Some(pos) = self
            .pending_links
            .iter()
            .position(|(x, y)| *x == a && *y == b)
        {
            self.pending_links.swap_remove(pos);
        } else if (b as usize) < self.promoted.len()
            && !self.promoted[b as usize]
        {
            if let Some(pos) = self.deferred_in[b as usize].iter().position(|x| *x == a) {
                self.deferred_in[b as usize].swap_remove(pos);
            }
        }
        self.mark_split(a);
    }

    /// 对象逻辑死亡也等价于删除它的全部出边。
    pub fn mark_split(&mut self, id: u32) {
        if (id as usize) < self.objs.len() && !self.split_dirty.contains(&id) {
            self.split_dirty.push(id);
        }
    }

    /// 把对象标记为“外部持有”：外部（宿主、COM、DLL）有指针指向它，
    /// 环回收不能擅自把它当垃圾。
    pub fn mark_external(&mut self, id: u32) {
        self.external.insert(id);
    }

    /// 对象是否被外部持有。
    pub fn is_external(&self, id: u32) -> bool {
        self.external.contains(&id)
    }

    /// 把簇根转为托管；返回 false 表示此前已托管，避免重复日志。
    pub fn escrow_cluster(&mut self, root: u32) -> bool {
        let inserted = self.escrowed_clusters.insert(root);
        let members = self.members.get(root as usize).cloned().unwrap_or_default();
        for m in members {
            if let Some(e) = self.escrowed.get_mut(m as usize) {
                *e = true;
            }
        }
        inserted
    }

    /// 对象本身是否已托管。托管不是终态：每个安全点由 CORONA 复判一次，
    /// 证据回到零就整簇回收，仍在就解除托管交回普通裁决。
    pub fn cluster_is_escrowed(&self, id: u32) -> bool {
        self.escrowed.get(id as usize).copied().unwrap_or(false)
    }

    /// 托管簇根快照，按 id 升序：复判顺序稳定，日志可复现。
    pub fn escrowed_roots(&self) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .escrowed_clusters
            .iter()
            .copied()
            .filter(|r| (*r as usize) < self.objs.len())
            .collect();
        v.sort_unstable();
        v
    }

    /// 解除托管：簇根与成员一起复位，交回普通裁决。返回是否有实际变化。
    pub fn clear_escrow(&mut self, root: u32, members: &[u32]) -> bool {
        let mut hit = self.escrowed_clusters.remove(&root);
        self.corona_watch.remove(&root);
        for id in members.iter().copied().chain(std::iter::once(root)) {
            if let Some(e) = self.escrowed.get_mut(id as usize) {
                if *e {
                    *e = false;
                    hit = true;
                }
            }
        }
        hit
    }

    /// 试删除：把一个成员单独从托管里摘出来（同簇其他成员还活着时用）。
    /// 摘掉之后它就和普通垃圾一样等着被拆，不再受簇根的保护。
    pub fn clear_escrow_member(&mut self, id: u32) {
        if let Some(e) = self.escrowed.get_mut(id as usize) {
            *e = false;
        }
        self.corona_watch.remove(&id);
    }

    /// 簇外部强入口数：成员入度和减去成员之间的内部边数。
    /// 复杂度是 O(|C| + 簇内边)，不扫全堆。
    ///
    /// 只当**调试线索**用（`PNB_GC_DEBUG` 时打进日志）：这本增量账看不到栈与帧，
    /// 持有者死掉时也未必同步，裁决一律走 `has_live_ref_any` 的可达闭包。
    pub fn cluster_external_in(&self, members: &[u32]) -> u32 {
        let set: HashSet<u32> = members.iter().copied().collect();
        let total: u32 = members
            .iter()
            .map(|m| self.in_count.get(*m as usize).copied().unwrap_or(0))
            .sum();
        let mut internal = 0u32;
        for m in members {
            if let Some(o) = self.objs.get(*m as usize) {
                let mut refs = Vec::new();
                strong_refs(o, &mut refs);
                internal += refs
                    .iter()
                    .filter(|t| set.contains(t))
                    .count() as u32;
            }
        }
        total.saturating_sub(internal)
    }

    /// 安全点：先合并排队的边，再按实际强边重建被删除边影响的连通块。
    pub fn flush(&mut self) {
        let pending = std::mem::take(&mut self.pending_links);
        for (a, b) in pending {
            // 排队期间端点可能已经被收走：槽位已归还就不能再并簇，
            // 否则新对象会被算进一个它从没属于过的簇。
            if self.freed.get(a as usize).copied().unwrap_or(true)
                || self.freed.get(b as usize).copied().unwrap_or(true)
            {
                continue;
            }
            self.union_now(a, b);
            self.lazy_unions += 1;
        }
        if self.split_dirty.is_empty() {
            return;
        }
        let seeds = std::mem::take(&mut self.split_dirty);
        let mut roots: Vec<u32> = Vec::new();
        for s in seeds {
            if (s as usize) >= self.objs.len() {
                continue;
            }
            let r = self.cluster_root(s);
            if !roots.contains(&r) {
                roots.push(r);
            }
        }
        for r in roots {
            let members = self.members.get(r as usize).cloned().unwrap_or_default();
            self.rebuild_members(&members);
        }
    }

    fn union_now(&mut self, a: u32, b: u32) {
        let ra = self.cluster_root(a);
        let rb = self.cluster_root(b);
        if ra == rb {
            if let Some(c) = self.cyclic.get_mut(ra as usize) {
                *c = true;
            }
            self.mark_cyclic_seed(ra);
            return;
        }
        let (mut big, mut small) = (ra, rb);
        if self.size.get(big as usize).copied().unwrap_or(0)
            < self.size.get(small as usize).copied().unwrap_or(0)
        {
            std::mem::swap(&mut big, &mut small);
        }
        if let Some(p) = self.parent.get_mut(small as usize) {
            *p = big;
        }
        let add = self.size.get(small as usize).copied().unwrap_or(1);
        if let Some(s) = self.size.get_mut(big as usize) {
            *s += add;
        }
        let cyc = self.cyclic.get(small as usize).copied().unwrap_or(false);
        if let Some(c) = self.cyclic.get_mut(big as usize) {
            *c |= cyc;
            if *c {
                self.mark_cyclic_seed(big);
            }
        }
        let small_members = std::mem::take(&mut self.members[small as usize]);
        self.members[big as usize].extend(small_members);
    }

    /// 只重建给定成员集合的连通块。删除一条边最多影响一个簇，
    /// 因此这里的工作量与该簇规模相关，而不是全堆。
    fn rebuild_members(&mut self, members: &[u32]) {
        if members.len() < 2 {
            return;
        }
        let member_set: HashSet<u32> = members.iter().copied().collect();
        let mut live: Vec<u32> = Vec::new();
        let mut adj: HashMap<u32, Vec<u32>> = HashMap::new();
        for &m in members {
            let dead = matches!(
                self.objs.get(m as usize),
                Some(HeapObj::Struct { dropped: true, .. })
                    | Some(HeapObj::Enum { dropped: true, .. })
                    | Some(HeapObj::List { dropped: true, .. })
                    | Some(HeapObj::Dict { dropped: true, .. })
            );
            if dead {
                continue;
            }
            live.push(m);
            let kids: Vec<u32> = self
                .children_of(m)
                .into_iter()
                .filter(|c| member_set.contains(c))
                .collect();
            adj.insert(m, kids);
        }

        let mut undirected: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&m, kids) in &adj {
            for &c in kids {
                undirected.entry(m).or_default().push(c);
                undirected.entry(c).or_default().push(m);
            }
        }

        // 先清空旧簇结构，再按实际边重连。
        for &m in members {
            if let Some(p) = self.parent.get_mut(m as usize) {
                *p = m;
            }
            if let Some(s) = self.size.get_mut(m as usize) {
                *s = 1;
            }
            if let Some(c) = self.cyclic.get_mut(m as usize) {
                *c = false;
            }
            if let Some(v) = self.members.get_mut(m as usize) {
                v.clear();
            }
        }

        let mut seen: HashSet<u32> = HashSet::new();
        for &seed in &live {
            if seen.contains(&seed) {
                continue;
            }
            let mut comp: Vec<u32> = Vec::new();
            let mut work = vec![seed];
            seen.insert(seed);
            while let Some(n) = work.pop() {
                comp.push(n);
                for &c in undirected.get(&n).into_iter().flatten() {
                    if seen.insert(c) {
                        work.push(c);
                    }
                }
            }
            comp.sort_unstable();
            let rep = comp[0];
            let cyc = Self::has_directed_cycle(&comp, &adj);
            for &m in &comp {
                if let Some(p) = self.parent.get_mut(m as usize) {
                    *p = rep;
                }
            }
            if let Some(s) = self.size.get_mut(rep as usize) {
                *s = comp.len() as u32;
            }
            if let Some(c) = self.cyclic.get_mut(rep as usize) {
                *c = cyc;
            }
            if let Some(v) = self.members.get_mut(rep as usize) {
                *v = comp;
            }
            // 重建后仍是环就重新入候选：簇里原来的外部持有者可能刚刚死掉，
            // 这一轮没人再来通知它，不重投种子就会一直躺到下次返回边界。
            if cyc {
                self.mark_cyclic_seed(rep);
            }
        }
    }

    /// 一个簇里是否存在环（并查集里有成员指向簇内成员）。
    pub fn cluster_is_cyclic(&mut self, id: u32) -> bool {
        self.flush();
        let r = self.cluster_root(id);
        self.cyclic.get(r as usize).copied().unwrap_or(false)
    }

    /// 标记对象是否可能参与强引用环。线性/唯一类型恒为 false，共享聚合为 true。
    pub fn set_cycle_capable(&mut self, id: u32, capable: bool) {
        if let Some(c) = self.cycle_capable.get_mut(id as usize) {
            *c = capable;
        }
    }

    /// 尝试删除法所需的“是否成环”查询；只做并查集查表，不触发清扫。
    fn mark_cyclic_seed(&mut self, root: u32) {
        if !self.cyclic_seeds.contains(&root) {
            self.cyclic_seeds.push(root);
        }
    }

    /// 取走本轮候选簇根：队列长度由“新回边/新合并”次数决定，与堆规模无关。
    pub fn take_cyclic_seeds(&mut self) -> Vec<u32> {
        self.flush();
        std::mem::take(&mut self.cyclic_seeds)
    }

    /// 只有带强引用字段的对象参与环簇；字符串、句柄、COM 等叶对象保持单点。
    ///
    /// 这里**不看类型标注**：标注只决定“要不要警告/要不要拒绝编译”，
    /// 不能决定“要不要回收”。把入簇条件绑在 `[safe]`/`cycle(accepted)` 上，
    /// 等于要求每个程序员都老实表态，一旦没表态（连警告都只是提醒），
    /// 成环就是永久泄漏——对几年不返回一次主循环的工控程序等于灾难。
    /// 所以统一按形状入簇：结构体/枚举/列表/字典都可能持有强边，先记账再判定，
    /// 代价由 `promoted` 过滤兜住（还没有出向堆边的纯标量叶子永远不进并查集）。
    pub fn clusterable(&self, id: u32) -> bool {
        matches!(
            self.get(id),
            Some(HeapObj::Struct { .. })
                | Some(HeapObj::Enum { .. })
                | Some(HeapObj::List { .. })
                | Some(HeapObj::Dict { .. })
        )
    }

    /// 簇的成员数（并查集按秩合并时维护）。
    pub fn cluster_size(&mut self, id: u32) -> usize {
        self.flush();
        let r = self.cluster_root(id);
        self.size.get(r as usize).copied().unwrap_or(1) as usize
    }

    /// 列出同一环簇里还在堆上的对象。成员表随合并维护，复制成本只与本簇大小相关。
    pub fn cluster_members(&mut self, id: u32) -> Vec<u32> {
        self.flush();
        let r = self.cluster_root(id);
        self.members.get(r as usize).cloned().unwrap_or_default()
    }

    fn children_of(&self, id: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut push = |v: Val| {
            if let Val::O(x) = v {
                out.push(x);
            }
        };
        match self.get(id) {
            Some(HeapObj::Struct { fields, .. }) | Some(HeapObj::Enum { fields, .. }) => {
                for f in fields {
                    push(*f);
                }
            }
            Some(HeapObj::List { items, .. }) => {
                for v in items {
                    push(*v);
                }
            }
            Some(HeapObj::Dict { entries, .. }) => {
                for (k, v) in entries {
                    push(*k);
                    push(*v);
                }
            }
            Some(HeapObj::Cell(inner)) => push(*inner),
            Some(HeapObj::Root { target, .. }) | Some(HeapObj::Pinned { target, .. }) => {
                push(*target)
            }
            _ => {}
        }
        out
    }

/// 判断一个连通块内是否有有向环；用于增量拆簇后刷新 `cyclic` 标记。
fn has_directed_cycle(nodes: &[u32], adj: &HashMap<u32, Vec<u32>>) -> bool {
    let mut color: HashMap<u32, u8> = HashMap::new();
    for &start in nodes {
        if color.get(&start).copied().unwrap_or(0) != 0 {
            continue;
        }
        color.insert(start, 1);
        let mut stack: Vec<(u32, usize)> = vec![(start, 0)];
        while let Some((node, idx)) = stack.last().copied() {
            let kids = adj.get(&node).cloned().unwrap_or_default();
            if idx < kids.len() {
                if let Some(top) = stack.last_mut() {
                    top.1 += 1;
                }
                let child = kids[idx];
                match color.get(&child).copied().unwrap_or(0) {
                    0 => {
                        color.insert(child, 1);
                        stack.push((child, 0));
                    }
                    1 => return true,
                    _ => {}
                }
            } else {
                color.insert(node, 2);
                stack.pop();
            }
        }
    }
    false
}

    /// 读对象。下标越界或槽位已释放时返回 `None`——释放后访问是“查不到”，
    /// 而不是读到别人的数据。
    pub fn get(&self, id: u32) -> Option<&HeapObj> {
        self.objs.get(id as usize)
    }

    /// 读对象（可变）。
    pub fn get_mut(&mut self, id: u32) -> Option<&mut HeapObj> {
        self.objs.get_mut(id as usize)
    }

    /// 按类型取字段名表（`$0.x` 调试求值、反射都用它）。
    pub fn named_fields(&self, id: u32) -> Option<Vec<(String, Val)>> {
        match self.get(id) {
            Some(HeapObj::Struct { ty, fields, .. }) => {
                let (_, names) = self.type_meta.get(*ty as usize)?;
                if names.len() != fields.len() {
                    return None;
                }
                Some(
                    names
                        .iter()
                        .cloned()
                        .zip(fields.iter().copied())
                        .collect(),
                )
            }
            _ => None,
        }
    }

    fn struct_text(&self, ty: u32, fields: &[Val], head: &str) -> String {
        let (name, names) = self
            .type_meta
            .get(ty as usize)
            .map(|(n, f)| (n.as_str(), f.as_slice()))
            .unwrap_or(("", &[][..]));
        if !name.is_empty() && names.len() == fields.len() && !names.is_empty() {
            let body = names
                .iter()
                .zip(fields)
                .map(|(n, v)| format!("{n}={}", self.text(*v)))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{head} {name} {{ {body} }}")
        } else {
            let label = if name.is_empty() {
                format!("t{ty}")
            } else {
                name.to_string()
            };
            format!("{head} {label} {fields:?}")
        }
    }

    /// 把值渲染成文本（`print` / 字符串拼接 / 调试器都走这里）。
    pub fn text(&self, v: Val) -> String {
        match v {
            Val::O(id) => match self.get(id) {
                Some(HeapObj::WStr(u)) => u
                    .iter()
                    .map(|c| char::from_u32(*c as u32).unwrap_or('?'))
                    .collect(),
                Some(HeapObj::Str(s)) => s.clone(),
                Some(HeapObj::Handle {
                    native,
                    kind,
                    abi,
                    closed,
                    refs: _,
                }) => format!(
                    "{kind}#{native}({abi}){}",
                    if *closed { "(closed)" } else { "" }
                ),
                Some(HeapObj::Struct { ty, fields, .. }) => {
                    self.struct_text(*ty, fields, "struct")
                }
                Some(HeapObj::Enum {
                    ty, tag, fields, ..
                }) => {
                    let label = self
                        .type_meta
                        .get(*ty as usize)
                        .map(|(n, _)| n.as_str())
                        .unwrap_or("");
                    if label.is_empty() {
                        format!("enum t{ty}/tag{tag} {fields:?}")
                    } else {
                        format!("enum {label}/tag{tag} {fields:?}")
                    }
                }
                Some(HeapObj::Buffer { data }) => format!("buffer[{}]", data.len()),
                Some(HeapObj::Fault(f)) => format!("fault {}", fault_text(f)),
                Some(HeapObj::Cell(v)) => format!("cell({v:?})"),
                Some(HeapObj::ComObject { iid, refs, .. }) => {
                    format!("com(iid={iid}, refs={refs})")
                }
                Some(HeapObj::Root { target, .. }) => format!("root({target:?})"),
                Some(HeapObj::Pinned { target, .. }) => format!("pinned({target:?})"),
                Some(HeapObj::Weak { id, gen }) => format!("weak(#{id}@{gen})"),
                Some(HeapObj::List { items, .. }) => format!("list[{}]", items.len()),
                Some(HeapObj::Dict { entries, .. }) => format!("dict[{}]", entries.len()),
                Some(HeapObj::PtrBuf { cells, .. }) => format!("ptrbuf[{}]", cells.len()),
                Some(HeapObj::PtrView { buf, off }) => format!("ptr(#{buf}+{off})"),
                None => "<dangling>".into(),
            },
            Val::I(v) => v.to_string(),
            Val::F(v) => v.to_string(),
            Val::Task(id) => format!("task#{id}"),
            Val::Unit => "()".into(),
        }
    }

    /// 字符串类别：`Some(true)` = UTF-8 `String`，`Some(false)` = UTF-16 `WStr`，
    /// `None` = 不是字符串对象（标量、聚合、Unit）。
    fn str_kind(&self, v: Val) -> Option<bool> {
        let Val::O(id) = v else { return None };
        match self.objs.get(id as usize) {
            Some(HeapObj::Str(_)) => Some(true),
            Some(HeapObj::WStr(_)) => Some(false),
            _ => None,
        }
    }

    /// 取字符串值的 UTF-16 码元（`WStr` 类型专用）。
    pub fn units(&self, v: Val) -> Vec<u16> {
        match v {
            Val::O(id) => match self.get(id) {
                Some(HeapObj::WStr(u)) => u.clone(),
                Some(HeapObj::Str(s)) => s.encode_utf16().collect(),
                _ => Vec::new(),
            },
            Val::I(n) => n.to_string().encode_utf16().collect(),
            Val::F(f) => f.to_string().encode_utf16().collect(),
            _ => Vec::new(),
        }
    }
}

#[cfg(test)]
mod verdict_heap_tests {
    use super::*;

    fn list() -> HeapObj {
        HeapObj::List {
            items: Vec::new(),
            dropped: false,
        }
    }

    #[test]
    fn alias_filter_defers_leaf_inbound_and_promotes_on_out_edge() {
        let mut h = Heap::new();
        let parent = h.alloc(list());
        let leaf = h.alloc(list());
        h.set_cycle_capable(parent, true);
        h.set_cycle_capable(leaf, true);

        // 叶子还没有任何出向堆边：入边只挂起，不进并查集。
        h.cluster_link(parent, leaf);
        assert_eq!(h.link_skips, 1);
        assert_eq!(h.cluster_size(parent), 1);

        // 叶子获得出向边后补交入边；两端边合成回边。
        h.cluster_link(leaf, parent);
        assert!(h.cluster_is_cyclic(parent));
        assert_eq!(h.cluster_size(parent), 2);
    }

    #[test]
    fn lazy_union_batches_edges_until_safe_point() {
        let mut h = Heap::new();
        let a = h.alloc(list());
        let b = h.alloc(list());
        let c = h.alloc(list());
        for id in [a, b, c] {
            h.set_cycle_capable(id, true);
        }
        h.cluster_link(a, b);
        h.cluster_link(b, c);
        h.cluster_link(c, a);
        assert_eq!(h.lazy_unions, 0);
        assert_eq!(h.cluster_size(a), 3);
        assert_eq!(h.lazy_unions, 3);
    }

    #[test]
    fn removed_deferred_edge_is_not_replayed_on_promotion() {
        let mut h = Heap::new();
        let a = h.alloc(list());
        let b = h.alloc(list());
        for id in [a, b] {
            h.set_cycle_capable(id, true);
        }
        h.cluster_link(a, b); // a 的出边，b 尚未提升 -> 挂起
        h.note_edge_removed(a, b);
        if let Some(HeapObj::List { items, .. }) = h.get_mut(b) {
            *items = vec![Val::O(a)];
        }
        h.cluster_link(b, a); // 只留下 b->a
        assert_eq!(h.cluster_size(a), 2);
        assert!(!h.cluster_is_cyclic(a));
    }

    #[test]
    fn removed_edges_split_cluster_incrementally() {
        let mut h = Heap::new();
        let a = h.alloc(list());
        let b = h.alloc(list());
        let c = h.alloc(list());
        for id in [a, b, c] {
            h.set_cycle_capable(id, true);
        }
        if let Some(HeapObj::List { items, .. }) = h.get_mut(a) {
            *items = vec![Val::O(b), Val::O(c)];
        }
        if let Some(HeapObj::List { items, .. }) = h.get_mut(b) {
            *items = vec![Val::O(a)];
        }
        h.cluster_link(a, b);
        h.cluster_link(a, c);
        h.cluster_link(b, a);
        h.cluster_link(c, a);
        assert_eq!(h.cluster_size(a), 3);
        assert!(h.cluster_is_cyclic(a));

        // 删除 a->b 与 b->a，实际图裂成 {a,c} 和 {b}。
        if let Some(HeapObj::List { items, .. }) = h.get_mut(a) {
            items.retain(|v| *v != Val::O(b));
        }
        if let Some(HeapObj::List { items, .. }) = h.get_mut(b) {
            items.clear();
        }
        h.note_edge_removed(a, b);
        h.note_edge_removed(b, a);
        assert_eq!(h.cluster_size(a), 2);
        assert_eq!(h.cluster_size(b), 1);
        assert!(!h.cluster_is_cyclic(a));
        assert!(!h.cluster_is_cyclic(b));
    }
}

#[derive(Clone)]
/// 一个可执行镜像：模块名表 + 类型表 + 函数体 + 投影表 + 常量池 + 入口。
///
/// 镜像在运行期只读，VM 的所有可变状态都在 `Heap`/`Vm` 里——
/// 这样同一个镜像可以被多次 `run_image`（测试、热重载都靠这个）。
pub struct Image {
    pub modules: Vec<String>,
    pub types: Vec<TypeInfo>,
    pub funcs: Vec<FuncCode>,
    pub projs: Vec<ProjInfo>,
    pub wstrs: Vec<Vec<u16>>,
    pub strs: Vec<String>,
    pub entry: u32,
}

impl Image {
    /// 按类型名查下标。线性查找：类型表通常只有几十项，不值得建索引。
    pub fn type_index(&self, name: &str) -> Option<u32> {
        self.types
            .iter()
            .position(|t| t.name == name)
            .map(|i| i as u32)
    }
}

struct Frame {
    func: u32,
    ip: u32,
    slots: Vec<Val>,
    line: u32,
}

struct Handler {
    frame: usize,
    ip: u32,
    stack_len: usize,
}

/// 任务的调度状态。单线程协作式：只有 `await` 与返回会让出执行权。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TaskState {
    Ready,
    Running,
    Waiting,
    Done,
    /// 被 `cancel` 请求过。任务不再被调度，等待者收到 `Err(WinError{1223})`。
    Cancelled,
}

/// 一个可挂起的执行上下文：帧栈、求值栈、故障处理器都按任务独立保存。
struct TaskRec {
    frames: Vec<Frame>,
    stack: Vec<Val>,
    handlers: Vec<Handler>,
    state: TaskState,
    /// 完成后的结果（重复 await 复用同一份）。
    result: Val,
    /// 正在等我的任务。
    waiters: Vec<u32>,
    /// 派生位置（函数索引），只用于调度与死锁诊断。
    func: u32,
}

/// 这些投影一返回就说明程序在“等下一个事件/外部动作”，此时不清零看门狗就等于
/// 把任何活过一个消息循环上限的界面程序判成死循环。
fn waits_for_event(name: &str) -> bool {
    // 投影名对 DLL 导入来说就是导出名本身（`GetMessageW`），不带模块前缀。
    let leaf = name.rsplit('.').next().unwrap_or(name);
    matches!(
        leaf,
        "GetMessageW"
            | "PeekMessageW"
            | "MsgWaitForMultipleObjects"
            | "WaitMessage"
            | "Sleep"
            | "MessageBoxW"
            | "GetOpenFileNameW"
            | "GetSaveFileNameW"
            | "SHBrowseForFolderW"
    )
}

/// `run_until_depth` 的正常出口：任务跑完、在 `await` 上让出、或为了让超时先让一让。
enum Step {
    Done(Val),
    Suspend(u32),
}

/// 一次运行的统计报告。测试断言与 `pnb run --stats` 都读它。
///
/// 这些计数是“回收真的发生了”的证据：只看程序输出无法区分
/// “环被回收了”和“环一直攒着直到退出”。
pub struct RunReport {
    pub log: Vec<String>,
    pub stdout: Vec<String>,
    pub steps: u64,
    /// 字符串拼接里发生的整串拷贝次数（COW 未命中）。
    pub str_copies: u64,
    /// 字符串拼接复用左侧缓冲的次数（COW 命中，含循环内原地追加）。
    pub str_inplace: u64,
    /// 宿主侧 `pnb_invoke` 的返回值转换读这个字段（`lib.rs`），CLI 只打 `result_text`。
    #[allow(dead_code)]
    pub result: Val,
    pub result_text: String,
    /// 派生出的任务数。
    pub tasks: u64,
    /// 调度切换次数（含首次进入）。
    pub task_switches: u64,
    /// 堆对象数峰值：验证环在运行期被回收，而不是攒到退出。
    pub heap_peak: usize,
    /// 结束时仍在堆上的对象数。
    pub heap_live: usize,
    /// CORONA 回收的簇数 / 成员数。
    pub corona_clusters: u64,
    pub corona_members: u64,
    /// 字符串标记清扫的轮数与结束时的字符串对象数。
    pub str_sweeps: u64,
    pub str_live: usize,
}

#[derive(Clone, Debug)]
/// 调试快照里的一帧：函数、模块、当前行、局部变量名与值、对象字段视图。
pub struct DebugFrameInfo {
    pub func: u32,
    pub module: String,
    pub name: String,
    pub line: u32,
    pub locals: Vec<(usize, String)>,
    /// 与 `locals` 同序的原始值，供调试器表达式求值使用。
    pub values: Vec<(usize, Val)>,
    /// 当前帧每个 slot 的具名字段视图（仅 struct），支持 `$0.x` 形式求值。
    pub objects: Vec<(usize, Vec<(String, Val)>)>,
}

#[derive(Clone, Debug)]
/// 一次断点命中的完整快照：从外到内的所有帧。
pub struct DebugSnapshot {
    pub frames: Vec<DebugFrameInfo>,
}

impl DebugSnapshot {
    /// 最内层（当前）帧。
    pub fn current(&self) -> Option<&DebugFrameInfo> {
        self.frames.last()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
/// 调试器对一次断点的处置：继续跑，或中止整个程序。
pub enum DebugAction {
    Continue,
    Abort,
}

/// 行级调试钩子。VM 只在 `Instr::Line` 且行号发生变化时回调；
/// 是否真正停下来（断点/单步）由调试器自己决定。
pub trait Debugger {
    /// 轻量判定：只有返回 true 时才构造完整快照并进入 `on_line`。
    /// 带上模块名，才能区分“a.pnb 第 5 行”和“b.pnb 第 5 行”。
    fn breakpoint_hit(&mut self, _line: u32, _module: &str) -> bool {
        true
    }

    fn on_line(&mut self, snapshot: &DebugSnapshot) -> DebugAction;
}

/// 解释器实例。
///
/// 一个 `Vm` 对应一次运行：栈、帧、任务表、调试器都随它生灭。
/// 想再跑一次就新建一个（`run_image` 就是这么做的），不复用状态。
pub struct Vm<'a> {
    pub image: &'a Image,
    pub heap: Heap,
    pub native: Native,
    stack: Vec<Val>,
    frames: Vec<Frame>,
    handlers: Vec<Handler>,
    pub log: Vec<String>,
    pub stdout: Vec<String>,
    steps: u64,
    max_steps: u64,
    pub closes: Vec<String>,
    /// 正在按环簇整体清算的簇根，防止字段递归时重复进入同一个簇。
    collecting: Vec<u32>,
    /// 环核两阶段析构的剩余载荷；每次释放/返回边界按预算推进一小片。
    ring_queue: VecDeque<(u32, DropPayload)>,
    /// 递归深度到顶时暂存的待释放值：深度超过 64 的链不能靠递归继续，
    /// 也不能直接 `return Ok(())`——那会把链尾整段漏掉。
    deferred_drops: Vec<(Val, bool)>,
    /// 用户显式登记的外部回指类型（`cycle(external, …)`）对应的对象。
    external_rings: Vec<u32>,
    debugger: Option<Box<dyn Debugger>>,
    /// 协程任务表：下标即 `Val::Task` 的载荷。
    tasks: Vec<TaskRec>,
    /// `await … within` 的截止时间表：`(等待者, 目标任务, 截止时刻)`。
    /// 只在"没有任何就绪任务"时才可能触发超时——有活可干就先干活，
    /// 免得把 CPU 密集的任务误判成超时。
    deadlines: Vec<(u32, u32, std::time::Instant)>,
    /// `Task.Delay(ms)` 的睡眠表：`(任务, 醒来时刻)`。
    ///
    /// 和 `deadlines` 是同一根时间轴的两种用法：
    /// - `deadlines` 记的是“*等待者* 等 *别人* 的截止时刻”，到点给等待者 `Err(258)`；
    /// - `sleepers` 记的是“*这个任务自己* 到点才醒”，到点把它的结果置为 `()`。
    ///
    /// 两表都只在“没有任何就绪任务”时才被真正消费，有活可干就先干活——
    /// 否则一个睡 50 ms 的任务会把 CPU 空转成忙等。
    sleepers: Vec<(u32, std::time::Instant)>,
    /// 当前占用解释器（帧栈/求值栈/处理器）的任务。
    current: u32,
    /// 根任务：它完成时整个程序结束。
    root: u32,
    /// 就绪队列（FIFO，保证确定性）。
    ready: VecDeque<u32>,
    task_switches: u64,
    tasks_spawned: u64,
    /// CORONA 轮转游标：托管簇多于单拍预算时，下一拍从这一位接着看，
    /// 免得永远只复判前 32 个、后面的永远轮不到。
    corona_cursor: usize,
    /// 常量池字符串缓存：`ConstWStr(i)` 每执行一次就新建一个堆对象，
    /// 写在循环里的字面量因此按次泄漏。字面量不可变，直接复用同一个对象即可。
    const_wstr: HashMap<u32, u32>,
    const_str: HashMap<u32, u32>,
    /// 字符串标记清扫的节拍与统计。
    str_tick: u32,
    pub str_sweeps: u64,
}

fn val_i64(v: Val) -> i64 {
    match v {
        Val::I(n) => n,
        Val::F(f) => f as i64,
        _ => 0,
    }
}

/// 按目标宽度收窄：`int8`/`uint8` 必须真的屏蔽高位，而不是像旧实现那样
/// 一路 `as i32` 混过去——那样 `int8` 的负值区间和 `uint8` 的上半段都是错的。
fn truncate_int(x: i64, to: u8) -> i64 {
    match to {
        2 => (x as i8) as i64,
        3 => (x as i16) as i64,
        4 => (x as i32) as i64,
        6 => (x as u8) as i64,
        7 => (x as u16) as i64,
        8 => (x as u32) as i64,
        12 => i64::from(x != 0),
        // I64 / U64 / UIntPtr / IntPtr / F32 / F64 在寄存器里都是 64 位，原样保留。
        _ => x,
    }
}

/// `Instr::Cast` 的单值实现。from 目前不参与运算（值都已是 i64/f64），
/// 保留参数是为了让调用点的编码与语义一一对应。
fn cast_scalar(v: Val, from: u8, to: u8) -> Val {
    let _ = from;
    match v {
        Val::I(x) => {
            if to <= 1 {
                Val::F(x as f64)
            } else {
                Val::I(truncate_int(x, to))
            }
        }
        Val::F(x) => {
            if to <= 1 {
                Val::F(x)
            } else {
                Val::I(truncate_int(x as i64, to))
            }
        }
        other => other,
    }
}

impl<'a> Vm<'a> {
    /// 字符串按值语义共享、不可变、没有所有者，覆盖槽位时不会被 drop，
    /// 因此必须定期做标记清扫：从所有任务的帧槽位与求值栈出发求可达闭包，
    /// 闭包外的字符串对象还给 free-list。常量池缓存里的对象永远算活。
    fn string_roots(&self) -> Vec<u32> {
        // 与 VERDICT/CORONA 用同一套根：字符串可能藏在挂起任务的帧、已完成任务的
        // 结果、Root/Pinned 代持对象的字段里；只扫当前帧就会把还在用的串扫掉。
        self.root_values()
            .filter_map(|v| match v {
                Val::O(x) => Some(x),
                _ => None,
            })
            .collect()
    }

    fn maybe_sweep_strings(&mut self) {
        if self.str_tick > 0 {
            self.str_tick -= 1;
            return;
        }
        self.str_tick = REAP_INTERVAL;
        if self.heap.str_live < STR_SWEEP_MIN {
            return;
        }
        let roots = self.string_roots();
        let mut keep: HashSet<u32> = HashSet::new();
        keep.extend(self.const_wstr.values().copied());
        keep.extend(self.const_str.values().copied());
        let freed = self.heap.sweep_strings(&roots, &keep);
        self.str_sweeps += 1;
        if std::env::var_os("PNB_GC_DEBUG").is_some() {
            eprintln!(
                "[strsweep] live={} freed={} heap={}",
                self.heap.str_live,
                freed,
                self.heap.objs.len()
            );
        }
    }


    /// 建一个 VM：装类型表、分配入口帧、把 `main` 的参数塞进槽位。
    pub fn new(image: &'a Image) -> Vm<'a> {
        let mut heap = Heap::new();
        heap.install_types(&image.types);
        Vm {
            image,
            heap,
            native: Native::default(),
            stack: Vec::new(),
            frames: Vec::new(),
            handlers: Vec::new(),
            log: Vec::new(),
            stdout: Vec::new(),
            steps: 0,
            max_steps: 20_000_000,
            closes: Vec::new(),
            collecting: Vec::new(),
            ring_queue: VecDeque::new(),
            deferred_drops: Vec::new(),
            external_rings: Vec::new(),
            debugger: None,
            tasks: Vec::new(),
            deadlines: Vec::new(),
            sleepers: Vec::new(),
            current: 0,
            root: 0,
            ready: VecDeque::new(),
            task_switches: 0,
            tasks_spawned: 0,
            corona_cursor: 0,
            const_wstr: HashMap::new(),
            const_str: HashMap::new(),
            str_tick: REAP_INTERVAL,
            str_sweeps: 0,
        }
    }

    /// 挂调试器。只能在运行前挂：运行中换调试器会让已暂停的帧失去归属。
    pub fn attach_debugger(&mut self, debugger: Box<dyn Debugger>) {
        self.debugger = Some(debugger);
    }

    fn debug_snapshot(&self) -> DebugSnapshot {
        let mut frames = Vec::with_capacity(self.frames.len());
        for frame in &self.frames {
            let (module, name) = self
                .image
                .funcs
                .get(frame.func as usize)
                .map(|f| (f.module.clone(), f.name.clone()))
                .unwrap_or_else(|| (String::new(), format!("#{}", frame.func)));
            let locals = frame
                .slots
                .iter()
                .enumerate()
                .map(|(i, v)| (i, self.heap.text(*v)))
                .collect();
            let values = frame
                .slots
                .iter()
                .enumerate()
                .map(|(i, v)| (i, *v))
                .collect();
            let objects = frame
                .slots
                .iter()
                .enumerate()
                .filter_map(|(i, v)| match v {
                    Val::O(id) => self.heap.named_fields(*id).map(|fields| (i, fields)),
                    _ => None,
                })
                .collect();
            frames.push(DebugFrameInfo {
                func: frame.func,
                module,
                name,
                line: frame.line,
                locals,
                values,
                objects,
            });
        }
        DebugSnapshot { frames }
    }

    fn err<T>(&self, msg: String) -> Result<T, String> {
        Err(format!(
            "VM 运行期错误（ip={}）：{}",
            self.frames.last().map(|f| f.ip).unwrap_or(0),
            msg
        ))
    }

    fn func(&self, idx: u32) -> Result<&FuncCode, String> {
        self.image
            .funcs
            .get(idx as usize)
            .ok_or_else(|| format!("函数索引 {idx} 越界"))
    }

    fn finish(&mut self, v: Val) -> RunReport {
        // 入口结果离开运行器前，同样按“最后持有者”核对一次，避免结果对象永不析构。
        let _ = self.release_value(v, 0);
        self.stdout.append(&mut self.native.stdout);
        self.log.append(&mut self.native.log);
        RunReport {
            log: std::mem::take(&mut self.log),
            stdout: std::mem::take(&mut self.stdout),
            steps: self.steps,
            str_copies: self.heap.str_copies,
            str_inplace: self.heap.str_inplace,
            result: v,
            result_text: self.describe_result(v),
            tasks: self.tasks_spawned,
            task_switches: self.task_switches,
            heap_peak: self.heap.peak_objs,
            heap_live: self.heap.live_objs,
            corona_clusters: self.heap.corona_clusters,
            corona_members: self.heap.corona_members,
            str_sweeps: self.str_sweeps,
            str_live: self.heap.str_live,
        }
    }

    /// 入口执行。返回 Result 形态的入口会被解包成“成功/失败”文本。
    pub fn run(&mut self, entry: u32) -> Result<RunReport, String> {
        self.run_with_args(entry, Vec::new())
    }

    /// 以给定实参调用一个函数。参数按 ABI 的槽位顺序写入帧 0..n-1，
    /// 这样 C ABI 桥接层不必伪造一个 `Main` 或修改字节码。
    ///
    /// 入口本身是一个任务：`spawn` 出来的任务与它同处一个单线程调度器，
    /// 根任务返回时程序结束（此时仍在就绪队列里的任务会被继续跑完）。
    pub fn run_with_args(&mut self, entry: u32, args: Vec<Val>) -> Result<RunReport, String> {
        let f = self.func(entry)?;
        let n = f.locals as usize;
        if args.len() > n {
            return Err(format!(
                "入口函数只有 {n} 个局部槽，调用方传了 {} 个实参",
                args.len()
            ));
        }
        let mut slots = vec![Val::Unit; n];
        for (i, a) in args.into_iter().enumerate() {
            if i < n {
                slots[i] = a;
            }
        }
        let root = self.tasks.len() as u32;
        self.tasks.push(TaskRec {
            frames: vec![Frame { func: entry, ip: 0, slots, line: 0 }],
            stack: Vec::new(),
            handlers: Vec::new(),
            state: TaskState::Running,
            result: Val::Unit,
            waiters: Vec::new(),
            func: entry,
        });
        self.root = root;
        self.current = root;
        self.activate(root);
        let v = self.schedule()?;
        while !self.ring_queue.is_empty() {
            self.drain_ring_drops(0)?;
        }
        while !self.deferred_drops.is_empty() {
            self.drain_deferred_drops_all()?;
        }
        Ok(self.finish(v))
    }

    /// 把任务上下文装进解释器（帧栈/求值栈/故障处理器）。
    fn activate(&mut self, id: u32) {
        let t = &mut self.tasks[id as usize];
        self.frames = std::mem::take(&mut t.frames);
        self.stack = std::mem::take(&mut t.stack);
        self.handlers = std::mem::take(&mut t.handlers);
    }

    /// 把解释器当前的上下文存回任务记录（挂起或完成时调用）。
    fn save_active(&mut self) {
        let id = self.current as usize;
        if id >= self.tasks.len() {
            return;
        }
        self.tasks[id].frames = std::mem::take(&mut self.frames);
        self.tasks[id].stack = std::mem::take(&mut self.stack);
        self.tasks[id].handlers = std::mem::take(&mut self.handlers);
    }

    /// 到了点的 `Task.Delay` 任务在这里"醒过来"：结果置 `()`，然后按普通完成
    /// 路径唤醒它的等待者。返回是否真叫醒了一个。
    ///
    /// 只处理**已经到点**的；没到点的由调度器在"没有就绪任务"时睡到最近的那一刻。
    fn fire_due_sleeper(&mut self) -> bool {
        let now = std::time::Instant::now();
        let pos = self.sleepers.iter().position(|(_, d)| *d <= now);
        let Some(pos) = pos else {
            return false;
        };
        let (id, _) = self.sleepers.remove(pos);
        self.complete_task(id, Val::Unit);
        true
    }

    /// 把一个任务置为 `Done` 并把结果分发给所有等待者。
    ///
    /// 两条路径共用：真跑完（`Ret` 回到根帧）和到点醒来（`Task.Delay`）。
    /// 分发时要区分“这个等待者是不是带 `within` 来的”——带超时的等待者要的是
    /// `Result<T, WinError>`，得包一层 `Ok`，否则它会在 `switch` 上类型不匹配。
    fn complete_task(&mut self, id: u32, v: Val) {
        if id as usize >= self.tasks.len() {
            return;
        }
        {
            let t = &mut self.tasks[id as usize];
            t.state = TaskState::Done;
            t.result = v;
        }
        let waiters = std::mem::take(&mut self.tasks[id as usize].waiters);
        for w in waiters {
            if self.tasks[w as usize].state != TaskState::Waiting {
                continue;
            }
            let timed = self.deadlines.iter().any(|(ww, t, _)| *ww == w && *t == id);
            let payload = if timed {
                self.deadlines.retain(|(ww, t, _)| !(*ww == w && *t == id));
                self.wrap_ret(1, v)
            } else {
                v
            };
            self.tasks[w as usize].stack.push(payload);
            self.tasks[w as usize].state = TaskState::Ready;
            self.ready.push_back(w);
        }
    }

    /// 到点的超时等待者立刻收到 `Err(WinError{258})`（WAIT_TIMEOUT）。
    /// 返回是否真处理了一个。
    fn fire_expired_deadline(&mut self) -> bool {
        let now = std::time::Instant::now();
        let pos = self.deadlines.iter().position(|(_, _, d)| *d <= now);
        let Some(pos) = pos else {
            return false;
        };
        let (waiter, target, _) = self.deadlines.remove(pos);
        // 超时之后如果没人还在等这个任务，它就成了"没人看结果的孤儿"：
        // 继续跑只会白烧 CPU、还会挤掉真正要执行的任务，直接按取消回收。
        // 还有别的等待者时不动它——那份结果别人还要。
        let others = self
            .tasks
            .get(target as usize)
            .map(|t| t.waiters.iter().any(|w| *w != waiter))
            .unwrap_or(false);
        if !others {
            // 先把超时的这个等待者从目标的等待名单里摘掉，否则 cancel_task
            // 会给他发 Err(1223 取消)，盖掉本该拿到的 Err(258 超时)。
            if let Some(t) = self.tasks.get_mut(target as usize) {
                t.waiters.retain(|w| *w != waiter);
            }
            self.cancel_task(target);
        }
        let wi = waiter as usize;
        if wi < self.tasks.len() && self.tasks[wi].state == TaskState::Waiting {
            let e = self.make_err(258);
            self.tasks[wi].stack.push(e);
            self.tasks[wi].state = TaskState::Ready;
            // 插队而不是排队：被超时唤醒的等待者要马上拿到 Err 往下走，
            // 不然它前头那个"还没跑完的目标任务"会继续霸占 CPU。
            self.ready.push_front(waiter);
        }
        true
    }

    /// `penumbra.reflect` 投影的落地：只读整图的元数据表。
    /// 返回 `None` 表示不是这个投影的名字，交回 native 后端。
    fn reflect_proj(&mut self, name: &str, args: &[Val]) -> Option<Outcome> {
        let argi = |i: usize| -> i64 {
            match args.get(i) {
                Some(Val::I(v)) => *v,
                _ => 0,
            }
        };
        let ti = argi(0).max(0) as usize;
        let fi = argi(1).max(0) as usize;
        let text = |me: &mut Self, s: String| -> Outcome {
            let units: Vec<u16> = s.encode_utf16().collect();
            let v = me.alloc_obj(HeapObj::WStr(units));
            Outcome::Value(Val::O(v))
        };
        let out = match name {
            "MetaVersion" => Outcome::Value(Val::I(crate::reflect::META_VERSION as i64)),
            "ImageVersion" => Outcome::Value(Val::I(crate::format::FORMAT_VERSION as i64)),
            "TypeCount" => Outcome::Value(Val::I(self.image.types.len() as i64)),
            "FuncCount" => Outcome::Value(Val::I(self.image.funcs.len() as i64)),
            "TypeName" => {
                let s = self
                    .image
                    .types
                    .get(ti)
                    .map(|t| t.name.clone())
                    .unwrap_or_default();
                text(self, s)
            }
            "FindType" => {
                let q = self.heap.units(args.first().copied().unwrap_or(Val::Unit));
                let q = String::from_utf16_lossy(&q);
                let idx = self
                    .image
                    .types
                    .iter()
                    .position(|t| t.name == q)
                    .map(|i| i as i64)
                    .unwrap_or(-1);
                Outcome::Value(Val::I(idx))
            }
            "FieldCount" => {
                let n = self
                    .image
                    .types
                    .get(ti)
                    .map(|t| t.field_names.len())
                    .unwrap_or(0);
                Outcome::Value(Val::I(n as i64))
            }
            "FieldName" => {
                let s = self
                    .image
                    .types
                    .get(ti)
                    .and_then(|t| t.field_names.get(fi).cloned())
                    .unwrap_or_default();
                text(self, s)
            }
            "FieldType" => {
                let s = self
                    .image
                    .types
                    .get(ti)
                    .and_then(|t| t.field_types.get(fi).cloned())
                    .unwrap_or_default();
                text(self, s)
            }
            "FieldTypeShort" => {
                let s = self
                    .image
                    .types
                    .get(ti)
                    .and_then(|t| t.field_types.get(fi).cloned())
                    .unwrap_or_default();
                // 只对"整名是限定名"的情况削前缀；`List<a.b.C>` 这种带参数的原样返回，
                // 免得把容器名也啃掉。要消歧就用全名接口。
                let short = if s.contains('<') {
                    s
                } else {
                    s.rsplit('.').next().unwrap_or("").to_string()
                };
                text(self, short)
            }
            "FuncName" => {
                let s = self
                    .image
                    .funcs
                    .get(ti)
                    .map(|f| f.name.clone())
                    .unwrap_or_default();
                text(self, s)
            }
            "FuncSig" => {
                let s = self
                    .image
                    .funcs
                    .get(ti)
                    .map(|f| format!("{}.{}(…)->{}", f.module, f.name, f.ret.display()))
                    .unwrap_or_default();
                text(self, s)
            }
            "IsEnum" => {
                let b = self
                    .image
                    .types
                    .get(ti)
                    .map(|t| t.is_enum)
                    .unwrap_or(false);
                Outcome::Value(Val::I(if b { 1 } else { 0 }))
            }
            _ => return None,
        };
        Some(out)
    }

    /// 程序结束前把"还活着"的任务报出来。取消/超时该回收的都回收了，
    /// 有残留就是真漏了——给个能被测试断言的可见信号。
    fn report_live_tasks(&self) {
        let mut live = Vec::new();
        for (i, t) in self.tasks.iter().enumerate() {
            if i as u32 == self.root {
                continue;
            }
            if matches!(
                t.state,
                TaskState::Ready | TaskState::Waiting | TaskState::Running
            ) {
                live.push(format!("func{}#{i}", t.func));
            }
        }
        if !live.is_empty() {
            eprintln!(
                "警告：程序结束时仍有 {} 个任务未结束（疑似泄漏）：{}",
                live.len(),
                live.join(" ")
            );
        }
    }

    /// 请求取消一个任务。取消不是强杀：任务不再被调度，帧与求值栈直接丢掉，
    /// 等它的任务各收到一份 `Err(WinError{1223})`（ERROR_CANCELLED）。
    fn cancel_task(&mut self, id: u32) {
        let idx = id as usize;
        if idx >= self.tasks.len() {
            return;
        }
        if matches!(self.tasks[idx].state, TaskState::Done) {
            return;
        }
        self.tasks[idx].state = TaskState::Cancelled;
        self.tasks[idx].frames.clear();
        self.tasks[idx].stack.clear();
        self.tasks[idx].handlers.clear();
        self.ready.retain(|x| *x != id);
        self.deadlines.retain(|(w, t, _)| *w != id && *t != id);
        // 被取消的也可能是个还在 `Task.Delay` 里睡着的任务：闹钟必须一起撤掉，
        // 否则到点会去“完成”一个已经取消的任务，把 Cancelled 覆写成 Done。
        self.sleepers.retain(|(t, _)| *t != id);
        let waiters = std::mem::take(&mut self.tasks[idx].waiters);
        for w in waiters {
            let wi = w as usize;
            if wi >= self.tasks.len() {
                continue;
            }
            if matches!(self.tasks[wi].state, TaskState::Waiting) {
                let e = self.make_err(1223);
                self.tasks[wi].stack.push(e);
                self.tasks[wi].state = TaskState::Ready;
                self.ready.push_back(w);
            }
        }
    }

    /// 单线程协作式调度：跑当前任务直到它完成或 `await` 让出，再按 FIFO 选下一个。
    /// 结果在任务完成时写进记录，同时唤醒等待它的任务（把结果压到等待者栈上）。
    fn schedule(&mut self) -> Result<Val, String> {
        loop {
            // 先看到点的超时。调度是协作式的，判定点在"任务让出之后的调度时刻"：
            // 挂起点足够密（循环体里有 await）的任务都能被超时打断；
            // 一段不让出的纯计算则由步数上限（看门狗）兜底，不在这里误杀。

            self.fire_expired_deadline();
            match self.run_until_depth(0) {
                Ok(Step::Done(v)) => {
                    let done = self.current;
                    {
                        let t = &mut self.tasks[done as usize];
                        t.state = TaskState::Done;
                        t.result = v;
                    }
                    let waiters = std::mem::take(&mut self.tasks[done as usize].waiters);
                    for w in waiters {
                        if self.tasks[w as usize].state == TaskState::Waiting {
                            // 用 `await … within` 等的任务要的是 Result，取消/超时
                            // 那条路径给的就是 Result；正常完成这里必须对齐包装。
                            let timed = self.deadlines.iter().any(|(ww, t, _)| *ww == w && *t == done);
                            let v = if timed {
                                self.deadlines.retain(|(ww, t, _)| !(*ww == w && *t == done));
                                self.wrap_ret(1, v)
                            } else {
                                v
                            };
                            self.tasks[w as usize].stack.push(v);
                            self.tasks[w as usize].state = TaskState::Ready;
                            self.ready.push_back(w);
                        }
                    }
                    self.save_active();
                    if done == self.root {
                        // "取消后不留活任务"要能被看见：程序退出时把还活着的
                        // 任务报出来（只报告，不改变结果——结果已经定了）。
                        self.report_live_tasks();
                        return Ok(v);
                    }
                }
                Ok(Step::Suspend(target)) => {
                    let cur = self.current;
                    self.tasks[cur as usize].state = TaskState::Waiting;
                    self.tasks[target as usize].waiters.push(cur);
                    self.save_active();
                }
                Err(e) => return Err(e),
            }
            // 选下一个任务。这一层必须是循环：定时器/超时到点会把某个任务
            // 变成 Ready，那时要重新扫一遍就绪队列再决定跑谁；只 `continue`
            // 外层循环会带着"已被 save_active 取空的帧栈"又去 run_until_depth，
            // 报一句很难懂的“帧栈意外为空”。
            #[allow(unused_assignments)]
            let mut chosen: Option<u32> = None;
            loop {
                let mut next = None;
                while let Some(id) = self.ready.pop_front() {
                    if self.tasks[id as usize].state == TaskState::Ready {
                        next = Some(id);
                        break;
                    }
                }
                match next {
                    Some(id) => {
                        chosen = Some(id);
                        break;
                    }
                    None => {
                        // 时间轴：超时表与睡眠表共用一根时间轴。没有就绪任务时，
                        // 先睡到“两表里最近的那个到点时刻”，再按先后处理。
                        // 只在真的无事可做时才睡，所以忙任务不会因为别人设了闹钟而变慢。
                        let next_time = [
                            self.deadlines.iter().map(|(_, _, d)| *d).min(),
                            self.sleepers.iter().map(|(_, d)| *d).min(),
                        ]
                        .into_iter()
                        .flatten()
                        .min();
                        if let Some(t) = next_time {
                            let now = std::time::Instant::now();
                            if t > now {
                                std::thread::sleep(t - now);
                            }
                        }
                        if self.fire_expired_deadline() {
                            continue;
                        }
                        if self.fire_due_sleeper() {
                            continue;
                        }
                        let waiting: Vec<(u32, u32)> = self
                            .tasks
                            .iter()
                            .enumerate()
                            .filter(|(_, t)| t.state == TaskState::Waiting)
                            .map(|(i, t)| (i as u32, t.func))
                            .collect();
                        let detail = waiting
                            .iter()
                            .map(|(id, func)| format!("#{id}(func {func})"))
                            .collect::<Vec<_>>()
                            .join("、");
                        return Err(format!(
                            "调度死锁：{} 个任务互相等待（{detail}），且没有就绪任务可运行",
                            waiting.len()
                        ));
                    }
                }
            }
            if let Some(id) = chosen {
                self.task_switches += 1;
                // 任务重新开始跑，它的超时计时作废。
                self.deadlines.retain(|(w, _, _)| *w != id);
                self.current = id;
                self.tasks[id as usize].state = TaskState::Running;
                self.activate(id);
            }
        }
    }

    /// 执行到帧栈降回 `base` 为止。正常入口用 base=0；`call_value` 用当前帧数，
    /// 这样 deinit 可以同步地、递归地执行，而不会提前结束外层帧。
    fn run_until_depth(&mut self, base: usize) -> Result<Step, String> {
        // 看门狗只抓“一段连续执行里的热循环”：累计步数判死循环会误杀事件驱动程序
        // （一次消息分发几十万步很正常，界面开半小时也该正常活着），所以这段计数在
        // 每次“等下一个事件”返回后清零，`self.steps` 仍记全局总量给报告用。
        let mut epoch: u64 = 0;
        loop {
            if self.frames.len() <= base {
                return self.err("帧栈意外为空".into());
            }
            if epoch > self.max_steps {
                let (fname, fmod) = self
                    .frames
                    .last()
                    .map(|f| f.func)
                    .and_then(|f| self.func(f).ok().map(|c| (c.name.clone(), c.module.clone())))
                    .unwrap_or_else(|| ("?".into(), "?".into()));
                let mut chain: Vec<String> = self
                    .frames
                    .iter()
                    .rev()
                    .take(10)
                    .filter_map(|f| self.func(f.func).ok().map(|c| format!("{}::{}", c.module, c.name)))
                    .collect();
                chain.reverse();
                return self.err(format!(
                    "超过步数上限（疑似死循环）：{}::{}  帧栈：{}",
                    fmod,
                    fname,
                    chain.join(" < ")
                ));
            }
            epoch += 1;
            self.steps += 1;
            // TRYREAP：运行期试删节拍。这里每 REAP_INTERVAL 条指令做一次有界复判，
            // 让“环变成垃圾”在有生之年就能收掉，而不是等某个函数返回。
            if self.heap.reap_due() {
                self.reclaim_ring_candidates();
            }
            self.maybe_sweep_strings();
            let (func, ip) = {
                let f = match self.frames.last() {
                    Some(f) => f,
                    // 帧栈空只有一个原因：调用/返回指令配对被破坏（字节码损坏或编译器 bug）。
                    // 这里曾 unwrap，直接 panic；主循环应当返回错误码，让上层打印诊断而不是崩。
                    None => return self.err("帧栈为空：调用约定被破坏".into()),
                };
                (f.func, f.ip)
            };
            let ins = match self.func(func)?.code.get(ip as usize) {
                Some(i) => i.clone(),
                None => return self.err("指令指针越过函数末尾".into()),
            };
                match self.frames.last_mut() {
                    Some(f) => f.ip = ip + 1,
                    None => return self.err("帧栈为空：调用约定被破坏".into()),
                }
            match ins {
                Instr::Nop => {}
                Instr::Line(line) => {
                    if let Some(frame) = self.frames.last_mut() {
                        if frame.line != line {
                            frame.line = line;
                            let module = self.func(func).map(|f| f.module.clone()).unwrap_or_default();
                            let want = self
                                .debugger
                                .as_mut()
                                .map(|d| d.breakpoint_hit(line, &module))
                                .unwrap_or(false);
                            if want {
                                let snapshot = self.debug_snapshot();
                                let action = self
                                    .debugger
                                    .as_mut()
                                    .map(|d| d.on_line(&snapshot))
                                    .unwrap_or(DebugAction::Continue);
                                if action == DebugAction::Abort {
                                    return self.err("调试会话被中止".into());
                                }
                            }
                        }
                    }
                }
                Instr::ConstI(v) => self.stack.push(Val::I(v)),
                Instr::ConstF(v) => self.stack.push(Val::F(v)),
                Instr::ConstWStr(i) => {
                    // 字面量每次执行都新建：它是"本次新分配的独占串"，
                    // `w"a" + b` 才能按 COW 契约原地追加（str_cow 回归）。
                    // 循环里反复建字面量不会漏——它们由字符串标记清扫回收。
                    let s = self
                        .image
                        .wstrs
                        .get(i as usize)
                        .cloned()
                        .unwrap_or_default();
                    let o = self.alloc_obj(HeapObj::WStr(s));
                    self.stack.push(Val::O(o));
                }
                Instr::ConstStr(i) => {
                    let s = self.image.strs.get(i as usize).cloned().unwrap_or_default();
                    let o = self.alloc_obj(HeapObj::Str(s));
                    self.stack.push(Val::O(o));
                }
                Instr::ConstUnit => self.stack.push(Val::Unit),
                Instr::Load(s) => {
                    let v = self
                        .frames
                        .last()
                        .unwrap()
                        .slots
                        .get(s as usize)
                        .copied()
                        .unwrap_or(Val::Unit);
                    // 槽位仍持有同一个字符串对象 → 栈上这份是别名。
                    self.heap.mark_str_alias(v);
                    self.stack.push(v);
                }
                Instr::Store(s) => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let fr = self.frames.last_mut().unwrap();
                    if (s as usize) < fr.slots.len() {
                        fr.slots[s as usize] = v;
                    }
                    self.stack.push(v);
                }
                Instr::Pop => {
                    self.stack.pop();
                }
                Instr::Dup => {
                    let v = self.stack.last().copied().unwrap_or(Val::Unit);
                    // 栈上多出一份 → 该字符串不再独占。
                    self.heap.mark_str_alias(v);
                    self.stack.push(v);
                }
                Instr::Bin(op) => {
                    let b = self.stack.pop().unwrap_or(Val::Unit);
                    let a = self.stack.pop().unwrap_or(Val::Unit);
                    let v = self.binop(op, a, b)?;
                    self.stack.push(v);
                }
                Instr::Un(op) => {
                    let a = self.stack.pop().unwrap_or(Val::Unit);
                    let v = match (op, a) {
                        (UnOp::Neg, Val::I(v)) => Val::I(v.wrapping_neg()),
                        (UnOp::Neg, Val::F(v)) => Val::F(-v),
                        (UnOp::Not, Val::I(v)) => Val::I(if v == 0 { 1 } else { 0 }),
                        (UnOp::BitNot, Val::I(v)) => Val::I(!v),
                        _ => a,
                    };
                    self.stack.push(v);
                }
                Instr::Jmp(t) => {
                    self.frames.last_mut().unwrap().ip = t;
                }
                Instr::Jz(t) => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    if truthy(v) == 0 {
                        self.frames.last_mut().unwrap().ip = t;
                    }
                }
                Instr::Jnz(t) => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    if truthy(v) != 0 {
                        self.frames.last_mut().unwrap().ip = t;
                    }
                }
                Instr::Call { func, argc } => {
                    let mut args = Vec::new();
                    for _ in 0..argc {
                        args.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    args.reverse();
                    let n = self.func(func)?.locals as usize;
                    let mut slots = vec![Val::Unit; n];
                    for (i, a) in args.into_iter().enumerate() {
                        if i < n {
                            slots[i] = a;
                        }
                    }
                    self.frames.push(Frame { func, ip: 0, slots, line: 0 });
                }
                Instr::CallProj { proj, argc } => {
                    let mut args = Vec::new();
                    for _ in 0..argc {
                        args.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    args.reverse();
                    let p = self
                        .image
                        .projs
                        .get(proj as usize)
                        .cloned()
                        .ok_or_else(|| format!("投影索引 {proj} 越界"))?;
                    // “等下一个事件”是合法的不前进状态：事件循环每转一圈都该重新起算
                    // 死循环看门狗，否则界面跑够几十万步就会被误判。
                    let idle_wait = waits_for_event(&p.name);
                    let pre = if p.abi == "penumbra.reflect" {
                        self.reflect_proj(&p.name, &args)
                    } else {
                        None
                    };
                    let out = match pre {
                        Some(o) => o,
                        None => self.native.call(
                        &p.abi,
                        &p.name,
                        crate::native::CallSpec {
                            args: &args,
                            ret_kind: p.ret_kind,
                            conv: &p.conv,
                            ret_conv: &p.ret_conv,
                        },
                        &mut self.heap,
                        ),
                    };
                    match out {
                        Outcome::Value(v) => {
                            let v = self.wrap_ret(p.ret_kind, v);
                            self.stack.push(v);
                        }                        Outcome::Unit => {
                            let v = self.wrap_unit(p.ret_kind);
                            self.stack.push(v);
                        }
                        Outcome::ErrWin(code) => {
                            let v = self.make_err(code);
                            self.stack.push(v);
                        }
                        Outcome::Fault(f) => {
                            self.unwind(f)?;
                        }
                        Outcome::CallFn(func, cargs) => {
                            let n = self.func(func)?.locals as usize;
                            let mut slots = vec![Val::Unit; n];
                            for (i, a) in cargs.into_iter().enumerate() {
                                if i < n {
                                    slots[i] = a;
                                }
                            }
                            self.frames.push(Frame { func, ip: 0, slots, line: 0 });
                            // 调用返回值（如 LRESULT）在这里被丢弃：分发只关心副作用。
                        }
                    }
                    if idle_wait {
                        epoch = 0;
                    }
                }
                Instr::Spawn { func, argc } => {
                    let mut args = Vec::new();
                    for _ in 0..argc {
                        args.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    args.reverse();
                    let n = self.func(func)?.locals as usize;
                    let mut slots = vec![Val::Unit; n];
                    for (i, a) in args.into_iter().enumerate() {
                        if i < n {
                            slots[i] = a;
                        }
                    }
                    let id = self.tasks.len() as u32;
                    if id > 1_000_000 {
                        return self.err("派生任务数超过上限".into());
                    }
                    self.tasks.push(TaskRec {
                        frames: vec![Frame { func, ip: 0, slots, line: 0 }],
                        stack: Vec::new(),
                        handlers: Vec::new(),
                        state: TaskState::Ready,
                        result: Val::Unit,
                        waiters: Vec::new(),
                        func,
                    });
                    self.ready.push_back(id);
                    self.tasks_spawned += 1;
                    self.stack.push(Val::Task(id));
                }
                Instr::Await => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let id = match v {
                        Val::Task(id) => id,
                        _ => return self.err("await 的操作数不是任务句柄".into()),
                    };
                    if id as usize >= self.tasks.len() {
                        return self.err("await 的任务编号越界".into());
                    }
                    if self.tasks[id as usize].state == TaskState::Done {
                        let r = self.tasks[id as usize].result;
                        self.stack.push(r);
                    } else if self.tasks[id as usize].state == TaskState::Cancelled {
                        // 普通 await 没有"结果类型"可以承载取消：明确报错，
                        // 要区分取消就用 `await … within`（它返回 Result）。
                        return self.err("等待的任务已被取消（用 `await … within` 可拿到 Result）".into());
                    } else if id == self.current {
                        return self.err("任务不能 await 自己".into());
                    } else {
                        // 让出执行权：结果会在任务完成时压到本任务的栈上。
                        return Ok(Step::Suspend(id));
                    }
                }
                Instr::AwaitWithin => {
                    let tv = self.stack.pop().unwrap_or(Val::Unit);
                    let mv = self.stack.pop().unwrap_or(Val::Unit);
                    let id = match tv {
                        Val::Task(id) => id,
                        _ => return self.err("`await … within` 的操作数不是任务句柄".into()),
                    };
                    if id as usize >= self.tasks.len() {
                        return self.err("`await … within` 的任务编号越界".into());
                    }
                    let ms = val_i64(mv).max(0) as u64;
                    if self.tasks[id as usize].state == TaskState::Done {
                        let r = self.tasks[id as usize].result;
                        let ok = self.wrap_ret(1, r);
                        self.stack.push(ok);
                    } else if self.tasks[id as usize].state == TaskState::Cancelled {
                        let e = self.make_err(1223);
                        self.stack.push(e);
                    } else if id == self.current {
                        return self.err("任务不能等待自己".into());
                    } else {
                        let deadline = std::time::Instant::now()
                            + std::time::Duration::from_millis(ms.min(86_400_000));
                        let waiter = self.current;
                        self.deadlines.retain(|(w, _, _)| *w != waiter);
                        self.deadlines.push((waiter, id, deadline));
                        return Ok(Step::Suspend(id));
                    }
                }
                Instr::CancelTask => {
                    let tv = self.stack.pop().unwrap_or(Val::Unit);
                    let id = match tv {
                        Val::Task(id) => id,
                        _ => return self.err("`cancel` 的操作数不是任务句柄".into()),
                    };
                    if id as usize >= self.tasks.len() {
                        return self.err("`cancel` 的任务编号越界".into());
                    }
                    if id == self.current {
                        return self.err("任务不能取消自己".into());
                    }
                    self.cancel_task(id);
                }
                Instr::Ret => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    self.frames.pop();
                    if self.frames.len() <= base {
                        // 返回前把返回值临时放栈上：若返回值本身是环，回收不能把它当孤儿。
                        self.stack.push(v);
                        self.reclaim_ring_candidates();
                        let _ = self.drain_ring_drops(0);
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        return Ok(Step::Done(v));
                    }
                    self.stack.push(v);
                    self.reclaim_ring_candidates();
                    let _ = self.drain_ring_drops(0);
                }
                Instr::NewStruct { ty, n } => {
                    let mut fields = Vec::new();
                    for _ in 0..n {
                        fields.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    fields.reverse();
                    let linked = fields.clone();
                    let o = self.alloc_obj(HeapObj::Struct {
                        ty,
                        fields,
                        dropped: false,
                        rooted: 0,
                        deferred: false,
                    });
                    for v in linked {
                        self.cluster_link_vals(Val::O(o), v);
                    }
                    self.stack.push(Val::O(o));
                }
                Instr::NewEscrow { ty, n, site } => {
                    let mut fields = Vec::new();
                    for _ in 0..n {
                        fields.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    fields.reverse();
                    let linked = fields.clone();
                    let o = self.alloc_obj(HeapObj::Struct {
                        ty,
                        fields,
                        dropped: false,
                        rooted: 0,
                        deferred: false,
                    });
                    self.heap.open_escrow(o, site);
                    for v in linked {
                        self.cluster_link_vals(Val::O(o), v);
                    }
                    self.stack.push(Val::O(o));
                }
                Instr::NewEnum { ty, tag, n } => {
                    let mut fields = Vec::new();
                    for _ in 0..n {
                        fields.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    fields.reverse();
                    let linked = fields.clone();
                    let o = self.alloc_obj(HeapObj::Enum {
                        ty,
                        tag,
                        fields,
                        dropped: false,
                        rooted: 0,
                        deferred: false,
                    });
                    for v in linked {
                        self.cluster_link_vals(Val::O(o), v);
                    }
                    self.stack.push(Val::O(o));
                }
                Instr::NewEscrowEnum { ty, tag, n, site } => {
                    let mut fields = Vec::new();
                    for _ in 0..n {
                        fields.push(self.stack.pop().unwrap_or(Val::Unit));
                    }
                    fields.reverse();
                    let linked = fields.clone();
                    let o = self.alloc_obj(HeapObj::Enum {
                        ty,
                        tag,
                        fields,
                        dropped: false,
                        rooted: 0,
                        deferred: false,
                    });
                    self.heap.open_escrow(o, site);
                    for v in linked {
                        self.cluster_link_vals(Val::O(o), v);
                    }
                    self.stack.push(Val::O(o));
                }
                Instr::GetField(i) => {
                    let o = self.stack.pop().unwrap_or(Val::Unit);
                    let v = self.field_of(o, i);
                    // 字段里仍持有同一个对象 → 取出来的这份是别名。
                    self.heap.mark_str_alias(v);
                    self.stack.push(v);
                }
                Instr::SetField(i) => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let o = self.stack.pop().unwrap_or(Val::Unit);
                    let link = match (o, v) {
                        (Val::O(oid), Val::O(vid)) => Some((oid, vid)),
                        _ => None,
                    };
                    let old = if let Val::O(id) = o {
                        if let Some(HeapObj::Struct { fields, .. }) = self.heap.get_mut(id) {
                            if (i as usize) < fields.len() {
                                Some(std::mem::replace(&mut fields[i as usize], v))
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if let Some((oid, vid)) = link {
                        self.cluster_link_vals(Val::O(oid), Val::O(vid));
                    }
                    if let Some(old) = old {
                        if let (Val::O(oid), Val::O(cid)) = (o, old) {
                            self.heap.note_edge_removed(oid, cid);
                        }
                        self.release_value(old, 0)?;
                    }
                }
                Instr::EnumTag => {
                    let o = self.stack.pop().unwrap_or(Val::Unit);
                    let t = match o {
                        Val::O(id) => match self.heap.get(id) {
                            Some(HeapObj::Enum { tag, .. }) => *tag as i64,
                            _ => 0,
                        },
                        _ => 0,
                    };
                    self.stack.push(Val::I(t));
                }
                Instr::EnumField(i) => {
                    let o = self.stack.pop().unwrap_or(Val::Unit);
                    let v = match o {
                        Val::O(id) => match self.heap.get(id) {
                            Some(HeapObj::Enum { fields, .. }) => {
                                fields.get(i as usize).copied().unwrap_or(Val::Unit)
                            }
                            _ => Val::Unit,
                        },
                        _ => Val::Unit,
                    };
                    self.heap.mark_str_alias(v);
                    self.stack.push(v);
                }
                Instr::Ref => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    match v {
                        Val::O(_) => self.stack.push(v),
                        _ => {
                            let c = self.alloc_obj(HeapObj::Cell(v));
                            self.stack.push(Val::O(c));
                        }
                    }
                }
                Instr::Try => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let (is_err, payload) = match v {
                        Val::O(id) => match self.heap.get(id) {
                            Some(HeapObj::Enum { tag, fields, .. }) => {
                                (*tag == 1, fields.first().copied().unwrap_or(Val::Unit))
                            }
                            _ => (false, v),
                        },
                        _ => (false, v),
                    };
                    if is_err {
                        // `?` 的语义是“当前函数立即返回 Err(载荷)”，不是把载荷裸返回。
                        // 裸返回会让调用方把 WinError 结构当成 Ok 载荷继续用。
                        let ret = self
                            .frames
                            .last()
                            .map(|f| self.image.funcs.get(f.func as usize).map(|c| c.ret.clone()))
                            .unwrap_or(None);
                        let err_val = match ret {
                            Some(crate::ty::Ty::Named(n, _)) if n == "Result" => {
                                let tid = self.image.type_index(&n).unwrap_or(0);
                                let id = self.alloc_obj(HeapObj::Enum {
                                    ty: tid,
                                    tag: 1,
                                    fields: vec![payload],
                                    dropped: false,
                                    rooted: 0,
                                    deferred: false,
                                });
                                Val::O(id)
                            }
                            _ => payload,
                        };
                        self.frames.pop();
                        match self.frames.last_mut() {
                            Some(_) => {
                                self.stack.push(err_val);
                            }
                            None => return Ok(Step::Done(err_val)),
                        }
                    } else {
                        // 载荷仍留在 Result 对象里：取出来的是别名。
                        self.heap.mark_str_alias(payload);
                        self.stack.push(payload);
                    }
                }
                Instr::TryCatch { slot, target } => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let (is_err, payload) = match v {
                        Val::O(id) => match self.heap.get(id) {
                            Some(HeapObj::Enum { tag, fields, .. }) => {
                                (*tag == 1, fields.first().copied().unwrap_or(Val::Unit))
                            }
                            _ => (false, v),
                        },
                        _ => (false, v),
                    };
                    if is_err {
                        let slot = slot as usize;
                        // 载荷同时留在 Result 对象里 → 写进槽位的是别名。
                        self.heap.mark_str_alias(payload);
                        if let Some(f) = self.frames.last_mut() {
                            if slot >= f.slots.len() {
                                f.slots.resize(slot + 1, Val::Unit);
                            }
                            f.slots[slot] = payload;
                            f.ip = target;
                        }
                    } else {
                        self.heap.mark_str_alias(payload);
                        self.stack.push(payload);
                    }
                }
                Instr::Cast(k) => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let out = match (k, v) {
                        // 旧三档语义：0 转向浮点、1 来自浮点、2 截断到 i32。
                        (0, Val::I(x)) => Val::F(x as f64),
                        (0, Val::F(x)) => Val::F(x),
                        (1, Val::F(x)) => Val::I(x as i64),
                        (1, Val::I(x)) => Val::I(x),
                        (2, Val::I(x)) => Val::I((x as i32) as i64),
                        (2, other) => other,
                        // 新编码 `3 + from * 16 + to`：按目标宽度收窄或展宽。
                        // 这里不截断到 32 位——`int`/`uint`/`uintptr` 都是 64 位，
                        // 早先把 int→uint 也走 i32 截断，ticks 与文件长度全被砍掉高 32 位。
                        (k, other) if k >= 3 => cast_scalar(other, (k - 3) / 16, (k - 3) % 16),
                        (_, other) => other,
                    };
                    self.stack.push(out);
                }
                Instr::Builtin { op, aux } => match op {
                    BuiltinOp::Zeroed => {
                        let info = self
                            .image
                            .types
                            .get(aux as usize)
                            .cloned()
                            .unwrap_or_default();
                        let known_handle = [
                            "File",
                            "KernelObject",
                            "Window",
                            "Module",
                            "Pseudo",
                            "Icon",
                            "Cursor",
                            "Brush",
                            "Menu",
                        ]
                        .contains(&info.name.as_str());
                        let zero = if known_handle {
                            let o = self.alloc_obj(HeapObj::Handle {
                                native: 0,
                                kind: info.name.clone(),
                                abi: "kernel32".into(),
                                closed: true, refs: 1,
                            });
                            Val::O(o)
                        } else if info.is_enum {
                            let o = self.alloc_obj(HeapObj::Enum {
                                ty: aux,
                                tag: 0,
                                fields: Vec::new(),
                                dropped: false,
                                rooted: 0,
                                deferred: false,
                            });
                            Val::O(o)
                        } else {
                            let fields = vec![Val::I(0); info.fields as usize];
                            let o = self.alloc_obj(HeapObj::Struct {
                                ty: aux,
                                fields,
                                dropped: false,
                                rooted: 0,
                                deferred: false,
                            });
                            Val::O(o)
                        };
                        self.stack.push(zero);
                    }
                    BuiltinOp::NullHandle => {
                        let o = self.alloc_obj(HeapObj::Handle {
                            native: -1,
                            kind: "KernelObject".into(),
                            abi: "kernel32".into(),
                            closed: false, refs: 1,
                        });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::WithCapacity => {
                        let _cap = match self.stack.pop() {
                            Some(Val::I(c)) => c,
                            _ => 0,
                        };
                        let o = self.alloc_obj(HeapObj::Buffer { data: Vec::new() });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::Callback => {
                        // 函数值只作为“函数索引”的整数存进函数指针字段；VM 不做间接调用。
                        self.stack.push(Val::I(aux as i64));
                    }
                    BuiltinOp::Upgrade => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        // 先只取目标 id：下面的“还活着吗”要走可达性遍历，
                        // 不能在借用 `self.heap` 的 match 里调用。
                        let target_id = match v {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::Weak { id: t, gen }) if *t != u32::MAX => {
                                    // 代数不符：那格已经住进别的对象了，视同目标已死。
                                    if self.heap.gen_of(*t) == *gen {
                                        Some(*t)
                                    } else {
                                        None
                                    }
                                }
                                _ => None,
                            },
                            _ => None,
                        };
                        let target = match target_id {
                            Some(t) if self.weak_upgrade_alive(t) => Some(t),
                            _ => None,
                        };
                        // upgrade 必须重新增加强计数；否则 Option<Retained<T>> 在出口
                        // Release 时会把别人仍持有的 COM 对象提前减到 0。
                        if let Some(t) = target {
                            self.retained_clone(Val::O(t))?;
                        }
                        let opt_tid = self.image.type_index("Option").unwrap_or(0);
                        let o = match target {
                            Some(t) => self.alloc_obj(HeapObj::Enum {
                                ty: opt_tid,
                                tag: 1,
                                fields: vec![Val::O(t)],
                                dropped: false,
                                rooted: 0,
                                deferred: false,
                            }),
                            None => self.alloc_obj(HeapObj::Enum {
                                ty: opt_tid,
                                tag: 0,
                                fields: Vec::new(),
                                dropped: false,
                                rooted: 0,
                                deferred: false,
                            }),
                        };
                        self.stack.push(Val::O(o));
                    }
                    // `Task.Delay(ms)`：造一个“只在时间轴上存在”的任务。
                    // 它没有帧、没有函数体，永远不进就绪队列；调度器在 sleepers 表里
                    // 给它记一个到点时刻，到点直接 complete_task 成 `()`。
                    // 这样 `await Task.Delay(50)` 的写法就和普通 await 完全一致，
                    // 不需要为“睡觉”再造一条语句。
                    BuiltinOp::TaskDelay => {
                        let ms = match self.stack.pop() {
                            Some(v) => val_i64(v).max(0) as u64,
                            _ => 0,
                        };
                        let id = self.tasks.len() as u32;
                        self.tasks.push(TaskRec {
                            frames: Vec::new(),
                            stack: Vec::new(),
                            handlers: Vec::new(),
                            state: TaskState::Waiting,
                            result: Val::Unit,
                            waiters: Vec::new(),
                            // 定时器任务没有对应函数；诊断里用 u32::MAX 表示“不在函数里”。
                            func: u32::MAX,
                        });
                        let wake = std::time::Instant::now()
                            + std::time::Duration::from_millis(ms.min(86_400_000));
                        self.sleepers.push((id, wake));
                        self.tasks_spawned += 1;
                        self.stack.push(Val::Task(id));
                    }
                    BuiltinOp::RetainedDowngrade => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let target = match v {
                            Val::O(id) => id,
                            _ => u32::MAX,
                        };
                        // 记下目标此刻的代数：槽位以后被复用时，这个弱引用就自动失效。
                        let gen = self.heap.gen_of(target);
                        let o = self.alloc_obj(HeapObj::Weak { id: target, gen });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ValueToWStr => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let units = self.heap.units(v);
                        let o = self.alloc_obj(HeapObj::WStr(units));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ValueConcat => {
                        let b = self.stack.pop().unwrap_or(Val::Unit);
                        let a = self.stack.pop().unwrap_or(Val::Unit);
                        let o = self.concat_strings(a, b);
                        self.stack.push(o);
                    }
                    BuiltinOp::StrAppend => {
                        let b = self.stack.pop().unwrap_or(Val::Unit);
                        // 把目标槽里的值**取走**（不是 load）：槽位清空后，
                        // 这份缓冲若没有别的持有者就可以原地追加，循环里摊还 O(1)。
                        let a = {
                            let fr = self.frames.last_mut().unwrap();
                            match fr.slots.get_mut(aux as usize) {
                                Some(slot) => std::mem::replace(slot, Val::Unit),
                                None => Val::Unit,
                            }
                        };
                        let o = self.concat_strings(a, b);
                        self.stack.push(o);
                    }
                    BuiltinOp::StrLength => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let n = self.heap.units(v).len() as i64;
                        self.stack.push(Val::I(n));
                    }
                    BuiltinOp::StrIsEmpty => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let n = self.heap.units(v).is_empty();
                        self.stack.push(Val::I(if n { 1 } else { 0 }));
                    }
                    BuiltinOp::StrContains => {
                        let needle = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let hay = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let found = needle.is_empty()
                            || hay.windows(needle.len()).any(|w| w == needle.as_slice());
                        self.stack.push(Val::I(if found { 1 } else { 0 }));
                    }
                    BuiltinOp::StrStartsWith => {
                        let prefix = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let hay = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let found = hay.starts_with(prefix.as_slice());
                        self.stack.push(Val::I(if found { 1 } else { 0 }));
                    }
                    BuiltinOp::StrEndsWith => {
                        let suffix = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let hay = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let found = hay.ends_with(suffix.as_slice());
                        self.stack.push(Val::I(if found { 1 } else { 0 }));
                    }
                    BuiltinOp::StrIndexOf => {
                        let needle = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let hay = self.heap.units(self.stack.pop().unwrap_or(Val::Unit));
                        let pos = if needle.is_empty() {
                            0
                        } else {
                            hay.windows(needle.len())
                                .position(|w| w == needle.as_slice())
                                .map(|p| p as i64)
                                .unwrap_or(-1)
                        };
                        self.stack.push(Val::I(pos));
                    }
                    BuiltinOp::StrSubstring => {
                        let len = self.stack.pop().unwrap_or(Val::I(0));
                        let start = self.stack.pop().unwrap_or(Val::I(0));
                        let recv = self.stack.pop().unwrap_or(Val::Unit);
                        let units = self.heap.units(recv);
                        let len_i = val_i64(len);
                        let start_i = val_i64(start);
                        let s = start_i.max(0) as usize;
                        let e = if len_i < 0 {
                            units.len()
                        } else {
                            (s.saturating_add(len_i as usize)).min(units.len())
                        };
                        let out = if s <= e && s <= units.len() {
                            units.get(s..e).unwrap_or(&[]).to_vec()
                        } else {
                            Vec::new()
                        };
                        let o = self.alloc_obj(HeapObj::WStr(out));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::StrToUpper
                    | BuiltinOp::StrToLower
                    | BuiltinOp::StrTrim
                    | BuiltinOp::StrToString => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let text = self.heap.text(v);
                        let out = match op {
                            BuiltinOp::StrToUpper => text.to_uppercase(),
                            BuiltinOp::StrToLower => text.to_lowercase(),
                            BuiltinOp::StrTrim => text.trim().to_string(),
                            _ => text,
                        };
                        let o = self.alloc_obj(HeapObj::WStr(out.encode_utf16().collect()));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ListNew => {
                        let o = self.alloc_obj(HeapObj::List {
                            items: Vec::new(),
                            dropped: false,
                        });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ListAdd => {
                        let val = self.stack.pop().unwrap_or(Val::Unit);
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        if let Val::O(id) = list {
                            if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                                items.push(val);
                            }
                            self.cluster_link_vals(list, val);
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListGet => {
                        let idx = val_i64(self.stack.pop().unwrap_or(Val::I(0)));
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let len = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => Some(items.len()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let Some(len) = len else {
                            return self.err("List.Get 的接收者不是 List".into());
                        };
                        if idx < 0 || idx as usize >= len {
                            return self.err(format!(
                                "List.Get 下标越界：{idx}，长度 {len}"
                            ));
                        }
                        let v = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => {
                                    items[idx as usize]
                                }
                                _ => Val::Unit,
                            }
                        } else {
                            Val::Unit
                        };
                        self.heap.mark_str_alias(v);
                        self.stack.push(v);
                    }
                    BuiltinOp::ListSet => {
                        let val = self.stack.pop().unwrap_or(Val::Unit);
                        let idx = val_i64(self.stack.pop().unwrap_or(Val::I(0)));
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let len = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => Some(items.len()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let Some(len) = len else {
                            return self.err("List.Set 的接收者不是 List".into());
                        };
                        if idx < 0 || idx as usize >= len {
                            return self.err(format!(
                                "List.Set 下标越界：{idx}，长度 {len}"
                            ));
                        }
                        let old = if let Val::O(id) = list {
                            if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                                Some(std::mem::replace(&mut items[idx as usize], val))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(v) = old {
                            if let (Val::O(lid), Val::O(cid)) = (list, v) {
                                self.heap.note_edge_removed(lid, cid);
                            }
                            self.release_value(v, 0)?;
                        }
                        self.cluster_link_vals(list, val);
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListGetOrDefault => {
                        let fallback = self.stack.pop().unwrap_or(Val::Unit);
                        let idx = val_i64(self.stack.pop().unwrap_or(Val::I(0)));
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let v = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => {
                                    if idx >= 0 && (idx as usize) < items.len() {
                                        items[idx as usize]
                                    } else {
                                        fallback
                                    }
                                }
                                _ => fallback,
                            }
                        } else {
                            fallback
                        };
                        self.heap.mark_str_alias(v);
                        self.stack.push(v);
                    }
                    BuiltinOp::ListCount => {
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let n = match list {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => items.len(),
                                _ => 0,
                            },
                            _ => 0,
                        };
                        self.stack.push(Val::I(n as i64));
                    }
                    BuiltinOp::ListIsEmpty => {
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let empty = match list {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => items.is_empty(),
                                _ => true,
                            },
                            _ => true,
                        };
                        self.stack.push(Val::I(if empty { 1 } else { 0 }));
                    }
                    BuiltinOp::ListContains | BuiltinOp::ListIndexOf => {
                        let needle = self.stack.pop().unwrap_or(Val::Unit);
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let pos = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => {
                                    items.iter().position(|v| self.val_eq(*v, needle))
                                }
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let n = match op {
                            BuiltinOp::ListContains => {
                                if pos.is_some() {
                                    1
                                } else {
                                    0
                                }
                            }
                            _ => pos.map(|p| p as i64).unwrap_or(-1),
                        };
                        self.stack.push(Val::I(n));
                    }
                    BuiltinOp::ListRemoveAt => {
                        let idx = val_i64(self.stack.pop().unwrap_or(Val::I(0)));
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let len = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => Some(items.len()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let Some(len) = len else {
                            return self.err("List.RemoveAt 的接收者不是 List".into());
                        };
                        if idx < 0 || idx as usize >= len {
                            return self.err(format!(
                                "List.RemoveAt 下标越界：{idx}，长度 {len}"
                            ));
                        }
                        let removed = if let Val::O(id) = list {
                            if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                                Some(items.remove(idx as usize))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(v) = removed {
                            if let (Val::O(lid), Val::O(cid)) = (list, v) {
                                self.heap.note_edge_removed(lid, cid);
                            }
                            self.release_value(v, 0)?;
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListInsert => {
                        let val = self.stack.pop().unwrap_or(Val::Unit);
                        let idx = val_i64(self.stack.pop().unwrap_or(Val::I(0)));
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let len = if let Val::O(id) = list {
                            match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => Some(items.len()),
                                _ => None,
                            }
                        } else {
                            None
                        };
                        let Some(len) = len else {
                            return self.err("List.Insert 的接收者不是 List".into());
                        };
                        if idx < 0 || idx as usize > len {
                            return self.err(format!(
                                "List.Insert 下标越界：{idx}，长度 {len}（允许 0..={len}）"
                            ));
                        }
                        if let Val::O(id) = list {
                            if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                                items.insert(idx as usize, val);
                            }
                            self.cluster_link_vals(list, val);
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListClear => {
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let items = if let Val::O(id) = list {
                            if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                                std::mem::take(items)
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        };
                        for v in items {
                            if let (Val::O(lid), Val::O(cid)) = (list, v) {
                                self.heap.note_edge_removed(lid, cid);
                            }
                            self.release_value(v, 0)?;
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListSort => {
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let Val::O(id) = list else {
                            return self.err("List.SortInts 的接收者不是 List".into());
                        };
                        let mut ints = match self.heap.get(id) {
                            Some(HeapObj::List { items, .. }) => {
                                let mut out = Vec::with_capacity(items.len());
                                for v in items {
                                    match v {
                                        Val::I(n) => out.push(*n),
                                        _ => {
                                            return self.err(
                                                "List.SortInts 只能排序 List<int>".into(),
                                            )
                                        }
                                    }
                                }
                                out
                            }
                            _ => return self.err("List.SortInts 的接收者不是 List".into()),
                        };
                        ints.sort_unstable();
                        if let Some(HeapObj::List { items, .. }) = self.heap.get_mut(id) {
                            for (slot, n) in items.iter_mut().zip(ints) {
                                *slot = Val::I(n);
                            }
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::ListDistinct => {
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let Val::O(id) = list else {
                            return self.err("List.DistinctInts 的接收者不是 List".into());
                        };
                        let items = match self.heap.get(id) {
                            Some(HeapObj::List { items, .. }) => items.clone(),
                            _ => return self.err("List.DistinctInts 的接收者不是 List".into()),
                        };
                        let mut seen = std::collections::HashSet::new();
                        let mut out = Vec::with_capacity(items.len());
                        for v in items {
                            let Val::I(n) = v else {
                                return self.err(
                                    "List.DistinctInts 只能处理 List<int>".into(),
                                );
                            };
                            if seen.insert(n) {
                                out.push(v);
                            }
                        }
                        let o = self.alloc_obj(HeapObj::List {
                            items: out,
                            dropped: false,
                        });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ListJoinInts => {
                        let sep = self.stack.pop().unwrap_or(Val::Unit);
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let sep_units = match sep {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::WStr(units)) => units.clone(),
                                _ => return self.err("List.JoinInts 的分隔符不是 WStr".into()),
                            },
                            _ => return self.err("List.JoinInts 的分隔符不是 WStr".into()),
                        };
                        let items = match list {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => items.clone(),
                                _ => return self.err("List.JoinInts 的接收者不是 List".into()),
                            },
                            _ => return self.err("List.JoinInts 的接收者不是 List".into()),
                        };
                        let mut units: Vec<u16> = Vec::new();
                        for (i, v) in items.iter().enumerate() {
                            let Val::I(n) = v else {
                                return self.err("List.JoinInts 只能处理 List<int>".into());
                            };
                            if i > 0 {
                                units.extend_from_slice(&sep_units);
                            }
                            units.extend(n.to_string().encode_utf16());
                        }
                        let o = self.alloc_obj(HeapObj::WStr(units));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::ListJoinStrings => {
                        let sep = self.stack.pop().unwrap_or(Val::Unit);
                        let list = self.stack.pop().unwrap_or(Val::Unit);
                        let sep_units = match sep {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::WStr(units)) => units.clone(),
                                _ => return self.err("List.JoinStrings 的分隔符不是 WStr".into()),
                            },
                            _ => return self.err("List.JoinStrings 的分隔符不是 WStr".into()),
                        };
                        let items = match list {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::List { items, .. }) => items.clone(),
                                _ => return self.err("List.JoinStrings 的接收者不是 List".into()),
                            },
                            _ => return self.err("List.JoinStrings 的接收者不是 List".into()),
                        };
                        let mut units: Vec<u16> = Vec::new();
                        for (i, v) in items.iter().enumerate() {
                            let Val::O(id) = v else {
                                return self.err("List.JoinStrings 只能处理 List<WStr>".into());
                            };
                            let Some(HeapObj::WStr(part)) = self.heap.get(*id) else {
                                return self.err("List.JoinStrings 只能处理 List<WStr>".into());
                            };
                            if i > 0 {
                                units.extend_from_slice(&sep_units);
                            }
                            units.extend_from_slice(part);
                        }
                        let o = self.alloc_obj(HeapObj::WStr(units));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::DictNew => {
                        let o = self.alloc_obj(HeapObj::Dict {
                            entries: Vec::new(),
                            index: HashMap::new(),
                            dropped: false,
                        });
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::DictPut => {
                        let val = self.stack.pop().unwrap_or(Val::Unit);
                        let key = self.stack.pop().unwrap_or(Val::Unit);
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let key_index = self.dict_index_key(key);
                        let pos = if let Val::O(id) = dict {
                            self.dict_lookup_index(id, key)
                        } else {
                            None
                        };
                        let old = if let Val::O(id) = dict {
                            if let Some(HeapObj::Dict { entries, index, .. }) =
                                self.heap.get_mut(id)
                            {
                                match pos {
                                    Some(p) => {
                                        if let Some(k) = &key_index {
                                            index.insert(k.clone(), p);
                                        }
                                        Some(std::mem::replace(&mut entries[p].1, val))
                                    }
                                    None => {
                                        let p = entries.len();
                                        entries.push((key, val));
                                        if let Some(k) = &key_index {
                                            index.insert(k.clone(), p);
                                        }
                                        None
                                    }
                                }
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Some(v) = old {
                            if let (Val::O(did), Val::O(cid)) = (dict, v) {
                                self.heap.note_edge_removed(did, cid);
                            }
                            self.release_value(v, 0)?;
                        }
                        self.cluster_link_vals(dict, key);
                        self.cluster_link_vals(dict, val);
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::DictGet | BuiltinOp::DictGetOrDefault => {
                        let fallback = if matches!(op, BuiltinOp::DictGetOrDefault) {
                            self.stack.pop().unwrap_or(Val::Unit)
                        } else {
                            Val::Unit
                        };
                        let key = self.stack.pop().unwrap_or(Val::Unit);
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let found = if let Val::O(id) = dict {
                            match self.dict_lookup_index(id, key) {
                                Some(p) => match self.heap.get(id) {
                                    Some(HeapObj::Dict { entries, .. }) => {
                                        entries.get(p).map(|(_, v)| *v)
                                    }
                                    _ => None,
                                },
                                None => None,
                            }
                        } else {
                            None
                        };
                        if matches!(op, BuiltinOp::DictGetOrDefault) {
                            let v = found.unwrap_or(fallback);
                            self.heap.mark_str_alias(v);
                            self.stack.push(v);
                        } else {
                            // 取出到 Option 里：字典仍持有同一个对象 → 打别名。
                            if let Some(v) = found {
                                self.heap.mark_str_alias(v);
                            }
                            let tid = self.image.type_index("Option").unwrap_or(0);
                            let o = match found {
                                Some(v) => self.alloc_obj(HeapObj::Enum {
                                    ty: tid,
                                    tag: 1,
                                    fields: vec![v],
                                    dropped: false,
                                    rooted: 0,
                                    deferred: false,
                                }),
                                None => self.alloc_obj(HeapObj::Enum {
                                    ty: tid,
                                    tag: 0,
                                    fields: Vec::new(),
                                    dropped: false,
                                    rooted: 0,
                                    deferred: false,
                                }),
                            };
                            self.stack.push(Val::O(o));
                        }
                    }
                    BuiltinOp::DictContainsKey => {
                        let key = self.stack.pop().unwrap_or(Val::Unit);
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let found = match dict {
                            Val::O(id) => self.dict_lookup_index(id, key).is_some(),
                            _ => false,
                        };
                        self.stack.push(Val::I(if found { 1 } else { 0 }));
                    }
                    BuiltinOp::DictRemove => {
                        let key = self.stack.pop().unwrap_or(Val::Unit);
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let pos = if let Val::O(id) = dict {
                            self.dict_lookup_index(id, key)
                        } else {
                            None
                        };
                        let removed = if let (Val::O(id), Some(p)) = (dict, pos) {
                            if let Some(HeapObj::Dict { entries, index, .. }) =
                                self.heap.get_mut(id)
                            {
                                index.clear();
                                Some(entries.remove(p))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Val::O(id) = dict {
                            self.dict_rebuild_index(id);
                        }
                        if let Some((k, v)) = removed {
                            if let Val::O(did) = dict {
                                if let Val::O(cid) = k {
                                    self.heap.note_edge_removed(did, cid);
                                }
                                if let Val::O(cid) = v {
                                    self.heap.note_edge_removed(did, cid);
                                }
                            }
                            self.release_value(k, 0)?;
                            self.release_value(v, 0)?;
                            self.stack.push(Val::I(1));
                        } else {
                            self.stack.push(Val::I(0));
                        }
                    }
                    BuiltinOp::DictCount => {
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let n = match dict {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::Dict { entries, .. }) => entries.len(),
                                _ => 0,
                            },
                            _ => 0,
                        };
                        self.stack.push(Val::I(n as i64));
                    }
                    BuiltinOp::DictIsEmpty => {
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let empty = match dict {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::Dict { entries, .. }) => entries.is_empty(),
                                _ => true,
                            },
                            _ => true,
                        };
                        self.stack.push(Val::I(if empty { 1 } else { 0 }));
                    }
                    BuiltinOp::DictClear => {
                        let dict = self.stack.pop().unwrap_or(Val::Unit);
                        let entries = if let Val::O(id) = dict {
                            if let Some(HeapObj::Dict {
                                entries, index, ..
                            }) = self.heap.get_mut(id)
                            {
                                index.clear();
                                std::mem::take(entries)
                            } else {
                                Vec::new()
                            }
                        } else {
                            Vec::new()
                        };
                        for (k, v) in entries {
                            if let Val::O(did) = dict {
                                if let Val::O(cid) = k {
                                    self.heap.note_edge_removed(did, cid);
                                }
                                if let Val::O(cid) = v {
                                    self.heap.note_edge_removed(did, cid);
                                }
                            }
                            self.release_value(k, 0)?;
                            self.release_value(v, 0)?;
                        }
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::Noop => self.stack.push(Val::Unit),
                    BuiltinOp::RootPin => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let r = self.root_pin(v)?;
                        self.stack.push(r);
                    }
                    BuiltinOp::RootUnpin => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        self.root_unpin(v)?;
                        self.stack.push(Val::Unit);
                    }
                    BuiltinOp::RootRaw => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let n = match v {
                            Val::O(id) => id as i64,
                            _ => 0,
                        };
                        self.stack.push(Val::I(n));
                    }
                    BuiltinOp::Clone => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let c = self.clone_value(v)?;
                        self.stack.push(c);
                    }
                    BuiltinOp::PtrOf => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        // VM 没有裸内存：`Ptr<T>` 落在"受管缓冲 + 偏移视图"上。
                        // `Ptr.of(x)` 得到一格缓冲，`Ptr.new(n)` 得到 n 格；
                        // `at`/`add` 在同一缓冲上移动偏移，越界当场报错。
                        let buf = self.alloc_obj(HeapObj::PtrBuf {
                            cells: vec![v],
                            views: 1,
                        });
                        let view = self.alloc_obj(HeapObj::PtrView { buf, off: 0 });
                        self.stack.push(Val::O(view));
                    }
                    BuiltinOp::PtrNew => {
                        let n = match self.stack.pop().unwrap_or(Val::Unit) {
                            Val::I(i) => i.max(0) as usize,
                            _ => 0,
                        };
                        if n == 0 {
                            // 零长度 = 空指针：`is_null` 为真，任何读写都报错。
                            self.stack.push(Val::Unit);
                        } else {
                            let buf = self.alloc_obj(HeapObj::PtrBuf {
                                cells: vec![Val::Unit; n],
                                views: 1,
                            });
                            let view = self.alloc_obj(HeapObj::PtrView { buf, off: 0 });
                            self.stack.push(Val::O(view));
                        }
                    }
                    BuiltinOp::PtrRead => {
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        let v = match self.ptr_slot(p, 0)? {
                            Some(v) => v,
                            None => Val::Unit,
                        };
                        self.stack.push(v);
                    }
                    BuiltinOp::PtrWrite => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        let (buf, off) = self.ptr_view(p)?;
                        if let Some(HeapObj::PtrBuf { cells, .. }) = self.heap.get_mut(buf) {
                            if let Some(slot) = cells.get_mut(off) {
                                *slot = v;
                            }
                        }
                    }
                    BuiltinOp::PtrAt => {
                        let idx = match self.stack.pop().unwrap_or(Val::Unit) {
                            Val::I(i) => i,
                            _ => 0,
                        };
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        let v = self.ptr_slot(p, idx)?;
                        self.stack.push(v.unwrap_or(Val::Unit));
                    }
                    BuiltinOp::PtrAdd => {
                        let n = match self.stack.pop().unwrap_or(Val::Unit) {
                            Val::I(i) => i,
                            _ => 0,
                        };
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        let (buf, off) = self.ptr_view(p)?;
                        let len = match self.heap.get(buf) {
                            Some(HeapObj::PtrBuf { cells, .. }) => cells.len(),
                            _ => 0,
                        };
                        let next = off as i64 + n;
                        if next < 0 || next > len as i64 {
                            return Err(format!(
                                "Ptr.add({n}) 越界：当前偏移 {off}，缓冲 {len} 格"
                            ));
                        }
                        if let Some(HeapObj::PtrBuf { views, .. }) = self.heap.get_mut(buf) {
                            *views += 1;
                        }
                        let view = self.alloc_obj(HeapObj::PtrView {
                            buf,
                            off: next as usize,
                        });
                        self.stack.push(Val::O(view));
                    }
                    BuiltinOp::PtrIsNull => {
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        let is_null = matches!(p, Val::Unit);
                        self.stack.push(Val::I(if is_null { 1 } else { 0 }));
                    }
                    BuiltinOp::PtrAddr => {
                        let p = self.stack.pop().unwrap_or(Val::Unit);
                        // 没有真实地址：把"缓冲号 + 偏移"编码成一个稳定的整数，
                        // 只用于日志与断言，不能当真地址去解引用。
                        let addr = match self.ptr_view(p) {
                            Ok((buf, off)) => (buf as i64) * 1_000_000 + off as i64,
                            Err(_) => 0,
                        };
                        self.stack.push(Val::I(addr));
                    }
                    BuiltinOp::RetainedClone => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        self.retained_clone(v)?;
                        self.stack.push(v);
                    }
                    BuiltinOp::PinnedNew => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let o = self.alloc_obj(HeapObj::Pinned {
                            target: v,
                            released: false,
                        });
                        self.native
                            .log
                            .push(format!("pin.new target={v:?} addr=#{o}"));
                        self.stack.push(Val::O(o));
                    }
                    BuiltinOp::PinnedRaw => {
                        let v = self.stack.pop().unwrap_or(Val::Unit);
                        let n = match v {
                            Val::O(id) => match self.heap.get(id) {
                                Some(HeapObj::Pinned {
                                    target: Val::O(t), ..
                                }) => *t as i64,
                                _ => 0,
                            },
                            _ => 0,
                        };
                        self.stack.push(Val::I(n));
                    }
                },
                Instr::GuardBegin(t) => {
                    let frame = self.frames.len() - 1;
                    let stack_len = self.stack.len();
                    self.handlers.push(Handler {
                        frame,
                        ip: t,
                        stack_len,
                    });
                }
                Instr::GuardEnd => {
                    self.handlers.pop();
                }
                Instr::CloseSlot(s) => {
                    let v = self
                        .frames
                        .last()
                        .unwrap()
                        .slots
                        .get(s as usize)
                        .copied()
                        .unwrap_or(Val::Unit);
                    if let Val::O(id) = v {
                        if matches!(self.heap.get(id), Some(HeapObj::Handle { .. })) {
                            self.native.close(&mut self.heap, v);
                            self.closes.push(format!("s{s}"));
                        }
                    }
                }
                Instr::DropSlot(s) => {
                    // 先清空槽位再做“最后持有者”核对：槽位自己不能算作自己的所有者。
                    let v = {
                        let fr = self.frames.last_mut().unwrap();
                        let v = fr.slots.get(s as usize).copied().unwrap_or(Val::Unit);
                        if (s as usize) < fr.slots.len() {
                            fr.slots[s as usize] = Val::Unit;
                        }
                        v
                    };
                    if !matches!(v, Val::Unit | Val::I(_) | Val::F(_)) {
                        self.release_value(v, 0)?;
                        self.closes.push(format!("d{s}"));
                    }
                }
                Instr::DropSlotTrusted(s) => {
                    // 线性值：静态保证唯一所有者，清空槽位后直接析构，跳过全堆核对。
                    let v = {
                        let fr = self.frames.last_mut().unwrap();
                        let v = fr.slots.get(s as usize).copied().unwrap_or(Val::Unit);
                        if (s as usize) < fr.slots.len() {
                            fr.slots[s as usize] = Val::Unit;
                        }
                        v
                    };
                    if !matches!(v, Val::Unit | Val::I(_) | Val::F(_)) {
                        self.release_value_trusted(v, 0)?;
                        self.closes.push(format!("dt{s}"));
                    }
                }
                Instr::Raise => {
                    let v = self.stack.pop().unwrap_or(Val::Unit);
                    let f = match v {
                        Val::O(id) => match self.heap.get(id) {
                            Some(HeapObj::Fault(fl)) => fl.clone(),
                            _ => FaultVal::Aborted,
                        },
                        _ => FaultVal::Aborted,
                    };
                    self.unwind(f)?;
                }
            }
        }
    }

    /// 同步调用一个本语言函数（deinit 用）。调用结束后恢复操作数栈，
    /// 因此可以嵌在 `drop.slot` 的指令处理中间递归执行。
    fn call_value(&mut self, func: u32, args: Vec<Val>) -> Result<Val, String> {
        let n = self.func(func)?.locals as usize;
        let mut slots = vec![Val::Unit; n];
        for (i, a) in args.into_iter().enumerate() {
            if i < n {
                slots[i] = a;
            }
        }
        let base = self.frames.len();
        let stack_len = self.stack.len();
        self.frames.push(Frame { func, ip: 0, slots, line: 0 });
        let r = self.run_until_depth(base);
        self.stack.truncate(stack_len);
        match r? {
            Step::Done(v) => Ok(v),
            Step::Suspend(_) => Err("await 不能出现在 deinit / 析构路径里".into()),
        }
    }

    /// 把 `Ptr<T>` 值解析成（缓冲对象号，偏移）。空指针（Unit）报错，
    /// 让"忘了判空就解引用"在运行期当场停下，而不是读到垃圾。
    fn ptr_view(&self, p: Val) -> Result<(u32, usize), String> {
        match p {
            Val::O(id) => match self.heap.get(id) {
                Some(HeapObj::PtrView { buf, off }) => Ok((*buf, *off)),
                // 兼容旧形态：一格单元格当成 1 格缓冲。
                Some(HeapObj::Cell(_)) => Ok((id, 0)),
                _ => Err("Ptr 期望一个指针值，得到的是别的对象".into()),
            },
            _ => Err("空指针：先判 is_null，再读写".into()),
        }
    }

    /// 按下标取一格（`off + idx`），越界报错。
    fn ptr_slot(&self, p: Val, idx: i64) -> Result<Option<Val>, String> {
        let (buf, off) = self.ptr_view(p)?;
        match self.heap.get(buf) {
            Some(HeapObj::PtrBuf { cells, .. }) => {
                let at = off as i64 + idx;
                if at < 0 || at as usize >= cells.len() {
                    return Err(format!(
                        "Ptr 下标越界：访问 {at}，缓冲只有 {} 格",
                        cells.len()
                    ));
                }
                Ok(Some(cells[at as usize]))
            }
            Some(HeapObj::Cell(v)) => {
                if idx == 0 {
                    Ok(Some(*v))
                } else {
                    Err(format!("Ptr 只有一格，访问下标 {idx} 越界"))
                }
            }
            _ => Err("Ptr 指向的缓冲已失效".into()),
        }
    }

    /// 分配对象并写入“是否可能成环”的类型事实。
    /// 线性/唯一聚合不进环簇；List/Dict 因泛型擦除暂按共享处理。
    fn alloc_obj(&mut self, o: HeapObj) -> u32 {
        let capable = match &o {
            HeapObj::Struct { ty, .. } | HeapObj::Enum { ty, .. } => self
                .image
                .types
                .get(*ty as usize)
                .map(|t| {
                    !t.linear
                        && (t.flags & crate::bytecode::VF_CYCLE != 0
                            || t.flags & crate::bytecode::VF_OPAQUE != 0)
                })
                .unwrap_or(true),
            HeapObj::List { .. } | HeapObj::Dict { .. } => true,
            _ => false,
        };
        let id = self.heap.alloc(o);
        self.heap.set_cycle_capable(id, capable);
        id
    }

    fn cluster_link_vals(&mut self, a: Val, b: Val) {
        if let (Val::O(x), Val::O(y)) = (a, b) {
            if self.heap.clusterable(x) && self.heap.clusterable(y) {
                self.heap.cluster_link(x, y);
            }
        }
    }

    fn obj_dead(&self, id: u32) -> bool {
        match self.heap.get(id) {
            Some(HeapObj::Struct { dropped, .. })
            | Some(HeapObj::Enum { dropped, .. })
            | Some(HeapObj::List { dropped, .. })
            | Some(HeapObj::Dict { dropped, .. }) => *dropped,
            Some(HeapObj::ComObject { released, .. }) => *released,
            Some(HeapObj::Root { released, .. }) | Some(HeapObj::Pinned { released, .. }) => {
                *released
            }
            Some(HeapObj::Handle { closed, .. }) => *closed,
            _ => false,
        }
    }

    /// 列出一个聚合对象的全部强引用孩子；叶子对象没有孩子。
    fn strong_children(&self, id: u32) -> Vec<u32> {
        let mut out = Vec::new();
        let mut push = |v: Val| {
            if let Val::O(x) = v {
                out.push(x);
            }
        };
        match self.heap.get(id) {
            Some(HeapObj::Struct { fields, .. }) | Some(HeapObj::Enum { fields, .. }) => {
                for f in fields {
                    push(*f);
                }
            }
            Some(HeapObj::List { items, .. }) => {
                for v in items {
                    push(*v);
                }
            }
            Some(HeapObj::Dict { entries, .. }) => {
                for (k, v) in entries {
                    push(*k);
                    push(*v);
                }
            }
            Some(HeapObj::Cell(inner)) => push(*inner),
            Some(HeapObj::Root { target, .. }) | Some(HeapObj::Pinned { target, .. }) => {
                push(*target);
            }
            _ => {}
        }
        out
    }

    /// 求整个连通分量里的全部 SCC。孤儿环清扫需要一次分区，避免对每个成员重复做前向/反向可达。
    fn cluster_scc_components(&mut self, root: u32) -> Vec<Vec<u32>> {
        self.heap.flush();
        let members = self.heap.cluster_members(root);
        let live: HashSet<u32> = members
            .iter()
            .copied()
            .filter(|m| !self.obj_dead(*m))
            .collect();
        if live.is_empty() {
            return Vec::new();
        }

        let mut adj: HashMap<u32, Vec<u32>> = HashMap::new();
        let mut rev: HashMap<u32, Vec<u32>> = HashMap::new();
        for &m in &members {
            if !live.contains(&m) {
                continue;
            }
            let mut children = Vec::new();
            for c in self.strong_children(m) {
                if live.contains(&c) {
                    children.push(c);
                }
            }
            for &c in &children {
                rev.entry(c).or_default().push(m);
            }
            adj.insert(m, children);
        }

        // 第一遍：按完成顺序压栈。
        let mut seen: HashSet<u32> = HashSet::new();
        let mut order: Vec<u32> = Vec::new();
        for &seed in &members {
            if !live.contains(&seed) || seen.contains(&seed) {
                continue;
            }
            let mut stack: Vec<(u32, usize)> = vec![(seed, 0)];
            seen.insert(seed);
            while let Some((u, i)) = stack.pop() {
                let ns = adj.get(&u).map(|n| n.as_slice()).unwrap_or(&[]);
                if i < ns.len() {
                    let n = ns[i];
                    stack.push((u, i + 1));
                    if seen.insert(n) {
                        stack.push((n, 0));
                    }
                } else {
                    order.push(u);
                }
            }
        }

        // 第二遍：在反向图上按逆完成序收集。
        let mut assigned: HashSet<u32> = HashSet::new();
        let mut out = Vec::new();
        for &seed in order.iter().rev() {
            if assigned.contains(&seed) {
                continue;
            }
            let mut comp = Vec::new();
            let mut stack = vec![seed];
            assigned.insert(seed);
            while let Some(u) = stack.pop() {
                comp.push(u);
                if let Some(ns) = rev.get(&u) {
                    for &n in ns {
                        if assigned.insert(n) {
                            stack.push(n);
                        }
                    }
                }
            }
            out.push(comp);
        }
        out
    }

    /// 在连通分量里求 target 所在的强连通分量（SCC）。
    /// VERDICT 的真正生命周期单位是 SCC，不是“并查集连出来的一整片”：
    /// 环外的树尾不参与整簇清算，避免一个大 DAG 把环拖成巨型簇。
    fn cluster_scc(&mut self, target: u32) -> Vec<u32> {
        self.heap.flush();
        let members = self.heap.cluster_members(target);
        let live: HashSet<u32> = members
            .iter()
            .copied()
            .filter(|m| !self.obj_dead(*m))
            .collect();
        if !live.contains(&target) {
            return vec![target];
        }

        let mut adj: HashMap<u32, Vec<u32>> = HashMap::new();
        for &m in &members {
            if !live.contains(&m) {
                continue;
            }
            let mut children = Vec::new();
            for c in self.strong_children(m) {
                if live.contains(&c) {
                    children.push(c);
                }
            }
            adj.insert(m, children);
        }

        let mut fwd: HashSet<u32> = HashSet::new();
        let mut stack = vec![target];
        fwd.insert(target);
        while let Some(x) = stack.pop() {
            if let Some(ns) = adj.get(&x) {
                for &n in ns {
                    if fwd.insert(n) {
                        stack.push(n);
                    }
                }
            }
        }

        let mut rev: HashMap<u32, Vec<u32>> = HashMap::new();
        for (&u, ns) in &adj {
            for &v in ns {
                rev.entry(v).or_default().push(u);
            }
        }
        let mut back: HashSet<u32> = HashSet::new();
        let mut stack = vec![target];
        back.insert(target);
        while let Some(x) = stack.pop() {
            if let Some(ns) = rev.get(&x) {
                for &n in ns {
                    if back.insert(n) {
                        stack.push(n);
                    }
                }
            }
        }

        let mut out = Vec::new();
        for &m in &members {
            if fwd.contains(&m) && back.contains(&m) {
                out.push(m);
            }
        }
        if out.is_empty() {
            out.push(target);
        }
        out
    }

    /// 运行期“最后持有者”核对：从帧槽位与操作数栈出发，沿强引用边做一次可达性遍历。
    /// 只要目标对象还能从这些根到达，就说明当前释放点不是最后一个持有者。
    /// 关键点是只认“可达”的持有位置：`?` 展开后遗留的 Result 包装对象虽然还在堆里，
    /// 但已经不可从任何根到达，不能继续把里面的句柄当成活引用。
    ///
    /// 这是单线程参考实现的语义核对，**不是并发版的最终释放路径**：它每次分配
    /// `seen` 并按堆规模遍历，单线程不会 STW，但不满足 VERDICT 的 H2（释放路径不得
    /// 遍历全堆）。并发版必须换成“每簇外部边计数 + 簇读租约 + 预算分片”，
    /// 不允许把它升级成全局停顿，也不允许在释放时搬动对象或栈帧。
    fn has_live_ref(&self, target: u32) -> bool {
        self.has_live_ref_any(&[target])
    }

    /// VERDICT 裁决：只对候选簇做局部检查，三值返回。
    /// `RECLAIM` 才析构；`RETAIN` 等下一次边界；`ESCROW` 永久托管并记录站点。
    fn verdict_pass(&mut self) {
        let mut seeds = self.heap.take_cyclic_seeds();
        let retry = self.heap.take_retry_seeds();
        if !retry.is_empty() {
            for r in retry {
                if !seeds.contains(&r) {
                    seeds.push(r);
                }
            }
        }
        let dbg = std::env::var_os("PNB_GC_DEBUG").is_some();
        if dbg {
            eprintln!(
                "[tryreap] seeds={} escrowed={} passes={}",
                seeds.len(),
                self.heap.escrowed_roots().len(),
                self.heap.reap_passes
            );
        }
        if seeds.is_empty() {
            return;
        }
        for seed in seeds {
            // 种子可能是合并前的旧根：flush 之后根会换人，必须重新落到当前根，
            // 否则这里一 continue，这颗种子就丢了，环也就永远没人管。
            let root = self.heap.cluster_root(seed);
            if self.heap.get(root).is_none() || !self.heap.cluster_is_cyclic(root) {
                if dbg {
                    eprintln!("[tryreap] stale seed=#{seed} root=#{root}");
                }
                continue;
            }
            for scc in self.cluster_scc_components(root) {
                // 大簇先托管，交给下一轮 CORONA 分片复判：
                // 单个安全点的裁决代价有上界，长跑程序不会在返回边界卡住。
                if scc.len() > CORONA_MAX_INLINE {
                    if self.heap.escrow_cluster(root) {
                        self.log.push(format!(
                            "VERDICT escrow cluster #{root} members={} reason=big-cluster",
                            scc.len()
                        ));
                    }
                    continue;
                }
                match self.classify_cluster(&scc) {
                    Verdict::Reclaim => {
                        if dbg {
                            eprintln!(
                                "[tryreap] reclaim root=#{root} members={} in_ext={}",
                                scc.len(),
                                self.heap.cluster_external_in(&scc)
                            );
                        }
                        let _ = self.drop_ring_core(&scc, 0);
                    }
                    Verdict::Retain => {
                        // 不是“放过”：外部持有者随时可能死，退避几拍后重判。
                        self.heap.requeue_seed(root);
                        if dbg {
                            eprintln!(
                                "[tryreap] retain root=#{root} members={} in_ext={}",
                                scc.len(),
                                self.heap.cluster_external_in(&scc)
                            );
                        }
                    }
                    Verdict::Escrow(reason) => {
                        // 托管簇由 CORONA 每拍复判，不必再进重投表。
                        if self.heap.escrow_cluster(root) {
                            let site = scc
                                .iter()
                                .find_map(|m| self.heap.escrow_site(*m))
                                .unwrap_or(0);
                            self.log.push(format!(
                                "VERDICT escrow cluster #{root} site={site} reason={reason}"
                            ));
                        }
                    }
                }
            }
        }
        let _ = self.drain_ring_drops(0);
    }

    fn classify_cluster(&self, scc: &[u32]) -> Verdict {
        if scc.iter().any(|m| self.heap.cluster_is_escrowed(*m)) {
            return Verdict::Escrow("escrowed");
        }
        if scc.iter().any(|m| self.heap.is_external(*m)) {
            return Verdict::Escrow("external");
        }
        if scc.iter().any(|m| self.rooted_count(*m) > 0) {
            return Verdict::Retain;
        }
        // 注意这里不再用 `cluster_external_in` 判“还有外部入口”：它数的是
        // in_count 这本增量账，持有者自己死掉时那本账未必同步（它只看堆内边，
        // 看不到栈与帧）。真正的判据是“从帧/栈可达的活对象有没有指向簇内”，
        // 也就是下面这次可达性遍历；账本只当快路径，不当证据。
        if self.has_live_ref_any(scc) {
            return Verdict::Retain;
        }
        Verdict::Reclaim
    }

    fn reclaim_ring_candidates(&mut self) {
        // 先复判上一轮的托管簇，再裁决新出现的环候选：
        // 托管只活一个安全点，不会把回收推迟到进程退出。
        self.corona_pass();
        self.verdict_pass();
    }

    /// CORONA：托管簇的试删除（RINGCULL）复判。
    ///
    /// 名字取自日全食的日冕——围着本影的那一圈，正好是“环”。
    ///
    /// 试删除只承认一条判据：**成员还在不在从帧/栈出发的可达闭包 `live` 里**。
    /// 在，就说明有活引用能走回它，留着；不在，它就是不可达垃圾，本拍就拆。
    /// 这条判据比“数一遍全堆指向簇内的活边”便宜得多（O(|簇|) 对 O(堆大小)），
    /// 也是同一件事的等价说法：live 是传递闭包，任何活对象如果指向簇内成员，
    /// 那个成员必然已经在 live 里。
    ///
    /// 按**成员**判而不是整簇判，是为了收掉“簇里死了一半”的情况：一个大簇里
    /// 被锚住的那半仍然可达，另一半环已经断了——整簇判会永远等不到 live_in 归零，
    /// 那半环就成了挂在托管区里的永久泄漏。按成员判就能当场摘掉死的那半。
    ///
    /// 刻意**不**把“还有活外部入口”的簇交回普通裁决：交回去就再也没有人盯着它，
    /// 外部持有者一死就变成永久泄漏（长跑程序里等于等进程退出）。留着托管、
    /// 每拍复判一次，代价被 `CORONA_CLUSTERS_PER_PASS` 和轮转游标封顶。
    fn corona_pass(&mut self) {
        let roots = self.heap.escrowed_roots();
        if roots.is_empty() {
            return;
        }
        // 一次算好可达闭包，本拍所有簇共用：试删除的全部依据都是"在不在里面"。
        let live = self.live_objects();
        let total = roots.len();
        let start = self.corona_cursor % total;
        let mut examined = 0usize;
        // 攒成一批再拆：拆到一半就往下判，会让同拍的其它簇看到半拆状态。
        let mut cull: Vec<u32> = Vec::new();
        let mut cull_roots: Vec<(u32, usize, usize)> = Vec::new();
        for step in 0..total {
            if examined >= CORONA_CLUSTERS_PER_PASS {
                break;
            }
            let root = roots[(start + step) % total];
            self.corona_cursor = start + step + 1;
            if self.heap.get(root).is_none() {
                self.heap.clear_escrow(root, &[]);
                continue;
            }
            let members: Vec<u32> = self
                .heap
                .cluster_members(root)
                .into_iter()
                .filter(|m| self.heap.get(*m).is_some())
                .collect();
            if members.is_empty() {
                self.heap.clear_escrow(root, &[]);
                continue;
            }
            // 显式 cycle(external)：声明式泄漏，按规范永久保留，不复判。
            if members.iter().any(|m| self.heap.is_external(*m)) {
                continue;
            }
            examined += 1;
            // 试删：判"死"要两条同时成立——不在可达闭包里，且没有 Root 计数。
            let dead: Vec<u32> = members
                .iter()
                .copied()
                .filter(|m| !live.contains(m) && self.rooted_count(*m) == 0)
                .collect();
            if dead.is_empty() {
                if !self.heap.corona_watch_contains(root) {
                    // 只报一次：每拍都刷一行日志，长跑程序的控制台会被它淹掉。
                    // 记 alive（簇内还在 live 里的成员数）而不是外部入边数：
                    // 判据是可达性，帧/栈上的引用不是堆边，数入边会印出 live_in=0
                    // 却留着不拆，读日志的人只会以为它坏了。
                    let n = members.len();
                    let alive = members.iter().filter(|m| live.contains(*m)).count();
                    self.heap.corona_watch_insert(root, n as u32, alive as u32);
                    self.log.push(format!(
                        "CORONA watch cluster #{root} members={n} alive={alive}"
                    ));
                }
                continue;
            }
            for m in &dead {
                self.heap.clear_escrow_member(*m);
            }
            if dead.len() == members.len() {
                self.heap.clear_escrow(root, &[]);
            }
            cull_roots.push((root, dead.len(), members.len()));
            cull.extend(dead);
        }
        if cull.is_empty() {
            return;
        }
        cull.sort_unstable();
        cull.dedup();
        for (root, dead, n) in &cull_roots {
            self.heap.corona_clusters += 1;
            self.heap.corona_members += *dead as u64;
            let left = n - dead;
            if left == 0 {
                self.log
                    .push(format!("CORONA reclaim cluster #{root} members={dead}"));
            } else {
                // 半拆也要记：这条日志是"按成员判"与"按簇判"的分水岭，
                // 没有它就看不出死的那半有没有真的被收掉。
                self.log.push(format!(
                    "CORONA reclaim cluster #{root} members={dead} partial left={left}"
                ));
            }
        }
        let _ = self.drop_ring_core(&cull, 0);
        let _ = self.drain_ring_drops(0);
    }

    /// 除“当前帧/操作数栈”之外的根：任务表（挂起与已完成的帧、栈、结果）、
    /// 待析构队列、Root/Pinned 代持对象、显式登记的外部回指。
    /// 这几处任何一个漏掉，裁决都会把活对象当垃圾——那是释放后使用。
    fn root_values(&self) -> impl Iterator<Item = Val> + '_ {
        // 当前任务的帧与求值栈。
        let cur = self
            .frames
            .iter()
            .flat_map(|f| f.slots.iter().copied())
            .chain(self.stack.iter().copied());
        let tasks = self.tasks.iter().flat_map(|t| {
            t.frames
                .iter()
                .flat_map(|f| f.slots.iter().copied())
                .chain(t.stack.iter().copied())
                .chain(std::iter::once(t.result))
        });
        // Root/Pinned 代持对象本身也是一个根：它的 target 就是"有人攥着"的那份。
        let pins = self
            .heap
            .objs
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.obj_dead(*i as u32))
            .filter_map(|(i, o)| match o {
                HeapObj::Root { .. } | HeapObj::Pinned { .. } => Some(Val::O(i as u32)),
                _ => None,
            });
        let ext = self.external_rings.iter().map(|id| Val::O(*id));
        // 环核载荷已经从对象上摘下来、还没执行完；这些值此刻只有
        // ring_queue 还攥着。漏掉它们，字符串清扫会把槽位回收给新对象，
        // 等载荷执行时就释放了别人的字段（槽位复用型数据损坏）。
        let mut queued: Vec<Val> = Vec::new();
        for (_, p) in &self.ring_queue {
            payload_vals(p, &mut queued);
        }
        let deferred = self
            .deferred_drops
            .iter()
            .map(|(v, _)| *v)
            .collect::<Vec<_>>();
        cur.chain(tasks)
            .chain(pins)
            .chain(ext)
            .chain(queued)
            .chain(deferred)
    }

    /// 当前帧与操作数栈出发可达的对象集合。只给冷路径（CORONA）用。
    ///
    /// 根集必须是**所有**可能持有值的地方，不只是当前任务：
    /// 挂起/已完成的任务把帧、栈与结果存在 `tasks` 里，此时它们不在
    /// `self.frames`/`self.stack` 上；`pending_deinit` 也还在等安全点。
    /// 漏一个根就等于把活对象判成垃圾——那是释放后使用，不是泄漏。
    fn live_objects(&self) -> HashSet<u32> {
        let mut live: HashSet<u32> = HashSet::new();
        let mut work: Vec<u32> = Vec::new();
        let seed = |v: Val,
                        live: &mut HashSet<u32>,
                        work: &mut Vec<u32>| {
            if let Val::O(x) = v {
                if live.insert(x) {
                    work.push(x);
                }
            }
        };
        for v in self.root_values() {
            seed(v, &mut live, &mut work);
        }
        for fr in &self.frames {
            for v in &fr.slots {
                seed(*v, &mut live, &mut work);
            }
        }
        for v in &self.stack {
            seed(*v, &mut live, &mut work);
        }
        while let Some(id) = work.pop() {
            if self.obj_dead(id) {
                continue;
            }
            let Some(o) = self.heap.objs.get(id as usize) else {
                continue;
            };
            let mut refs = Vec::new();
            strong_refs(o, &mut refs);
            for t in refs {
                if live.insert(t) {
                    work.push(t);
                }
            }
        }
        live
    }

    /// 弱引用升级前的复核：这个目标“现在还算活着”吗。
    ///
    /// 普通对象看 `is_alive` 就够。环里的对象不行——环的强计数由环自己维持，
    /// 永远不会归零，所以计数只能证明“内存还在”，证明不了“还有人能用”。
    /// 2026-12-13 实测到的问题正是这一档：函数返回后整个环已经不可达了，
    /// 下一拍才被 VERDICT 拆掉，而在这个窗口里 `w.upgrade()` 仍然拿到 `Some`，
    /// 等于从垃圾里复活出一个对象。这里用一次从根出发的可达性遍历把它堵掉：
    /// 环内目标必须仍然落在活集合里，才允许升级。
    ///
    /// 代价是 O(堆) 的一次遍历，但只对“目标在环里”这一种情况做，
    /// 普通对象的升级路径没有变化。
    fn weak_upgrade_alive(&mut self, t: u32) -> bool {
        if !self.is_alive(t) {
            return false;
        }
        let root = self.heap.cluster_root(t);
        if !self.heap.cluster_is_cyclic(root) {
            return true;
        }
        if self.rooted_count(t) > 0 {
            // `Root::pin` 是显式的锚，锚在就算活。
            return true;
        }
        self.has_live_ref_any(&[t])
    }

    fn has_live_ref_any(&self, targets: &[u32]) -> bool {
        if targets.is_empty() {
            return false;
        }
        let target_set: HashSet<u32> = targets.iter().copied().collect();
        let heap_len = self.heap.objs.len();
        fn consider(
            v: Val,
            target_set: &HashSet<u32>,
            heap_len: usize,
            seen: &mut HashSet<u32>,
            work: &mut Vec<u32>,
        ) -> bool {
            if let Val::O(x) = v {
                if target_set.contains(&x) {
                    return true;
                }
                // 按需集合：只记录真正访问过的对象，不再预分配与堆同规模的 seen 数组。
                if (x as usize) < heap_len && seen.insert(x) {
                    work.push(x);
                }
            }
            false
        }
        if targets.iter().all(|t| self.heap.get(*t).is_none()) {
            return false;
        }
        let mut seen: HashSet<u32> = HashSet::new();
        let mut work: Vec<u32> = Vec::new();
        // 先看任务表/待析构队列/Root 这些“不在当前栈上”的根。
        for v in self.root_values() {
            if consider(v, &target_set, heap_len, &mut seen, &mut work) {
                return true;
            }
        }
        for fr in &self.frames {
            for v in &fr.slots {
                if consider(*v, &target_set, heap_len, &mut seen, &mut work) {
                    return true;
                }
            }
        }
        // 栈上的值也是活引用：返回字段、返回局部别名时，栈顶就是调用方即将接手的值。
        for v in &self.stack {
            if consider(*v, &target_set, heap_len, &mut seen, &mut work) {
                return true;
            }
        }
        while let Some(oid) = work.pop() {
            let o = match self.heap.objs.get(oid as usize) {
                Some(o) => o,
                None => continue,
            };
            if self.obj_dead(oid) {
                continue;
            }
            match o {
                HeapObj::Struct { fields, .. } | HeapObj::Enum { fields, .. } => {
                    for f in fields {
                        if consider(*f, &target_set, heap_len, &mut seen, &mut work) {
                            return true;
                        }
                    }
                }
                HeapObj::List { items, .. } => {
                    for v in items {
                        if consider(*v, &target_set, heap_len, &mut seen, &mut work) {
                            return true;
                        }
                    }
                }
                HeapObj::Dict { entries, .. } => {
                    for (k, v) in entries {
                        if consider(*k, &target_set, heap_len, &mut seen, &mut work)
                            || consider(*v, &target_set, heap_len, &mut seen, &mut work)
                        {
                            return true;
                        }
                    }
                }
                HeapObj::Cell(inner) => {
                    if consider(*inner, &target_set, heap_len, &mut seen, &mut work) {
                        return true;
                    }
                }
                HeapObj::Root { target: t, .. } | HeapObj::Pinned { target: t, .. }
                    if consider(*t, &target_set, heap_len, &mut seen, &mut work) => {
                        return true;
                    }
                _ => {}
            }
        }
        false
    }

    fn rooted_count(&self, id: u32) -> u32 {
        match self.heap.get(id) {
            Some(HeapObj::Struct { rooted, .. }) | Some(HeapObj::Enum { rooted, .. }) => *rooted,
            _ => 0,
        }
    }

    /// 释放一处持有。编译期已经决定“在哪里释放”；这里只回答“这里是不是最后一个”。
    /// 叶子资源（线性句柄、COM 对象）的关闭/Release 本身幂等或自带外部计数，直接执行；
    /// 聚合对象才做可达性核对，避免别名、返回字段、Root/Pinned 代持导致提前析构。
    fn release_value(&mut self, v: Val, depth: u32) -> Result<(), String> {
        self.release_value_impl(v, depth, false)?;
        if depth == 0 {
            self.drain_deferred_drops_all()?;
        }
        Ok(())
    }

    /// 线性值由类型系统保证唯一所有者：它的释放点不需要再问“是不是最后一个”，
    /// 直接走析构。这里仍保留 Root 的推迟语义，但不做全堆可达性遍历。
    fn release_value_trusted(&mut self, v: Val, depth: u32) -> Result<(), String> {
        self.release_value_impl(v, depth, true)?;
        if depth == 0 {
            self.drain_deferred_drops_all()?;
        }
        Ok(())
    }

    /// 深度预算用完时把尾巴排队，回到深度 0 再逐段放掉。
    /// 直接 `return Ok(())` 会让 65 层以上的链永远不析构——链接结构一旦变长，
    /// 每一节都成了“活对象”，堆只涨不落。
    fn drain_deferred_drops(&mut self) -> Result<(), String> {
        for _ in 0..DEFERRED_DROP_BUDGET {
            let Some((v, trusted)) = self.deferred_drops.pop() else {
                return Ok(());
            };
            self.release_value_impl(v, 0, trusted)?;
        }
        Ok(())
    }

    /// 一次 `drain_deferred_drops` 最多放 `DEFERRED_DROP_BUDGET` 项；
    /// 超长链在放的过程中还会继续入队，所以深度 0 出口必须反复抽干，
    /// 否则剩余项要等到下一次释放动作、甚至永远留在队列里。
    fn drain_deferred_drops_all(&mut self) -> Result<(), String> {
        let mut rounds = 0u64;
        while !self.deferred_drops.is_empty() {
            self.drain_deferred_drops()?;
            rounds += 1;
            if rounds > 1_000_000 {
                return Err("析构队列无法收敛（疑似析构环）".into());
            }
        }
        Ok(())
    }

    fn release_value_impl(
        &mut self,
        v: Val,
        depth: u32,
        trusted: bool,
    ) -> Result<(), String> {
        if depth > 64 {
            self.deferred_drops.push((v, trusted));
            return Ok(());
        }
        let id = match v {
            Val::O(id) => id,
            _ => return Ok(()),
        };
        let leaf = matches!(
            self.heap.get(id),
            Some(HeapObj::Handle { .. }) | Some(HeapObj::ComObject { .. }) | None
        );
        if leaf {
            return self.drop_value_impl(v, depth, trusted);
        }
        if self.heap.is_external(id) {
            // `cycle(external, …)` 的跨域回指已登记：对象由外部域持有，
            // 本运行期只负责显式记账，不猜测它是否已经无人可达。
            self.native
                .log
                .push(format!("external.cycle keep obj#{id}"));
            return Ok(());
        }
        if !trusted {
            // 安全点：先把惰性入簇边合并、把删边影响的簇增量重建。
            self.heap.flush();
            // Root 是显式外部根：有 rooted 计数就不必扫全堆，直接推迟。
            if self.rooted_count(id) > 0 {
                if let Some(HeapObj::Struct { ty, deferred, .. }) = self.heap.get_mut(id) {
                    *deferred = true;
                    let t = *ty;
                    self.native.log.push(format!("drop t{t} deferred by root"));
                }
                return Ok(());
            }
            if self.has_live_ref(id) {
                return Ok(());
            }
            if self.heap.cluster_is_cyclic(id) && self.heap.cluster_size(id) > 1 {
                let root = self.heap.cluster_root(id);
                if !self.collecting.contains(&root) {
                    // 只在真正属于同一 SCC 的成员上做整簇清算。
                    // 环外的树尾不是成员，可能被外部持有；它们由递归字段释放处理，
                    // 不会因为“同连通分量里有人活着”而把整个环拖住。
                    let scc = self.cluster_scc(id);
                    if scc.iter().any(|m| self.rooted_count(*m) > 0)
                        || scc.iter().any(|m| self.heap.is_external(*m))
                    {
                        return Ok(());
                    }
                    if !self.has_live_ref_any(&scc) {
                        // 单点裁决有代价上界：超过 CORONA_MAX_INLINE 的簇转托管，
                        // 交给下一拍 CORONA 分片复判，别在一个释放点上把几万个对象
                        // 一次析构完（那等于把停顿藏进某一次返回里）。
                        if scc.len() > CORONA_MAX_INLINE {
                            if self.heap.escrow_cluster(root) {
                                self.native.log.push(format!(
                                    "VERDICT escrow cluster #{root} members={} reason=big-cluster",
                                    scc.len()
                                ));
                                self.heap.requeue_seed(root);
                            }
                            return Ok(());
                        }
                        self.collecting.push(root);
                        let r = self.drop_ring_core(&scc, depth);
                        self.collecting.pop();
                        return r;
                    }
                }
            }
        }
        self.drop_value_impl(v, depth, trusted)
    }

    /// 弱引用升级前的存活判断。运行器堆不回收槽位，所以不能只看 id 是否存在：
    /// 结构/枚举看 dropped，COM 看 released/refs，Pinned/Root 看 released，
    /// 句柄看 closed。这样对象显式析构后，旧的 Weak 会升级为 None。
    fn is_alive(&self, id: u32) -> bool {
        match self.heap.get(id) {
            Some(HeapObj::Struct { dropped, .. })
            | Some(HeapObj::Enum { dropped, .. })
            | Some(HeapObj::List { dropped, .. })
            | Some(HeapObj::Dict { dropped, .. }) => !dropped,
            Some(HeapObj::ComObject { refs, released, .. }) => !released && *refs > 0,
            Some(HeapObj::Pinned { released, .. }) | Some(HeapObj::Root { released, .. }) => {
                !released
            }
            Some(HeapObj::Handle { closed, .. }) => !closed,
            Some(_) => true,
            None => false,
        }
    }

    /// 环核析构的第一阶段：先摘掉强边，再把载荷按稳定顺序排队。
    /// `deinit` 随后看到的是字段已清空的对象；这条语义在规范里写明。
    fn detach_ring_payload(&mut self, id: u32) -> Option<DropPayload> {
        match self.heap.get_mut(id) {
            Some(HeapObj::Struct { ty, fields, dropped, .. }) => {
                if *dropped {
                    None
                } else {
                    *dropped = true;
                    Some(DropPayload::Struct {
                        ty: *ty,
                        fields: std::mem::take(fields),
                    })
                }
            }
            Some(HeapObj::Enum { ty, fields, dropped, .. }) => {
                if *dropped {
                    None
                } else {
                    *dropped = true;
                    Some(DropPayload::Enum {
                        ty: *ty,
                        fields: std::mem::take(fields),
                    })
                }
            }
            Some(HeapObj::List { items, dropped }) => {
                if *dropped {
                    None
                } else {
                    *dropped = true;
                    Some(DropPayload::List(std::mem::take(items)))
                }
            }
            Some(HeapObj::Dict {
                entries,
                index,
                dropped,
            }) => {
                if *dropped {
                    None
                } else {
                    *dropped = true;
                    index.clear();
                    Some(DropPayload::Dict(std::mem::take(entries)))
                }
            }
            _ => None,
        }
    }

    /// 整个环核确认死亡后的有序、有界析构：
    /// 先按对象 id 升序统一断边并入队，再按预算执行 deinit / 字段释放。
    /// 顺序是参考实现的稳定序，不作为语言级保证。
    fn drop_ring_core(&mut self, scc: &[u32], depth: u32) -> Result<(), String> {
        let mut order: Vec<u32> = scc.to_vec();
        order.sort_unstable();
        // 第一遍先跑 deinit。载荷一旦被 detach，字段就从对象上摘走了；
        // 先摘后跑等于让 deinit 看到一堆空字段——与单对象析构的顺序不一致，
        // 用户代码里"析构时读自己的字段"会静默读到 Unit/0。所以两遍走：
        // 先在字段完好时把 deinit 跑完，再统一摘载荷、排队释放。
        for m in &order {
            if self.obj_dead(*m) {
                continue;
            }
            let deinit = match self.heap.get(*m) {
                Some(HeapObj::Struct { ty, .. }) => self
                    .image
                    .types
                    .get(*ty as usize)
                    .map(|t| t.deinit)
                    .unwrap_or(u32::MAX),
                _ => u32::MAX,
            };
            if deinit != u32::MAX {
                let _ = self.call_value(deinit, vec![Val::O(*m)])?;
            }
        }
        for m in &order {
            if self.obj_dead(*m) {
                continue;
            }
            if let Some(p) = self.detach_ring_payload(*m) {
                let name = match &p {
                    DropPayload::Struct { ty, .. } | DropPayload::Enum { ty, .. } => self
                        .image
                        .types
                        .get(*ty as usize)
                        .map(|t| t.name.clone())
                        .unwrap_or_else(|| format!("t{ty}")),
                    DropPayload::List(_) => "List".to_string(),
                    DropPayload::Dict(_) => "Dict".to_string(),
                };
                self.native.log.push(format!("ring drop {name} #{m}"));
                self.heap.mark_split(*m);
                self.ring_queue.push_back((*m, p));
            }
        }
        self.drain_ring_drops(depth)
    }

    /// 每次只处理固定预算的环核载荷；剩余部分留到下一个释放/返回边界。
    fn drain_ring_drops(&mut self, depth: u32) -> Result<(), String> {
        let mut err = None;
        for _ in 0..RING_DROP_BUDGET {
            let item = match self.ring_queue.pop_front() {
                Some(x) => x,
                None => break,
            };
            if let Err(e) = self.run_drop_payload(item.0, item.1, depth + 1) {
                err = Some(e);
                break;
            }
        }
        if !self.ring_queue.is_empty() {
            let n = self.ring_queue.len();
            self.native
                .log
                .push(format!("ring drop deferred {n}"));
        }
        match err {
            Some(e) => {
                // 出错退出也要把延迟队列里的线性句柄放掉；否则 CABI 宿主
                // 反复调用失败路径时会累积 CloseHandle 之外的外部资源。
                let _ = self.drain_deferred_drops_all();
                Err(e)
            }
            None => {
                self.drain_deferred_drops_all()?;
                Ok(())
            }
        }
    }

    fn run_drop_payload(&mut self, id: u32, p: DropPayload, depth: u32) -> Result<(), String> {
        match p {
            DropPayload::Struct { ty, fields } => {
                // deinit 已在 drop_ring_core 的第一遍、字段完好时跑过；这里只负责
                // 把字段与槽位放掉。再调一次就等于析构两回。
                let _ = ty;
                for f in fields {
                    self.release_value_impl(f, depth + 1, false)?;
                }
            }
            DropPayload::Enum { fields, .. } => {
                for f in fields {
                    self.release_value_impl(f, depth + 1, false)?;
                }
            }
            DropPayload::List(items) => {
                for v in items {
                    self.release_value_impl(v, depth + 1, false)?;
                }
            }
            DropPayload::Dict(entries) => {
                for (k, v) in entries {
                    self.release_value_impl(k, depth + 1, false)?;
                    self.release_value_impl(v, depth + 1, false)?;
                }
            }
        }
        // 载荷执行完，这个槽位就彻底空了：还回 free-list 给下一次分配复用。
        self.guard_free(id);
        Ok(())
    }

    /// 归还槽位前的最后一道核对。
    ///
    /// 语义上这一步不该失败：对象能走到析构就应当已经不可达。但槽位复用是
    /// 最容易把“不该死的对象”变成“被别人复用的槽位”的地方——一旦看错，
    /// 现象不是崩溃，而是另一个对象的字段莫名其妙变了，极难查。
    /// 所以 `PNB_GC_STRICT=1` 时用帧/栈可达性复核一次：真发现还可达，就
    /// 宁可漏收（不归还槽位）并记一条违规，也不把槽位放回去。
    fn guard_free(&mut self, id: u32) {
        if std::env::var_os("PNB_GC_STRICT").is_some() && self.has_live_ref(id) {
            let n = self.heap.objs.len();
            self.native.log.push(format!(
                "GC STRICT: 对象 #{id} 析构时仍可从帧/栈到达（堆槽 {n}），拒绝复用该槽位"
            ));
            return;
        }
        self.heap.free_slot(id);
    }

    fn drop_value_impl(
        &mut self,
        v: Val,
        depth: u32,
        _trusted: bool,
    ) -> Result<(), String> {
        if depth > 64 {
            self.deferred_drops.push((v, _trusted));
            return Ok(());
        }
        let id = match v {
            Val::O(id) => id,
            _ => return Ok(()),
        };
        let snap = match self.heap.get(id) {
            Some(o) => o.clone(),
            None => return Ok(()),
        };
        match snap {
            HeapObj::Struct {
                ty,
                fields,
                dropped,
                rooted,
                ..
            } => {
                if dropped {
                    return Ok(());
                }
                if rooted > 0 {
                    if let Some(HeapObj::Struct { deferred, .. }) = self.heap.get_mut(id) {
                        *deferred = true;
                    }
                    self.native.log.push(format!("drop t{ty} deferred by root"));
                    return Ok(());
                }
                if let Some(HeapObj::Struct { dropped, .. }) = self.heap.get_mut(id) {
                    *dropped = true;
                }
                self.heap.mark_split(id);
                let name = self
                    .image
                    .types
                    .get(ty as usize)
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| format!("t{ty}"));
                self.native.log.push(format!("drop {name}"));
                let deinit = self
                    .image
                    .types
                    .get(ty as usize)
                    .map(|t| t.deinit)
                    .unwrap_or(u32::MAX);
                if deinit != u32::MAX {
                    let _ = self.call_value(deinit, vec![v])?;
                }
                for f in fields {
                    self.release_value_impl(f, depth + 1, false)?;
                }
            }
            HeapObj::Enum {
                ty,
                fields,
                dropped,
                rooted,
                ..
            } => {
                if dropped {
                    return Ok(());
                }
                if rooted > 0 {
                    if let Some(HeapObj::Enum { deferred, .. }) = self.heap.get_mut(id) {
                        *deferred = true;
                    }
                    self.native
                        .log
                        .push(format!("drop enum t{ty} deferred by root"));
                    return Ok(());
                }
                if let Some(HeapObj::Enum { dropped, .. }) = self.heap.get_mut(id) {
                    *dropped = true;
                }
                self.heap.mark_split(id);
                self.native.log.push(format!("drop enum t{ty}"));
                for f in fields {
                    self.release_value_impl(f, depth + 1, false)?;
                }
            }
            HeapObj::Handle { .. } => {
                self.native.close(&mut self.heap, v);
            }
            HeapObj::List { items, dropped } => {
                if dropped {
                    return Ok(());
                }
                if let Some(HeapObj::List { dropped, .. }) = self.heap.get_mut(id) {
                    *dropped = true;
                }
                self.heap.mark_split(id);
                for item in items {
                    self.release_value_impl(item, depth + 1, false)?;
                }
            }
            HeapObj::Dict {
                entries,
                dropped,
                index: _,
            } => {
                if dropped {
                    return Ok(());
                }
                if let Some(HeapObj::Dict { dropped, .. }) = self.heap.get_mut(id) {
                    *dropped = true;
                }
                self.heap.mark_split(id);
                for (k, val) in entries {
                    self.release_value_impl(k, depth + 1, false)?;
                    self.release_value_impl(val, depth + 1, false)?;
                }
            }
            HeapObj::ComObject { .. } => {
                self.native.release_com(&mut self.heap, id);
            }
            HeapObj::Root { .. } => {
                self.root_unpin(v)?;
            }
            HeapObj::Pinned { target, released } => {
                if !released {
                    if let Some(HeapObj::Pinned { released, .. }) = self.heap.get_mut(id) {
                        *released = true;
                    }
                    self.native.log.push(format!("pin.drop #{id}"));
                    self.release_value_impl(target, depth + 1, false)?;
                }
            }
            HeapObj::Cell(inner) => {
                // 先摘掉 Cell 对内层的持有，再做释放核对。
                if let Some(HeapObj::Cell(c)) = self.heap.get_mut(id) {
                    *c = Val::Unit;
                }
                self.release_value_impl(inner, depth + 1, false)?;
            }
            _ => {}
        }
        // 走到这里对象已经析构完（子引用都释放过了），槽位可以还给复用表。
        self.guard_free(id);
        Ok(())
    }

    fn root_pin(&mut self, v: Val) -> Result<Val, String> {
        if let Val::O(tid) = v {
            let external = match self.heap.get(tid) {
                Some(HeapObj::Struct { ty, .. }) | Some(HeapObj::Enum { ty, .. }) => self
                    .image
                    .types
                    .get(*ty as usize)
                    .map(|t| t.external_cycle)
                    .unwrap_or(false),
                _ => false,
            };
            if external {
                self.heap.mark_external(tid);
                if !self.external_rings.contains(&tid) {
                    self.external_rings.push(tid);
                }
                self.native
                    .log
                    .push(format!("external.cycle register obj#{tid}"));
            }
            if let Some(HeapObj::Struct { rooted, .. }) | Some(HeapObj::Enum { rooted, .. }) =
                self.heap.get_mut(tid)
            {
                *rooted += 1;
                let n = *rooted;
                self.native
                    .log
                    .push(format!("root.pin obj#{tid} roots={n}"));
            }
        }
        let o = self.alloc_obj(HeapObj::Root {
            target: v,
            released: false,
        });
        self.native.log.push(format!("root.token #{o}"));
        Ok(Val::O(o))
    }

    fn root_unpin(&mut self, v: Val) -> Result<(), String> {
        let id = match v {
            Val::O(id) => id,
            _ => return Ok(()),
        };
        let snap = match self.heap.get(id) {
            Some(HeapObj::Root { target, released }) => Some((*target, *released)),
            _ => None,
        };
        let (target, released) = match snap {
            Some(x) => x,
            None => return Ok(()),
        };
        if released {
            return Ok(());
        }
        if let Some(HeapObj::Root { released, .. }) = self.heap.get_mut(id) {
            *released = true;
        }
        if let Val::O(tid) = target {
            if let Some(HeapObj::Struct { rooted, .. }) | Some(HeapObj::Enum { rooted, .. }) =
                self.heap.get_mut(tid)
            {
                if *rooted > 0 {
                    *rooted -= 1;
                }
                let n = *rooted;
                self.native
                    .log
                    .push(format!("root.unpin obj#{tid} roots={n}"));
            }
        }
        // 登记表不再持有强引用；是否真正析构由运行期的最后持有者核对决定。
        self.release_value(target, 0)?;
        Ok(())
    }

    /// `Clone x` 的运行期实现。
    ///
    /// 句柄与 COM 对象不做物理复制：它们代表"一个已经存在的系统资源"，
    /// 复制出来的是**持有者**，共享同一底层句柄、计数加一，最后一个持有者
    /// 离开作用域时才真正关闭。其余引用类型（字符串、列表、字典、结构体对象）
    /// 做深拷贝——副本怎么改都碰不到原件，这是"能复制就复制"的语义。
    fn clone_value(&mut self, v: Val) -> Result<Val, String> {
        let Val::O(id) = v else {
            // 标量/任务句柄按值复制即可：它们本来就是值。
            return Ok(v);
        };
        match self.heap.get(id).cloned() {
            Some(HeapObj::Handle { .. }) => {
                if let Some(HeapObj::Handle { refs, .. }) = self.heap.get_mut(id) {
                    *refs += 1;
                }
                Ok(v)
            }
            Some(HeapObj::ComObject { .. }) => {
                self.retained_clone(v)?;
                Ok(v)
            }
            // 值语义对象：复制一份独立对象。
            Some(HeapObj::Str(s)) => {
                let o = self.alloc_obj(HeapObj::Str(s));
                Ok(Val::O(o))
            }
            Some(HeapObj::WStr(s)) => {
                let o = self.alloc_obj(HeapObj::WStr(s));
                Ok(Val::O(o))
            }
            Some(HeapObj::Buffer { data }) => {
                let o = self.alloc_obj(HeapObj::Buffer { data });
                Ok(Val::O(o))
            }
            Some(HeapObj::Cell(x)) => {
                let o = self.alloc_obj(HeapObj::Cell(x));
                Ok(Val::O(o))
            }
            Some(HeapObj::Struct {
                ty,
                fields,
                dropped,
                rooted,
                deferred,
            }) => {
                let mut copied = Vec::with_capacity(fields.len());
                for f in fields {
                    copied.push(self.clone_value(f)?);
                }
                let o = self.alloc_obj(HeapObj::Struct {
                    ty,
                    fields: copied,
                    dropped,
                    rooted,
                    deferred,
                });
                Ok(Val::O(o))
            }
            Some(HeapObj::Enum {
                ty,
                tag,
                fields,
                dropped,
                rooted,
                deferred,
            }) => {
                let mut copied = Vec::with_capacity(fields.len());
                for f in fields {
                    copied.push(self.clone_value(f)?);
                }
                let o = self.alloc_obj(HeapObj::Enum {
                    ty,
                    tag,
                    fields: copied,
                    dropped,
                    rooted,
                    deferred,
                });
                Ok(Val::O(o))
            }
            Some(HeapObj::List { items, dropped }) => {
                let mut copied = Vec::with_capacity(items.len());
                for it in items {
                    copied.push(self.clone_value(it)?);
                }
                let o = self.alloc_obj(HeapObj::List {
                    items: copied,
                    dropped,
                });
                Ok(Val::O(o))
            }
            Some(HeapObj::Dict {
                entries, dropped, ..
            }) => {
                let mut copied: Vec<(Val, Val)> = Vec::with_capacity(entries.len());
                for (k, val) in entries {
                    let k2 = self.clone_value(k)?;
                    let v2 = self.clone_value(val)?;
                    copied.push((k2, v2));
                }
                let o = self.alloc_obj(HeapObj::Dict {
                    entries: copied,
                    index: HashMap::new(),
                    dropped,
                });
                Ok(Val::O(o))
            }
            // 弱引用、故障、根令牌、固定对象：复制出来只会造成第二份所有权记录，
            // 直接返回原值（它们本身不可复制，语义检查也不允许对它们用 Clone）。
            _ => Ok(v),
        }
    }

    fn retained_clone(&mut self, v: Val) -> Result<(), String> {
        if let Val::O(id) = v {
            if let Some(HeapObj::ComObject { ptr, refs, .. }) = self.heap.get(id) {
                let p = *ptr;
                let old = *refs;
                self.native.com_addref(p);
                if let Some(HeapObj::ComObject { refs, .. }) = self.heap.get_mut(id) {
                    *refs = old + 1;
                }
                self.native
                    .log
                    .push(format!("com AddRef #{id} -> {}", old + 1));
            }
        }
        Ok(())
    }

    fn field_of(&self, o: Val, i: u32) -> Val {
        if let Val::O(id) = o {
            match self.heap.get(id) {
                Some(HeapObj::Struct { fields, .. }) | Some(HeapObj::Enum { fields, .. }) => {
                    fields.get(i as usize).copied().unwrap_or(Val::Unit)
                }
                Some(HeapObj::Cell(v)) => *v,
                _ => Val::Unit,
            }
        } else {
            Val::Unit
        }
    }

    /// 字符串拼接的唯一实现：`+`、`+=`、插值 `ValueConcat` 全部走这里。
    ///
    /// COW 规则：左侧若是**独占**字符串对象（`str_alias`/`str_literal` 都为假），
    /// 直接在它的缓冲上追加并返回同一个对象 id；否则按值语义克隆一次再拼。
    /// 新分配的结果对象独占标记为假，所以链式拼接 `a + b + c` 只有最左一次可能拷贝，
    /// 循环体里的 `s += x` 在独占时是摊还 O(1) 的 `extend`。
    fn concat_strings(&mut self, a: Val, b: Val) -> Val {
        let utf8 = self
            .heap
            .str_kind(a)
            .or_else(|| self.heap.str_kind(b))
            .unwrap_or(false);
        if utf8 {
            let extra = self.heap.text(b);
            if let Some(id) = self.heap.str_sole_owner(a) {
                if let Some(HeapObj::Str(s)) = self.heap.objs.get_mut(id as usize) {
                    s.push_str(&extra);
                }
                self.heap.str_inplace += 1;
                return Val::O(id);
            }
            let mut s = self.heap.text(a);
            s.push_str(&extra);
            self.heap.str_copies += 1;
            return Val::O(self.alloc_obj(HeapObj::Str(s)));
        }
        let extra = self.heap.units(b);
        if let Some(id) = self.heap.str_sole_owner(a) {
            if let Some(HeapObj::WStr(u)) = self.heap.objs.get_mut(id as usize) {
                u.reserve(extra.len());
                u.extend_from_slice(&extra);
            }
            self.heap.str_inplace += 1;
            return Val::O(id);
        }
        let mut units = self.heap.units(a);
        units.reserve(extra.len());
        units.extend_from_slice(&extra);
        self.heap.str_copies += 1;
        Val::O(self.alloc_obj(HeapObj::WStr(units)))
    }

    fn binop(&mut self, op: BinOp, a: Val, b: Val) -> Result<Val, String> {
        let v = match (op, a, b) {
            (BinOp::Add, Val::I(x), Val::I(y)) => Val::I(x.wrapping_add(y)),
            (BinOp::Sub, Val::I(x), Val::I(y)) => Val::I(x.wrapping_sub(y)),
            (BinOp::Mul, Val::I(x), Val::I(y)) => Val::I(x.wrapping_mul(y)),
            (BinOp::Div, Val::I(_), Val::I(0)) => return self.err("除以零".into()),
            (BinOp::Div, Val::I(x), Val::I(y)) => match x.checked_div(y) {
                Some(v) => Val::I(v),
                None => return self.err("整数除法溢出".into()),
            },
            (BinOp::Rem, Val::I(_), Val::I(0)) => return self.err("对零取余".into()),
            (BinOp::Rem, Val::I(x), Val::I(y)) => match x.checked_rem(y) {
                Some(v) => Val::I(v),
                None => return self.err("整数取余溢出".into()),
            },
            (BinOp::And, Val::I(x), Val::I(y)) => Val::I(x & y),
            (BinOp::Or, Val::I(x), Val::I(y)) => Val::I(x | y),
            (BinOp::Xor, Val::I(x), Val::I(y)) => Val::I(x ^ y),
            (BinOp::Shl, Val::I(x), Val::I(y)) => Val::I(x.wrapping_shl(y as u32)),
            (BinOp::Shr, Val::I(x), Val::I(y)) => Val::I(x.wrapping_shr(y as u32)),
            (BinOp::DivU, Val::I(_), Val::I(0)) => return self.err("除以零".into()),
            (BinOp::DivU, Val::I(x), Val::I(y)) => {
                Val::I(((x as u64) / (y as u64)) as i64)
            }
            (BinOp::RemU, Val::I(_), Val::I(0)) => return self.err("对零取余".into()),
            (BinOp::RemU, Val::I(x), Val::I(y)) => {
                Val::I(((x as u64) % (y as u64)) as i64)
            }
            (BinOp::ShrU, Val::I(x), Val::I(y)) => {
                Val::I((x as u64).wrapping_shr(y as u32) as i64)
            }
            (BinOp::LtU, Val::I(x), Val::I(y)) => Val::I(if (x as u64) < (y as u64) { 1 } else { 0 }),
            (BinOp::LeU, Val::I(x), Val::I(y)) => Val::I(if (x as u64) <= (y as u64) { 1 } else { 0 }),
            (BinOp::GtU, Val::I(x), Val::I(y)) => Val::I(if (x as u64) > (y as u64) { 1 } else { 0 }),
            (BinOp::GeU, Val::I(x), Val::I(y)) => Val::I(if (x as u64) >= (y as u64) { 1 } else { 0 }),
            (BinOp::Add, Val::F(x), Val::F(y)) => Val::F(x + y),
            (BinOp::Sub, Val::F(x), Val::F(y)) => Val::F(x - y),
            (BinOp::Mul, Val::F(x), Val::F(y)) => Val::F(x * y),
            (BinOp::Div, Val::F(x), Val::F(y)) => Val::F(x / y),
            (BinOp::Eq, a, b) => Val::I(if self.val_eq(a, b) { 1 } else { 0 }),
            (BinOp::Ne, a, b) => Val::I(if self.val_eq(a, b) { 0 } else { 1 }),
            (BinOp::Lt, Val::I(x), Val::I(y)) => Val::I(if x < y { 1 } else { 0 }),
            (BinOp::Le, Val::I(x), Val::I(y)) => Val::I(if x <= y { 1 } else { 0 }),
            (BinOp::Gt, Val::I(x), Val::I(y)) => Val::I(if x > y { 1 } else { 0 }),
            (BinOp::Ge, Val::I(x), Val::I(y)) => Val::I(if x >= y { 1 } else { 0 }),
            (BinOp::Lt, Val::F(x), Val::F(y)) => Val::I(if x < y { 1 } else { 0 }),
            (BinOp::Le, Val::F(x), Val::F(y)) => Val::I(if x <= y { 1 } else { 0 }),
            (BinOp::Gt, Val::F(x), Val::F(y)) => Val::I(if x > y { 1 } else { 0 }),
            (BinOp::Ge, Val::F(x), Val::F(y)) => Val::I(if x >= y { 1 } else { 0 }),
            // 字符串 `+`：与插值共用同一套拼接（含 COW 复用）。
            (BinOp::Add, a, b)
                if self.heap.str_kind(a).is_some() || self.heap.str_kind(b).is_some() =>
            {
                self.concat_strings(a, b)
            }
            (_, a, _) => return self.err(format!("操作数类型不适用：{op:?} / {a:?}")),
        };
        Ok(v)
    }

    fn dict_index_key(&self, key: Val) -> Option<DictKey> {
        match key {
            Val::I(n) => Some(DictKey::Int(n)),
            Val::O(id) => {
                if let Some(HeapObj::WStr(units)) = self.heap.get(id) {
                    Some(DictKey::Str(units.clone()))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn dict_lookup_index(&self, id: u32, key: Val) -> Option<usize> {
        if let Some(k) = self.dict_index_key(key) {
            if let Some(HeapObj::Dict { index, .. }) = self.heap.get(id) {
                return index.get(&k).copied();
            }
            return None;
        }
        match self.heap.get(id) {
            Some(HeapObj::Dict { entries, .. }) => {
                entries.iter().position(|(k, _)| self.val_eq(*k, key))
            }
            _ => None,
        }
    }

    fn dict_rebuild_index(&mut self, id: u32) {
        let keys: Vec<(usize, Option<DictKey>)> = match self.heap.get(id) {
            Some(HeapObj::Dict { entries, .. }) => entries
                .iter()
                .enumerate()
                .map(|(i, (k, _))| (i, self.dict_index_key(*k)))
                .collect(),
            _ => return,
        };
        if let Some(HeapObj::Dict { index, .. }) = self.heap.get_mut(id) {
            index.clear();
            for (i, key) in keys {
                if let Some(key) = key {
                    index.insert(key, i);
                }
            }
        }
    }

    fn val_eq(&self, a: Val, b: Val) -> bool {
        match (a, b) {
            (Val::Unit, Val::Unit) => true,
            (Val::I(x), Val::I(y)) => x == y,
            (Val::F(x), Val::F(y)) => x == y,
            (Val::O(x), Val::O(y)) => match (self.heap.get(x), self.heap.get(y)) {
                (Some(HeapObj::WStr(p)), Some(HeapObj::WStr(q))) => p == q,
                (Some(HeapObj::Str(p)), Some(HeapObj::Str(q))) => p == q,
                _ => x == y,
            },
            _ => false,
        }
    }

    fn wrap_ret(&mut self, kind: u8, v: Val) -> Val {
        match kind {
            1 => {
                let tid = self.image.type_index("Result").unwrap_or(0);
                let o = self.alloc_obj(HeapObj::Enum {
                    ty: tid,
                    tag: 0,
                    fields: vec![v],
                    dropped: false,
                    rooted: 0,
                    deferred: false,
                });
                Val::O(o)
            }
            2 => {
                let tid = self.image.type_index("Option").unwrap_or(0);
                let o = self.alloc_obj(HeapObj::Enum {
                    ty: tid,
                    tag: 1,
                    fields: vec![v],
                    dropped: false,
                    rooted: 0,
                    deferred: false,
                });
                Val::O(o)
            }
            _ => v,
        }
    }

    fn wrap_unit(&mut self, kind: u8) -> Val {
        match kind {
            1 | 2 => {
                let name = if kind == 1 { "Result" } else { "Option" };
                let tid = self.image.type_index(name).unwrap_or(0);
                let o = self.alloc_obj(HeapObj::Enum {
                    ty: tid,
                    tag: 0,
                    fields: vec![Val::Unit],
                    dropped: false,
                    rooted: 0,
                    deferred: false,
                });
                Val::O(o)
            }
            _ => Val::Unit,
        }
    }

    fn make_err(&mut self, code: u32) -> Val {
        let winerr = self
            .image
            .types
            .iter()
            .position(|t| t.name == "WinError")
            .map(|i| i as u32);
        let err_obj = match winerr {
            Some(ty) => {
                let o = self.alloc_obj(HeapObj::Struct {
                    ty,
                    fields: vec![Val::I(code as i64)],
                    dropped: false,
                    rooted: 0,
                    deferred: false,
                });
                Val::O(o)
            }
            None => Val::I(code as i64),
        };
        let tid = self.image.type_index("Result").unwrap_or(0);
        let o = self.alloc_obj(HeapObj::Enum {
            ty: tid,
            tag: 1,
            fields: vec![err_obj],
            dropped: false,
            rooted: 0,
            deferred: false,
        });
        Val::O(o)
    }

    fn unwind(&mut self, f: FaultVal) -> Result<(), String> {
        let h = match self.handlers.pop() {
            Some(h) => h,
            None => return Err(format!("未捕获故障 {f:?}（guard 外逃逸）")),
        };
        let fault_obj = self.alloc_obj(HeapObj::Fault(f.clone()));
        self.frames.truncate(h.frame + 1);
        self.stack.truncate(h.stack_len);
        self.stack.push(Val::O(fault_obj));
        self.frames.last_mut().unwrap().ip = h.ip;
        self.native
            .log
            .push(format!("unwind to guard handler at ip {}", h.ip));
        Ok(())
    }

    fn describe_result(&self, v: Val) -> String {
        match v {
            Val::O(id) => match self.heap.get(id) {
                Some(HeapObj::Enum { tag, fields, .. }) => {
                    if *tag == 1 {
                        let e = fields.first().copied().unwrap_or(Val::Unit);
                        match e {
                            Val::O(w) => match self.heap.get(w) {
                                Some(HeapObj::Struct { fields: fs, .. }) => format!(
                                    "Err(WinError={})",
                                    self.heap.text(fs.first().copied().unwrap_or(Val::Unit))
                                ),
                                _ => format!("Err({:?})", e),
                            },
                            _ => format!("Err({:?})", e),
                        }
                    } else {
                        format!(
                            "Ok({})",
                            self.heap.text(fields.first().copied().unwrap_or(Val::Unit))
                        )
                    }
                }
                _ => self.heap.text(v),
            },
            _ => self.heap.text(v),
        }
    }
}

fn truthy(v: Val) -> i64 {
    match v {
        Val::I(x) => x,
        Val::F(x) => x as i64,
        Val::Unit => 0,
        Val::O(_) => 1,
        Val::Task(id) => i64::from(id != u32::MAX),
    }
}

/// 跑一个镜像到结束，返回统计报告。
///
/// 不挂调试器、不限步数的便捷入口；`run_image_with_debug` 是它的完整版。
pub fn run_image(image: &Image, entry: u32) -> Result<RunReport, String> {
    let mut vm = Vm::new(image);
    vm.run(entry)
}

/// 跑一个镜像，可挂调试器与步数上限。
///
/// 步数上限是给“用户代码死循环”兜底的：到上限返回错误而不是挂死进程。
pub fn run_image_with_debug(
    image: &Image,
    entry: u32,
    debugger: Box<dyn Debugger>,
) -> Result<RunReport, String> {
    let mut vm = Vm::new(image);
    vm.attach_debugger(debugger);
    vm.run(entry)
}

#[cfg(test)]
mod str_cow_tests {
    use super::*;
    use crate::codegen::FuncCode;
    use crate::ty::Ty;

    fn run(code: Vec<Instr>, wstrs: &[&str]) -> (String, u64, u64) {
        run_full(code, wstrs, &[])
    }

    fn run_full(code: Vec<Instr>, wstrs: &[&str], strs: &[&str]) -> (String, u64, u64) {
        let img = Image {
            modules: vec!["t".into()],
            types: Vec::new(),
            funcs: vec![FuncCode {
                index: 0,
                name: "Main".into(),
                module: "t".into(),
                locals: 4,
                ret: Ty::Unit,
                code,
            }],
            projs: Vec::new(),
            wstrs: wstrs.iter().map(|s| s.encode_utf16().collect()).collect(),
            strs: strs.iter().map(|s| s.to_string()).collect(),
            entry: 0,
        };
        let r = run_image(&img, 0).expect("运行失败");
        (r.result_text, r.str_copies, r.str_inplace)
    }

    #[test]
    fn unsigned_binops_interpret_bits_as_u64() {
        // 0xFFFF…FF（Val::I(-1)）按 uint 解释是最大值，不是 -1。
        let (q, _, _) = run(
            vec![
                Instr::ConstI(-1),
                Instr::ConstI(2),
                Instr::Bin(BinOp::DivU),
                Instr::Ret,
            ],
            &[],
        );
        assert_eq!(q, "9223372036854775807");

        let (r, _, _) = run(
            vec![
                Instr::ConstI(-1),
                Instr::ConstI(10),
                Instr::Bin(BinOp::RemU),
                Instr::Ret,
            ],
            &[],
        );
        assert_eq!(r, "5");

        let (lt, _, _) = run(
            vec![
                Instr::ConstI(-1),
                Instr::ConstI(1),
                Instr::Bin(BinOp::LtU),
                Instr::Ret,
            ],
            &[],
        );
        assert_eq!(lt, "0");
    }

    #[test]
    fn literal_concat_reuses_left_buffer() {
        // 左侧是本次新分配的独占串 → 原地 extend，零拷贝。
        let (text, copies, inplace) = run(
            vec![
                Instr::ConstWStr(0),
                Instr::ConstWStr(1),
                Instr::Bin(BinOp::Add),
                Instr::Ret,
            ],
            &["ab", "cd"],
        );
        assert_eq!(text, "abcd");
        assert_eq!((copies, inplace), (0, 1));
    }

    #[test]
    fn concat_after_read_copies_once() {
        // 槽位读过一位 → 对象有别名 → 必须拷贝，不能原地改写。
        let (text, copies, inplace) = run(
            vec![
                Instr::ConstWStr(0),
                Instr::Store(0),
                Instr::Load(0),
                Instr::ConstWStr(1),
                Instr::Bin(BinOp::Add),
                Instr::Store(1),
                Instr::Pop,
                Instr::Load(1),
                Instr::Ret,
            ],
            &["ab", "cd"],
        );
        assert_eq!(text, "abcd");
        assert_eq!((copies, inplace), (1, 0));
    }

    #[test]
    fn slot_append_is_in_place_when_sole_owner() {
        let (text, copies, inplace) = run(
            vec![
                Instr::ConstWStr(0),
                Instr::Store(0),
                Instr::ConstWStr(1),
                Instr::Builtin {
                    op: BuiltinOp::StrAppend,
                    aux: 0,
                },
                Instr::Store(0),
                Instr::Pop,
                Instr::Load(0),
                Instr::Ret,
            ],
            &["ab", "cd"],
        );
        assert_eq!(text, "abcd");
        assert_eq!((copies, inplace), (0, 1));
    }

    #[test]
    fn slot_append_copies_when_aliased() {
        let (text, copies, inplace) = run(
            vec![
                Instr::ConstWStr(0),
                Instr::Store(0),
                Instr::Load(0),
                Instr::Pop,
                Instr::ConstWStr(1),
                Instr::Builtin {
                    op: BuiltinOp::StrAppend,
                    aux: 0,
                },
                Instr::Store(0),
                Instr::Pop,
                Instr::Load(0),
                Instr::Ret,
            ],
            &["ab", "cd"],
        );
        assert_eq!(text, "abcd");
        assert_eq!((copies, inplace), (1, 0));
    }

    #[test]
    fn utf8_string_append_is_also_in_place() {
        // `String`(UTF-8) 与 `WStr` 共用同一条 COW 路径，只是缓冲换成了 String。
        let (text, copies, inplace) = run_full(
            vec![
                Instr::ConstStr(0),
                Instr::Store(0),
                Instr::ConstStr(1),
                Instr::Builtin {
                    op: BuiltinOp::StrAppend,
                    aux: 0,
                },
                Instr::Store(0),
                Instr::Pop,
                Instr::Load(0),
                Instr::Ret,
            ],
            &[],
            &["pen", "umbra"],
        );
        assert_eq!(text, "penumbra");
        assert_eq!((copies, inplace), (0, 1));
    }
}

#[cfg(test)]
mod deep_drop_tests {
    use super::*;
    use crate::codegen::FuncCode;

    fn empty_image() -> Image {
        Image {
            modules: vec!["t".into()],
            types: Vec::new(),
            funcs: vec![FuncCode {
                index: 0,
                name: "Main".into(),
                module: "t".into(),
                locals: 1,
                ret: crate::ty::Ty::Unit,
                code: vec![Instr::Ret],
            }],
            projs: Vec::new(),
            wstrs: Vec::new(),
            strs: Vec::new(),
            entry: 0,
        }
    }

    /// 深链 >64 层必须靠 deferred_drops 队列放完。
    /// 旧实现在 depth>64 时直接返回，链尾整段留在堆里。
    #[test]
    fn chain_deeper_than_recursion_limit_is_fully_released() {
        let img = empty_image();
        let mut vm = Vm::new(&img);
        let n = 200u32;
        let mut next = Val::Unit;
        for _ in 0..n {
            let id = vm.heap.alloc(HeapObj::Struct {
                ty: 0,
                fields: vec![next],
                dropped: false,
                rooted: 0,
                deferred: false,
            });
            next = Val::O(id);
        }
        assert_eq!(vm.heap.live_objs, n as usize);
        vm.release_value(next, 0).expect("release failed");
        assert_eq!(
            vm.heap.live_objs, 0,
            "深链释放后仍留下 {} 个对象",
            vm.heap.live_objs
        );
        assert!(vm.deferred_drops.is_empty(), "deferred 队列没排空");
    }
}




