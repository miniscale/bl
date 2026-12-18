/// 将秒数转换为适合界面和日志阅读的分秒文本。
/// 不足一分钟直接显示秒数，整分钟省略零秒，超过一小时仍按累计分钟显示。
pub fn format_seconds(seconds: u64) -> String {
    // 只做整数除余，不依赖日期或时区；零值也按不足一分钟的规则显示为秒。
    if seconds < 60 {
        return format!("{seconds} 秒");
    }

    let minutes = seconds / 60;
    let remainder = seconds % 60;
    if remainder == 0 {
        format!("{minutes}分")
    } else {
        format!("{minutes}分{remainder}秒")
    }
}
