//! 只统计本机数据目录的文件元数据。返回给弹窗的快照不含路径、文件名或系统错误。
use super::*;
use crate::database::backups::daily_date;
use jiff::civil::Date;
use std::{fs, io, os::windows::fs::MetadataExt, sync::OnceLock};

const MAX_ENTRIES: usize = 100_000;
const MAX_DEPTH: usize = 32;

// 仅累计文件逻辑长度，未计算簇占用、压缩节省或备份可恢复性；incomplete 表示结果只能作下界参考。
// 手动副本保存文件名时间戳，自动副本保存本地日期，两者独立选最新，不强行比较不同精度的时间。
#[derive(Default)]
struct Usage {
    database: u64,
    logs: u64,
    avatars: u64,
    web: u64,
    exports: u64,
    backups: u64,
    other: u64,
    copies: usize,
    latest_manual: Option<(u64, u64)>,
    latest_daily: Option<(Date, u64)>,
    incomplete: bool,
}

// database::backup 先生成 .partial，成功后才发布 data-<Unix 纳秒>.db。
// 用文件名中的时间排序，移动或还原旧文件不会把它误判为最新备份。
fn backup_stamp(name: &str) -> Option<u64> {
    let stamp = name.strip_prefix("data-")?.strip_suffix(".db")?;
    if !stamp.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stamp.parse().ok()
}

fn size_label(bytes: u64) -> String {
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    for unit in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        value /= 1000.;
        if value < 1000. {
            return format!("{value:.1} {unit}");
        }
    }
    unreachable!()
}

