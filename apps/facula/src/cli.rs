//! 命令行：每个动作一行字，不要求用户背选项。
//!
//! 原则和图形界面一致——同一份 `core`，两条入口。凡是 GUI 能做的事，
//! 这里都有对应动作；凡是这里能做的事，GUI 也不该缺（例如打标签、导出、自检）。

use crate::core::{fmt_time, Kind, Repo, Snapshot};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::exit;

const HELP: &str = "\
Facula（光斑）· 比 Git 简单的项目管理

用法：facula <动作> [参数]

  仓库
    init [目录]              在目录里建仓库（.facula），默认当前目录
    where                    打印仓库位置
    status                   工作区哪些文件新增 / 修改 / 删除了

  快照
    save [-m 说明]           把现在的样子存成一张快照
    log [-n 10] [--grep 词] [--label 名字]
                             看历史，可按说明里的词或标签过滤
    show <快照>              一张快照的详情：时间、标签、说明、文件清单
    files [快照]             列出该快照管着哪些文件、各多大（默认最新）
    cat <快照> <路径>        把快照里某个文件原样打到标准输出

  比较与回退
    diff [a] [b]             无参：工作区 vs 最新；一参：a vs 最新；两参：a vs b
    restore <快照|标签>      把工作区还原到那张快照（还原前自动保存当前状态）
    undo                     退回上一个快照

  标签与说明
    label <名字> [快照]      给快照起个名字（默认最新），restore 时可直接写名字
    label -d [快照]          撕掉标签
    note <快照> <说明…>      改某张快照的说明

  整理
    export <快照> <目录>     把快照摊进一个目录（不带 .facula，直接能看）
    gc [--dry-run]           回收没有快照引用的对象；--dry-run 只算不删
    verify                   自检：对象是否齐全、内容与哈希是否对得上

  界面
    gui [目录]               打开图形界面，可指定初始项目
    version                  版本号

快照既可以写 id，也可以写标签。不带任何参数运行 facula 直接开图形界面。
";

/// 运行期失败：仓库找不到、对象读不出、当前状态不允许这么做。退出码 1。
fn die(msg: &str) -> ! {
    eprintln!("{msg}");
    exit(1)
}

/// 用法不对：缺参数、多参数、命令写错。退出码 2。
fn usage(msg: &str) -> ! {
    eprintln!("{msg}");
    exit(2)
}

/// 从当前目录往上找仓库；找不到就报错并提示先 `init`。
pub fn open_repo() -> Repo {
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    Repo::find(&cwd)
        .unwrap_or_else(|| die("这里不是 Facula 仓库（找不到 .facula），先跑 facula init"))
}

fn resolve(repo: &Repo, what: &str) -> String {
    if repo
        .meta()
        .join("snapshots")
        .join(format!("{what}.snap"))
        .exists()
    {
        return what.to_string();
    }
    // 允许用标签
    if let Some(s) = repo
        .history()
        .into_iter()
        .find(|x| x.label.as_deref() == Some(what))
    {
        return s.id;
    }
    // 再试 id 前缀：快照 id 很长，手敲前 8 位就该认
    let mut hits: Vec<String> = repo
        .history()
        .into_iter()
        .filter(|s| s.id.starts_with(what))
        .map(|s| s.id)
        .collect();
    if hits.len() == 1 {
        return hits.pop().unwrap();
    }
    if hits.len() > 1 {
        die(&format!("前缀 {what} 命中 {} 张快照，写长一点", hits.len()));
    }
    die(&format!("找不到快照或标签：{what}"))
}

/// 取一张快照，取不到就死
fn snap_or_die(repo: &Repo, what: &str) -> Snapshot {
    let id = resolve(repo, what);
    match repo.read_snapshot(&id) {
        Ok(s) => s,
        Err(e) => die(&e),
    }
}

fn head_or_die(repo: &Repo) -> Snapshot {
    match repo.head() {
        Some(h) => h,
        None => die("还没有快照，先跑 facula save"),
    }
}

