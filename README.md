# Antumbra Studio

**一套完整的 Windows 原生开发工作台：语言、编译器、虚拟机、原生后端、IDE、文件管理器，全是自己的。**

<p align="center">
  <img src="assets/dfrisc-ide-512.png" width="150" alt="Antumbra Studio">
</p>

<p align="center">
  <img alt="version" src="https://img.shields.io/badge/version-1.1.0-2f6f8f">
  <img alt="platform" src="https://img.shields.io/badge/platform-Windows%2010%2F11-0078d6">
  <img alt="rust" src="https://img.shields.io/badge/rust-2021-b7410e">
  <img alt="license" src="https://img.shields.io/badge/license-DOCA%201.0-8a6f3f">
</p>

---

## 这是什么

不是"一个编辑器加个语法高亮"，也不是"一个语言配个命令行"。

Antumbra Studio 是一整套自己长出来的工具链：**Penumbra** 是它面向应用的系统级语言，**Krait** 是它面向胶水与脚本的编译型语言，**Antumbra Studio** 是编辑器/设计器/调试器，**Facula** 是用同一套 UI 栈写出来的文件与快照管理器。四者共享一套诊断、一套工程格式、一套调试协议。

装上它，你得到的是从"写第一行"到"打出 EXE / DLL"的整条链路，中间不需要 Visual Studio，也不需要 Python 运行时。

<p align="center">
  <img src="assets/penumbra-512.png" width="110" alt="Penumbra">
  <img src="assets/krait-512.png" width="110" alt="Krait">
  <img src="assets/dfrisc-ide-512.png" width="110" alt="Antumbra Studio">
  <img src="assets/facula-512.png" width="110" alt="Facula">
</p>

| 部件 | 是什么 | 入口 |
| --- | --- | --- |
| **Penumbra** | 静态类型应用语言：所有权 + 两套内存回收 + 异步 + 两种后端 | `pnb` |
| **Krait** | 编译型语言，产出 UMBX 字节码，适合脚本与系统胶水 | `kc` |
| **Antumbra Studio** | 原生 Rust IDE：三栏工作台、设计器、调试器、DLL 向导 | `antumbra` |
| **Facula** | 文件与快照管理器，验证"这套栈能写真实工具" | `facula` |

## 三个不妥协的设计

**1. 内存安全不靠 GC 兜底，靠编译期判定。**
`VERDICT` 在编译期证明独占与借用关系，`ARC-GC` 在运行期处理共享环。二者不是二选一，而是按值的角色自动落位：能静态证明的绝不进运行期，需要共享的才付计数的钱。句柄（`Handle`）走第三条路——它本来就不归你管，归内核管。

**2. C ABI 是出口，也是入口。**
`pnb cabi` 把 VM 程序包成 `<名>.dll + <名>.h + pnb_runtime.dll`，C 侧按名字直接调；`pnb dll import` 反向读 PE 导出表，生成 `deps/<别名>.pnb`，源码里 `type K32 = dll "deps/kernel32.pnb"` 就能用。二进制边界上只保证**调用安全**：参数宽度、字符串生命周期、句柄归属都被检查，库内部的实现不再越权猜测。

**3. 诊断码是一份可执行的契约。**
61 个 `PN-*` 码，每个都能 `pnb explain PN-S606` 查到来龙去脉与改法，IDE 里点一下就跳。文档、码表、源码三处由脚本对账，避免"文档说有、代码没有"。

## 快速开始

### 用安装包（推荐）