fn linked(meta: &fs::Metadata) -> bool {
    // Windows 目录联接点也可重定向到目录外，统一排除所有重解析点。
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

impl Usage {
    // top 固定为数据根目录下首级名称，depth 是当前文件相对根的层数；嵌套同名库不能冒充主库。
    // 只把 backups 直属、非空且命名正确的已发布副本计入备份，其余文件仍计入“其他”，不漏总量。
    fn add(&mut self, top: &str, depth: usize, name: &str, bytes: u64) {
        let category = match (top, depth) {
            ("data.db" | "data.db-wal" | "data.db-shm" | "data.db-journal", 0) => {
                &mut self.database
            }
            ("logs.db" | "logs.db-wal" | "logs.db-shm" | "logs.db-journal", 0) => &mut self.logs,
            ("avatars" | "live-avatars", _) => &mut self.avatars,
            ("WebLogin", _) => &mut self.web,
            ("exports", _) | ("export-config.json", 0) => &mut self.exports,
            (file, 0) if file.starts_with("export-config-") && file.ends_with(".json") => {
                &mut self.exports
            }
            ("backups", 1) if bytes > 0 => {
                if let Some(stamp) = backup_stamp(name) {
                    self.copies += 1;
                    self.latest_manual = self.latest_manual.max(Some((stamp, bytes)));
                    &mut self.backups
                } else if let Some(day) = daily_date(name) {
                    self.copies += 1;
                    self.latest_daily = self.latest_daily.max(Some((day, bytes)));
                    &mut self.backups
                } else {
                    &mut self.other
                }
            }
            _ => &mut self.other,
        };
        *category = category.saturating_add(bytes);
    }

    // 递归共享同一条目预算，并在每个目录项检查弹窗是否关闭；跳过项保留已有统计并标记不完整。
    // 不跟随重解析点，深度上限防止异常目录树无限展开；单个子目录读失败不会抹掉其他分类结果。
    fn visit(
        &mut self,
        dir: &Path,
        top: Option<&str>,
        depth: usize,
        remaining: &mut usize,
        closed: &impl Fn() -> bool,
    ) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            if *remaining == 0 || closed() {
                self.incomplete = true;
                break;
            }
            *remaining -= 1;
            let Ok(entry) = entry else {
                self.incomplete = true;
                continue;
            };
            // DirEntry::metadata 不跟随符号链接。只处理普通文件及目录。
            let Ok(meta) = entry.metadata() else {
                self.incomplete = true;
                continue;
            };
            let name = entry.file_name();
            let name = name.to_str().unwrap_or("");
            let group = top.unwrap_or(name);
            if linked(&meta) {
                self.incomplete = true;
            } else if meta.is_file() {
                self.add(group, depth, name, meta.len());
            } else if !meta.is_dir()
                || depth >= MAX_DEPTH
                || self
                    .visit(&entry.path(), Some(group), depth + 1, remaining, closed)
                    .is_err()
            {
                self.incomplete = true;
            }
        }
        Ok(())
    }

    // 根目录不存在、不可读或不是普通目录分别报错；内部枚举失败只给固定说明，不向弹窗泄露路径。
    fn scan(root: &Path, closed: impl Fn() -> bool) -> Result<Self, &'static str> {
        let failure = "无法读取数据目录，请检查访问权限。";
        let meta = fs::symlink_metadata(root).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound => "尚未创建本地数据目录。",
            _ => failure,
        })?;
        if linked(&meta) || !meta.is_dir() {
            return Err("数据目录是链接或不是普通目录，已跳过统计。");
        }
        let mut usage = Self::default();
        let mut remaining = MAX_ENTRIES;
        usage
            .visit(root, None, 0, &mut remaining, &closed)
            .map_err(|_| failure)?;
        Ok(usage)
    }

    fn latest_label(&self) -> String {
        if self.copies == 0 {
            return if self.incomplete {
                "已统计的文件中未发现数据库备份。"
            } else {
                "暂无数据库备份，可在「账号与数据」中备份。"
            }
            .into();
        }
        // 自动备份只记录本地日期，和同日的手动备份无法比较创建时刻。
        let prefix = if self.incomplete {
            "已统计的最近"
        } else {
            "最近"
        };
        let mut lines = Vec::new();
        if let Some((day, bytes)) = self.latest_daily {
            lines.push(format!("{prefix}自动备份  {day}  ·  {}", size_label(bytes)));
        }
        if let Some((stamp, bytes)) = self.latest_manual {
            let time = jiff::Timestamp::from_second((stamp / 1_000_000_000) as i64)
                .map(|t| match jiff::tz::TimeZone::try_system() {
                    Ok(zone) => zone
                        .to_datetime(t)
                        .strftime("%Y-%m-%d %H:%M:%S")
                        .to_string(),
                    Err(_) => t.to_string(),
                })
                .unwrap_or_else(|_| "时间未知".into());
            lines.push(format!(
                "{prefix}手动备份  {time}  ·  {}",
                size_label(bytes)
            ));
        }
        lines.join("\n")
    }

    fn body(&self, latest: &str, p: Palette) -> Div {
        let rows = [
            ("记录与勋章数据库", self.database),
            ("日志数据库", self.logs),
            ("头像缓存", self.avatars),
            ("网页登录数据", self.web),
            ("导出文件", self.exports),
            ("数据库备份", self.backups),
            ("配置及其他文件", self.other),
        ];
        let total = rows
            .iter()
            .fold(0u64, |sum, (_, bytes)| sum.saturating_add(*bytes));
        col()
            .gap_2()
            .pr_3()
            .text_sm()
            .text_color(p.ink)
            .child(
                row()
                    .justify_between()
                    .bg(p.soft)
                    .rounded_lg()
                    .p_3()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text(if self.incomplete {
                        "已统计大小"
                    } else {
                        "文件总大小"
                    }))
                    .child(text(size_label(total)).text_color(p.accent)),
            )
            .when(self.incomplete, |d| {
                d.child(
                    text("统计不完整。已跳过链接、无法访问或超出扫描上限的项目。")
                        .text_color(p.amber),
                )
            })
            .children(rows.into_iter().map(|(label, bytes)| {
                row()
                    .id(label)
                    .justify_between()
                    .px_2()
                    .flex_shrink_0()
                    .child(text(label).text_color(p.muted))
                    .child(text(size_label(bytes)))
            }))
            .child(
                col()
                    .gap_1()
                    .border_t_1()
                    .border_color(p.line)
                    .pt_2()
                    .child(
                        text(format!("数据库备份 · {} 份", self.copies))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .children(latest.lines().map(|line| text(line.to_owned())))
                    .child(
                        text("按文件大小估算。备份时间取自文件名，未校验备份内容。")
                            .text_xs()
                            .text_color(p.muted),
                    ),
            )
    }
}

