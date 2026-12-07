# Penumbra 基础类库（BCL）参考

BCL 的目标不是"再造一个 .NET"，而是把参考实现里反复出现的 Win32 投影样板收进一层**程序员可直接使用的高层类型**：`File`、`HttpClient`、`String` 方法，以及泛型容器 `List<T>` / `Dictionary<K,V>`。它仍然是普通 Penumbra 源码（容器是语言内建），不改变底层投影的可见性。

```csharp
namespace demo.app;

using System.IO as io;
using System.Net as net;
using System.Console as con;

Result<(), WinError> Main() {
    io.File::WriteAllText(w"C:\\Users\\Public\\penumbra_hello.txt", w"hi")?;
    con.WriteLineBool(io.File::Exists(w"C:\\Users\\Public\\penumbra_hello.txt"));
    con.WriteLine(io.File::ReadAllText(w"C:\\Users\\Public\\penumbra_hello.txt")?);

    let client = net.HttpClient::Create(w"https://example.test");
    con.WriteLine(client.Get(w"/hello")?);
    return Ok(());
}
```

BCL 已编入工具链主线，直接运行即可：

```powershell
.\target\debug\pnb.exe run dev\examples\bcl_demo.pnb
```

`src\bcl\*.pnb` 在编译 `pnb` 时通过 `include_str!` 嵌入可执行文件，与 `antumbra.exe` 一起发布；用户不需要下载类库，也不需要传 `--bcl`。`--bcl <dir>` 与 `--proj <dir>` 仍保留为高级覆盖：显式给出的外置目录优先，缺少的模块由内置版本补齐。新建项目不再写 `paths.bcl`，IDE 也不再自动拼 `--bcl`。

类库模块的**语言命名空间**是 `System`：`System.IO`、`System.Console`、`System.Math`、`System.Text`、`System.Time`、`System.Net`、`System.Windows.Forms`。不要写成 `bcl.io`。

## 边界：BCL 是主线封装，不是 Win32 白名单

- 直接写 `win.kernel32` / `CreateFileW` / `SECURITY_ATTRIBUTES` 始终合法；BCL 不改变投影可见性，也不做导入拦截。
- BCL 只是把同一组投影调用收成普通函数或类，减少样板；调用方愿意自己管句柄、错误码与结构体时，完全可以绕过它。
- `System.IO.File` 是零字段静态类，不持有句柄；`OpenRead` / `OpenWrite` 仍返回 `handle<kernel32.File>` 作为逃生口。因为类名 `File` 与句柄短名 `File` 同处一个模块，公开签名统一写规范名 `kernel32.File`，避免被类名遮蔽。
- 错误传播沿用 `?`；`WinError` 与运行器的 `last_error` 对齐，最终来自真实 Win32 `GetLastError`。

## 模块与 API

### `System.IO`（`using System.IO as io;`）

| API | 返回 | 说明 |
| --- | --- | --- |
| `ReadAllBytes(WStr path)` | `Result<BytesMut, WinError>` | 按 `GetFileSizeEx` 的实际大小读取整个文件 |
| `ReadAllText(WStr path)` | `Result<WStr, WinError>` | 按 UTF-8 解码为宽字符串 |
| `WriteAllBytes(WStr path, BytesMut bytes)` | `Result<(), WinError>` | 创建或整体覆盖 |
| `WriteAllText(WStr path, WStr content)` | `Result<(), WinError>` | UTF-8 编码后整体覆盖 |
| `AppendAllText(WStr path, WStr content)` | `Result<(), WinError>` | `FILE_APPEND_DATA` 追加；文件不存在则创建 |
| `GetFileSize(WStr path)` | `Result<uint64, WinError>` | 真实字节数，无 64 KiB 上限 |
| `Copy(WStr from, WStr to)` | `Result<(), WinError>` | `CopyFileW` |
| `Delete(WStr path)` | `Result<(), WinError>` | 删除文件 |
| `FileExists(WStr path)` | `bool` | `GetFileAttributesW` 判断；目录不算文件，不返回错误码 |
| `OpenRead(WStr path)` | `Result<handle<kernel32.File>, WinError>` | 逃生口；调用方负责 `CloseHandle(move h)` |
| `OpenWrite(WStr path)` | `Result<handle<kernel32.File>, WinError>` | 同上，`CREATE_ALWAYS` 语义 |
| `OpenAppend(WStr path)` | `Result<handle<kernel32.File>, WinError>` | 同上，`OPEN_ALWAYS + FILE_APPEND_DATA` |

