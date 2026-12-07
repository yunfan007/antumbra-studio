//! 链接期判定（`pnblink` 的核心）：模块整图、SCC，以及跨模块才看得见的错。
//!
//! 规范里属于链接期的条款集中在这里：
//! * UM-E001 exclusive 参与环；
//! * UM-E002 exclusive 有第二个强引用所有者；
//! * UM-E003 safe 闭包内有环；
//! * UM-W001 类型未标注（字段可能形成环，需要显式表态）；
//! * XL-E004 对称强持有（A 强持有 B 且 B 强持有 A），仅在至少一侧显式声明
//!   exclusive / safe 时作为附加诊断；未声明成环的类型不阻断编译，由程序员承担泄漏。
//!
//! 导入面与模块名的错用扩展码 PN-E021 / PN-E022 表示：它们不是 Umbra 语义诊断，
//! 不应占用 UM 域的编号。这里不做诊断的重复实现：sema 已报过的名字/类型问题不会在此重报。

use crate::ast::Program;
use crate::sema::{TypeKind, World};
use crate::ty::Ty;
use std::collections::HashSet;

pub struct LinkStats {
    pub modules: usize,
    pub edges: usize,
    pub cycles: usize,
}

pub fn link_diags(w: &mut World, progs: &[Program], mod_idxs: &[usize]) -> LinkStats {
    let mut cycles = 0usize;

    // 模块重名
    let mut seen: Vec<(String, String, u32)> = Vec::new();
    for (i, p) in progs.iter().enumerate() {
        if let Some((_, first_file, _)) = seen.iter().find(|(name, _, _)| name == &p.module) {
            let f = p.file.clone();
            w.diags.push(
                crate::diag::Diag::error(
                    "PN-E022",
                    &f,
                    1,
                    format!("模块名 `{}` 重复（首次出现在 {}）", p.module, first_file),
                )
                .remedy("改模块路径，或把两个文件合并"),
            );
        } else {
            seen.push((p.module.clone(), p.file.clone(), 1));
        }
        let _ = i;
    }

    // import 目标不存在
    for p in progs {
        for imp in &p.imports {
            if !w.module_by_name.contains_key(&imp.path) {
                w.diags.push(
                    crate::diag::Diag::error(
                        "PN-E021",
                        &p.file,
                        imp.line,
                        format!("导入的模块 `{}` 在整图里不存在", imp.path),
                    )
                    .remedy("检查 --proj 是否包含该投影，或补上对应 .pnb"),
                );
            }
        }
    }

    // 类型间的强持有边。不能只看“字段直接写成 Named”：Retained<T>、Pinned<T>、
    // Option<T>、Result<T,E>、List<T>、Dictionary<K,V> 以及 enum 变体字段都可能持有对象。
    // 这些边是 exclusive/safe 判定的输入；Weak/Ref 不产生边。
    let mut edges_list: Vec<(u32, u32)> = Vec::new();
    for (i, t) in w.types.iter().enumerate() {
        let mut targets = Vec::new();
        match &t.kind {
            TypeKind::Struct(fs) => {
                for f in fs {
                    if f.weak || matches!(f.ty, Ty::Weak(_)) {
                        continue;
                    }
                    strong_targets(w, &f.ty, &mut targets, 0);
                }
            }
            TypeKind::Enum(vs) => {
                for v in vs {
                    for (_, ft) in &v.fields {
                        strong_targets(w, ft, &mut targets, 0);
                    }
                }
            }
            _ => {}
        }
        for j in targets {
            if j < w.types.len() as u32 {
                edges_list.push((i as u32, j));
            }
        }
    }
    // 同一类型字段重复出现时只记一条边；owner 计数另按源类型去重。
    edges_list.sort_unstable();
    edges_list.dedup();
    let edges = edges_list.len();

    // 强连通分量：UM-E001/E003 判“是否参与环”，UM-E002 判“强引用所有者个数”。
    let n = w.types.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (a, b) in &edges_list {
        adj[*a as usize].push(*b as usize);
        radj[*b as usize].push(*a as usize);
    }
    let (comp, comp_size) = scc(n, &adj, &radj);
    let self_loop = |i: usize| adj[i].contains(&i);
    let in_cycle = |i: usize| comp_size[comp[i]] > 1 || self_loop(i);

    // cycle(accepted) 是显式接受泄漏，不是“无环”；只统计真正处在环里的声明。
    for (i, t) in w.types.iter().enumerate() {
        if t.attrs.cycle_accepted.is_some() && in_cycle(i) {
            cycles += 1;
        }
    }

    for (i, t) in w.types.iter().enumerate() {
        if !matches!(t.kind, TypeKind::Struct(_) | TypeKind::Enum(_)) {
            continue;
        }
        if t.attrs.exclusive && in_cycle(i) {
            w.diags.push(
                crate::diag::Diag::error(
                    "UM-E001",
                    &t.file,
                    t.line,
                    format!("exclusive 类型 `{}` 参与了强引用环", t.short),
                )
                .remedy(
                    "改弱持有，或去掉 exclusive 标注并显式接受泄漏（cycle(accepted, \"理由\")）",
                ),
            );
        }
        // safe 看的是整个强引用闭包，而不是只看自己是否处在 SCC 里：
        // safe A -> B <-> C 也必须拒绝，哪怕 A 本身不在环上。
        if t.attrs.safe && closure_has_cycle(i, &adj, &comp, &comp_size, &self_loop) {
            w.diags.push(
                crate::diag::Diag::error(
                    "UM-E003",
                    &t.file,
                    t.line,
                    format!("safe 类型 `{}` 的强引用闭包内存在环，闭包必须无环", t.short),
                )
                .remedy("把环上的某一端改为弱引用；safe 不接受泄漏"),
            );
        }
        if t.attrs.exclusive {
            let mut owners: Vec<usize> = radj[i].iter().copied().filter(|x| *x != i).collect();
            owners.sort_unstable();
            owners.dedup();
            if owners.len() > 1 {
                w.diags.push(
                    crate::diag::Diag::error(
                        "UM-E002",
                        &t.file,
                        t.line,
                        format!(
                            "exclusive 类型 `{}` 有 {} 个强引用所有者（最多一个）",
                            t.short,
                            owners.len()
                        ),
                    )
                    .remedy("指定唯一的构造入口与所有者；其余位置改为弱引用"),
                );
            }
        }
    }

    // XL-E004：附加的“对称强持有”诊断。它只在至少一侧显式声明了 exclusive/safe
    // 时启用；两侧都未声明就是普通 ARC 环，编译期不阻断，泄漏由程序员承担。
    let mut reported: HashSet<(u32, u32)> = HashSet::new();
    for (i, t) in w.types.iter().enumerate() {
        if !matches!(t.kind, TypeKind::Struct(_)) {
            continue;
        }
        for &(a, b) in &edges_list {
            if a != i as u32 || b == i as u32 {
                continue;
            }
            if !edges_list.iter().any(|&(x, y)| x == b && y == a) {
                continue;
            }
            let other = &w.types[b as usize];
            if t.attrs.cycle_accepted.is_some() || other.attrs.cycle_accepted.is_some() {
                continue;
            }
            let declared =
                t.attrs.exclusive || t.attrs.safe || other.attrs.exclusive || other.attrs.safe;
            if !declared {
                continue;
            }
            let key = ((i as u32).min(b), (i as u32).max(b));
            if !reported.insert(key) {
                continue;
            }
            w.diags.push(
                crate::diag::Diag::error(
                    "XL-E004",
                    &t.file,
                    t.line,
                    format!(
                        "`{}` 与 `{}` 互相强持有，构成对称持有",
                        t.short, other.short
                    ),
                )
                .note("强持有不能成环：归零顺序不确定，任一侧的 deinit 都可能踩到已释放对象")
                .remedy("改弱持有（weak 字段）+ 登记表查询，或对环表态 cycle(accepted, \"理由\")"),
            );
        }
    }

    // UM-W001：未标注类型。只是提醒，不阻断；未声明不成环就由程序员负责泄漏。
    for p in progs {
        for item in &p.items {
            if let crate::ast::Item::Struct(s) = item {
                // 泛型模板本身不是可实例化的类型，归属语义由使用点的具体实例承担；
                // 单态化出来的实例不带源位置，不该再被这条提醒点名。
                if !s.type_params.is_empty() {
                    continue;
                }
                let a = &s.attrs;
                if !a.exclusive && !a.safe && !a.local && a.cycle_accepted.is_none() {
                    w.diags.push(crate::diag::Diag::warning(
                        "UM-W001",
                        &p.file,
                        s.line,
                        format!(
                            "类型 `{}` 未标注归属语义（exclusive / safe / local）",
                            s.name
                        ),
                    ));
                }
            }
        }
        let _ = mod_idxs;
    }

    LinkStats {
        modules: progs.len(),
        edges,
        cycles,
    }
}

