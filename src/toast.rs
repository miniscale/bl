//! 未打包桌面应用的 Windows 原生横幅。点击统一交回界面线程处理，直播间也遵循播放器设置。
use super::{Event, Notice, Request, Sender};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::path::{Path, PathBuf};
use windows::{
    core::{h, IInspectable, Interface, PCWSTR},
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{NotificationSetting, ToastFailedEventArgs, ToastNotification, ToastNotificationManager, ToastNotifier},
    Win32::{
        Storage::EnhancedStorage::PKEY_AppUserModel_ID,
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::{
            Shell::{IShellLinkW, ShellLink},
            Shell::PropertiesSystem::IPropertyStore,
        },
    },
};
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};

const APP_ID: &str = "BiliLotteryRust.Desktop";
const SHORTCUT_NAME: &str = "B站直播抽奖助手.lnk";

// 仅初始化成功才构造守卫，托盘线程退出时配对调用 COM 反初始化。
struct Apartment;
impl Apartment {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) { unsafe { CoUninitialize() }; }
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
    let staged = std::env::temp_dir().join(format!("bili-lottery-notification-{}.lnk", std::process::id()));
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
        std::fs::copy(&staged, link).with_context(|| format!("无法写入开始菜单快捷方式：{}", link.display()))?;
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
        if text.is_empty() { continue; }
        let element = doc.CreateElement(h!("text"))?;
        // 先排除 XML 不允许的字符，再写入文本节点，标题里的尖括号不会被解释为标签。
        let clean: String = text.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)).collect();
        element.SetInnerText(&clean.into())?;
        binding.AppendChild(&element)?;
    }
    if let Some(uri) = request.prize_image.as_ref().and_then(|path| url::Url::from_file_path(path).ok()) {
        let image = doc.CreateElement(h!("image"))?;
        image.SetAttribute(h!("placement"), h!("hero"))?;
        image.SetAttribute(h!("src"), &uri.as_str().into())?;
        binding.AppendChild(&image)?;
    }
    if let Some(uri) = request.avatar.as_ref().and_then(|path| url::Url::from_file_path(path).ok()) {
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
}

