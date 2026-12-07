# 原生 x64 汇编后端与 C ABI（v3）

Penumbra 有两个构建后端，默认仍是 VM 字节码：

| 后端 | 选择方式 | 主产物 | 适合 |
| --- | --- | --- | --- |
| `vm` | 默认；`--backend vm` | `.pnbx`（可选 `.exe` overlay） | 全语言、BCL、Win32/COM、WinForms、投影、`Result`/`?`/`guard`、`async`/`await` |
| `native` | `--backend native`；项目 `backend = "native"`；IDE 工具栏 | `.asm` + `.h` + `.abi.json`（+ 按需 `*.rt.c` / `*.com.c`） | 交给 MSVC 链接的机器码；覆盖 v3 的完整语义子集 |

原生后端不是“把整个语言变成机器码”。它是一条**能被 C 直接链接的 ABI**：v1 只做标量，v2 加上只读字符串指针与用户 `struct` 按值语义，v3 进一步把**和类型（`enum` / `Result` / `Option`）、`switch`、`try/catch`、`?`、`guard`、`async`/`await`、字符串/集合运行时、用户泛型实例、COM 投影**都落到真实机器码上。凡是超出这套 ABI 的构造，生成器**明确报错或跳过并写入清单**，不会产出半成品让链接期发现。

## 命令与产物

```powershell
pnb build dev\examples\native_guard.pnb --backend native -o build\native_guard.asm
```

同目录生成：

- `native_guard.asm` — MASM 风格汇编，导出函数带 `PUBLIC`，常量在 `.data`，运行时/投影符号在文件尾 `EXTERN name:PROC`；
- `native_guard.h` — C++ 头文件（纯 ASCII，避免 MSVC 在 936 代码页下报 C4819），`extern "C"` 声明，聚合 `struct` 定义在最前；
- `native_guard.abi.json` — 符号表、参数、返回模式、聚合布局、投影导入、被跳过的函数及原因；
- `native_guard.obj` — 写完 `.asm` 后自动用 `ml64.exe` 汇编出的 COFF 目标文件；工具链由 `vswhere.exe` 现探，成功打印 `汇编 <路径>`，失败只打印原因、不否定已写出的产物；
- `native_guard.rt.c` — **按需**生成的运行时（字符串/集合/协程调度器/SEH）。只有用到这些能力时才有对应符号；
- `native_guard.com.c` — **按需**生成的 COM 投影运行时（真实 `ole32`/`oleaut32`，进程内注册 `CLSID_Demo`）。

链接时必须把用到的 `.c` 一起交给编译器（它们各自 `#pragma comment(lib, …)`，不需要额外手写 lib）：

```powershell
ml64 /c /nologo /Fo mod.obj mod.asm
cl /nologo /EHsc host.cpp mod.obj mod.rt.c mod.com.c /Fe:host.exe /link /OPT:NOREF
```

> `/OPT:NOREF` 是必需的：本机 MSVC 的 `link.exe` 在链接含 fiber/SEH 运行时的镜像时会「报告成功但不产出 exe」（无任何错误信息），保留引用即可规避。

项目构建：

```text
[project]
backend = "native"
```

`pnb build --project x.pnbproj` 输出到配置的输出目录。`--backend` 命令行值覆盖项目值；IDE 的后端下拉框同样覆盖本次构建。

## 调用约定

固定 **Microsoft x64**（Win64）：

- 整数/指针参数：第 1/2/3/4 个参数依次用 `RCX`、`RDX`、`R8`、`R9`；
- 浮点参数：第 1/2/3/4 个参数依次用 `XMM0`–`XMM3`；
- 参数**位置**决定槽位（不是按类型分组）：`float64 Mix(int32 n, WStr s, float64 f, Pair p)` 里 `n` 在 `RCX`、`s` 在 `RDX`、`f` 在 `XMM2`、`p` 在 `R9`；
- 第 5 个及以后的参数放调用者栈上：入口 `[rbp+48]` 起，每 8 字节；
- 返回值：整数/`bool`/指针在 `RAX`，`float32`/`float64` 在 `XMM0`，`Unit` 为 `void`；
- `WStr` 映射 `const wchar_t*`（UTF-16，零结尾），`String` 映射 `const char*`（UTF-8，零结尾）；字面量落 `.data` 的 `pnb_wstr_N` / `pnb_str_N`；
- 调用者分配 32 字节 shadow space，栈 16 字节对齐；
- 参数上限 12 个（`MAX_ARGS`），调用嵌套上限 6 层，帧上限 64 KiB。

## v3 聚合布局：tag + 载荷槽

`enum` / `Result` / `Option` 与用户 `struct` 都走「每槽 8 字节」的扁平布局：

