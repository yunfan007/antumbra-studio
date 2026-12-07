# 字节码与运行器

本文件说明 `pnb` 的编译产物与执行模型：整体管线、值模型、帧模型、指令集、编码、`guard` 展开、句柄关闭点、整图格式、投影调用 ABI。目标是让人能读懂 `pnb dis` 的输出并核对 `vm.rs` 的行为。

## 1 管线

```
.pnb 源码 ──lexer──▶ tokens ──parser──▶ ast ──sema/sema_check──▶ World（类型表/函数表/符号）
                                                       │
                                             codegen（每模块）
                                                       ▼
                                             ModuleCode：函数字节码 + 常量池
                                                       │
                                              format::assemble（常量池重映射、函数落位）
                                                       ▼
                                             Image（.pnbx）──vm::run_image──▶ RunReport
```

`check` 走前半到 `link_diags`；`build` 写 `.pnbo` 与 `.pnbx`；`run` 编译后直接在内存里组 `Image` 执行；`run --image` 只读 `.pnbx`。

`build --backend native` 在 `World` 之后走另一条支路：不生成 `ModuleCode`/`Image`，而是由 `native_asm.rs` 读取入口模块的标量函数签名与已解析 AST，输出 MASM `.asm`、C++ `.h` 和 `.abi.json`。两条支路共享同一套词法/语法/语义/链接期诊断；原生支路只接受 Unit/Prim/bool 参数与返回值，其余函数被跳过或报错。详见 `docs/reference/原生ABI.md`。

## 2 值模型

```rust
enum Val { Unit, I(int64), F(float64), O(uint32) }   // O = 堆对象 id
```

堆对象（`HeapObj`）：

| 变体 | 承载 |
| --- | --- |
| `Struct { ty, fields }` / `Enum { ty, tag, fields }` | 聚合值 |
| `WStr(Vec<uint16>)` / `Str(String)` | 字面量与 `String` |
| `Buffer { bytes, cap }` | `BytesMut` / `WStrBuf` |
| `Handle { native, kind, abi, closed }` | 叶：可关闭资源；`closed` 记录幂等关闭 |
| `Cell(Val)` | 标量取引用时的装箱 |
| `Fault(FaultVal)` | `Seh(code)` / `Cxx(name)` / `Aborted` |
| `Func(uint32)` | 函数引用（`callback` 的结果） |
| `Retained` / `Weak` | ARC 占位（计数记录，不执行 deinit） |

标量（`int32/uint32/int64/uint64/intptr/uintptr/float64/bool`）直接放 `Val::I`/`Val::F`；`WStr` 字面量在 `Val::O` 指向 `WStr` 对象。字段按"字段编号"访问，编号与类型声明顺序一致。

## 3 帧与栈

- 一个操作数栈（`Vm.stack`），跨帧共享；每个帧有自己的定长槽数组 `slots[locals]`。
- 参数占 `slots[0..argc]`，局部变量从 `argc` 起编号；`Store(s)` 弹栈写槽并**保留值在栈上**（便于 `let x = …` 之后立刻使用），`Load(s)` 压槽值。
- `Call { func, argc }`：弹 `argc` 个实参（逆序后）→ 压新帧 → 执行；被调 `Ret` 弹帧并把返回值压回调用者栈顶。
- `Ret`：弹帧、压返回值；栈空则结束。
- `Try`：弹 `Result`；`Ok` 则压回载荷继续；`Err` 则**弹掉当前帧**，把载荷直接压回调用者栈顶（等价于"立即以 `Err` 返回"）。

## 4 指令集

固定 1 字节操作数 + 立即数（uint32/uint64 小端；跳转目标是**指令下标**，不是字节偏移）。

