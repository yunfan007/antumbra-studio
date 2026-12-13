//! 随二进制发布的内置资源：BCL 与 Win32 投影。
//!
//! 这些文件在编译 `pnb` 时通过 `include_str!` 进入可执行文件，运行时不再依赖
//! 安装目录里的 `bcl\` / `proj\` 副本。外置目录仍可作为覆盖层：
//! 同名模块优先使用用户提供的版本，缺少的模块由内置版本补齐。

use crate::ast::Program;
use crate::diag::Diag;
use crate::parser;
use crate::pnbi::PnbFile;

/// 一段内建源码：逻辑模块名 + 源码文本。
///
/// 内建 BCL 与投影（`.pnbi`）都以源码形式内嵌进二进制，`module` 用于去重与诊断定位。
pub struct Source {
    /// 投影/BCL 的逻辑模块名，用于去重。
    pub module: &'static str,
    /// 诊断中显示的来源名。
    pub path: &'static str,
    pub text: &'static str,
}

/// 内建 BCL 的源文件清单。工程里同名模块（或 `--bcl` 覆盖层）优先，这里只是兜底。
pub const BCL_SOURCES: &[Source] = &[
    Source {
        module: "System.Console",
        path: "<builtin>/bcl/console.pnb",
        text: include_str!("bcl/console.pnb"),
    },
    Source {
        module: "System.IO",
        path: "<builtin>/bcl/io.pnb",
        text: include_str!("bcl/io.pnb"),
    },
    Source {
        module: "System.Math",
        path: "<builtin>/bcl/math.pnb",
        text: include_str!("bcl/math.pnb"),
    },
    // 设置存储：注册表上的「键 → 值」，给"我需要记住这个选择"提供一处归属。
    Source {
        module: "System.Settings",
        path: "<builtin>/bcl/settings.pnb",
        text: include_str!("bcl/settings.pnb"),
    },
    Source {
        module: "System.Net",
        path: "<builtin>/bcl/net.pnb",
        text: include_str!("bcl/net.pnb"),
    },
    Source {
        module: "System.Text",
        path: "<builtin>/bcl/text.pnb",
        text: include_str!("bcl/text.pnb"),
    },
    Source {
        module: "System.Time",
        path: "<builtin>/bcl/time.pnb",
        text: include_str!("bcl/time.pnb"),
    },
    Source {
        module: "System.Windows.Forms",
        path: "<builtin>/bcl/winforms.pnb",
        text: include_str!("bcl/winforms.pnb"),
    },
    Source {
        module: "System.UI",
        path: "<builtin>/bcl/system_ui.pnb",
        text: include_str!("bcl/system_ui.pnb"),
    },
    Source {
        module: "System.Text.Json",
        path: "<builtin>/bcl/json.pnb",
        text: include_str!("bcl/json.pnb"),
    },
    Source {
        module: "System.Serialization",
        path: "<builtin>/bcl/serialization.pnb",
        text: include_str!("bcl/serialization.pnb"),
    },
    Source {
        module: "System.Log",
        path: "<builtin>/bcl/log.pnb",
        text: include_str!("bcl/log.pnb"),
    },
    Source {
        module: "System.Cli",
        path: "<builtin>/bcl/cli.pnb",
        text: include_str!("bcl/cli.pnb"),
    },
    Source {
        module: "System.IO.Path",
        path: "<builtin>/bcl/path.pnb",
        text: include_str!("bcl/path.pnb"),
    },
    Source {
        module: "System.Collections",
        path: "<builtin>/bcl/collections.pnb",
        text: include_str!("bcl/collections.pnb"),
    },
    Source {
        module: "System.Text.RegularExpressions",
        path: "<builtin>/bcl/regex.pnb",
        text: include_str!("bcl/regex.pnb"),
    },
    Source {
        module: "System.Diagnostics",
        path: "<builtin>/bcl/diagnostics.pnb",
        text: include_str!("bcl/diagnostics.pnb"),
    },
];