| 形状 | 槽 0 | 槽 1… |
| --- | --- | --- |
| 用户 `struct` | 第 1 个字段 | 第 2… 个字段 |
| `enum` / `Result` / `Option` | `_tag`（变体序号） | 变体载荷，按最大变体的字段数定长 |

- 头文件里聚合都是 `struct pnb_s_<名字>`，字段名 `_tag`、`_v0`、`_v1`…；用户 `struct` 保留真实字段名。
- `Result`：`Ok = 0`、`Err = 1`；`Option`：`None = 0`、`Some = 1`；`Fault`：`Seh = 0`、`Cxx = 1`、`Aborted = 2`。
- 聚合**按指针传入**（C 侧传 `T *`），被调方在 prologue 里拷进自己的帧，因此 Penumbra 侧是值语义。
- 聚合**返回走隐藏出参**：`void f(T * _ret, …)`，`_ret` 占第一个整数参数槽，其余参数整体后移。
- `WStr`/`String`/`handle`/`Retained` 等**不是**聚合：它们是指针/句柄，按值返回，绝不走 sret。

```cpp
pnb_s_Result_int32__WinError_ r;
pnb_demo_v3_Halve(&r, 9);          // Result<int32,int32> → sret
if (r._tag == 0) { use(r._v0); }
```

## 帧布局

```
[rbp-8 …]            标量槽：(slot+1)*8
接着                  二元运算暂存区（按嵌套深度分块）
接着                  实参暂存区（深度 × MAX_ARGS 块）
[rbp-…-8]            聚合返回的隐藏出参指针
聚合 arena            局部聚合：从出参指针之下逐块向下分配
字面量临时区          按嵌套深度轮转的块
[rsp+32 …]            第 5 个及以后的栈参数
```

帧 16 字节对齐；超过 64 KiB 直接报“帧过大”而不是静默截断。

## 语义能力（v3）

| 构造 | 产物 |
| --- | --- |
| `enum` / `Result` / `Option` 值、`switch` 分支 | tag 比较 + 载荷槽读写 |
| `?` | tag 检查 → 失败时把 Err 载荷写进返回值（sret 时整块搬），成功时取出 Ok 载荷 |
| `try { } catch (e) { }` | `?` 跳到最近的 catch 标签；`e` 是 Err 载荷（类型按变体推断，不是笼统的 `WinError`） |
| `guard { }` | `pnb_seh_push` 登记帧 → 块体 → `pnb_seh_pop`；故障时向量化异常处理器把 `Rip/Rsp/Rbp` 改写到续跑标签，得到 `Err(Fault::Seh{code})`；`0xE06D7363` 归为 `Fault::Cxx` |
| `async fn` / `await` | 同步体仍是导出符号（C 可直调）；另有 `<symbol>__start` 任务入口；调用点 `pnb_rt_task_spawn`、`await` → `pnb_rt_task_await`，FIFO 调度器跑在 Win32 fiber 上 |
| `String` / `WStr` / `List` / `Dictionary` | `.rt.c` 里的运行时不变量（字符串按值、结果进程级存活） |
| 用户泛型实例（`Box<int32>`） | 单态化成 `pnb_s_Box_int32_` 之类的真实 C 结构 |
| `com.*` 投影 | `.com.c` 里的真实 COM：`CoInitializeEx`/`CoCreateInstance`/`QueryInterface`/`RefCount`/`Invoke` 系列，`CLSID_Demo` 与 VM 侧同名同槽位 |
| `penumbra.diag.fault` / `trace` | `pnb_seh_raise`（真实 SEH）/ `pnb_diag_trace`（调试器 + stderr） |

**边界（明确不做的）：**

- 没有隐式 `drop`/`deinit`：字符串、集合、COM 引用都是进程级存活，不会在作用域结束时释放（VM 有 ARC，原生没有）；
- `impl` 实例方法没有 `this` 约定，不作为导出符号；
- 嵌套结构体字段、数组、函数指针、可变参数不展开；
- 只编译入口模块，不做跨模块链接。

## 符号与头文件

符号规则：`pnb_` + 完整限定名，非字母数字替换为 `_`；`async fn` 额外生成 `__start`：

| Penumbra | 导出符号 |
| --- | --- |
| `native.v3.AddVec` | `pnb_native_v3_AddVec` |
| `demo.nasync.Tick`（`async fn`） | `pnb_demo_nasync_Tick`（同步体）+ `pnb_demo_nasync_Tick__start`（任务入口） |

类型映射：

