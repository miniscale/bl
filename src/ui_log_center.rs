//! 本地日志查询。表单草稿、已查询的范围和当前页分开保存，翻页和批量操作复用同一范围。
use super::*;
use crate::log_archive::{
    category_label, restore_event, Archive, Deleted, Filter, Page as LogPage, CATEGORIES,
    NETWORK_CATEGORY, WINNERS_CATEGORY,
};
use gpui_kit::component::{
    date_picker::{DatePicker, DatePickerEvent, DatePickerState, DateTime},
    time_field::TimePrecision,
};
use jiff::civil::{Date, Time};
use windows_sys::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    System::Time::{
        SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime, TzSpecificLocalTimeToSystemTime,
    },
};

const PENDING_FILTER: &str = "筛选已修改，点击「查询」或在搜索框按回车更新结果";
const DATE_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const PERIODS: [(&str, i64, i64); 5] = [
    ("今天", 0, 0),
    ("昨天", 1, 1),
    ("近 7 天", 6, 0),
    ("近 30 天", 29, 0),
    ("不限时间", -1, -1),
];

// 两端都按本地日历从今天回推，近七天含今天。负起始偏移表示清空两个日期选择器。
fn period(today: Date, days_back: i64, last: i64) -> (DateTime, DateTime) {
    if days_back < 0 {
        return (DateTime::Single(None), DateTime::Single(None));
    }
    let start = today - jiff::Span::new().days(days_back);
    let end = today - jiff::Span::new().days(last);
    (start.at(0, 0, 0, 0).into(), end.at(23, 59, 59, 0).into())
}

// 分页只带摘要。有请求编号时把归档句柄和行序号交给弹窗，打开详情后再查询该次请求的正文。
fn show_archive_detail(
    entry: &crate::log_archive::Row,
    archive: Option<Archive>,
    window: &mut Window,
    cx: &mut App,
) {
    let (time, message) = data::log_fields(&entry.line);
    let mut detail = format!("{time} · {}\n\n{message}", category_label(&entry.category));
    let lookup = archive
        .filter(|_| entry.request_id.is_some())
        .map(|archive| (archive, entry.seq));
    if entry.category == NETWORK_CATEGORY && lookup.is_none() {
        detail.push_str("\n\n此条日志未保存响应正文。开启「保存响应正文」后可查看后续采集的响应 JSON；是否脱敏取决于采集时的设置。");
    }
    open_log_dialog(
        "历史日志详情",
        detail.into(),
        None,
        None,
        lookup,
        window,
        cx,
    );
}

/// 输入使用和工作台相同的系统本地时间。日期和分钟精度的结束值覆盖该日或该分钟。
fn time_bound(value: &str, end: bool) -> Option<i64> {
    let bytes = value.as_bytes();
    if !matches!(bytes.len(), 10 | 16 | 19) || !value.is_ascii() {
        return None;
    }
    for (index, &byte) in bytes.iter().enumerate() {
        let valid = match index {
            4 | 7 => byte == b'-',
            10 => byte == b' ',
            13 | 16 => byte == b':',
            _ => byte.is_ascii_digit(),
        };
        if !valid {
            return None;
        }
    }
    let local = SYSTEMTIME {
        wYear: value[..4].parse().ok()?,
        wMonth: value[5..7].parse().ok()?,
        wDay: value[8..10].parse().ok()?,
        wHour: value
            .get(11..13)
            .unwrap_or(if end { "23" } else { "00" })
            .parse()
            .ok()?,
        wMinute: value
            .get(14..16)
            .unwrap_or(if end { "59" } else { "00" })
            .parse()
            .ok()?,
        wSecond: value
            .get(17..19)
            .unwrap_or(if end { "59" } else { "00" })
            .parse()
            .ok()?,
        ..Default::default()
    };
    let mut utc = SYSTEMTIME::default();
    let mut check = SYSTEMTIME::default();
    let mut file = FILETIME::default();
    // 空指针选系统时区。所有输出均指向独立栈变量，回转校验拒绝夏令时跳过的时间。
    unsafe {
        if TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) == 0
            || SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut check) == 0
            || SystemTimeToFileTime(&utc, &mut file) == 0
        {
            return None;
        }
    }
    let fields = |v: SYSTEMTIME| (v.wYear, v.wMonth, v.wDay, v.wHour, v.wMinute, v.wSecond);
    if fields(local) != fields(check) {
        return None;
    }
    // FILETIME 自 1601 年起按 100 纳秒计数。先换算成整秒，再扣除到 Unix 纪元的秒差。
    let ticks = (u64::from(file.dwHighDateTime) << 32) | u64::from(file.dwLowDateTime);
    Some((ticks / 10_000_000) as i64 - 11_644_473_600)
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Draft {
    keyword: String,
    from: String,
    to: String,
    category: &'static str,
    previous: bool,
}

impl Draft {
    // 空时间表示该侧不设限，非空但解析失败时必须报错，避免误扩大查询和清理范围。
    fn filter(&self) -> Result<Filter> {
        let from = (!self.from.is_empty())
            .then(|| {
                time_bound(&self.from, false).context("开始时间无效，请重新选择本地日期和时间")
            })
            .transpose()?;
        let to = (!self.to.is_empty())
            .then(|| time_bound(&self.to, true).context("结束时间无效，请重新选择本地日期和时间"))
            .transpose()?;
        ensure!(
            from.zip(to).is_none_or(|(start, end)| start <= end),
            "开始时间不能晚于结束时间"
        );
        Ok(Filter {
            keyword: self.keyword.clone(),
            category: self.category.into(),
            from,
            to,
            previous: self.previous,
            snapshot: None,
        })
    }

    fn description(&self) -> String {
        let start = if self.from.is_empty() {
            "最早"
        } else {
            &self.from
        };
        let end = if self.to.is_empty() {
            "查询时刻"
        } else {
            &self.to
        };
        let category = if self.category.is_empty() {
            "全部类别"
        } else {
            category_label(self.category)
        };
        let runs = if self.previous {
            "仅上次运行"
        } else {
            "所有运行"
        };
        let keyword = if self.keyword.is_empty() {
            "不限关键词".into()
        } else {
            format!("包含「{}」", self.keyword)
        };
        format!("{start} 至 {end} · {runs} · {category} · {keyword}")
    }
}

#[derive(Clone, Copy)]
enum Job {
    Query(usize),
    Locate(u64),
    Export(bool),
    Delete,
}

enum Output {
    Page(LogPage),
    Exported(std::path::PathBuf),
    Deleted(Deleted),
}

fn deletion_feedback(deleted: Deleted) -> (FeedbackKind, String) {
    let message = format!("已清理 {} 条本地日志", deleted.count);
    match deleted.checkpoint_error {
        Some(error) => (
            FeedbackKind::Warning,
            format!("{message}，但数据库整理失败：{error:#}"),
        ),
        None => (FeedbackKind::Info, message),
    }
}

impl Job {
    fn is_query(self) -> bool {
        matches!(self, Self::Query(_) | Self::Locate(_))
    }

    // 新查询和通知定位在提交前已释放旧页，只有复用已提交范围的翻页保留旧列表。
    fn is_page_turn(self, result: &LogPage) -> bool {
        matches!(self, Self::Query(page) if page != result.index && !result.rows.is_empty())
    }

    fn run(self, archive: Archive, filter: Filter, limit: usize) -> Result<Output> {
        match self {
            Self::Locate(id) => archive.locate(id, limit).map(Output::Page),
            Self::Query(page) => {
                let result = archive.query(filter.clone(), page, limit)?;
                // 后台清理会使尾页消失。沿用同一筛选条件和序号上限回到首页，避免把新写入的行混入本次查询。
                if page > 0 && result.rows.is_empty() {
                    return Ok(Output::Page(archive.query(filter, 0, limit)?));
                }
                Ok(Output::Page(result))
            }
            Self::Export(csv) => archive.export(filter, csv).map(Output::Exported),
            Self::Delete => archive
                .delete(filter)
                .context("删除本地日志失败")
                .map(Output::Deleted),
        }
    }
}

struct FilterForm {
    keyword: Entity<InputState>,
    from: Entity<DatePickerState>,
    to: Entity<DatePickerState>,
    category: &'static str,
    previous: bool,
    range_error: Option<String>,
}

/// 运行动态与历史日志各自保存输入草稿。前者筛选内存快照，后者保存已提交的条件和当前查询页。
/// 切换页面可丢弃行数据，保留输入实体，避免重新创建控件时丢失尚未提交的编辑。
pub(crate) struct LogCenter {
    history: FilterForm,
    live: FilterForm,
    live_applied: Draft,
    live_filter: Option<Filter>,
    network_keyword: Entity<InputState>,
    network_filter: Filter,
    live_rows: Vec<LogEntry>,
    pub(in crate::ui) live_focus: Option<u64>,
    pending_location: Option<u64>,
    applied: Option<(Draft, Filter)>,
    result: LogPage,
    scroll: crate::ui_scroll::LazyRows,
    state_scroll: ScrollHandle,
    job: Option<Job>,
    slow_page: bool,
    error: Option<String>,
    status: Option<String>,
    available: bool,
}

impl FilterForm {
    fn new(
        page: Page,
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let keyword =
            cx.new(|cx| InputState::new(window, cx).placeholder("房号、主播、抽奖 ID 或关键词"));
        subscriptions.push(cx.subscribe_in(
            &keyword,
            window,
            move |ui, _, event: &InputEvent, _, cx| {
                if ui.page != page {
                    return;
                }
                match event {
                    InputEvent::PressEnter { .. } => ui.search_logs(cx),
                    InputEvent::Change => cx.notify(),
                    _ => {}
                }
            },
        ));
        let mut picker = |time| {
            cx.new(|cx| {
                DatePickerState::new(window, cx)
                    .time_precision(TimePrecision::Second)
                    .date_format(DATE_FORMAT)
                    .default_time(time)
            })
        };
        let from = picker(Time::midnight());
        let to = picker(jiff::civil::time(23, 59, 59, 0));
        for field in [&from, &to] {
            subscriptions.push(cx.subscribe_in(
                field,
                window,
                move |ui, _, _: &DatePickerEvent, _, cx| {
                    let _ = ui.log_center.form_mut(page).validated(cx);
                    cx.notify();
                },
            ));
        }
        Self {
            keyword,
            from,
            to,
            category: "",
            previous: false,
            range_error: None,
        }
    }

    fn reset(&mut self, window: &mut Window, cx: &mut App) {
        self.reset_to_keyword(String::new(), window, cx);
    }

    fn reset_to_keyword(&mut self, keyword: String, window: &mut Window, cx: &mut App) {
        self.keyword
            .update(cx, |input, cx| input.set_value(keyword, window, cx));
        self.set_period((DateTime::Single(None), DateTime::Single(None)), window, cx);
        self.category = "";
        self.previous = false;
        self.range_error = None;
    }

    fn set_period(&self, (from, to): (DateTime, DateTime), window: &mut Window, cx: &mut App) {
        for (field, value) in [(&self.from, from), (&self.to, to)] {
            field.update(cx, |picker, cx| picker.set_date_time(value, window, cx));
        }
    }

    // 快捷日期和重置不会触发 DatePickerEvent，提交时仍要复核当前表单。
    fn validated(&mut self, cx: &App) -> Option<(Draft, Filter)> {
        let draft = self.draft(cx);
        match draft.filter() {
            Ok(filter) => {
                self.range_error = None;
                Some((draft, filter))
            }
            Err(error) => {
                self.range_error = Some(error.to_string());
                None
            }
        }
    }

    fn draft(&self, cx: &App) -> Draft {
        let read = |field: &Entity<DatePickerState>| {
            field
                .read(cx)
                .date_time()
                .format(DATE_FORMAT)
                .unwrap_or_default()
                .to_string()
        };
        Draft {
            keyword: self.keyword.read(cx).value().trim().to_owned(),
            from: read(&self.from),
            to: read(&self.to),
            category: self.category,
            previous: self.previous,
        }
    }
}