/// 收集一个字段/变体类型实际强持有的对象类型。
///
/// `Retained<T>`、`Pinned<T>`、`Option<T>`、`Result<T,E>`、`List<T>`、
/// `Dictionary<K,V>` 都是拥有型包装；`Weak` / `Ref` / `handle<T>` 不持有对象。
/// 直接写 `B` 时压入 B；泛型包装递归到实参。深度上限防止病态嵌套。
/// 类型级强引用图上的环标记：只给“可能形成强引用环”的类型置 true。
/// 这是编译期可证明的保守下界；未列出的动态容器/外部边仍由运行时环核兜底。
pub(crate) fn type_cycle_flags(w: &World) -> Vec<bool> {
    let n = w.types.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut radj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, t) in w.types.iter().enumerate() {
        let mut targets = Vec::new();
        match &t.kind {
            TypeKind::Struct(fs) => {
                for f in fs {
                    if f.weak || matches!(f.ty, Ty::Weak(_)) {
                        continue;
                    }
                    strong_targets(w, &f.ty, &mut targets, 0);
                }
            }
            TypeKind::Enum(vs) => {
                for v in vs {
                    for (_, ft) in &v.fields {
                        strong_targets(w, ft, &mut targets, 0);
                    }
                }
            }
            _ => {}
        }
        for j in targets {
            if j < n as u32 {
                adj[i].push(j as usize);
                radj[j as usize].push(i);
            }
        }
    }
    let (comp, comp_size) = scc(n, &adj, &radj);
    (0..n)
        .map(|i| comp_size[comp[i]] > 1 || adj[i].contains(&i))
        .collect()
}

