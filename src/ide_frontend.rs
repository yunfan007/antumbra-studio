//! 编译器提供给 IDE 的只读前端。
//!
//! IDE 不再自己维护关键字表、类型表或按行猜声明；补全候选统一走这里：
//! `parser` 负责已完整源码的 AST，`lexer` 负责输入到一半时的容错符号扫描，
//! 内建类型表与 `sema` 共用 `builtin_types`。
//!
//! 这里只做只读分析，不进入语义检查、代码生成或运行器。

use crate::ast::*;
use crate::builtin::BCL_SOURCES;
use crate::builtin_types::{BUILTIN_TYPES, PRIMITIVE_TYPES, SPECIAL_TYPES};
use crate::diag::Diag;
use crate::lexer::{lex, Token};
use crate::parser::parse_program;
use std::collections::HashSet;
use std::sync::OnceLock;

/// `docs/语法参考.md` 第 18 节当前有效关键字的编译器侧副本。
/// 已废弃的 `mut` / `match` / `auto` 等不在此表，补全和高亮都不再提示；`weak`（弱引用\n/// 类型前缀）与 `Unsafe`（唯一允许碰 `Ptr<T>` 的块）在 2026-12-13 补进来 —— 此前这张表\n/// 把 `weak` 当成已废弃词，用户写对了反而没有补全。
/// 注意 `var` 仍是有效关键字（局部类型推导），它出现在下面的表里是对的 ——
/// 这行注释曾把 `var` 一并写成废弃，与实现相反，2026-12-12 已更正。
pub const KEYWORDS: &[&str] = &[
    "namespace",
    "using",
    "as",
    "struct",
    "class",
    "enum",
    "impl",
    "const",
    "layer",
    "fn",
    "deinit",
    "let",
    "var",
    "if",
    "else",
    "unless",
    "switch",
    "case",
    "default",
    "while",
    "until",
    "do",
    "for",
    "in",
    "step",
    "loop",
    "break",
    "continue",
    "return",
    "try",
    "catch",
    "finally",
    "guard",
    "public",
    "private",
    "protected",
    "internal",
    "static",
    "readonly",
    "move",
    "exclusive",
    "safe",
    "local",
    "cycle",
    "true",
    "false",
    "None",
    "null",
    "new",
    "self",
    "weak",
    "Unsafe",
];

/// 一条补全候选。`rank` 越小越靠前：当前文件符号 < 库符号 < 关键字。
#[derive(Clone, Debug)]
pub struct Candidate {
    pub label: String,
    pub kind: &'static str,
    pub rank: u8,
}

/// 补全的唯一入口：关键字、内建类型、当前文件 AST 符号、内置 BCL 符号。
/// `cursor_line` 是 1 基行号；输入到一半、AST 解析失败时自动降级到词法符号扫描。
pub fn completion_candidates(file: &str, src: &str, cursor_line: usize, prefix: &str) -> Vec<Candidate> {
    // 属性补全：光标在未闭合的 `[` 之后时，只列特性名，不把关键字混进来。
    let line = src.lines().nth(cursor_line.saturating_sub(1)).unwrap_or("");
    let prefix_len = prefix.chars().count();
    let before_word: String = line
        .chars()
        .take(line.chars().count().saturating_sub(prefix_len))
        .collect();
    if before_word.trim_end().ends_with('[') {
        return ["Obsolete]", "Deprecated]", "Pure]", "NotNull]"]
            .iter()
            .filter(|attr| {
                prefix.is_empty() || attr.to_lowercase().starts_with(&prefix.to_lowercase())
            })
            .map(|attr| Candidate {
                label: attr.to_string(),
                kind: "特性",
                rank: 0,
            })
            .collect();
    }
    if prefix.len() < 2 || !prefix.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return Vec::new();
    }
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |candidate: Candidate| {
        if candidate.label.starts_with(prefix) && seen.insert(candidate.label.clone()) {
            candidates.push(candidate);
        }
    };

    for &keyword in KEYWORDS {
        add(Candidate {
            label: keyword_insert(keyword),
            kind: "关键字",
            rank: 0,
        });
    }
    for &ty in BUILTIN_TYPES.iter().chain(PRIMITIVE_TYPES).chain(SPECIAL_TYPES) {
        add(Candidate {
            label: ty.to_string(),
            kind: "内建类型",
            rank: 1,
        });
    }
    for candidate in source_candidates(file, src, cursor_line) {
        add(candidate);
    }
    for candidate in bcl_candidates() {
        add(candidate.clone());
    }

    candidates.sort_by(|a, b| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| a.label.len().cmp(&b.label.len()))
            .then_with(|| a.label.cmp(&b.label))
    });
    candidates.truncate(10);
    candidates
}

/// 生成代码写入前必须经过同一套 parser；语法错误直接返回给 IDE，不落盘。
pub fn validate_source(file: &str, src: &str) -> Result<(), Vec<Diag>> {
    parse_program(file, src).map(|_| ())
}

