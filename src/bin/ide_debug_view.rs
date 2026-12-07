//! 从 antumbra.rs 拆出的模块（A4）。父模块的私有项对子模块可见，use super::* 直接取。
#![allow(dead_code)]

use super::*;

pub(crate) fn parse_diagnostics(output: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for line in output.lines() {
        if line.starts_with("   =") || line.trim().is_empty() {
            continue;
        }
        let Some((file, num, tail)) = split_diag_line(line) else {
            continue;
        };
        let error = tail.starts_with("error");
        if !error && !tail.starts_with("warning") {
            continue;
        }
        // `error[PN-E001]: 未知名称` → 列表里带上码，和 kc 的 `K-S101 …` 口径一致。
        let message = if let Some(rest) = tail.split_once("]: ") {
            let code = tail
                .split_once('[')
                .and_then(|(_, r)| r.split_once(']'))
                .map(|(c, _)| c)
                .unwrap_or("");
            if code.is_empty() {
                rest.1.to_string()
            } else {
                format!("{code} {}", rest.1)
            }
        } else if let Some(rest) = tail.split_once(": ") {
            rest.1.to_string()
        } else {
            tail.to_string()
        };
        out.push(Diagnostic {
            file: file.to_string(),
            line: num,
            error,
            message,
        });
    }
    out
}

pub(crate) fn split_diag_line(line: &str) -> Option<(&str, usize, &str)> {
    let mut start = 0;
    while let Some(rel) = line[start..].find(':') {
        let colon = start + rel;
        let rest = &line[colon + 1..];
        let digits: usize = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && rest[digits..].starts_with(':') {
            let num = rest[..digits].parse().ok()?;
            let tail = rest[digits + 1..].trim();
            if tail.starts_with("error") || tail.starts_with("warning") {
                return Some((&line[..colon], num, tail));
            }
        }
        start = colon + 1;
    }
    None
}