`System.IO` 还提供 C# 风格的静态类 `File`，把打开/读取/关闭全部收在内部：

| `File` 静态方法 | 返回 | 对应自由函数 |
| --- | --- | --- |
| `File::ReadAllText(WStr path)` | `Result<WStr, WinError>` | `ReadAllText` |
| `File::ReadAllBytes(WStr path)` | `Result<BytesMut, WinError>` | `ReadAllBytes` |
| `File::WriteAllText(WStr path, WStr content)` | `Result<(), WinError>` | `WriteAllText` |
| `File::WriteAllBytes(WStr path, BytesMut bytes)` | `Result<(), WinError>` | `WriteAllBytes` |
| `File::AppendAllText(WStr path, WStr content)` | `Result<(), WinError>` | `AppendAllText` |
| `File::Delete(WStr path)` | `Result<(), WinError>` | `Delete` |
| `File::Copy(WStr from, WStr to)` | `Result<(), WinError>` | `Copy` |
| `File::Exists(WStr path)` | `bool` | `FileExists` |
| `File::GetSize(WStr path)` | `Result<uint32, WinError>` | `GetFileSize` |

`File` 不长驻句柄，每次调用内部打开并关闭；因此不需要 `Close`，也没有 `FileStream` 那种析构时机问题。

`ReadAllBytes` / `ReadAllText` 先取文件真实大小，再按剩余字节数循环读取；不再有 64 KiB 上限。超过 4 GiB 的单个调用仍受 32 位缓冲容量限制。

`FileExists` 只对普通文件返回 `true`；目录返回 `false`。

### `System.Console`（`using System.Console as con;`）

| API | 说明 |
| --- | --- |
| `WriteLine(WStr msg)` | 输出一行到运行器日志 |
| `WriteLineInt(int v)` | 整数转宽字符串后输出 |
| `WriteLineBool(bool v)` | 输出 `true` / `false` |

输出目的地是 `penumbra.diag.trace`，所以运行器里显示为 `[log] …`；没有真正的 stdout 重定向。

### `System.Math`（`using System.Math as math;`）

`Abs`、`Min`、`Max`、`Clamp`、`Sign`、`Pow(int base, int exp)`、`Gcd(int a, int b)`，全部 `int`。

- `Abs(INT_MIN)` 采用饱和语义返回 `INT_MAX`，因为 32 位有符号整数没有 `+2147483648`；不会再返回负数。
- `Pow` 的负指数按整数截断：`base == 1` 返回 `1`，`base == -1` 按奇偶返回 `±1`，其余 `base` 返回 `0`。
- `Gcd` 先取绝对值；`INT_MIN` 会被饱和，调用方若要精确处理极值请自己分支。

### `System.Text`（`using System.Text as txt;`）

| API | 返回 | 说明 |
| --- | --- | --- |
| `FromInt(int v)` | `WStr` | 等价于 `IntToWStr` |
| `Length(WStr s)` | `int` | UTF-16 码元长度 |
| `Concat(WStr a, WStr b)` | `WStr` | 拼接 |
| `ParseInt(WStr s)` | `Result<int, WinError>` | 解析失败返回错误码 87 |

`WStr` / `String` 本身有内建方法，不再需要 `LPCWSTR + MultiByteToWideChar` 或手工调 `lstrlenW`：

