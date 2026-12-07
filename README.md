# Antumbra Studio · 半影套件

<p>
<img alt="release" src="https://img.shields.io/badge/release-v1.0.0-blue">
<img alt="platform" src="https://img.shields.io/badge/platform-Windows%20x64-0078D4">
<img alt="rust" src="https://img.shields.io/badge/rust-1.98%2B-orange">
<img alt="license" src="https://img.shields.io/badge/license-MIT-green">
</p>

**一个用 Rust 从零写的 Windows 原生开发套件：一个 IDE，两门语言，两个自研字节码运行时。**

没有 .NET，没有 LLVM，没有 Electron，没有 VSCode 插件宿主。编辑器、编译器、字节码 VM、窗体设计器、调试器、安装器全部在这个仓库里。

`v1.0.0`（Penumbra）｜ `Krait v0.1`（规范预览）｜ `Windows x64`｜ `MIT`

---

## 目录

- [一分钟看懂这是什么](#一分钟看懂这是什么)
- [为什么再造一套](#为什么再造一套)
- [两门语言](#两门语言)
  - [Penumbra：面向 Win32 的系统级语言](#penumbra面向-win32-的系统级语言)
  - [Krait：编译到 Umbra 的静态类型语言](#krait编译到-umbra-的静态类型语言)
  - [两门语言是什么关系](#两门语言是什么关系)
- [IDE：Antumbra Studio](#ideantumbra-studio)
- [工具链](#工具链)
- [运行时与内存回收](#运行时与内存回收)
- [快速开始](#快速开始)
- [仓库地图](#仓库地图)
- [文档](#文档)
- [工程状态与边界](#工程状态与边界)
- [许可](#许可)

---

## 一分钟看懂这是什么

一套工具装好之后，你得到四个可执行文件和一个 IDE：

| 组件 | 是什么 | 你能用它做什么 |
|---|---|---|
| **`antumbra.exe`** | Antumbra Studio，原生 IDE（Rust + eframe/egui） | 写代码、补全、跳转、诊断、拖窗体、断点调试、一键构建与运行 |
| **`pnb.exe`** | Penumbra 编译器 / 运行器 / 打包器 | `pnb run` 直接跑、`pnb build --exe` 出单文件 exe、`pnb cabi` 出 DLL、`pnb debug` 行级调试 |
| **`kc.exe`** | Krait 编译器（UMBX） | `kc run`、`kc test`、`kc fmt`、`kc doc`、`kc pkg`、`kc cbyte` |
| **`molt.exe`** | Python → Krait 迁移器 | 把现成的 Python 脚本按 A/B/C 三级转成 Krait |
| **Umbra / Penumbra VM** | 两个自研字节码运行时 | 执行 `.umbx` / `.pnbx`，投影层直连真实 Win32、COM、WinHTTP |

它们共享同一种诊断风格、同一套命令行约定、同一份内存管理理论（VERDICT）。

```text
           antumbra.exe ── IDE：项目 / 编辑器 / 设计器 / 调试 / 构建
                │
        ┌───────┴────────┐
        │                │
   pnb.exe            kc.exe
   Penumbra 前端       Krait 前端
        │                │
   ┌────┴────┐         UMBX
   │         │           │
 pnbx     x64 汇编    Umbra VM
 字节码   （MASM）        │
   │         │           │
   └────┬────┘           │
        └────────┬───────┘
                 │
   真实 Windows：kernel32 / user32 / GDI / COM / WinHTTP
```

**一句话分工**：Penumbra 面向"要精确控制句柄、COM 生命周期、Win32 资源"的程序；Krait 面向"写得快、读得清、能编译成小字节码跑起来"的脚本与工具；IDE 同时伺候两门语言。

---

## 为什么再造一套

Windows 上已经有三条路：C++ 承担一切，C# 托管一切，Rust 借 `unsafe` 曲线救国。它们都能写 Windows 程序，但都要先接受一批和 Windows 本身无关的包袱：C++ 的未定义行为与手工生命周期，C# 的 CLR 与 GC 停顿，Rust 的借用检查与 FFI 摩擦。

这个套件的出发点很窄：**如果从 Win32 出发重新设计语言与工具链，只服务 Windows，会得到什么？**

答案收敛成三条规则，Penumbra 与 Krait 都遵守：

**一、地址不可表达，能力可以表达。** Penumbra 里没有裸指针。你持有的是 `handle<T>` —— 有类型、有确定关闭点、必须 `move` 的线性值。句柄即能力；缓冲区是"起点 + 长度 + 单位"的有界区间；字符串是只读视图。Win32 里那些"指针其实是某个对象的访问凭据"的约定，在这里第一次变成了类型。

**二、引用图在链接期封闭。** 语言内部对象之间的引用边在编译期完全确定。外部世界的一切只能以"叶"的形态进入程序：叶有类型、有确定的关闭点，但叶与叶之间、叶与外部之间不进入引用图。于是"图在编译期已知"这件事成立——这是后面一切确定性的地基。

**三、回收是确定的。** 普通对象在最后一个持有者消失时就地析构；成环的一组交给 **VERDICT**：编译期三值裁决（`RECLAIM` / `RETAIN` / `ESCROW`），不确定即托管，托管有节拍、有上界、有证明义务。

这三条不是炫技。目标只有一个：让"这个句柄什么时候关、这块内存什么时候还"成为**类型上的事实**，而不是注释里的约定。

---

## 两门语言

### Penumbra：面向 Win32 的系统级语言

类型宽度写在名字里，句柄是线性值，错误是返回值，界面是数据。默认后端是自有字节码 `.pnbx`；可选原生 x64 汇编后端（ABI v3）把同一份源码编成 MASM。

```pnb
namespace demo.files;

using System.IO as io;
using System.Console as con;

Result<(), WinError> Main() {
    let text: WStr = io.File::ReadAllText(w"readme.txt")?;
    con.WriteLineInt(text.Length());
    return Ok(());
}
```

```pnb
// 界面：先描述，再运行。控件用语义化 API，不写句柄和消息循环。
namespace demo.window;

using System.UI as ui;
using System.Console as con;

void OnSave(int32 sender, int32 notify) {
    con.WriteLine(w"保存");
}

Result<(), WinError> Main() {
    let app: System.UI.App = ui.App::Create(w"记事本", 720, 520, ui.Theme::Office());
    app.AddMultilineTextBox(w"txtBody", w"", 16, 48, 688, 400);
    let btn: System.Windows.Forms.Control = app.AddButton(w"btnSave", w"保存", 616, 456, 88, 30);
    btn.OnClick(callback(OnSave));
    return app.Run();
}
```

它能做到：

- **真 Win32**：窗口、消息循环、GDI、文件句柄、注册表、COM（`CoCreateInstance` / `QueryInterface` / `IDispatch::Invoke` 落在真实虚表上）、WinHTTP。
- **所有权**：`handle<T>` 线性句柄、`[local]` 结构体、`deinit` 唯一析构入口；`move` 是显式的。
- **错误模型**：`Result<T, WinError>` + `?` 传播 + `try/catch/finally`，调用点能看清失败路径。
- **语言特性**：泛型（检查期单态化）、`async`/`await` + `Task<T>`、`switch`/`match`、属性 `[Obsolete]`/`[Pure]`/`[NotNull]`、字符串插值。
- **四种产物**：`.pnbx` 字节码镜像、`--exe` 单文件程序（可用 `--icon` 换图标）、`--backend native` 的 x64 汇编、`pnb cabi` 的 `dll + h + 运行库`。
- **双向 C/C++ 互操作**：`[DLL=...]` 直调 Win32；`pnb abi` 让 C++ 按名字调 PNB 函数；`pnb cabi` 让整个程序变成一个普通 DLL。
- **DLL 闭环**：`pnb build` 出 `.pnbdll`，别的工程 `references` 引用后能调公开类型与方法，依赖自动复制。

### Krait：编译到 Umbra 的静态类型语言

Krait 是同一套设计哲学下的第二门语言，目标不同：**写得快、读得清**。它编译到 Umbra 字节码（`.umbx`），支持缩进块与花括号块两种写法（同一个文件只用一种，混用报 `K-S001`），两套回收策略都可选。

```krait
module Demo.Hello;

space Demo.Hello {
    def main() returns void {
        int total = 0;
        int i = 0;
        while i < 10 {
            total = total + i;
            i = i + 1;
        }
        print($"sum {total}");
    }
}
```

```krait
module Demo.Temp;

type Num = int | float;

space Demo.Temp {
    kind Temp {
        private int c;

        def Temp(int v) {
            self.c = v;
        }

        def get celsius() returns int {
            return self.c;
        }

        deinit(self) {
            print("bye temp");
        }
    }
}
```

它能做到：

- **静态类型 + 可空收窄**：`int` / `float` / `bool` / `string` / 联合类型 / 可空类型，重载、类约束、`extern` 空间。
- **两种块风格**：缩进与花括号都合法；词法层归一化，两种写法编出的 UMBX 同构。
- **208 条 BCL**：字符串、列表、字典、JSON、IO、路径、正则、时间、网络、加密、并发，都有正常 / 边界 / 异常三态用例。
- **工具链齐**：`check`、`build`、`run`、`disasm`、`test`、`bcl`、`fmt`、`doc`、`pkg`、`cbyte`、`index` 十一个子命令都是真实现。
- **真并发**：`kc run --async-threads N` 起 N 个常驻 worker，任务真并发；跨线程只搬可复制的值。
- **包管理**：`krait.toml` / `krait.lock` / SHA-256 校验，`kc build` 递归读依赖链，每个包各产一份 UMBX。
- **零成本迁移**：`molt` 把 Python 按 A（干净）/ B（动态）/ C（难转）三级转成 Krait，并给出理由。

### 两门语言是什么关系

不是"上位语言与脚本语言"的从属关系，而是**两种取舍不同的答案**：

| | Penumbra | Krait |
|---|---|---|
| 目标平台 | Windows 独有 | Umbra 运行时（Windows 上跑） |
| 句柄/指针 | 线性句柄，类型即能力 | 不暴露句柄，靠 BCL 封装 |
| 输出 | `pnbx` 字节码 / x64 汇编 / DLL | `umbx` 字节码 |
| 内存回收 | VERDICT 三值裁决 | VERDICT 或 ARC-GC（编译期选择） |
| 适合 | 桌面工具、系统集成、COM 交互 | 脚本化工具、数据处理、教学 |
| 规范 | v1.0（PDF，82 页） | v0.1（预览） |

两者共享：VERDICT 理论、诊断码风格（`PN-*` / `K-*`）、命令行约定、同一台 IDE。

---

## IDE：Antumbra Studio

`antumbra.exe` 是纯 Rust 原生桌面程序（eframe/egui），三栏布局：左项目树、中文档画布、右检查器，底部是构建控制台。

**编辑器**

- 语法高亮、括号匹配、行号与诊断波浪线；诊断码可点击跳到对应行。
- 补全、跳转定义、项目内搜索、快速打开（`Ctrl+P`）、多标签、外部改动检测。
- 格式化、`pnb check` 与 `kc check` 一键跑，输出进"诊断"页。

**启动页**

新建项目五种模板：控制台 / 类库 / 图形界面 / 图形界面解决方案 / Krait 控制台。右侧列出本次会话打开过的历史项目（只存内存，退出即清空，不自动打开上次项目）。

**窗体设计器**

`项目 -> 新建界面（.viproj）`。左侧分组工具箱（16 种控件，可搜索、可拖放），中间带标题栏、像素标尺、点阵网格与 8 向缩放手柄的画布，右侧属性 / 事件双页检查器。点"生成界面代码"写出 `<窗体名>.generated.pnb`，先过编译器 parser 校验，再跑一次 `pnb check`。**手写的事件函数体在再生成时原样保留。**

**调试**

行断点、条件断点（`break <line> if <slot> <op> <int>`）、单步进入 / 跳过 / 跳出、栈帧与局部槽查看、表达式求值；调试走后台子进程，不占界面线程。

**构建与命令行**

工具栏直接选后端（VM / 原生）与配置（Debug / Release）。"命令行工具"面板把两套编译器的子命令都挂了出来——`cabi`、`abi`、`pack`、`types`、`lib info`、`link`、`toolchain --probe`、`explain`，以及 Krait 的 `tokens`、`index`、`test`、`fmt --check`、`doc`、`pkg`、`bcl`、`cbyte`，输出实时进控制台。

**其它**

- 主题：深蓝 `#1B3A5C` / 橙 `#F07A1E` / 银灰 `#C0C6CE`，`Ctrl+Shift+T` 切换。
- 图标：IDE 用 `P` 字标识（深蓝圆角底、银灰竖笔、橙色折角），编译期由 `build.rs` 写入 exe 资源段。
- `antumbra.exe /TestMode` 打开内部台：渲染节奏、内存与句柄、布局自洽、配色对比度、内部状态，用于调试 IDE 自身。
- 快捷键：`Ctrl+K` 检查、`Ctrl+B` 构建、`F5` 运行、`F9` 断点、`F10` 单步、`Shift+F5` 停止、`Ctrl+G` 转到行、`Ctrl+Shift+F` 项目内搜索。

---

## 工具链

**`pnb`（Penumbra）**

```text
pnb check  <file.pnb...> [--proj <dir>]                仅检查，不产出
pnb build  <file.pnb...> [-o out.pnbx] [--exe app.exe] [--icon app.ico]
pnb build  <file.pnb...> --backend native [-o out.asm]  生成 MASM + C++ 头 + ABI 清单
pnb run    <file.pnb...> | --image x.pnbx [--fn name]   编译→链接→执行
pnb debug  <file.pnb...> [--break <line|module:line>]   行级调试
pnb dis    <file.pnb...> [--fn name]                    反汇编
pnb types  <file.pnb...>                                打印整图类型表
pnb pack   --image x.pnbx [-o app.exe] [--icon app.ico] 把整图附加到 VM 尾部
pnb cabi   <file.pnb...> [-o 目录]                      生成程序 DLL + 头文件
pnb abi    -o 目录                                      生成 C ABI 运行库与示例
pnb link   <file.pnb...> [--wbl pnb-layer.toml]         只做链接期判定
pnb toolchain --probe                                   探测 MSVC / Windows SDK
pnb explain [码...]                                     解释诊断码
```

**`kc`（Krait）**

```text
kc check | build | run | disasm | test | bcl | fmt | doc | pkg | cbyte | index
kc run --gc-trace | --break N | --step N | --debug | --async-threads N
```

**`molt`（Python → Krait）**

```text
molt check <file.py>                     判断可迁移级别
molt convert --level auto -o out src/    生成 Krait 源码与迁移报告
```

---

## 运行时与内存回收

**Penumbra VM（`pnbx`）**：自有字节码，整图执行。投影层直接调用真实 Win32 / COM / WinHTTP，没有内存文件系统，没有假 HTTP。可选原生后端把入口模块编成 MASM（`penumbra-native-abi-v3`），标量、结构体、`Result`/`Option`、`?`、`try`/`guard`、`async`、字符串与集合、COM 投影、用户泛型实例都生成真实机器码。

**Umbra（`umbx`）**：Krait 的栈式 VM，含闭包、异常表、任务调度、208 条 BCL 内建方法；`--async-threads N` 起真实 worker 线程。

**VERDICT**：两门语言共享的确定性回收理论。编译期对成环的引用组做三值裁决：

- `RECLAIM`——证据齐全，就地回收；
- `RETAIN`——有外部所有者，交给它；
- `ESCROW`——不确定，交给托管，只活一个安全点；下一轮 **CORONA** 复判，证据回到零就整簇回收，仍在就交回普通裁决。

Krait 还提供 ARC-GC 作为可选项（引用计数 + 环检测），由编译期开关选择，不是运行期猜。

---

## 快速开始

### 方式一：安装包

下载 `AntumbraStudio-1.0.0-Setup.exe`，双击安装。会装好：

- `bin\antumbra.exe`（IDE）、`bin\pnb.exe`、`bin\kc.exe`
- `docs\`：语言规范 PDF、新手教程、语法参考、BCL 参考、窗体设计器、偏差清单
- `examples\`：语言、BCL、界面、DLL/COM 示例
- 开始菜单与桌面快捷方式，`bin` 自动加入用户 PATH

### 方式二：从源码构建

```powershell
git clone https://github.com/yunfan007/antumbra-studio.git
cd antumbra-studio
cargo build --release           # pnb.exe + antumbra.exe
cargo build --release -p krait  # kc.exe + molt.exe
```

需要 Rust stable 与 MSVC 工具链（`pnb toolchain --probe` 可自检）。exe 图标在编译期由 `build.rs` 写入资源段（纯 Rust 生成 `.res`，不依赖 `rc.exe`）。

### 三分钟：第一个 Penumbra 程序

```powershell
pnb new console hello -o D:\work\hello
cd D:\work\hello
pnb run
```

`pnb new` 生成能直接跑的骨架。改一行再跑，就能看到自己的输出。

### 三分钟：把它变成一个能发给别人的 exe

```powershell
pnb build hello.pnb --exe hello.exe --icon app.ico
.\hello.exe
```

字节码贴在 `pnb.exe` 尾部，拷到另一台 Windows 机器上直接能跑，不需要安装运行时。不写 `--icon` 时会自动找项目目录里的 `app.ico` 或与源文件同名的 `.ico`；图标先写、字节码后追加，尾部整图不会被资源重写冲掉。

### 三分钟：第一个 Krait 程序

```powershell
kc run hello.krt        # 直接跑
kc build -o hello.umbx hello.krt
kc disasm hello.umbx
```

### 三分钟：第一个窗口

```powershell
pnb run dev\examples\tutorial\t13_window.pnb
```

或者在 IDE 里 `项目 -> 新建界面（.viproj）`，拖几个控件，点"生成界面代码"，`F5` 运行。

---

## 仓库地图

```text
src/                Penumbra 编译器、字节码 VM、BCL、原生 x64 后端、窗体设计数据模型
src/bin/            antumbra IDE（单文件实现）与 pnb_runtime
src/bcl/            内置类库（Penumbra 源码）：io、text、collections、json、regex、time、winforms、system_ui …
krait/              Krait 编译器、Umbra VM、GC、208 条 BCL、molt 迁移器
proj/               Windows ABI 投影（.pnbi）：kernel32、user32、com、net …
antumbra/samples/   设计器与 IDE 的样例工程
assets/             图标与品牌资源（png / ico / rgba / svg）
installer/          单文件安装器（Rust stub + 载荷贴尾）
docs/               规范、教程、语法参考、BCL 参考、参考实现详解、reference/
dev/                语言完成度验证工具（示例、回归、门禁、压测、C ABI 探针）
apps/facula/        用本套件写的一个真实应用（快照/回滚工具）
```

`dev/` 不是产品代码：它存在的意义是让 README 里每一条"已实现"都能被复现。删掉整个目录不影响编译器与 IDE 构建。

```powershell
cd dev
pwsh -File tests/run_examples.ps1   # 全部示例：编译 + 运行 + 断言
pwsh -File tools/verify-all.ps1     # 单元测试 + 示例 + 根集 + 诊断码目录 + C ABI 全量回归
```

---

## 文档

- **《Penumbra 语言规范 v1.0》**（`docs/Penumbra-语言规范-v1.0.pdf`）—— 类型系统、所有权、错误模型、ABI 投影与 VERDICT 回收，可作为引用依据。
- **《Krait 语言规范 v0.1（预览）》**（`docs/Krait-语言规范-v0.1-预览.pdf`）—— 词法、块模式、类型、异常、并发、UMBX 格式。
- **《新手教程》**（`docs/新手教程.md`）—— 十三章，一章一个可运行程序，最后一章把程序打成带图标的单文件 exe。
- **《语法参考》**（`docs/语法参考.md`）—— 逐条写法、可直接抄的例子、常见报错怎么改。
- **《BCL 参考》**（`docs/BCL参考.md`）—— 基础类库每条 API 的真实行为。
- **《窗体设计器》**（`docs/窗体设计器.md`）—— `.viproj` 格式、生成代码规则、主题令牌。
- **《参考实现详解》**（`docs/参考实现详解.md`）—— 编译器、VM、原生后端、IDE 的实现说明。
- **《偏差清单》**（`docs/reference/偏差清单.md`）—— 规范说"应该怎样"、实现"目前怎样"，差异逐条登记，不藏。

---

## 工程状态与边界

写在这里，是为了让你在踩到之前就知道：

- **生态为零**：没有包管理器（Krait 有最小 `krait.toml` 依赖链），没有第三方库，能用的就是内置 BCL 与 `.pnbi` 投影。
- **Penumbra 没有继承、没有接口、没有泛型约束、没有借用检查**——设计取舍，不是待办。
- **原生后端只编译入口模块**：WinForms、BCL 与进程内调试仍走 VM；原生侧没有隐式 `deinit`。
- **Penumbra 调度器是单线程协作式**：没有 `lock` / `Interlocked` / 真实线程（Krait 的 `--async-threads` 是唯一的真并发入口）。
- **Krait 仍是 v0.1 预览**：泛型函数未开放（`K-S101`），`[thread]` 标注不提供。
- **文档与实现在个别角落仍在追平**，差异以《偏差清单》为准。

**适合**：Windows 桌面工具与内部工具；需要精确句柄 / COM 生命周期的程序；想看清"一门语言从词法到 IDE 全链路"的读者；想把 Python 小工具迁到静态类型又不想背大运行时的人。

**不适合**：需要成熟生态的产品；跨平台（Linux / macOS 桌面）交付；高并发服务端；需要与既有 C# 代码双向互操作（当前只有单向 DLL 与 C ABI 调用）。

**验证口径**（当前这一版）：

- Penumbra 单元测试 206 项、示例与产物用例 80 项、根集 / 诊断码目录 / C ABI 全绿；
- Krait 单元测试 33 项、16 道工具链门禁、208 条 BCL 三态、9.7 六个异步用例全绿；
- 端到端样板：`build_native_v3`、`build_native_abi3`、`build_native_str`、`build_native_async`、`build_native_com`、`build_native_guard` 全部 `ALL PASS`。

---

## 许可

MIT License，见 `LICENSE`。

2026 · Yunfan Bai
