#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
//! Windows 桌面程序入口。
//!
//! 关闭调试断言的构建使用 Windows 图形子系统，启动失败时通过原生消息框反馈。
//!
//! 正常启动时，`ui::run` 加载配置并创建共享视图 `model::View`，再由 GPUI 驱动主窗口。
//! 监控期间，`engine::monitor_rooms` 把发现和开奖结果分别入队，`engine::process_work`
//! 串行更新参与账本。`ledger::Ledger` 先提交数据库，再向视图发布近期记录、仍需跟踪的活动和全库总数。
//! 较早的已结束记录移出内存后仍参与查重和统计。历史页与已结束页复用 `database::HistoryReader::page` 分页读取。
//!
//! 运行动态来自内存日志，`log_archive` 在独立线程处理历史日志的读写。勋章任务由 `medal`
//! 单独调度，`medal_panel` 通过快照展示进度，切换页面时无需重启正在执行的批次。
mod account;
mod api;
mod app_info;
mod backup_bundle;
mod codec;
mod csv_export;
mod database;
mod duration_format;
mod engine;
mod instance;
mod ledger;
mod log_archive;
mod log_db;
mod logging;
mod login;
mod lottery_display;
mod lottery_info;
mod lottery_result;
mod medal;
mod medal_avatar;
mod medal_panel;
mod model;
mod notification;
mod policy;
mod prize_image;
mod record;
mod red_scope;
mod redaction;
mod room_activity;
mod room_filter;
mod room_open;
mod settings;
mod startup;
mod store;
#[cfg(test)]
mod test_http;
mod ui;
mod ui_layout;
mod ui_scroll;
mod webdav;
mod webdav_sync;

use std::process::ExitCode;

// 先建立用户数据目录的进程独占，再将窗口与后台任务的生命周期交给界面事件循环。
fn main() -> ExitCode {
    let home = store::default_dir();
    let preview = std::env::args_os().any(|a| a == "--preview");
    let mut changed = false;
    let locks = database::backups::maintenance::location::open(&home, preview, confirm_location, &mut changed);
    run_startup(
        locks,
        || if preview { Ok(false) } else { backup_bundle::recover_pending(&store::dir()) },
        || ui::run(changed),
        startup_message,
    )
}

fn confirm_location(message: &str) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let body: Vec<_> = message.encode_utf16().chain(Some(0)).collect();
    let title: Vec<_> = "直播抽奖助手 · 数据目录迁移".encode_utf16().chain(Some(0)).collect();
    // 未进入 GPUI 事件循环。关闭、失败或默认选择均不得授权迁移。
    unsafe { MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(),
        MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING) == IDYES }
}

fn run_startup<G>(
    lock: anyhow::Result<Option<G>>,
    recover: impl FnOnce() -> anyhow::Result<bool>,
    run_ui: impl FnOnce() -> anyhow::Result<()>,
    notify: impl FnOnce(&str, bool),
) -> ExitCode {
    // 保留具名守卫直到事件循环结束。若改为 let _，临时句柄会在此语句结束时释放。
    // 目录已被其他实例占用时显示提示，无法建立独占锁时显示错误。两种情况都在读取配置和账本前退出。
    let _instance = match lock {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            notify(
                "已有助手实例正在使用此用户数据目录，请返回已打开的窗口。",
                false,
            );
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            notify(&format!("无法启动：{error:#}"), true);
            return ExitCode::FAILURE;
        }
    };
    // 跨文件导入中断时必须先恢复一致状态，不能先打开配置、日志或任何业务数据库。
    if let Err(error) = recover() {
        notify(
            &format!("未完成的备份导入无法回滚，已阻止启动：{error:#}"),
            true,
        );
        return ExitCode::FAILURE;
    }
    // 启动失败或事件循环退出后返回；上抛的配置、托盘初始化或建窗错误在这里呈现。
    if let Err(error) = run_ui() {
        notify(&format!("无法启动：{error:#}"), true);
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

// 启动阶段同时输出诊断文本和原生提示，图形子系统构建也能向用户反馈失败原因。
fn startup_message(message: &str, error: bool) {
    eprintln!("{message}");
    // 此时主窗口可能还未创建，消息框无需依赖 GPUI 的窗口句柄。
    unsafe {
        // Win32 接收以零结尾的 UTF-16 字符串；两个缓冲区在同步调用期间始终有效。
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let body: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let title: Vec<u16> = "B站直播抽奖助手".encode_utf16().chain(Some(0)).collect();
        MessageBoxW(
            std::ptr::null_mut(),
            body.as_ptr(),
            title.as_ptr(),
            MB_OK
                | if error {
                    MB_ICONERROR
                } else {
                    MB_ICONINFORMATION
                },
        );
    }
}

#[cfg(test)]
mod startup_exit_tests {
    use super::{run_startup, ExitCode};
    use anyhow::anyhow;

    #[test]
    fn lock_error_and_existing_instance_stop_before_recovery() {
        for (lock, expected, is_error) in [
            (Err(anyhow!("lock")), ExitCode::FAILURE, true),
            (Ok(None::<()>), ExitCode::SUCCESS, false),
        ] {
            let mut notice = None;
            let code = run_startup(
                lock,
                || panic!("recovery without lock"),
                || panic!("UI without lock"),
                |_, error| notice = Some(error),
            );
            assert_eq!(code, expected);
            assert_eq!(notice, Some(is_error));
        }
    }

    #[test]
    fn rollback_failure_blocks_ui() {
        let code = run_startup(
            Ok(Some(())),
            || Err(anyhow!("rollback")),
            || panic!("UI after rollback failure"),
            |message, error| assert!(error && message.contains("rollback")),
        );
        assert_eq!(code, ExitCode::FAILURE);
    }

    #[test]
    fn ui_failure_is_not_a_normal_close() {
        for recovered in [false, true] {
            let failed = run_startup(
                Ok(Some(())),
                || Ok(recovered),
                || Err(anyhow!("window")),
                |message, error| assert!(error && message.contains("window")),
            );
            assert_eq!(failed, ExitCode::FAILURE);
            let closed = run_startup(
                Ok(Some(())),
                || Ok(recovered),
                || Ok(()),
                |_, _| panic!("unexpected startup message"),
            );
            assert_eq!(closed, ExitCode::SUCCESS);
        }
    }
}