| 方法 | 返回 | 说明 |
| --- | --- | --- |
| `s.Length()` | `int` | UTF-16 码元长度 |
| `s.IsEmpty()` | `bool` | 空串判断 |
| `s.Contains(WStr needle)` | `bool` | 子串查找 |
| `s.StartsWith(WStr prefix)` / `s.EndsWith(WStr suffix)` | `bool` | 前缀/后缀 |
| `s.IndexOf(WStr needle)` | `int` | 首次出现位置，未找到为 `-1` |
| `s.Substring(int start, int len)` | `WStr` | 越界自动截断 |
| `s.ToUpper()` / `s.ToLower()` | `WStr` | Unicode 大小写 |
| `s.Trim()` | `WStr` | 去掉首尾空白 |
| `s.ToString()` | `WStr` | 统一转宽字符串 |

### `System.Net`（`using System.Net as net;`）

| API | 返回 | 说明 |
| --- | --- | --- |
| `HttpClient::Create(WStr base_url)` | `HttpClient` | 静态构造，带基址 |
| `client.Get(WStr path)` / `client.GetString(WStr path)` | `Result<WStr, WinError>` | GET `base_url + path`，返回响应文本 |
| `client.GetAbsolute(WStr url)` | `Result<WStr, WinError>` | 忽略基址，GET 完整 URL |
| `HttpClient::GetUrl(WStr url)` / `GetStringUrl(WStr url)` | `Result<WStr, WinError>` | 静态无状态 GET |

调用方不再接触 `WinHttpOpen` / `WinHttpConnect` / `WinHttpOpenRequest` / `WinHttpSendRequest` / `WinHttpReadData` / `WinHttpCloseHandle`。`penumbra.net.HttpGetString` 直接走真实 WinHTTP 链路（HTTPS 使用 `WINHTTP_FLAG_SECURE`），返回响应体文本，不返回状态行或响应头。

### `List<T>` 与 `Dictionary<K,V>`（语言内建泛型容器）

两者是内建类型，不需要 `using`；构造时必须给出目标类型：

```csharp
List<int> xs = List::New();
xs.Add(10);
xs.Insert(1, 15);
xs.Set(0, 7);
int v = xs.Get(1);
int n = xs.Count();
bool has = xs.Contains(20);
int pos = xs.IndexOf(20);
xs.RemoveAt(0);
xs.Clear();

Dictionary<WStr, int> d = Dictionary::New();
d.Put(w"a", 1);
Option<int> got = d.Get(w"a");
int fallback = d.GetOrDefault(w"z", 99);
bool hasKey = d.ContainsKey(w"a");
bool removed = d.Remove(w"a");
int count = d.Count();
```

| `List<T>` 方法 | 返回 |
| --- | --- |
| `Add(T)` / `Insert(int, T)` / `Set(int, T)` / `RemoveAt(int)` / `Clear()` | `()` |
| `Get(int)` / `GetOrDefault(int, T)` | `T` |
| `Count()` | `int` |
| `IsEmpty()` / `Contains(T)` | `bool` |
| `IndexOf(T)` | `int`，未找到 `-1` |

| `Dictionary<K,V>` 方法 | 返回 |
| --- | --- |
| `Put(K, V)` / `Add(K, V)`（同义） / `Clear()` | `()` |
| `Get(K)` | `Option<V>` |
| `GetOrDefault(K, V)` | `V` |
| `ContainsKey(K)` / `Remove(K)` | `bool` |
| `Count()` | `int` |
| `IsEmpty()` | `bool` |

`List::New` / `Dictionary::New` 没有表达式级类型实参，元素/键值类型从左侧声明取得；写 `List::New()` 时必须带标注（`let xs: List<int32> = List::New();`），不能靠 `let xs = List::New();` 推断。容器保存的是值的引用（浅层），`Clear`/`RemoveAt`/出口析构会递归释放元素；线性句柄不建议放进容器，以免 `Get` 产生别名。

#### `System.Collections` 查询与变换（`using System.Collections as col;`）

目前没有 `from x in xs where …` 的 LINQ 查询表达式语法；常用的查询/变换以普通静态函数提供，返回新的 `List<int>`，不修改入参：

