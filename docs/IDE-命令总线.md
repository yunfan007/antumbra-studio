# IDE 命令总线

给 Antumbra Studio（`antumbra.exe`）留的一条脚本通道：不模拟键鼠，直接把命令丢进
`%LOCALAPPDATA%\Penumbra\bus`，由 IDE 在下一帧执行，再把结果写回同一目录。

- 只有通过内部调试环境启动时，这条通道才存在；没有授权文件时，这条通道始终关闭，也从不读写这个目录。
- 总线用**同一个 Authorization** 文件做鉴权，不额外增加开关或配置文件。
- 不联网、不开放端口，只在本机目录里收发两个 JSON 文件。

## 一、怎么用

```powershell
# 读状态
pwsh -File dev\tools\ide-bus.ps1 -Cmd ui.state

# 打开一个 Krait 工程
pwsh -File dev\tools\ide-bus.ps1 -Cmd project.open -Json '{"path":"F:\\个人项目\\Penumbra\\krait\\dev\\proj\\demo.kproj"}'

# 改一行，等自动保存落盘
pwsh -File dev\tools\ide-bus.ps1 -Cmd file.edit -Json '{"path":"...\\a.krt","find":"x * 2","replace":"x * 6"}'

# 构建工程、跑一个文件
pwsh -File dev\tools\ide-bus.ps1 -Cmd build -Json '{}'
pwsh -File dev\tools\ide-bus.ps1 -Cmd run   -Json '{"path":"...\\hello.krt"}'

# 截图（IDE 自己取像素，落成 PNG）
pwsh -File dev\tools\ide-bus.ps1 -Cmd ui.screenshot -Json '{"path":"...\\shot.png"}'
```

请求：`req-<编号>.json` → `{ "id": "...", "cmd": "file.edit", "args": { ... } }`
应答：`res-<编号>.json` → `{ "ok": true, "data": { ... }, "diag": [ ... ], "elapsed_ms": 3 }`

`ok` 一律表示“这条命令本身成不成”；编译失败时的诊断在 `diag` 里，和 UI 的错误列表同源。

## 二、命令面

| 命令 | 参数 | 说明 |
| --- | --- | --- |
| `ping` | — | 探活，回 exe 路径与版本 |
| `ui.state` | — | 启动页、工程、当前文件、标签、最近项目、自动保存状态 |
| `ui.tree` | — | 面板与对话框的当前布局 |
| `ui.set` | `autosave` / `auto_check` | 开关自动保存、自动分析（测试用） |
| `ui.screenshot` | `path` | 取当前窗口像素，写 PNG |
| `project.open` | `path` | `.kproj` / `.pnbproj` / 目录 / 单文件，走界面同一条加载路径 |
| `project.save` | — | 落盘所有脏文件 |
| `project.close` | — | 关工程回启动页 |
| `project.props.get` / `project.props.set` | `key`,`value` | 工程名、源码目录、产物目录 |
| `file.list` | `dir?` | 递归列源码与工程文件 |
| `file.read` | `path` | 读内容（编辑器里的缓冲优先） |
| `file.write` | `path`,`code`,`save?` | 写进缓冲；`save:true` 立刻落盘 |
| `file.edit` | `path`,`find`,`replace`,`first_only?` | 文本替换，找不到就报 `BUS_NO_MATCH` |
| `build` / `run` / `check` / `disasm` | `path?`,`timeout_ms?` | 起一次编译任务，等它结束再回话；`disasm` 传源文件（`.krt` / `.pnb`），镜像由 IDE 按工作区规则自己找 |
| `symbol.rename` | `from`,`to`,`dry_run?` | 工程级改名，和 F2 走同一条路径：整词、跳过注释/字符串；`dry_run` 只回命中列表（`path` / `line` / `col`） |
| `symbol.definition` | `word` | 工程级找定义，和 F12 同一条路径，只认声明位置；回 `hits[{path,line,col}]` 与 `count` |
| `cancel` | — | 撤掉等待中的任务 |
| `diag.list` / `diag.at` | `line?` | 当前诊断，含错误码 |
| `symbol.at` | `line` | 该行之前的大纲符号（Krait 用 Krait 的大纲） |

还没接的：`debug.start/step/stack/locals/eval`、`designer.add/set/gen`。
它们会明确回 `BUS_UNSUPPORTED` 并说明替代做法，不会假装执行。

## 三、边界

- 请求文件 100 毫秒轮询一次；同一条命令只在总线空闲时取，编译期间新请求排队等着。
- 编译任务默认 180 秒超时，超时回 `BUS_TIMEOUT`，任务不会被杀掉（`kc` 是独立进程）。
- 总线里的 `file.write` 走的是真实编辑缓冲，所以自动保存、自动分析、状态栏提示和手动编辑一模一样。
- 截图是 IDE 自己渲染完的像素（`eframe` 回读），不是外部截屏。

## 四、已验证（2026-12-06，release 构建，虚拟桌面）

`build\step-accept.ps1` 一次跑完，输出存 `build\bus-test\accept.log`：

1. 冷启动 `start_page=true`、打开文档 0、最近项目来自磁盘；
2. `project.open` 后 `kind=krait`、`root` 指向工程源码目录、当前文件 `a.krt`；
3. 自动保存开：改一行停手，磁盘 mtime 变化、内容更新、状态栏 1 秒前保存过；关：mtime 不动、缓冲 `dirty=true`；
4. `build` 把 `a.krt` / `b.krt` 一起编成 `.umbx`；
5. `run` 输出 `sum=12`；
6. `check` 一个有错的文件，回 `K-T030`、`K-T031` 两条诊断；
7. `ui.screenshot` 落 1920×1032 PNG（约 130 KB）；
8. `project.close` 回启动页，最近项目仍在。