fn keyword_insert(keyword: &str) -> String {
    if matches!(
        keyword,
        "namespace"
            | "using"
            | "as"
            | "struct"
            | "class"
            | "enum"
            | "impl"
            | "const"
            | "layer"
            | "fn"
            | "deinit"
            | "let"
            | "var"
            | "if"
            | "else"
            | "unless"
            | "switch"
            | "case"
            | "default"
            | "while"
            | "until"
            | "do"
            | "for"
            | "in"
            | "step"
            | "loop"
            | "break"
            | "continue"
            | "return"
            | "try"
            | "catch"
            | "finally"
            | "guard"
            | "public"
            | "private"
            | "protected"
            | "internal"
            | "static"
            | "readonly"
            | "move"
            | "new"
    ) {
        format!("{keyword} ")
    } else {
        keyword.to_string()
    }
}

fn candidate(name: &str, kind: &'static str, rank: u8) -> Candidate {
    Candidate {
        label: name.to_string(),
        kind,
        rank,
    }
}

fn source_candidates(file: &str, src: &str, cursor_line: usize) -> Vec<Candidate> {
    match parse_program(file, src) {
        Ok(program) => ast_candidates(&program, cursor_line),
        Err(_) => token_candidates(src, cursor_line),
    }
}

fn ast_candidates(program: &Program, cursor_line: usize) -> Vec<Candidate> {
    let mut out = Vec::new();
    for import in &program.imports {
        out.push(candidate(&import.alias, "模块别名", 2));
    }
    collect_items(&program.items, &mut out);

    let mut functions = Vec::new();
    flatten_fns(&program.items, &mut functions);
    if let Some(active) = functions
        .iter()
        .filter(|f| f.line as usize <= cursor_line)
        .max_by_key(|f| f.line)
    {
        for param in &active.params {
            out.push(candidate(&param.name, "参数", 2));
        }
        collect_block_locals(&active.body, cursor_line, &mut out);
    }
    out
}

fn collect_items(items: &[Item], out: &mut Vec<Candidate>) {
    for item in items {
        match item {
            Item::Struct(decl) => {
                out.push(candidate(&decl.name, "类型", 2));
                for field in &decl.fields {
                    out.push(candidate(&field.name, "字段", 2));
                }
            }
            Item::Enum(decl) => {
                out.push(candidate(&decl.name, "类型", 2));
                for variant in &decl.variants {
                    out.push(candidate(&variant.name, "枚举值", 2));
                }
            }
            Item::Fn(decl) => out.push(candidate(&decl.name, "函数", 2)),
            Item::Layer(decl) => {
                out.push(candidate(&decl.name, "层", 2));
                collect_items(&decl.items, out);
            }
            Item::Const(decl) => out.push(candidate(&decl.name, "常量", 2)),
            Item::Impl(decl) => {
                out.push(candidate(&decl.ty_name, "类型", 2));
                for f in &decl.fns {
                    out.push(candidate(&f.name, "方法", 2));
                }
            }
            Item::Extern(decl) => out.push(candidate(&decl.name, "外部函数", 2)),
            Item::TypeAlias(decl) => out.push(candidate(&decl.name, "别名", 2)),
        }
    }
}

fn flatten_fns<'a>(items: &'a [Item], out: &mut Vec<&'a FnDecl>) {
    for item in items {
        match item {
            Item::Fn(decl) => out.push(decl),
            Item::Impl(decl) => out.extend(decl.fns.iter()),
            Item::Layer(decl) => flatten_fns(&decl.items, out),
            _ => {}
        }
    }
}

fn collect_block_locals(block: &Block, cursor_line: usize, out: &mut Vec<Candidate>) {
    for stmt in &block.stmts {
        collect_stmt_locals(stmt, cursor_line, out);
    }
    if let Some(tail) = &block.tail {
        collect_expr_locals(tail, cursor_line, out);
    }
}

fn collect_stmt_locals(stmt: &Stmt, cursor_line: usize, out: &mut Vec<Candidate>) {
    match stmt {
        Stmt::Let { name, line, .. } if *line as usize <= cursor_line => {
            out.push(candidate(name, "局部变量", 2));
        }
        Stmt::For { init, body, step, .. } => {
            if let Some(init) = init {
                collect_stmt_locals(init, cursor_line, out);
            }
            collect_block_locals(body, cursor_line, out);
            if let Some(step) = step {
                collect_stmt_locals(step, cursor_line, out);
            }
        }
        Stmt::While { body, .. } | Stmt::DoWhile { body, .. } | Stmt::Loop { body, .. } => {
            collect_block_locals(body, cursor_line, out)
        }
        Stmt::Try {
            body,
            catch_name,
            catch_block,
            finally,
            line,
            ..
        } => {
            if *line as usize <= cursor_line {
                if let Some(name) = catch_name {
                    out.push(candidate(name, "异常变量", 2));
                }
            }
            collect_block_locals(body, cursor_line, out);
            if let Some(block) = catch_block {
                collect_block_locals(block, cursor_line, out);
            }
            if let Some(block) = finally {
                collect_block_locals(block, cursor_line, out);
            }
        }
        Stmt::Expr(expr)
        | Stmt::Assign { value: expr, .. }
        | Stmt::AssignOp { value: expr, .. }
        | Stmt::Return(Some(expr), _) => collect_expr_locals(expr, cursor_line, out),
        _ => {}
    }
}