| 码 | 指令 | 操作数 | 语义 |
| --- | --- | --- | --- |
| 0x00 | `nop` | — | 空操作 |
| 0x01 | `line` | uint32 | 源码行，仅用于诊断/反汇编 |
| 0x02 | `const.int64` | int64 | 压整数 |
| 0x03 | `const.float64` | float64 位模式 | 压浮点 |
| 0x04 | `const.wstr` | uint32 | 压宽字符串常量（池下标） |
| 0x05 | `const.str` | uint32 | 压 `String` 常量 |
| 0x06 | `const.unit` | — | 压 `()` |
| 0x07 | `load` | uint32 槽 | 压槽值 |
| 0x08 | `store` | uint32 槽 | 弹栈写槽并保留值 |
| 0x09 | `pop` | — | 丢栈顶 |
| 0x0a | `dup` | — | 复制栈顶 |
| 0x0b | `bin` | uint8 运算 | 弹 b、a，压 `a op b`；运算见下表 |
| 0x0c | `un` | uint8 运算 | 一元：`neg` / `not` / `bitnot` |
| 0x0d | `jmp` | uint32 | 无条件跳 |
| 0x0e | `jz` | uint32 | 栈顶为假则跳（弹栈） |
| 0x0f | `jnz` | uint32 | 栈顶为真则跳（弹栈） |
| 0x10 | `call` | uint32 函数, uint32 argc | 调本语言函数 |
| 0x11 | `call.proj` | uint32 投影, uint32 argc | 调投影函数 |
| 0x12 | `ret` | — | 返回 |
| 0x13 | `new.struct` | uint32 类型, uint32 字段数 | 弹字段值建结构体 |
| 0x14 | `new.enum` | uint32 类型, uint32 tag, uint32 载荷数 | 建枚举值 |
| 0x15 | `get.field` | uint32 字段号 | 弹聚合，压字段 |
| 0x16 | `set.field` | uint32 字段号 | 弹值、弹聚合写字段（不压回；赋值语句由生成器自行 `dup` 聚合） |
| 0x17 | `enum.tag` | — | 弹枚举，压 tag |
| 0x18 | `enum.field` | uint32 序号 | 弹枚举，压第 n 个载荷 |
| 0x19 | `ref` | — | 取引用：聚合直接复用对象 id，标量装箱成 `Cell` |
| 0x1a | `try` | — | `Result` 的 `?` |
| 0x1b | `cast` | uint8（0 int64→float64 / 1 float64→int64 / 2 截断到 32 位） | 标量转换 |
| 0x1c | `builtin` | uint8 op, uint32 aux | 内建，见下 |
| 0x1d | `guard.begin` | uint32 handler | 登记 `(frame, ip, stack_len)` |
| 0x1e | `guard.end` | — | 注销最近一层 handler |
| 0x1f | `close.slot` | uint32 槽 | 关闭槽中句柄（已关闭则空操作） |
| 0x20 | `raise` | — | 栈顶是 `Fault` 对象，主动抛 |
| 0x40 | `spawn` | uint32 函数, uint32 argc | 建任务：弹出实参，入队一个 `Task` 值（不执行函数体） |
| 0x41 | `await` | — | 弹 `Task`：已完成则压结果；否则保存当前任务并让出，完成后再压结果 |

二元运算编码：`add 0, sub 1, mul 2, div 3, rem 4, and 5, or 6, xor 7, shl 8, shr 9, eq 10, ne 11, lt 12, le 13, gt 14, ge 15`。`add` 在两操作数都是字符串对象时表示拼接（见第 12 节）。

内建（`builtin.op`）：`zeroed 0`（按类型索引构造全零聚合）、`null.handle 1`、`with_capacity 2`（建缓冲）、`callback 3`（函数索引 → `Func` 对象）、`upgrade 4`（弱引用升级，返回 `Option<Retained<T>>` 并在目标存活时 AddRef）、`noop 5`；`root.pin 6` / `root.unpin 7` / `root.raw 8`；`retained.clone 9`；`pinned.new 10` / `pinned.raw 11`；`String` 方法 `str.length 12` … `str.to_string 22`；`List<T>` 的 `list.new 23` … `list.clear 34`；`Dictionary<K,V>` 的 `dict.new 35` … `dict.clear 43`；`retained.downgrade 44`（建弱引用，不增强计数）。

`String` 方法以“接收者在栈底、参数依次在上”的约定传入；`List` / `Dictionary` 方法同样先压容器，再压实参。容器对象是新堆对象 `HeapObj::List { items }` / `HeapObj::Dict { entries }`；`drop` 时递归析构元素。`Dictionary` 的当前实现是线性查找，键用 `Val` 值/文本比较，不是哈希表。

