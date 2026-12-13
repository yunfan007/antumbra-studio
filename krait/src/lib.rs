//! Krait 的库形态：命令行 `kc`、C ABI 运行库与生成器共用同一份实现。
//! 二进制只负责参数解析，语言本体都在这里。
//!
//! 处理流水线是单向的：
//! `lex`（词法）→ `parse`（语法树）→ `sema`（检查）→ `codegen`（UMBX 字节码）
//! → `umbx`（序列化）/ `vm`（执行）。
//! `gc` 是运行期内存模型，`ffi`/`cabi`/`cabi_gen` 管跨语言边界，
//! `cbyte`/`pkg` 管包与外部字节码，`fmt`/`doc`/`index`/`molt_core` 是工具面。

/// 语法树节点。只描述“写下来的形状”，不含类型与语义。
pub mod ast;
/// 标准库：散列、正则、JSON、时间、网络，以及条目清单（`bcl.yaml` 的来源）。
pub mod bcl;
/// C ABI 运行库：把 Krait 函数导出成 C 可调用的入口。
pub mod cabi;
/// C 字节包（`.cbyte`）：清单 + 目标文件，负责自洽性校验。
pub mod cbyte;
/// 代码生成：语法树 → UMBX 指令。
pub mod codegen;
/// 诊断码表与渲染（规范 13 章）。
pub mod diag;
/// 文档生成（`kc doc`）。
pub mod doc;
/// 外部函数调用：加载 DLL/so、取符号、按 ABI 组参数。
pub mod ffi;
/// 格式化（`kc fmt`）。
pub mod fmt;
/// 运行期内存模型：VERDICT 簇裁决与 ARC-GC 环回收。
pub mod gc;
/// 符号索引（`kc index`），给编辑器跳转用。
pub mod index;
/// 词法分析。
pub mod lex;
/// Python → Krait 迁移（`molt`）。
pub mod molt_core;
/// 递归下降语法分析。
pub mod parse;
/// 包管理与锁文件。
pub mod pkg;
/// 语义检查：名字解析、类型检查、所有权与可空性。
pub mod sema;
/// 检查期类型与布局计算。
pub mod ty;
/// UMBX 模块格式：指令编解码与模块头。
pub mod umbx;
/// 字节码解释器。
pub mod vm;
/// 从 Krait 源码生成 C 头文件与导出包装（`.kradll`）。
pub mod cabi_gen;
