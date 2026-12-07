//! Krait 的库形态：命令行 `kc`、C ABI 运行库与生成器共用同一份实现。
//! 二进制只负责参数解析，语言本体都在这里。

pub mod ast;
pub mod bcl;
pub mod cabi;
pub mod cbyte;
pub mod codegen;
pub mod diag;
pub mod doc;
pub mod ffi;
pub mod fmt;
pub mod gc;
pub mod index;
pub mod lex;
pub mod parse;
pub mod pkg;
pub mod sema;
pub mod ty;
pub mod umbx;
pub mod vm;
pub mod cabi_gen;