| Penumbra | C/C++ |
| --- | --- |
| `Unit` | `void` |
| `int8/int16/int32/int64` | `std::int8_t` / `int16_t` / `int32_t` / `int64_t` |
| `uint8/uint16/uint32/uint64` | `std::uint8_t` / `uint16_t` / `uint32_t` / `uint64_t` |
| `bool` | `bool` |
| `float32/float64` | `float` / `double` |
| `intptr/uintptr` | `std::intptr_t` / `std::uintptr_t` |
| `WStr` | `const wchar_t *` |
| `String` | `const char *` |
| `handle`/`Retained`/`Task`/`List`/`Dictionary` | `void *` |
| 用户 `struct S` / 枚举 / `Result` / `Option` | `struct pnb_s_S *`（参数）/ `void f(struct pnb_s_S * _ret, …)`（返回） |

## `.pnbi` 投影调用

- **平面函数**（无 `map` 变换）：`EXTERN` + `call`，参数按 `conv` 走 `XMM0`–`XMM3` 或 `RCX`/`RDX`/`R8`/`R9`，返回 `float32` 时补 `cvtss2sd`；
- **COM 投影**（`abi "com"`）：不进 `EXTERN`，改由 `.com.c` 的 `pnb_com_*` 承接，HRESULT 直接展开成 `Result`；
- **诊断投影**（`abi "penumbra.diag"`）：`fault`/`trace` 由运行时实现；
- 每个用到的符号写进 `abi.json` 的 `imports`，头文件尾部以注释列出映射；
- 结构体实参不传给平面投影（`ptr<T>` 语义未定义），会明确报错。

## 清单格式

```json
{
  "abi": "penumbra-native-abi-v3",
  "calling_convention": "win64",
  "module": "native.v3",
  "source": "examples/native_v3.pnb",
  "struct_layout": "field_slot_8_bytes",
  "types": [
    { "name": "Result<int32, Fault>", "c_name": "pnb_s_Result_int32__Fault_",
      "size": 24, "tagged": true, "variants": [
        {"name":"Ok","tag":0,"fields":[{"name":"value","offset":8,"type":"int32"}]},
        {"name":"Err","tag":1,"fields":[{"name":"error","offset":8,"type":"Fault"}]} ] }
  ],
  "symbols": [
    { "symbol": "pnb_native_v3_Halve", "function": "native.v3.Halve",
      "return": "Result<int32, int32>", "return_mode": "sret",
      "params": [{"name":"v","type":"int32"}] }
  ],
  "imports": [
    { "symbol": "GetSystemMetrics", "source": "user32!GetSystemMetrics" }
  ],
  "skipped": []
}
```

`return_mode` 只有 `value`（标量/指针）与 `sret`（聚合）两种。

## 验证套件（本机 MSVC 2022，全部 `ALL PASS`）

| 脚本 | 覆盖 | 断言 |
| --- | --- | --- |
| `dev\build\build_native_v3.bat` | 结构体、枚举、`Result`/`Option`、`switch`、`?`、`try/catch` | 28 |
| `dev\build\build_native_abi3.bat` | v2 结构体 ABI 回归（sret、值语义、平面投影） | 18 |
| `dev\build\build_native_str.bat` | 字符串/集合运行时 | 24 |
| `dev\build\build_native_async.bat` | `async`/`await`、fiber 调度器、聚合返回的任务 | 13 |
| `dev\build\build_native_com.bat` | COM 投影（含 ProgID 失败路径、引用计数） | 11 |
| `dev\build\build_native_guard.bat` | `guard` + SEH 续跑、嵌套、循环重入 | 8 |

```powershell
cd dev\build
cmd /c build_native_v3.bat      # 末行 ALL PASS (0 failures)
```

`dev\tests\run_examples.ps1` 会跑生成期断言（导出符号数、`__start`/`task_spawn`/`task_await`、`.rt.c`/`.com.c` 是否随产物写出等），末行 `全部通过`。

## 与 VM 的边界

- `pnb run` 永远执行 VM 整图；原生后端不生成 `.pnbx`，IDE 在原生模式下禁用“运行”，并提示用 C++ 工具链链接。
- `pnb check`、`pnb link`、`pnb dis` 仍基于字节码分析；原生生成器复用同一份 `sema::World`，只读取签名与函数体。
- 原生函数内部调用另一个 Penumbra 函数时，若目标不在可导出集合，生成阶段直接报错，不会偷偷降级成 VM 调用。
- `pnb build --backend native` 会自动汇编到 `.obj`，但**不自动链接**：入口（`main`/`wmain`）、CRT 与导入库都在宿主程序那一侧，由用户已有的 MSVC/CMake 流程完成（`dev\build\build_native_*.bat` 是可复制的样板）。
- 原生侧没有 ARC：`Retained`/`handle`/字符串都不回收，长跑进程会持续增长。

## 后续扩展顺序

1. 隐式 `drop`/`deinit` 与字符串/集合回收；
2. `impl` 实例方法的 `this` 约定与跨模块符号导出；
3. 嵌套结构体字段与数组；
4. 与 VM 的混合调用（需要显式 shim，而不是隐式切换）。