`str.append 51`：`s += v` 的字符串专用路径，`aux` 是目标槽号。它**不先 `load`**，而是把槽里的值取走（槽位清为 `Unit`），因此独占缓冲可以原地追加；标量与 `"a" + "b"` 则分别走 `load/bin/store` 与 `bin add`。

## 5 `guard` 的字节码形态

`m3_guard.pnb` 的 `Trap` 函数（`pnb dis dev\examples\m3_guard.pnb --proj proj`）：

```
0000  guard.begin 0011          ; 登记处理程序
0001  const.int64 2
0002  call.proj p0/1            ; diag.fault(2)
0003  pop
0004  const.wstr #0
0005  call.proj p1/1            ; diag.trace(...)
0006  pop
0007  const.int64 0
0008  guard.end
0009  new.enum t1/0/1           ; Ok(0)
0010  jmp 0012
0011  new.enum t1/1/1           ; Err(Fault)
0012  ...
```

规则：

1. `guard.begin` 记下当前帧、handler 地址与栈高；`guard.end` 弹出。
2. 体内正常结束 → 构造 `Ok(v)`；跳过后面的 handler。
3. 体内 `raise`（或投影返回 `Outcome::Fault`）→ `unwind`：弹 handler、截断到 handler 所在帧、栈截断到登记高度、压 `Fault` 对象、跳 handler。
4. handler 只做一件事：`Err(fault)`。因此 `guard` 表达式的静态类型恒为 `Result<T, Fault>`。
5. 展开不执行用户 `deinit`；句柄关闭由 `close.slot` 在正常出口或显式调用处完成（见下）。

## 6 句柄关闭点

- 每个 `handle` 局部占一个槽；`sema` 记录槽号与"是否已移交/已关闭"。
- 显式 `CloseHandle(h)` 生成 `call.proj CloseHandle/1`，其后不再补关闭。
- 作用域结束（`let` 块）、`return` 语句、函数出口 `gen_module` 都会对"仍存活且未移交"的句柄槽发 `close.slot`。
- VM 的关闭是幂等的：`Handle.closed` 为真时直接返回；日志只记一次 `close File#256`。因此"显式关闭 + 出口兜底"不会双重释放，也不会重复日志。
- 伪句柄（`release: none`）不进入关闭清单。

`m1` 的出口可见 `close.slot s1`；`m9` 完全不写 `CloseHandle`，出口同样关闭，日志与 `m1` 一致。

## 7 投影调用 ABI

`call.proj p/argc`：

1. 弹 `argc` 个实参并还原顺序。
2. 按 `ProjInfo { abi, name, ret_kind }` 调 `native::call`。
3. `Outcome` 五态：
   - `Value(v)` → 按 `ret_kind` 包成具体值 / `Ok(v)` / `Some(v)`；
   - `Unit` → `()` / `Ok(())`（`ret_kind=1` 时）；
   - `ErrWin(code)` → `Err(WinError(code))`；
   - `Fault(f)` → `unwind(f)`；
   - `CallFn(func, args)` → 压新帧执行本语言函数（窗口过程分发），返回值丢弃。
4. 实参的传递语义（投影内部 `ptr` / `move` / `value` / `out`）在**检查期**已核对；`ptr` 只是按地址传的标记，语言层按 pointee 值检查，源码没有借用/指针类型；运行时统一按值传 `Val`，聚合是共享的堆对象 id，因此"移交"不改所有权标记。

`RegisterClassExW` 读 `WNDCLASSEX` 字段 2 的函数索引记入 `native.wndproc`；`DispatchMessageW` 取出 `MSG` 的前四个字段，返回 `CallFn(wndproc, [hwnd, msg, wparam, lparam])`。这就是 `m2` 日志 `dispatch message 0x000F -> fn#0` 的来源。

## 8 整图格式 `.pnbx`

小端、定长字段、无第三方序列化：

```
"PNBX" | uint32 version=8 | uint32 entry
uint32 模块数 | 每个：字符串
uint32 类型数 | 每个：名字, size, align, is_enum, 字段数, 变体数, deinit 函数索引, linear, external_cycle, may_cycle, flags
uint32 函数数 | 每个：名字, 所属模块, locals, 字节码（uint32 长度 + 指令流）
uint32 投影数 | 每个：名字, abi, 模块, ret_kind
uint32 宽字符串池 | 每个：uint32 码元数 + uint16 序列
uint32 字符串池   | 每个：uint32 字节数 + UTF-8
```

