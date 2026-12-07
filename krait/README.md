# Krait 编译器（kc / krait）

Krait 是编译到 Umbra 运行时的静态类型语言。真源是 `..\..\文档\Krait-语言规范-v0.1.docx`，本目录只放实现。

## 现状

`kc` 是完整前端加一个能跑的 VM：`check`、`build`、`run`、`disasm`、`test`、`bcl`、`fmt`、`doc`、`pkg`、`cbyte`、`index` 十一个子命令都有真实现，没有"未实现（退出码 2）"的分支；`run` 还支持 `--gc-trace`、`--break N`、`--step N` 与交互式 `--debug`。

本版该做的四件事都做完了，差距只剩设计上明确不做的那几条（见 `..\.ops\krait_spec.md` 附录 G）：

- **9.5 线程池**：`kc run --async-threads N`（N>1）起 N 个常驻 worker，`spawn` 出来的任务真并发；任务之间只搬可复制的值，对象/闭包/任务/句柄跨线程报 K-A010；有 `Var` 全局时开线程池直接拒绝（K-A010）。`[thread]` 标注仍不提供（由运行时线程数决定，不由函数声明决定）。`dev\run_async.ps1` 里有双线程 2 倍速与输出一致的门禁。
- **deps 依赖链**：`kc build`/`kc check` 递归读 `krait.toml`，每个依赖包各产一份 UMBX，根模块头写 `deps`；`dev\deps` 是两层依赖的回归工程，`dev\run_tools.ps1` 的门禁会验。
- 4.4 的用户泛型 kind 已落地：`kind Box<T> { T item; }`、`Box<int>`、多形参与嵌套都支持，运行期擦除；泛型**函数**仍不开放（K-S101）。`dev\spec\run\t_generics.krt` 是回归用例。
- 5.4 的可变全局已落地：`Var counter: int = 0;`，初始化在 main 之前跑，`dev\spec\run\t_global.krt` 是回归用例。

```powershell
cargo build
.\target\debug\kc.exe run dev\examples\runnable\m2_lang.krt
.\target\debug\kc.exe build -o out.umbx dev\examples\runnable\m2_basics.krt
.\target\debug\kc.exe disasm out.umbx

pwsh -NoProfile -File dev\run_spec.ps1       # 负例码号、正例、18 章示例、spec\run 下逐个 kc run
pwsh -NoProfile -File dev\run_examples.ps1   # 5 个样例逐字符比对 golden
pwsh -NoProfile -File dev\run_bcl.ps1        # 208 条 BCL，正常/边界/异常三态，交叉核对 bcl.yaml
pwsh -NoProfile -File dev\run_async.ps1      # 9.7 六个异步用例
pwsh -NoProfile -File dev\run_tools.ps1      # 工具链 16 关
cargo test                                   # 33 项单测
```

11.2 的"结构体按值传"用 `dev\ffi\probe.rs` 编出的 `kraitprobe.dll` 验（8 字节走寄存器、16 字节走"指向副本的指针"）：

```powershell
rustc --crate-type=cdylib -O dev\ffi\probe.rs -o kraitprobe.dll   # 已随仓库提交，改了探针才需要重编
.\target\debug\kc.exe run dev\spec\run\t_struct_val.krt
```

`molt` 是 Python → Krait 的迁移器，独立二进制：

```powershell
.\target\debug\molt.exe check dev\molt\src\a_clean.py
.\target\debug\molt.exe convert --level auto -o dev\molt\out dev\molt\src
```

## 目录

```
src\lex.rs       词法：token、行列、字符串插值、语句自动结束、两种块模式
src\parse.rs     语法：递归下降 + 错误恢复，诊断码就地报
src\ast.rs       语法树
src\diag.rs      诊断码表与三行渲染（13.2、13.4）
src\sema.rs      类型检查：标注、比对、可空收窄、重载、类约束、extern 空间、K-F* 段
src\codegen.rs   AST → UMBX：栈槽、行号表、异常表、panic 表、extern 表
src\umbx.rs      UMBX 模块头与操作码的编码/解码/反汇编（14.2、21.3）
src\vm.rs        Umbra 运行时：栈机、闭包、异常、任务调度、BCL 内建方法
src\gc.rs        两套回收：VERDICT 与 ARC-GC（15 章）
src\bcl\         208 条 BCL 实现（40 必需 + 16 扩展 + 152 第二批）+ `bcl.yaml` 状态表
src\ffi.rs       extern 互操作：LoadLibrary/GetProcAddress 缓存、宽度转换、回调 thunk
src\fmt.rs       `kc fmt`：空白级格式化（21.5）
src\doc.rs       `kc doc`：从源码抽 API 出 Markdown
src\pkg.rs       `kc pkg`：krait.toml / krait.lock / SHA-256
src\cbyte.rs     `kc cbyte`：.cbyt 容器与 COFF 符号表核对（K-F040）
src\molt_core.rs Python → Krait 迁移器
dev\spec\neg\    负例，文件名带期望码号
dev\spec\pos\    正例：花括号块、缩进块各一条
dev\spec\run\    可执行用例（转义、重抛、FFI 探针……）
dev\examples\    规范第 18 章 Baily 索引核心与 4 个可跑样例
dev\bcl\         208 条 BCL 的三态用例
dev\async\       9.7 六个异步用例
dev\pkg\         包管理夹具：demo_lib / demo_app / bad_app
dev\cbyte\       .cbyt 夹具（demo.obj 由 rustc --emit=obj 生成）
dev\molt\        迁移语料与产物（A/B/C 三级）
```