/// 内建投影：反射、JSON、正则、路径、加密、压缩等宿主能力。
///
/// 每个 `Source.module` 就是语言里 `import` 时写的路径头。
pub const PROJ_SOURCES: &[Source] = &[
    Source {
        module: "penumbra.reflect",
        path: "<builtin>/proj/reflect.pnbi",
        text: include_str!("../proj/reflect.pnbi"),
    },
    Source {
        module: "win.kernel32",
        path: "<builtin>/proj/kernel32.pnbi",
        text: include_str!("../proj/kernel32.pnbi"),
    },
    Source {
        module: "win.advapi32",
        path: "<builtin>/proj/advapi32.pnbi",
        text: include_str!("../proj/advapi32.pnbi"),
    },    Source {
        module: "win.dyn",
        path: "<builtin>/proj/dyn.pnbi",
        text: include_str!("../proj/dyn.pnbi"),
    },
    Source {
        module: "win.user32",
        path: "<builtin>/proj/user32.pnbi",
        text: include_str!("../proj/user32.pnbi"),
    },
    Source {
        module: "win.com",
        path: "<builtin>/proj/com.pnbi",
        text: include_str!("../proj/com.pnbi"),
    },
    Source {
        module: "penumbra.net",
        path: "<builtin>/proj/net.pnbi",
        text: include_str!("../proj/net.pnbi"),
    },
    Source {
        module: "penumbra.diag",
        path: "<builtin>/proj/diag.pnbi",
        text: include_str!("../proj/diag.pnbi"),
    },
    Source {
        module: "penumbra.text",
        path: "<builtin>/proj/penumbra.text.pnbi",
        text: include_str!("../proj/penumbra.text.pnbi"),
    },
    Source {
        module: "penumbra.data",
        path: "<builtin>/proj/penumbra.data.pnbi",
        text: include_str!("../proj/penumbra.data.pnbi"),
    },
    Source {
        module: "penumbra.regex",
        path: "<builtin>/proj/penumbra.regex.pnbi",
        text: include_str!("../proj/penumbra.regex.pnbi"),
    },
    Source {
        module: "penumbra.path",
        path: "<builtin>/proj/penumbra.path.pnbi",
        text: include_str!("../proj/penumbra.path.pnbi"),
    },
    Source {
        module: "penumbra.os",
        path: "<builtin>/proj/penumbra.os.pnbi",
        text: include_str!("../proj/penumbra.os.pnbi"),
    },
    Source {
        module: "penumbra.bytes",
        path: "<builtin>/proj/penumbra.bytes.pnbi",
        text: include_str!("../proj/penumbra.bytes.pnbi"),
    },
    Source {
        module: "penumbra.crypto",
        path: "<builtin>/proj/penumbra.crypto.pnbi",
        text: include_str!("../proj/penumbra.crypto.pnbi"),
    },
    Source {
        module: "penumbra.jobs",
        path: "<builtin>/proj/penumbra.jobs.pnbi",
        text: include_str!("../proj/penumbra.jobs.pnbi"),
    },
    Source {
        module: "penumbra.app",
        path: "<builtin>/proj/penumbra.app.pnbi",
        text: include_str!("../proj/penumbra.app.pnbi"),
    },
];

/// 解析内置 BCL，跳过已经由用户源文件提供的同名模块。
pub fn parse_bcl(existing: &[Program]) -> (Vec<Program>, Vec<Diag>) {
    let mut programs = Vec::new();
    let mut diags = Vec::new();
    for src in BCL_SOURCES {
        if existing
            .iter()
            .chain(programs.iter())
            .any(|p| p.module == src.module)
        {
            continue;
        }
        match parser::parse_program(src.path, src.text) {
            Ok(p) => programs.push(p),
            Err(mut ds) => diags.append(&mut ds),
        }
    }
    (programs, diags)
}

/// 解析内置投影，跳过已经由外置 `.pnbi` 提供的同名模块。
pub fn parse_projs(existing: &[PnbFile]) -> Vec<PnbFile> {
    let mut projs = Vec::new();
    for src in PROJ_SOURCES {
        if existing
            .iter()
            .chain(projs.iter())
            .any(|p| p.module == src.module)
        {
            continue;
        }
        projs.push(crate::pnbi::parse_pnbi(src.path, src.text));
    }
    projs
}
