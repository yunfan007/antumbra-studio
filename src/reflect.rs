//! 编译期元数据（`pnb reflect`）。运行期那一半在 `vm::Image` 里 ——
//! `TypeInfo`/`FuncCode` 就是运行期反射读的表；这里这一半是给工具用的：
//! IDE 补全、文档生成、外部脚本检查"这个程序对外承诺了什么形状"。
//!
//! 版本号是**独立**的：`META_VERSION` 只描述这份元数据的形状，
//! 与 `format::FORMAT_VERSION`（字节码图的二进制布局）各走各的。
//! 加一个字段名的语义不该逼着图格式也跟着升版，反之亦然。

use crate::sema::{TypeKind, World};
use std::fmt::Write as _;

/// 元数据形状版本。改字段含义/增删字段时 +1；与图格式版本无关。
pub const META_VERSION: u16 = 1;

/// 一个类型的元数据视图。
pub struct MetaType {
    pub name: String,
    pub is_enum: bool,
    pub linear: bool,
    pub fields: Vec<(String, String)>,
    pub variants: Vec<String>,
}

/// 一个函数的元数据视图。
pub struct MetaFn {
    pub name: String,
    pub module: String,
    pub is_async: bool,
    pub params: Vec<(String, String)>,
    pub ret: String,
}

/// 从 World 收集可反射的元数据：类型（字段名+类型）与函数签名。
///
/// 只导出公开面：`[local]` 类型与私有不进元数据，反射看不到它们。
pub fn collect(w: &World) -> (Vec<MetaType>, Vec<MetaFn>) {
    let mut types = Vec::new();
    for t in &w.types {
        let mut mt = MetaType {
            name: t.short.clone(),
            is_enum: matches!(t.kind, TypeKind::Enum(_)),
            linear: w.is_linear(&crate::ty::Ty::Named(t.short.clone(), Vec::new())),
            fields: Vec::new(),
            variants: Vec::new(),
        };
        match &t.kind {
            TypeKind::Struct(fs) => {
                for f in fs {
                    mt.fields.push((f.name.clone(), f.ty.display().to_string()));
                }
            }
            TypeKind::Enum(vs) => {
                mt.variants = vs.iter().map(|v| v.name.clone()).collect();
            }
            _ => {}
        }
        types.push(mt);
    }
    let mut fns = Vec::new();
    for f in &w.fns {
        fns.push(MetaFn {
            name: f.short.clone(),
            module: f.module.clone(),
            is_async: f.is_async,
            params: f
                .params
                .iter()
                .map(|p| (p.name.clone(), p.ty.display().to_string()))
                .collect(),
            ret: f.ret.display().to_string(),
        });
    }
    (types, fns)
}

/// 人类可读的清单：`pnb reflect` 的默认输出。
pub fn dump(w: &World) -> String {
    let (types, fns) = collect(w);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Penumbra 元数据 v{META_VERSION}（字节码图格式 v{}）",
        crate::format::FORMAT_VERSION
    );
    let _ = writeln!(out, "# 类型 {} 个，函数 {} 个", types.len(), fns.len());
    for t in &types {
        if t.is_enum {
            let _ = writeln!(out, "enum {} {{ {} }}", t.name, t.variants.join(" | "));
            continue;
        }
        if t.fields.is_empty() {
            continue;
        }
        let _ = writeln!(out, "type {}{} {{", t.name, if t.linear { " [linear]" } else { "" });
        for (n, ty) in &t.fields {
            let _ = writeln!(out, "  {n}: {ty}");
        }
        let _ = writeln!(out, "}}");
    }
    for f in &fns {
        // 库内的实现细节（BCL、投影）也列出来：工具要能看见全部符号。
        let params: Vec<String> = f
            .params
            .iter()
            .map(|(n, t)| format!("{n}: {t}"))
            .collect();
        let _ = writeln!(
            out,
            "fn {}.{}({}) -> {}{}",
            f.module,
            f.name,
            params.join(", "),
            f.ret,
            if f.is_async { "  [async]" } else { "" }
        );
    }
    out
}

/// 机器可读版本（手写 JSON 字面量，不引依赖）。
pub fn dump_json(w: &World) -> String {
    let (types, fns) = collect(w);
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{{\"meta_version\":{META_VERSION},\"image_version\":{},\"types\":[",
        crate::format::FORMAT_VERSION
    );
    for (i, t) in types.iter().enumerate() {
        let _ = write!(
            out,
            "{{\"name\":\"{}\",\"enum\":{},\"linear\":{},\"fields\":[",
            esc(&t.name),
            t.is_enum,
            t.linear
        );
        for (j, (n, ty)) in t.fields.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{{\"name\":\"{}\",\"type\":\"{}\"}}", esc(n), esc(ty));
        }
        let _ = write!(out, "],\"variants\":[");
        for (j, v) in t.variants.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{}\"", esc(v));
        }
        let _ = write!(out, "]}}{}", if i + 1 == types.len() { "" } else { "," });
    }
    let _ = writeln!(out, "],\"funcs\":[");
    for (i, f) in fns.iter().enumerate() {
        let _ = write!(
            out,
            "{{\"name\":\"{}\",\"module\":\"{}\",\"async\":{},\"ret\":\"{}\",\"params\":[",
            esc(&f.name),
            esc(&f.module),
            f.is_async,
            esc(&f.ret)
        );
        for (j, (n, ty)) in f.params.iter().enumerate() {
            if j > 0 {
                out.push(',');
            }
            let _ = write!(out, "{{\"name\":\"{}\",\"type\":\"{}\"}}", esc(n), esc(ty));
        }
        let _ = write!(out, "]}}{}", if i + 1 == fns.len() { "" } else { "," });
    }
    out.push_str("]}\n");
    out
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

