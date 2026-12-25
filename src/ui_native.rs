//! 本程序的原生窗口、托盘显隐和进程内存管理。
use anyhow::Result;
use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::core::BOOL;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM},
    System::{
        LibraryLoader::GetModuleHandleW,
        Memory::{HeapOptimizeResources, HeapSetInformation},
        SystemServices::{
            HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION,
        },
        Threading::{GetCurrentProcess, GetCurrentThreadId, SetProcessWorkingSetSize},
    },
    UI::WindowsAndMessaging::*,
};

/// 旧帧和图片已释放后，让 Windows 尽量取消提交进程堆中的空闲内存。
/// 再请求一次性缩减整个进程的工作集。后续可按需调入页面，不设置长期内存上限。
pub fn reclaim_idle_memory() {
    let info = HEAP_OPTIMIZE_RESOURCES_INFORMATION {
        Version: HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION,
        Flags: 0,
    };
    // 空堆句柄作用于本进程的所有适用堆。两个提示互相独立，系统拒绝时仍可正常唤回。
    unsafe {
        HeapSetInformation(
            std::ptr::null_mut(),
            HeapOptimizeResources,
            std::ptr::from_ref(&info).cast(),
            std::mem::size_of_val(&info),
        );
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

// 仅在同步枚举窗口期间借给 Win32 回调，shown 记录首次匹配窗口执行显示后的可见性。
struct ShowRequest {
    maximized: bool,
    shown: bool,
}

// 启动兜底只接受本线程的 GPUI 窗口类，不能把其他原生对话框当作主窗口显示。
// lparam 指向 show_startup_window 栈上请求；EnumThreadWindows 同步返回前该指针始终有效。
unsafe extern "system" fn show_gpui_window(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let mut class_name = [0u16; 32];
    let len = GetClassNameW(hwnd, class_name.as_mut_ptr(), class_name.len() as i32);
    let expected: Vec<u16> = "Zed::Window".encode_utf16().collect();
    if len <= 0 || class_name[..len as usize] != expected[..] {
        return 1;
    }
    let request = &mut *(lparam as *mut ShowRequest);
    let command = if request.maximized {
        SW_SHOWMAXIMIZED
    } else {
        SW_SHOW
    };
    ShowWindow(hwnd, command);
    request.shown = IsWindowVisible(hwnd) != 0;
    // 返回零停止枚举；未匹配的窗口返回一继续查找。
    0
}

/// `NativeWindow::new` 失败时显式显示本线程的 GPUI 顶层窗口。
/// `activate_window` 只应用隐藏窗口的位置及显示状态信息，不会让普通隐藏窗口可见；
/// 这里不依赖托盘恢复事件（它能工作的前提是已有原生句柄）。
pub fn show_startup_window(maximized: bool) -> bool {
    let mut request = ShowRequest {
        maximized,
        shown: false,
    };
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(show_gpui_window),
            (&mut request as *mut ShowRequest) as isize,
        );
    }
    request.shown
}

/// 不拥有原生窗口，只借存其句柄；生命周期由 GPUI 主窗口管理。
#[derive(Clone, Copy)]
pub struct NativeWindow(usize);
impl NativeWindow {
    // 只提取已存在的 Win32 句柄并设置共享资源图标，不创建或接管 GPUI 窗口。
    pub fn new(window: &Window) -> Result<Self> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow::anyhow!("读取 GPUI 原生窗口句柄失败：{error}"))?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            anyhow::bail!("本程序的托盘需要 Windows 窗口");
        };
        let result = Self(handle.hwnd.get() as usize);
        // 资源编号与构建脚本一致。LoadIconW 返回共享图标，窗口借用它，无需手动销毁。
        unsafe {
            let icon = LoadIconW(GetModuleHandleW(std::ptr::null()), 1 as *const u16);
            if !icon.is_null() {
                SendMessageW(result.hwnd(), WM_SETICON, ICON_BIG as usize, icon as isize);
                SendMessageW(
                    result.hwnd(),
                    WM_SETICON,
                    ICON_SMALL as usize,
                    icon as isize,
                );
            }
        }
        Ok(result)
    }
    fn hwnd(self) -> HWND {
        self.0 as HWND
    }
    /// 只在隐藏或最小化时挂起界面，失焦的可见窗口仍需刷新。
    pub fn background(self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()) == 0 || IsIconic(self.hwnd()) != 0 }
    }
    /// 主窗口隐藏或最小化时直接按后台处理。窗口可见时再按进程判断前台归属，避免误判本应用的对话框。
    pub fn notification_background(self) -> bool {
        let foreground = unsafe { GetForegroundWindow() };
        let mut foreground_pid = 0;
        if !foreground.is_null() {
            unsafe { GetWindowThreadProcessId(foreground, &mut foreground_pid) };
        }
        is_notification_background(self.background(), foreground_pid)
    }
    /// 只改变可见性，保留窗口和事件循环，以便托盘操作唤回同一窗口。
    pub fn hide(self) {
        unsafe {
            ShowWindow(self.hwnd(), SW_HIDE);
        }
    }
    pub fn restore(self, window: &Window) {
        // 最小化时使用还原，其余隐藏窗口只显示，最后交由 GPUI 激活窗口。
        // 不重建窗口或事件循环，托盘唤回会继续使用已有的页面、草稿和后台任务状态。
        unsafe {
            ShowWindow(
                self.hwnd(),
                if IsIconic(self.hwnd()) != 0 {
                    SW_RESTORE
                } else {
                    SW_SHOW
                },
            );
        }
        window.activate_window();
    }
}

fn is_notification_background(hidden_or_minimized: bool, foreground_pid: u32) -> bool {
    // 切换窗口时可能短暂无前台句柄，避免把未知状态误判成已切到其他应用。
    hidden_or_minimized || (foreground_pid != 0 && foreground_pid != std::process::id())
}

#[cfg(test)]
mod tests {
    use super::is_notification_background;
    use crate::{
        model::{Config, View},
        notification::{enqueue_live, Channel},
    };

    #[test]
    fn notification_background_includes_other_apps_but_not_our_dialogs() {
        let app = std::process::id();
        let other = if app == 1 { 2 } else { 1 };
        assert!(!is_notification_background(false, app));
        assert!(is_notification_background(false, other));
        assert!(!is_notification_background(false, 0));
        assert!(is_notification_background(true, app));
        assert!(is_notification_background(true, 0));
    }

    #[test]
    fn notification_rechecks_focus_after_live_avatar_load() {
        // 用同一条通知模拟加载头像前后两次判断，验证焦点变化和关闭“仅后台通知”的效果。
        let mut config = Config {
            notification_background_only: true,
            live_notice_rooms: vec![12],
            ..Default::default()
        };
        let mut view = View::default();
        enqueue_live(&mut view, &config, 12, 22, 7, "主播", "直播标题");
        let notice = &view.notifications[0];
        let app = std::process::id();
        let other = if app == 1 { 2 } else { 1 };
        let channel =
            |cfg: &Config, pid| notice.channel(cfg, is_notification_background(false, pid));
        assert_eq!(channel(&config, other), Channel::System);
        assert_eq!(channel(&config, app), Channel::InApp);
        config.notification_background_only = false;
        assert_eq!(channel(&config, app), Channel::System);
    }
}
