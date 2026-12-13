#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Windows 桌面程序入口。
//!
//! 界面由 GPUI 驱动；监控调度、网络接口、参与账本和勋章任务按模块分离。
//! 发布构建不创建控制台，因此启动失败还需要使用原生消息框反馈。
mod api;
mod codec;
mod database;
mod duration_format;
mod engine;
mod ledger;
mod instance;
mod logging;
mod lottery_display;
mod lottery_info;
mod lottery_result;
mod medal;
mod medal_avatar;
mod medal_panel;
mod model;
mod policy;
mod store;
mod settings;
mod startup;
mod notification;
mod ui_scroll;
mod ui_layout;
mod ui;

fn main() {
    // 句柄在整个事件循环期间存活，任何共享状态读取都必须位于独占之后。
    let _instance = match instance::InstanceGuard::acquire(&store::dir()) {
        Ok(Some(guard)) => guard,
        Ok(None) => { startup_message("已有助手实例正在使用此用户数据目录，请返回已打开的窗口。", false); return; }
        Err(error) => { startup_message(&format!("无法启动：{error:#}"), true); return; }
    };
    // 启动失败或事件循环退出后返回；上抛的配置、托盘初始化或建窗错误在这里呈现。
    if let Err(error) = ui::run() {
        let message = format!("无法启动：{error:#}");
        startup_message(&message, true);
    }
}

fn startup_message(message: &str, error: bool) {
        eprintln!("{message}");
        // 发布程序无控制台，启动失败也必须有可见反馈。
        unsafe {
            // Win32 接收以零结尾的 UTF-16 字符串；两个缓冲区在同步调用期间始终有效。
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            let body: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
            let title: Vec<u16> = "B站直播抽奖助手".encode_utf16().chain(Some(0)).collect();
            MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | if error {MB_ICONERROR} else {MB_ICONINFORMATION});
        }
}
