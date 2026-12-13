//! 未打包桌面应用的 Windows 原生横幅。网页由系统打开，应用内跳转只传递结构化目标。
use super::{Event, Request, Sender, Target};
use anyhow::Result;
use std::collections::VecDeque;
use windows::{
    core::{h, IInspectable},
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager, ToastNotifier},
    Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
};

const APP_ID: &str = "BiliLotteryRust.Desktop";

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

fn document(request: &Request) -> Result<XmlDocument> {
    let doc = XmlDocument::new()?;
    let root = doc.CreateElement(h!("toast"))?;
    doc.AppendChild(&root)?;
    if matches!(request.duration.as_str(), "short" | "long") {
        root.SetAttribute(h!("duration"), &request.duration.as_str().into())?;
    }
    if let Target::Room(room) = request.target {
        root.SetAttribute(h!("activationType"), h!("protocol"))?;
        root.SetAttribute(h!("launch"), &crate::notification::room_url(room)?.into())?;
    }
    let visual = doc.CreateElement(h!("visual"))?;
    root.AppendChild(&visual)?;
    let binding = doc.CreateElement(h!("binding"))?;
    binding.SetAttribute(h!("template"), h!("ToastGeneric"))?;
    visual.AppendChild(&binding)?;
    for text in [&request.title, &request.body] {
        let element = doc.CreateElement(h!("text"))?;
        let clean: String = text.chars().filter(|&c| matches!(c, '\t' | '\n' | '\r' | ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..)).collect();
        element.SetInnerText(&clean.into())?;
        binding.AppendChild(&element)?;
    }
    if !request.sound {
        let audio = doc.CreateElement(h!("audio"))?;
        audio.SetAttribute(h!("silent"), h!("true"))?;
        root.AppendChild(&audio)?;
    }
    Ok(doc)
}

#[derive(Default)]
pub(super) struct Toasts {
    // 保持各条通知自己的回调存活。先释放 COM 对象，再退出托盘线程的 apartment。
    active: VecDeque<ToastNotification>,
    notifier: Option<ToastNotifier>,
    apartment: Option<Apartment>,
}

impl Toasts {
    pub(super) fn show(&mut self, request: &Request, events: &Sender<Event>) -> Result<bool> {
        if self.apartment.is_none() { self.apartment = Some(Apartment::new()?); }
        if self.notifier.is_none() {
            windows_registry::CURRENT_USER.create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))?
                .set_string("DisplayName", "B站直播抽奖助手")?;
            self.notifier = Some(ToastNotificationManager::CreateToastNotifierWithId(&APP_ID.into())?);
        }
        let notifier = self.notifier.as_ref().unwrap();
        // 用户或系统策略禁用时不尝试通过其他通道发送。
        if notifier.Setting()? != NotificationSetting::Enabled {
            let _ = events.send(Event::NoticeError("Windows 已禁用此应用的通知，请检查系统通知设置".into()));
            return Ok(false);
        }
        let toast = ToastNotification::CreateToastNotification(&document(request)?)?;
        let target = request.target;
        if !matches!(target, Target::Room(_)) {
            let sender = events.clone();
            toast.Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(move |_, _| {
                let _ = sender.send(Event::Activate(target));
                Ok(())
            }))?;
        }
        let sender = events.clone();
        toast.Failed(&TypedEventHandler::new(move |_, _| {
            let _ = sender.send(Event::NoticeError("Windows 无法显示通知，请检查系统通知设置".into()));
            Ok(())
        }))?;
        notifier.Show(&toast)?;
        if self.active.len() >= 32 {
            if let Some(old) = self.active.pop_front() { let _ = notifier.Hide(&old); }
        }
        self.active.push_back(toast);
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_xml_routes_only_the_bound_room_and_respects_saved_options() -> Result<()> {
        let _apartment = Apartment::new()?;
        let mut request = Request {
            title: "开播 & <提醒>".into(), body: "主播\0😀 </text><audio/> 房间 111".into(),
            target: Target::Room(22), duration: "long".into(), sound: false,
        };
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(xml.contains("activationType=\"protocol\"") && xml.contains("launch=\"https://live.bilibili.com/22\""));
        assert!(xml.contains("duration=\"long\"") && xml.contains("silent=\"true\""));
        assert!(xml.contains("主播😀") && xml.contains("&lt;audio") && !xml.contains("<audio/>"));
        request.target = Target::Room(0);
        assert!(document(&request).is_err());
        request.target = Target::Settings;
        request.sound = true;
        request.duration = "system".into();
        let xml = document(&request)?.GetXml()?.to_string();
        assert!(!xml.contains("launch=") && !xml.contains("duration=") && !xml.contains("<audio"));
        request.duration = "short".into();
        assert!(document(&request)?.GetXml()?.to_string().contains("duration=\"short\""));
        Ok(())
    }
}