impl Toasts {
    /// 返回真表示系统已接受请求，实际显示仍可能异步失败。返回假表示策略禁用，
    /// 已向界面报告原因。只有返回错误时，托盘线程才会尝试兼容气泡。
    pub(super) fn show(&mut self, request: &Request, events: &Sender<Event>) -> Result<bool> {
        if self.apartment.is_none() { self.apartment = Some(Apartment::new()?); }
        if !self.shortcut_ready {
            ensure_shortcut()?;
            self.shortcut_ready = true;
        }
        if self.notifier.is_none() {
            windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?
                .set_string("DisplayName", "B站直播抽奖助手")?;
            self.notifier = Some(ToastNotificationManager::CreateToastNotifierWithId(&APP_ID.into())?);
        }
        let notifier = self.notifier.as_ref().unwrap();
        // 系统禁用时不尝试兼容气泡，交回界面显示应用内提醒。
        if notifier.Setting()? != NotificationSetting::Enabled {
            let _ = events.send(Event::NoticeError("Windows 已禁用此应用的通知，请检查系统通知设置".into(), request.fallback.clone()));
            return Ok(false);
        }
        let toast = ToastNotification::CreateToastNotification(&document(request)?)?;
        let target = request.target;
        // 回调只向界面发送事件，避免在 WinRT 回调线程中操作窗口或直接启动播放器。
        let sender = events.clone();
        toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
            let _ = sender.send(Event::Activate(target));
            Ok(())
        }))?;
        let sender = events.clone();
        let fallback = request.fallback.clone();
        // 同一条通知只回退一次：迟到的重复失败只携带错误码。
        let reported = Arc::new(AtomicBool::new(false));
        let failed_reported = reported.clone();
        toast.Failed(&TypedEventHandler::<ToastNotification, ToastFailedEventArgs>::new(move |_, args| {
            // Ref 参数为空表示失败事件未携带错误详情；错误码可观测，策略拦截与内容错误才可区分。
            let code = args.as_ref().and_then(|event| event.ErrorCode().ok()).map(|code| code.0).unwrap_or(0);
            let _ = sender.send(failure_event(&failed_reported, failure_message(code), &fallback));
            Ok(())
        }))?;
        if let Err(error) = notifier.Show(&toast) {
            // 同步 Show 失败：托盘线程即将按原 Notice 回退，迟到的异步 Failed 不再叠加。
            reported.store(true, Ordering::Release);
            return Err(error.into());
        }
        cap_active(&mut self.active, 32);
        self.active.push_back(toast);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    // XML 测试初始化 COM 但不发送通知；快捷方式测试只写临时目录并在结束时清理。
    use super::*;
    use super::super::Target;
    use std::process::Command;
    use std::time::Duration;

    const ISOLATED_TEST_ENV: &str = "BILI_LOTTERY_TOAST_TEST_CHILD";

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
        let mut request = Request::new("开播 & <提醒>".into(), "主播\0😀 </text><audio/> 房间 111".into(),
            Target::Room(22), None, None, None, false, "long".into());
        let xml = document(&request)?.GetXml()?.to_string();
        // 房间通知由界面线程打开，不能在 XML 中绑定系统协议，否则会绕过播放器设置。
        assert!(!xml.contains("activationType=") && !xml.contains("launch="));
        assert!(xml.contains("duration=\"long\"") && xml.contains("silent=\"true\""));
        assert!(xml.contains("主播😀") && xml.contains("&lt;audio") && !xml.contains("<audio/>"));
        assert!(!xml.contains("<image"));
        request.avatar = Some(r"C:\test dir\face.png".into());
        request.body.clear();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(xml.contains("placement=\"appLogoOverride\"") && xml.contains("hint-crop=\"circle\""));
        assert!(xml.contains("file:///C:/test%20dir/face.png") && xml.matches("<text").count() == 1);
        request.prize_image = Some(r"C:\test dir\prize.png".into());
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(xml.contains("placement=\"hero\"") && xml.contains("file:///C:/test%20dir/prize.png"));
        request.avatar = None;
        request.target = Target::Room(0);
        // 房间号由界面线程的统一打开入口校验，通知 XML 不再自行拼装外部链接。
        assert!(!document(&request)?.GetXml()?.to_string().contains("launch="));
        request.target = Target::Settings;
        request.sound = true;
        request.duration = "system".into();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(!xml.contains("launch=") && !xml.contains("duration=") && !xml.contains("<audio"));
        request.duration = "short".into();
        assert!(document(&request)?.GetXml()?.to_string().contains("duration=\"short\""));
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
        let red = crate::notification::RecordId { uid: 1, room: 22, red: true, id: 9001 };
        let anchor = crate::notification::RecordId { id: 9002, red: false, ..red };
        let mut request = Request::new("发现新抽奖".into(), "主播 · 红包".into(),
            Target::Record(red), None, None, None, false, "long".into());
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
        request.target = crate::notification::Kind::Live { source: 22, room: 22, anchor: 7 }.target();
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
        let link = std::env::temp_dir().join(format!("bili-lottery-toast-{}.lnk", std::process::id()));
        let _ = std::fs::remove_file(&link);
        let result = (|| -> Result<()> {
            save_shortcut(&link, &std::env::current_exe()?)?;
            let wide_link = wide_os(link.as_os_str());
            unsafe {
                let file: IPersistFile = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
                file.Load(PCWSTR(wide_link.as_ptr()), windows::Win32::System::Com::STGM_READ)?;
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
            crate::notification::Kind::LoginExpired, "登录过期", Duration::ZERO));
        let reported = AtomicBool::new(false);
        let first = failure_event(&reported, failure_message(0), &fallback);
        assert!(matches!(first, Event::NoticeError(_, Some(_))), "首次失败应携带原提醒回退应用内");
        let late = failure_event(&reported, failure_message(0), &fallback);
        assert!(matches!(late, Event::NoticeError(_, None)), "迟到的重复失败不再叠加回退");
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
