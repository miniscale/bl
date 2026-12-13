//! 独立消息线程持有托盘窗口，不依赖 GPUI 主窗口是否可见。
//!
//! 原生窗口过程只转发恢复、暂停、退出等事件，业务操作仍由界面线程处理。
//! Explorer 重启后重新安装图标，无法恢复时请求显示主窗口并反馈错误。
use crate::notification::Target;
use anyhow::{ensure, Context, Result};
#[path = "toast.rs"]
mod toast;
use std::{
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver, Sender},
    thread::JoinHandle,
};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Shell::*, WindowsAndMessaging::*},
};

const TRAY_MESSAGE: u32 = WM_APP + 83;
const SEND_NOTICE: u32 = WM_APP + 84;
#[derive(Debug)]
pub enum Event {
    Restore,
    Activate(Target),
    NoticeError(String),
    TestSent(bool),
    Pause,
    Exit,
    Error(String),
}
/// 由消息线程的 Box 持有，指针写入 GWLP_USERDATA；窗口销毁后才释放。
struct State {
    events: Sender<Event>,
    taskbar_message: u32,
    balloon: std::cell::Cell<Option<(Target, std::time::Instant)>>,
}
struct Request {
    title: String,
    body: String,
    sound: bool,
    duration: String,
    target: Target,
}
/// 主线程的托盘句柄；析构通过消息请求所属线程销毁窗口并等待消息循环结束。
pub struct Tray {
    hwnd: usize,
    events: Receiver<Event>,
    notices: mpsc::SyncSender<Request>,
    thread: Option<JoinHandle<()>>,
}
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}
unsafe fn data(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut value: NOTIFYICONDATAW = std::mem::zeroed();
    value.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    value.hWnd = hwnd;
    value.uID = 1;
    value
}
unsafe fn install(hwnd: HWND) -> Result<()> {
    // 先修改已有图标，不存在时再添加；应用资源图标不可用时退回系统默认图标。
    let mut value = data(hwnd);
    value.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    value.uCallbackMessage = TRAY_MESSAGE;
    value.hIcon = LoadIconW(GetModuleHandleW(null()), 1 as *const u16);
    if value.hIcon.is_null() {
        value.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
    }
    crate::notification::copy_text(&mut value.szTip, "B站直播抽奖助手");
    ensure!(
        Shell_NotifyIconW(NIM_MODIFY, &value) != 0 || Shell_NotifyIconW(NIM_ADD, &value) != 0,
        "托盘图标注册失败（{}），请检查 Explorer 是否正在运行",
        std::io::Error::last_os_error()
    );
    Ok(())
}
unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
    if !state.is_null() {
        let state = &*state;
        if message == state.taskbar_message && message != 0 {
            state.balloon.set(None);
            if let Err(error) = install(hwnd) {
                let _ = state.events.send(Event::Error(format!(
                    "Explorer 重启后恢复托盘失败：{error:#}"
                )));
                let _ = state.events.send(Event::Restore);
            }
            return 0;
        }
        if message == TRAY_MESSAGE {
            match l as u32 {
                WM_LBUTTONUP => {
                    let _ = state.events.send(Event::Restore);
                }
                NIN_BALLOONUSERCLICK => {
                    let event = state.balloon.take().map_or(Event::Restore, |(target, _)| Event::Activate(target));
                    let _ = state.events.send(event);
                }
                NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => state.balloon.set(None),
                WM_RBUTTONUP => {
                    let menu = CreatePopupMenu();
                    if !menu.is_null() {
                        AppendMenuW(menu, MF_STRING, 1, wide("打开窗口").as_ptr());
                        AppendMenuW(menu, MF_STRING, 2, wide("暂停监控").as_ptr());
                        AppendMenuW(menu, MF_STRING, 3, wide("退出程序").as_ptr());
                        let mut point: POINT = std::mem::zeroed();
                        GetCursorPos(&mut point);
                        SetForegroundWindow(hwnd);
                        let selection = TrackPopupMenu(
                            menu,
                            TPM_RETURNCMD | TPM_RIGHTBUTTON,
                            point.x,
                            point.y,
                            0,
                            hwnd,
                            null(),
                        );
                        DestroyMenu(menu);
                        let event = match selection {
                            1 => Some(Event::Restore),
                            2 => Some(Event::Pause),
                            3 => Some(Event::Exit),
                            _ => None,
                        };
                        if let Some(event) = event {
                            let _ = state.events.send(event);
                        }
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                }
                _ => {}
            }
            return 0;
        }
    }
    match message {
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            Shell_NotifyIconW(NIM_DELETE, &data(hwnd));
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, w, l),
    }
}
impl Tray {
    pub fn new() -> Result<Self> {
        let (events_tx, events) = mpsc::channel();
        let (notices, requests) = mpsc::sync_channel::<Request>(8);
        let (ready_tx, ready_rx) = mpsc::channel::<std::result::Result<usize, String>>();
        let thread = std::thread::Builder::new()
            .name("windows-tray".into())
            .spawn(move || unsafe {
                let mut state = Box::new(State {
                    events: events_tx,
                    balloon: Default::default(),
                    taskbar_message: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
                });
                let class = wide("BiliLotteryGpuiTrayOwner");
                let instance = GetModuleHandleW(null());
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    hInstance: instance,
                    lpszClassName: class.as_ptr(),
                    ..std::mem::zeroed()
                };
                if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    let _ = ready_tx.send(Err(format!(
                        "托盘窗口类注册失败：{}",
                        std::io::Error::last_os_error()
                    )));
                    return;
                }
                // 隐藏的顶层窗口可以收到 TaskbarCreated 广播，纯消息窗口 HWND_MESSAGE 收不到。
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    wide("Bili Lottery Tray").as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                );
                if hwnd.is_null() {
                    let _ = ready_tx.send(Err(format!(
                        "创建托盘消息窗口失败：{}",
                        std::io::Error::last_os_error()
                    )));
                    return;
                }
                // state 在本线程消息循环期间地址稳定，窗口过程借用它，不获取所有权。
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&mut *state as *mut State) as isize);
                if let Err(error) = install(hwnd) {
                    DestroyWindow(hwnd);
                    let _ = ready_tx.send(Err(format!("{error:#}")));
                    return;
                }
                if ready_tx.send(Ok(hwnd as usize)).is_err() {
                    DestroyWindow(hwnd);
                    return;
                }
                // 在托盘消息循环外层调用 COM，避免跨进程调用重入 GPUI 或窗口过程。
                let mut toasts = toast::Toasts::default();
                let mut message: MSG = std::mem::zeroed();
                loop {
                    let result = GetMessageW(&mut message, null_mut(), 0, 0);
                    if result <= 0 {
                        if result == -1 {
                            let _ = state.events.send(Event::Error(format!(
                                "托盘消息循环失败：{}",
                                std::io::Error::last_os_error()
                            )));
                            let _ = state.events.send(Event::Restore);
                        }
                        break;
                    }
                    if message.hwnd == hwnd && message.message == SEND_NOTICE {
                        while let Ok(request) = requests.try_recv() {
                            let result = match toasts.show(&request, &state.events) {
                                Ok(false) => continue,
                                Ok(true) => Ok(true),
                                Err(error) => send_balloon(hwnd, &state, &request)
                                    .with_context(|| format!("原生通知不可用（{error:#}），托盘通知也未发送"))
                                    .map(|_| false),
                            };
                            match result {
                                Err(e) => { let _ = state.events.send(Event::NoticeError(format!("{e:#}"))); }
                                Ok(native) if request.target == Target::Settings => { let _ = state.events.send(Event::TestSent(native)); }
                                _ => {}
                            }
                        }
                        continue;
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                if IsWindow(hwnd) != 0 {
                    DestroyWindow(hwnd);
                }
            })
            .context("启动托盘消息线程失败")?;
        match ready_rx.recv().context("托盘消息线程未返回初始化状态")? {
            Ok(hwnd) => Ok(Self {
                hwnd,
                events,
                notices,
                thread: Some(thread),
            }),
            Err(error) => {
                let _ = thread.join();
                anyhow::bail!(error)
            }
        }
    }
    pub fn install(&self) -> Result<()> {
        unsafe {
            ensure!(IsWindow(self.hwnd as HWND) != 0, "托盘消息窗口已退出");
            install(self.hwnd as HWND)
        }
    }
    pub fn send_notice(&self, title: &str, body: &str, target: Target, config: &crate::model::Config) -> Result<()> {
        self.notices.try_send(Request {
            title: title.into(), body: body.into(), target,
            sound: config.notification_sound, duration: config.notification_duration.clone(),
        }).map_err(|_| anyhow::anyhow!("托盘通知队列繁忙或已关闭"))?;
        ensure!(unsafe { PostMessageW(self.hwnd as HWND, SEND_NOTICE, 0, 0) } != 0, "无法唤醒托盘通知线程");
        Ok(())
    }
    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

/// 旧托盘接口没有逐条的消息标识。只在上条结束后关联新目标，避免后来的消息覆盖点击目标。
unsafe fn send_balloon(hwnd: HWND, state: &State, request: &Request) -> Result<()> {
    // 系统抑制显示时可能没有结束回调，避免永久阻塞后续通知。
    if let Some((_, sent)) = state.balloon.get() {
        ensure!(sent.elapsed() >= std::time::Duration::from_secs(300), "上一条兼容通知仍在显示");
    }
    install(hwnd)?;
    let mut value = data(hwnd);
    value.uFlags = NIF_INFO;
    crate::notification::copy_text(&mut value.szInfoTitle, &request.title);
    crate::notification::copy_text(&mut value.szInfo, &request.body);
    value.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME | if request.sound { 0 } else { NIIF_NOSOUND };
    state.balloon.set(Some((request.target, std::time::Instant::now())));
    if Shell_NotifyIconW(NIM_MODIFY, &value) == 0 {
        state.balloon.set(None);
        anyhow::bail!("Windows 未接受系统通知，请检查系统通知设置");
    }
    Ok(())
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0);
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
