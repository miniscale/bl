//! 未打包桌面应用的 Windows 原生横幅。点击统一交回界面线程处理，直播间也遵循播放器设置。
use super::{Event, Notice, Request, Sender};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::{
    core::{h, IInspectable, Interface, PCWSTR},
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    Win32::{
        Storage::EnhancedStorage::PKEY_AppUserModel_ID,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::{
            Shell::PropertiesSystem::IPropertyStore,
            Shell::{IShellLinkW, ShellLink},
        },
    },
    UI::Notifications::{
        NotificationData, NotificationSetting, NotificationUpdateResult, ToastFailedEventArgs,
        ToastNotification, ToastNotificationManager, ToastNotifier,
    },
};

const APP_ID: &str = "BiliLotteryRust.Desktop";
const SHORTCUT_NAME: &str = "B站直播抽奖助手.lnk";
const NOTIFICATION_ICON: &[u8] = include_bytes!("../notification-icon.png");
const TASK_GROUP: &str = "bili-lottery-task";
// WinRT 字符预算可控，具体横幅布局仍由 Windows 决定；这里只限制状态字段长度。
const TASK_STATUS_LIMIT: usize = 48;

// 仅初始化成功才构造守卫，托盘线程退出时配对调用 COM 反初始化。
struct Apartment;
impl Apartment {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

// 使用当前用户开始菜单目录注册未打包应用的通知身份，路径不随程序所在目录变化。
fn shortcut_path() -> Result<PathBuf> {
    let appdata = std::env::var_os("APPDATA").context("未找到当前用户的 APPDATA 目录")?;
    Ok(PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join(SHORTCUT_NAME))
}

fn wide_os(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

/// 未打包的 Win32 应用发送 Toast 前，Windows 要求当前用户的开始菜单中存在
/// 带 AppUserModelID 的快捷方式；仅写 AppUserModelId 注册表项不足以显示通知。
fn save_shortcut(link: &Path, executable: &Path) -> Result<()> {
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let wide_executable = wide_os(executable.as_os_str());
    let wide_working_directory = wide_os(executable.parent().unwrap_or(Path::new("")).as_os_str());
    let wide_description: Vec<u16> = "B站直播抽奖助手".encode_utf16().chain(Some(0)).collect();
    // 开始菜单目录可能拒绝 ShellLink 直接保存。先写入当前用户的临时目录，再将普通文件
    // 复制到开始菜单；普通文件复制也可能因权限或占用失败，错误继续向调用方传播。
    let staged = std::env::temp_dir().join(format!(
        "bili-lottery-notification-{}.lnk",
        std::process::id()
    ));
    let wide_staged = wide_os(staged.as_os_str());
    let result = (|| -> Result<()> {
        unsafe {
            let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .context("无法创建开始菜单快捷方式对象")?;
            shell_link.SetPath(PCWSTR(wide_executable.as_ptr()))?;
            shell_link.SetWorkingDirectory(PCWSTR(wide_working_directory.as_ptr()))?;
            shell_link.SetDescription(PCWSTR(wide_description.as_ptr()))?;
            shell_link.SetIconLocation(PCWSTR(wide_executable.as_ptr()), 0)?;
            let store: IPropertyStore = shell_link.cast()?;
            let mut value = PROPVARIANT::from(APP_ID);
            // 即使 SetValue 失败也先释放 PROPVARIANT 所持内存，再传播设置错误。
            let set = store.SetValue(&PKEY_AppUserModel_ID, &value);
            let _ = PropVariantClear(&mut value);
            set?;
            store.Commit()?;
            let file: IPersistFile = shell_link.cast()?;
            file.Save(PCWSTR(wide_staged.as_ptr()), true)?;
        }
        std::fs::copy(&staged, link)
            .with_context(|| format!("无法写入开始菜单快捷方式：{}", link.display()))?;
        Ok(())
    })();
    // 成功或失败均尽力删除暂存快捷方式，保留最初的保存或复制结果。
    let _ = std::fs::remove_file(&staged);
    result
}

// 通知首次发送时将快捷方式更新为当前可执行文件，支持程序移动后的身份注册。
fn ensure_shortcut() -> Result<()> {
    let executable = std::env::current_exe().context("无法获取当前程序路径")?;
    let link = shortcut_path()?;
    save_shortcut(&link, &executable)
        .with_context(|| format!("无法注册系统通知快捷方式：{}", link.display()))
}

// 保留可供 Shell 读取的本地 PNG；路径不依赖可移动的程序安装目录。
fn persist_notification_icon(root: &Path) -> Result<PathBuf> {
    let directory = root.join("BiliLotteryRust").join(APP_ID);
    std::fs::create_dir_all(&directory)
        .with_context(|| format!("无法创建通知图标目录：{}", directory.display()))?;
    let icon = directory.join("notification-icon.png");
    if std::fs::read(&icon).ok().as_deref() != Some(NOTIFICATION_ICON) {
        let temporary = directory.join(format!(".notification-icon-{}.tmp", std::process::id()));
        let _ = std::fs::remove_file(&temporary);
        let write_result = (|| -> Result<()> {
            use std::io::Write;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(NOTIFICATION_ICON)?;
            file.sync_all()?;
            drop(file);
            let source = wide_os(temporary.as_os_str());
            let destination = wide_os(icon.as_os_str());
            // Both files are siblings, so replacement stays on one volume and is atomic.
            let replaced = unsafe {
                windows_sys::Win32::Storage::FileSystem::MoveFileExW(
                    source.as_ptr(),
                    destination.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::MOVEFILE_REPLACE_EXISTING,
                )
            };
            if replaced == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(())
        })();
        if write_result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        write_result.with_context(|| format!("无法原子保存通知图标：{}", icon.display()))?;
    }
    std::path::absolute(&icon)
        .with_context(|| format!("无法解析通知图标绝对路径：{}", icon.display()))
}

fn ensure_notification_icon() -> Result<PathBuf> {
    let local_app_data =
        std::env::var_os("LOCALAPPDATA").context("未找到当前用户的 LOCALAPPDATA 目录")?;
    persist_notification_icon(Path::new(&local_app_data))
}

// 用 DOM 创建标题、正文、头像与声音设置；点击目标由进程内回调持有，不写入外部协议。
fn document(request: &Request) -> Result<XmlDocument> {
    let doc = XmlDocument::new()?;
    let root = doc.CreateElement(h!("toast"))?;
    doc.AppendChild(&root)?;
    if matches!(request.duration.as_str(), "short" | "long") {
        root.SetAttribute(h!("duration"), &request.duration.as_str().into())?;
    }
    let visual = doc.CreateElement(h!("visual"))?;
    root.AppendChild(&visual)?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [&request.title, &request.body] {
        if text.is_empty() {
            continue;
        }
        let element = doc.CreateElement(h!("text"))?;
        // 先排除 XML 不允许的字符，再写入文本节点，标题里的尖括号不会被解释为标签。
        let clean: String = text.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)).collect();
        element.SetInnerText(&clean.into())?;
        binding.AppendChild(&element)?;
    }
    if let Some(uri) = request
        .prize_image
        .as_ref()
        .and_then(|path| url::Url::from_file_path(path).ok())
    {
        let image = doc.CreateElement(h!("image"))?;
        image.SetAttribute(h!("placement"), h!("hero"))?;
        image.SetAttribute(h!("src"), &uri.as_str().into())?;
        binding.AppendChild(&image)?;
    }
    if let Some(uri) = request
        .avatar
        .as_ref()
        .and_then(|path| url::Url::from_file_path(path).ok())
    {
        let image = doc.CreateElement(h!("image"))?;
        image.SetAttribute(h!("placement"), h!("appLogoOverride"))?;
        image.SetAttribute(h!("hint-crop"), h!("circle"))?;
        image.SetAttribute(h!("src"), &uri.as_str().into())?;
        binding.AppendChild(&image)?;
    }
    if !request.sound {
        let audio = doc.CreateElement(h!("audio"))?;
        audio.SetAttribute(h!("silent"), h!("true"))?;
        root.AppendChild(&audio)?;
    }
    Ok(doc)
}

