//! GPUI 主线程已有 Win32 消息循环。独立工具窗不挂在主窗口下，主窗口隐藏、
//! 最小化时仍能显示；回调仅记请求，不在 Windows 的嵌套消息循环中重入 GPUI。
use anyhow::{ensure, Context, Result};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{CreateFontW, DeleteObject, DEFAULT_CHARSET, FW_NORMAL, HFONT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::GetDpiForWindow, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const STATUS: usize = 101;
const CLICK: isize = 1;
const RESTORE: isize = 2;
const TOGGLE: isize = 4;
const MODS: u32 = MOD_CONTROL | MOD_ALT;

#[derive(Clone, Copy)]
pub(super) enum Hotkey {
    Restore,
    Toggle,
}

impl Hotkey {
    pub(super) const ALL: [Self; 2] = [Self::Restore, Self::Toggle];
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Restore => "Ctrl + Alt + F9 · 唤回主窗口",
            Self::Toggle => "Ctrl + Alt + F10 · 显示或隐藏悬浮窗",
        }
    }
    fn key(self) -> u32 {
        match self {
            Self::Restore => VK_F9.into(),
            Self::Toggle => VK_F10.into(),
        }
    }
    fn id(self) -> i32 {
        match self {
            Self::Restore => RESTORE as i32,
            Self::Toggle => TOGGLE as i32,
        }
    }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

// 用户数据仅为有界标志位，不存 Rust 对象指针。一个轮询间隔内重复切换互相抵消。
fn hotkey_request(flags: isize, id: usize, chord: u32) -> isize {
    match Hotkey::ALL
        .into_iter()
        .find(|key| id == key.id() as usize && chord == ((key.key() << 16) | MODS))
    {
        Some(Hotkey::Restore) => flags | RESTORE,
        Some(Hotkey::Toggle) => flags ^ TOGGLE,
        None => flags,
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let flags = GetWindowLongPtrW(hwnd, GWLP_USERDATA);
    match msg {
        WM_HOTKEY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, hotkey_request(flags, w, l as u32));
        }
        WM_COMMAND if w == STATUS && l as HWND == GetDlgItem(hwnd, STATUS as i32) => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags | CLICK);
        }
        WM_CLOSE => {
            // 不销毁热键接收窗口，更不能 PostQuitMessage 结束主线程。
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, flags & !TOGGLE);
            ShowWindow(hwnd, SW_HIDE);
        }
        _ => return DefWindowProcW(hwnd, msg, w, l),
    }
    0
}

pub(super) struct Requests {
    pub restore: bool,
    pub toggle: bool,
}

pub(super) struct Panel {
    hwnd: HWND,
    status: HWND,
    font: HFONT,
    dpi: u32,
    registered: [bool; 2],
    summary: String,
}