impl LogCenter {
    #[cfg(all(test, feature = "room-records-ui-test"))]
    pub(super) fn room_test_drafts(
        &mut self,
        seed: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<String> {
        if seed {
            self.live
                .keyword
                .update(cx, |s, cx| s.set_value("运行日志未提交草稿", window, cx));
            self.history
                .keyword
                .update(cx, |s, cx| s.set_value("历史日志未提交草稿", window, cx));
            self.live.category = "参与";
            self.history.category = "中奖";
            self.history.previous = true;
        }
        [&self.live, &self.history]
            .into_iter()
            .map(|form| {
                let d = form.draft(cx);
                format!(
                    "{}|{}|{}|{}|{}",
                    d.keyword, d.category, d.previous, d.from, d.to
                )
            })
            .collect()
    }

    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<LotteryApp>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let network_keyword = cx.new(|cx| {
            InputState::new(window, cx).placeholder("搜索接口路径、请求编号、房号或 HTTP 状态")
        });
        subscriptions.push(
            cx.subscribe(&network_keyword, |ui, _, event: &InputEvent, cx| {
                if ui.page == Page::LogNetwork
                    && matches!(event, InputEvent::Change | InputEvent::PressEnter { .. })
                {
                    ui.search_logs(cx);
                }
            }),
        );
        Self {
            history: FilterForm::new(Page::LogArchive, window, cx, subscriptions),
            live: FilterForm::new(Page::LogCenter, window, cx, subscriptions),
            network_keyword,
            network_filter: Filter {
                category: NETWORK_CATEGORY.into(),
                ..Default::default()
            },
            live_applied: Draft::default(),
            live_filter: None,
            live_rows: Vec::new(),
            live_focus: None,
            pending_location: None,
            applied: None,
            result: LogPage::default(),
            scroll: Default::default(),
            state_scroll: ScrollHandle::new(),
            job: None,
            slow_page: false,
            error: None,
            status: None,
            available: false,
        }
    }

    pub(crate) fn busy(&self) -> bool {
        self.job.is_some()
    }

    // 仅影响展示；操作入口仍检查真实的 busy 和表单草稿。
    fn visible_job(&self) -> Option<Job> {
        self.job.filter(|job| !job.is_page_turn(&self.result))
    }

    pub(crate) fn release_page(&mut self) {
        self.result = LogPage::default();
        self.pending_location = None;
        self.scroll = Default::default();
        self.state_scroll = ScrollHandle::new();
        self.slow_page = false;
    }

    fn form_mut(&mut self, page: Page) -> &mut FilterForm {
        if page == Page::LogCenter {
            &mut self.live
        } else {
            &mut self.history
        }
    }

    pub(crate) fn release_live_rows(&mut self) {
        self.live_rows = Vec::new();
        self.live_focus = None;
    }

    // 切页时释放展示副本；网络页与运行动态共用增量列表，但不共用筛选条件。
    pub(crate) fn update_live_rows(
        &mut self,
        page: Page,
        rows: &[LogEntry],
        old_tail: Option<u64>,
    ) {
        let filter = if page == Page::LogNetwork {
            Some(&self.network_filter)
        } else {
            self.live_filter.as_ref()
        };
        if let Some(filter) = filter {
            sync_matches(&mut self.live_rows, rows, filter, old_tail);
        } else {
            self.live_rows.clear();
        }
    }

    // 草稿和上次提交的条件不一致时禁用翻页、导出和清理，防止按钮实际作用于另一组数据。
    fn current(&self, cx: &App) -> bool {
        self.history.range_error.is_none()
            && self
                .applied
                .as_ref()
                .is_some_and(|(draft, _)| *draft == self.history.draft(cx))
    }
}

// 运行动态里的“上次运行”只匹配启动时恢复且仍在内存的行。完整历史需要单独查询归档库。
fn sync_matches(
    out: &mut Vec<LogEntry>,
    rows: &[LogEntry],
    filter: &Filter,
    old_tail: Option<u64>,
) {
    // 布局未变时，仅有旧前缀可能被裁剪、旧末行可能合并，其他旧行无需重新匹配。
    let start = if let (Some(last), Some(first)) = (old_tail, rows.first()) {
        out.drain(..out.partition_point(|r| r.id < first.id));
        out.truncate(out.partition_point(|r| r.id < last));
        rows.partition_point(|r| r.id < last)
    } else {
        out.clear();
        0
    };
    out.extend(
        rows[start..]
            .iter()
            .filter(|row| matches_live(row, filter))
            .cloned(),
    );
}
fn matches_live(entry: &LogEntry, filter: &Filter) -> bool {
    (!filter.previous || entry.restored)
        && (filter.category.is_empty() || entry.event.category() == filter.category)
        && filter.from.is_none_or(|from| entry.timestamp >= from)
        && filter.to.is_none_or(|to| entry.timestamp <= to)
        && entry.matches_keyword(&filter.keyword)
}

impl LotteryApp {
    /// 只有日志中心显示筛选后的行。详情仍从完整快照查找同次请求的其他阶段。
    pub(crate) fn visible_logs(&self) -> &[LogEntry] {
        let center = &self.log_center;
        if self.page == Page::LogNetwork
            || (self.page == Page::LogCenter && center.live_filter.is_some())
        {
            &center.live_rows
        } else {
            &self.logs
        }
    }

    // 校验通过才替换生效条件。空条件直接复用完整列表，无须为每次日志刷新再复制一份。
    fn search_live_logs(&mut self, cx: &mut Context<Self>) {
        let center = &mut self.log_center;
        if self.page == Page::LogNetwork {
            center.network_filter.keyword = center
                .network_keyword
                .read(cx)
                .value()
                .trim()
                .to_ascii_lowercase();
        } else if let Some((draft, mut filter)) = center.live.validated(cx) {
            filter.keyword.make_ascii_lowercase();
            center.live_filter = (draft != Draft::default()).then_some(filter);
            center.live_applied = draft;
        } else {
            cx.notify();
            return;
        }
        center.live_focus = None;
        center.update_live_rows(self.page, &self.logs, None);
        self.log_scroll
            .reset_with_uniform_height(self.visible_logs().len(), log_row_height(&self.config));
        if self.log_following {
            self.log_scroll.scroll_to_end();
        }
        cx.notify();
    }

    fn archive(&self) -> Option<Archive> {
        if self.preview {
            return None;
        }
        self.shared.lock().unwrap().logs.archive()
    }

    pub(crate) fn log_service_status(&mut self, cx: &mut Context<Self>) {
        let archive = self.archive();
        let status = archive.as_ref().and_then(Archive::status);
        let available = archive.is_some();
        if self.log_center.status != status || self.log_center.available != available {
            self.log_center.status = status;
            self.log_center.available = available;
            cx.notify();
        }
    }

    pub(super) fn search_record_logs(
        &mut self,
        id: std::num::NonZeroU64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 查询、导出或清理尚未返回时，不覆盖其条件，也不关闭详情。
        if self.exiting || self.ui_suspended || self.log_center.busy() {
            return;
        }
        window.close_dialog(cx);
        // navigate 会按当前表单从第一页查询，只替换历史日志的条件。
        self.log_center
            .history
            .reset_to_keyword(id.to_string(), window, cx);
        self.navigate(Page::LogArchive, window, cx);
    }

    pub(super) fn locate_notice_log(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // 其他页面会释放展示副本，进页刷新后才能判断目标是否仍保留在内存。
        self.navigate(Page::LogCenter, window, cx);
        if let Ok(index) = self.logs.binary_search_by_key(&id, |row| row.id) {
            let visible = match self.visible_logs().binary_search_by_key(&id, |row| row.id) {
                Ok(visible) => visible,
                Err(_) => {
                    self.log_center.live.reset(window, cx);
                    self.search_live_logs(cx);
                    index
                }
            };
            self.log_following = false;
            self.log_center.live_focus = Some(id);
            self.log_scroll.scroll_to(ListOffset {
                item_ix: visible,
                ..Default::default()
            });
            cx.notify();
            return;
        }
        self.log_center.history.reset(window, cx);
        self.log_center.pending_location = Some(id);
        self.navigate(Page::LogArchive, window, cx);
    }

    pub(crate) fn search_logs(&mut self, cx: &mut Context<Self>) {
        if self.ui_suspended || self.exiting {
            return;
        }
        if matches!(self.page, Page::LogCenter | Page::LogNetwork) {
            return self.search_live_logs(cx);
        }
        if self.page != Page::LogArchive || self.log_center.busy() {
            return;
        }
        self.log_service_status(cx);
        let center = &mut self.log_center;
        center.error = None;
        cx.notify();
        if !center.available {
            center.release_page();
            center.applied = None;
            return;
        }
        // 校验失败时保留上次有效结果和页码。草稿不匹配时禁止翻页和批量操作。
        if let Some(applied) = center.history.validated(cx) {
            let job = center
                .pending_location
                .take()
                .map_or(Job::Query(0), Job::Locate);
            center.release_page();
            center.applied = Some(applied);
            self.run_log_job(job, cx);
        } else if center.result.rows.is_empty() {
            center.applied = None;
        }
    }