| 函数 | 作用 |
| --- | --- |
| `SumInts(List<int>)` / `MaxInt` / `MinInt` | 求和、最大值、最小值；空列表返回 `0` |
| `SortInts(List<int>)` | 运行时原地排序，O(n log n)，10 万级可用 |
| `Range(int start, int count)` | 生成 `[start, start+count)` 的整数列表 |
| `WhereRangeInts(List<int>, int min, int max)` | 保留闭区间 `[min, max]` 内的元素 |
| `SelectAddInts(List<int>, int delta)` | 每个元素加 `delta` |
| `TakeInts` / `SkipInts` | 取前 N 个 / 跳过前 N 个 |
| `ReverseInts` / `DistinctInts` | 反转 / 按首次出现顺序去重（运行时 O(n)） |
| `JoinInts(List<int>, WStr sep)` | 运行时用分隔符拼成 `WStr` |
| `Join(List<WStr>, WStr sep)` | 运行时按总长度一次性拼接字符串列表（5000 项约 0.1 秒） |

示例：

```csharp
let xs = col.Range(1, 6);
let kept = col.WhereRangeInts(xs, 2, 4);
let shifted = col.SelectAddInts(kept, 10);
con.WriteLine(col.JoinInts(shifted, w","));
```

需要自定义谓词时，可照抄 `collections.pnb` 中的循环结构，在业务代码里写一个同形的辅助函数；后续若引入函数类型，会再补 `Where(predicate)` 一类高阶入口。

### `System.Time`（`using System.Time as time;`）

`TickCount64()` 返回 `uint64` 毫秒计数，包装 `kernel32.GetTickCount64`。

### `System.Windows.Forms`（`using System.Windows.Forms as wf;`）

WinForms 层按 C# 的对象模型组织：`Form` 是窗体对象，`AddButton` 等方法返回 `Control` 对象；控件通过 `SetText` / `GetText`、`SetBounds`、`ShowControl` / `HideControl`、`SetEnabled`、`SetChecked` 读写状态，点击事件通过 `OnClick(callback(handler))` 绑定，不再要求业务代码手写 `WndProc`：

```csharp
using System.Windows.Forms as wf;
using penumbra.diag as diag;

void OnLoginClick() {
    diag.trace(w"登录按钮被点击");
}

Result<(), WinError> Main() {
    let form = wf.Form::New(w"登录", 640, 460);
    form.CenterScreen();

    let lblUser = form.AddLabel(w"lblUser", w"账号", 24, 30, 80, 22);
    let txtUser = form.AddTextBox(w"txtUser", w"", 110, 28, 180, 26);
    txtUser.SetText(w"Ada");

    let btnLogin = form.AddButton(w"btnLogin", w"登录", 110, 70, 88, 30);
    btnLogin.OnClick(callback(OnLoginClick));
    form.Run()
}
```

| API | 说明 |
| --- | --- |
| `Form::New(title, width, height)` | 创建窗体定义；不立即创建 HWND |
| `form.AddButton / AddLabel / AddTextBox / AddCheckBox / AddRadioButton` | 添加控件并返回 `Control` 对象 |
| `form.AddMultilineTextBox / AddPasswordBox / AddListBox / AddComboBox` | 多行文本、密码框、列表、下拉框 |
| `form.AddPanel / AddGroupBox / AddLinkLabel` | 容器、链接文本 |
| `form.AddProgressBar / AddTrackBar / AddDateTimePicker / AddSeparator` | 进度条、滑块、日期选择、水平分隔线 |
| `form.Find(name)` / `ControlById(id)` | 按名称或 id 查找控件 |
| `form.SetTitle / SetSize / SetPosition / CenterScreen` | 窗体属性 |
| `form.Show()` | 非模态创建并显示，返回 `Result<(), WinError>` |
| `form.Run()` | 创建窗口、控件并进入消息泵；使用内置窗口过程 |
| `form.RunWith(wndproc)` | 使用自定义窗口过程，保留给需要直接处理 Win32 消息的场景 |
| `form.Close()` | 投递 `WM_CLOSE` |
| `control.SetText / GetText / SetBounds / SetEnabled / Focus` | 常用控件属性和方法 |
| `control.ShowControl / HideControl / SetReadOnly / SetPassword` | 可见性、只读和密码模式 |
| `control.SetChecked / GetChecked` | 复选框、单选按钮状态 |
| `control.AddItem / ItemCount / SelectedIndex / SetSelectedIndex / ClearItems` | 列表和下拉框 |
| `control.OnClick(callback(handler))` | 绑定无参点击处理器，等价于 C# 的 `Click` 事件 |
| `control.OnTextChanged(callback(handler))` | 绑定文本变化处理器 |
| `control.PerformClick()` | 等价于 C# 的 `Button.PerformClick()` |
| `MessageBox.Show(text, caption, type)` | 真实 `MessageBoxW`，返回按钮结果 |
| `Application.Run(form)` | 等价于 `form.Run()` |