到 [Releases](https://github.com/yunfan007/antumbra-studio/releases) 下载 `AntumbraStudio-1.1.0-Setup.exe`，装完即得 `pnb`、`kc`、`antumbra`、`facula`、投影层与示例工程。

### 从源码构建

需要 Rust 1.80+ 与 MSVC 工具链（`link.exe` 必须可用；`pnb toolchain --probe` 会真的编一个最小 C++ 程序来验）。

```powershell
cargo build --release              # pnb + antumbra
cd krait;   cargo build --release   # kc
cd ..\apps\facula; cargo build --release
cd ..\installer;   cargo build --release
```

### 第一个程序

```powershell
pnb new console hello
pnb run --project hello\hello.pnbproj
```

```text
你好，Penumbra！
结果 Ok(())
```

生成的源码长这样——`w"..."` 是宽字符串字面量，`${}` 是插值，`Result<(), WinError>` 是入口签名：

```penumbra
namespace hello;

using System.Console as con;

fn Main() -> Result<(), WinError> {
    let who: WStr = w"Penumbra";
    con.WriteLine(`你好，${who}！`);
    return Ok(());
}
```

## 命令行一览

```text
pnb new console|lib|gui|sln|slngui <名字>     新建项目
pnb check  <文件…> | --project <x.pnbproj>    只诊断，不落产物
pnb build  <文件…> [--backend vm|native]      编译（字节码 / x64 汇编）
pnb run    <文件…> | --project <x> | --image <x.pnbx>
pnb debug  --image <x.pnbx> [--break 行]      断点、单步、变量面板
pnb dis    --image <x.pnbx> [--fn 名字]       反汇编字节码
pnb pack   --image <x.pnbx> -o app.exe        自包含可执行文件
pnb obfuscate --image <x.pnbx> --level heavy  混淆（语义不变）
pnb cabi   <文件…> -o out\                    包成 C ABI 动态库
pnb dll import <x.dll> --alias K32            从 PE 导出表生成声明
pnb fmt / doc / lsp / explain / test / pkg    格式化、文档、语言服务、码解释、跑测试、装包
```

`kc` 侧对应 `check / build / run / disasm / fmt / doc / index / test / pkg / cabi`，另有 `kc bcl` 列出内置函数。

## Krait 一瞥

```krait
module demo.hello;

space Demo {
    static def main() returns int {
        Print("Hello from Krait");
        return 0;
    }
}
```

```powershell
kc run hello.krt
kc build hello.krt -o hello.umbx
kc disasm hello.umbx
```

Krait 与 Penumbra 共享同一套"先证后跑"的价值观：类型检查在前，字节码执行在后，`kc run --break N` 能停在任意一行看局部与对象图。

## Antumbra Studio 本体

- 三栏工作台：项目树 / 文档画布 / 检查器，底部构建控制台
- `.pnbproj` 与 `.kproj` 都是工程真相，IDE 不另存一份配置
- 设计器：拖控件、改属性、生成代码，撤销重做走同一条历史
- 调试器接 VM 的断点协议；DLL 向导与 CLI 共用同一份 PE 解析
- 无障碍：UIA 树、焦点链、高对比度跟随、DPI 100%–200% 三档实测
- 全中文界面，输入法友好（组词不吞字、全角空格不误报）

## Facula

用同一套 UI 栈写成的文件与快照管理器：地址栏可编辑、列表/图标双视图、列头排序、`Ctrl+C` 复制快照编号或文件相对路径。它证明这套技术栈不止能写 IDE。

## 仓库结构

```text
.
├─ src/                  Penumbra 编译器、VM、原生后端、IDE 主体
│  ├─ bin/antumbra.rs    Antumbra Studio
│  └─ bcl/               内置类库（编译期嵌入）
├─ proj/                 跨语言调用投影层（kernel32 / user32 / com / …）
├─ krait/                Krait 编译器（独立 crate）
├─ apps/facula/          Facula 文件管理器
├─ installer/            单文件安装包构建器
├─ assets/               图标与位图资源
├─ examples/             可直接 `pnb run` 的示例
└─ docs/                 手册 LaTeX 源码
```

## 手册

`docs/` 下是完整手册的 LaTeX 源码：13 章、26 页，从安装部署到 Penumbra 语言与跨语言边界、Krait、IDE、Facula、内部架构、构建打包、体积与已知限制。编译版 PDF 随每次 Release 发布。

```powershell
cd docs
xelatex antumbra-manual.tex
xelatex antumbra-manual.tex
```

## 状态与边界

- 平台：Windows 10/11 x64。VM 后端与原生后端都在用；原生后端目前只出 x64 汇编。
- 异步：`await … within` 是协作式超时，纯计算不让出时由步数看门狗兜底。
- 反射：只回答类型层信息，不提供"按实例下标读写字段"。
- 混淆：类型/字段改名与字符串加密，没有控制流平坦化（会破坏 GC 站点与异常区间不变量）。
- 已知问题写在 `CHANGELOG.md` 与手册的"限制"一节，不藏在代码里。

## 许可

本项目采用 **Dfrisc Open Content Agreement 1.0（DOCA）**，全文见 [LICENSE.md](LICENSE.md)。使用、分发、修改前请先读完——它不是 MIT，也不是 Apache。

---

<p align="center"><sub>Antumbra：日食投下的那层暗影。看得见边界，才谈得上安全。</sub></p>