impl LotteryApp {
    // 每次打开独立创建只写一次的结果槽；后台只持弱引用，关闭后尽快停止统计并丢弃迟到结果。
    // 完成回调只请求重绘，实际显示由结果槽决定；扫描不删除、迁移、修复或验证任何文件内容。
    pub(super) fn show_storage(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview || self.exiting {
            return;
        }
        let state = Arc::new(OnceLock::new());
        let target = Arc::downgrade(&state);
        let task = cx.background_executor().spawn(async move {
            // 仅弹窗持有强引用。弹窗已关闭时取消扫描，不把旧结果送给新弹窗。
            if target.strong_count() == 0 {
                return false;
            }
            let data = Usage::scan(&store::dir(), || target.strong_count() == 0).map(|usage| {
                let latest = usage.latest_label();
                (usage, latest)
            });
            if let Some(slot) = target.upgrade() {
                let _ = slot.set(data);
                return true;
            }
            false
        });
        cx.spawn_in(window, async move |_, cx| {
            if task.await {
                let _ = cx.update(|window, _| window.refresh());
            }
        })
        .detach();
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let p = Palette::new(cx);
            let body = match state.get() {
                None => div().child(text("正在统计本地文件大小…").text_color(p.muted)),
                Some(Err(message)) => div().child(text(*message).text_color(p.amber)),
                Some(Ok((usage, latest))) => usage.body(latest, p),
            };
            dialog
                .title("存储占用与备份")
                .width((window.viewport_size().width * 0.9).min(px(520.)))
                .child(dialog_scroll_area(
                    "storage-scroll",
                    &scroll,
                    window.viewport_size().height * 0.55,
                    body,
                ))
                .footer({
                    let footer = row().justify_end().child(
                        Button::new("storage-close")
                            .label("关闭")
                            .on_click(|_, w, cx| w.close_dialog(cx)),
                    );
                    #[cfg(test)]
                    let footer = footer.on_children_prepainted(|bounds, _, _| {
                        if let Some(bounds) = bounds.first() {
                            tests::CLOSE_BOUNDS.set(Some(*bounds));
                        }
                    });
                    footer
                })
        });
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::{backup_stamp, fs, size_label, Usage};
    use gpui_kit::{Bounds, Pixels};
    use std::{
        cell::Cell,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    thread_local! {
        pub(crate) static CLOSE_BOUNDS: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir()
                .join(format!("bili-storage-{}-{stamp}-{id}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn file(&self, name: &str, bytes: usize) {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![0; bytes]).unwrap();
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn usage_includes_sidecars_and_only_published_backups() {
        let dir = TestDir::new();
        for (file, bytes) in [
            ("data.db", 30),
            ("data.db-wal", 7),
            ("data.db-shm", 3),
            ("logs.db", 10),
            ("logs.db-journal", 3),
            ("avatars/1/icon.png", 8),
            ("live-avatars/old.png", 7),
            ("WebLogin/profile/cache", 25),
            ("exports/logs.csv", 12),
            ("export-config.json", 6),
            ("export-config-20261225-204353.json", 7),
            ("backups/data-10000000000.db", 9),
            ("backups/data-9000000000.db", 11),
            ("backups/data-20000000000.partial", 4),
            ("backups/data-30000000000.db", 0),
            ("backups/nested/data-50000000000.db", 3),
            ("backups/private-user.db", 2),
            ("config.backup.json", 7),
            ("session.dpapi", 6),
        ] {
            dir.file(file, bytes);
        }
        let snapshot = Usage::scan(&dir.0, || false).unwrap();
        assert!(!snapshot.incomplete);
        assert_eq!(
            (snapshot.database, snapshot.logs, snapshot.avatars),
            (40, 13, 15)
        );
        assert_eq!(
            (snapshot.web, snapshot.exports, snapshot.other),
            (25, 25, 22)
        );
        assert_eq!((snapshot.copies, snapshot.backups), (2, 20));
        assert_eq!(snapshot.latest_manual, Some((10_000_000_000, 9)));
        let label = snapshot.latest_label();
        assert!(label.contains("9 B") && !label.contains(".db") && !label.contains("private-user"));
    }

    #[test]
    fn daily_and_manual_copies_have_separate_dates_and_a_combined_size() {
        let dir = TestDir::new();
        dir.file("backups/daily-2024-02-29.db", 13);
        dir.file("backups/daily-2024-02-28.db", 7);
        dir.file("backups/daily-2024-02-30.db", 2);
        dir.file("backups/daily-2024-03-01.db", 0);
        dir.file("backups/daily-2024-03-02.partial", 3);
        dir.file("backups/daily-2024-03-03.invalid-42", 4);
        dir.file("backups/nested/daily-2024-03-04.db", 5);
        let daily = Usage::scan(&dir.0, || false).unwrap();
        assert_eq!((daily.copies, daily.backups, daily.other), (2, 20, 14));
        assert_eq!(daily.latest_label(), "最近自动备份  2024-02-29  ·  13 B");
        dir.file("backups/data-10000000000.db", 9);
        let both = Usage::scan(&dir.0, || false).unwrap();
        assert_eq!((both.copies, both.backups, both.other), (3, 29, 14));
        let label = both.latest_label();
        assert!(label.contains(&daily.latest_label()));
        assert!(label.contains("最近手动备份") && label.contains("9 B") && !label.contains(".db"));
    }

    #[test]
    fn missing_empty_and_partial_scans_are_distinct() {
        let dir = TestDir::new();
        let missing = dir.0.join("private-name");
        let error = Usage::scan(&missing, || false).err().unwrap();
        assert!(error.contains("尚未创建") && !error.contains("private-name") && !missing.exists());
        let empty = Usage::scan(&dir.0, || false).unwrap();
        assert!(!empty.incomplete && empty.latest_label().contains("暂无"));
        dir.file("a", 1);
        dir.file("b", 1);
        let mut limited = Usage::default();
        let mut budget = 1;
        limited
            .visit(&dir.0, None, 0, &mut budget, &|| false)
            .unwrap();
        assert!(limited.incomplete && limited.other == 1);
        let canceled = Usage::scan(&dir.0, || true).unwrap();
        assert!(canceled.incomplete && canceled.other == 0);
    }

    #[test]
    fn ignores_linked_root_and_nested_directories() {
        let outside = TestDir::new();
        outside.file("data-42.db", 30);
        let dir = TestDir::new();
        let link = dir.0.join("backups");
        // 未启用开发者模式的普通 Windows 账户可能没有创建符号链接的权限。
        if let Err(err) = std::os::windows::fs::symlink_dir(&outside.0, &link) {
            if err.raw_os_error() == Some(1314) {
                return;
            }
            panic!("无法创建测试链接：{err}");
        }
        assert!(Usage::scan(&link, || false).is_err());
        let snapshot = Usage::scan(&dir.0, || false).unwrap();
        assert!(snapshot.incomplete && snapshot.copies == 0 && snapshot.backups == 0);
    }

    #[test]
    fn malformed_names_and_byte_boundaries() {
        for name in [
            "data-.db",
            "data-+2.db",
            "data-3.partial",
            "data-4.db-wal",
            "data-18446744073709551616.db",
        ] {
            assert_eq!(backup_stamp(name), None);
        }
        assert_eq!(size_label(999), "999 B");
        assert_eq!(size_label(1000), "1.0 KB");
        assert_eq!(size_label(1500 * 1000), "1.5 MB");
        assert_eq!(size_label(u64::MAX), "18.4 EB");
    }
}