## 两个实现决定（与规范正文的关系）

一，**缩进块在词法层改写成花括号块**，合成 `{` `}`，行号沿用原行。规范 3.2/3.6 说缩进不参与语义、不解析 Python 缩进块，但口径要求"两种模式一个文件只用一种，混用报 K-S001"且"两种写法编出的 UMBX 必须同构"。词法层归一化让语法层只有一种块，同构由构造保证，也不需要第二套解析器。

二，**`module`、`returns`、`match`、`assert`、`private` 这些词按词形匹配**。它们没进规范 2.5 的 48 个关键字表，但在各自位置不会歧义，所以按词处理而不是加进关键字表——加表会把它们变成不能做字段名的保留字，与 2.5 最后一段的口径冲突。`gc` 也按词形识别，但只用来报 K-S110——回收策略不是语言的一部分。

## 回收策略由编译器决定

源码里没有开关：写 `module X gc = verdict;` 报 K-S110，`kc test --gc-override` 与 `kc run --gc-override` 一律退出 2。分工固定：

- Krait 与 Penumbra 代码：VERDICT（编译期定析构时机，运行期三值裁决；Escrow 按 CORONA / TRYREAP 逐拍再判）。
- Python 兼容层与 Python C 扩展互操作：ARC + 非移动 GC。

## 输出：print / Print / Console 都是一回事

`print`、`Print`、`Console.println`、`Console.WriteLine`、`Console.write_line` 是同一件事（多参用空格连、末尾换行）；`Console.print` / `Console.Write` 不换行。写 C# 语感不该被语言拒绝。

## 验收

一条命令验完：`pwsh -NoProfile -File dev\run_all.ps1`（10 关：单测 / 规范用例 / 5 个 golden / BCL 208 条 / 异步 6 用例 / 工具链 16 关 / 规范 1–21 章对照 / K2 判据 / CORONA 五条 / fmt 幂等 / 性能基准）。

Baily（第 18/19 章的验证程序本体）按用户口径排除：`dev\examples\ch18_baily.krt` 只作语法/类型/代码生成的靶子，19.3 的五个数字随它一并排除。工具链自己的硬指标（16.2 的"10 万行 3 秒内出错误列表"）已实测：100672 行 / 706 ms（release），见 `dev\bench.ps1`。

其余已落地：

- **16.1 索引**：`kc index <目录>` 从语法树取符号写 `.krait-index.json`，`--check` 做一致性回归。
- **16.1 断点 / 单步**：`kc run <文件> --debug [--break N]...` 进交互调试：入口先停一次，之后 `c/n/s/f` 继续/步过/步入/跳出、`b N`/`d N` 增删断点、`p N` 看槽、`watch N`、`info`、`q` 退出；停止时打 `@@STOP/@@FRAME/@@LOCAL/@@WATCH/@@OUT/@@END` 文本协议，与 Penumbra 调试器同一套，IDE 因此能直接驱动。旧的 `--break N` / `--step N` 一次性停机快照保留，不传 `--debug` 时行为不变。
- **6.5 析构**：`deinit(self)` 在返回边界对"最后一个持有者刚消失"的对象触发（`pending_deinit` 在 exec 安全点上跑），每个对象最多一次。
- **16.2 / 21.5**：`kc build|run <.kproj>` 可用，`run` 的 `--` 之后原样当程序参数。
- **16.1 IDE**：Antumbra Studio（`antumbra.exe`，eframe/egui）打开 `.kproj` 即把工作区切到源码目录，构建/运行/检查/反汇编都走 `kc`，着色、大纲、诊断与 `kc index` 符号表在同一个窗口里；同一个窗口也能开 Penumbra 工程，`F2` 改名、`F12` 转到定义、补全都按当前语言走。Krait 工程的调试与 Penumbra 同一条路径：行号槽点断点、`F5` 启动调试、暂停后跳行高亮、`F10/F11/Shift+F11` 步过/步入/跳出、调用栈与局部/形参面板、监视槽；`工程 → 引用管理...` 编辑 `krait.toml` 的 `[dependencies]`（构建与 `kc pkg verify` 真正读的清单，不碰 `krait.lock`），`工程 → 项目管理（Facula）` 起快照工具。唯一不适用的是窗体设计器（Krait 不自带 GUI 库）。早期 WPF 外壳（`antumbra.ps1` / `ant.cmd`）已删除，不再维护。

## 两处实现口径

- **11.2 结构体按值传与返回值**：入参 ≤8 字节打成 8 字节原始值进一个整数槽；>8 字节按 MS x64 ABI 传"指向副本的指针"（`Keep` 保活到调用返回）。返回值同样分两种：≤8 字节在 RAX（包成 8 字节缓冲）；>8 字节走 sret —— 隐藏的 `W_PTRBUF` 首参由 caller 用 `ffi.buf/1` 分配、callee 填、VM 交回，再按自然对齐 `ffi.unpack_field/3` 拆回对象。尺寸取 `assert sizeof(X) == N`（缺它报 K-F011）。`ffi::call_int` 支持 0–8 参（sret 会多吃一个槽）。
- **5.5 lambda 与捕获**：lambda 写成 `def(int x) returns int { ... }`（表达式位置）。无捕获时是裸函数值，可直接当 delegate；有捕获时打成 `closure.new`（`V::Closure(下标, 捕获表)`，调用走 `call.value/N`）。捕获默认按值；写 `&name` 按引用 —— 外层变量声明时就装进单元素盒子，闭包与创建点共享同一个 `Rc`，此后外层再赋值报 K-T070。按引用捕获形参报错，要求先落到局部变量。
