//! 独立消息线程持有托盘窗口，不依赖 GPUI 主窗口是否可见。
//!
//! 原生窗口过程处理图标和菜单，将恢复、暂停、退出等业务操作转交界面线程。
//! Explorer 重启后重新安装图标，无法恢复时请求显示主窗口并反馈错误。
use crate::notification::{Notice, Target};
use anyhow::{ensure, Context, Result};
#[path = "toast.rs"]
mod toast;
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::{Arc, Mutex},
    sync::mpsc::{self, Receiver, Sender},
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    System::LibraryLoader::GetModuleHandleW,
    System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE},
    UI::{Shell::*, WindowsAndMessaging::*},
};

const TRAY_MESSAGE: u32 = WM_APP + 83;
const SEND_NOTICE: u32 = WM_APP + 84;
const UPDATE_TIP: u32 = WM_APP + 85;
const DRAIN_BALLOONS: u32 = WM_APP + 86;
const BALLOON_LIFETIME: Duration = Duration::from_secs(300);
const PENDING_BALLOON_LIMIT: usize = 8;
const BALLOON_POLL_MS: u32 = 1000;
// 托盘线程只发布交互或发送结果，由界面决定导航、监控和应用内通知的实际状态变化。
#[derive(Debug)]
pub enum Event {
    Restore,
    Activate(Target),
    NoticeError(String, Option<Notice>),
    NoticeFallback(Notice),
    TestSent(bool),
    Start,
    Pause,
    PauseFor(u64), // 分钟，由界面线程管理恢复时间
    CancelResume,
    Exit,
    Error(String),
}

// 菜单启用状态的值快照；命令执行前与最新状态比对，拒绝过时的监控操作。
#[derive(Clone, Copy, PartialEq, Eq)]
struct Controls {
    running: bool,
    busy: bool,
    scheduled: bool,
}

