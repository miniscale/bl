//! 独立消息线程持有托盘窗口，不依赖 GPUI 主窗口是否可见。
//!
//! 原生窗口过程处理图标和菜单，将恢复、暂停、退出等业务操作转交界面线程。
//! Explorer 重启后重新安装图标，无法恢复时请求显示主窗口并反馈错误。
use crate::notification::{Notice, Target, TaskNotification, TaskProgress};
use anyhow::{ensure, Context, Result};
#[path = "toast.rs"]
mod toast;
use std::{
    cell::Cell,
    collections::VecDeque,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::mpsc::{self, Receiver, Sender},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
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
const TASK_PROGRESS: u32 = WM_APP + 87;
// 看门狗是无结束回调气泡的保守撤回点，不是显示时长；真实显示时长由系统辅助功能设置支配。
const BALLOON_WATCHDOG: Duration = Duration::from_secs(30);
const REQUEST_LIMIT: usize = 8;
const REQUEST_DRAIN_BUDGET: usize = 8;
const BALLOON_POLL_MS: u32 = 1000;
// 托盘线程只发布交互或发送结果，由界面决定导航、监控和应用内通知的实际状态变化。
#[derive(Debug)]
pub enum Event {
    Restore,
    Activate(Target),
    NoticeError(String, Option<Notice>),
    NoticeFallback(Notice),
    TaskNotificationError(String),
    TestSent { native: bool, image: bool },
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
        let start = if self.scheduled {
            "立即恢复监控"
        } else {
            "开始监控"
        };
        [
            ("打开窗口", Some(Event::Restore)),
            (start, (!self.running && !self.busy).then_some(Event::Start)),
            ("暂停监控", can_pause.then_some(Event::Pause)),
            ("暂停监控 30 分钟", can_pause.then_some(Event::PauseFor(30))),
            ("暂停监控 60 分钟", can_pause.then_some(Event::PauseFor(60))),
            (
                "取消自动恢复",
                (self.scheduled && !self.busy).then_some(Event::CancelResume),
            ),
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
    requests: Arc<Mutex<VecDeque<Request>>>,
    task_mailbox: Arc<Mutex<TaskMailbox>>,
    task_error_batch: Cell<Option<u64>>,
}

/// 任务通知独立于普通提醒队列的 latest-only 信箱；最多保留一个待处理值。
/// Clear 拥有优先权，避免回前台后旧进度再次弹出。
#[derive(Default)]
struct TaskMailbox {
    pending: Option<TaskNotification>,
}

impl TaskMailbox {
    fn publish(&mut self, notification: TaskNotification) -> bool {
        match (&self.pending, &notification) {
            (Some(TaskNotification::Clear), TaskNotification::Update(_)) => false,
            _ => {
                self.pending = Some(notification);
                true
            }
        }
    }
    fn take(&mut self) -> Option<TaskNotification> {
        self.pending.take()
    }
}

fn report_task_error_once(last: &Cell<Option<u64>>, batch_id: u64) -> bool {
    if last.get() == Some(batch_id) {
        return false;
    }
    last.set(Some(batch_id));
    true
}
// 共享队列是请求唯一所有者：提交失败当场取回，托盘线程取走后界面不再回退，避免双发。
struct Request {
    // 提交时分配，唤醒失败时按 id 取回自己的请求。
    id: u64,
    created: Instant,
    title: String,
    body: String,
    sound: bool,
    duration: String,
    target: Target,
    avatar: Option<std::path::PathBuf>,
    prize_image: Option<std::path::PathBuf>,
    fallback: Option<Notice>,
}
impl Request {
    fn new(
        title: String,
        body: String,
        target: Target,
        avatar: Option<std::path::PathBuf>,
        prize_image: Option<std::path::PathBuf>,
        fallback: Option<Notice>,
        sound: bool,
        duration: String,
    ) -> Self {
        Self {
            id: 0,
            created: Instant::now(),
            title,
            body,
            sound,
            duration,
            target,
            avatar,
            prize_image,
            fallback,
        }
    }
}
// 业务提醒以原始 Notice 的创建时间判断有效期；测试类请求以入队时间兜底。
fn request_expired(request: &Request) -> bool {
    let created = request
        .fallback
        .as_ref()
        .map_or(request.created, |notice| notice.created_at());
    crate::notification::expired(created)
}

// 按 id 取回尚未被托盘线程取走的请求；已被取走返回 None，调用方不再回退以免双发。
fn reclaim_request(queue: &Mutex<VecDeque<Request>>, id: u64) -> Option<Request> {
    let mut queue = queue.lock().unwrap_or_else(|e| e.into_inner());
    let index = queue.iter().position(|request| request.id == id)?;
    queue.remove(index)
}
/// 主线程的托盘句柄；析构通过消息请求所属线程销毁窗口并等待消息循环结束。
pub struct Tray {
    hwnd: usize,
    events: Receiver<Event>,
    status: SharedStatus,
    requests: Arc<Mutex<VecDeque<Request>>>,
    task_mailbox: Arc<Mutex<TaskMailbox>>,
    next_id: AtomicU64,
    stop: Arc<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
    #[cfg(test)]
    test_wake: bool,
}
// 手动复位事件由 OwnedHandle 唯一负责关闭，Arc 让主线程和消息线程共同维持句柄存活。
fn stop_signal() -> Result<Arc<OwnedHandle>> {
    let handle = unsafe { CreateEventW(null(), 1, 0, null()) };
    ensure!(
        !handle.is_null(),
        "创建托盘退出事件失败：{}",
        std::io::Error::last_os_error()
    );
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
                    let event = state
                        .balloon
                        .take()
                        .map_or(Event::Restore, |(target, _)| Event::Activate(target));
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
                        for (index, (label, event)) in
                            status.controls.items().into_iter().enumerate()
                        {
                            if index == 0 || matches!(event, Some(Event::Exit)) {
                                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                            }
                            let flags = if event.is_some() {
                                MF_STRING
                            } else {
                                MF_STRING | MF_GRAYED
                            };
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
                        let event = status
                            .controls
                            .selection(selection, snapshot(&state.status).controls);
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
        let requests = Arc::new(Mutex::new(VecDeque::new()));
        let thread_requests = requests.clone();
        let task_mailbox = Arc::new(Mutex::new(TaskMailbox::default()));
        let thread_task_mailbox = task_mailbox.clone();
        let status = Arc::new(Mutex::new(Status {
            summary: "正在初始化".into(),
            controls: Controls {
                running: false,
                busy: true,
                scheduled: false,
            },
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
                    requests: thread_requests,
                    taskbar_message: RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
                    task_mailbox: thread_task_mailbox,
                    task_error_batch: Cell::new(None),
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
                    // 兼容气泡占用期间每秒轮询，看门狗到期撤回；空闲时等待唤醒或退出信号。
                    let timeout = if state.balloon.get().is_some() {
                        BALLOON_POLL_MS
                    } else {
                        INFINITE
                    };
                    let result = MsgWaitForMultipleObjectsEx(
                        1,
                        &handle,
                        timeout,
                        QS_ALLINPUT,
                        MWMO_INPUTAVAILABLE,
                    );
                    if result == WAIT_OBJECT_0 {
                        let _ = toasts.clear_task_progress();
                        break;
                    }
                    if result == WAIT_TIMEOUT {
                        drain_balloons(hwnd, &state);
                        continue;
                    }
                    if result != WAIT_OBJECT_0 + 1 {
                        let _ = state.events.send(Event::Error(format!(
                            "托盘消息循环失败：{}",
                            std::io::Error::last_os_error()
                        )));
                        let _ = state.events.send(Event::Restore);
                        let _ = toasts.clear_task_progress();
                        break;
                    }
                    if PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) == 0 {
                        continue;
                    }
                    if message.message == WM_QUIT {
                        let _ = toasts.clear_task_progress();
                        break;
                    }
                    if message.hwnd == hwnd && message.message == DRAIN_BALLOONS {
                        drain_balloons(hwnd, &state);
                        continue;
                    }
                    if message.hwnd == hwnd && message.message == SEND_NOTICE {
                        send_requests(&mut toasts, &state, hwnd);
                        continue;
                    }
                    if message.hwnd == hwnd && message.message == TASK_PROGRESS {
                        send_task_notification(&mut toasts, &state, hwnd);
                        continue;
                    }
                    TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                if IsWindow(hwnd) != 0 {
                    DestroyWindow(hwnd);
                }
                let _ = toasts.clear_task_progress();
            })
            .context("启动托盘消息线程失败")?;
        match ready_rx.recv().context("托盘消息线程未返回初始化状态")? {
            Ok(hwnd) => Ok(Self {
                hwnd,
                events,
                status,
                requests,
                task_mailbox,
                next_id: AtomicU64::new(0),
                stop,
                thread: Some(thread),
                #[cfg(test)]
                test_wake: false,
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
        status.controls = Controls {
            running,
            busy,
            scheduled,
        };
        if status.summary == summary {
            return;
        }
        summary.clone_into(&mut status.summary);
        drop(status);
        unsafe {
            PostMessageW(self.hwnd as HWND, UPDATE_TIP, 0, 0);
        }
    }
    /// 投递最新后台任务状态；不进入普通 8 条提醒队列，也不会累计每秒快照。
    pub fn publish_task_progress(&self, progress: TaskProgress) {
        let accepted = self
            .task_mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .publish(TaskNotification::Update(progress));
        if !accepted {
            return;
        }
        #[cfg(test)]
        if self.test_wake {
            return;
        }
        unsafe {
            PostMessageW(self.hwnd as HWND, TASK_PROGRESS, 0, 0);
        }
    }
    /// 清理任务 tag/group，Clear 在信箱内优先于尚未消费的进度更新。
    pub fn clear_task_progress(&self) {
        self.task_mailbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .publish(TaskNotification::Clear);
        #[cfg(test)]
        if self.test_wake {
            return;
        }
        unsafe {
            PostMessageW(self.hwnd as HWND, TASK_PROGRESS, 0, 0);
        }
    }
    // 测试通知定位设置页，没有可回退的业务 Notice，由发送结果事件更新界面提示。
    // image 为 Some 时发送带图测试通知，用于验证 hero 图片在系统横幅中的显示效果。
    pub fn send_test(
        &self,
        config: &crate::model::Config,
        image: Option<std::path::PathBuf>,
    ) -> Result<()> {
        let (title, body) = if image.is_some() {
            (
                "图片通知测试",
                "这条测试通知携带了图片，点击返回助手的系统通知设置。",
            )
        } else {
            ("通知测试", "点击这条通知，返回助手的系统通知设置。")
        };
        self.submit(Request::new(
            title.into(),
            body.into(),
            Target::Settings,
            None,
            image,
            None,
            config.notification_sound,
            config.notification_duration.clone(),
        ))
        .map_err(|(error, _)| error)
    }
    // 将提醒所有权交给消息线程；同步入队失败时把原提醒随错误退回，避免静默丢失。
    pub fn send_event(
        &self,
        notice: Notice,
        avatar: Option<std::path::PathBuf>,
        prize_image: Option<std::path::PathBuf>,
        config: &crate::model::Config,
    ) -> Result<(), (anyhow::Error, Option<Notice>)> {
        self.submit(Request::new(
            notice.title.clone(),
            notice.body.clone(),
            notice.kind.target(),
            avatar,
            prize_image,
            Some(notice),
            config.notification_sound,
            config.notification_duration.clone(),
        ))
    }
    fn submit(&self, request: Request) -> Result<(), (anyhow::Error, Option<Notice>)> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let request = Request { id, ..request };
        {
            let mut queue = self.requests.lock().unwrap_or_else(|e| e.into_inner());
            if queue.len() >= REQUEST_LIMIT {
                return Err((anyhow::anyhow!("托盘通知队列繁忙"), request.fallback));
            }
            queue.push_back(request);
        }
        #[cfg(test)]
        let woke = if self.test_wake {
            true
        } else {
            let sent = unsafe { PostMessageW(self.hwnd as HWND, SEND_NOTICE, 0, 0) };
            sent != 0
        };
        #[cfg(not(test))]
        let woke = {
            let sent = unsafe { PostMessageW(self.hwnd as HWND, SEND_NOTICE, 0, 0) };
            sent != 0
        };
        // 入队成功但唤醒失败：按 id 取回自己的请求，所有权唯一回到界面线程，回退应用内
        // 恰好一次；请求已被托盘线程取走时不再回退，避免系统与应用内同时出现。
        if !woke {
            let reclaimed = reclaim_request(&self.requests, id);
            return Err((
                anyhow::anyhow!("无法唤醒托盘通知线程"),
                reclaimed.and_then(|request| request.fallback),
            ));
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
        let icon = unsafe {
            CreateIconFromResourceEx(
                bytes.as_ptr(),
                bytes.len().try_into().ok()?,
                1,
                0x30000,
                GetSystemMetrics(SM_CXICON),
                GetSystemMetrics(SM_CYICON),
                LR_DEFAULTCOLOR,
            )
        };
        (!icon.is_null()).then(|| Self(icon))
    }
}
impl Drop for BalloonIcon {
    fn drop(&mut self) {
        unsafe {
            DestroyIcon(self.0);
        }
    }
}

/// 旧托盘接口没有逐条标识。占用期间新请求不排队，立即回退应用内；无结束回调的
/// 气泡由看门狗在保守时限后显式撤回，不再依赖固定 300 秒阻塞后续通知。
fn balloon_busy(state: &State) -> bool {
    state.balloon.get().is_some()
}

/// 气泡占用状态下的下一步：空闲、未到看门狗时限继续等待，或到期先撤回再轮换。
enum BalloonStep {
    Idle,
    Keep,
    Withdraw,
}
fn balloon_step(state: &State) -> BalloonStep {
    match state.balloon.get() {
        None => BalloonStep::Idle,
        Some((_, sent)) if sent.elapsed() < BALLOON_WATCHDOG => BalloonStep::Keep,
        Some(_) => BalloonStep::Withdraw,
    }
}

/// 仅在托盘线程调用。看门狗到期先显式撤回旧气泡，成功才释放点击目标；
/// 撤回失败保持旧目标，后续请求继续回退应用内，绝不让旧气泡的迟到点击路由到新条目。
unsafe fn drain_balloons(hwnd: HWND, state: &State) {
    if !matches!(balloon_step(state), BalloonStep::Withdraw) {
        return;
    }
    if withdraw_balloon(hwnd) {
        state.balloon.set(None);
    }
}

/// 用空标题与空正文显式撤回气泡（NOTIFYICONDATAW 官方语义），不显示空通知。
unsafe fn withdraw_balloon(hwnd: HWND) -> bool {
    let mut value = data(hwnd);
    value.uFlags = NIF_INFO;
    Shell_NotifyIconW(NIM_MODIFY, &value) != 0
}

/// 仅在托盘线程调用：一次最多处理固定数量的请求，余量自唤醒，避免连续大量派发时
/// 饿死窗口消息与退出信号。Toast 失败时兼容气泡占用中不排队，立即回退应用内。
unsafe fn send_requests(toasts: &mut toast::Toasts, state: &State, hwnd: HWND) {
    for _ in 0..REQUEST_DRAIN_BUDGET {
        let Some(request) = state
            .requests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
        else {
            break;
        };
        // 出队时复用业务提醒的有效期限，滞留的旧请求不再作为新通知发送。
        if request_expired(&request) {
            let _ = state.events.send(Event::NoticeError(
                "通知已过期，未再发送".into(),
                request.fallback,
            ));
            continue;
        }
        match toasts.show(&request, &state.events) {
            Ok(false) => {}
            Ok(true) => {
                if request.target == Target::Settings {
                    let _ = state.events.send(Event::TestSent {
                        native: true,
                        image: request.prize_image.is_some(),
                    });
                }
            }
            Err(error) => {
                // 先按看门狗撤回到期的旧气泡，再决定兼容通道。
                drain_balloons(hwnd, state);
                if balloon_busy(state) {
                    // 兼容气泡占用中不排队：立即交回界面回退应用内，保留原提醒目标。
                    match request.fallback {
                        Some(notice) => {
                            let _ = state.events.send(Event::NoticeFallback(notice));
                        }
                        None => {
                            let _ = state.events.send(Event::NoticeError(
                                format!("原生通知不可用（{error:#}）"),
                                None,
                            ));
                        }
                    }
                } else {
                    match send_balloon(hwnd, state, &request) {
                        Ok(()) => {
                            if request.target == Target::Settings {
                                let _ = state.events.send(Event::TestSent {
                                    native: false,
                                    image: request.prize_image.is_some(),
                                });
                            }
                        }
                        Err(balloon_error) => {
                            let _ = state.events.send(Event::NoticeError(
                                format!("原生通知不可用（{error:#}），托盘通知也未发送: {balloon_error:#}"),
                                request.fallback,
                            ));
                        }
                    }
                }
            }
        }
    }
    // 预算耗尽仍有积压时自唤醒一次；队列已空时这条消息安全跳过。
    if !state
        .requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_empty()
    {
        PostMessageW(hwnd, SEND_NOTICE, 0, 0);
    }
}

/// 仅托盘线程消费任务信箱，WinRT 对象不会跨线程；错误按批次限报一次。
unsafe fn send_task_notification(toasts: &mut toast::Toasts, state: &State, hwnd: HWND) {
    let Some(notification) = state
        .task_mailbox
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
    else {
        return;
    };
    match notification {
        TaskNotification::Update(progress) => {
            if let Err(error) = toasts.update_task_progress(&progress, &state.events) {
                if report_task_error_once(&state.task_error_batch, progress.batch_id) {
                    let _ = state.events.send(Event::TaskNotificationError(format!(
                        "后台任务通知更新失败（批次 {}）：{error:#}",
                        progress.batch_id
                    )));
                }
            }
        }
        TaskNotification::Clear => {
            if let Err(error) = toasts.clear_task_progress() {
                let _ = state.events.send(Event::TaskNotificationError(format!(
                    "清理后台任务通知失败：{error:#}"
                )));
            }
        }
    }
    if state
        .task_mailbox
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pending
        .is_some()
    {
        PostMessageW(hwnd, TASK_PROGRESS, 0, 0);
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
    crate::notification::copy_text(
        &mut value.szInfo,
        if request.body.is_empty() {
            "\u{200b}"
        } else {
            &request.body
        },
    );
    let icon = request
        .prize_image
        .as_ref()
        .or(request.avatar.as_ref())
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
            if Shell_NotifyIconW(NIM_MODIFY, &value) != 0 {
                return Ok(());
            }
        }
        state.balloon.set(None);
        anyhow::bail!("Windows 未接受系统通知，请检查系统通知设置");
    }
    Ok(())
}
impl Drop for Tray {
    fn drop(&mut self) {
        // 主线程退出前先投递 Clear；消息线程在释放 WinRT/COM 对象前消费并撤回任务通知。
        self.clear_task_progress();
        // 关闭消息与内核事件双路唤醒；最多等待两秒，超时后由消息线程继续拥有其状态和句柄。
        if let Some(thread) = self.thread.take() {
            if !thread.is_finished() {
                if unsafe { PostMessageW(self.hwnd as HWND, WM_CLOSE, 0, 0) } == 0 {
                    eprintln!("托盘关闭消息投递失败：{}", std::io::Error::last_os_error());
                }
                if unsafe { SetEvent(self.stop.as_raw_handle()) } == 0 {
                    eprintln!("托盘退出事件设置失败：{}", std::io::Error::last_os_error());
                }
            }
            if !wait_for_tray(thread, 2000) {
                eprintln!("托盘线程退出超时或异常结束");
            }
        }
    }
}

#[cfg(test)]
impl Tray {
    // 测试专用：无消息线程的托盘，唤醒恒定成功，请求留在共享队列供断言消费。
    pub(crate) fn detached() -> Self {
        let (_events_tx, events) = mpsc::channel();
        Self {
            hwnd: 0,
            events,
            status: Arc::new(Mutex::new(Status {
                summary: String::new(),
                controls: Controls {
                    running: false,
                    busy: false,
                    scheduled: false,
                },
            })),
            requests: Arc::new(Mutex::new(VecDeque::new())),
            task_mailbox: Arc::new(Mutex::new(TaskMailbox::default())),
            next_id: AtomicU64::new(0),
            stop: stop_signal().expect("测试托盘需要退出事件"),
            thread: None,
            test_wake: true,
        }
    }

    // 取走当前排队的请求目标，模拟托盘线程消费。
    pub(crate) fn take_requests(&self) -> Vec<Target> {
        let mut queue = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        queue.drain(..).map(|request| request.target).collect()
    }
    // 取走排队请求的标题与图片字段，用于核对文字/图片测试通知的载荷。
    pub(crate) fn take_request_summaries(&self) -> Vec<(String, Option<std::path::PathBuf>)> {
        let mut queue = self.requests.lock().unwrap_or_else(|e| e.into_inner());
        queue
            .drain(..)
            .map(|request| (request.title, request.prize_image))
            .collect()
    }
}

#[test]
fn stop_event_wakes_message_wait_without_window_and_join_is_bounded() {
    let signal = stop_signal().unwrap();
    let worker = signal.clone();
    let thread = std::thread::spawn(move || unsafe {
        let handle = worker.as_raw_handle();
        assert_eq!(
            MsgWaitForMultipleObjectsEx(1, &handle, 3000, 0, 0),
            WAIT_OBJECT_0
        );
    });
    assert_ne!(unsafe { SetEvent(signal.as_raw_handle()) }, 0);
    assert!(wait_for_tray(thread, 2000));
    let (tx, rx) = mpsc::channel::<()>();
    let thread = std::thread::spawn(move || {
        let _ = rx.recv_timeout(std::time::Duration::from_secs(3));
    });
    assert!(!wait_for_tray(thread, 1));
    drop(tx);
}

#[test]
fn balloon_accepts_cached_avatar_png() {
    assert!(BalloonIcon::from_png(&crate::medal_avatar::preview_png(42)).is_some());
}

#[test]
fn tray_monitor_commands_follow_run_and_timer_state() {
    let idle = Controls {
        running: false,
        busy: false,
        scheduled: false,
    };
    let running = Controls {
        running: true,
        ..idle
    };
    let paused = Controls {
        scheduled: true,
        ..idle
    };

    assert!(matches!(idle.selection(2, idle), Some(Event::Start)));
    assert!((3..=6).all(|id| idle.selection(id, idle).is_none()));
    assert!(running.selection(2, running).is_none());
    assert!(matches!(running.selection(3, running), Some(Event::Pause)));
    assert!(matches!(
        running.selection(4, running),
        Some(Event::PauseFor(30))
    ));
    assert!(matches!(
        running.selection(5, running),
        Some(Event::PauseFor(60))
    ));
    assert!(running.selection(6, running).is_none());
    assert_eq!(paused.items()[1].0, "立即恢复监控");
    assert!(matches!(paused.selection(2, paused), Some(Event::Start)));
    assert!((3..=5).all(|id| paused.selection(id, paused).is_none()));
    assert!(matches!(
        paused.selection(6, paused),
        Some(Event::CancelResume)
    ));
}

#[test]
fn tray_ignores_busy_or_stale_monitor_commands_and_cancelled_menus() {
    let running = Controls {
        running: true,
        busy: false,
        scheduled: false,
    };
    let scheduled = Controls {
        running: false,
        busy: false,
        scheduled: true,
    };
    for state in [running, scheduled] {
        let busy = Controls {
            busy: true,
            ..state
        };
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

#[test]
fn balloon_watchdog_keeps_fresh_bubble_and_withdraws_stale_one() {
    let (events, _receiver) = mpsc::channel();
    let state = State {
        events,
        status: Arc::new(Mutex::new(Status {
            summary: String::new(),
            controls: Controls {
                running: false,
                busy: false,
                scheduled: false,
            },
        })),
        taskbar_message: 0,
        balloon: Cell::new(None),
        requests: Arc::default(),
        task_mailbox: Arc::new(Mutex::new(TaskMailbox::default())),
        task_error_batch: Cell::new(None),
    };
    assert!(matches!(balloon_step(&state), BalloonStep::Idle));
    state.balloon.set(Some((Target::Room(1), Instant::now())));
    assert!(matches!(balloon_step(&state), BalloonStep::Keep));
    assert!(
        balloon_busy(&state),
        "占用中的气泡期间新请求不排队，直接回退应用内"
    );
    state
        .balloon
        .set(Some((Target::Room(1), Instant::now() - BALLOON_WATCHDOG)));
    assert!(
        matches!(balloon_step(&state), BalloonStep::Withdraw),
        "无结束回调的气泡到期必须先显式撤回，才允许轮换"
    );
}

#[test]
fn wake_failure_reclaims_the_request_exactly_once() {
    let queue: Arc<Mutex<VecDeque<Request>>> = Arc::default();
    let notice = crate::notification::test_notice(
        crate::notification::Kind::LoginExpired,
        "登录过期",
        Duration::ZERO,
    );
    let mut request = Request::new(
        "登录过期".into(),
        "重新登录".into(),
        Target::Account,
        None,
        None,
        Some(notice),
        true,
        "short".into(),
    );
    request.id = 42;
    queue.lock().unwrap().push_back(request);
    let reclaimed = reclaim_request(&queue, 42).expect("唤醒失败应取回自己的请求");
    assert!(
        reclaimed.fallback.is_some(),
        "取回的请求必须携带原提醒供应用内回退"
    );
    assert!(queue.lock().unwrap().is_empty());
    // 已被托盘线程取走的请求取不回来：界面不再回退，避免系统与应用内同时出现。
    assert!(reclaim_request(&queue, 42).is_none());
}

#[test]
fn detached_tray_submits_in_order_and_rejects_overflow_with_original_notice() {
    let tray = Tray::detached();
    let config = crate::model::Config::default();
    let first = crate::notification::test_notice(
        crate::notification::Kind::LoginExpired,
        "过期",
        Duration::ZERO,
    );
    tray.send_event(first, None, None, &config)
        .expect("空队列入队应成功");
    let mut overflow = None;
    for index in 1..=REQUEST_LIMIT {
        let notice = crate::notification::test_notice(
            crate::notification::Kind::LoginExpired,
            "过期",
            Duration::ZERO,
        );
        match tray.send_event(notice, None, None, &config) {
            Ok(()) if index < REQUEST_LIMIT => {}
            Ok(()) => panic!("第 {index} 条入队后队列应已达到上限"),
            Err((_, fallback)) => {
                overflow = fallback;
                break;
            }
        }
    }
    assert!(
        overflow.is_some(),
        "队列繁忙时业务提醒必须原样退回，由界面回退应用内"
    );
    let targets = tray.take_requests();
    assert_eq!(targets.len(), REQUEST_LIMIT);
    assert!(targets.iter().all(|target| *target == Target::Account));
}

#[test]
fn send_test_distinguishes_plain_and_image_requests() {
    let tray = Tray::detached();
    let config = crate::model::Config::default();
    tray.send_test(&config, None).expect("文字测试通知应入队");
    let image = std::path::PathBuf::from(r"C:\test\hero.png");
    tray.send_test(&config, Some(image.clone()))
        .expect("图片测试通知应入队");
    let sent = tray.take_request_summaries();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].0, "通知测试");
    assert!(sent[0].1.is_none());
    assert_eq!(sent[1].0, "图片通知测试");
    assert_eq!(sent[1].1.as_deref(), Some(image.as_path()));
}

#[test]
fn stale_requests_expire_against_the_original_notice_age() {
    let fresh = Request::new(
        "新".into(),
        String::new(),
        Target::Account,
        None,
        None,
        Some(crate::notification::test_notice(
            crate::notification::Kind::LoginExpired,
            "过期",
            Duration::ZERO,
        )),
        true,
        "short".into(),
    );
    assert!(!request_expired(&fresh));
    let stale = Request::new(
        "旧".into(),
        String::new(),
        Target::Account,
        None,
        None,
        Some(crate::notification::test_notice(
            crate::notification::Kind::LoginExpired,
            "过期",
            Duration::from_secs(301),
        )),
        true,
        "short".into(),
    );
    assert!(
        request_expired(&stale),
        "滞留超过有效期的请求不得再作为新通知发送"
    );
    // 没有业务回退的测试类请求以入队时间兜底。
    let mut test_only = Request::new(
        "测试".into(),
        String::new(),
        Target::Settings,
        None,
        None,
        None,
        true,
        "short".into(),
    );
    assert!(!request_expired(&test_only));
    test_only.created = Instant::now() - Duration::from_secs(301);
    assert!(request_expired(&test_only));
}

#[test]
fn task_mailbox_keeps_latest_only_and_clear_has_priority() {
    use crate::notification::{TaskKind, TaskPhase, TaskProgress};
    let progress = |batch_id, done| TaskProgress {
        batch_id,
        kind: TaskKind::Like,
        phase: TaskPhase::Running,
        done,
        total: Some(10),
        partial_plan: None,
        title: "批量点赞".into(),
        status: format!("已处理 {done} 位"),
    };
    let mut mailbox = TaskMailbox::default();
    assert!(mailbox.publish(TaskNotification::Update(progress(1, 0))));
    assert!(mailbox.publish(TaskNotification::Update(progress(1, 1))));
    assert_eq!(
        mailbox.pending,
        Some(TaskNotification::Update(progress(1, 1)))
    );
    assert!(mailbox.publish(TaskNotification::Clear));
    assert!(!mailbox.publish(TaskNotification::Update(progress(1, 2))));
    assert_eq!(mailbox.take(), Some(TaskNotification::Clear));
    assert!(mailbox.take().is_none());
    assert!(mailbox.publish(TaskNotification::Update(progress(2, 0))));
    assert_eq!(
        mailbox.pending,
        Some(TaskNotification::Update(progress(2, 0)))
    );
}

#[test]
fn task_mailbox_is_bounded_and_isolated_from_ordinary_requests() {
    use crate::notification::{TaskKind, TaskPhase, TaskProgress};
    let tray = Tray::detached();
    let config = crate::model::Config::default();
    for done in 0..1000 {
        tray.publish_task_progress(TaskProgress {
            batch_id: 7,
            kind: TaskKind::Danmaku,
            phase: TaskPhase::Running,
            done,
            total: Some(1000),
            partial_plan: None,
            title: "发送任务弹幕".into(),
            status: format!("已处理 {done} 位主播"),
        });
    }
    assert_eq!(
        tray.task_mailbox
            .lock()
            .unwrap()
            .pending
            .as_ref()
            .map(|p| match p {
                TaskNotification::Update(progress) => progress.done,
                TaskNotification::Clear => u64::MAX,
            }),
        Some(999)
    );
    let notice = crate::notification::test_notice(
        crate::notification::Kind::LoginExpired,
        "登录过期",
        Duration::ZERO,
    );
    for _ in 0..REQUEST_LIMIT {
        tray.send_event(notice.clone(), None, None, &config)
            .expect("任务通知不能占用普通提醒队列");
    }
    assert_eq!(tray.take_requests().len(), REQUEST_LIMIT);
    tray.clear_task_progress();
    assert_eq!(
        tray.task_mailbox.lock().unwrap().pending,
        Some(TaskNotification::Clear)
    );
}

#[test]
fn task_notification_error_is_reported_at_most_once_per_batch() {
    let last = Cell::new(None);
    assert!(report_task_error_once(&last, 3));
    assert!(!report_task_error_once(&last, 3));
    assert!(report_task_error_once(&last, 4));
    assert!(report_task_error_once(&last, 3));
}