/// 命令行总入口：按第一个参数分派动作，返回是否成功。
///
/// 缺参数、参数不认识都只打印用法并返回 false，不 panic。
pub fn run(args: &[String]) -> bool {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("help");
    let rest: Vec<&str> = args.iter().skip(1).map(|s| s.as_str()).collect();
    match cmd {
        "help" | "-h" | "--help" => {
            println!("{HELP}");
            true
        }
        "version" | "--version" | "-V" => {
            println!("facula {}", env!("CARGO_PKG_VERSION"));
            true
        }
        "init" => {
            let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
            let dir = rest.first().map(PathBuf::from).unwrap_or(cwd);
            init_at(&dir);
            true
        }
        "where" => {
            let r = match rest.first() {
                // 给路径时只认真的仓库：找不到就报错，不能把随便一个目录当仓库根报出去
                Some(p) => Repo::find(Path::new(p))
                    .unwrap_or_else(|| die(&format!("{p} 不是 Facula 仓库（往上没找到 .facula）"))),
                None => open_repo(),
            };
            println!("{}", r.root.display());
            true
        }
        "status" => {
            let r = open_repo();
            match r.status_detail() {
                Ok((list, unreadable)) => {
                    if list.is_empty() {
                        println!("工作区和最新快照一致，没有改动。");
                    } else {
                        for (p, k) in &list {
                            println!("{}  {}", k.zh(), p);
                        }
                        println!("共 {} 个文件有改动。", list.len());
                    }
                    for p in &unreadable {
                        println!("{p} 读不了（可能被别的程序占用），这次没参与比较。");
                    }
                }
                Err(e) => die(&e),
            }
            true
        }
        "save" => {
            let r = open_repo();
            // `-m` 之后的词和裸写的词一起拼成说明：`save -m 修 登录` 与 `save 修 登录` 等价
            let mut parts: Vec<String> = Vec::new();
            let mut i = 0;
            while i < rest.len() {
                if rest[i] == "-m" && i + 1 < rest.len() {
                    parts.push(rest[i + 1].to_string());
                    i += 2;
                } else {
                    parts.push(rest[i].to_string());
                    i += 1;
                }
            }
            let msg = parts.join(" ");
            match r.save(msg.trim(), false) {
                Ok(rep) => {
                    let s = &rep.snap;
                    let same = s
                        .parent
                        .as_ref()
                        .and_then(|p| r.read_snapshot(p).ok())
                        .map(|p| {
                            p.entries.len() == s.entries.len() && {
                                p.entries.iter().all(|(k, v)| {
                                    s.entries.get(k).map(|x| x.hash == v.hash).unwrap_or(false)
                                })
                            }
                        })
                        .unwrap_or(false);
                    if same {
                        println!(
                            "已保存快照 {}，{} 个文件（和上一张完全相同）。",
                            s.id,
                            s.entries.len()
                        );
                    } else {
                        println!("已保存快照 {}，{} 个文件。", s.id, s.entries.len());
                    }
                    for p in &rep.unreadable {
                        println!("{p} 读不了（可能被别的程序占用），没有进这张快照。");
                    }
                }
                Err(e) => die(&e),
            }
            true
        }
        "log" => {
            let r = open_repo();
            let mut n = 20usize;
            let mut grep = String::new();
            let mut label = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i] {
                    "-n" | "--count" if i + 1 < rest.len() => {
                        n = match rest[i + 1].parse() {
                            // 0 条不是"少列几条"，是用法写错了：与其输出"没有符合条件的历史项"误导人，
                            // 不如直接告诉他条数从 1 起。
                            Ok(v) if v >= 1 => v,
                            _ => usage("用法：facula log [-n 20] [--grep 词] [--label 名字]"),
                        };
                        i += 2;
                    }
                    "--grep" if i + 1 < rest.len() => {
                        grep = rest[i + 1].to_lowercase();
                        i += 2;
                    }
                    "--label" if i + 1 < rest.len() => {
                        label = rest[i + 1].to_string();
                        i += 2;
                    }
                    other => {
                        if let Ok(v) = other.parse::<usize>() {
                            if v == 0 {
                                usage("用法：facula log [-n 20] [--grep 词] [--label 名字]")
                            }
                            n = v;
                        }
                        i += 1;
                    }
                }
            }
            let mut h = r.history();
            h.reverse();
            if h.is_empty() {
                println!("还没有快照，跑 facula save 存一张。");
            }
            let total = h.len();
            let head_id = r.head_id();
            let mut shown = 0usize;
            for s in h {
                if !grep.is_empty() && !s.msg.to_lowercase().contains(&grep) {
                    continue;
                }
                if !label.is_empty() && s.label.as_deref() != Some(label.as_str()) {
                    continue;
                }
                if shown >= n {
                    break;
                }
                shown += 1;
                let lab = s.label.map(|l| format!(" [{l}]")).unwrap_or_default();
                let cur = if Some(&s.id) == head_id.as_ref() {
                    " ← 最新"
                } else {
                    ""
                };
                println!(
                    "{}  {}{}  {}（{} 个文件）{}",
                    s.id,
                    fmt_time(s.time),
                    lab,
                    s.msg,
                    s.entries.len(),
                    cur
                );
            }
            if shown == 0 && total > 0 {
                println!("没有符合条件的历史项。");
            }
            true
        }
        "show" => {
            let r = open_repo();
            if rest.is_empty() {
                usage("用法：facula show <快照>")
            }
            if rest.len() > 1 {
                usage("用法：facula show <快照>")
            }
            let s = snap_or_die(&r, rest[0]);
            println!("快照 {}", s.id);
            println!("时间 {}", fmt_time(s.time));
            println!("标签 {}", s.label.as_deref().unwrap_or("（无）"));
            println!("父快照 {}", s.parent.as_deref().unwrap_or("（这是第一张）"));
            println!(
                "说明 {}",
                if s.msg.is_empty() {
                    "（无说明）"
                } else {
                    &s.msg
                }
            );
            if s.auto {
                println!("自动 是（还原前替你存的那一张）");
            } else {
                println!("自动 否");
            }
            let parent = s.parent.as_ref().and_then(|p| r.read_snapshot(p).ok());
            let list = r.diff(parent.as_ref(), &s);
            let total: u64 = s.entries.values().map(|e| e.size).sum();
            println!(
                "文件 {} 个，合计 {}；相对上一张 {} 个变化",
                s.entries.len(),
                human(total),
                list.len()
            );
            if !list.is_empty() {
                println!();
                for (p, k) in list {
                    println!("{}  {}", k.zh(), p);
                }
            }
            true
        }
        "files" => {
            let r = open_repo();
            let h = match rest.first() {
                Some(x) => snap_or_die(&r, x),
                None => head_or_die(&r),
            };
            let mut total = 0u64;
            for (p, e) in &h.entries {
                println!("{:>10}  {}", human(e.size), p);
                total += e.size;
            }
            println!(
                "共 {} 个文件（快照 {}），合计 {}",
                h.entries.len(),
                h.id,
                human(total)
            );
            true
        }
        "cat" => {
            let r = open_repo();
            if rest.len() < 2 {
                usage("用法：facula cat <快照> <路径>")
            }
            let s = snap_or_die(&r, rest[0]);
            let path = rest[1..].join(" ").replace('\\', "/");
            match r.read_file(&s, &path) {
                Some(data) => {
                    let out = std::io::stdout();
                    let mut lock = out.lock();
                    let _ = lock.write_all(&data);
                    let _ = lock.flush();
                }
                None => die(&format!("快照 {} 里没有 {}", s.id, path)),
            }
            true
        }
        "diff" => {
            let r = open_repo();
            match rest.len() {
                0 => {
                    let head = head_or_die(&r);
                    let list = match r.status() {
                        Ok(l) => l,
                        Err(e) => die(&e),
                    };
                    // 读不了的要先说：否则文件被占用时这里一句"没有改动"，看着像世界和平
                    let now = r.scan().unwrap_or_else(|_| crate::core::Scan {
                        files: Default::default(),
                        unreadable: Vec::new(),
                    });
                    for p in &now.unreadable {
                        println!("{p} 读不了（可能被别的程序占用），这次没参与比较。");
                    }
                    if list.is_empty() {
                        println!("没有改动。");
                        return true;
                    }
                    println!("差异：工作区 vs {}", head.id);
                    let now_files = &now.files;
                    for (p, k) in list {
                        println!("{}  {}", k.zh(), p);
                        let old = head.entries.get(&p).map(|e| e.hash.as_str());
                        // 磁盘上的内容还没进对象库（save 才写），必须按字节比：
                        // 拿 scan 出来的哈希去查对象库查不到，会把"改一行"显示成"整篇删掉"。
                        let new = now_files.get(&p).map(|(data, _)| data.as_slice());
                        let lines = match (k, new) {
                            (Kind::Modified, Some(d)) => r.line_diff_bytes(old, d),
                            (Kind::Added, Some(d)) => r.line_diff_bytes(None, d),
                            (Kind::Deleted, _) => r.line_diff_bytes(old, b""),
                            _ => Vec::new(),
                        };
                        for line in lines {
                            println!("    {line}");
                        }
                    }
                }
                1 => {
                    let a = snap_or_die(&r, rest[0]);
                    let b = head_or_die(&r);
                    print_diff(&r, &a, &b, &format!("{} → {}", a.id, b.id));
                }
                _ => {
                    if rest.len() > 2 {
                        usage("用法：facula diff [快照 [快照]]")
                    }
                    let a = snap_or_die(&r, rest[0]);
                    let b = snap_or_die(&r, rest[1]);
                    print_diff(&r, &a, &b, &format!("{} → {}", a.id, b.id));
                }
            }
            true
        }
        "restore" => {
            if rest.is_empty() {
                usage("用法：facula restore <快照 id 或标签>")
            }
            if rest.len() > 1 {
                usage("用法：facula restore <快照 id 或标签>")
            }
            let r = open_repo();
            let id = resolve(&r, rest[0]);
            match r.restore(&id) {
                Ok(rep) => {
                    println!(
                        "已还原到 {id}，写了 {} 个文件。还原前状态存在 {}。",
                        rep.written, rep.guard
                    );
                    if !rep.stuck.is_empty() {
                        println!(
                            "{} 个文件没删掉（可能正被别的程序占用，下次 save 会把它们当新增）：",
                            rep.stuck.len()
                        );
                        for p in &rep.stuck {
                            println!("    {p}");
                        }
                    }
                }
                Err(e) => die(&e),
            }
            true
        }
        "undo" => {
            let r = open_repo();
            match r.undo() {
                Ok(s) => println!("{s}"),
                Err(e) => die(&e),
            }
            true
        }
        "label" => {
            let r = open_repo();
            let (name, target, remove) = match rest.first().copied() {
                None => usage("用法：facula label <名字> [快照] / facula label -d [快照]"),
                Some("-d") | Some("--delete") => (String::new(), rest.get(1).copied(), true),
                Some(n) => (n.to_string(), rest.get(1).copied(), false),
            };
            if rest.len() > 2 {
                usage("用法：facula label <名字> [快照] / facula label -d [快照]")
            }
            let id = match target {
                Some(t) => resolve(&r, t),
                None => r
                    .head_id()
                    .unwrap_or_else(|| die("还没有任何快照，先 save")),
            };
            if let Err(e) = r.set_label_at(&id, &name) {
                die(&e);
            }
            if remove {
                println!("已撕掉 {id} 的标签。");
            } else {
                println!("{id} 已标记为 [{name}]。");
            }
            true
        }
        "note" => {
            let r = open_repo();
            if rest.len() < 2 {
                usage("用法：facula note <快照> <说明…>")
            }
            let id = resolve(&r, rest[0]);
            let msg = rest[1..].join(" ");
            if let Err(e) = r.set_msg_at(&id, &msg) {
                die(&e);
            }
            println!("{id} 的说明改成了：{}", msg.trim());
            true
        }
        "export" => {
            let r = open_repo();
            if rest.len() < 2 {
                usage("用法：facula export <快照> <目录>")
            }
            let id = resolve(&r, rest[0]);
            let dir = PathBuf::from(rest[1]);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                die(&format!("建目录失败：{e}"))
            }
            match r.export(&id, &dir) {
                Ok(n) => println!("已把 {id} 的 {n} 个文件摊到 {}。", dir.display()),
                Err(e) => die(&e),
            }
            true
        }
        "gc" => {
            let r = open_repo();
            let dry = rest.iter().any(|x| *x == "--dry-run" || *x == "-n");
            match r.gc(dry) {
                Ok((n, bytes)) => {
                    if n == 0 {
                        println!("对象库很干净，没有可回收的东西。");
                    } else if dry {
                        println!(
                            "可以回收 {n} 个对象，约 {}（没有真删，去掉 --dry-run 再跑）。",
                            human(bytes)
                        );
                    } else {
                        println!("已回收 {n} 个对象，腾出 {}。", human(bytes));
                    }
                }
                Err(e) => die(&e),
            }
            true
        }
        "verify" => {
            let r = open_repo();
            let bad = r.verify();
            if bad.is_empty() {
                let (n, bytes) = r.object_stats();
                println!(
                    "自检通过：{} 张快照、{n} 个对象（{}）都对得上。",
                    r.history().len(),
                    human(bytes)
                );
            } else {
                for x in &bad {
                    println!("{x}");
                }
                println!("共 {} 处不对，考虑从备份恢复。", bad.len());
                exit(1);
            }
            true
        }
        "gui" => false, // 由 main 交给 gui::run，便于带初始目录
        _ => false,
    }
}

