# dev/ —— 语言完成度验证工具集

**这个目录不是产品代码。**

这里放的是用来**验证 Penumbra 这门语言做到了什么**的工具与用例：示例程序、回归脚本、门禁、压测、C ABI 探针、规范符合性用例。它的用途只有一个 —— 让仓库里的每一条“已实现”都能被复现，而不是只靠一句声明。

删掉整个 `dev/` 目录不会影响 `pnb` 编译器、`antumbra` IDE 或任何产品构建：产品侧只依赖 `src/`、`Cargo.toml`、`proj/` 投影与 `src/bcl/` 内置类库。

## 目录

| 目录 | 内容 |
|---|---|
| `examples/` | 语言、BCL、WinForms、DLL/COM 示例；`tutorial/` 下是《新手教程》十二章的配套源码 |
| `tests/` | 回归脚本、C ABI 探针、测试用 DLL |
| `spec/` | 规范符合性用例（一条规范对应一个可判定用例） |
| `stress/` | 压测工程与随机用例生成 |
| `tools/` | 开发辅助脚本（图标生成等） |
| `build/` | 示例与回归的编译产物（不入库） |

## 怎么跑

在 `dev/` 目录下：

```powershell
pwsh -File tests/run_examples.ps1        # 全部示例编译 + 运行
pwsh -File tests/build_all_examples.ps1  # 只编译，检查诊断
pwsh -File tests/run_cycle_scc.ps1       # VERDICT 成环回收用例
pwsh -File tests/project_file.ps1        # 工程文件与引用
```

需要 `pnb` 在 PATH 上（安装包安装后即可），或把含 `pnb.exe` 的目录加进去。

## 说明

- 通过率不代表一切：门禁只回答“这些用例过没过”，不回答“语言设计对不对”。
- `spec/` 里的用例是**规范条款的可执行镜像**；规范改了，用例要跟着改，两边不一致就是缺陷。
- 这个目录里的代码风格与产品代码不同：用例追求短、直接、可判定，不追求工程化。