    fn run_log_job(&mut self, job: Job, cx: &mut Context<Self>) {
        let center = &self.log_center;
        if self.exiting || self.page != Page::LogArchive || center.busy() || !center.current(cx) {
            return;
        }
        if !job.is_query() && center.result.total == 0 {
            return;
        }
        let Some(archive) = self.archive() else {
            self.log_service_status(cx);
            return;
        };
        let Some((_, filter)) = &center.applied else {
            return;
        };
        let filter = filter.clone();
        let limit = self.config.log_page_size.max(1);
        let turning = job.is_page_turn(&center.result);
        self.log_center.job = Some(job);
        self.log_center.error = None;
        if !turning {
            cx.notify();
        }
        // 同一时刻只允许一个操作，切页也不取消正在落盘的导出或清理。
        let task = cx
            .background_executor()
            .spawn(async move { job.run(archive, filter, limit) });
        cx.spawn(async move |weak, cx| {
            let output = await_page(task, turning, cx, |cx| {
                let _ = weak.update(cx, |ui, cx| {
                    if ui.page == Page::LogArchive
                        && !ui.ui_suspended
                        && !ui.exiting
                        && job.is_page_turn(&ui.log_center.result)
                    {
                        ui.log_center.slow_page = true;
                        cx.notify();
                    }
                });
            })
            .await;
            let _ = weak.update(cx, |ui, cx| {
                let center = &mut ui.log_center;
                center.job = None;
                center.slow_page = false;
                let visible = ui.page == Page::LogArchive && !ui.ui_suspended && !ui.exiting;
                // 旧查询不能覆盖后点击的通知。导出与清理仍要反馈结果，再执行最新定位。
                if visible && job.is_query() && center.pending_location.is_some() {
                    ui.search_logs(cx);
                    return;
                }
                let pending = center.pending_location.take();
                match output {
                    // 隐藏后不再重建已释放的分页数据。导出和清理仍需处理结果并向用户反馈。
                    Ok(Output::Page(..)) if !visible => {
                        // 切到抽奖详情后也要刷新忙碌状态，让关键词查询按钮重新可用。
                        if !ui.ui_suspended && !ui.exiting {
                            cx.notify();
                        }
                        return;
                    }
                    Ok(Output::Page(page)) if matches!(job, Job::Locate(_)) && page.focus.is_none() => {
                        center.applied = None;
                        center.error = Some("未找到通知对应的日志，可能未保存或已清理。点击「查询」查看其他历史日志。".into());
                    }
                    Ok(Output::Page(page)) => {
                        // 固定首次查询的数据库序号，后续操作不纳入同秒新写入的日志。
                        if let Some((_, filter)) = &mut center.applied {
                            filter.snapshot = Some(page.snapshot);
                        }
                        center.result = page;
                        center.scroll = Default::default();
                        if let Some(item_ix) = center.result.focus {
                            center.scroll.prepare(center.result.rows.len(), 1, log_row_height(&ui.config), false);
                            center.scroll.state.scroll_to(ListOffset { item_ix, ..Default::default() });
                        }
                    }
                    Ok(Output::Deleted(deleted)) => {
                        center.release_page();
                        center.applied = None;
                        let (kind, message) = deletion_feedback(deleted);
                        ui.footer.show(kind, message, Instant::now());
                    }
                    Ok(Output::Exported(path)) => {
                        ui.report(Ok(()), format!("日志已导出至 {}", path.display()), cx);
                    }
                    Err(error) if job.is_query() => {
                        center.applied = None;
                        center.release_page();
                        center.error = Some(format!("查询失败，请重试。{error:#}"));
                    }
                    Err(error) => ui.report(Err(error), "", cx),
                }
                // 清理成功会主动释放旧页，操作期间切出再切回也可能没有缓存。此时按当前表单重新查询。
                if visible && !job.is_query() && (pending.is_some() || ui.log_center.result.rows.is_empty()) {
                    ui.log_center.pending_location = pending;
                    ui.search_logs(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 弹窗固定本次确认的筛选条件和序号上限。确认时复核已提交条件，任务入口再核对表单草稿。
    fn confirm_log_cleanup(&self, window: &mut Window, cx: &mut Context<Self>) {
        let center = &self.log_center;
        let Some((draft, filter)) = &center.applied else {
            return;
        };
        let total = center.result.total;
        if total == 0 || center.busy() || !center.current(cx) {
            return;
        }
        let scope = draft.description();
        let filter = filter.clone();
        let owner = cx.weak_entity();
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let owner = owner.clone();
            let filter = filter.clone();
            dialog
                .title("确认清理本地日志？")
                .width((cx.theme().font_size * 30.).min(window.viewport_size().width * 0.9))
                .child(text(format!(
                    "将永久删除所有页中符合以下条件的日志。查询时共匹配 {total} 条，操作无法撤销。"
                )))
                .child(dialog_scroll_area(
                    "cleanup-scope",
                    &scroll,
                    window.viewport_size().height * 0.25,
                    div()
                        .p_3()
                        .rounded_lg()
                        .bg(Palette::new(cx).soft)
                        .text_sm()
                        .child(text(scope.clone())),
                ))
                .child(text("仅清理本地日志库，保留工作台内存动态和抽奖记录。").text_sm())
                .footer(
                    row()
                        .justify_end()
                        .child(
                            Button::new("cancel-log-cleanup")
                                .label("取消")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("confirm-log-cleanup")
                                .danger()
                                .label("确认永久删除")
                                .on_click(move |_, window, cx| {
                                    window.close_dialog(cx);
                                    let _ = owner.update(cx, |ui, cx| {
                                        if ui
                                            .log_center
                                            .applied
                                            .as_ref()
                                            .is_some_and(|(_, current)| current == &filter)
                                        {
                                            ui.run_log_job(Job::Delete, cx);
                                        }
                                    });
                                }),
                        ),
                )
        });
    }

    pub(super) fn focus_log_search(&self, window: &mut Window, cx: &mut Context<Self>) {
        let keyword = if self.page == Page::LogNetwork {
            &self.log_center.network_keyword
        } else if self.page == Page::LogCenter {
            &self.log_center.live.keyword
        } else if self.log_center.available && !self.log_center.busy() {
            &self.log_center.history.keyword
        } else {
            return;
        };
        keyword.read(cx).focus_handle(cx).focus(window, cx);
    }

    fn log_filters(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let page = self.page;
        let live = page == Page::LogCenter;
        let center = if live {
            &self.log_center.live
        } else {
            &self.log_center.history
        };
        let selected = center.category;
        let owner = cx.weak_entity();
        let label = |s: &'static str| {
            if s.is_empty() {
                "全部类别"
            } else {
                category_label(s)
            }
        };
        let category = Button::new("archive-category")
            .small()
            .label(label(selected))
            .when(!selected.is_empty() && !disabled, |b| {
                b.bg(p.tint).text_color(p.accent)
            })
            .accessibility_label(format!("日志类别，当前{}", label(selected)))
            .disabled(disabled)
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, _| {
                for value in std::iter::once("").chain(CATEGORIES.iter().map(|c| c.key)) {
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label(value))
                            .checked(selected == value)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |ui, cx| {
                                    if ui.page == page && (live || !ui.log_center.busy()) {
                                        ui.log_center.form_mut(page).category = value;
                                        ui.search_logs(cx);
                                    }
                                });
                            }),
                    );
                }
                menu.accessibility_label("日志类别")
            });
        let owner = cx.weak_entity();
        let quick = Button::new("archive-period")
            .small()
            .label("快捷日期")
            .dropdown_caret(true)
            .disabled(disabled)
            .tooltip("选择日期范围并立即查询")
            .dropdown_menu(move |mut menu, _, _| {
                for (label, start, end) in PERIODS {
                    let owner = owner.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |ui, cx| {
                            if ui.page != page || (!live && ui.log_center.busy()) {
                                return;
                            }
                            let Ok(today) = crate::model::local_time()[..10].parse::<Date>() else {
                                ui.report(Err(anyhow::anyhow!("无法读取系统日期")), "", cx);
                                return;
                            };
                            ui.log_center.form_mut(page).set_period(
                                period(today, start, end),
                                window,
                                cx,
                            );
                            ui.search_logs(cx);
                        });
                    }));
                }
                menu.accessibility_label("快捷日期")
            });
        // 日期精确到秒，留出完整日期和清除按钮的空间，窄窗口让操作组整体换行。
        let picker = |field: &Entity<DatePickerState>, label: &'static str, name: &'static str| {
            row()
                .gap_1()
                .flex_1()
                .min_w(rems(13.5))
                .child(text(label).text_sm().flex_shrink_0())
                .child(
                    div().flex_1().min_w_0().child(
                        DatePicker::new(field)
                            .small()
                            .placeholder(name)
                            .cleanable(true)
                            .disabled(disabled),
                    ),
                )
        };
        let actions = row()
            .gap_2()
            .ml_auto()
            .flex_shrink_0()
            .child(
                Button::new("archive-reset")
                    .small()
                    .ghost()
                    .label("重置")
                    .disabled(disabled)
                    .on_click(cx.listener(move |ui, _, window, cx| {
                        if ui.page != page || (!live && ui.log_center.busy()) {
                            return;
                        }
                        ui.log_center.form_mut(page).reset(window, cx);
                        ui.search_logs(cx);
                    })),
            )
            .child(
                Button::new("archive-query")
                    .small()
                    .primary()
                    .label("查询")
                    .icon(IconName::Search)
                    .tooltip("按本地时间查询，包含结束时刻。日期可调整到秒，留空不限。")
                    .disabled(disabled)
                    .on_click(cx.listener(|ui, _, _, cx| ui.search_logs(cx))),
            );
        let dates = row()
            .gap_2()
            .flex_wrap()
            .child(picker(&center.from, "从", "开始时间"))
            .child(picker(&center.to, "至", "结束时间"))
            .child(actions);
        #[cfg(test)]
        let dates = dates.on_children_prepainted(|cells, _, _| tests::DATE_CELLS.set(cells));
        let keyword = div().flex_1().min_w(rems(13.)).child(
            Input::new(&center.keyword)
                .small()
                .prefix(icon(IconName::Search))
                .aria_label("搜索房号、主播、抽奖 ID 或关键词")
                .cleanable(true)
                .disabled(disabled),
        );
        #[cfg(test)]
        let keyword = keyword.on_children_prepainted(|cells, _, _| {
            if tests::LOG_SEARCH_TEST_ACTIVE.get() {
                tests::LOG_SEARCH_INPUT.set(cells.first().copied());
            }
        });
        card(p)
            .gap_2()
            .p_3()
            // 右侧与列表正文对齐：列表外框 0.25rem，加独立滚动条区 0.75rem。
            .pr_4()
            .flex_shrink_0()
            .child(
                row()
                    .gap_2()
                    .flex_wrap()
                    .child(keyword)
                    .child(category)
                    .child(quick)
                    .child(
                        Button::new("archive-previous")
                            .small()
                            .ghost()
                            .toggled(center.previous)
                            .label("上次运行")
                            .when(center.previous && !disabled, |b| {
                                b.bg(p.tint).text_color(p.accent)
                            })
                            .tooltip(if live {
                                "只看启动时恢复且仍保留的上次运行动态，再次点击查看全部动态"
                            } else {
                                "只看上次运行的日志，再次点击恢复所有运行"
                            })
                            .disabled(disabled)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                if ui.page != page || (!live && ui.log_center.busy()) {
                                    return;
                                }
                                let form = ui.log_center.form_mut(page);
                                form.previous = !form.previous;
                                ui.search_logs(cx);
                            })),
                    ),
            )
            .child(dates)
    }

    fn log_actions(&self, disabled: bool, cx: &mut Context<Self>) -> Div {
        let center = &self.log_center;
        let page = center.result.index;
        let pages = center
            .result
            .total
            .div_ceil(self.config.log_page_size.max(1));
        let export = |csv| {
            Button::new(if csv { "archive-csv" } else { "archive-txt" })
                .small()
                .label(if csv { "导出 CSV" } else { "导出 TXT" })
                .tooltip("导出所有页中符合查询条件的日志，不含响应正文")
                .disabled(disabled)
                .on_click(cx.listener(move |ui, _, _, cx| ui.run_log_job(Job::Export(csv), cx)))
        };
        row()
            .gap_2()
            .flex_wrap()
            .flex_shrink_0()
            .child(
                row()
                    .gap_1()
                    .flex_shrink_0()
                    .child(export(false))
                    .child(export(true)),
            )
            .child(
                Button::new("archive-delete")
                    .small()
                    .danger()
                    .outline()
                    .label("按筛选清理")
                    .tooltip("删除所有页的匹配日志，将再次确认")
                    .disabled(disabled)
                    .on_click(cx.listener(|ui, _, window, cx| ui.confirm_log_cleanup(window, cx))),
            )
            .child(
                row()
                    .ml_auto()
                    .gap_1()
                    .child(
                        Button::new("archive-prev")
                            .small()
                            .ghost()
                            .label("上一页")
                            .disabled(disabled || page == 0)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.run_log_job(Job::Query(page.saturating_sub(1)), cx)
                            })),
                    )
                    .child(
                        text(if pages == 0 {
                            "— / —".to_owned()
                        } else {
                            format!("{} / {pages}", page + 1)
                        })
                        .text_xs()
                        .whitespace_nowrap(),
                    )
                    .child(
                        Button::new("archive-next")
                            .small()
                            .ghost()
                            .label("下一页")
                            .disabled(disabled || page + 1 >= pages)
                            .on_click(cx.listener(move |ui, _, _, cx| {
                                ui.run_log_job(Job::Query(page + 1), cx)
                            })),
                    ),
            )
    }

    fn archived_rows(&mut self, p: Palette, cx: &Context<Self>) -> Div {
        let archive = self.archive();
        let center = &mut self.log_center;
        let placeholder = if !center.available {
            Some(if self.preview {
                "示例预览不会读取本地日志。可切换到「运行动态」查看示例。"
            } else {
                "本地日志服务未启动，暂时无法查询。可切换到「运行动态」查看最近的消息。"
            })
        } else if let Some(error) = &center.error {
            Some(error.as_str())
        } else if center.visible_job().is_some_and(Job::is_query) {
            Some("正在查询本地日志…")
        } else if center.result.rows.is_empty() {
            Some(match center.job {
                Some(Job::Export(_)) => "正在导出日志，完成后会重新加载列表。",
                Some(Job::Delete) => "正在清理日志，完成后会重新加载列表。",
                _ if center.history.range_error.is_some() => "请调整日期范围后重新查询。",
                _ if !center.current(cx) => "点击「查询」查看当前筛选条件下的历史日志。",
                _ if center.result.count == 0 && !self.config.log_persist => {
                    "本地日志库为空。可在「偏好设置 → 日志 → 保留与显示」开启「保存运行日志」。"
                }
                _ if center.result.count == 0 => {
                    "暂无已保存的日志。有新的运行动态后，请点击「查询」刷新。"
                }
                _ if center.history.previous => {
                    "没有匹配的上次运行日志。可取消「上次运行」或重置筛选。"
                }
                _ => "没有匹配的日志。可调整时间、关键词或类别，或重置筛选。",
            })
        } else {
            None
        };
        let panel = list_frame(col(), p).flex_1().min_h_0();
        if let Some(message) = placeholder {
            return panel
                .child(scroll_area(
                    "archive-state",
                    &center.state_scroll,
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(if center.error.is_some() {
                            p.danger
                        } else {
                            p.muted
                        })
                        .child(text(message.to_owned())),
                ))
                .child(list_corner_mask(p));
        }
        let row_height = log_row_height(&self.config);
        center
            .scroll
            .prepare(center.result.rows.len(), 1, row_height, false);
        let owner = cx.entity();
        let list = center.scroll.render(move |index, window, cx| {
            let center = &owner.read(cx).log_center;
            let Some(entry) = center.result.rows.get(index) else {
                return div().into_any_element();
            };
            let mut selected = entry.clone();
            if let std::borrow::Cow::Owned(line) =
                data::display_log(&entry.line, &owner.read(cx).shared)
            {
                selected.line = line;
            }
            let selected = Rc::new(selected);
            let (time, message) = data::log_fields(&selected.line);
            // 开奖名单可能跨多行，列表仅取首行。详情使用完整的展示副本，不改写原始检索文本。
            let message = if entry.category == WINNERS_CATEGORY {
                message.lines().next().unwrap_or_default()
            } else {
                message
            };
            let detail = selected.clone();
            let archive = archive.clone();
            let open = move |window: &mut Window, cx: &mut App| {
                show_archive_detail(&detail, archive.clone(), window, cx)
            };
            let category = category_label(&entry.category);
            let tone = match restore_event(&entry.category) {
                LogEvent::Win | LogEvent::Join => p.green,
                LogEvent::Winners => p.purple,
                LogEvent::Always => p.danger,
                LogEvent::Skipped => p.amber,
                LogEvent::Discovery | LogEvent::Medal => p.accent,
                _ => p.muted,
            };
            let item = row()
                .when(center.result.focus == Some(index), |row| row.bg(p.tint))
                .w_full()
                .min_w_0()
                .min_h(row_height)
                .flex_shrink_0()
                .px_4()
                .py_1()
                .border_b_1()
                .border_color(p.line)
                .child(
                    div()
                        .w(rems(8.75))
                        .flex_shrink_0()
                        .text_color(p.muted)
                        .text_xs()
                        .child(text(time.to_owned())),
                )
                .child(badge(category.to_owned(), tone, p))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .child(text(message.to_owned()).line_clamp(2)),
                );
            let action = format!("查看 {time} {category}日志详情");
            let button = Button::new(("archive-details", index))
                .small()
                .ghost()
                .label("详情")
                .accessibility_label(action.clone())
                .tooltip("查看并复制已保存的日志，按 Esc 关闭");
            #[cfg(test)]
            let item = item.on_children_prepainted(move |cells, _, _| {
                if index < 2 {
                    tests::ROW_CELLS.with_borrow_mut(|rows| rows[index] = cells);
                }
            });
            let item = owner
                .read(cx)
                .detail_focus
                .row(item.id(("archive-row", index)), window, cx);
            log_detail_row(item, p, action, button, open).into_any_element()
        });
        panel
            .child(crate::ui_scroll::with_vertical_scrollbar(
                "archive-results",
                "archive-scrollbar",
                &center.scroll.state,
                list,
            ))
            .when(center.slow_page, |panel| {
                panel.child(page_progress("翻页中…", p))
            })
            .child(list_corner_mask(p))
    }

    pub(super) fn log_center_view(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let tab = |page, label: &'static str| {
            let selected = self.page == page;
            p.segment(Button::new(("log-tab", page as usize)), selected)
                .icon(match page {
                    Page::LogCenter => IconName::Activity,
                    Page::LogNetwork => IconName::Radio,
                    _ => IconName::Clock,
                })
                .label(label)
                .on_click(cx.listener(move |ui, _, window, cx| {
                    if ui.page != page {
                        ui.navigate(page, window, cx);
                    }
                }))
        };
        // 与其他页面的分段切换器保持同一外观：容器描边、内边距和选中项的强调色。
        let tabs = p
            .segment_bar()
            .flex_shrink_0()
            .flex_wrap()
            .child(tab(Page::LogCenter, "运行动态"))
            .child(tab(Page::LogNetwork, "网络请求").tooltip("查看监控和勋章任务的接口请求与响应"))
            .child(tab(Page::LogArchive, "历史日志").tooltip("查询、导出或清理本地已保存的日志"));
        let header = |status: String| {
            row()
                .gap_2()
                .flex_shrink_0()
                .flex_wrap()
                .child(tabs)
                .child(text(status).ml_auto().text_xs().text_color(p.muted))
        };
        let view = col().size_full().min_h_0().gap_2();
        if self.page == Page::LogNetwork {
            let center = &self.log_center;
            let panel = list_frame(col(), p).flex_1().min_h_0();
            let panel = if center.live_rows.is_empty() {
                let message = if !center.network_filter.keyword.is_empty() {
                    "没有匹配的网络日志。试试清空搜索框。"
                } else {
                    "暂无网络日志。监控或勋章任务产生的已开启诊断会自动显示在这里。"
                };
                panel.child(
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(p.muted)
                        .child(text(message)),
                )
            } else {
                panel.child(self.logs(p, cx))
            };
            let search = row()
                .flex_wrap()
                .child(
                    div().flex_1().min_w(rems(13.)).child(
                        Input::new(&center.network_keyword)
                            .small()
                            .prefix(icon(IconName::Search))
                            .aria_label("搜索网络请求")
                            .cleanable(true)
                            .disabled(self.exiting),
                    ),
                )
                .child(
                    Button::new("network-log-settings")
                        .small()
                        .icon(IconName::Settings2)
                        .label("网络诊断设置")
                        .disabled(self.exiting)
                        .on_click(cx.listener(|ui, _, window, cx| {
                            ui.reset_setting_search(window, cx);
                            ui.setting_group = "日志";
                            ui.log_section = "网络诊断";
                            ui.navigate(Page::Settings, window, cx);
                        })),
                );
            let filters = card(p)
                .p_3()
                .gap_2()
                .flex_shrink_0()
                .child(search)
                .when_some(network_hint(&self.config), |view, hint| {
                    view.child(text(hint).text_xs().text_color(p.amber).flex_shrink_0())
                });
            return view
                .child(
                    header(format!("{} 条日志", center.live_rows.len()))
                        .child(self.log_follow_control(p, cx)),
                )
                .child(filters)
                .child(panel.child(list_corner_mask(p)));
        }
        if self.page == Page::LogCenter {
            let center = &self.log_center;
            let retained = format!("已保留 {} / {} 条", self.logs.len(), self.config.log_limit);
            let count = if center.live_filter.is_some() {
                format!("匹配 {} 条 · {retained}", self.visible_logs().len())
            } else {
                retained
            };
            let hint = if let Some(error) = &center.live.range_error {
                Some((format!("{error}，仍按原条件显示动态"), p.danger))
            } else if center.live.draft(cx) != center.live_applied {
                Some((PENDING_FILTER.to_owned(), p.muted))
            } else {
                None
            };
            let panel = list_frame(col(), p).flex_1().min_h_0();
            let panel = if center.live_filter.is_some() && center.live_rows.is_empty() {
                let message = if center.live_applied.previous {
                    "没有匹配的上次运行动态。这里只显示启动时恢复且仍保留的记录，可到「历史日志」查询。"
                } else {
                    "暂无匹配的运行动态。可调整或重置筛选，新的匹配动态会自动显示。"
                };
                panel.child(scroll_area(
                    "live-state",
                    &center.state_scroll,
                    div()
                        .p_4()
                        .text_sm()
                        .text_color(p.muted)
                        .child(text(message)),
                ))
            } else {
                panel.child(self.logs(p, cx))
            };
            return view
                .child(header(count).child(self.log_follow_control(p, cx)))
                .child(self.log_filters(self.exiting, cx))
                .when_some(hint, |view, (message, color)| {
                    view.child(text(message).text_xs().text_color(color).flex_shrink_0())
                })
                .child(panel.child(list_corner_mask(p)));
        }
        let center = &self.log_center;
        let visible_job = center.visible_job();
        let disabled = self.exiting || visible_job.is_some() || !center.available;
        let current = center.current(cx);
        let can_act = !disabled && current && center.result.total > 0;
        let status = match visible_job {
            Some(Job::Locate(_)) => "正在定位日志…".into(),
            Some(Job::Query(_)) => "查询中…".into(),
            Some(Job::Export(_)) => "正在导出所有匹配日志…".into(),
            Some(Job::Delete) => "正在清理匹配日志…".into(),
            None if !center.available && self.preview => "示例预览".into(),
            None if !center.available => "日志服务不可用".into(),
            None if center.history.range_error.is_some() => if center.result.rows.is_empty() {
                "筛选未生效"
            } else {
                "仍显示上次查询结果"
            }
            .into(),
            None if center.error.is_some() => "请检查下方提示后重新查询".into(),
            None if !current => PENDING_FILTER.into(),
            None => format!(
                "匹配 {} 条 · 库中 {} 条 · 占用 {}",
                center.result.total,
                center.result.count,
                disk_size(center.result.bytes)
            ),
        };
        let warning = center.status.clone().or_else(|| {
            if !center.available {
                return None;
            }
            archive_warning(&self.config, center.history.category).map(str::to_owned)
        });
        view.child(header(status))
            .when_some(warning, |view, message| {
                view.child(
                    text(message.clone())
                        .text_xs()
                        .text_color(p.amber)
                        .truncate()
                        .flex_shrink_0()
                        .tooltip(move |window, cx| Tooltip::new(message.clone()).build(window, cx)),
                )
            })
            .child(self.log_filters(disabled, cx))
            .when_some(
                center.history.range_error.as_ref().filter(|_| !disabled),
                |view, error| {
                    view.child(
                        text(error.clone())
                            .text_xs()
                            .text_color(p.danger)
                            .flex_shrink_0(),
                    )
                },
            )
            .child(self.log_actions(!can_act, cx))
            .child(self.archived_rows(p, cx))
    }
}