/// 字节数转人类可读（`1.2 MB`）。列表与统计共用。
pub fn human(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1024 * 1024 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1024 * 1024 * 1024 {
        format!("{:.1} MB", n as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.2} GB", n as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

/// 在指定目录初始化仓库并打印后续用法。
pub fn init_at(dir: &Path) {
    let r = Repo::at(dir);
    if r.exists() {
        println!("这里已经是 Facula 仓库：{}", r.meta().display());
        return;
    }
    match r.init() {
        Ok(_) => println!("已建仓库：{}", r.meta().display()),
        Err(e) => die(&e),
    }
}

/// 打印两张快照的差异（标题 + 逐条 `A/M/D 路径`）。
pub fn print_diff(repo: &Repo, a: &Snapshot, b: &Snapshot, title: &str) {
    println!("差异：{title}");
    let list = repo.diff(Some(a), b);
    if list.is_empty() {
        println!("两边一样。");
        return;
    }
    for (p, k) in list {
        println!("{}  {}", k.zh(), p);
        // 三种都要给行级差异：新增给 + 行、删除给 - 行、修改给两边的差。
        // 以前只有修改才展开，新增/删除在命令行里只剩一行标题，看不出到底加了什么。
        match k {
            Kind::Modified => {
                let old = a.entries.get(&p).map(|e| e.hash.as_str());
                let new = b.entries.get(&p).map(|e| e.hash.as_str());
                for line in repo.line_diff(old, new) {
                    println!("    {line}");
                }
            }
            Kind::Added => {
                let new = b.entries.get(&p).map(|e| e.hash.as_str());
                for line in repo.line_diff(None, new) {
                    println!("    {line}");
                }
            }
            Kind::Deleted => {
                let old = a.entries.get(&p).map(|e| e.hash.as_str());
                for line in repo.line_diff(old, None) {
                    println!("    {line}");
                }
            }
        }
    }
}