版本 1 没有 `deinit` 字段，读取端按缺省 `uint32::MAX`（无用户析构）兼容旧图；版本 2 起每个类型携带 `deinit` 函数索引；版本 3 起新增 `String` 方法与 `List<T>` / `Dictionary<K,V>` 的内建操作码；版本 5 起携带 `linear`；版本 6 起携带 `external_cycle`（`[cycle(external, "…")]` 的运行期事实）；版本 7 起携带 `may_cycle`（类型强引用图 SCC 预过滤）；版本 8 起携带 `flags`（`VF_LINEAR` / `VF_ACYC` / `VF_CYCLE` / `VF_EXTERNAL` / `VF_OPAQUE`）；版本 9 起携带 `TypeInfo.field_names`（按声明顺序的 struct 字段名，供调试器与 IDE 具名展示）。读取端接受 1–9，旧版本的 `flags` 由 `linear` / `may_cycle` / `external_cycle` 回退计算，旧版本的字段名为空。

`opcode 0x30` = `new.escrow ty/n/site`，`0x31` = `new.escrow.enum ty/tag/n/site`：前三个操作数是类型索引、载荷个数（枚举为变体号）与站点号，`site` 当前是分配点源码行号。`new.escrow` 只由 `codegen` 对 `TypeInfo.flags` 含 `VF_CYCLE` 的 struct 分配发出；`new.escrow.enum` 同理用于枚举变体。`dis` 显示为 `new.escrow t27/2/s11`。VM 的 `Heap::open_escrow` 把站点记进 `escrow_sites`，候选簇在 `verdict_pass` 里读 `cluster_external_in` 做三值裁决。

`.pnbo` 是同构的单模块版本（魔数 `PNBO`）。`format::assemble` 做两件事：把每模块常量池重映射到整图池（`ConstWStr/ConstStr` 下标整体偏移），按 `FuncCode.index` 把函数落到整图的全局索引空间。这两步是必需的：早期版本漏了偏移，导致第二个函数起打印出别的字符串。

## 9 执行报告

`run_image` 返回 `RunReport { steps, str_copies, str_inplace, tasks, task_switches, result, result_text, log, stdout }`。`main.rs` 打印日志、步数、`字符串 拷贝 N / 原地 M`、`任务 派生 N / 切换 M`、结果；`Ok(())` / 整数 / `Err(...)` 各有稳定文案，回归脚本按文案断言。两个字符串计数就是第 12 节 COW 的可观测面：`拷贝` 是整串复制次数，`原地` 是复用左侧缓冲的次数。两个任务计数是协程调度的可观测面：`派生` 是 `spawn` 建出的任务总数，`切换` 是调度器切换当前任务的次数（含首次进入根任务）。

### 9.1 协程任务与调度器

- 任务表 `tasks: Vec<TaskRec>`，下标就是 `Val::Task` 的载荷；每个 `TaskRec` 自己保存 `frames` / `stack` / `handlers`（即完整可挂起的执行上下文）、`state`（`Ready`/`Running`/`Waiting`/`Done`）、`result`（完成后复用）与 `waiters`（在等它的任务）。
- `spawn` 只把实参和函数索引记进新任务并入队，**函数体不执行**；直到该任务被调度或有人 `await` 它。
- `await` 时：目标已完成 → 直接压结果；否则把当前任务标 `Waiting`、登记到目标的 `waiters`，`save_active` 把当前帧栈/求值栈/处理器挪进任务记录，再从 `ready` 队列取下一个任务 `activate`。
- 一眼可判的两个边界：单线程**协作式**（不抢占，只在 `await`/返回处切换）、FIFO（`VecDeque` 就绪队列，顺序确定）；根任务结束后不再运行剩余任务。
- 死锁诊断：没有就绪任务而仍有 `Waiting` 时，报错里列出每个等待任务的 `#id(func 索引)`，而不是只给一个数量。

## 10 调试入口