fn strong_targets(w: &World, t: &Ty, out: &mut Vec<u32>, depth: u32) {
    if depth > 16 {
        return;
    }
    match t {
        Ty::Named(n, args) => match n.as_str() {
            "Retained" | "Pinned" | "Root" | "Option" | "List" => {
                if let Some(a) = args.first() {
                    strong_targets(w, a, out, depth + 1);
                }
            }
            "Result" | "Dictionary" => {
                for a in args {
                    strong_targets(w, a, out, depth + 1);
                }
            }
            "handle" | "View" | "__func" => {}
            _ => {
                if let Some(idx) = w.type_by_name.get(n) {
                    out.push(*idx);
                }
            }
        },
        Ty::Ptr(..) | Ty::Weak(_) | Ty::Prim(_) | Ty::Unit => {}
    }
}

/// `start` 的强引用闭包里是否有环（包括 start 自身所在的 SCC）。
fn closure_has_cycle(
    start: usize,
    adj: &[Vec<usize>],
    comp: &[usize],
    comp_size: &[usize],
    self_loop: &impl Fn(usize) -> bool,
) -> bool {
    let mut seen = vec![false; adj.len()];
    let mut stack = vec![start];
    seen[start] = true;
    while let Some(v) = stack.pop() {
        if comp_size[comp[v]] > 1 || self_loop(v) {
            return true;
        }
        for &to in &adj[v] {
            if !seen[to] {
                seen[to] = true;
                stack.push(to);
            }
        }
    }
    false
}