`Form.Run()` 会调用 `RegisterClassExW`、`CreateWindowExW` 创建真实主窗口，并为每个控件创建 `BUTTON` / `STATIC` / `EDIT` / `LISTBOX` / `COMBOBOX` 子窗口。控件 id 从 1001 起，作为子窗口的 `HMENU` 槽位；`WM_COMMAND` 到达内置窗口过程后按 `(HWND, 控件 id)` 查事件表并调用绑定的处理器。`Form.RunWith` 仍可用于直接处理 `WM_*` 的旧式代码。

## 已知限制

- 文件读写直接落真实磁盘，路径不存在时由 `CreateFileW` 返回真实 `WinError`。
- 没有目录操作、文件改名、流式读写、按行读取；`File` 是静态类而不是 `FileStream`。
- 只支持 UTF-8 文本；没有编码参数。
- `Copy` 走 `CopyFileW`；`AppendAllText` 走 `FILE_APPEND_DATA`，不再全量读入。
- `String` / `WStr` 的方法目前只覆盖长度、子串、查找、切片、大小写、去空白；没有 `Split`、`Replace`、正则、格式化。
- `List<T>` 与 `Dictionary<K,V>` 的构造依赖左侧类型标注；`Dictionary` 当前是线性查找，不是哈希表；尚未提供 `Keys()` / `Values()` / 迭代器。
- `HttpClient` 只有 GET 文本，没有请求头、POST、超时、状态码、流式响应；不返回状态行/响应头。
- `OpenRead` / `OpenWrite` 返回的句柄仍需调用方显式 `CloseHandle(move h)`；`ReadAll*` / `WriteAll*` 与 `File` 类内部已经关闭。用户 `deinit` 现已实际执行，但 BCL 不依赖它来替调用方收句柄。

## 端到端示例

`dev/examples/bcl_demo.pnb` 只使用 `System.*` 命名空间，覆盖写、存在性、读回、长度、解析、数学、追加、大小、复制、删除：

```powershell
.\target\debug\pnb.exe run dev\examples\bcl_demo.pnb
```

预期关键输出：`hello from BCL`、`14`、`50`、`1024`、`6`、`hello from BCL +append`、`22`、`true`、`false`、`结果 Ok(())`。

类化 API 的独立示例：

```powershell
.\target\debug\pnb.exe run dev\examples\m31_bcl_file.pnb
.\target\debug\pnb.exe run dev\examples\m32_string_methods.pnb
.\target\debug\pnb.exe run dev\examples\m33_collections.pnb
.\target\debug\pnb.exe run dev\examples\m34_http_client.pnb
```

- `m31_bcl_file` 验证 `File` 静态类的写、存在性、读、大小、追加、复制、删除。
- `m32_string_methods` 验证 `Length` / `Contains` / `StartsWith` / `EndsWith` / `IndexOf` / `Trim` / `ToUpper` / `ToLower` / `Substring`。
- `m33_collections` 验证 `List<int>` 与 `Dictionary<WStr, int>` 的增删改查、`Option` 返回。
- `m34_http_client` 验证 `HttpClient` 基址拼接与真实响应文本。



