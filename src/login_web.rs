//! 每次登录独占一个 STA 和一个 InPrivate 会话。网页没有宿主对象或脚本桥。
use super::{session_fields, Step, UnboundedSender, SESSION_FIELDS};
use anyhow::{bail, ensure, Context, Result};
use std::{cell::Cell, path::Path, ptr::{null, null_mut}, sync::{mpsc, Mutex}, time::{Duration, Instant}};
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{core::{w, HSTRING, Interface, PCWSTR, PWSTR}, Win32::System::Com::*};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM},
    System::LibraryLoader::GetModuleHandleW,
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

const CHECK: u32 = WM_APP + 1;
const CANCEL: u32 = WM_APP + 2;
const UNAVAILABLE: &str = "无法启动独立登录窗口，请更新 Microsoft Edge WebView2 或使用扫码登录";

// 仅允许无自定义端口、无内嵌凭据的 B 站官方 HTTPS 主机导航。
fn official(uri: &str) -> bool {
    url::Url::parse(uri).is_ok_and(|url| {
        url.scheme() == "https" && url.port().is_none() && url.username().is_empty()
            && url.password().is_none() && matches!(url.host_str(),
                Some("passport.bilibili.com" | "account.bilibili.com" | "www.bilibili.com" | "bilibili.com"))
    })
}

// 仅在 CoInitializeEx 成功后创建；所有本线程 COM 对象释放后配对反初始化。
struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() } }
}
// 持有原生父窗口和上次布局尺寸；销毁父窗口时一并清理子按钮及窗口定时器。
struct Frame(HWND, Cell<(i32, i32, i32)>);
impl Drop for Frame {
    fn drop(&mut self) { unsafe { DestroyWindow(self.0); } }
}
// 控制器守卫先于父窗口析构，显式 Close 结束此次 WebView2 窗口会话。
struct Controller(ICoreWebView2Controller);
impl Drop for Controller {
    fn drop(&mut self) { unsafe { let _ = self.0.Close(); } }
}

// 只转发本机按钮与关闭操作。WebView2 回调和窗口过程内均不进行阻塞等待。
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLOSE => { PostMessageW(hwnd, CANCEL, 0, 0); 0 }
        WM_COMMAND if wp == 1 && lp != 0 && lp as HWND == GetDlgItem(hwnd, 1) => {
            PostMessageW(hwnd, CHECK, 0, 0); 0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

impl Frame {
    // 注册可复用的窗口类，创建父窗口、核对按钮和驱动取消检查的定时器。
    fn new() -> Result<Self> {
        unsafe {
            let instance = GetModuleHandleW(null());
            let class = WNDCLASSW {
                lpfnWndProc: Some(procedure), hInstance: instance,
                lpszClassName: w!("BiliLotteryLogin").0, hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                ..Default::default()
            };
            ensure!(RegisterClassW(&class) != 0 || GetLastError() == ERROR_CLASS_ALREADY_EXISTS, UNAVAILABLE);
            let hwnd = CreateWindowExW(0, class.lpszClassName, w!("B 站官网登录 · 登录完成后请核对账号").0,
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN, CW_USEDEFAULT, CW_USEDEFAULT,
                1100.min(GetSystemMetrics(SM_CXSCREEN) * 9 / 10), 800.min(GetSystemMetrics(SM_CYSCREEN) * 9 / 10),
                null_mut(), null_mut(), instance, null());
            ensure!(!hwnd.is_null(), UNAVAILABLE);
            let frame = Frame(hwnd, Cell::default());
            let button = CreateWindowExW(0, w!("BUTTON").0, w!("登录完成后，点击核对账号").0,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP, 0, 0, 1, 1, hwnd, 1 as _, instance, null());
            ensure!(!button.is_null() && SetTimer(hwnd, 1, 200, None) != 0, UNAVAILABLE);
            Ok(frame)
        }
    }

    // 最小化时跳过布局；按当前窗口 DPI 留出原生按钮区域，尺寸未变时不重复设置。
    fn layout(&self, controller: &Controller) -> Result<()> {
        unsafe {
            if IsIconic(self.0) != 0 { return Ok(()); }
            let mut rect = Default::default();
            ensure!(GetClientRect(self.0, &mut rect) != 0, UNAVAILABLE);
            let top = (44 * GetDpiForWindow(self.0) / 96) as i32;
            let size = (rect.right, rect.bottom, top);
            if self.1.get() == size { return Ok(()); }
            MoveWindow(GetDlgItem(self.0, 1), 0, 0, rect.right, top, 1);
            controller.0.SetBounds(windows::Win32::Foundation::RECT {
                left: 0, top, right: rect.right, bottom: rect.bottom.max(top),
            })?;
            self.1.set(size);
        }
        Ok(())
    }

    // 定时器保证等待初始化和用户输入时都能响应主界面取消、切页或退出。
    fn pump(&self, tx: &UnboundedSender<Step>, until: Instant, controller: Option<&Controller>) -> Result<bool> {
        ensure!(!tx.is_closed(), "登录已取消");
        ensure!(Instant::now() < until, "登录超时，请重新打开官网或扫码登录");
        unsafe {
            let mut msg = MSG::default();
            ensure!(GetMessageW(&mut msg, null_mut(), 0, 0) > 0, "登录窗口已关闭");
            if msg.hwnd == self.0 {
                match msg.message {
                    CANCEL => bail!("登录已取消，原账号未更改"),
                    CHECK => return Ok(true),
                    WM_TIMER if msg.wParam == 1 => {
                        if let Some(controller) = controller { self.layout(controller)?; }
                        return Ok(false);
                    }
                    _ => (),
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(false)
    }

    // 等待 COM 异步回调时持续泵送消息，最多三十秒，并沿用主界面的取消信号。
    fn wait<T>(&self, tx: &UnboundedSender<Step>, rx: mpsc::Receiver<Option<T>>) -> Result<T> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match rx.try_recv() {
                Ok(Some(value)) => return Ok(value),
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => bail!(UNAVAILABLE),
                Err(mpsc::TryRecvError::Empty) => { self.pump(tx, deadline, None)?; }
            }
        }
    }
}

// 在专用用户数据目录建立环境，再以 InPrivate 选项创建控制器；接口包装值管理 COM 引用。
fn create(frame: &Frame, tx: &UnboundedSender<Step>, dir: &Path) -> Result<Controller> {
    let folder = HSTRING::from(dir.as_os_str());
    let (done, rx) = mpsc::channel();
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, None,
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |status, value| {
                let _ = done.send(status.ok().and(value)); Ok(())
            }))).context(UNAVAILABLE)?;
        let env = frame.wait(tx, rx)?.cast::<ICoreWebView2Environment10>().context(UNAVAILABLE)?;
        let options = env.CreateCoreWebView2ControllerOptions()?;
        options.SetIsInPrivateModeEnabled(true)?;
        let (done, rx) = mpsc::channel();
        env.CreateCoreWebView2ControllerWithOptions(windows::Win32::Foundation::HWND(frame.0), &options,
            &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |status, value| {
                let _ = done.send(status.ok().and(value)); Ok(())
            }))).context(UNAVAILABLE)?;
        Ok(Controller(frame.wait(tx, rx)?))
    }
}