/// Kosaraju 的双遍 DFS，返回每个节点的分量号与各分量规模。
/// 图为类型间的强持有边，规模是“类型数量”级别，递归深度可控。
fn scc(n: usize, adj: &[Vec<usize>], radj: &[Vec<usize>]) -> (Vec<usize>, Vec<usize>) {
    let mut visited = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for s in 0..n {
        if visited[s] {
            continue;
        }
        let mut stack = vec![(s, 0usize)];
        visited[s] = true;
        while let Some((v, i)) = stack.pop() {
            if i < adj[v].len() {
                stack.push((v, i + 1));
                let to = adj[v][i];
                if !visited[to] {
                    visited[to] = true;
                    stack.push((to, 0));
                }
            } else {
                order.push(v);
            }
        }
    }

    let mut comp = vec![usize::MAX; n];
    let mut sizes = Vec::new();
    for &s in order.iter().rev() {
        if comp[s] != usize::MAX {
            continue;
        }
        let id = sizes.len();
        let mut size = 0usize;
        let mut stack = vec![s];
        comp[s] = id;
        while let Some(v) = stack.pop() {
            size += 1;
            for &to in &radj[v] {
                if comp[to] == usize::MAX {
                    comp[to] = id;
                    stack.push(to);
                }
            }
        }
        sizes.push(size);
    }
    (comp, sizes)
}

#[cfg(test)]
mod static_cycle_tests {
    use super::*;
    use crate::ast::TypeAttrs;
    use crate::sema::{FieldMeta, TypeKind, TypeMeta};

    fn ty(name: &str) -> Ty {
        Ty::Named(name.to_string(), Vec::new())
    }

    fn ty1(name: &str, arg: Ty) -> Ty {
        Ty::Named(name.to_string(), vec![arg])
    }

    fn struct_ty(name: &str, fields: Vec<(&str, Ty, bool)>) -> TypeMeta {
        TypeMeta {
            name: name.to_string(),
            short: name.to_string(),
            kind: TypeKind::Struct(
                fields
                    .into_iter()
                    .map(|(n, t, weak)| FieldMeta {
                        name: n.to_string(),
                        ty: t,
                        weak,
                        line: 1,
                    })
                    .collect(),
            ),
            attrs: TypeAttrs::default(),
            deinit: None,
            file: "test.pnb".into(),
            line: 1,
            module: "test".into(),
        }
    }

    #[test]
    fn type_scc_marks_only_strongly_cyclic_types() {
        let mut w = World::default();
        let plain = w.add_type(struct_ty(
            "Plain",
            vec![("x", Ty::Prim(crate::ty::Prim::I32), false)],
        ));
        let node = w.add_type(struct_ty(
            "Node",
            vec![("next", ty1("Retained", ty("Node")), false)],
        ));
        let a = w.add_type(struct_ty(
            "A",
            vec![("b", ty1("Retained", ty("B")), false)],
        ));
        let b = w.add_type(struct_ty(
            "B",
            vec![("a", ty1("Retained", ty("A")), false)],
        ));
        let weak_a = w.add_type(struct_ty(
            "WeakA",
            vec![("b", ty1("Retained", ty("WeakB")), false)],
        ));
        let weak_b = w.add_type(struct_ty("WeakB", vec![("a", ty("WeakA"), true)]));

        let flags = type_cycle_flags(&w);
        assert!(!flags[plain as usize]);
        assert!(flags[node as usize]);
        assert!(flags[a as usize]);
        assert!(flags[b as usize]);
        assert!(!flags[weak_a as usize]);
        assert!(!flags[weak_b as usize]);
    }
}