impl Panel {
    pub(super) fn new() -> Result<Self> {
        unsafe {
            let class = wide("BiliLotteryMiniStatus");
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                hInstance: instance,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                lpszClassName: class.as_ptr(),
                lpfnWndProc: Some(procedure),
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                return Err(std::io::Error::last_os_error()).context("注册悬浮窗失败");
            }
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class.as_ptr(),
                wide("直播抽奖助手 · 点击状态返回主窗口").as_ptr(),
                WS_POPUP | WS_CAPTION | WS_SYSMENU,
                0,
                0,
                320,
                112,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err(std::io::Error::last_os_error()).context("创建悬浮窗失败");
            }
            let status = CreateWindowExW(
                0,
                wide("BUTTON").as_ptr(),
                wide("正在读取监控状态…").as_ptr(),
                WS_CHILD | WS_VISIBLE | BS_MULTILINE as u32 | BS_FLAT as u32,
                0,
                0,
                0,
                0,
                hwnd,
                STATUS as HMENU,
                instance,
                null(),
            );
            let mut panel = Self {
                hwnd,
                status,
                font: null_mut(),
                dpi: 0,
                registered: [false; 2],
                summary: String::new(),
            };
            if status.is_null() {
                return Err(std::io::Error::last_os_error()).context("创建悬浮窗状态按钮失败");
            }
            panel.resize()?;
            Ok(panel)
        }
    }

    // 仅首次定位到主屏工作区右下角。拖到其他屏幕后按新 DPI 调整，不覆盖拖动位置。
    fn resize(&mut self) -> Result<()> {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            if self.dpi == dpi {
                return Ok(());
            }
            let scale = |n: i32| n * dpi as i32 / 96;
            let (width, height) = (scale(320), scale(110));
            let mut area = RECT::default();
            let mut flags = SWP_NOACTIVATE | SWP_NOZORDER;
            if self.dpi != 0
                || SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut area as *mut RECT).cast(), 0)
                    == 0
            {
                flags |= SWP_NOMOVE;
            }
            let mut client = RECT::default();
            ensure!(
                SetWindowPos(
                    self.hwnd,
                    null_mut(),
                    (area.right - width - scale(16)).max(area.left),
                    (area.bottom - height - scale(16)).max(area.top),
                    width,
                    height,
                    flags
                ) != 0
                    && GetClientRect(self.hwnd, &mut client) != 0
                    && MoveWindow(self.status, 0, 0, client.right, client.bottom, 1) != 0,
                "调整悬浮窗失败：{}",
                std::io::Error::last_os_error()
            );
            let font = CreateFontW(
                -scale(15),
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                0,
                0,
                0,
                0,
                wide("Microsoft YaHei UI").as_ptr(),
            );
            if !font.is_null() {
                SendMessageW(self.status, WM_SETFONT, font as usize, 1);
                if !self.font.is_null() {
                    DeleteObject(self.font);
                }
                self.font = font;
            }
            self.dpi = dpi;
        }
        Ok(())
    }

    pub(super) fn visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    pub(super) fn toggle(&mut self) -> Result<()> {
        let show = !self.visible();
        if show {
            self.resize()?;
        }
        unsafe {
            ShowWindow(self.hwnd, if show { SW_SHOWNOACTIVATE } else { SW_HIDE });
        }
        ensure!(self.visible() == show, "悬浮窗显隐失败");
        Ok(())
    }

    pub(super) fn update(&mut self, summary: &str) -> Result<()> {
        if !self.visible() {
            return Ok(());
        }
        self.resize()?;
        if self.summary != summary {
            let text = summary.replacen(" · ", "\r\n", 1);
            ensure!(
                unsafe { SetWindowTextW(self.status, wide(&text).as_ptr()) } != 0,
                "更新悬浮窗失败：{}",
                std::io::Error::last_os_error()
            );
            summary.clone_into(&mut self.summary);
        }
        Ok(())
    }

    pub(super) fn active(&self, key: Hotkey) -> bool {
        self.registered[key as usize]
    }

    pub(super) fn bind(&mut self, key: Hotkey, enable: bool) -> Result<()> {
        if self.active(key) == enable {
            return Ok(());
        }
        unsafe {
            if enable {
                ensure!(
                    RegisterHotKey(self.hwnd, key.id(), MODS | MOD_NOREPEAT, key.key()) != 0,
                    "{}：注册失败，组合键可能被占用（{}）",
                    key.label(),
                    std::io::Error::last_os_error()
                );
            } else {
                ensure!(
                    UnregisterHotKey(self.hwnd, key.id()) != 0,
                    "{}：注销失败（{}）",
                    key.label(),
                    std::io::Error::last_os_error()
                );
            }
            let pending = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA);
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, pending & !(key.id() as isize));
        }
        self.registered[key as usize] = enable;
        Ok(())
    }

    pub(super) fn take(&self) -> Requests {
        let flags = unsafe { SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) };
        Requests {
            restore: flags & CLICK != 0 || (self.active(Hotkey::Restore) && flags & RESTORE != 0),
            toggle: self.active(Hotkey::Toggle) && flags & TOGGLE != 0,
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        unsafe {
            for key in Hotkey::ALL {
                if self.active(key) {
                    UnregisterHotKey(self.hwnd, key.id());
                }
            }
            DestroyWindow(self.hwnd);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_require_matching_id_and_chord_and_coalesce() {
        let restore = (u32::from(VK_F9) << 16) | MODS;
        let toggle = (u32::from(VK_F10) << 16) | MODS;
        let press = |flags, id: isize, chord| hotkey_request(flags, id as usize, chord);
        assert_eq!(press(0, RESTORE, toggle), 0);
        assert_eq!(press(0, TOGGLE, toggle ^ MOD_ALT), 0);
        assert_eq!(press(0, 99, restore), 0);
        let flags = press(CLICK, RESTORE, restore);
        assert_eq!(press(flags, RESTORE, restore), CLICK | RESTORE);
        let once = press(flags, TOGGLE, toggle);
        assert_eq!(once, CLICK | RESTORE | TOGGLE);
        assert_eq!(press(once, TOGGLE, toggle), flags);
    }

    #[test]
    #[ignore = "短暂注册 Ctrl+Alt+F10，需该组合键空闲；不模拟用户按键"]
    fn native_registration_conflict_release_and_pending_cancellation() {
        let mut first = Panel::new().unwrap();
        let mut second = Panel::new().unwrap();
        let key = Hotkey::Toggle;
        first.bind(key, true).unwrap();
        assert!(second.bind(key, true).is_err());
        assert!(!second.active(key));
        let trigger = || unsafe {
            SendMessageW(
                first.hwnd,
                WM_HOTKEY,
                key.id() as usize,
                ((key.key() << 16) | MODS) as isize,
            );
        };
        trigger();
        assert!(first.take().toggle);
        trigger();
        first.bind(key, false).unwrap();
        assert!(!first.take().toggle);
        second.bind(key, true).unwrap();
        drop(second);
        first.bind(key, true).unwrap();
    }

    #[test]
    fn hidden_window_routes_click_but_not_unregistered_hotkey_and_releases_handle() {
        let panel = Panel::new().unwrap();
        assert!(!panel.visible());
        let hwnd = panel.hwnd;
        unsafe {
            SendMessageW(
                hwnd,
                WM_HOTKEY,
                RESTORE as usize,
                ((u32::from(VK_F9) << 16) | MODS) as isize,
            );
            assert!(!panel.take().restore);
            SendMessageW(hwnd, WM_COMMAND, STATUS, panel.status as isize);
            assert!(panel.take().restore);
            assert!(!panel.take().restore);
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
            assert_ne!(IsWindow(hwnd), 0);
            drop(panel);
            assert_eq!(IsWindow(hwnd), 0);
        }
    }
}