fn failure_message(code: i32) -> String {
    format!("Windows 通知显示失败（HRESULT 0x{code:08X}）")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskDelivery {
    Ready,
    Pending,
    Shown,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TaskToastTracker {
    batch_id: Option<u64>,
    last: Option<crate::notification::TaskProgress>,
    sequence: u32,
    delivery: TaskDelivery,
}
impl Default for TaskToastTracker {
    fn default() -> Self {
        Self {
            batch_id: None,
            last: None,
            sequence: 0,
            delivery: TaskDelivery::Ready,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskToastPlan {
    Skip,
    Show { old_batch: Option<u64> },
    Update { sequence: u32 },
}
impl TaskToastTracker {
    fn plan(&mut self, progress: &crate::notification::TaskProgress) -> TaskToastPlan {
        if self.batch_id != Some(progress.batch_id) {
            let old_batch = if self.delivery == TaskDelivery::Shown {
                self.batch_id
            } else {
                None
            };
            self.batch_id = Some(progress.batch_id);
            self.last = Some(progress.clone());
            self.sequence = 1;
            // 先占用本批次的唯一首次 Show 槽，底层失败后不再每秒补弹。
            self.delivery = TaskDelivery::Pending;
            return TaskToastPlan::Show { old_batch };
        }
        if self.delivery != TaskDelivery::Shown || self.last.as_ref() == Some(progress) {
            return TaskToastPlan::Skip;
        }
        if self.sequence == u32::MAX {
            self.fail();
            return TaskToastPlan::Skip;
        }
        self.last = Some(progress.clone());
        self.sequence += 1;
        TaskToastPlan::Update {
            sequence: self.sequence,
        }
    }

    fn fail(&mut self) {
        self.delivery = TaskDelivery::Failed;
    }
    fn mark_shown(&mut self) {
        self.delivery = TaskDelivery::Shown;
    }
    fn clear(&mut self) -> Option<u64> {
        let old = self.batch_id.take();
        self.last = None;
        self.sequence = 0;
        self.delivery = TaskDelivery::Ready;
        old
    }
}

fn task_tag(batch_id: u64) -> String {
    format!("medal-task-{batch_id}")
}

fn task_activation_event() -> Event {
    Event::Activate(crate::notification::Target::Medals)
}

fn task_phase_default_status(phase: crate::notification::TaskPhase) -> &'static str {
    use crate::notification::TaskPhase::*;
    match phase {
        Preparing => "准备中",
        Running => "进行中",
        Paused => "已暂停",
        Completed => "已完成",
        Stopped => "已停止",
        Failed => "执行失败",
    }
}

fn task_progress_values(
    progress: &crate::notification::TaskProgress,
) -> [(&'static str, String); 4] {
    let danmaku = progress.kind == crate::notification::TaskKind::Danmaku;
    let (value, value_text) = match progress.total {
        Some(total) if total > 0 => {
            let done = progress.done.min(total);
            let text = if danmaku {
                format!("已尝试 {} / 计划 {total} 条", progress.done)
            } else {
                format!("{done}/{total}")
            };
            (format!("{:.4}", done as f64 / total as f64), text)
        }
        Some(0) if danmaku => (
            "indeterminate".into(),
            format!("已尝试 {} / 计划 0 条", progress.done),
        ),
        Some(0) if progress.phase == crate::notification::TaskPhase::Completed => {
            ("1".into(), "0/0".into())
        }
        _ if danmaku => (
            "indeterminate".into(),
            match progress.partial_plan {
                Some((known, _)) if known > 0 => format!("已尝试 {} 条 · 已知计划 {known} 条", progress.done),
                _ => format!("已尝试 {} 条 · 计划总数待确认", progress.done),
            },
        ),
        _ => ("indeterminate".into(), "正在准备".into()),
    };
    // Toast 的进度条标题与状态行分开显示；隐藏“快捷/发送任务”等动作词，避免挤占短横幅。
    let title = if danmaku { "弹幕" } else { "点赞" }.to_owned();
    let status = if progress.status.trim().is_empty() {
        task_phase_default_status(progress.phase).to_owned()
    } else {
        compact_task_status(&progress.status, &progress.title)
    };
    [
        ("taskTitle", title),
        ("taskStatus", status),
        ("taskValue", value),
        ("taskValueString", value_text),
    ]
}

fn compact_task_status(status: &str, title: &str) -> String {
    let status = clean_task_text(status);
    let status = status.strip_prefix(title).unwrap_or(&status).trim_start();
    // 主播数已在进度条右侧显示；移除状态开头重复的 x/y 片段，保留结果或当前主播信息。
    if let Some((count, remainder)) = status.split_once(" · ") {
        let count = count.split_whitespace().next().unwrap_or_default();
        if let Some((done, total)) = count.split_once('/') {
            if !done.is_empty()
                && !total.is_empty()
                && done.chars().all(|c| c.is_ascii_digit())
                && total.chars().all(|c| c.is_ascii_digit())
            {
                return compact_status_text(remainder);
            }
        }
    }
    compact_status_text(status)
}

fn clean_task_text(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .filter(|&c| matches!(c, ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn compact_status_text(status: &str) -> String {
    let compact = status
        .replace(" · 整墙已刷新", "")
        .replace("处理成功", "成功")
        .replace("未入队", "未入");
    let compact = compact.replace(" / ", " ");
    let chars: Vec<char> = compact.chars().collect();
    if chars.len() <= TASK_STATUS_LIMIT {
        return compact;
    }
    let labels = ["成功 ", "跳过 ", "异常 ", "未入 "];
    if labels.iter().any(|label| compact.contains(label)) {
        let mut parts = Vec::new();
        for label in labels {
            if let Some(start) = compact.find(label) {
                let all_digits: String = compact[start + label.len()..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                let mut digits: String = all_digits.chars().take(8).collect();
                if all_digits.chars().count() > 8 {
                    digits.push('…');
                }
                if !digits.is_empty() {
                    parts.push(format!("{} {digits}", label.trim()));
                }
            }
        }
        let result = parts.join(" ");
        if !result.is_empty() {
            return result.chars().take(TASK_STATUS_LIMIT).collect();
        }
    }
    format!(
        "{}…",
        chars
            .into_iter()
            .take(TASK_STATUS_LIMIT - 1)
            .collect::<String>()
    )
}

fn task_document() -> Result<XmlDocument> {
    let doc = XmlDocument::new()?;
    let toast = doc.CreateElement(h!("toast"))?;
    doc.AppendChild(&toast)?;
    let visual = doc.CreateElement(h!("visual"))?;
    toast.AppendChild(&visual)?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    let text = doc.CreateElement(h!("text"))?;
    text.SetInnerText(&"后台任务进度".into())?;
    binding.AppendChild(&text)?;
    let bar = doc.CreateElement(h!("progress"))?;
    bar.SetAttribute(h!("title"), h!("{taskTitle}"))?;
    bar.SetAttribute(h!("value"), h!("{taskValue}"))?;
    bar.SetAttribute(h!("valueStringOverride"), h!("{taskValueString}"))?;
    bar.SetAttribute(h!("status"), h!("{taskStatus}"))?;
    binding.AppendChild(&bar)?;
    // 后台进度是非紧急更新，首次 Show 也不触发系统提示音。
    let audio = doc.CreateElement(h!("audio"))?;
    audio.SetAttribute(h!("silent"), h!("true"))?;
    toast.AppendChild(&audio)?;
    Ok(doc)
}

fn task_notification_data(
    progress: &crate::notification::TaskProgress,
    sequence: u32,
) -> Result<NotificationData> {
    let data = NotificationData::new()?;
    data.SetSequenceNumber(sequence)?;
    let values = data.Values()?;
    for (key, value) in task_progress_values(progress) {
        let key: windows::core::HSTRING = key.into();
        let value: windows::core::HSTRING = value.into();
        values.Insert(&key, &value)?;
    }
    Ok(data)
}

fn set_task_data(
    toast: &ToastNotification,
    progress: &crate::notification::TaskProgress,
    sequence: u32,
) -> Result<()> {
    toast.SetData(&task_notification_data(progress, sequence)?)?;
    Ok(())
}

// 首次失败携带原 Notice 回退应用内一次；同步 Show 失败已标记后，迟到的异步
// Failed 只记录错误，不再叠加应用内回退。
fn failure_event(reported: &AtomicBool, message: String, fallback: &Option<Notice>) -> Event {
    if reported.swap(true, Ordering::AcqRel) {
        Event::NoticeError(message, None)
    } else {
        Event::NoticeError(message, fallback.clone())
    }
}

// 保留最近的通知对象以绑定点击回调；淘汰只释放引用，不主动撤回用户仍可点击的旧通知。
fn cap_active<T>(active: &mut VecDeque<T>, limit: usize) {
    while active.len() >= limit {
        active.pop_front();
    }
}

#[derive(Default)]
pub(super) struct Toasts {
    // 字段按声明顺序析构。通知和发送器须先释放，最后再反初始化托盘线程的 COM 环境。
    active: VecDeque<ToastNotification>,
    notifier: Option<ToastNotifier>,
    apartment: Option<Apartment>,
    shortcut_ready: bool,
    task_tracker: TaskToastTracker,
    task_failure: Option<Arc<AtomicBool>>,
}

impl Drop for Toasts {
    fn drop(&mut self) {
        // 托盘线程丢弃 Toasts 时仍处于同一 COM apartment；尽力撤回唯一任务通知。
        let _ = self.clear_task_progress();
    }
}

impl Toasts {
    fn sync_task_failure(&mut self) {
        if self
            .task_failure
            .as_ref()
            .is_some_and(|failed| failed.load(Ordering::Acquire))
        {
            self.task_tracker.fail();
        }
    }

    fn ensure_registered(&mut self) -> Result<()> {
        if self.apartment.is_none() {
            self.apartment = Some(Apartment::new()?);
        }
        if !self.shortcut_ready {
            ensure_shortcut()?;
            self.shortcut_ready = true;
        }
        if self.notifier.is_none() {
            let app_key = windows_registry::CURRENT_USER
                .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?;
            app_key.set_string("DisplayName", "B站直播抽奖助手")?;
            // IconUri 是兼容实现中使用的附加元数据；图标写入或注册失败时
            // 保留原有 shortcut / DisplayName 通知路径，不让视觉增强阻断 Toast。
            match ensure_notification_icon() {
                Ok(icon) => {
                    if let Err(error) = app_key.set_string("IconUri", &icon.to_string_lossy()) {
                        eprintln!("通知图标 IconUri 注册失败，继续使用原通知路径：{error}");
                    }
                }
                Err(error) => eprintln!("通知图标准备失败，继续使用原通知路径：{error:#}"),
            }
            self.notifier = Some(ToastNotificationManager::CreateToastNotifierWithId(
                &APP_ID.into(),
            )?);
        }
        Ok(())
    }

    /// 返回真表示系统已接受请求，实际显示仍可能异步失败。返回假表示策略禁用，
    /// 已向界面报告原因。只有返回错误时，托盘线程才会尝试兼容气泡。
    pub(super) fn show(&mut self, request: &Request, events: &Sender<Event>) -> Result<bool> {
        self.ensure_registered()?;
        let notifier = self.notifier.as_ref().unwrap();
        // 系统禁用时不尝试兼容气泡，交回界面显示应用内提醒。
        if notifier.Setting()? != NotificationSetting::Enabled {
            let _ = events.send(Event::NoticeError(
                "Windows 已禁用此应用的通知，请检查系统通知设置".into(),
                request.fallback.clone(),
            ));
            return Ok(false);
        }
        let toast = ToastNotification::CreateToastNotification(&document(request)?)?;
        let target = request.target;
        // 回调只向界面发送事件，避免在 WinRT 回调线程中操作窗口或直接启动播放器。
        let sender = events.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
            move |_, _| {
                let _ = sender.send(Event::Activate(target));
                Ok(())
            },
        ))?;
        let sender = events.clone();
        let fallback = request.fallback.clone();
        // 同一条通知只回退一次：迟到的重复失败只携带错误码。
        let reported = Arc::new(AtomicBool::new(false));
        let failed_reported = reported.clone();
        toast.Failed(
            &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, args| {
                // Ref 参数为空表示失败事件未携带错误详情；错误码可观测，策略拦截与内容错误才可区分。
                let code = args
                    .as_ref()
                    .and_then(|event| event.ErrorCode().ok())
                    .map(|code| code.0)
                    .unwrap_or(0);
                let _ = sender.send(failure_event(
                    &failed_reported,
                    failure_message(code),
                    &fallback,
                ));
                Ok(())
            }),
        )?;
        if let Err(error) = notifier.Show(&toast) {
            // 同步 Show 失败：托盘线程即将按原 Notice 回退，迟到的异步 Failed 不再叠加。
            reported.store(true, Ordering::Release);
            return Err(error.into());
        }
        cap_active(&mut self.active, 32);
        self.active.push_back(toast);
        Ok(true)
    }

    /// 每批仅 Show 一次；后续内容按稳定 tag/group 更新。失败或 NotFound 后
    /// 本批次进入终止状态，避免每次采样都重新弹出。
    pub(super) fn update_task_progress(
        &mut self,
        progress: &crate::notification::TaskProgress,
        events: &Sender<Event>,
    ) -> Result<()> {
        self.sync_task_failure();
        let plan = self.task_tracker.plan(progress);
        let (old_batch, sequence, is_show) = match plan {
            TaskToastPlan::Skip => return Ok(()),
            TaskToastPlan::Show { old_batch } => (old_batch, 1, true),
            TaskToastPlan::Update { sequence } => (None, sequence, false),
        };
        if let Some(old_batch) = old_batch {
            if let Err(error) = self.remove_task_batch(old_batch) {
                self.task_tracker.fail();
                return Err(error);
            }
        }
        let operation = (|| -> Result<()> {
            self.ensure_registered()?;
            let notifier = self.notifier.as_ref().expect("registered notifier");
            if is_show {
                let toast = ToastNotification::CreateToastNotification(&task_document()?)?;
                toast.SetTag(&task_tag(progress.batch_id).into())?;
                toast.SetGroup(&TASK_GROUP.into())?;
                set_task_data(&toast, progress, sequence)?;
                let sender = events.clone();
                toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                    move |_, _| {
                        let _ = sender.send(task_activation_event());
                        Ok(())
                    },
                ))?;
                let failed = Arc::new(AtomicBool::new(false));
                let async_failed = failed.clone();
                toast.Failed(
                    &TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(
                        move |_, _| {
                            if !async_failed.swap(true, Ordering::AcqRel) {
                                eprintln!("后台任务通知异步失败，本批次不再重新弹出");
                            }
                            Ok(())
                        },
                    ),
                )?;
                notifier.Show(&toast)?;
                cap_active(&mut self.active, 32);
                self.active.push_back(toast);
                self.task_failure = Some(failed);
                self.task_tracker.mark_shown();
            } else {
                let data = task_notification_data(progress, sequence)?;
                let result = notifier.UpdateWithTagAndGroup(
                    &data,
                    &task_tag(progress.batch_id).into(),
                    &TASK_GROUP.into(),
                )?;
                if result == NotificationUpdateResult::NotificationNotFound {
                    self.task_tracker.fail();
                    return Ok(());
                }
                if result != NotificationUpdateResult::Succeeded {
                    anyhow::bail!("Windows 未能更新任务进度通知");
                }
            }
            Ok(())
        })();
        if operation.is_err() {
            self.task_tracker.fail();
        }
        operation
    }

    /// 只移除任务 group 中当前批次的 tag，不清理普通通知。
    pub(super) fn clear_task_progress(&mut self) -> Result<()> {
        self.sync_task_failure();
        let Some(batch_id) = self.task_tracker.batch_id else {
            return Ok(());
        };
        self.remove_task_batch(batch_id)?;
        self.task_tracker.clear();
        self.task_failure = None;
        Ok(())
    }

    fn remove_task_batch(&mut self, batch_id: u64) -> Result<()> {
        if self.apartment.is_none() {
            self.apartment = Some(Apartment::new()?);
        }
        ToastNotificationManager::History()?.RemoveGroupedTagWithId(
            &task_tag(batch_id).into(),
            &TASK_GROUP.into(),
            &APP_ID.into(),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // XML 测试初始化 COM 但不发送通知；快捷方式测试只写临时目录并在结束时清理。
    use super::super::Target;
    use super::*;
    use std::process::Command;
    use std::time::Duration;

    const ISOLATED_TEST_ENV: &str = "BILI_LOTTERY_TOAST_TEST_CHILD";

    #[test]
    fn notification_icon_is_persisted_under_stable_local_root() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("bili-lottery-icon-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let result = (|| -> Result<()> {
            let first = persist_notification_icon(&root)?;
            assert!(first.is_absolute());
            assert!(first.is_file());
            assert_eq!(std::fs::read(&first)?, NOTIFICATION_ICON);
            std::fs::write(&first, b"outdated icon contents")?;
            let second = persist_notification_icon(&root)?;
            assert_eq!(first, second);
            assert_eq!(std::fs::read(&second)?, NOTIFICATION_ICON);
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&root);
        result
    }

    fn task_progress(
        batch_id: u64,
        done: u64,
        total: Option<u64>,
    ) -> crate::notification::TaskProgress {
        crate::notification::TaskProgress {
            batch_id,
            kind: crate::notification::TaskKind::Like,
            phase: crate::notification::TaskPhase::Running,
            done,
            total,
            partial_plan: None,
            title: "批量点赞".into(),
            status: "处理中".into(),
        }
    }

    #[test]
    fn task_tracker_shows_once_updates_only_changes_and_stops_after_failure() {
        let mut tracker = TaskToastTracker::default();
        let first = task_progress(7, 0, None);
        assert_eq!(
            tracker.plan(&first),
            TaskToastPlan::Show { old_batch: None }
        );
        tracker.mark_shown();
        assert_eq!(tracker.plan(&first), TaskToastPlan::Skip);
        assert_eq!(
            tracker.plan(&task_progress(7, 1, Some(4))),
            TaskToastPlan::Update { sequence: 2 }
        );
        assert_eq!(
            tracker.plan(&task_progress(7, 1, Some(4))),
            TaskToastPlan::Skip
        );
        tracker.fail();
        assert_eq!(
            tracker.plan(&task_progress(7, 2, Some(4))),
            TaskToastPlan::Skip
        );
        assert_eq!(
            tracker.plan(&task_progress(8, 0, None)),
            TaskToastPlan::Show { old_batch: None }
        );
        assert_eq!(tracker.clear(), Some(8));
        assert_eq!(tracker.clear(), None);
        assert!(matches!(
            task_activation_event(),
            Event::Activate(crate::notification::Target::Medals)
        ));
    }

    #[test]
    fn danmaku_progress_uses_attempted_lines_and_never_host_fallback() {
        let mut task = task_progress(3, 2, Some(5));
        task.kind = crate::notification::TaskKind::Danmaku;
        task.title = "发送任务弹幕".into();
        task.status = "发送任务弹幕 2/5 位 · 当前：示例主播".into();
        assert_eq!(task_progress_values(&task)[2].1, "0.4000");
        assert_eq!(task_progress_values(&task)[3].1, "已尝试 2 / 计划 5 条");
        assert_eq!(task_progress_values(&task)[0].1, "弹幕");
        assert_eq!(task_progress_values(&task)[1].1, "当前：示例主播");
        task.total = None;
        task.phase = crate::notification::TaskPhase::Completed;
        assert_eq!(task_progress_values(&task)[2].1, "indeterminate");
        assert!(task_progress_values(&task)[3].1.contains("计划总数待确认"));
        task.partial_plan = Some((4, 1));
        assert_eq!(task_progress_values(&task)[3].1, "已尝试 2 条 · 已知计划 4 条");
        assert_eq!(task_progress_values(&task)[2].1, "indeterminate");
        task.total = Some(0);
        task.done = 0;
        assert!(task_progress_values(&task)[3].1.contains("计划 0 条"));
    }

    #[test]
    fn like_progress_removes_action_and_duplicate_count_from_toast() {
        let mut task = task_progress(4, 13, Some(13));
        task.title = "快捷点赞".into();
        task.status = "快捷点赞 13/13 位 · 处理成功 4 / 跳过 9 / 异常 0 · 未入队 0".into();
        let values = task_progress_values(&task);
        assert_eq!(values[0].1, "点赞");
        assert_eq!(values[1].1, "成功 4 跳过 9 异常 0 · 未入 0");
        assert_eq!(values[3].1, "13/13");
    }

    #[test]
    fn toast_omits_wall_refresh_success_but_keeps_failures() {
        let status =
            "点赞 2/2 位 · 处理成功 2 / 跳过 0 / 异常 0 · 未入队 0 · 整墙已刷新 · 本轮结束";
        assert_eq!(
            compact_task_status(status, "点赞"),
            "成功 2 跳过 0 异常 0 · 未入 0 · 本轮结束"
        );
        assert_eq!(
            compact_task_status("点赞 成功 2 · 整墙刷新失败", "点赞"),
            "成功 2 · 整墙刷新失败"
        );
    }

    #[test]
    fn task_status_is_bounded_and_preserves_short_unicode_and_result_summary() {
        assert_eq!(compact_task_status("批量点赞 已完成", "批量点赞"), "已完成");
        assert_eq!(
            compact_task_status("批量点赞 2/5 位 · 当前：示例主播", "批量点赞"),
            "当前：示例主播"
        );
        let exact = "甲".repeat(TASK_STATUS_LIMIT);
        assert_eq!(compact_task_status(&exact, "批量点赞"), exact);
        let over = format!("{}😀乙", "甲".repeat(TASK_STATUS_LIMIT - 1));
        let clipped = compact_task_status(&over, "批量点赞");
        assert_eq!(clipped.chars().count(), TASK_STATUS_LIMIT);
        assert!(clipped.ends_with('…'));
        let host = compact_task_status(&format!("当前：{}", "主播名😀".repeat(30)), "批量点赞");
        assert_eq!(host.chars().count(), TASK_STATUS_LIMIT);
        assert!(host.starts_with("当前：主播名😀") && host.ends_with('…'));
        let results = compact_task_status(
            &format!("批量点赞 99999999999999999999/99999999999999999999 位 · 处理成功 {} / 跳过 {} / 异常 {} · 未入队 {}", "9".repeat(60), "8".repeat(60), "7".repeat(60), "6".repeat(60)),
            "批量点赞",
        );
        assert!(results.chars().count() <= TASK_STATUS_LIMIT);
        assert!(
            results.starts_with("成功 "),
            "结果摘要应保留在前面：{results:?}"
        );
        assert!(
            results.contains("跳过 ") && results.contains("异常 ") && results.contains("未入 ")
        );
    }

    #[test]
    fn task_status_normalizes_controls_and_empty_status_uses_phase() {
        assert_eq!(
            compact_task_status("批量点赞\n当前：主播\u{0000}甲", "批量点赞"),
            "当前：主播 甲"
        );
        let mut task = task_progress(9, 0, None);
        task.status = " \n\t ".into();
        assert_eq!(task_progress_values(&task)[1].1, "进行中");
    }

    #[test]
    fn task_progress_xml_has_bound_progress_and_zero_total_is_safe() -> Result<()> {
        run_isolated(
            "ui::tray::toast::tests::task_progress_xml_has_bound_progress_and_zero_total_is_safe",
            task_progress_xml_has_bound_progress_and_zero_total_is_safe_body,
        )
    }

    fn task_progress_xml_has_bound_progress_and_zero_total_is_safe_body() -> Result<()> {
        let _apartment = Apartment::new()?;
        let preparing = task_progress(1, 0, None);
        let xml = task_document()?.GetXml()?.to_string();
        assert!(xml.contains("<progress"));
        assert!(!xml.contains("查看当前处理进度"));
        assert!(xml.contains("value=\"{taskValue}\"") && xml.contains("status=\"{taskStatus}\""));
        assert!(xml.contains("<audio silent=\"true\"/>"));
        assert_eq!(task_progress_values(&preparing)[2].1, "indeterminate");
        let zero = crate::notification::TaskProgress {
            phase: crate::notification::TaskPhase::Completed,
            total: Some(0),
            ..task_progress(2, 0, Some(0))
        };
        assert_eq!(task_progress_values(&zero)[2].1, "1");
        assert_eq!(task_progress_values(&zero)[3].1, "0/0");
        Ok(())
    }

    // 仅用于人工观察真实 WinRT 通知。运行前需由外部快照/恢复快捷方式、
    // HKCU AppUserModelId 注册项及 LocalAppData 图标；不要放进普通测试套件。
    #[test]
    #[ignore = "手动原生 Toast 冒烟，接受本机 Shell 副作用"]
    fn manual_native_task_progress_smoke() -> Result<()> {
        use std::io::Write;
        const SMOKE_BATCH_ID: u64 = 0x534D_4F4B;
        let marker_log_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(".shared")
            .join("notification-progress-20261221")
            .join("native-smoke-markers.log");
        if let Some(parent) = marker_log_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut marker_log = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&marker_log_path)?;
        let mut emit = |line: &str| -> Result<()> {
            println!("{line}");
            std::io::stdout().flush()?;
            writeln!(marker_log, "{line}")?;
            marker_log.flush()?;
            Ok(())
        };
        let progress = |phase: crate::notification::TaskPhase,
                        done: u64,
                        total: Option<u64>,
                        status: &str| crate::notification::TaskProgress {
            batch_id: SMOKE_BATCH_ID,
            kind: crate::notification::TaskKind::Like,
            phase,
            done,
            total,
            partial_plan: None,
            title: "后台任务原生冒烟测试".into(),
            status: status.into(),
        };
        emit("TASK_PROGRESS_SMOKE_WARNING 测试预置 notifier 并跳过 ensure_registered 的快捷方式/注册表写入，仍发送真实 Toast；无业务网络请求。")?;
        let mut toasts = Toasts::default();
        toasts.apartment = Some(Apartment::new()?);
        toasts.shortcut_ready = true;
        toasts.notifier = Some(ToastNotificationManager::CreateToastNotifierWithId(
            &APP_ID.into(),
        )?);
        let (sender, _events) = std::sync::mpsc::channel::<Event>();
        let result = (|| -> Result<()> {
            emit("TASK_PROGRESS_SMOKE Preparing Show indeterminate（等待约8s）")?;
            toasts.update_task_progress(
                &progress(crate::notification::TaskPhase::Preparing, 0, None, "准备中"),
                &sender,
            )?;
            std::thread::sleep(Duration::from_secs(8));
            emit("TASK_PROGRESS_SMOKE Running Update 1/3（等待约8s）")?;
            toasts.update_task_progress(
                &progress(
                    crate::notification::TaskPhase::Running,
                    1,
                    Some(3),
                    "处理中",
                ),
                &sender,
            )?;
            std::thread::sleep(Duration::from_secs(8));
            emit("TASK_PROGRESS_SMOKE Paused Update（等待约8s）")?;
            toasts.update_task_progress(
                &progress(crate::notification::TaskPhase::Paused, 1, Some(3), "已暂停"),
                &sender,
            )?;
            std::thread::sleep(Duration::from_secs(8));
            emit("TASK_PROGRESS_SMOKE Completed Update（等待约8s）")?;
            toasts.update_task_progress(
                &progress(
                    crate::notification::TaskPhase::Completed,
                    3,
                    Some(3),
                    "已完成",
                ),
                &sender,
            )?;
            std::thread::sleep(Duration::from_secs(8));
            emit("TASK_PROGRESS_SMOKE Clear current task notification")?;
            toasts.clear_task_progress()?;
            emit("TASK_PROGRESS_SMOKE Clear complete")?;
            Ok(())
        })();
        if result.is_err() {
            let _ = toasts.clear_task_progress();
        }
        result
    }

    // 为手动原生冒烟准备指向当前测试可执行文件的快捷方式；只写共享临时目录，
    // 复制到真实开始菜单、运行冒烟和恢复原快捷方式由外部步骤完成。
    #[test]
    #[ignore = "手动生成原生冒烟所需快捷方式，接受共享目录写入"]
    fn manual_prepare_native_smoke_shortcut() -> Result<()> {
        use std::io::Write;
        let link = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(".shared")
            .join("notification-progress-20261221")
            .join("native-smoke-current-exe.lnk");
        let _apartment = Apartment::new()?;
        save_shortcut(&link, &std::env::current_exe()?)?;
        let marker = format!("TASK_PROGRESS_SMOKE_PREPARE_SHORTCUT {}", link.display());
        println!("{marker}");
        std::io::stdout().flush()?;
        let log = link.with_file_name("native-smoke-prepare.log");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&log)?;
        writeln!(file, "{marker}")?;
        file.flush()?;
        Ok(())
    }

    // WinRT XML/COM teardown can corrupt the next test in this process. Keep each
    // native test's assertions intact while running its body in a fresh process.
    fn run_isolated(name: &str, body: fn() -> anyhow::Result<()>) -> anyhow::Result<()> {
        if std::env::var_os(ISOLATED_TEST_ENV).is_some() {
            return body();
        }
        let output = Command::new(std::env::current_exe()?)
            .args(["--exact", name, "--nocapture"])
            .env(ISOLATED_TEST_ENV, "1")
            .output()
            .with_context(|| format!("无法启动隔离 Toast 测试进程：{name}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !output.status.success() {
            anyhow::bail!(
                "隔离 Toast 测试进程失败：{name}，状态 {status}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                status = output.status,
            );
        }
        let expected = format!("test {name} ...");
        if !stdout.lines().any(|line| line.starts_with(&expected)) {
            anyhow::bail!(
                "隔离 Toast 测试未按精确名称执行：{name}\nstdout:\n{stdout}\nstderr:\n{stderr}"
            );
        }
        Ok(())
    }

    #[test]
    fn native_xml_routes_only_the_bound_room_and_respects_saved_options() -> Result<()> {
        run_isolated(
            "ui::tray::toast::tests::native_xml_routes_only_the_bound_room_and_respects_saved_options",
            native_xml_routes_only_the_bound_room_and_respects_saved_options_body,
        )
    }

    fn native_xml_routes_only_the_bound_room_and_respects_saved_options_body() -> Result<()> {
        let _apartment = Apartment::new()?;
        let mut request = Request::new(
            "开播 & <提醒>".into(),
            "主播\0😀 </text><audio/> 房间 111".into(),
            Target::Room(22),
            None,
            None,
            None,
            false,
            "long".into(),
        );
        let xml = document(&request)?.GetXml()?.to_string();
        // 房间通知由界面线程打开，不能在 XML 中绑定系统协议，否则会绕过播放器设置。
        assert!(!xml.contains("activationType=") && !xml.contains("launch="));
        assert!(xml.contains("duration=\"long\"") && xml.contains("silent=\"true\""));
        assert!(xml.contains("主播😀") && xml.contains("&lt;audio") && !xml.contains("<audio/>"));
        assert!(!xml.contains("<image"));
        request.avatar = Some(r"C:\test dir\face.png".into());
        request.body.clear();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(
            xml.contains("placement=\"appLogoOverride\"") && xml.contains("hint-crop=\"circle\"")
        );
        assert!(
            xml.contains("file:///C:/test%20dir/face.png") && xml.matches("<text").count() == 1
        );
        request.prize_image = Some(r"C:\test dir\prize.png".into());
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(
            xml.contains("placement=\"hero\"") && xml.contains("file:///C:/test%20dir/prize.png")
        );
        request.avatar = None;
        request.target = Target::Room(0);
        // 房间号由界面线程的统一打开入口校验，通知 XML 不再自行拼装外部链接。
        assert!(!document(&request)?
            .GetXml()?
            .to_string()
            .contains("launch="));
        request.target = Target::Settings;
        request.sound = true;
        request.duration = "system".into();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(!xml.contains("launch=") && !xml.contains("duration=") && !xml.contains("<audio"));
        assert!(
            xml.contains("placement=\"hero\"") && xml.contains("prize.png"),
            "图片测试通知沿用 hero 图且点击只回界面"
        );
        request.duration = "short".into();
        assert!(document(&request)?
            .GetXml()?
            .to_string()
            .contains("duration=\"short\""));
        Ok(())
    }

    #[test]
    fn lottery_and_live_toasts_have_no_external_launch() -> Result<()> {
        run_isolated(
            "ui::tray::toast::tests::lottery_and_live_toasts_have_no_external_launch",
            lottery_and_live_toasts_have_no_external_launch_body,
        )
    }

    fn lottery_and_live_toasts_have_no_external_launch_body() -> Result<()> {
        let _apartment = Apartment::new()?;
        let red = crate::notification::RecordId {
            uid: 1,
            room: 22,
            red: true,
            id: 9001,
        };
        let anchor = crate::notification::RecordId {
            id: 9002,
            red: false,
            ..red
        };
        let mut request = Request::new(
            "发现新抽奖".into(),
            "主播 · 红包".into(),
            Target::Record(red),
            None,
            None,
            None,
            false,
            "long".into(),
        );
        for target in [
            crate::notification::Kind::RedDiscovery(red).target(),
            crate::notification::Kind::Discovery(anchor).target(),
        ] {
            request.target = target;
            let xml = document(&request)?.GetXml()?.to_string();
            assert!(!xml.contains("activationType=\"protocol\""), "{xml}");
            assert!(!xml.contains("launch="), "{xml}");
            assert!(!xml.contains("https://live.bilibili.com/"), "{xml}");
        }
        request.target = crate::notification::Kind::Live {
            source: 22,
            room: 22,
            anchor: 7,
        }
        .target();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(!xml.contains("activationType=\"protocol\""), "{xml}");
        assert!(!xml.contains("launch="), "{xml}");
        assert!(!xml.contains("https://live.bilibili.com/"), "{xml}");
        Ok(())
    }

    #[test]
    fn shortcut_carries_the_app_user_model_id_required_by_windows_toasts() -> Result<()> {
        run_isolated(
            "ui::tray::toast::tests::shortcut_carries_the_app_user_model_id_required_by_windows_toasts",
            shortcut_carries_the_app_user_model_id_required_by_windows_toasts_body,
        )
    }

    fn shortcut_carries_the_app_user_model_id_required_by_windows_toasts_body() -> Result<()> {
        let _apartment = Apartment::new()?;
        let link =
            std::env::temp_dir().join(format!("bili-lottery-toast-{}.lnk", std::process::id()));
        let _ = std::fs::remove_file(&link);
        let result = (|| -> Result<()> {
            save_shortcut(&link, &std::env::current_exe()?)?;
            let wide_link = wide_os(link.as_os_str());
            unsafe {
                let file: IPersistFile = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                file.Load(
                    PCWSTR(wide_link.as_ptr()),
                    windows::Win32::System::Com::STGM_READ,
                )?;
                let store: IPropertyStore = file.cast()?;
                let mut value = store.GetValue(&PKEY_AppUserModel_ID)?;
                let id = windows::core::BSTR::try_from(&value)?;
                let _ = PropVariantClear(&mut value);
                assert_eq!(id.to_string(), APP_ID);
            }
            Ok(())
        })();
        let _ = std::fs::remove_file(&link);
        result
    }

    #[test]
    fn failure_reports_hresult_and_falls_back_exactly_once() {
        // E_ACCESSDENIED；错误码必须可观测，策略拦截与内容错误才可区分。
        assert!(failure_message(-2147024891).contains("0x80070005"));
        let fallback = Some(crate::notification::test_notice(
            crate::notification::Kind::LoginExpired,
            "登录过期",
            Duration::ZERO,
        ));
        let reported = AtomicBool::new(false);
        let first = failure_event(&reported, failure_message(0), &fallback);
        assert!(
            matches!(first, Event::NoticeError(_, Some(_))),
            "首次失败应携带原提醒回退应用内"
        );
        let late = failure_event(&reported, failure_message(0), &fallback);
        assert!(
            matches!(late, Event::NoticeError(_, None)),
            "迟到的重复失败不再叠加回退"
        );
        // 同步 Show 失败先标记，之后到达的异步 Failed 不再携带回退。
        let reported = AtomicBool::new(true);
        let late = failure_event(&reported, failure_message(0), &fallback);
        assert!(matches!(late, Event::NoticeError(_, None)));
    }

    #[test]
    fn active_toast_cap_drops_references_without_hiding() {
        let mut active: VecDeque<usize> = VecDeque::new();
        for value in 0..40 {
            cap_active(&mut active, 32);
            active.push_back(value);
        }
        assert_eq!(active.len(), 32);
        // 最早的对象被释放而不是主动 Hide：用户仍可点击的近期通知不受影响。
        assert_eq!(*active.front().unwrap(), 8);
        assert_eq!(*active.back().unwrap(), 39);
    }
}