- `pnb dis … --fn <name>`：单函数反汇编，`--fn` 省略则全部。
- `pnb types …`：整图类型表（名字、尺寸、字段数），用于核对 `zeroed` 的类型索引与布局。
- `pnb link …`：打印模块数、强持有边数、`cycle(accepted)` 计数，便于确认 SCC 输入。
- 运行日志中的 `#256`/`#512` 是运行器句柄值；`fn#0` 是函数索引，不是类型索引。

## 11 自包含 exe（VM + 附加中间码）

`pnb build --exe app.exe` 或 `pnb pack --image x.pnbx -o app.exe` 会把整张 `.pnbx` 附加到当前 `pnb` 可执行文件尾部：

```
[PNB 宿主可执行文件（PE 或 ELF）]
[.pnbx 字节]
[8 字节 "PNBEXE01"][8 字节 uint64 小端长度]
```

- 宿主仍是普通 exe；PE 加载器忽略文件尾的 overlay，不把它当代码段。
- 启动时 `main` 先读自身尾部；magic 与长度校验通过后，从 `total - 16 - len` 读出 `.pnbx`，交给 `format::read_pnbx` 解析成 `Image`，再由 `vm::run_image` 执行。
- 无参数启动跑默认入口；`--fn <name>` 指定入口。带其他 CLI 参数时仍按工具链模式运行。
- 附加的是**中间码**，不是宿主机器码；VM 仍要解码指令、做类型/常量池解析和运行时检查，才能执行。
- 若宿主自身已有 overlay，`pack_image` 先从尾部区间截掉旧 payload，再附加新整图，避免重复叠加。
- 产物是分发便利，不是新的代码生成后端；它不改变 `vm.rs` 的指令语义，也不产生可被 CPU 直接执行的 Penumbra 机器码。

## 12 字符串的值语义与写时复制

`WStr` / `String` 在语言层是值类型：`+`、`+=` 可用，赋值、传参、返回都不产生可见别名。运行器不为每个字符串维护计数，只用**一个布尔标记**表达"这份缓冲是否还有第二份引用"（`Heap::str_alias`，按对象 id 平铺）。

- **置位点**（读出一份已有引用、而原处仍持有的指令）：`load`、`dup`、`get.field`、`enum.field`、`list.get`、`list.get_or_default`、`dict.get`、`dict.get_or_default`、`try` / `try.catch` 取出的载荷。原则只有一条：**多出一份引用就置位**。
- **复位点**：不存在。标记一旦置位就跟着对象到死；新分配的对象（字面量、拼接结果、`str.substring` 等）为 `false`。
- **拼接规则**（`Vm::concat_strings`，`+` / `+=` / 插值 `value.concat` 共用）：
  1. 左侧是字符串对象且 `str_alias == false` → 在它的缓冲上 `extend`，返回**同一个对象 id**（零拷贝）；
  2. 否则克隆左侧缓冲再追加，返回新对象（一次拷贝，结果独占）。
- **`s += v` 为什么能摊还 O(1)**：`str.append` 直接把槽里的值取走（槽位清空），没有先 `load`，所以槽内那份不因"读一位"被判成别名。循环里 `s += x` 每次都是原地 `extend`；`pnb run` 的 `原地 M` 会随迭代数增长，`拷贝 N` 不增长。
- **退化情形（有意保守）**：只要中途读过一次槽（`print` / 传参 / `+` 的另一侧），该对象就被置位，之后对它的追加会先拷贝一次；拷贝后的新对象独占，后续追加恢复原地。这是"读一位即可能别名"的代价，换来的是漏标即静默破坏值语义的反面——宁可多拷一次。
- **不做的事**：不维护引用计数、不做缓冲区池化、不与 VERDICT 的簇账本交互（字符串是 T1 叶子，无 `deinit`、无出向边、不参与环裁决，见 `docs/VERDICT-内存管理理论.md` 第 16 节）。

验证程序 `dev/examples/str_cow.pnb` 覆盖：赋值后追加不改原值、显式拼接两侧不变、链式拼接只拷一次、20000 次循环追加（`原地 20004` / `拷贝 5`，全程 0.14 s）、函数返回后追加、容器取值后追加、插值不改被插值变量。单元测试 `vm::str_cow_tests` 用五条最小字节码序列钉住"独占即原地 / 别名即拷贝"，其中一条专测 `String`(UTF-8) 与 `WStr`(UTF-16) 走同一条路径。