fn collect_expr_locals(expr: &Expr, cursor_line: usize, out: &mut Vec<Candidate>) {
    match &expr.kind {
        ExprKind::If {
            cond,
            then_blk,
            else_blk,
        } => {
            collect_expr_locals(cond, cursor_line, out);
            collect_block_locals(then_blk, cursor_line, out);
            if let Some(other) = else_blk {
                collect_expr_locals(other, cursor_line, out);
            }
        }
        ExprKind::Match { scrut, arms } => {
            collect_expr_locals(scrut, cursor_line, out);
            for arm in arms {
                if arm.line as usize <= cursor_line {
                    for (name, _) in &arm.binds {
                        out.push(candidate(name, "模式绑定", 2));
                    }
                }
                collect_expr_locals(&arm.body, cursor_line, out);
            }
        }
        ExprKind::Block(block) | ExprKind::Guard(block) => {
            collect_block_locals(block, cursor_line, out)
        }
        ExprKind::Try(inner) | ExprKind::Move(inner) => {
            collect_expr_locals(inner, cursor_line, out)
        }
        ExprKind::Cast { expr: inner, .. } | ExprKind::Unary { expr: inner, .. } => {
            collect_expr_locals(inner, cursor_line, out)
        }
        ExprKind::Field(inner, _) => collect_expr_locals(inner, cursor_line, out),
        ExprKind::Binary { lhs, rhs, .. } => {
            collect_expr_locals(lhs, cursor_line, out);
            collect_expr_locals(rhs, cursor_line, out);
        }
        ExprKind::Call { callee, args, .. } => {
            collect_expr_locals(callee, cursor_line, out);
            for arg in args {
                collect_expr_locals(arg, cursor_line, out);
            }
        }
        ExprKind::StructLit { fields, .. } => {
            for (_, value) in fields {
                collect_expr_locals(value, cursor_line, out);
            }
        }
        ExprKind::Interp(parts) => {
            for part in parts {
                if let InterpPart::Expr(expr) = part {
                    collect_expr_locals(expr, cursor_line, out);
                }
            }
        }
        _ => {}
    }
}

fn token_candidates(src: &str, cursor_line: usize) -> Vec<Candidate> {
    let Ok(tokens) = lex(src) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (index, token) in tokens.iter().enumerate() {
        let line = token.line as usize;
        let Some(word) = token.ident() else {
            continue;
        };
        let next_ident = tokens.get(index + 1).and_then(Token::ident);
        match word {
            "struct" | "class" | "enum" | "impl" | "layer" | "const" => {
                if let Some(name) = next_ident {
                    out.push(candidate(name, "声明", 2));
                }
            }
            "fn" => {
                if let Some(name) = next_ident {
                    out.push(candidate(name, "函数", 2));
                }
            }
            "let" if line <= cursor_line => {
                if let Some(name) = next_ident {
                    out.push(candidate(name, "局部变量", 2));
                }
            }
            _ => {}
        }
    }
    out
}

fn bcl_candidates() -> &'static [Candidate] {
    static BCL: OnceLock<Vec<Candidate>> = OnceLock::new();
    BCL.get_or_init(|| {
        let mut out = Vec::new();
        for source in BCL_SOURCES {
            let Ok(program) = parse_program(source.path, source.text) else {
                continue;
            };
            collect_bcl_items(&program.items, &mut out);
        }
        out
    })
}

fn collect_bcl_items(items: &[Item], out: &mut Vec<Candidate>) {
    for item in items {
        match item {
            Item::Struct(decl) => {
                out.push(candidate(&decl.name, "BCL 类型", 3));
                for field in &decl.fields {
                    out.push(candidate(&field.name, "BCL 字段", 3));
                }
            }
            Item::Enum(decl) => {
                out.push(candidate(&decl.name, "BCL 类型", 3));
                for variant in &decl.variants {
                    out.push(candidate(&variant.name, "BCL 枚举值", 3));
                }
            }
            Item::Fn(decl) => out.push(candidate(&decl.name, "BCL 函数", 3)),
            Item::Const(decl) => out.push(candidate(&decl.name, "BCL 常量", 3)),
            Item::Impl(decl) => {
                for f in &decl.fns {
                    out.push(candidate(&f.name, "BCL 方法", 3));
                }
            }
            Item::Layer(decl) => collect_bcl_items(&decl.items, out),
            Item::Extern(decl) => out.push(candidate(&decl.name, "BCL 外部函数", 3)),
            Item::TypeAlias(decl) => out.push(candidate(&decl.name, "BCL 别名", 3)),
        }
    }
}
