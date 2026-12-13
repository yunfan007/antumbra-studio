//! Facula（光斑）：比 Git 简单的项目管理工具。
//!
//! 一个可执行文件两种用法：带动作走命令行，不带动作开图形界面。
//! 它不是 IDE 的一部分，IDE 只在菜单里起一个进程把它叫出来。

mod cli;
mod core;
mod gui;
/// Windows 任务栏图标（AUMID + ICON_BIG）。与 IDE 那边同一套做法，
/// 但它是独立 crate，不共享代码——复制比强行抽一个公共 crate 更省事。
mod taskbar;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        if let Err(e) = gui::run(None) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    // `facula gui [目录]`：直接把界面开到指定项目上
    if args[0] == "gui" {
        if let Err(e) = gui::run(args.get(1).map(std::path::PathBuf::from)) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }
    if !cli::run(&args) {
        eprintln!("不认识的动作：{}", args[0]);
        eprintln!("跑 facula help 看有哪些动作。");
        std::process::exit(2);
    }
}
