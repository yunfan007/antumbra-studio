# Penumbra · 半影

**一门只面向 Windows 的系统级编程语言。**

词法、类型系统、字节码 VM、原生 x64 后端、窗体设计器、IDE、第二语言 Krait —— 全部在这个仓库里，没有 .NET，没有 LLVM，没有 Web 运行时。

`v1.0.0` ｜ `Windows x64` ｜ `MIT`

---

## 为什么还要再造一门语言

Windows 上已经有三条路：C++ 承担一切，C# 托管一切，Rust 借 `unsafe` 曲线救国。它们都能写出 Windows 程序，但都要你先接受一批和 Windows 本身无关的包袱：C++ 的未定义行为与手工生命周期，C# 的 CLR 与 GC 停顿，Rust 的借用检查与 FFI 摩擦。

Penumbra 的出发点很窄：**如果从 Win32 出发重新设计一门语言，只服务 Windows，会得到什么？**

答案收敛成三条规则：

**一、地址不可表达，能力可以表达。** 语言里没有裸指针。你持有的是 `handle<T>` —— 有类型、有确定关闭点、必须 `move` 的线性值。句柄即能力；缓冲区是"起点 + 长度 + 单位"的有界区间；字符串是只读视图。Win32 里那些"指针其实是某个对象的访问凭据"的约定，在这里第一次变成了类型。

**二、引用图在链接期封闭。** 本语言对象之间的引用边在编译期完全确定。外部世界的一切只能以"叶"的形态进入程序：叶有类型、有确定的关闭点，但叶与叶之间、叶与外部之间不进入引用图。于是"图在编译期已知"这件事成立 —— 这是后面一切确定性的地基。

**三、回收是确定的。** 普通对象在最后一个持有者消失时就地析构；成环的一组交给 **VERDICT**：编译期三值裁决（`RECLAIM` / `RETAIN` / `ESCROW`），不确定即托管，托管有节拍、有上界、有证明义务。

这三条不是炫技。它们的目标只有一个：让"这个句柄什么时候关、这块内存什么时候还"成为**类型上的事实**，而不是注释里的约定。

---

## 三十秒，看它长什么样

```pnb
namespace hello;

using penumbra.diag as diag;

fn Main() -> Result<(), WinError> {
    let who: WStr = w"世界";
    diag.trace(`你好，${who}！`);
    return Ok(());
}
```

错误是值，不是异常：

```pnb
fn ReadConfig(path: WStr) -> Result<Config, WinError> {
    let f: handle<File> = File::open(path)?;   // 失败直接向上传播
    let text: String = f.ReadAllText()?;
    return Ok(Config::parse(text)?);
}
```

界面是数据，不是一堆 `Location = new Point(...)`：

```text
# hello.viproj —— 设计文件，生成代码只调 System.UI
form MainForm { title: "你好"; width: 480; height: 320 }
button SayHello { text: "点我"; x: 24; y: 24; onClick: OnSayHello }
```

---

## 拿到手

**方式一：安装包（推荐）**

下载 `Penumbra-1.0.0-Setup.exe`，双击安装。会装好 `pnb`（编译器 / 运行器）、`antumbra`（IDE）、`kc`（Krait 编译器）、语言规范与示例。

**方式二：从源码构建**

```powershell
git clone https://github.com/yunfan007/penumbra.git
cd penumbra
cargo build --release           # 产出 target\release\pnb.exe 与 antumbra.exe
cargo build --release -p krait  # 产出 kc.exe
```

需要 Rust stable 与 MSVC 工具链（`pnb toolchain --probe` 可自检）。exe 图标在编译期由 `build.rs` 写入资源段（纯 Rust 生成 `.res`，不依赖 `rc.exe`）：`pnb` 用语言立方体，`antumbra` 用 IDE 的 `P` 字标识。

**方式三：一行出可执行文件**

```powershell
pnb build hello.pnb --exe hello.exe              # 单文件程序
pnb build hello.pnb --exe hello.exe --icon app.ico   # 顺便换掉程序图标
.\hello.exe
```

字节码贴在 `pnb.exe` 尾部，拷到别的 Windows 机器上直接能跑，不需要安装任何运行时。不写 `--icon` 时会自动找项目目录里的 `app.ico` 或与源文件同名的 `.ico`；图标在追加字节码之前写入 PE 资源段，顺序反了会把尾部整图冲掉（程序能启动但找不到自己的代码）。

---

## 它已经能做到什么

