//! 编译器与 IDE 共用的内建类型名表。
//!
//! 这里是唯一来源：语义分析用 `BUILTIN_TYPES` 识别语言内建类型，IDE 补全用同一张表，
//! 避免编辑器再维护一份已经过期的候选列表。

/// 内建类型名：不用 `import` 就能写的那些（`Result`、`Option`、`String` …）。
///
/// 语义分析判断“这个名字是内建还是用户类型”时查这张表；改名要同步文档与 `.pnbi`。
pub const BUILTIN_TYPES: &[&str] = &[
    "Result",
    "Option",
    "Fault",
    "WinError",
    "HResult",
    "NtStatus",
    "String",
    "WStr",
    "WStrBuf",
    "Bytes",
    "BytesMut",
    "Root",
    "Scope",
    "Ctx",
    "Unknown",
    "List",
    "Dictionary",
    "Task",
];

/// 规范 8.3 的语言级标量名。六十四位不写后缀（int / uint / float）；旧宽度名
/// （int64 / uint64 / float64）与 C# 短名（long / short / byte / double）都是硬错
/// （PN-T101），不得出现在补全候选里。读取点在 `ide_frontend`（补全候选）。
#[allow(dead_code)]
pub const PRIMITIVE_TYPES: &[&str] = &[
    "bool", "int8", "int16", "int32", "int", "uint8", "uint16", "uint32", "uint", "float32",
    "float", "uintptr", "intptr",
];

/// 不是 `Prim`，但语法层可用的类型名。`Retained` / `Pinned` / `Root` 不在其中：
/// 源码里写它们直接报 PN-H001（生命周期角色由编译器推断，统一写 `handle<T>`）。
#[allow(dead_code)]
pub const SPECIAL_TYPES: &[&str] = &["void", "handle", "View", "ptr", "Ptr", "weak", "__func"];
