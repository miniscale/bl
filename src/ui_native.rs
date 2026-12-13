//! 本程序的原生窗口、托盘显隐和进程内存管理。
use anyhow::Result;
use gpui_kit::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{
    Foundation::HWND,
    System::{
        LibraryLoader::GetModuleHandleW,
        Memory::{HeapOptimizeResources, HeapSetInformation},
        SystemServices::{HEAP_OPTIMIZE_RESOURCES_CURRENT_VERSION, HEAP_OPTIMIZE_RESOURCES_INFORMATION},
        Threading::{GetCurrentProcess, SetProcessWorkingSetSize},
    },
    UI::WindowsAndMessaging::*,
};

/// 旧帧和图片已释放后，让 Windows 尽量取消提交进程堆中的空闲内存。
/// 再一次性移出可回收的驻留页。后续按需调入，不限制监控线程的工作集大小。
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

/// 不拥有原生窗口，只借存其句柄；生命周期由 GPUI 主窗口管理。
#[derive(Clone, Copy)]
pub struct NativeWindow(usize);
impl NativeWindow {
    pub fn new(window: &Window) -> Result<Self> {
        let handle = HasWindowHandle::window_handle(window)
            .map_err(|error| anyhow::anyhow!("读取 GPUI 原生窗口句柄失败：{error}"))?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else {
            anyhow::bail!("本程序的托盘需要 Windows 窗口");
        };
        let result = Self(handle.hwnd.get() as usize);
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
    /// 这里的后台专指隐藏或最小化，窗口仅失去焦点并不算后台。
    pub fn background(self) -> bool {
        unsafe { IsWindowVisible(self.hwnd()) == 0 || IsIconic(self.hwnd()) != 0 }
    }
    pub fn hide(self) {
        unsafe {
            ShowWindow(self.hwnd(), SW_HIDE);
        }
    }
    pub fn restore(self, window: &Window) {
        // 最小化时使用还原，其余隐藏窗口只显示，最后交由 GPUI 激活窗口。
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
