/// 将秒数转换为适合界面和日志阅读的分秒文本。
pub fn format_seconds(seconds: u64) -> String {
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