// 再次核实隐私模式，关闭自动填充、宿主桥与开发工具，并拒绝新窗口、权限、下载和外部协议。
fn configure(web: &ICoreWebView2) -> Result<()> {
    unsafe {
        let mut private = Default::default();
        web.cast::<ICoreWebView2_13>()?.Profile()?.IsInPrivateModeEnabled(&mut private)?;
        ensure!(private.as_bool(), UNAVAILABLE);
        let settings = web.Settings()?.cast::<ICoreWebView2Settings4>()?;
        settings.SetIsPasswordAutosaveEnabled(false)?;
        settings.SetIsGeneralAutofillEnabled(false)?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetAreDevToolsEnabled(false)?;
        settings.SetAreHostObjectsAllowed(false)?;
        settings.SetIsWebMessageEnabled(false)?;
        settings.SetAreBrowserAcceleratorKeysEnabled(false)?;
        let mut token = 0;
        web.add_NavigationStarting(&NavigationStartingEventHandler::create(Box::new(|_, event| {
            if let Some(event) = event {
                let mut uri = PWSTR::null();
                // WebView2 返回的字符串由 take_pwstr 转为 Rust 字符串并释放 COM 分配的缓冲区。
                if event.Uri(&mut uri).is_err() || !official(&take_pwstr(uri)) { event.SetCancel(true)?; }
            }
            Ok(())
        })), &mut token)?;
        web.add_NewWindowRequested(&NewWindowRequestedEventHandler::create(Box::new(|_, event| {
            if let Some(event) = event { event.SetHandled(true)?; } Ok(())
        })), &mut token)?;
        web.add_PermissionRequested(&PermissionRequestedEventHandler::create(Box::new(|_, event| {
            if let Some(event) = event { event.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)?; } Ok(())
        })), &mut token)?;
        web.cast::<ICoreWebView2_4>()?.add_DownloadStarting(&DownloadStartingEventHandler::create(Box::new(|_, event| {
            if let Some(event) = event { event.SetCancel(true)?; } Ok(())
        })), &mut token)?;
        web.cast::<ICoreWebView2_18>()?.add_LaunchingExternalUriScheme(&LaunchingExternalUriSchemeEventHandler::create(Box::new(|_, event| {
            if let Some(event) = event { event.SetCancel(true)?; } Ok(())
        })), &mut token)?;
    }
    Ok(())
}