- **真 Win32**：窗口、消息循环、GDI、文件句柄、注册表、COM（`CoCreateInstance` / `QueryInterface` / `IDispatch::Invoke` 都落在真实虚表上）、WinHTTP。
- **一条命令出四种产物**：`.pnbx` 字节码镜像、`--exe` 单文件程序（可用 `--icon` 换成自己的图标）、`--backend native` 的 Microsoft x64 汇编、`cabi` 的 `dll + h + 运行库`。
- **C/C++ 反向调用**：`pnb abi` 生成头文件与运行库，C++ 侧按名字调用 PNB 函数；`pnb cabi` 让整个程序变成一个普通 DLL。
- **DLL 闭环**：`pnb build` 出 `.pnbdll`（元数据 + 中间码），别的工程 `references` 引用后能调公开类型与方法，依赖自动复制。
- **异步**：`async fn` / `await` / `Task<T>`，单线程协作式 FIFO 调度器，不抢占、可预测。
- **泛型**：`fn f<T>` / `struct S<T>`，检查期单态化，生成真实机器码。
- **调试**：行断点、条件断点、单步进入 / 跳过 / 跳出、栈帧与局部槽查看。
- **40 个真实现的基础类库**：JSON、序列化、日志、路径、集合、正则、时间、HTTP、断言 —— 不是空壳，是能跑的实现。

---

## 三个程序，一套工具链

| 组件 | 是什么 | 入口 |
|---|---|---|
| **pnb** | Penumbra 编译器 / 运行器 / 打包器 | `pnb build`、`pnb run`、`pnb debug`、`pnb cabi` |
| **antumbra** | 原生 IDE：编辑器、补全、诊断、窗体设计器、调试面板 | `antumbra.exe` |
| **kc** | Krait 编译器 —— 同一套设计哲学下的第二门语言（Umbra VM） | `kc build`、`kc test`、`kc doc` |

三者共享同一份诊断风格、同一套命令行约定、同一个"确定性优先"的取舍。

---

## 仓库地图

```text
src/            pnb 编译器、VM、BCL、原生后端
src/bin/        antumbra IDE 与 pnb_runtime
krait/          Krait 编译器与 Umbra VM
proj/           Windows ABI 投影（.pnbi）
installer/      单文件安装包构建脚本
docs/           规范、教程、语法参考、BCL 参考、偏差清单
dev/            语言完成度验证工具（见下节）
assets/         图标等资源
```

---

## 文档

- **《Penumbra 语言规范 v1.0》**（`docs/Penumbra-语言规范-v1.0.pdf`）—— 定义类型系统、所有权、错误模型、ABI 投影与 VERDICT 回收，是可被引用的依据。
- **《新手教程》**（`docs/新手教程.md`）—— 从没写过系统语言也能跟下来，十二章，一章一个可运行程序。
- **《语法参考》**（`docs/语法参考.md`）—— 逐条写法、可直接抄的例子、常见报错的修法。
- **《BCL 参考》**（`docs/BCL参考.md`）—— 基础类库每条 API 的真实行为。
- **《偏差清单》**（`docs/reference/偏差清单.md`）—— 规范说"应该怎样"、实现"目前怎样"，差异逐条登记。

---

## 关于 `dev/` 目录

`dev/` 里放的是**验证这门语言完成度的工具**：示例、回归脚本、门禁、压测、C ABI 探针、规范符合性用例。它不是产品代码的一部分，删掉不影响编译器与 IDE 构建。

把它放进仓库，是因为"一门语言做到了什么"不该只由 README 声称 —— 你可以在 `dev/` 里找到每条声明的对应用例，并自己跑一遍：

```powershell
cd dev
pwsh -File tests/run_examples.ps1
pwsh -File tests/run_cycle_scc.ps1
```

---

## 诚实的状态说明

写在这里，是为了让你在踩到之前就知道：

- 生态为零。没有包管理器，没有第三方库，能用的就是内置 BCL 与 `.pnbi` 投影。
- 没有继承、没有接口、没有泛型约束、没有借用检查 —— 这些是设计取舍，不是待办。
- 原生后端只编译入口模块；WinForms、BCL、进程内调试仍走 VM。
- 调度器是单线程协作式，没有 `lock` / `Interlocked` / 真实线程。
- 文档与实现在个别角落仍在追平，差异以《偏差清单》为准，不藏。

它适合：Windows 桌面工具、需要精确句柄与 COM 生命周期的程序、想看清"一门语言全链路"的读者。
它不适合：需要成熟生态的产品、跨平台交付、高并发服务端。

---

## 许可

MIT License，见 `LICENSE`。

2026 · Yunfan Bai
