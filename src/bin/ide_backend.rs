//! 后端能力表（A10）。
//!
//! IDE 不再自己判断“原生后端不能跑 / 不能调 / 会出 .h 头文件”。这些是后端的
//! 属性，集中在 `Backend::profile()` 一张表里；IDE 只问能力，不问实现。
//! 以后再加后端（比如 JIT）时，改这张表就够了，界面分支不用动。

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Backend {
    Vm,
    Native,
}

pub(crate) struct BackendProfile {
    pub label: &'static str,
    pub project_value: &'static str,
    /// 主产物扩展名。
    pub artifact_ext: &'static str,
    /// 能不能直接在 IDE 里运行。
    pub can_run: bool,
    /// 能不能做 VM 行级调试。
    pub can_debug: bool,
    /// 构建后是否产出 C++ 头文件（`<stem>.h` 与 `.abi.json`）。
    pub emits_header: bool,
    /// 构建成功的状态栏文案。
    pub build_ok_text: &'static str,
    /// 产物形态说明，用于提示与工具提示。
    pub artifact_hint: &'static str,
}

impl Backend {
    pub(crate) fn profile(self) -> BackendProfile {
        match self {
            Backend::Vm => BackendProfile {
                label: "VM 字节码",
                project_value: "vm",
                artifact_ext: "pnbx",
                can_run: true,
                can_debug: true,
                emits_header: false,
                build_ok_text: "构建成功",
                artifact_hint: ".pnbx 整图，可运行、可调试",
            },
            Backend::Native => BackendProfile {
                label: "原生 x64",
                project_value: "native",
                artifact_ext: "asm",
                can_run: false,
                can_debug: false,
                emits_header: true,
                build_ok_text: "原生构建成功（.asm / .h / .abi.json）",
                artifact_hint: "只生成 .asm / .h / .abi.json，运行需要 C++ 工具链链接",
            },
        }
    }

    pub(crate) fn label(self) -> &'static str {
        self.profile().label
    }

    pub(crate) fn project_value(self) -> &'static str {
        self.profile().project_value
    }

    pub(crate) fn from_project(s: &str) -> Self {
        if s.eq_ignore_ascii_case("native") {
            Backend::Native
        } else {
            Backend::Vm
        }
    }

    pub(crate) fn extension(self) -> &'static str {
        self.profile().artifact_ext
    }

    pub(crate) fn can_run(self) -> bool {
        self.profile().can_run
    }

    pub(crate) fn can_debug(self) -> bool {
        self.profile().can_debug
    }

    pub(crate) fn emits_header(self) -> bool {
        self.profile().emits_header
    }

    pub(crate) fn build_ok_text(self) -> &'static str {
        self.profile().build_ok_text
    }
}
