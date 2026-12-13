//! 给已经生成的 PE 换图标。
//!
//! 场景：`pnb build --exe app.exe --icon app.ico` 与 `pnb pack --image x.pnbx --icon app.ico`。
//! 走 `BeginUpdateResource` / `UpdateResource` / `EndUpdateResource`：只改资源节，
//! 文件尾部附加的字节码 overlay 原样保留——这正是单文件程序能带自己图标的前提。
//! 同一套调用在 `dev/tools/set_exe_icon.py` 里验证过，这里换成进程内实现，
//! 用户不需要装 Python，也不必先产出 exe 再手工改。

use std::path::Path;

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::path::Path;

    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::LibraryLoader::{
        BeginUpdateResourceW, EndUpdateResourceW, UpdateResourceW,
    };

    use crate::ico;

    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    /// 与 `dev/tools/set_exe_icon.py`、`build.rs` 同一语言 ID。
    const LANG_EN_US: u16 = 0x0409;
    /// Windows 只认 1..=0x7FFF 的整数资源 ID；图标组固定用 1（EXE 默认图标）。
    const MAX_IMAGES: usize = 0x7FFE;

    /// `MAKEINTRESOURCE(id)`：把整数 ID 塞进 PCWSTR 的低位。
    fn make_int(id: u16) -> *const u16 {
        id as usize as *const u16
    }

    /// 把 `ico` 里的每个尺寸替换进 PE 资源段，返回替换的条目数。
    ///
    /// 用 `BeginUpdateResource`/`UpdateResource` 就地改，不重写整个文件：
    /// 这样签名、重定位、清单都保持原样。
    pub fn apply(exe: &Path, ico_bytes: &[u8]) -> Result<usize, String> {
        let images = ico::parse(ico_bytes)?;
        if images.len() > MAX_IMAGES {
            return Err(format!(".ico 里 {:?} 张图，超过资源 ID 上限", images.len()));
        }
        if !exe.is_file() {
            return Err(format!("目标 {} 不存在", exe.display()));
        }
        let path_w: Vec<u16> = exe
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // 第二个参数 = 0：保留原有资源，只覆盖同 ID 的图标（否则会把清单一并删掉）。
        let update = unsafe { BeginUpdateResourceW(path_w.as_ptr(), 0) };
        if update.is_null() {
            let err = unsafe { GetLastError() };
            return Err(format!(
                "无法修改 {} 的资源段（WinError {err}）；文件是否正被运行或没有写权限？",
                exe.display()
            ));
        }

        let mut failure: Option<String> = None;
        for (i, img) in images.iter().enumerate() {
            let id = (i + 1) as u16;
            let ok = unsafe {
                UpdateResourceW(
                    update,
                    make_int(RT_ICON),
                    make_int(id),
                    LANG_EN_US,
                    img.bytes.as_ptr() as *const c_void,
                    img.bytes.len() as u32,
                )
            };
            if ok == 0 {
                failure = Some(format!(
                    "写入第 {id} 张图标失败（WinError {}）",
                    unsafe { GetLastError() }
                ));
                break;
            }
        }
        if failure.is_none() {
            let group = ico::group_dir(&images, 1);
            let ok = unsafe {
                UpdateResourceW(
                    update,
                    make_int(RT_GROUP_ICON),
                    make_int(1),
                    LANG_EN_US,
                    group.as_ptr() as *const c_void,
                    group.len() as u32,
                )
            };
            if ok == 0 {
                failure = Some(format!(
                    "写入图标组失败（WinError {}）",
                    unsafe { GetLastError() }
                ));
            }
        }

        // fDiscard：失败时丢弃已写入的部分，别把半套图标留在文件里。
        let discard = i32::from(failure.is_some());
        let committed = unsafe { EndUpdateResourceW(update, discard) };
        if let Some(e) = failure {
            return Err(e);
        }
        if committed == 0 {
            return Err(format!(
                "提交资源更新失败（WinError {}）",
                unsafe { GetLastError() }
            ));
        }
        Ok(images.len())
    }
}

/// 把 `ico_bytes` 写进 `exe` 的资源段，返回写入的图像张数。
///
/// 失败时必须让调用方看得见原因：图标是“有没有”的二元体验，
/// 静默忽略会让人以为参数没生效。
#[cfg(windows)]
pub fn apply(exe: &Path, ico_bytes: &[u8]) -> Result<usize, String> {
    imp::apply(exe, ico_bytes)
}

#[cfg(not(windows))]
/// 非 Windows 平台：PE 资源概念不存在，直接报不支持，不做假动作。
pub fn apply(_exe: &Path, _ico_bytes: &[u8]) -> Result<usize, String> {
    Err("PE 资源图标只在 Windows 上存在".to_string())
}

/// 给没写 `--icon` 的程序挑一个图标：先看源文件同名的 `.ico`，再看 `app.ico`。
///
/// 返回 `None` 表示保留基座自带图标——单文件程序是从 `pnb.exe` 复制的，
/// 它本身已经带着语言图标，所以“没配图标”不等于“没图标”。
pub fn discover(project_dir: Option<&Path>, stem: &str) -> Option<std::path::PathBuf> {
    let dir = project_dir?;
    let same_name = dir.join(format!("{stem}.ico"));
    if same_name.is_file() {
        return Some(same_name);
    }
    let app = dir.join("app.ico");
    if app.is_file() {
        return Some(app);
    }
    None
}
