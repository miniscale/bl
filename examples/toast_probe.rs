// 临时通知诊断程序：默认会真实创建开始菜单快捷方式并发送 Windows 通知，不是无副作用的单元测试。
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{h, Interface, HSTRING, PCWSTR};
use windows::Data::Xml::Dom::XmlDocument;
use windows::UI::Notifications::{NotificationSetting, ToastNotification, ToastNotificationManager};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PROPVARIANT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SetCurrentProcessExplicitAppUserModelID, ShellLink};

const APP_ID: &str = "BiliLotteryRust.Desktop";

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

// 先通过 COM 写固定的工作区暂存路径，再复制到所选目标；remember 原样传给 IPersistFile::Save。
fn save_shortcut(link: &Path, executable: &Path, remember: bool) -> Result<(), String> {
    if let Some(parent) = link.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let wide_exe = wide(executable.as_os_str());
    let wide_dir = wide(executable.parent().unwrap_or(Path::new("")).as_os_str());
    let staged = Path::new(r"D:\miniscale\Documents\bili-lottery-desktop\target\tmp\probe-staged.lnk");
    let wide_link = wide(staged.as_os_str());
    let wide_description: Vec<u16> = "B站直播抽奖助手".encode_utf16().chain(Some(0)).collect();
    unsafe {
        let shell_link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| format!("CoCreateInstance: {e:?}"))?;
        shell_link.SetPath(PCWSTR(wide_exe.as_ptr())).map_err(|e| format!("SetPath: {e:?}"))?;
        shell_link.SetWorkingDirectory(PCWSTR(wide_dir.as_ptr())).map_err(|e| format!("SetWorkingDirectory: {e:?}"))?;
        shell_link.SetDescription(PCWSTR(wide_description.as_ptr())).map_err(|e| format!("SetDescription: {e:?}"))?;
        shell_link.SetIconLocation(PCWSTR(wide_exe.as_ptr()), 0).map_err(|e| format!("SetIconLocation: {e:?}"))?;
        let store: IPropertyStore = shell_link.cast().map_err(|e| format!("cast IPropertyStore: {e:?}"))?;
        let mut value = PROPVARIANT::from(APP_ID);
        // 属性值包含原生分配的字符串；设置操作返回后先清理内存，再检查设置结果。
        let set = store.SetValue(&PKEY_AppUserModel_ID, &value);
        let _ = PropVariantClear(&mut value);
        set.map_err(|e| format!("SetValue: {e:?}"))?;
        store.Commit().map_err(|e| format!("Commit: {e:?}"))?;
        let file: IPersistFile = shell_link.cast().map_err(|e| format!("cast IPersistFile: {e:?}"))?;
        file.Save(PCWSTR(wide_link.as_ptr()), remember).map_err(|e| format!("Save: {e:?}"))?;
    }
    std::fs::copy(staged, link).map_err(|e| format!("copy to Start Menu: {e:?}"))?;
    let _ = std::fs::remove_file(staged);
    Ok(())
}

