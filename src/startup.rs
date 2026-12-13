//! 当前 Windows 用户的登录启动项。
use anyhow::{Context, Result};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "B站直播抽奖助手";

/// 将当前可执行文件写入或移除当前用户的 Run 注册表项。
pub fn apply(enabled: bool) -> Result<()> {
    use std::process::Command;

    let key = format!(r"HKCU\{RUN_KEY}");
    let mut command = Command::new("reg.exe");
    if enabled {
        let exe = std::env::current_exe().context("获取软件路径失败")?;
        let value = format!("\"{}\"", exe.display());
        command.args(["add", &key, "/v", VALUE_NAME, "/t", "REG_SZ", "/d", &value, "/f"]);
    } else {
        command.args(["delete", &key, "/v", VALUE_NAME, "/f"]);
    }
    let output = command.output().context("无法启动 Windows 注册表工具 reg.exe")?;
    if output.status.success() {
        return Ok(());
    }
    let message = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    if !enabled && (message.contains("unable to find") || message.contains("找不到") || message.contains("找不到指定的注册表项")) {
        return Ok(());
    }
    anyhow::bail!("更新 Windows 开机启动项失败：{}", message.trim())
}