fn network_hint(cfg: &Config) -> Option<&'static str> {
    if cfg.log_level != "all" {
        Some("请在网络诊断设置中将详细程度改为「全部」，开启「输出网络请求日志」并保存。")
    } else if !cfg.log_requests {
        Some("请求日志未开启。请在网络诊断设置中开启「输出网络请求日志」并保存。")
    } else if !(cfg.log_network_poll || cfg.log_network_result || cfg.log_network_write) {
        Some("请在网络诊断设置中至少开启一种请求用途并保存。")
    } else if !cfg.log_request_end {
        Some("开启「请求响应状态」并保存，即可查看 HTTP 状态、耗时和连接错误。")
    } else {
        None
    }
}

fn archive_warning(cfg: &Config, category: &str) -> Option<&'static str> {
    if !cfg.log_persist {
        return Some("已关闭日志保存。新消息请看「运行动态」。");
    }
    if category == WINNERS_CATEGORY && !LogEvent::Winners.enabled(cfg) {
        return Some("当前不记录新名单。请在「偏好设置 → 日志」选择「常规以上」或「全部」，并开启「输出常规运行日志」和「记录开奖名单」。");
    }
    if !matches!(category, "" | NETWORK_CATEGORY) {
        return None;
    }
    // 各用途与各阶段的开关独立，和实际记录逻辑共用 enabled 判断。
    use crate::logging::RequestKind;
    let network = [RequestKind::Poll, RequestKind::Result, RequestKind::Write]
        .into_iter()
        .any(|kind| {
            [
                LogEvent::Queue(kind),
                LogEvent::Start(kind),
                LogEvent::End(kind),
                LogEvent::Response(kind),
            ]
            .into_iter()
            .any(|event| event.enabled(cfg))
        });
    if category == NETWORK_CATEGORY && !network {
        Some("当前不记录新网络诊断。请在「偏好设置 → 日志」选择「全部」，并开启所需的网络诊断项。")
    } else if network && !cfg.log_network_persist {
        Some("网络诊断未开启保存。最近的诊断请看「运行动态」。")
    } else {
        None
    }
}