impl Controls {
    // 用同一份菜单定义生成可用状态和事件。首项编号为 1，0 留给取消选择。
    fn items(self) -> [(&'static str, Option<Event>); 7] {
        let can_pause = self.running && !self.busy;
        let start = if self.scheduled { "立即恢复监控" } else { "开始监控" };
        [
            ("打开窗口", Some(Event::Restore)),
            (start, (!self.running && !self.busy).then_some(Event::Start)),
            ("暂停监控", can_pause.then_some(Event::Pause)),
            ("暂停监控 30 分钟", can_pause.then_some(Event::PauseFor(30))),
            ("暂停监控 60 分钟", can_pause.then_some(Event::PauseFor(60))),
            ("取消自动恢复", (self.scheduled && !self.busy).then_some(Event::CancelResume)),
            ("退出程序", Some(Event::Exit)),
        ]
    }

    fn selection(self, id: i32, current: Self) -> Option<Event> {
        let index = usize::try_from(id).ok()?.checked_sub(1)?;
        let (_, event) = self.items().into_iter().nth(index)?;
        // 菜单打开期间，界面线程仍可能完成暂停或自动恢复。
        event.filter(|e| self == current || matches!(e, Event::Restore | Event::Exit))
    }
}

#[derive(Clone)]
struct Status {
    summary: String,
    controls: Controls,
}

// 仅在读取或替换快照时加锁，调用 Shell 和进入菜单消息循环前必须释放。
type SharedStatus = Arc<Mutex<Status>>;

fn snapshot(status: &SharedStatus) -> Status {
    status.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 由消息线程的 Box 持有，指针写入 GWLP_USERDATA；窗口销毁后才释放。
struct State {
    events: Sender<Event>,
    status: SharedStatus,
    taskbar_message: u32,
    balloon: Cell<Option<(Target, Instant)>>,
    pending_balloons: RefCell<VecDeque<Request>>,
}
// 有界通道拥有通知正文；fallback 保留原始提醒，供发送失败后交回界面选择应用内展示。
struct Request {
    title: String,
    body: String,
    sound: bool,
    duration: String,
    target: Target,
    avatar: Option<std::path::PathBuf>,
    prize_image: Option<std::path::PathBuf>,
    fallback: Option<Notice>,
}
/// 主线程的托盘句柄；析构通过消息请求所属线程销毁窗口并等待消息循环结束。
pub struct Tray {
    hwnd: usize,
    events: Receiver<Event>,
    status: SharedStatus,
    notices: mpsc::SyncSender<Request>,
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}
// 手动复位事件由 OwnedHandle 唯一负责关闭，Arc 让主线程和消息线程共同维持句柄存活。
fn stop_signal() -> Result<Arc<OwnedHandle>> {
    let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
    ensure!(!handle.is_null(), "创建托盘退出事件失败：{}", std::io::Error::last_os_error());
    Ok(Arc::new(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

// 线程独立持有事件句柄。即使主线程等待超时，窗口过程引用的状态仍由消息线程持有。
fn wait_for_tray(thread: JoinHandle<()>, timeout_ms: u32) -> bool {
    if unsafe { WaitForSingleObject(thread.as_raw_handle(), timeout_ms) } != WAIT_OBJECT_0 {
        return false;
    }
    thread.join().is_ok()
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
fn set_tip(value: &mut NOTIFYICONDATAW, summary: &str) {
    crate::notification::copy_text(&mut value.szTip, &format!("B站直播抽奖助手\n{summary}"));
}

unsafe fn install(hwnd: HWND, status: &SharedStatus) -> Result<()> {
    // 先修改已有图标，不存在时再添加；应用资源图标不可用时退回系统默认图标。
    let mut value = data(hwnd);
    value.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    value.uCallbackMessage = TRAY_MESSAGE;
    value.hIcon = LoadIconW(GetModuleHandleW(null()), 1 as *const u16);
    // LoadIconW 返回共享图标，此处借用交给 Shell，无需也不能按自建图标调用 DestroyIcon。
    if value.hIcon.is_null() {
        value.hIcon = LoadIconW(null_mut(), IDI_APPLICATION);
    }
    set_tip(&mut value, &snapshot(status).summary);
    ensure!(
        Shell_NotifyIconW(NIM_MODIFY, &value) != 0 || Shell_NotifyIconW(NIM_ADD, &value) != 0,
        "托盘图标注册失败（{}），请检查 Explorer 是否正在运行",
        std::io::Error::last_os_error()
    );
    Ok(())
}
// 窗口过程只借用 State；业务操作通过事件回界面，通知 COM 调用留在外层消息循环。
unsafe extern "system" fn procedure(hwnd: HWND, message: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
    if !state.is_null() {
        let state = &*state;
        if message == state.taskbar_message && message != 0 {
            state.balloon.set(None);
            if let Err(error) = install(hwnd, &state.status) {
                let _ = state.events.send(Event::Error(format!(
                    "Explorer 重启后恢复托盘失败：{error:#}"
                )));
                let _ = state.events.send(Event::Restore);
            } else {
                PostMessageW(hwnd, DRAIN_BALLOONS, 0, 0);
            }
            return 0;
        }
        if message == UPDATE_TIP {
            let mut value = data(hwnd);
            value.uFlags = NIF_TIP;
            set_tip(&mut value, &snapshot(&state.status).summary);
            Shell_NotifyIconW(NIM_MODIFY, &value);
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
                    PostMessageW(hwnd, DRAIN_BALLOONS, 0, 0);
                }
                NIN_BALLOONHIDE | NIN_BALLOONTIMEOUT => {
                    state.balloon.set(None);
                    PostMessageW(hwnd, DRAIN_BALLOONS, 0, 0);
                }
                WM_RBUTTONUP => {
                    let menu = CreatePopupMenu();
                    if !menu.is_null() {
                        let status = snapshot(&state.status);
                        let summary = status.summary.replace('&', "&&");
                        AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, wide(&summary).as_ptr());
                        for (index, (label, event)) in status.controls.items().into_iter().enumerate() {
                            if index == 0 || matches!(event, Some(Event::Exit)) {
                                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                            }
                            let flags = if event.is_some() { MF_STRING } else { MF_STRING | MF_GRAYED };
                            AppendMenuW(menu, flags, index + 1, wide(label).as_ptr());
                        }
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
                        // 弹出菜单由本次右键操作创建，TrackPopupMenu 返回后立即释放菜单句柄。
                        DestroyMenu(menu);
                        let event = status.controls.selection(selection, snapshot(&state.status).controls);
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
    /// 等待消息线程完成建窗和图标注册。初始化失败时不向界面返回不可用的托盘句柄。
    pub fn new() -> Result<Self> {
        let (events_tx, events) = mpsc::channel();
        let (notices, requests) = mpsc::sync_channel::<Request>(8);
        let status = Arc::new(Mutex::new(Status {
            summary: "正在初始化".into(),
            controls: Controls { running: false, busy: true, scheduled: false },
        }));
        let thread_status = status.clone();
        let stop = stop_signal()?;
        let signal = stop.clone();
        let (ready_tx, ready_rx) = mpsc::channel::<std::result::Result<usize, String>>();
        let thread = std::thread::Builder::new()
            .name("windows-tray".into())
            .spawn(move || unsafe {
                let mut state = Box::new(State {
                    events: events_tx,
                    status: thread_status,
                    balloon: Default::default(),
                    pending_balloons: Default::default(),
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
                if let Err(error) = install(hwnd, &state.status) {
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
                let handle = signal.as_raw_handle();
                loop {
                    let waiting_for_balloon = state.balloon.get().is_some()
                        || !state.pending_balloons.borrow().is_empty();
                    let timeout = if waiting_for_balloon { BALLOON_POLL_MS } else { INFINITE };
                    let result = MsgWaitForMultipleObjectsEx(1, &handle, timeout, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                    if result == WAIT_OBJECT_0 { break; }
                    if result == WAIT_TIMEOUT {
                        drain_balloons(hwnd, &state);
                        continue;
                    }
                    if result != WAIT_OBJECT_0 + 1 {
                        let _ = state.events.send(Event::Error(format!("托盘消息循环失败：{}",std::io::Error::last_os_error())));
                        let _ = state.events.send(Event::Restore);
                        break;
                    }
                    if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 { continue; }
                    if message.message == WM_QUIT { break; }
                    if message.hwnd == hwnd && message.message == DRAIN_BALLOONS {
                        drain_balloons(hwnd, &state);
                        continue;
                    }
                    if message.hwnd == hwnd && message.message == SEND_NOTICE {
                        // 消息只负责唤醒，正文由有界通道持有。一次读完当前积压的请求，
                        // 后续到达的唤醒消息即使没有对应请求也能安全跳过。
                        while let Ok(request) = requests.try_recv() {
                            match toasts.show(&request, &state.events) {
                                Ok(false) => {}
                                Ok(true) => {
                                    if request.target == Target::Settings {
                                        let _ = state.events.send(Event::TestSent(true));
                                    }
                                }
                                Err(error) => {
                                    if !balloon_busy(&state) && !state.pending_balloons.borrow().is_empty() {
                                        drain_balloons(hwnd, &state);
                                    }
                                    if !balloon_busy(&state) && state.pending_balloons.borrow().is_empty() {
                                        match send_balloon(hwnd, &state, &request) {
                                            Ok(()) => {
                                                if request.target == Target::Settings {
                                                    let _ = state.events.send(Event::TestSent(false));
                                                }
                                            }
                                            Err(balloon_error) => {
                                                let message = format!(
                                                    "原生通知不可用（{error:#}），托盘通知也未发送: {balloon_error:#}"
                                                );
                                                let _ = state.events.send(Event::NoticeError(message, request.fallback));
                                            }
                                        }
                                    } else if state.pending_balloons.borrow().len() >= PENDING_BALLOON_LIMIT {
                                        if let Some(notice) = request.fallback {
                                            let _ = state.events.send(Event::NoticeFallback(notice));
                                        } else {
                                            let _ = state.events.send(Event::NoticeError(
                                                format!("原生通知不可用（{error:#}）；兼容托盘通知队列已满，请稍后再试"),
                                                None,
                                            ));
                                        }
                                    } else {
                                        // 旧托盘接口同时只能显示一条气泡。排队等待上一条结束
                                        // 或超时后再发送，保留点击目标与有效期限。
                                        state.pending_balloons.borrow_mut().push_back(request);
                                    }
                                }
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
                status,
                notices,
                stop,
                thread: Some(thread),
            }),
            Err(error) => {
                wait_for_tray(thread, 2000);
                anyhow::bail!(error)
            }
        }
    }
    // 主界面可在需要隐藏窗口前再次确认图标可用，消息窗口已退出时明确拒绝。
    pub fn install(&self) -> Result<()> {
        unsafe {
            ensure!(IsWindow(self.hwnd as HWND) != 0, "托盘消息窗口已退出");
            install(self.hwnd as HWND, &self.status)
        }
    }
    /// 可在每次界面轮询时同步，只有摘要变化时才请求消息线程更新图标提示。
    pub fn set_status(&self, summary: &str, running: bool, busy: bool, scheduled: bool) {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        status.controls = Controls { running, busy, scheduled };
        if status.summary == summary { return; }
        summary.clone_into(&mut status.summary);
        drop(status);
        unsafe { PostMessageW(self.hwnd as HWND, UPDATE_TIP, 0, 0); }
    }
    // 测试通知定位设置页，没有可回退的业务 Notice，由发送结果事件更新界面提示。
    pub fn send_test(&self, config: &crate::model::Config) -> Result<()> {
        self.submit(Request {
            title: "通知测试".into(), body: "点击这条通知，返回助手的系统通知设置。".into(),
            target: Target::Settings, avatar: None, prize_image: None, fallback: None,
            sound: config.notification_sound, duration: config.notification_duration.clone(),
        }).map_err(|(error, _)| error)
    }
    // 将提醒所有权交给消息线程；同步入队失败时把原提醒随错误退回，避免静默丢失。
    pub fn send_event(&self, notice: Notice, avatar: Option<std::path::PathBuf>, prize_image: Option<std::path::PathBuf>, config: &crate::model::Config) -> Result<(), (anyhow::Error, Option<Notice>)> {
        self.submit(Request {
            title: notice.title.clone(), body: notice.body.clone(), target: notice.kind.target(),
            avatar, prize_image, fallback: Some(notice),
            sound: config.notification_sound, duration: config.notification_duration.clone(),
        })
    }
    fn submit(&self, request: Request) -> Result<(), (anyhow::Error, Option<Notice>)> {
        if let Err(error) = self.notices.try_send(request) {
            let request = match error {
                mpsc::TrySendError::Full(r) | mpsc::TrySendError::Disconnected(r) => r,
            };
            return Err((anyhow::anyhow!("托盘通知队列繁忙或已关闭"), request.fallback));
        }
        // 入队后即使唤醒失败，已有的唤醒消息仍可能取走请求，不能同时再弹应用内提醒。
        if unsafe { PostMessageW(self.hwnd as HWND, SEND_NOTICE, 0, 0) } == 0 {
            return Err((anyhow::anyhow!("无法唤醒托盘通知线程"), None));
        }
        Ok(())
    }
    // 非阻塞收集当前事件，由界面轮询驱动业务更新。
    pub fn poll(&self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

// 兼容通知可单独指定气泡图标，不修改应用本身的托盘图标；自建 HICON 由此守卫 DestroyIcon。
struct BalloonIcon(HICON);
impl BalloonIcon {
    fn from_png(bytes: &[u8]) -> Option<Self> {
        let icon = unsafe { CreateIconFromResourceEx(bytes.as_ptr(), bytes.len().try_into().ok()?, 1, 0x30000,
            GetSystemMetrics(SM_CXICON), GetSystemMetrics(SM_CYICON), LR_DEFAULTCOLOR) };
        (!icon.is_null()).then(|| Self(icon))
    }
}
impl Drop for BalloonIcon {
    fn drop(&mut self) { unsafe { DestroyIcon(self.0); } }
}

/// 旧托盘接口没有逐条标识。收到上一条的结束回调或等待满五分钟后，才允许替换点击目标。
fn balloon_busy(state: &State) -> bool {
    state.balloon.get().is_some_and(|(_, sent)| sent.elapsed() < BALLOON_LIFETIME)
}

/// 仅在托盘线程调用。上一条结束后依次发送排队的兼容通知；失败的通知转入应用内回退。
unsafe fn drain_balloons(hwnd: HWND, state: &State) {
    if balloon_busy(state) {
        return;
    }
    if state.balloon.get().is_some() {
        state.balloon.set(None);
    }
    loop {
        let request = state.pending_balloons.borrow_mut().pop_front();
        let Some(request) = request else { break; };
        match send_balloon(hwnd, state, &request) {
            Ok(()) => {
                if request.target == Target::Settings {
                    let _ = state.events.send(Event::TestSent(false));
                }
                return;
            }
            Err(error) => {
                let _ = state.events.send(Event::NoticeError(
                    format!("托盘通知发送失败：{error:#}"),
                    request.fallback,
                ));
            }
        }
    }
}

unsafe fn send_balloon(hwnd: HWND, state: &State, request: &Request) -> Result<()> {
    // 系统抑制显示时可能没有结束回调，避免永久阻塞后续通知。
    ensure!(!balloon_busy(state), "上一条兼容通知仍在显示");
    install(hwnd, &state.status)?;
    let mut value = data(hwnd);
    value.uFlags = NIF_INFO;
    crate::notification::copy_text(&mut value.szInfoTitle, &request.title);
    // 系统将空 szInfo 视为撤回气泡。正文为空时用零宽空格保留只有标题的提醒。
    crate::notification::copy_text(&mut value.szInfo, if request.body.is_empty() { "\u{200b}" } else { &request.body });
    let icon = request.prize_image.as_ref().or(request.avatar.as_ref())
        .and_then(|path| crate::store::read_limited(path, 256 * 1024).ok().flatten())
        .and_then(|png| BalloonIcon::from_png(&png));
    let flags = NIIF_RESPECT_QUIET_TIME | if request.sound { 0 } else { NIIF_NOSOUND };
    value.dwInfoFlags = flags | NIIF_INFO;
    if let Some(icon) = &icon {
        value.hBalloonIcon = icon.0;
        value.dwInfoFlags = flags | NIIF_USER | NIIF_LARGE_ICON;
    }
    state.balloon.set(Some((request.target, Instant::now())));
    if Shell_NotifyIconW(NIM_MODIFY, &value) == 0 {
        // 系统可能拒绝自定义头像。改用默认图标重试，所有尝试都失败才清空点击目标。
        if icon.is_some() {
            value.hBalloonIcon = null_mut();
            value.dwInfoFlags = flags | NIIF_INFO;
            if Shell_NotifyIconW(NIM_MODIFY, &value) != 0 { return Ok(()); }
        }
        state.balloon.set(None);
        anyhow::bail!("Windows 未接受系统通知，请检查系统通知设置");
    }
    Ok(())
}
impl Drop for Tray {
    fn drop(&mut self) {
        // 关闭消息与内核事件双路唤醒；最多等待两秒，超时后由消息线程继续拥有其状态和句柄。
        if let Some(thread) = self.thread.take() {
            if !thread.is_finished() {
                if unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) } == 0 {
                    eprintln!("托盘关闭消息投递失败：{}",std::io::Error::last_os_error());
                }
                if unsafe { SetEvent(self.stop.as_raw_handle()) } == 0 {
                    eprintln!("托盘退出事件设置失败：{}",std::io::Error::last_os_error());
                }
            }
            if !wait_for_tray(thread, 2000) { eprintln!("托盘线程退出超时或异常结束"); }
        }
    }
}

#[test]
fn stop_event_wakes_message_wait_without_window_and_join_is_bounded() {
    let signal=stop_signal().unwrap();
    let worker=signal.clone();
    let thread=std::thread::spawn(move || unsafe {
        let handle=worker.as_raw_handle();
        assert_eq!(MsgWaitForMultipleObjectsEx(1,&handle,3000,0,0),WAIT_OBJECT_0);
    });
    assert_ne!(unsafe { SetEvent(signal.as_raw_handle()) },0);
    assert!(wait_for_tray(thread,2000));
    let (tx,rx)=mpsc::channel::<()>();
    let thread=std::thread::spawn(move || {let _=rx.recv_timeout(std::time::Duration::from_secs(3));});
    assert!(!wait_for_tray(thread,1));
    drop(tx);
}

#[test]
fn balloon_accepts_cached_avatar_png() {
    assert!(BalloonIcon::from_png(&crate::medal_avatar::preview_png(42)).is_some());
}

#[test]
fn tray_monitor_commands_follow_run_and_timer_state() {
    let idle = Controls { running: false, busy: false, scheduled: false };
    let running = Controls { running: true, ..idle };
    let paused = Controls { scheduled: true, ..idle };

    assert!(matches!(idle.selection(2, idle), Some(Event::Start)));
    assert!((3..=6).all(|id| idle.selection(id, idle).is_none()));
    assert!(running.selection(2, running).is_none());
    assert!(matches!(running.selection(3, running), Some(Event::Pause)));
    assert!(matches!(running.selection(4, running), Some(Event::PauseFor(30))));
    assert!(matches!(running.selection(5, running), Some(Event::PauseFor(60))));
    assert!(running.selection(6, running).is_none());
    assert_eq!(paused.items()[1].0, "立即恢复监控");
    assert!(matches!(paused.selection(2, paused), Some(Event::Start)));
    assert!((3..=5).all(|id| paused.selection(id, paused).is_none()));
    assert!(matches!(paused.selection(6, paused), Some(Event::CancelResume)));
}

#[test]
fn tray_ignores_busy_or_stale_monitor_commands_and_cancelled_menus() {
    let running = Controls { running: true, busy: false, scheduled: false };
    let scheduled = Controls { running: false, busy: false, scheduled: true };
    for state in [running, scheduled] {
        let busy = Controls { busy: true, ..state };
        assert!((2..=6).all(|id| busy.selection(id, busy).is_none()));
        assert!((2..=6).all(|id| state.selection(id, busy).is_none()));
        assert!(matches!(state.selection(1, busy), Some(Event::Restore)));
        assert!(matches!(state.selection(7, busy), Some(Event::Exit)));
        for id in [-1, 0, 8] {
            assert!(state.selection(id, state).is_none());
        }
    }
    assert!(scheduled.selection(6, running).is_none());
    assert!(running.selection(4, scheduled).is_none());
}

#[test]
fn tray_tooltip_keeps_app_name_and_bounds_utf16_summary() {
    let mut value = unsafe { data(null_mut()) };
    set_tip(&mut value, &format!("监控中 · {}", "🔔".repeat(128)));
    let end = value.szTip.iter().position(|unit| *unit == 0).unwrap();
    let text = String::from_utf16(&value.szTip[..end]).unwrap();
    assert!(text.starts_with("B站直播抽奖助手\n监控中 · 🔔"));
}