// 使用本机硬编码路径写探针和报告；--workspace 只改变快捷方式目标，仍会写探针并发送通知。
fn main() {
    let mut report = String::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let probe_file = Path::new(&appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("bili-rust-write-test.txt");
        match std::fs::write(&probe_file, "write probe") {
            Ok(()) => report.push_str("plain Start Menu write: ok\n"),
            Err(error) => report.push_str(&format!("plain Start Menu write: error {error:?}\n")),
        }
    }
    let _ = std::fs::write(r"D:\miniscale\Documents\bili-lottery-desktop\target\tmp\toast-probe-started.txt", "started");
    let _ = std::fs::write(r"C:\Users\minis\AppData\Local\Temp\bili-toast-probe-started.txt", "started");
    report.push_str(&format!("APPDATA={:?}\n", std::env::var_os("APPDATA")));
    let co = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    // 此诊断程序记录初始化结果后继续尝试，未显式配对 CoUninitialize，最终由进程退出回收。
    report.push_str(&format!("CoInitializeEx: {co:?}\n"));
    match unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(APP_ID)) } {
        Ok(()) => report.push_str("SetCurrentProcessExplicitAppUserModelID: ok\n"),
        Err(error) => report.push_str(&format!("SetCurrentProcessExplicitAppUserModelID: error {error:?}\n")),
    }
    let exe = Path::new(r"D:\miniscale\Documents\bili-lottery-desktop\dist\bili-lottery-desktop.exe");
    let appdata = std::env::var_os("APPDATA").unwrap();
    let lnk = if std::env::args().any(|a| a == "--workspace") {
        Path::new(r"D:\miniscale\Documents\bili-lottery-desktop\target\tmp\app-probe.lnk").to_path_buf()
    } else {
        let name = if std::env::args().any(|a| a == "--ascii") { "bili-native-test.lnk" } else { "B站直播抽奖助手.lnk" };
        Path::new(&appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join(name)
    };
    let remember = !std::env::args().any(|a| a == "--noremember");
    // --notify-only 跳过快捷方式保存；--ascii 使用英文文件名，均不阻止后续真实通知请求。
    if !std::env::args().any(|a| a == "--notify-only") {
        match save_shortcut(&lnk, exe, remember) {
            Ok(()) => report.push_str(&format!("save_shortcut: ok -> {}\n", lnk.display())),
            Err(error) => {
                report.push_str(&format!("save_shortcut: error {error}\n"));
                write_report(&report);
                return;
            }
        }
    } else {
        report.push_str("save_shortcut: skipped\n");
    }
    let notifier = match ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID)) {
        Ok(notifier) => {
            report.push_str("CreateToastNotifierWithId: ok\n");
            notifier
        }
        Err(error) => {
            report.push_str(&format!("CreateToastNotifierWithId: error {error:?}\n"));
            write_report(&report);
            return;
        }
    };
    match notifier.Setting() {
        Ok(setting) => report.push_str(&format!(
            "Setting: {setting:?} enabled={}\n",
            setting == NotificationSetting::Enabled
        )),
        Err(error) => report.push_str(&format!("Setting: error {error:?}\n")),
    }
    let doc = XmlDocument::new().unwrap();
    let root = doc.CreateElement(h!("toast")).unwrap();
    doc.AppendChild(&root).unwrap();
    let visual = doc.CreateElement(h!("visual")).unwrap();
    root.AppendChild(&visual).unwrap();
    let binding = doc.CreateElement(h!("binding")).unwrap();
    binding.SetAttribute(h!("template"), h!("ToastGeneric")).unwrap();
    visual.AppendChild(&binding).unwrap();
    let text = doc.CreateElement(h!("text")).unwrap();
    text.SetInnerText(&HSTRING::from("通知通道诊断测试")).unwrap();
    binding.AppendChild(&text).unwrap();
    let body = doc.CreateElement(h!("text")).unwrap();
    body.SetInnerText(&HSTRING::from("如果你看到这条系统通知，说明原生通知已恢复")).unwrap();
    binding.AppendChild(&body).unwrap();
    match ToastNotification::CreateToastNotification(&doc) {
        Ok(toast) => match notifier.Show(&toast) {
            Ok(()) => report.push_str("CreateToastNotification: ok\nShow: ok\n"),
            Err(error) => report.push_str(&format!("Show: error {error:?}\n")),
        },
        Err(error) => report.push_str(&format!("CreateToastNotification: error {error:?}\n")),
    }
    write_report(&report);
    std::thread::sleep(std::time::Duration::from_secs(2));
}

// 尽力写入工作区和固定用户临时目录，写失败不再中断诊断流程。
fn write_report(report: &str) {
    let path = Path::new(r"D:\miniscale\Documents\bili-lottery-desktop\target\tmp\toast-probe-result.txt");
    if let Ok(mut file) = std::fs::File::create(path) {
        let _ = file.write_all(report.as_bytes());
    }
    let _ = std::fs::write(r"C:\Users\minis\AppData\Local\Temp\bili-toast-probe-result.txt", report);
}