fn disk_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MiB", bytes as f64 / (1024. * 1024.))
    }
}

#[cfg(test)]
mod tests {
    use super::{time_bound, Draft, Filter};
    use gpui_kit::{Bounds, Pixels};
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static DATE_CELLS: RefCell<Vec<Bounds<Pixels>>> = const { RefCell::new(Vec::new()) };
        pub(super) static LOG_SEARCH_TEST_ACTIVE: Cell<bool> = const { Cell::new(false) };
        pub(super) static LOG_SEARCH_INPUT: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
        pub(super) static ROW_CELLS: RefCell<[Vec<Bounds<Pixels>>; 2]> = const {
            RefCell::new([Vec::new(), Vec::new()])
        };
    }

    #[test]
    fn archive_preserves_only_page_turns_with_visible_rows() {
        use super::{Job, LogPage};
        let mut result = LogPage {
            index: 1,
            total: 61,
            rows: vec![crate::log_archive::Row::default()],
            ..Default::default()
        };
        assert!(Job::Query(0).is_page_turn(&result));
        assert!(Job::Query(2).is_page_turn(&result));
        for job in [
            Job::Query(1),
            Job::Locate(1),
            Job::Export(true),
            Job::Delete,
        ] {
            assert!(!job.is_page_turn(&result));
        }
        // 首次、换筛选及切出后再进入都没有可延用的展示副本。
        result.rows.clear();
        assert!(!Job::Query(0).is_page_turn(&result));
        assert!(!Job::Query(2).is_page_turn(&LogPage::default()));
    }

    #[test]
    fn cleanup_feedback_keeps_committed_count_in_checkpoint_warning() {
        use super::{deletion_feedback, Deleted, FeedbackKind};
        let (kind, message) = deletion_feedback(Deleted {
            count: 3,
            checkpoint_error: None,
        });
        assert!(kind == FeedbackKind::Info);
        assert_eq!(message, "已清理 3 条本地日志");
        let (kind, message) = deletion_feedback(Deleted {
            count: 2,
            checkpoint_error: Some(anyhow::anyhow!("磁盘异常")),
        });
        assert!(kind == FeedbackKind::Warning);
        assert!(message.contains("已清理 2 条本地日志") && message.contains("整理失败：磁盘异常"));
    }

    #[test]
    fn archive_warning_respects_category_and_enabled_network_events() {
        let mut cfg = super::Config {
            log_level: "all".into(),
            log_persist: true,
            log_network_persist: false,
            log_network_poll: true,
            log_requests: true,
            log_request_start: true,
            log_request_end: false,
            log_queue: false,
            log_responses: false,
            ..Default::default()
        };
        assert!(super::archive_warning(&cfg, "")
            .unwrap()
            .contains("未开启保存"));
        assert_eq!(super::archive_warning(&cfg, "中奖"), None);
        cfg.log_request_start = false;
        assert_eq!(super::archive_warning(&cfg, ""), None);
        assert!(super::archive_warning(&cfg, "网络")
            .unwrap()
            .contains("不记录"));
        cfg.log_responses = true;
        cfg.log_network_persist = true;
        assert_eq!(super::archive_warning(&cfg, "网络"), None);
        cfg.log_persist = false;
        assert!(super::archive_warning(&cfg, "网络")
            .unwrap()
            .contains("已关闭日志保存"));
    }

    #[test]
    fn log_center_entry_opens_history_from_dashboard() {
        use super::Page;
        assert!(Page::Dashboard.log_center_entry() == Page::LogArchive);
        assert!(Page::Settings.log_center_entry() == Page::LogCenter);
        assert!(Page::LogArchive.log_center_entry() == Page::LogCenter);
    }

    fn check_detail_scroll(window: &mut gpui_kit::Window, cx: &mut gpui_kit::App, long: bool) {
        use gpui_kit::{point, px};
        let scroll = crate::ui_scroll::DIALOG_SCROLL.take().unwrap();
        let bounds = scroll.bounds();
        let limit = window.viewport_size().height * 0.55;
        eprintln!(
            "long={long} bounds={bounds:?} limit={limit:?} max={:?}",
            scroll.max_offset()
        );
        assert!(bounds.size.height > px(0.) && bounds.size.height <= limit + px(1.));
        assert_eq!(scroll.offset().y, px(0.));
        if !long {
            assert!(bounds.size.height < limit);
            assert_eq!(scroll.max_offset().y, px(0.));
            return;
        }
        assert!(scroll.max_offset().y > px(0.));
        // 轨道位于正文外；先悬停唤出自动隐藏的滚动条，再点轨道底部。
        let right = bounds.right() + window.rem_size() * crate::ui_scroll::GUTTER_REM;
        let position = point(
            right - crate::ui_scroll::TRACK_WIDTH * 0.5,
            bounds.bottom() - px(8.),
        );
        assert!(position.x > bounds.right());
        window.dispatch_event(
            gpui_kit::PlatformInput::MouseMove(gpui_kit::MouseMoveEvent {
                position,
                ..Default::default()
            }),
            cx,
        );
        window.refresh();
        window.draw(cx).clear(cx);
        click(window, cx, position);
        assert!(scroll.offset().y < px(0.));
    }

    fn click(
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
        position: gpui_kit::Point<Pixels>,
    ) {
        use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
        let button = MouseButton::Left;
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button,
                click_count: 1,
                ..Default::default()
            }),
            cx,
        );
        window.refresh();
        window.draw(cx).clear(cx);
    }

    // 不 glob 导入父模块：GPUI 的 test 宏会覆盖 Rust 内置 #[test] 并递归展开。
    #[test]
    #[ignore = "需 Windows 图形环境；临时日志库，实际查询/点击/异步详情/复制/滚轮/Esc"]
    fn hidden_lottery_network_history_search_and_detail_at_minimum_viewport() {
        use super::{LotteryApp, Page};
        use crate::ui::view::{
            LOG_TEST_ACTIONS, LOG_TEST_ACTUAL_VIEWPORT, LOG_TEST_DETAIL, LOG_TEST_RESPONSE,
        };
        use crate::{
            log_archive::tests::Temp,
            logging::{LogEvent, RequestInfo, RequestKind, RequestLookup, ResponseBody},
            model::Config,
        };
        use gpui_kit::component::{Theme, ThemeMode, WindowExt as _};
        use gpui_kit::{
            point, px, size, AppContext, Focusable, KeyDownEvent, Keystroke, PlatformInput,
            ScrollDelta, ScrollEvent, WindowBounds, WindowOptions,
        };
        use std::{cell::Cell, rc::Rc, time::Duration};
        struct RestoreHooks;
        impl Drop for RestoreHooks {
            fn drop(&mut self) {
                LOG_TEST_ACTUAL_VIEWPORT.set(false);
                LOG_TEST_RESPONSE.set(None);
                LOG_TEST_DETAIL.set(String::new());
                LOG_TEST_ACTIONS.set(Vec::new());
                LOG_SEARCH_TEST_ACTIVE.set(false);
                LOG_SEARCH_INPUT.set(None);
            }
        }
        let _restore = RestoreHooks;
        LOG_SEARCH_TEST_ACTIVE.set(true);
        LOG_SEARCH_INPUT.set(None);
        let temp = Temp::new().unwrap();
        let cfg = Config {
            ui_font_size: 18,
            log_level: "all".into(),
            log_requests: true,
            log_responses: true,
            log_response_summary: false,
            log_persist: true,
            log_network_persist: true,
            log_response_persist: true,
            log_restore: false,
            auto_start_monitor: false,
            notifications_enabled: false,
            ..Default::default()
        };
        let (shared, _worker, archive) = temp.launch(cfg.clone()).unwrap();
        let request = RequestInfo {
            id: 292,
            kind: RequestKind::Write,
            encoding: "POST · 表单",
            fields: 8,
            endpoint: Some("/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw"),
            lookup: RequestLookup {
                room_id: Some(41682),
                lottery_id: Some(29212676),
            },
        };
        let request_template = "POST https://api.live.bilibili.com/xlive/lottery-interface/v1/popularityRedPocket/RedPocketDraw\nCookie: [已隐藏]\n--data-urlencode 'room_id=[已隐藏]'";
        let sample = serde_json::json!({"code":0,"data":{"list":vec!["异步读取的红包回执"; 500],"token":"never-gui"}});
        let body = ResponseBody::sanitized(&sample);
        {
            let mut view = shared.lock().unwrap();
            view.event_with_request_template(
                LogEvent::Start(request.kind),
                Some(request),
                Some(request_template.into()),
                |_| "POST 红包参与 · 准备请求",
            );
            view.event_with_request(LogEvent::End(request.kind), Some(request), |_| {
                "红包参与 · HTTP 200"
            });
            view.log_response(request, Some(body.clone()), |_| {
                "红包参与 · 业务码 0".into()
            });
        }
        assert_eq!(
            archive
                .query(
                    Filter {
                        keyword: "29212676".into(),
                        ..Default::default()
                    },
                    0,
                    50
                )
                .unwrap()
                .total,
            3
        );
        let archived = archive
            .query(
                Filter {
                    keyword: "29212676".into(),
                    ..Default::default()
                },
                0,
                50,
            )
            .unwrap();
        let status_seq = archived
            .rows
            .iter()
            .find(|row| row.line.contains("HTTP 200"))
            .unwrap()
            .seq;
        assert_eq!(
            archive.request_template(status_seq).unwrap().as_deref(),
            Some(request_template)
        );
        let completed = Rc::new(Cell::new(0));
        let checked = completed.clone();
        let finished = Rc::new(Cell::new(false));
        let task_finished = finished.clone();
        let outcome = Rc::new(RefCell::new(None::<String>));
        let report = outcome.clone();
        LOG_TEST_ACTUAL_VIEWPORT.set(true);
        gpui_kit::application()
            .with_assets(gpui_kit::assets::AllAssets)
            .run(move |cx| {
                gpui_kit::init(cx);
                let previous_clipboard = cx.read_from_clipboard();
                cx.spawn(async move |cx| {
                    let mut opened = None;
                    let result: anyhow::Result<()> = async {
                        let options = WindowOptions {
                            show: false,
                            focus: false,
                            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                                point(px(0.), px(0.)),
                                size(px(960.), px(640.)),
                            ))),
                            ..Default::default()
                        };
                        let (handle, app) = cx
                            .update(|cx| {
                                gpui_kit::open_window(options, cx, move |window, cx| {
                                    cx.new(|cx| {
                                        let mut ui = LotteryApp::new(
                                            cfg, shared, None, true, None, window, cx,
                                        );
                                        ui.native = None;
                                        ui.preview = false;
                                        ui
                                    })
                                })
                            })
                            .await?;
                        opened = Some(handle);
                        handle
                            .update(cx, |_, window, _| window.resize(size(px(960.), px(640.))))?;
                        cx.background_executor()
                            .timer(Duration::from_millis(80))
                            .await;
                        for theme in [ThemeMode::Light, ThemeMode::Dark] {
                            handle.update(cx, |_, window, cx| {
                                window.bounds_changed(cx);
                                anyhow::ensure!(
                                    window.viewport_size().width >= px(950.)
                                        && window.viewport_size().width <= px(970.)
                                        && window.viewport_size().height >= px(630.)
                                        && window.viewport_size().height <= px(650.),
                                    "必须使用实际960x640视口：{:?}",
                                    window.viewport_size()
                                );
                                Theme::change(theme, Some(window), cx);
                                app.update(cx, |ui, cx| {
                                    ui.config.theme_mode = if theme == ThemeMode::Light {
                                        "light"
                                    } else {
                                        "dark"
                                    }
                                    .into();
                                    super::apply_theme(&ui.config, cx);
                                    ui.ui_preferences.sidebar_collapsed = theme == ThemeMode::Dark;
                                    ui.navigate(Page::LogArchive, window, cx);
                                });
                                Ok::<_, anyhow::Error>(())
                            })??;
                            for _ in 0..150 {
                                if !cx.update(|cx| app.read(cx).log_center.busy()) {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(20))
                                    .await;
                            }
                            handle.update(cx, |_, window, cx| {
                                anyhow::ensure!(
                                    !app.read(cx).log_center.busy(),
                                    "首次历史查询未完成"
                                );
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                let input = LOG_SEARCH_INPUT
                                    .take()
                                    .ok_or_else(|| anyhow::anyhow!("搜索框未在视口实际绘制"))?;
                                anyhow::ensure!(
                                    input.left() >= px(0.)
                                        && input.top() >= px(0.)
                                        && input.right() <= window.viewport_size().width
                                        && input.bottom() <= window.viewport_size().height,
                                    "搜索框不在真实视口内：{input:?}"
                                );
                                click(window, cx, input.center());
                                anyhow::ensure!(
                                    app.read(cx)
                                        .log_center
                                        .history
                                        .keyword
                                        .read(cx)
                                        .focus_handle(cx)
                                        .is_focused(window),
                                    "实际点击未聚焦历史搜索框"
                                );
                                app.update(cx, |ui, cx| {
                                    ui.log_center.history.keyword.update(cx, |input, cx| {
                                        input.set_value("29212676", window, cx)
                                    });
                                    ui.log_center.history.category = "网络";
                                });
                                anyhow::ensure!(
                                    app.read(cx).log_center.history.keyword.read(cx).value()
                                        == "29212676",
                                    "InputState未接受模拟用户输入"
                                );
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                window.dispatch_event(
                                    PlatformInput::KeyDown(KeyDownEvent {
                                        keystroke: Keystroke::parse("enter").unwrap(),
                                        is_held: false,
                                        prefer_character_input: false,
                                    }),
                                    cx,
                                );
                                Ok::<_, anyhow::Error>(())
                            })??;
                            for _ in 0..150 {
                                if !cx.update(|cx| app.read(cx).log_center.busy()) {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(20))
                                    .await;
                            }
                            handle.update(cx, |_, window, cx| {
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                let center = &app.read(cx).log_center;
                                anyhow::ensure!(
                                    !center.busy() && center.error.is_none(),
                                    "查询失败或未完成"
                                );
                                anyhow::ensure!(
                                    center
                                        .applied
                                        .as_ref()
                                        .is_some_and(|(draft, _)| draft.keyword == "29212676"),
                                    "回车未提交抽奖号"
                                );
                                anyhow::ensure!(
                                    center.result.total == 3
                                        && center
                                            .result
                                            .rows
                                            .iter()
                                            .all(|row| row.category == "网络"
                                                && row.line.contains("29212676")
                                                && row.response.is_none()),
                                    "必须由真实查询命中三条网络摘要"
                                );
                                let viewport = center.scroll.state.viewport_bounds();
                                anyhow::ensure!(
                                    viewport.size.height > px(45.)
                                        && viewport.size.width > px(200.)
                                        && viewport.right() <= window.viewport_size().width
                                        && viewport.bottom() <= window.viewport_size().height,
                                    "列表不在真实视口内：{viewport:?}"
                                );
                                // 打开 HTTP 状态行，由异步查询关联到另一条响应行的正文。
                                anyhow::ensure!(
                                    center.result.rows[1].line.contains("HTTP 200"),
                                    "第二行应为请求状态摘要"
                                );
                                let row = center
                                    .scroll
                                    .state
                                    .bounds_for_item(1)
                                    .ok_or_else(|| anyhow::anyhow!("没有实际排版的网络行"))?;
                                anyhow::ensure!(viewport.contains(&row.center()), "网络行不可见");
                                LOG_TEST_RESPONSE.set(None);
                                LOG_TEST_ACTIONS.set(Vec::new());
                                click(window, cx, row.center());
                                anyhow::ensure!(
                                    window.has_active_dialog(cx),
                                    "实际点击网络行没有打开详情"
                                );
                                Ok::<_, anyhow::Error>(())
                            })??;
                            // 只观察 renderer 从真实异步 archive.response(seq) 得到的正文，不注入期望值。
                            for _ in 0..150 {
                                let ready = handle.update(cx, |_, window, cx| {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                    LOG_TEST_RESPONSE.with_borrow(|body| body.is_some())
                                })?;
                                if ready {
                                    break;
                                }
                                cx.background_executor()
                                    .timer(Duration::from_millis(20))
                                    .await;
                            }
                            handle.update(cx, |_, window, cx| {
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                anyhow::ensure!(
                                    LOG_TEST_RESPONSE.with_borrow(
                                        |actual| actual.as_deref() == Some(body.json())
                                    ),
                                    "详情未异步读到同次请求的脱敏正文"
                                );
                                let detail = LOG_TEST_DETAIL.with_borrow(Clone::clone);
                                anyhow::ensure!(
                                    detail.contains("29212676")
                                        && detail.contains("41682")
                                        && detail.contains("参数 8 项")
                                        && detail.contains("RedPocketDraw"),
                                    "历史详情缺少请求元信息"
                                );
                                let buttons = LOG_TEST_ACTIONS.take();
                                anyhow::ensure!(
                                    buttons.len() == 4,
                                    "应有复制详情、脱敏请求和响应按钮：{buttons:?}"
                                );
                                for button in &buttons[1..] {
                                    anyhow::ensure!(
                                        button.size.width > px(0.)
                                            && button.left() >= px(0.)
                                            && button.top() >= px(0.)
                                            && button.right() <= window.viewport_size().width
                                            && button.bottom() <= window.viewport_size().height,
                                        "复制按钮越界：{button:?}"
                                    );
                                }
                                click(window, cx, buttons[1].center());
                                anyhow::ensure!(
                                    cx.read_from_clipboard()
                                        .and_then(|item| item.text())
                                        .as_deref()
                                        == Some(detail.as_str()),
                                    "实际复制详情失败"
                                );
                                click(window, cx, buttons[2].center());
                                anyhow::ensure!(
                                    cx.read_from_clipboard()
                                        .and_then(|item| item.text())
                                        .as_deref()
                                        == Some(request_template),
                                    "实际复制历史脱敏请求模板失败"
                                );
                                click(window, cx, buttons[3].center());
                                anyhow::ensure!(
                                    cx.read_from_clipboard()
                                        .and_then(|item| item.text())
                                        .as_deref()
                                        == Some(body.json()),
                                    "实际复制响应失败"
                                );
                                let scroll = crate::ui_scroll::DIALOG_SCROLL
                                    .take()
                                    .ok_or_else(|| anyhow::anyhow!("未取得实际详情滚动区"))?;
                                let bounds = scroll.bounds();
                                anyhow::ensure!(
                                    bounds.top() >= px(0.)
                                        && bounds.bottom() <= window.viewport_size().height
                                        && bounds.size.height
                                            <= window.viewport_size().height * 0.55 + px(1.)
                                        && scroll.max_offset().y > px(0.),
                                    "详情未约束高度或不可滚动"
                                );
                                window.dispatch_event(
                                    PlatformInput::Scroll(ScrollEvent {
                                        position: bounds.center(),
                                        delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
                                        ..Default::default()
                                    }),
                                    cx,
                                );
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                anyhow::ensure!(scroll.offset().y < px(0.), "实际滚轮未移动正文");
                                window.dispatch_event(
                                    PlatformInput::KeyDown(KeyDownEvent {
                                        keystroke: Keystroke::parse("escape").unwrap(),
                                        is_held: false,
                                        prefer_character_input: false,
                                    }),
                                    cx,
                                );
                                window.refresh();
                                window.draw(cx).clear(cx);
                                anyhow::ensure!(
                                    !window.has_active_dialog(cx),
                                    "Esc没有关闭历史详情"
                                );
                                Ok::<_, anyhow::Error>(())
                            })??;
                            checked.set(checked.get() + 1);
                        }
                        Ok(())
                    }
                    .await;
                    if let Err(error) = result {
                        *report.borrow_mut() = Some(format!("{error:#}"));
                    }
                    if let Some(handle) = opened {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                    cx.update(|cx| {
                        if let Some(item) = previous_clipboard {
                            cx.write_to_clipboard(item);
                        }
                        task_finished.set(true);
                        cx.quit();
                    });
                })
                .detach();
            });
        assert!(finished.get(), "隐藏窗口异步测试未执行至完成哨兵");
        assert!(outcome.borrow().is_none(), "{:?}", outcome.borrow());
        assert_eq!(completed.get(), 2, "浅深主题必须全部走完");
        eprintln!("NETWORK_LOG_GUI_COMPLETE themes=2 viewport=960x640 font=18 search=29212676 async_response=ok copy=ok scroll=ok esc=ok");
    }

    #[test]
    #[ignore = "需 Windows 图形环境，单独运行隐藏窗口"]
    fn hidden_log_pages_render_at_minimum_window_size() {
        use super::{preview, LotteryApp, Page, Theme, ThemeMode};
        use crate::logging::{LogEvent, RequestInfo, RequestKind, ResponseBody};
        use gpui_kit::component::WindowExt as _;
        use gpui_kit::{point, px, size, AppContext, WindowBounds, WindowOptions};
        use std::{cell::Cell, rc::Rc};
        let draws = Rc::new(Cell::new(0));
        let checked = draws.clone();
        gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
            gpui_kit::init(cx);
            let options = WindowOptions {
                show: false, focus: false,
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    point(px(0.), px(0.)), size(px(960.), px(640.)),
                ))),
                ..Default::default()
            };
            let open = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| {
                let (mut cfg, shared, _) = preview::sample();
                cfg.ui_font_size = 18;
                cfg.log_persist = false;
                cfg.log_requests = true;
                cfg.log_responses = true;
                cfg.log_response_summary = false;
                shared.lock().unwrap().configure_logs(cfg.clone().into());
                let mut ui = LotteryApp::new(cfg,shared,None,true,None,window,cx);
                ui.native = None;
                ui
            }));
            cx.spawn(async move |cx| {
                let opened = open.await;
                // Windows 隐藏窗口首次布局可能还没有客户区，先让原生尺寸变更生效。
                if let Ok((handle, _)) = &opened {
                    handle.update(cx, |_, window, _| window.resize(size(px(960.), px(640.)))).unwrap();
                    cx.background_executor().timer(std::time::Duration::from_millis(50)).await;
                }
                if let Ok((handle, app)) = &opened {
                    // 只在临时库里制造淘汰。先点击不存在的编号，旧请求返回前再点真正的警告。
                    let temp = crate::log_archive::tests::Temp::new().unwrap();
                    let (shared, _worker, _) = temp.launch(super::Config {
                        log_limit: 20, log_persist: true, ..Default::default()
                    }).unwrap();
                    let warning = {
                        let mut view = shared.lock().unwrap();
                        view.log("应当滚动到这一行");
                        let warning = view.logs.take_warning().unwrap();
                        for _ in 0..75 { view.log("后续警告"); }
                        warning
                    };
                    let id = warning.id.unwrap();
                    let saved = handle.update(cx, |_, window, cx| app.update(cx, |ui, cx| {
                        ui.navigate(Page::Settings, window, cx);
                        let saved = (ui.shared.clone(), ui.config.log_page_size);
                        ui.shared = shared;
                        ui.preview = false;
                        ui.config.log_page_size = 50;
                        ui.locate_notice_log(u64::MAX, window, cx);
                        ui.footer.warn(warning, std::time::Instant::now());
                        ui.open_feedback_logs(window, cx);
                        assert!(ui.page == Page::LogArchive);
                        saved
                    })).unwrap();
                    for _ in 0..100 {
                        if !cx.update(|cx| app.read(cx).log_center.busy()) { break; }
                        cx.background_executor().timer(std::time::Duration::from_millis(20)).await;
                    }
                    handle.update(cx, |_, window, cx| {
                        window.bounds_changed(cx);
                        for _ in 0..2 { window.refresh(); window.draw(cx).clear(cx); }
                        let center = &app.read(cx).log_center;
                        assert_eq!((center.result.index, center.result.focus), (1, Some(25)));
                        assert_eq!(center.result.rows[25].id, id);
                        let scroll = &center.scroll.state;
                        assert!(scroll.viewport_bounds().contains(&scroll.bounds_for_item(25).unwrap().center()));
                        app.update(cx, |ui, cx| {
                            ui.preview = true;
                            (ui.shared, ui.config.log_page_size) = saved;
                            ui.navigate(Page::Settings, window, cx);
                        });
                    }).unwrap();
                }
                cx.update(|cx| {
                    if let Ok((handle, app)) = opened {
                        let _ = handle.update(cx, |_, window, cx| {
                            window.bounds_changed(cx);
                            for mode in [ThemeMode::Light,ThemeMode::Dark] {
                                Theme::change(mode, Some(window), cx);
                                super::apply_theme(&app.read(cx).config.clone(), cx);
                                app.update(cx, |ui,cx| {
                                    ui.ui_preferences.sidebar_collapsed = mode == ThemeMode::Dark;
                                    ui.navigate(Page::Dashboard, window, cx);
                                    let dashboard = ui.logs.clone();
                                    assert!(!dashboard.is_empty());
                                    ui.navigate(Page::Settings, window, cx);
                                    assert!(ui.logs.is_empty());
                                    ui.navigate(Page::LogCenter, window, cx);
                                    assert_eq!(ui.logs, dashboard);
                                    ui.shared.lock().unwrap().event(LogEvent::Start(RequestKind::Poll), "仅内存的请求");
                                    ui.refresh(window, cx);
                                    assert!(ui.logs.last().unwrap().ends_with("仅内存的请求"));
                                    assert!(ui.logs.iter().eq(ui.shared.lock().unwrap().logs.iter()));
                                });
                                window.refresh();
                                window.draw(cx).clear(cx);
                                let live = &app.read(cx).log_scroll;
                                assert_eq!(live.item_count(), app.read(cx).logs.len());
                                assert!(live.viewport_bounds().size.height > px(100.));
                                let term = if mode == ThemeMode::Light { "Live-A" } else { "Live-B" };
                                app.update(cx, |ui, cx| {
                                    let form = &mut ui.log_center.live;
                                    form.category = "参与";
                                    form.keyword.update(cx, |input, cx| input.set_value(term, window, cx));
                                    ui.search_logs(cx);
                                    assert!(ui.visible_logs().is_empty());
                                    assert_eq!(ui.log_scroll.item_count(), 0);
                                });
                                window.refresh();
                                window.draw(cx).clear(cx);
                                app.update(cx, |ui, cx| {
                                    let mut state = ui.shared.lock().unwrap();
                                    state.event(LogEvent::Always, term);
                                    state.event(LogEvent::Join, term.to_ascii_uppercase());
                                    drop(state);
                                    ui.refresh(window, cx);
                                    assert_eq!(ui.visible_logs().len(), 1);
                                    assert_eq!(ui.visible_logs()[0].event, LogEvent::Join);
                                    assert_eq!(ui.log_scroll.item_count(), 1);
                                    ui.navigate(Page::Dashboard, window, cx);
                                    assert_eq!(ui.visible_logs(), ui.logs.as_slice());
                                    assert!(ui.visible_logs().len() > 1);
                                    ui.navigate(Page::LogCenter, window, cx);
                                    assert_eq!(ui.visible_logs().len(), 1);
                                    ui.navigate(Page::LogNetwork, window, cx);
                                    assert!(ui.visible_logs().iter().any(|row| row.ends_with("仅内存的请求")));
                                    assert!(ui.visible_logs().iter().all(|row| row.event.category() == super::NETWORK_CATEGORY));
                                    ui.log_center.network_keyword.update(cx, |s, cx| s.set_value("HTTP 502", window, cx));
                                    ui.search_logs(cx);
                                    let mut state = ui.shared.lock().unwrap();
                                    state.log("HTTP 502");
                                    state.event(LogEvent::End(RequestKind::Poll), "HTTP 502 · 10 毫秒");
                                    drop(state);
                                    ui.refresh(window, cx);
                                    assert!(ui.visible_logs().iter().all(|row| row.event == LogEvent::End(RequestKind::Poll)));
                                    assert!(ui.visible_logs().last().unwrap().contains("10 毫秒"));
                                });
                                window.refresh();
                                window.draw(cx).clear(cx);
                                assert!(app.read(cx).log_scroll.viewport_bounds().size.height > px(100.));
                                app.update(cx, |ui, cx| {
                                    ui.log_center.network_keyword.update(cx, |s, cx| s.set_value("", window, cx));
                                    ui.search_logs(cx);
                                    ui.navigate(Page::LogCenter, window, cx);
                                    assert_eq!(ui.visible_logs().len(), 1);
                                    assert_eq!(ui.visible_logs()[0].event, LogEvent::Join);
                                });
                                // 点击筛选后的运行动态行中部，避开右侧详情按钮。
                                for _ in 0..2 {
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                }
                                let row = app.read(cx).log_scroll.bounds_for_item(0).unwrap();
                                click(window, cx, row.center());
                                assert!(window.has_active_dialog(cx));
                                window.close_dialog(cx);
                                assert!(!window.has_active_dialog(cx));
                                app.update(cx, |ui, cx| {
                                    let history = ui.log_center.history.draft(cx);
                                    let (from, to) = super::period(jiff::civil::date(2026, 1, 1), 6, 0);
                                    ui.log_center.live.set_period((to, from), window, cx);
                                    ui.search_logs(cx);
                                    assert!(ui.log_center.live.range_error.is_some());
                                    assert_eq!(ui.visible_logs().len(), 1);
                                    ui.log_center.live.reset(window, cx);
                                    ui.search_logs(cx);
                                    assert!(ui.log_center.live.range_error.is_none());
                                    assert!(ui.log_center.history.draft(cx) == history);
                                    assert_eq!(ui.log_scroll.item_count(), ui.logs.len());
                                    assert!(ui.log_center.live_filter.is_none());
                                });
                                let sample = serde_json::json!({"code":0,"data":{"list":vec!["房间状态"; 500]}});
                                let request = RequestInfo { id: 111, encoding: "GET", kind: RequestKind::Poll, fields: 10, endpoint: None, lookup: Default::default() };
                                app.update(cx, |ui,cx| {
                                    ui.shared.lock().unwrap().log_response(request, Some(ResponseBody::sanitized(&sample)), |_| "批量房间状态".into());
                                    ui.refresh(window, cx);
                                });
                                let selected = app.read(cx).logs.last().unwrap().clone();
                                assert_eq!(selected.response.as_ref().unwrap().json(), sample.to_string());
                                super::show_log_detail(&selected, &app, window, cx);
                                window.refresh();
                                window.draw(cx).clear(cx);
                                assert!(window.has_active_dialog(cx));
                                check_detail_scroll(window, cx, true);
                                window.close_dialog(cx);
                                app.update(cx, |ui,cx| {
                                    // 从详情跳转只重置历史表单。任务未完成时保留详情和原条件。
                                    let mut record = ui.shared.lock().unwrap().records[0].clone();
                                    record.status = "joined".into();
                                    let now = crate::model::now();
                                    record.end = now + 600;
                                    let id = std::num::NonZeroU64::new(record.id).unwrap();
                                    let item = Rc::new(crate::lottery_display::record_row(&record, now));
                                    super::show_record(item, &ui.shared, window, cx);
                                    let history = &mut ui.log_center.history;
                                    history.previous = true;
                                    history.category = "中奖";
                                    let (from, to) = super::period(jiff::civil::date(2026, 1, 1), 6, 0);
                                    history.set_period((to, from), window, cx);
                                    assert!(history.validated(cx).is_none());
                                    let old = history.draft(cx);
                                    ui.log_center.live.category = "参与";
                                    ui.log_center.job = Some(super::Job::Export(false));
                                    ui.search_record_logs(id, window, cx);
                                    assert!(window.has_active_dialog(cx));
                                    assert!(ui.page == Page::LogCenter);
                                    assert!(ui.log_center.history.draft(cx) == old);
                                    ui.log_center.job = None;
                                    ui.search_record_logs(id, window, cx);
                                    assert!(!window.has_active_dialog(cx));
                                    assert!(ui.page == Page::LogArchive);
                                    assert!(ui.log_center.history.range_error.is_none());
                                    assert_eq!(ui.log_center.history.draft(cx).filter().unwrap(), Filter {
                                        keyword: id.to_string(), ..Filter::default()
                                    });
                                    assert_eq!(ui.log_center.live.category, "参与");
                                    ui.log_center.live.reset(window, cx);
                                    ui.log_center.history.reset(window, cx);
                                    assert!(ui.logs.is_empty());
                                    ui.shared.lock().unwrap().event(LogEvent::Join, "历史页期间的新动态");
                                });
                                for page in [0,1] {
                                    ROW_CELLS.set(Default::default());
                                    app.update(cx, |ui,cx| {
                                        let center = &mut ui.log_center;
                                        center.available = true;
                                        let range = super::period(jiff::civil::date(2026, 1, 1), 6, 0);
                                        center.history.set_period(range, window, cx);
                                        let draft = center.history.draft(cx);
                                        assert_eq!(draft.from, "2025-12-26 00:00:00");
                                        assert_eq!(draft.to, "2026-01-01 23:59:59");
                                        center.applied = Some((draft.clone(), draft.filter().unwrap()));
                                        center.result.index = page;
                                        center.result.total = 400;
                                        center.result.count = 400;
                                        center.result.rows = (0..200).map(|index| crate::log_archive::Row {
                                            id:index, category:"发现".into(),
                                            line:match index {
                                                0 => "[2026-01-01 09:30:00] 启动".into(),
                                                1 => format!("[2026-01-01 09:30:01] {}", "测试多行日志内容".repeat(10)),
                                                _ => format!("[2026-01-01 09:30:00] 第 {page} 页 房间 {index} · 主播 示例"),
                                            },
                                            ..Default::default()
                                        }).collect();
                                        cx.notify();
                                    });
                                    // 首帧测得宽度后 LazyRows 会重置高度提示，下一帧才能读取实测行位置。
                                    for _ in 0..2 {
                                        window.refresh();
                                        window.draw(cx).clear(cx);
                                    }
                                    let state = &app.read(cx).log_center.scroll.state;
                                    let viewport = state.viewport_bounds();
                                    let dates = DATE_CELLS.take();
                                    assert_eq!(dates.len(), 3);
                                    for field in &dates[..2] {
                                        assert!(field.size.width >= window.rem_size() * 13.5 - px(1.), "{dates:?}");
                                    }
                                    for field in &dates {
                                        assert!(field.left() >= viewport.left() - px(2.) && field.right() <= viewport.right() + px(2.), "{dates:?}");
                                        assert!(field.bottom() <= viewport.top(), "{dates:?}");
                                    }
                                    let [short, long] = ROW_CELLS.take();
                                    eprintln!("page={page} viewport={viewport:?} short={short:?} long={long:?}");
                                    assert_eq!((short.len(), long.len()), (4, 4));
                                    for cells in [&short, &long] {
                                        let left = cells[0].left() - viewport.left();
                                        let right = viewport.right() - cells[3].right();
                                        assert!(left > px(0.) && (left - right).abs() <= px(1.));
                                    }
                                    assert_eq!(short[2].left(), long[2].left());
                                    assert_eq!(short[2].right(), long[2].right());
                                    assert!(short[2].size.height < long[2].size.height);
                                    if state.item_count()==200 && viewport.size.height > px(45.) && viewport.size.width > px(200.) && state.bounds_for_item(0).is_some() {
                                        checked.set(checked.get()+1);
                                    }
                                    // 同一范围来回翻页，短请求和慢请求都不能替换旧列表或挤动筛选栏。
                                    for slow in [false, true] {
                                        app.update(cx, |ui, cx| {
                                            ui.log_center.job = Some(super::Job::Query(1 - page));
                                            ui.log_center.slow_page = slow;
                                            assert!(ui.log_center.busy() && ui.log_center.visible_job().is_none());
                                            ui.search_logs(cx);
                                            ui.confirm_log_cleanup(window, cx);
                                            assert!(!window.has_active_dialog(cx));
                                            assert_eq!(ui.log_center.result.index, page);
                                            cx.notify();
                                        });
                                        window.refresh();
                                        window.draw(cx).clear(cx);
                                        assert_eq!(DATE_CELLS.take(), dates);
                                        let [first, second] = ROW_CELLS.take();
                                        assert_eq!(first, short);
                                        assert_eq!(second, long);
                                    }
                                    app.update(cx, |ui, cx| {
                                        ui.log_center.job = None;
                                        ui.log_center.slow_page = false;
                                        cx.notify();
                                    });
                                    // 在真实排版后的中文行内拖选，不能触发行点击，也不写系统剪贴板。
                                    use gpui_kit::{base::TextSelection, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
                                    let start = point(long[2].left() + px(1.), long[2].top() + px(9.));
                                    let end = start + point(px(65.), px(0.));
                                    for event in [
                                        PlatformInput::MouseMove(MouseMoveEvent { position: start, ..Default::default() }),
                                        PlatformInput::MouseDown(MouseDownEvent { position: start, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                                        PlatformInput::MouseMove(MouseMoveEvent { position: end, pressed_button: Some(MouseButton::Left), ..Default::default() }),
                                        PlatformInput::MouseUp(MouseUpEvent { position: end, button: MouseButton::Left, click_count: 1, ..Default::default() }),
                                    ] {
                                        window.dispatch_event(event, cx);
                                        assert!(TextSelection::is_selectable_at(window.mouse_position(), window, cx), "未命中日志文字 {:?}", window.mouse_position());
                                        window.refresh();
                                        window.draw(cx).clear(cx);
                                    }
                                    let selected = TextSelection::selected_text(window, cx);
                                    assert!(selected.starts_with("测试") && selected.chars().count() < 10, "选区 {selected:?}");
                                    assert!(!window.has_active_dialog(cx));
                                    // 紧接拖选后的第一次普通单击也必须能打开详情。
                                    click(window, cx, start);
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                    assert!(window.has_active_dialog(cx));
                                    if page == 0 { check_detail_scroll(window, cx, false); }
                                    window.close_dialog(cx);
                                    window.refresh();
                                    window.draw(cx).clear(cx);
                                    crate::ui::view::render_tests::activate_another_row(short[2].center(), "enter", window, cx);
                                    crate::ui::view::LOG_TEST_DETAIL.with_borrow(|text| {
                                        assert!(text.ends_with("启动"), "回车应打开首行而非上次查看的第二行：{text}");
                                    });
                                    window.close_dialog(cx);
                                }
                                app.update(cx, |ui,cx| {
                                    let center = &mut ui.log_center;
                                    let (from, to) = super::period(jiff::civil::date(2026, 1, 1), 6, 0);
                                    center.history.set_period((to, from), window, cx);
                                    assert!(center.history.validated(cx).is_none());
                                    assert!(!center.current(cx));
                                    assert_eq!((center.result.index, center.result.rows.len()), (1, 200));
                                    center.history.set_period((from, to), window, cx);
                                    assert!(center.history.validated(cx).is_some());
                                    assert!(center.current(cx));
                                    ui.navigate(Page::LogCenter, window, cx);
                                    assert_eq!(ui.log_center.result.index, 0);
                                    assert!(ui.logs.last().unwrap().ends_with("历史页期间的新动态"));
                                    let current = ui.logs.clone();
                                    ui.navigate(Page::Dashboard,window,cx);
                                    assert_eq!(ui.logs, current);
                                });
                                assert!(app.read(cx).log_center.result.rows.is_empty());
                            }
                            window.remove_window();
                        });
                    } else if let Err(error) = opened { eprintln!("{error:#}"); }
                    cx.quit();
                });
            }).detach();
        });
        assert_eq!(draws.get(), 4);
    }

    #[test]
    fn network_rows_use_only_safe_metadata_and_keep_failed_requests() {
        use crate::logging::{LogEvent, RequestInfo, RequestKind};
        let mut view = crate::model::View::default();
        let mut cfg = super::Config::default();
        assert!(super::network_hint(&cfg).is_some());
        cfg.log_requests = true;
        assert!(super::network_hint(&cfg).is_none());
        cfg.log_request_end = false;
        assert!(super::network_hint(&cfg).unwrap().contains("请求响应状态"));
        cfg.log_request_end = true;
        view.configure_logs(cfg.into());
        let req = RequestInfo {
            id: 123,
            encoding: "GET · 查询字符串",
            fields: 1,
            endpoint: Some("/x/web-interface/nav"),
            kind: RequestKind::Poll,
            lookup: Default::default(),
        };
        view.log("HTTP 429");
        view.event_with_request_template(
            LogEvent::End(req.kind),
            Some(req),
            Some("private-template".into()),
            |_| "账号验证 · HTTP 429 · 12 毫秒",
        );
        let other = RequestInfo {
            id: 124,
            endpoint: Some("/private?secret=test"),
            encoding: "unknown-secret",
            ..req
        };
        view.event_with_request(LogEvent::End(req.kind), Some(other), |_| {
            "未收到响应 · 连接失败"
        });
        let rows = view.logs.iter().cloned().collect::<Vec<_>>();
        let mut matched = Vec::new();
        for (keyword, count) in [
            ("", 2),
            ("http 429", 1),
            ("/nav", 1),
            ("#124", 1),
            ("连接失败", 1),
            ("private", 0),
            ("secret", 0),
        ] {
            let filter = Filter {
                category: super::NETWORK_CATEGORY.into(),
                keyword: keyword.into(),
                ..Default::default()
            };
            super::sync_matches(&mut matched, &rows, &filter, None);
            assert_eq!(matched.len(), count, "{keyword}");
        }
        let meta = super::data::network_metadata(req);
        assert!(
            meta.contains("#123") && meta.contains("GET") && meta.contains("/x/web-interface/nav")
        );
        assert_eq!(
            super::data::network_metadata(other),
            "请求 #124 · 参数 1 项"
        );
    }

    #[test]
    fn live_delta_matches_rebuild_after_tail_change_prefix_trim_and_reset() {
        let mut v = crate::model::View::default();
        for line in ["命中一", "其他", "命中三", "命中四", "新行"] {
            v.log(line);
        }
        let rows = v.logs.iter().cloned().collect::<Vec<_>>();
        let f = Filter {
            keyword: "命中".into(),
            ..Default::default()
        };
        let mut out = Vec::new();
        super::sync_matches(&mut out, &rows[..3], &f, None);
        assert_eq!(out, [rows[0].clone(), rows[2].clone()]);
        let mut next = rows[1..].to_vec();
        next[1] = rows[1].clone();
        next[1].id = rows[2].id;
        super::sync_matches(&mut out, &next, &f, Some(rows[2].id));
        assert_eq!(out, [rows[3].clone()]);
        super::sync_matches(&mut out, &rows, &Filter::default(), None);
        assert_eq!(out, rows);
    }

    #[test]
    fn live_filters_combine_time_category_keyword_and_restored_run() {
        use crate::{log_archive::Row, logging::LogEvent, model::View};
        let mut view = View::default();
        view.restore_logs(vec![Row {
            line: "[2026-01-01 09:00:00] 主播 ABC%_".into(),
            category: "参与".into(),
            timestamp: 123,
            ..Row::default()
        }]);
        view.room_event(LogEvent::Follow, 987654321, "主播 ABC%_");
        let mut filter = Filter {
            previous: true,
            keyword: "abc%_".into(),
            category: "参与".into(),
            from: Some(123),
            to: Some(123),
            ..Filter::default()
        };
        let old = &view.logs[0];
        let current = &view.logs[1];
        assert!(super::matches_live(old, &filter));
        filter.from = Some(124);
        assert!(!super::matches_live(old, &filter));
        filter.from = None;
        filter.to = Some(122);
        assert!(!super::matches_live(old, &filter));
        filter.to = None;
        assert!(!super::matches_live(current, &filter));
        filter.previous = false;
        assert!(super::matches_live(current, &filter));
        filter.keyword = "房间 987654321".into();
        assert!(super::matches_live(current, &filter));
        assert!(!super::matches_live(old, &filter));
        filter.category = "警告".into();
        assert!(!super::matches_live(current, &filter));
    }

    #[test]
    fn date_shortcuts_use_inclusive_calendar_days() {
        let today = jiff::civil::date(2024, 3, 1);
        let expected = [
            ("2024-03-01", "2024-03-01"),
            ("2024-02-29", "2024-02-29"),
            ("2024-02-24", "2024-03-01"),
            ("2024-02-01", "2024-03-01"),
        ];
        for ((_, start, end), (a, b)) in super::PERIODS.into_iter().zip(expected) {
            let (from, to) = super::period(today, start, end);
            assert_eq!(
                from.format(super::DATE_FORMAT).unwrap().as_ref(),
                format!("{a} 00:00:00")
            );
            assert_eq!(
                to.format(super::DATE_FORMAT).unwrap().as_ref(),
                format!("{b} 23:59:59")
            );
        }
        let (from, to) = super::period(today, -1, -1);
        assert!(!from.is_some() && !to.is_some());
    }

    #[test]
    fn end_bound_includes_entire_day_or_minute() {
        let day = "2024-02-29";
        let time = |s| time_bound(s, false).unwrap();
        assert_eq!(time(day), time("2024-02-29 00:00:00"));
        assert_eq!(time_bound(day, true).unwrap(), time("2024-02-29 23:59:59"));
        assert_eq!(
            time_bound("2024-02-29 16:15", true).unwrap(),
            time("2024-02-29 16:15:59")
        );
        let exact = "2024-02-29 16:15:30";
        assert_eq!(time_bound(exact, true).unwrap(), time(exact));
    }

    #[test]
    fn rejects_invalid_or_reversed_local_times() {
        for invalid in [
            "2023-02-29",
            "2024-04-31",
            "2024-01-01 24:00",
            "2024-01-01 11:60",
            "2024/01/01",
            "2024年1月1日",
        ] {
            assert_eq!(time_bound(invalid, false), None, "{invalid}");
        }
        let draft = Draft {
            from: "2024-02-29".into(),
            to: "2024-02-28".into(),
            ..Draft::default()
        };
        assert!(draft.filter().is_err());
    }

    #[test]
    fn fresh_query_does_not_reuse_snapshot_and_combines_filters() {
        assert_eq!(Draft::default().filter().unwrap(), Filter::default());
        let draft = Draft {
            previous: true,
            category: "中奖",
            keyword: "主播 123".into(),
            to: "2024-03-01".into(),
            ..Draft::default()
        };
        let filter = draft.filter().unwrap();
        assert_eq!(filter.from, None);
        assert_eq!(filter.to, time_bound("2024-03-01 23:59:59", true));
        assert_eq!(filter.snapshot, None);
        assert!(filter.previous);
        assert_eq!(filter.category, "中奖");
        assert_eq!(filter.keyword, "主播 123");
    }
}