// 仅在用户点击原生按钮后核对本次独立登录。限定官方接口作用域，只取必要字段。
fn confirmed(frame: &Frame, tx: &UnboundedSender<Step>, web: &ICoreWebView2) -> Result<Option<String>> {
    let (done, rx) = mpsc::channel();
    unsafe {
        web.cast::<ICoreWebView2_2>()?.CookieManager()?.GetCookies(w!("https://api.bilibili.com/x/web-interface/nav"),
            &GetCookiesCompletedHandler::create(Box::new(move |status, value| {
                let _ = done.send(status.ok().and(value)); Ok(())
            })))?;
        let list = frame.wait(tx, rx)?;
        let mut count = 0;
        list.Count(&mut count)?;
        let mut fields = Vec::new();
        for i in 0..count {
            let cookie = list.GetValueAtIndex(i)?;
            // 每次成功读取的 PWSTR 都立即交给 take_pwstr 消费，避免丢失原生字符串的所有权。
            let mut ptr = PWSTR::null();
            cookie.Name(&mut ptr)?;
            let name = take_pwstr(ptr);
            if !SESSION_FIELDS.contains(&name.as_str()) { continue; }
            cookie.Domain(&mut ptr)?;
            if !matches!(take_pwstr(ptr).as_str(), ".bilibili.com" | "bilibili.com") { continue; }
            cookie.Value(&mut ptr)?;
            fields.push((name, take_pwstr(ptr)));
        }
        Ok(session_fields(fields.iter().map(|(k, v)| (k.as_str(), v.as_str()))).ok())
    }
}

// 用户点击核对后才提取必要 Cookie；这里只返回候选会话，后续仍须由 nav 核验并由用户保存。
pub(super) fn open(tx: &UnboundedSender<Step>) -> Result<String> {
    // 同一个 WebView2 配置下重叠的 InPrivate 窗口会共享会话。等上一窗口完全关闭。
    static LOGIN: Mutex<()> = Mutex::new(());
    let _exclusive = LOGIN.lock().map_err(|_| anyhow::anyhow!(UNAVAILABLE))?;
    ensure!(!tx.is_closed(), "登录已取消");
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().context(UNAVAILABLE)?; }
    let _apartment = Apartment;
    // 局部变量逆序释放：网页接口、控制器、父窗口依次结束，最后退出 STA 并释放独占锁。
    let frame = Frame::new()?;
    let controller = create(&frame, tx, &crate::store::dir().join("WebLogin"))?;
    let web = unsafe { controller.0.CoreWebView2()? };
    configure(&web).context(UNAVAILABLE)?;
    frame.layout(&controller)?;
    ensure!(!tx.is_closed(), "登录已取消");
    unsafe {
        controller.0.SetIsVisible(true)?;
        web.Navigate(w!("https://passport.bilibili.com/login"))?;
        ShowWindow(frame.0, SW_SHOW);
    }
    let _ = tx.send(Step::Web);
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        if frame.pump(tx, deadline, Some(&controller))? {
            if let Some(session) = confirmed(&frame, tx, &web)? { return Ok(session); }
            unsafe { SetWindowTextW(GetDlgItem(frame.0, 1), w!("尚未登录，请在下方完成登录后再次点击核对账号").0); }
        }
    }
}

#[cfg(test)]
mod tests {
    // 被忽略的集成测试会创建真实 WebView2 隐藏窗口；普通 URL 白名单测试不创建窗口。
    use super::*;

    #[test]
    #[ignore = "需要本机 WebView2 运行时，使用独立目录和隐藏空白窗口"]
    fn private_window_without_login() -> Result<()> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?; }
        let _apartment = Apartment;
        let root = std::env::temp_dir().join(format!("bili-login-test-{}", std::process::id()));
        let (tx, events) = tokio::sync::mpsc::unbounded_channel();
        let frame = Frame::new()?;
        let controller = create(&frame, &tx, &root)?;
        let web = unsafe { controller.0.CoreWebView2()? };
        configure(&web)?;
        frame.layout(&controller)?;
        let until = Instant::now() + Duration::from_secs(5);
        unsafe { SendMessageW(frame.0, WM_COMMAND, 1, GetDlgItem(frame.0, 1) as isize); }
        while !frame.pump(&tx, until, Some(&controller))? {}
        assert!(confirmed(&frame, &tx, &web)?.is_none());
        unsafe { SendMessageW(frame.0, WM_CLOSE, 0, 0); }
        while let Ok(check) = frame.pump(&tx, until, Some(&controller)) { assert!(!check); }
        assert!(Instant::now() < until);
        drop(events);
        assert!(frame.pump(&tx, until, None).is_err());
        Ok(())
    }

    #[test]
    fn only_official_login_navigation() {
        assert!(official("https://passport.bilibili.com/login"));
        assert!(official("https://www.bilibili.com/"));
        for url in ["http://passport.bilibili.com/login", "https://www.bilibili.com.invalid/",
            "https://www.bilibili.com:8443/", "https://invalid@www.bilibili.com/", "file:///index.html"] {
            assert!(!official(url));
        }
    }
}
