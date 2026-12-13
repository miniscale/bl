//! GPUI 主窗口的状态与交互协调。
//!
//! 界面线程管理配置草稿、导航、托盘和展示快照；抽奖、勋章及头像网络工作由后台执行。
//! 隐藏或最小化只挂起展示资源，不停止监控；退出则等待后台安全结束后关闭事件循环。
use crate::{
    api::Api,
    engine::Runner,
    logging::{LogEntry, LogEvent},
    lottery_display::{PendingFilter, RecordPage, RecordPanels, RecordRow},
    model::{room_id, Config, RoomSnapshot, Shared, View},
    settings::{self, SettingKind},
    store,
    ui_layout::{Preferences, ViewMode},
};
use anyhow::{ensure, Context as _, Result};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        color_picker::{ColorPickerEvent, ColorPickerState, ColorSelect},
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        switch::Switch,
        ActiveTheme, Colorize as _, Disableable, Icon, Sizable, Theme, ThemeMode, TitleBar,
    },
    prelude::*,
    *,
};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::Path,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
#[path = "ui_data.rs"]
mod data;
#[path = "ui_native.rs"]
mod native;
#[path = "ui_preview.rs"]
mod preview;
#[path = "room_filter.rs"]
mod room_filter;
#[path = "tray.rs"]
mod tray;
#[path = "ui_view.rs"]
mod view;
use native::NativeWindow;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Dashboard,
    Pending,
    Active,
    Ended,
    History,
    Medals,
    Account,
    Settings,
}
impl Page {
    fn title(self) -> &'static str {
        match self {
            Self::Dashboard => "监控工作台",
            Self::Pending => "待参与",
            Self::Active => "正在参与",
            Self::Ended => "已结束",
            Self::History => "全部记录",
            Self::Medals => "勋章墙",
            Self::Account => "账号与数据",
            Self::Settings => "偏好设置",
        }
    }
}
/// 与 SETTINGS 顺序对应的表单草稿，输入实体在切页及窗口隐藏时保留。
enum SettingEditor {
    Bool(bool),
    Choice(String),
    Number(Entity<InputState>),
    Text(Entity<TextareaState>),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum FeedbackKind {
    Info,
    Warning,
    Error,
    Waiting,
}

struct Feedback {
    message: String,
    kind: FeedbackKind,
    deadline: Option<Instant>,
}
impl Feedback {
    fn new(kind: FeedbackKind, message: impl Into<String>, now: Instant) -> Self {
        let seconds = match kind {
            FeedbackKind::Info => Some(4),
            FeedbackKind::Warning => Some(8),
            FeedbackKind::Error => Some(12),
            FeedbackKind::Waiting => None,
        };
        Self {
            message: message.into(),
            kind,
            deadline: seconds.map(|s| now + Duration::from_secs(s)),
        }
    }

    fn is_error(&self) -> bool {
        matches!(self.kind, FeedbackKind::Warning | FeedbackKind::Error)
    }
}

#[derive(Default)]
struct Footer {
    current: Option<Feedback>,
    hovered_since: Option<Instant>,
    last_warning: Option<(Arc<str>, Instant)>,
}

impl Footer {
    fn show(&mut self, kind: FeedbackKind, message: impl Into<String>, now: Instant) {
        self.current = Some(Feedback::new(kind, message, now));
        if self.hovered_since.is_some() {
            self.hovered_since = Some(now);
        }
    }

    fn hover(&mut self, hovered: bool, now: Instant) {
        if hovered {
            self.hovered_since.get_or_insert(now);
        } else if let Some(start) = self.hovered_since.take() {
            if let Some(deadline) = self.current.as_mut().and_then(|f| f.deadline.as_mut()) {
                *deadline += now.duration_since(start);
            }
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        self.last_warning.take_if(|(_, until)| now >= *until);
        self.hovered_since.is_none()
            && self.current.take_if(|f| f.deadline.is_some_and(|end| now >= end)).is_some()
    }

    // 阅读中、操作失败或等待安全停止时，最新警告留在日志缓冲区，避免抢占提示。
    fn accepts_warning(&self) -> bool {
        self.hovered_since.is_none()
            && !self.current.as_ref().is_some_and(|f| {
                matches!(f.kind, FeedbackKind::Error | FeedbackKind::Waiting)
            })
    }

    fn warn(&mut self, line: Arc<str>, now: Instant) -> bool {
        let (time, body) = data::log_fields(&line);
        // 忽略日志时间。重试不延长提示或冷却，持续故障一分钟后可再次提醒。
        if self.last_warning.as_ref().is_some_and(|(last, until)| {
            now < *until && data::log_fields(last).1 == body
        }) {
            return false;
        }
        let clock = time.rsplit(' ').next().unwrap_or(time);
        self.show(FeedbackKind::Warning, format!("警告  {clock}  {body}"), now);
        self.last_warning = Some((line, now + Duration::from_secs(60)));
        true
    }
}
/// 短暂切换窗口时无需回收热页。一次连续挂起只提交一次请求，恢复后取消待执行的请求。
#[derive(Default)]
struct IdleReclaim(Option<Instant>);
impl IdleReclaim {
    fn visibility_changed(&mut self, suspended: bool, now: Instant) {
        self.0 = suspended.then(|| now + Duration::from_secs(2));
    }

    fn take_due(&mut self, now: Instant) -> bool {
        self.0.take_if(|deadline| now >= *deadline).is_some()
    }
}

/// 记录首条可见日志以及已读过的行内高度。智能裁剪可删除中间任意一条日志。
struct LogPosition {
    at_bottom: bool,
    anchor: Option<u64>,
    offset: Pixels,
}
impl LogPosition {
    fn capture(scroll: &ListState, rows: &[LogEntry]) -> Self {
        let top = scroll.logical_scroll_top();
        Self {
            at_bottom: rows.is_empty()
                || scroll.scroll_px_offset_for_scrollbar().y
                    <= -scroll.max_offset_for_scrollbar().y + px(4.),
            anchor: rows.get(top.item_ix).map(|row| row.id),
            offset: top.offset_in_item,
        }
    }

    fn restore(self, scroll: &ListState, rows: &[LogEntry], auto_scroll: bool, config: &Config) {
        // 为屏外行提供高度估计，GPUI 只测量视口附近的多行正文。
        scroll.reset_with_uniform_height(rows.len(), log_row_height(config));
        if rows.is_empty() {
            return;
        }
        if self.at_bottom && auto_scroll {
            scroll.scroll_to_end();
        } else if let Some(id) = self.anchor {
            let index = rows.partition_point(|row| row.id < id).min(rows.len() - 1);
            scroll.scroll_to(ListOffset {
                item_ix: index,
                offset_in_item: if rows[index].id == id {
                    self.offset
                } else {
                    px(0.)
                },
            });
        }
    }
}

fn log_row_height(config: &Config) -> Pixels {
    px(if config.compact_layout { 34. } else { 46. })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DashboardPanel {
    Rooms,
    Logs,
}

impl DashboardPanel {
    fn shortcut(key: &str, mods: Modifiers, current: Option<Self>) -> Option<Self> {
        if key == "escape" && mods == Modifiers::default() {
            return current;
        }
        if key != "enter" || !mods.control || !mods.alt || mods.platform {
            return None;
        }
        Some(if mods.shift { Self::Rooms } else { Self::Logs })
    }
}

/// 主窗口拥有的交互状态；shared 是后台真实状态，rooms/logs/panels 是可重建展示快照。
struct LotteryApp {
    config: Config,
    shared: Shared,
    runner: Option<Runner>,
    restoring: bool,
    recovered: Option<crate::ledger::Ledger>,
    medal_panel: Entity<crate::medal_panel::MedalPanel>,
    tray: Option<tray::Tray>,
    native: Option<NativeWindow>,
    ui_suspended: bool,
    idle_reclaim: IdleReclaim,
    suspended_focus: Option<FocusHandle>,
    page: Page,
    pending_filter: PendingFilter,
    ui_preferences: Preferences,
    setting_group: &'static str,
    log_section: &'static str,
    editors: Vec<SettingEditor>,
    accent_picker: Entity<ColorPickerState>,
    room_input: Entity<InputState>,
    room_search: Entity<InputState>,
    history_search: Entity<InputState>,
    history_query: crate::database::Query,
    history_result: crate::database::History,
    history_generation: u64,
    history_busy: bool,
    history_error: bool,
    backup_busy: bool,
    room_filter: room_filter::RoomFilter,
    room_filter_open: bool,
    cookie_input: Entity<InputState>,
    import_input: Entity<InputState>,
    json_input: Entity<TextareaState>,
    // 表单和高级 JSON 各自记录草稿状态，应用其中一份前必须处理另一份，避免相互覆盖。
    dirty: bool,
    json_dirty: bool,
    json_expanded: bool,
    footer: Footer,
    account: String,
    rooms: Vec<RoomSnapshot>,
    logs: Vec<LogEntry>,
    log_following: bool,
    saved_log_position: Option<LogPosition>,
    panels: RecordPanels,
    log_scroll: ListState,
    expanded_panel: Option<DashboardPanel>,
    workspace_focus: FocusHandle,
    room_scroll: UniformListScrollHandle,
    record_scroll: crate::ui_scroll::LazyRows<crate::notification::RecordId>,
    settings_scroll: ScrollHandle,
    account_scroll: ScrollHandle,
    // 普通状态版本与账本版本分开，新增日志无需重新排序全部参与记录。
    last_revision: u64,
    last_records_revision: u64,
    record_snapshot: Option<crate::lottery_display::RecordSnapshot>,
    last_record_page: Option<RecordPage>,
    // Unix 秒；除账本/页面变化外，只在影响倒计时或分组的时间边界重建记录展示。
    next_record_refresh: Option<u64>,
    last_refresh: Instant,
    last_notice: Instant,
    stopping: bool,
    exiting: bool,
    preview: bool,
    // 持有订阅和定时任务，保证它们与窗口实体同寿命；下划线不表示可删除。
    _subscriptions: Vec<Subscription>,
    _timer: Task<()>,
}

/// 正式启动恢复配置和历史，预览仅构造内存样例；异步建窗错误在事件循环返回后上抛。
pub fn run() -> Result<()> {
    let is_preview = std::env::args().any(|argument| argument == "--preview");
    let (config, shared, initial_feedback) = if is_preview {
        preview::sample()
    } else {
        let config = store::load()?;
        let shared = Arc::new(Mutex::new(View::default()));
        shared.lock().unwrap().configure_logs(Arc::new(config.clone()));
        (config, shared, None)
    };
    // 预览默认不创建托盘，只有显式 --preview-tray 才用离线数据验证真实托盘生命周期。
    let tray = if is_preview && !std::env::args().any(|argument| argument == "--preview-tray") {
        None
    } else {
        Some(tray::Tray::new()?)
    };
    let startup_error = Rc::new(RefCell::new(None));
    let error_result = startup_error.clone();
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(theme_mode(&config, cx.window_appearance()), None, cx);
            apply_theme(&config, cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let display_size = cx.primary_display().map(|display| display.bounds().size);
            let bounds = Bounds::centered(None, window_size(&config, display_size), cx);
            // 小屏幕使用适配后的尺寸作为下限，避免常规最小宽高导致窗口超出屏幕。
            let minimum_size = size(
                bounds.size.width.min(px(960.)),
                bounds.size.height.min(px(640.)),
            );
            let title = if is_preview {
                "B站直播抽奖助手 · 示例预览"
            } else {
                "B站直播抽奖助手"
            };
            let opened = gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(if config.start_maximized {
                        WindowBounds::Maximized(bounds)
                    } else {
                        WindowBounds::Windowed(bounds)
                    }),
                    window_min_size: Some(minimum_size),
                    titlebar: Some(TitlebarOptions {
                        title: Some(title.into()),
                        ..TitleBar::title_bar_options()
                    }),
                    app_id: Some("BiliLotteryRust".into()),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        LotteryApp::new(
                            config,
                            shared,
                            tray,
                            is_preview,
                            initial_feedback,
                            window,
                            cx,
                        )
                    })
                },
            );
            cx.spawn(async move |cx| {
                if let Err(error) = opened.await {
                    *startup_error.borrow_mut() = Some(format!("创建 GPUI 主窗口失败：{error:#}"));
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
        });
    if let Some(error) = error_result.borrow_mut().take() {
        anyhow::bail!(error);
    }
    Ok(())
}

fn theme_mode(config: &Config, appearance: WindowAppearance) -> ThemeMode {
    match config.theme_mode.as_str() {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => appearance.into(),
    }
}

fn window_size(config: &Config, display: Option<Size<Pixels>>) -> Size<Pixels> {
    let (width, height) = data::fit_window(
        config.window_width as f32,
        config.window_height as f32,
        display.map(|size| (f32::from(size.width), f32::from(size.height))),
    );
    size(px(width), px(height))
}

// 选色器保留用户输入的原色，避免切换主题后把调整过的显示色写回配置。
fn picker_color(value: &str, dark: bool) -> Hsla {
    rgb(settings::custom_accent(value).unwrap_or_else(|| data::accent_colors(value, dark).0)).into()
}

/// 同步 GPUI Kit 的主题变量，使原生组件与自定义页面采用一致的字体和强调色。
fn apply_theme(config: &Config, cx: &mut App) {
    let dark = cx.theme().mode == ThemeMode::Dark;
    let (accent, hover, active, tint) = data::accent_colors(&config.accent_color, dark);
    Theme::update(cx, |theme| {
        theme.font_family = "Microsoft YaHei UI".into();
        theme.font_size = px(config.ui_font_size as f32);
        let colors = &mut theme.colors;
        let primary = rgb(accent).into();
        let hover = rgb(hover).into();
        let active = rgb(active).into();
        let foreground = rgb(if dark { 0x191429 } else { 0xffffff }).into();
        colors.primary = primary;
        colors.primary_hover = hover;
        colors.primary_active = active;
        colors.primary_foreground = foreground;
        colors.button_primary = primary;
        colors.button_primary_hover = hover;
        colors.button_primary_active = active;
        colors.button_primary_foreground = foreground;
        colors.ring = primary;
        colors.selection = rgb(tint).into();
    });
}

impl LotteryApp {
    fn new(
        config: Config,
        shared: Shared,
        tray: Option<tray::Tray>,
        is_preview: bool,
        initial_feedback: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let room_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("输入房间号或直播间链接"));
        let room_search =
            cx.new(|cx| InputState::new(window, cx).placeholder("搜索房间号、主播或标题"));
        let history_search = cx.new(|cx| InputState::new(window, cx).placeholder("房间号、抽奖 ID、主播或奖品"));
        let cookie_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("粘贴 B 站 Cookie")
                .masked(true)
        });
        let import_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("选择配置 JSON 文件，也可以粘贴路径")
        });
        let json_input =
            cx.new(|cx| TextareaState::new(window, cx).default_value(config_json(&config)));
        let editors = Self::make_editors(&config, window, cx);
        let initial_color = picker_color(&config.accent_color, cx.theme().mode == ThemeMode::Dark);
        let accent_picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(initial_color));
        let mut subscriptions = vec![cx.subscribe_in(
            &accent_picker, window, |ui, picker, event: &ColorPickerEvent, window, cx| {
                let ColorPickerEvent::Change(Some(color)) = event else { return };
                if ui.exiting { return; }
                let opaque = Hsla { a: 1., ..*color };
                if color.a != 1. {
                    picker.update(cx, |state, cx| state.set_value(opaque, window, cx));
                }
                ui.select_accent(opaque.to_hex(), cx);
            },
        )];
        for editor in &editors {
            let subscription = match editor {
                SettingEditor::Bool(_) | SettingEditor::Choice(_) => continue,
                SettingEditor::Number(input) => {
                    cx.subscribe_in(input, window, |ui, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            ui.dirty = true;
                            cx.notify();
                        }
                    })
                }
                SettingEditor::Text(input) => {
                    cx.subscribe_in(input, window, |ui, _, event: &InputEvent, _, cx| {
                        if matches!(event, InputEvent::Change) {
                            ui.dirty = true;
                            cx.notify();
                        }
                    })
                }
            };
            subscriptions.push(subscription);
        }
        subscriptions.push(cx.subscribe_in(
            &room_input,
            window,
            |ui, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    ui.add_room(window, cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &room_search,
            window,
            |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    ui.room_filter_changed(cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &history_search, window, |ui, _, event: &InputEvent, window, cx| {
                if matches!(event,InputEvent::PressEnter{..}) || (matches!(event,InputEvent::Change) && ui.history_search.read(cx).value().is_empty()) {
                    ui.search_history(window,cx);
                }
            },
        ));
        subscriptions.push(cx.subscribe_in(
            &json_input,
            window,
            |ui, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    ui.json_dirty = true;
                    cx.notify();
                }
            },
        ));
        let weak = cx.weak_entity();
        // 拦截默认销毁：托盘模式先隐藏，否则进入异步安全退出，均由本应用决定关闭时机。
        window.on_window_should_close(cx, move |window, cx| {
            let _ = weak.update(cx, |ui, cx| {
                if ui.config.close_to_tray && ui.tray.is_some() {
                    ui.hide(window, cx);
                } else {
                    ui.request_exit(cx);
                }
            });
            false
        });
        let weak = cx.weak_entity();
        subscriptions.push(window.observe_window_visibility(move |_, window, cx| {
            let _ = weak.update(cx, |ui, cx| ui.sync_visibility(window, cx));
        }));
        let executor = cx.background_executor().clone();
        let timer = cx.spawn_in(window, async move |weak, cx| loop {
            // 后台仍需轮询托盘和退出收尾；1 秒周期将常驻定时唤醒减半。
            executor.timer(Duration::from_secs(1)).await;
            // 嵌套更新可能暂时无法访问窗口；实体仍存活就继续轮询，避免丢失托盘事件和停止收尾。
            let _ = cx.update(|window, cx| weak.update(cx, |ui, cx| ui.tick(window, cx)));
            if weak.upgrade().is_none() {
                break;
            }
        });
        let native = NativeWindow::new(window);
        let (ui_preferences, initial_feedback) = if is_preview {
            (Preferences::default(), initial_feedback)
        } else {
            match Preferences::load(&store::dir()) {
                Ok(preferences) => (preferences, initial_feedback),
                Err(error) => (
                    Preferences::default(),
                    initial_feedback.or_else(|| Some(format!("{error:#}；已使用默认显示方式"))),
                ),
            }
        };
        let mut footer = Footer::default();
        let now = Instant::now();
        match (initial_feedback, &native) {
            (Some(message), _) => footer.show(FeedbackKind::Error, message, now),
            (_, Err(error)) => footer.show(FeedbackKind::Error, format!("窗口接线失败：{error:#}"), now),
            _ if is_preview => footer.show(FeedbackKind::Info, "示例预览 · 使用模拟数据，编辑仅保留在本次窗口", now),
            _ => footer.show(FeedbackKind::Waiting, "正在恢复参与记录…", now),
        }
        let medal_panel = cx.new(|cx| {
            crate::medal_panel::MedalPanel::new(
                shared.clone(),
                is_preview,
                ui_preferences.medals,
                window,
                cx,
            )
        });
        subscriptions.push(cx.subscribe(
            &medal_panel,
            |ui, _, event: &crate::medal_panel::ViewModeChanged, cx| {
                ui.ui_preferences.medals = event.0;
                ui.save_ui_preferences(cx);
            },
        ));
        let log_following = config.log_auto_scroll;
        let mut ui = Self {
            config,
            shared,
            runner: None,
            restoring: !is_preview,
            recovered: None,
            medal_panel,
            tray,
            native: native.ok(),
            ui_suspended: false,
            idle_reclaim: IdleReclaim::default(),
            suspended_focus: None,
            page: Page::Dashboard,
            pending_filter: PendingFilter::All,
            ui_preferences,
            setting_group: "界面",
            log_section: settings::LOG_SECTIONS[0],
            editors,
            accent_picker,
            room_input,
            room_search,
            history_search,
            history_query: Default::default(),
            history_result: Default::default(),
            history_generation: 0,
            history_busy: false,
            history_error: false,
            backup_busy: false,
            room_filter: Default::default(),
            room_filter_open: false,
            cookie_input,
            import_input,
            json_input,
            dirty: false,
            json_dirty: false,
            json_expanded: false,
            footer,
            account: String::new(),
            rooms: Vec::new(),
            logs: Vec::new(),
            log_following,
            saved_log_position: None,
            panels: RecordPanels::default(),
            log_scroll: ListState::new(0, ListAlignment::Top, px(60.)),
            expanded_panel: None,
            workspace_focus: cx.focus_handle(),
            room_scroll: UniformListScrollHandle::default(),
            record_scroll: Default::default(),
            settings_scroll: ScrollHandle::new(),
            account_scroll: ScrollHandle::new(),
            last_revision: u64::MAX,
            last_records_revision: u64::MAX,
            record_snapshot: None,
            last_record_page: None,
            next_record_refresh: None,
            last_refresh: Instant::now() - Duration::from_secs(20),
            last_notice: Instant::now() - Duration::from_secs(10),
            stopping: false,
            exiting: false,
            preview: is_preview,
            _subscriptions: subscriptions,
            _timer: timer,
        };
        window.set_rem_size(px(ui.config.ui_font_size as f32 * 16. / 14.));
        ui.workspace_focus.focus(window, cx);
        if !is_preview {ui.restore_ledger(cx);}
        ui.refresh(window, cx);
        ui
    }

    fn restore_ledger(&self, cx: &mut Context<Self>) {
        let config = self.config.clone();
        let shared = self.shared.clone();
        let task = cx.background_executor().spawn(async move {
            let mut ledger = crate::ledger::Ledger::prepare(&store::dir(), &config, None, false)
                .context("恢复参与记录失败，启动监控时将重新校验")?;
            ledger.attach_view(shared);
            Ok::<_, anyhow::Error>(ledger)
        });
        cx.spawn(async move |weak, cx| {
            let result = task.await;
            let _ = weak.update(cx, |ui, cx| {
                ui.restoring = false;
                ui.last_record_page = None;
                ui.last_refresh = Instant::now() - Duration::from_secs(20);
                match result {
                    Ok(ledger) => {
                        ui.recovered = Some(ledger);
                        if !ui.exiting && ui.footer.current.as_ref().is_some_and(|f| f.message == "正在恢复参与记录…") {
                            ui.footer.show(FeedbackKind::Info, "准备就绪 · 添加房间并保存账号后即可开始监控", Instant::now());
                        }
                    }
                    Err(error) => {
                        ui.shared.lock().unwrap().log(format!("{error:#}"));
                        if !ui.exiting {ui.report(Err(error), "", cx);}
                    }
                }
                cx.notify();
            });
        }).detach();
    }

    fn save_ui_preferences(&mut self, cx: &mut Context<Self>) {
        if !self.preview {
            if let Err(error) = self.ui_preferences.save(&store::dir()) {
                self.report(Err(error), "", cx);
            }
        }
        cx.notify();
    }

    fn toggle_panel(&mut self, panel: DashboardPanel, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.expanded_panel != Some(panel)).then_some(panel);
        if self.expanded_panel == Some(DashboardPanel::Logs) || next == Some(DashboardPanel::Logs) {
            let position = LogPosition::capture(&self.log_scroll, &self.logs);
            position.restore(&self.log_scroll, &self.logs, self.log_following, &self.config);
        }
        self.expanded_panel = next;
        self.workspace_focus.focus(window, cx);
        cx.notify();
    }

    fn resume_log_following(&mut self, cx: &mut Context<Self>) {
        self.log_following = true;
        self.log_scroll.scroll_to_end();
        cx.notify();
    }

    fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.ui_preferences.sidebar_collapsed = !self.ui_preferences.sidebar_collapsed;
        self.save_ui_preferences(cx);
    }

    fn select_accent(&mut self, value: String, cx: &mut Context<Self>) {
        if let Some(index) = settings::SETTINGS.iter().position(|d| d.key == "accent_color") {
            self.editors[index] = SettingEditor::Choice(value);
            self.dirty = true;
            cx.notify();
        }
    }

    fn make_editors(
        config: &Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<SettingEditor> {
        settings::SETTINGS
            .iter()
            .map(|def| {
                let value = settings::get(config, def.key).unwrap_or_default();
                match def.kind {
                    SettingKind::Bool => SettingEditor::Bool(value == "true"),
                    SettingKind::Choice { .. } => SettingEditor::Choice(value),
                    SettingKind::Number { .. } => SettingEditor::Number(
                        cx.new(|cx| InputState::new(window, cx).default_value(value)),
                    ),
                    SettingKind::Text { .. } => SettingEditor::Text(
                        cx.new(|cx| TextareaState::new(window, cx).default_value(value)),
                    ),
                }
            })
            .collect()
    }
    fn report(&mut self, result: Result<()>, success: impl Into<String>, cx: &mut Context<Self>) {
        let now = Instant::now();
        match result {
            Ok(()) => self.footer.show(FeedbackKind::Info, success, now),
            Err(error) => self.footer.show(FeedbackKind::Error, format!("操作失败：{error:#}"), now),
        }
        cx.notify();
    }
    fn sync_editors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_form(window, cx);
        self.sync_json(window, cx);
    }
    fn sync_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let color = picker_color(&self.config.accent_color, cx.theme().mode == ThemeMode::Dark);
        self.accent_picker.update(cx, |picker, cx| {
            picker.set_open(false, cx);
            picker.set_value(color, window, cx);
        });
        for (editor, def) in self.editors.iter_mut().zip(settings::SETTINGS) {
            let value = settings::get(&self.config, def.key).unwrap_or_default();
            match editor {
                SettingEditor::Bool(checked) => *checked = value == "true",
                SettingEditor::Choice(selected) => *selected = value,
                SettingEditor::Number(input) => {
                    input.update(cx, |input, cx| input.set_value(value, window, cx))
                }
                SettingEditor::Text(input) => {
                    input.update(cx, |input, cx| input.set_value(value, window, cx))
                }
            }
        }
        self.dirty = false;
    }
    fn sync_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let json = config_json(&self.config);
        self.json_input
            .update(cx, |input, cx| input.set_value(json, window, cx));
        self.json_dirty = false;
    }
    /// 在配置副本上逐项校验，任何输入无效都不替换当前生效配置。
    fn draft(&self, cx: &App) -> Result<Config> {
        let mut next = self.config.clone();
        for (editor, def) in self.editors.iter().zip(settings::SETTINGS) {
            let value = match editor {
                SettingEditor::Bool(checked) => checked.to_string(),
                SettingEditor::Choice(selected) => selected.clone(),
                SettingEditor::Number(input) => input.read(cx).value().to_string(),
                SettingEditor::Text(input) => input.read(cx).value().to_string(),
            };
            // 禁用的输入仍可保留合法草稿。无效草稿则沿用已保存的上限，不阻止保存。
            if let Err(error) = settings::set(&mut next, def.key, &value) {
                if def.key != "log_detail_limit" || next.log_detail_limit_enabled {
                    return Err(error);
                }
            }
        }
        Ok(next)
    }
    /// 统一校验、保存和热更新入口；预览仅应用内存状态，不写用户数据。
    /// 正式模式先写配置，再通知 Runner；后续应用失败不会回滚已成功保存的文件。
    fn persist(
        &mut self,
        mut next: Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<()> {
        next.validate()?;
        ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
        if !self.preview {
            let startup_changed = next.start_with_windows != self.config.start_with_windows;
            if startup_changed {
                crate::startup::apply(next.start_with_windows)?;
            }
            if let Err(error) = store::save(&next) {
                if startup_changed {
                    crate::startup::apply(self.config.start_with_windows)
                        .context("保存配置失败，且恢复 Windows 开机启动项也失败")?;
                }
                return Err(error);
            }
        }
        if let Some(runner) = &self.runner {
            runner.update_config(next.clone())?;
        }
        self.medal_panel
            .update(cx, |panel, _| panel.set_request_gap_ms(next.request_gap_ms));
        {
            let mut state = self.shared.lock().unwrap();
            if self.runner.is_none() {
                state.configure_logs(Arc::new(next.clone()));
            }
            state.event(LogEvent::Monitor, if self.preview {
                "示例设置已应用到当前预览"
            } else {
                "设置已保存并应用"
            });
        }
        let resized = next.window_width != self.config.window_width
            || next.window_height != self.config.window_height;
        let appearance_changed = next.theme_mode != self.config.theme_mode
            || next.accent_color != self.config.accent_color
            || next.ui_font_size != self.config.ui_font_size;
        self.config = next;
        if appearance_changed {
            Theme::change(
                theme_mode(&self.config, window.appearance()),
                Some(window),
                cx,
            );
            apply_theme(&self.config, cx);
            window.set_rem_size(px(self.config.ui_font_size as f32 * 16. / 14.));
        }
        if resized {
            if window.is_maximized() {
                window.zoom_window();
            }
            let display_size = window.display(cx).map(|display| display.bounds().size);
            window.resize(window_size(&self.config, display_size));
        }
        self.rooms
            .retain(|room| self.config.rooms.contains(&room.source));
        self.last_record_page = None;
        self.last_refresh = Instant::now() - Duration::from_secs(20);
        Ok(())
    }
    fn save_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| {
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let next = self.draft(cx)?;
            self.persist(next, window, cx)
        })();
        if result.is_ok() {
            self.sync_editors(window, cx);
        }
        self.report(
            result,
            if self.preview {
                "示例设置已应用，仅本次预览有效"
            } else {
                "全部设置已保存并应用"
            },
            cx,
        );
    }
    /// 快捷主题操作只更新主题项，保留其余表单草稿，但禁止覆盖未应用的 JSON。
    fn toggle_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let mut next = self.config.clone();
            next.theme_mode = if cx.theme().mode == ThemeMode::Dark {
                "light"
            } else {
                "dark"
            }
            .into();
            self.persist(next, window, cx)?;
            for (editor, def) in self.editors.iter_mut().zip(settings::SETTINGS) {
                if def.key == "theme_mode" {
                    *editor = SettingEditor::Choice(self.config.theme_mode.clone());
                }
            }
            self.sync_json(window, cx);
            Ok(())
        })();
        self.report(result, "主题已保存", cx);
    }
    fn save_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.json_input.read(cx).value();
        let mut notice = None;
        let result = (|| {
            ensure!(!self.dirty, "设置表单有未保存修改，请先保存或放弃修改");
            let (next, warning) = store::import_settings(&text, self.runner.is_some())?;
            notice = warning;
            self.persist(next, window, cx)
        })();
        if result.is_ok() {
            self.sync_editors(window, cx);
        }
        self.report(result, notice.unwrap_or("JSON 配置已应用，请核对参与设置"), cx);
    }
    fn room_filter_changed(&self, cx: &mut Context<Self>) {
        self.room_scroll.scroll_to_item_strict(0, ScrollStrategy::Top);
        cx.notify();
    }
    fn clear_room_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.room_filter = Default::default();
        self.room_search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.room_filter_changed(cx);
    }
    fn add_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let id = room_id(&self.room_input.read(cx).value())
                .context("请输入有效房间号或直播间链接")?;
            ensure!(!self.config.rooms.contains(&id), "该房间已在列表中");
            let mut next = self.config.clone();
            next.rooms.push(id);
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            self.room_input
                .update(cx, |input, cx| input.set_value("", window, cx));
            Ok(())
        })();
        self.last_refresh = Instant::now() - Duration::from_secs(20);
        self.report(result, "房间已添加", cx);
    }
    fn toggle_live_notice(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let mut next=self.config.clone();
        let enable=!next.live_notice_rooms.contains(&id);
        let result=(|| -> Result<()> {
            ensure!(!self.json_dirty,"请先应用或重置高级 JSON");
            ensure!(next.rooms.contains(&id),"房间已移除");
            if enable {next.live_notice_rooms.push(id);}else{next.live_notice_rooms.retain(|r|*r!=id);}
            self.persist(next,window,cx)?;
            self.sync_json(window,cx);
            Ok(())
        })();
        let message=if !enable {"已关闭该房间的开播提醒"}else if !self.config.notifications_enabled||!self.config.notify_live {"已保存，请在系统通知设置中开启开播提醒"}else{"已开启该房间的开播提醒"};
        self.report(result,message,cx);
    }
    fn remove_room(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.stopping && !self.exiting, "正在停止监控，请稍候");
            ensure!(
                !self.json_dirty,
                "高级 JSON 有未应用修改，请先应用或重置 JSON"
            );
            let mut next = self.config.clone();
            next.rooms.retain(|room| *room != id);
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            self.rooms.retain(|room| room.source != id);
            Ok(())
        })();
        self.last_refresh = Instant::now() - Duration::from_secs(20);
        self.report(result, "已移除房间", cx);
    }
    /// 仅以已保存且无冲突的配置启动；Api 复用勋章面板的账号级限速与签名状态。
    fn start(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不连接账号或网络");
            ensure!(!self.restoring && !self.exiting, "正在恢复记录或退出，请稍候");
            ensure!(self.runner.is_none(), "监控已在运行");
            ensure!(
                !self.dirty && !self.json_dirty,
                "有未保存的设置，请先保存或放弃修改"
            );
            ensure!(!self.config.rooms.is_empty(), "请先添加房间");
            let api = self.account_api(cx)?;
            self.runner = Some(Runner::start(
                self.config.clone(),
                api,
                self.shared.clone(),
                self.recovered.take(),
            )?);
            self.stopping = false;
            self.shared.lock().unwrap().event(LogEvent::Monitor, "正在校验参与记录");
            Ok(())
        })();
        self.report(result, "正在启动监控", cx);
    }
    fn account_api(&mut self, cx: &mut Context<Self>) -> Result<Api> {
        let gap = self.config.request_gap_ms;
        self.medal_panel
            .update(cx, |panel, _| panel.account_api(gap))
    }
    /// “暂停监控”会请求本轮监控和勋章任务结束，区别于勋章页可恢复的批次暂停。
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.medal_panel.update(cx, |panel, cx| panel.stop(cx));
        if let Some(runner) = &self.runner {
            runner.stop();
            self.stopping = true;
        }
        if self.stopping {
            self.footer.show(FeedbackKind::Waiting, "正在暂停，等待后台请求安全结束", Instant::now());
            cx.notify();
            return;
        }
        let message = if self.medal_panel.read(cx).busy() {
            "已请求停止勋章任务，可在勋章墙查看进度"
        } else {
            "监控已暂停"
        };
        self.report(Ok(()), message, cx);
    }
    /// 先拒绝后续工作，再发停止信号；由 tick 在所有工作句柄完成后真正退出。
    fn request_exit(&mut self, cx: &mut Context<Self>) {
        self.exiting = true;
        self.medal_panel.update(cx, |panel, cx| panel.shutdown(cx));
        if let Some(runner) = &self.runner {
            runner.stop();
            self.stopping = true;
        }
        if !self.restoring && !self.backup_busy && self.runner.is_none() && !self.medal_panel.read(cx).busy() {
            cx.quit();
        } else {
            self.footer.show(FeedbackKind::Waiting, "正在安全退出，等待后台任务结束…", Instant::now());
            cx.notify();
        }
    }
    fn hide(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            let tray = self.tray.as_ref().context("示例预览不隐藏到托盘")?;
            // 必须先确认托盘可用再隐藏，避免主窗口隐藏后失去恢复入口。
            tray.install()?;
            self.native.context("窗口句柄不可用，无法隐藏")?.hide();
            Ok(())
        })();
        self.report(result, "窗口已隐藏，可从托盘恢复", cx);
        self.sync_visibility(window, cx);
    }

    /// 只释放工作台的展示副本，后台房间状态与有界日志队列仍继续更新。
    fn release_dashboard_view(&mut self) {
        self.saved_log_position = Some(LogPosition::capture(&self.log_scroll, &self.logs));
        self.log_scroll.reset(0);
        self.rooms = Vec::new();
        self.logs = Vec::new();
    }

    /// 只在隐藏/最小化状态边沿执行挂起与恢复；失去焦点不会触发资源释放。
    fn sync_visibility(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let background = self.native.is_some_and(NativeWindow::background);
        if background == self.ui_suspended {
            return;
        }
        self.ui_suspended = background;
        if background {
            self.footer.hover(false, Instant::now());
        }
        self.idle_reclaim.visibility_changed(background, Instant::now());
        self.last_revision = u64::MAX;
        self.last_records_revision = u64::MAX;
        self.last_record_page = None;
        self.next_record_refresh = None;
        if background {
            // 保留编辑器实体及其撤销、草稿状态，只释放可重建的展示快照、图片资源和旧帧。
            self.suspended_focus = window.focused(cx);
            window.blur(cx);
            if self.page == Page::Dashboard {
                self.release_dashboard_view();
            }
            self.remember_record_position();
            self.panels = RecordPanels::default();
            self.record_snapshot = None;
            self.clear_history();
            // 房间虚拟列表的句柄只记偏移和行高，保留它即可恢复原来的阅读位置。
            self.record_scroll.suspend();
            for scroll in [
                &mut self.settings_scroll,
                &mut self.account_scroll,
            ] {
                let offset = scroll.offset();
                *scroll = ScrollHandle::new();
                scroll.set_offset(offset);
            }
            self.medal_panel
                .update(cx, |panel, cx| panel.suspend_ui(window, cx));
            let weak = cx.weak_entity();
            // 隐藏窗口不再正常绘帧；延后两次空绘制且不呈现，先释放旧帧，
            // 再释放因旧帧存活而被 GPUI 保留的文本布局。执行前复核窗口仍在挂起中。
            window.defer(cx, move |window, cx| {
                if weak.upgrade().is_some_and(|ui| ui.read(cx).ui_suspended) {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    window.refresh();
                    window.draw(cx).clear(cx);
                }
            });
        } else {
            if let Some(focus) = self.suspended_focus.take() {
                window.focus(&focus, cx);
            }
            self.refresh(window, cx);
            self.medal_panel.update(cx, |panel, cx| {
                panel.tick(window, cx, self.page == Page::Medals)
            });
        }
        cx.notify();
    }
    fn test_notice(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(
                self.config.notifications_enabled,
                "请先保存开启系统通知的设置"
            );
            self.tray
                .as_ref()
                .context("示例预览不发送系统通知")?
                .send_notice(
                    "通知测试",
                    "点击这条通知，返回助手的系统通知设置。",
                    crate::notification::Target::Settings,
                    &self.config,
                )
        })();
        self.report(
            result,
            "正在发送测试通知…",
            cx,
        );
    }
    /// 两类账号任务均结束后才替换凭据，并清理旧 Api、勋章视图及任务弹幕草稿。
    fn save_cookie(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不保存账号");
            ensure!(self.runner.is_none(), "请先暂停监控");
            ensure!(!self.medal_panel.read(cx).busy(), "请先停止勋章任务");
            let cookie = self.cookie_input.read(cx).value();
            ensure!(!cookie.trim().is_empty(), "请粘贴 Cookie");
            store::save_cookie(cookie.trim())?;
            self.medal_panel
                .update(cx, |panel, cx| panel.reset(window, cx))
        })();
        if result.is_ok() {
            self.cookie_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.report(result, "账号已通过 Windows 加密保存", cx);
    }
    fn import_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let mut notice = None;
        let result = (|| -> Result<()> {
            ensure!(self.runner.is_none(), "请先暂停监控");
            ensure!(
                !self.dirty && !self.json_dirty,
                "请先保存或放弃未保存的设置"
            );
            ensure!(
                std::fs::metadata(path)?.len() <= 2 * 1024 * 1024,
                "配置文件超过 2 MiB 限制"
            );
            let text = std::fs::read_to_string(path).context("读取配置文件失败")?;
            let (next, warning) = store::import_settings(&text, false)?;
            notice = warning;
            self.persist(next, window, cx)
        })();
        if result.is_ok() {
            self.sync_editors(window, cx);
        }
        self.report(result, notice.unwrap_or("配置已导入，请核对参与设置"), cx);
    }
    /// 文件选择器只填写路径，不自动导入；用户取消不作为错误提示。
    fn browse_config(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择配置 JSON".into()),
        });
        cx.spawn_in(window, async move |weak, cx| {
            let result = paths.await;
            let _ = cx.update(|window, cx| {
                weak.update(cx, |ui, cx| match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.first() {
                            ui.import_input.update(cx, |input, cx| {
                                input.set_value(path.to_string_lossy().to_string(), window, cx)
                            });
                            cx.notify();
                        }
                    }
                    Ok(Ok(None)) => {}
                    Ok(Err(error)) => ui.report(Err(error), "", cx),
                    Err(_) => ui.report(Err(anyhow::anyhow!("文件选择器已关闭")), "", cx),
                })
            });
        })
        .detach();
    }
    /// 导出当前生效配置，不导出表单/JSON 草稿；Cookie 单独保存，不属于 Config。
    fn export(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不写入数据目录");
            std::fs::create_dir_all(store::dir())?;
            std::fs::write(
                store::dir().join("export-config.json"),
                serde_json::to_vec_pretty(&self.config)?,
            )?;
            Ok(())
        })();
        self.report(
            result,
            format!(
                "配置已导出到 {}",
                store::dir().join("export-config.json").display()
            ),
            cx,
        );
    }
    fn backup_database(&mut self,cx:&mut Context<Self>) {
        if self.preview || self.exiting || self.backup_busy {return;}
        self.backup_busy=true;
        cx.notify();
        let task=cx.background_executor().spawn(async {crate::database::backup(&store::dir())});
        cx.spawn(async move |weak,cx| {
            let result=task.await;
            let _=weak.update(cx,|ui,cx| {
                ui.backup_busy=false;
                match result {
                    Ok(file)=>ui.report(Ok(()),format!("备份已校验并保存到 {}",file.display()),cx),
                    Err(e)=>ui.report(Err(e),"",cx),
                }
            });
        }).detach();
    }
    fn open_data(&mut self, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不打开本地数据目录");
            std::fs::create_dir_all(store::dir())?;
            open_target(&store::dir().to_string_lossy())
        })();
        self.report(result, "已打开数据目录", cx);
    }
    fn open_room(&mut self, room: u64, cx: &mut Context<Self>) -> bool {
        let result = (|| -> Result<()> {
            ensure!(!self.preview, "示例预览不打开外部直播间");
            open_target(&crate::notification::room_url(room)?)
        })();
        let opened = result.is_ok();
        self.report(result, "已请求浏览器打开直播间", cx);
        opened
    }
    /// 固定轻量轮询处理托盘、线程回收及通知；后台挂起时跳过展示快照刷新。
    fn tick(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let events = self
            .tray
            .as_ref()
            .map(|tray| tray.poll())
            .unwrap_or_default();
        for event in events {
            match event {
                tray::Event::Restore => {
                    if let Some(native) = self.native {
                        native.restore(window);
                    }
                }
                tray::Event::Activate(target) => self.activate_notice(target, window, cx),
                tray::Event::TestSent(native) => self.report(Ok(()), if native {
                    "Windows 已接受测试通知，显示与声音受系统设置影响"
                } else { "已使用兼容托盘通知，显示时长由系统决定" }, cx),
                tray::Event::NoticeError(error) => {
                    self.shared.lock().unwrap().log(format!("系统通知发送失败：{error}"));
                    self.report(Err(anyhow::anyhow!(error)), "", cx);
                }
                tray::Event::Pause => self.stop(cx),
                tray::Event::Exit => self.request_exit(cx),
                tray::Event::Error(error) => {
                    self.report(Err(anyhow::anyhow!(error)), "", cx);
                    if let Some(native) = self.native {
                        native.restore(window);
                    }
                }
            }
        }
        self.sync_visibility(window, cx);
        // 先处理唤回、退出和原生可见性变化。不要在持有后台状态锁时整理堆。
        if !self.exiting && self.idle_reclaim.take_due(Instant::now()) {
            native::reclaim_idle_memory();
        }
        let medals_finished = self.medal_panel.update(cx, |panel, cx| {
            let busy = panel.busy();
            panel.tick(window, cx, !self.ui_suspended && self.page == Page::Medals);
            busy && !panel.busy()
        });
        if medals_finished && !self.ui_suspended {
            // 后台任务结束时，工作台快捷入口及账号页也要解除禁用。
            cx.notify();
        }
        if !self.ui_suspended {
            let mode = theme_mode(&self.config, window.appearance());
            if cx.theme().mode != mode {
                Theme::change(mode, Some(window), cx);
                apply_theme(&self.config, cx);
            }
        }
        let now = Instant::now();
        if self.footer.expire(now) && !self.ui_suspended {
            cx.notify();
        }
        if self.runner.as_ref().is_some_and(Runner::finished) {
            self.runner.take();
            if !self.exiting && !self.footer.current.as_ref().is_some_and(Feedback::is_error) {
                let message = if self.stopping { "监控已暂停" } else { "监控已结束，详情见运行动态" };
                self.footer.show(FeedbackKind::Info, message, now);
            }
            self.stopping = false;
            self.last_refresh = Instant::now() - Duration::from_secs(20);
            cx.notify();
        }
        if self.exiting && !self.restoring && !self.backup_busy && self.runner.is_none() && !self.medal_panel.read(cx).busy() {
            cx.quit();
            return;
        }
        let background = self.native.is_some_and(NativeWindow::background);
        let (notice, warning) = {
            let mut state = self.shared.lock().unwrap();
            // 状态栏独立于工作台的日志快照，挂起时保留最新一条，恢复后再显示。
            let warning = if self.ui_suspended || self.exiting || !self.footer.accepts_warning() {
                None
            } else {
                state.logs.take_warning()
            };
            // 不满足最新设置的通知直接丢弃，不在切换后台后积压补发；每十秒最多取一条。
            state
                .notifications
                .retain(|notice| notice.allowed(&self.config, background));
            let notice = if self.last_notice.elapsed() >= Duration::from_secs(10) {
                state.notifications.pop_front()
            } else {
                None
            };
            (notice, warning)
        };
        if warning.is_some_and(|line| self.footer.warn(line, now)) {
            cx.notify();
        }
        if let Some(notice) = notice {
            self.last_notice = Instant::now();
            if let Some(tray) = &self.tray {
                if let Err(error) =
                    tray.send_notice(&notice.title, &notice.body, notice.kind.target(), &self.config)
                {
                    self.shared
                        .lock()
                        .unwrap()
                        .log(format!("系统通知发送失败：{error:#}"));
                }
            }
        }
        if !self.ui_suspended
            && self.last_refresh.elapsed() >= Duration::from_secs(self.config.ui_refresh_seconds)
        {
            self.refresh(window, cx);
        }
    }
    fn paged(&self)->bool { !self.preview && matches!(self.page,Page::History|Page::Ended) }
    fn clear_history(&mut self) {
        self.history_generation+=1;
        self.history_busy=false;
        self.history_error=false;
        self.history_result=Default::default();
    }
    fn search_history(&mut self,window:&mut Window,cx:&mut Context<Self>){
        self.history_query.search=self.history_search.read(cx).value().trim().to_owned();
        self.history_page(0,window,cx);
    }
    fn history_page(&mut self,page:usize,window:&mut Window,cx:&mut Context<Self>) {
        self.history_query.page=page;
        self.clear_history();
        self.record_scroll.top();
        self.last_record_page=None;
        self.refresh(window,cx);
        cx.notify();
    }
    fn query_history(&mut self,cx:&mut Context<Self>) {
        if self.restoring {return;}
        self.history_query.ended=self.page==Page::Ended;
        self.history_query.limit=self.config.history_display_limit as usize;
        let query=self.history_query.clone();
        let generation=self.history_generation;
        let revision=self.last_records_revision;
        self.history_busy=true;
        self.history_error=false;
        let task=cx.background_executor().spawn(async move {crate::database::history(&store::dir(),&query,crate::model::now())});
        cx.spawn(async move |weak,cx| {
            let result=task.await;
            let _=weak.update(cx,|ui,cx| {
                if ui.history_generation!=generation {return;}
                ui.history_busy=false;
                if ui.shared.lock().unwrap().records_revision!=revision {
                    ui.last_records_revision=u64::MAX;
                    ui.last_refresh=Instant::now()-Duration::from_secs(20);
                    cx.notify();
                    return;
                }
                match result {
                    Ok(history)=>{
                        ui.remember_record_position();
                        ui.history_query.page=history.page;
                        ui.history_result=history;
                        ui.display_history(crate::model::now());
                    }
                    Err(error)=>{ui.history_error=true;ui.report(Err(error),"",cx);}
                }
                cx.notify();
            });
        }).detach();
    }
    fn display_history(&mut self,now:u64) {
        let (page,next)=crate::lottery_display::ordered_panels(&self.history_result.rows,now,self.history_query.limit,RecordPage::History);
        if self.page==Page::Ended {self.panels.ended=page.history;} else {self.panels.history=page.history;}
        if let Some(deadline)=next {self.next_record_refresh=Some(self.next_record_refresh.unwrap_or(deadline).min(deadline));}
    }
    /// 按版本及时间边界更新可见页；无变化不请求重绘，也不为非记录页构建记录行。
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ui_suspended {
            return;
        }
        self.last_refresh = Instant::now();
        let state = self.shared.lock().unwrap();
        let mut changed = false;
        let state_changed = self.last_revision != state.revision;
        self.last_revision = state.revision;
        if self.account != state.account {
            self.account.clone_from(&state.account);
            changed = true;
        }
        if self.page == Page::Dashboard {
            if state_changed && !self.logs.iter().eq(state.logs.iter()) {
                let position = self.saved_log_position.take().unwrap_or_else(|| {
                    LogPosition::capture(&self.log_scroll, &self.logs)
                });
                if !position.at_bottom {
                    self.log_following = false;
                }
                self.logs.clear();
                self.logs.extend(state.logs.iter().cloned());
                position.restore(&self.log_scroll, &self.logs, self.log_following, &self.config);
                changed = true;
            }
        } else {
            self.logs = Vec::new();
            self.rooms = Vec::new();
        }
        if self.page == Page::Dashboard && state_changed {
            // 配置房间号决定行顺序与删除身份；缺少后台状态时保留一行“待确认”占位。
            let room_index: HashMap<_, _> =
                state.rooms.iter().map(|room| (room.source, room)).collect();
            let rooms = self
                .config
                .rooms
                .iter()
                .map(|id| room_index.get(id).copied());
            let same_rooms = self.rooms.len() == self.config.rooms.len()
                && self
                    .rooms
                    .iter()
                    .zip(rooms.clone())
                    .zip(&self.config.rooms)
                    .all(|((old, next), id)| {
                        next.map_or_else(
                            || {
                                old.source == *id
                                    && old.id == *id
                                    && old.name.is_empty()
                                    && old.title.is_empty()
                                    && old.live.is_none()
                                    && !old.connected
                            },
                            |next| old == next,
                        )
                    });
            if !same_rooms {
                self.rooms = rooms
                    .zip(&self.config.rooms)
                    .map(|(room, id)| {
                        room.cloned().unwrap_or_else(|| RoomSnapshot {
                            source: *id,
                            id: *id,
                            ..Default::default()
                        })
                    })
                    .collect::<Vec<_>>();
                changed = true;
            }
        }
        let page = match self.page {
            Page::Pending => RecordPage::Pending(self.pending_filter),
            Page::Active => RecordPage::Active,
            Page::Ended => RecordPage::Ended,
            Page::History => RecordPage::History,
            _ => RecordPage::Counts,
        };
        let now = crate::model::now();
        let paged=self.paged();
        let mut query=false;
        let mut refresh_history=false;
        let revision=state.records_revision;
        let archived=state.record_total.saturating_sub(state.records.len());
        let fresh=self.record_snapshot.as_ref().is_none_or(|s|s.revision!=revision)
            .then(||state.records.clone());
        drop(state);
        if let Some(rows)=fresh {
            self.record_snapshot=Some(crate::lottery_display::RecordSnapshot::new(revision,rows));
        }
        if self.last_records_revision != revision
            || self.last_record_page != Some(page)
            || self
                .next_record_refresh
                .is_some_and(|deadline| now >= deadline)
        {
            let (mut panels, next_refresh) = self.record_snapshot.as_ref().unwrap().panels(
                now,
                self.config.history_display_limit as usize,
                if paged {RecordPage::Counts}else{page},
            );
            let state=self.shared.lock().unwrap();
            if state.records_revision!=revision {
                drop(state);
                self.last_refresh=Instant::now()-Duration::from_secs(20);
                if changed {cx.notify();}
                return;
            }
            drop(state);
            panels.history_count+=archived;
            panels.ended_count+=archived;
            query=paged && (self.last_records_revision!=revision || self.last_record_page!=Some(page)
                || (self.page==Page::Ended && panels.ended_count!=self.panels.ended_count));
            refresh_history=paged;
            self.last_records_revision = revision;
            self.last_record_page = Some(page);
            self.next_record_refresh = next_refresh;
            if self.panels != panels {
                self.remember_record_position();
                self.panels = panels;
                changed = true;
            }
        }
        if refresh_history {self.display_history(now);}
        if query {
            if self.history_busy {self.last_records_revision=u64::MAX;}else{self.query_history(cx);}
        }
        if changed {
            cx.notify();
        }
        let _ = window;
    }
}
fn config_json(config: &Config) -> String {
    serde_json::to_string_pretty(config).unwrap_or_else(|_| "{}".into())
}
/// 交给 Windows Shell 打开内部构造的直播间 URL 或数据目录，不经命令解释器拼接命令。
fn open_target(target: &str) -> Result<()> {
    ensure!(!target.contains('\0'), "打开目标包含无效字符");
    let target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    let verb: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
    let result = unsafe {
        windows_sys::Win32::UI::Shell::ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    ensure!(
        result as isize > 32,
        "系统打开失败（错误码 {}）",
        result as isize
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{log_row_height, Config, IdleReclaim, LogEntry, LogPosition, View};
    use gpui_kit::{px, ListAlignment, ListOffset, ListState};
    use std::time::{Duration, Instant};

    #[test]
    fn reclaim_runs_once_per_continuous_suspension() {
        let mut reclaim = IdleReclaim::default();
        let start = Instant::now();
        assert!(!reclaim.take_due(start));
        reclaim.visibility_changed(true, start);
        assert!(!reclaim.take_due(start + Duration::from_millis(1999)));
        assert!(reclaim.take_due(start + Duration::from_secs(2)));
        assert!(!reclaim.take_due(start + Duration::from_secs(60)));
        reclaim.visibility_changed(false, start + Duration::from_secs(61));
        reclaim.visibility_changed(true, start + Duration::from_secs(62));
        assert!(reclaim.take_due(start + Duration::from_secs(65)));
    }

    #[test]
    fn restoring_cancels_pending_reclaim_even_on_the_deadline() {
        let mut reclaim = IdleReclaim::default();
        let start = Instant::now();
        for seconds in [1, 2] {
            reclaim.visibility_changed(true, start);
            reclaim.visibility_changed(false, start + Duration::from_secs(seconds));
            assert!(!reclaim.take_due(start + Duration::from_secs(5)));
        }
    }

    fn sample_logs() -> Vec<LogEntry> {
        let mut view = View::default();
        for i in 0..20 {
            view.log(format!("第 {i} 条\n第二行"));
        }
        view.logs.iter().cloned().collect()
    }

    #[test]
    fn reading_position_survives_suspension_and_middle_eviction() {
        let mut rows = sample_logs();
        let cfg = Config::default();
        let scroll = ListState::new(0, ListAlignment::Top, px(60.));
        scroll.reset_with_uniform_height(rows.len(), log_row_height(&cfg));
        scroll.scroll_to(ListOffset { item_ix: 7, offset_in_item: px(16.) });
        let position = LogPosition::capture(&scroll, &rows);
        scroll.reset(0);
        rows.remove(3);
        position.restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.item_count(), rows.len());
        assert_eq!(scroll.logical_scroll_top(), ListOffset { item_ix: 6, offset_in_item: px(16.) });

        let position = LogPosition::capture(&scroll, &rows);
        rows.remove(6);
        position.restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.logical_scroll_top(), ListOffset { item_ix: 6, offset_in_item: px(0.) });
    }

    #[test]
    fn dashboard_shortcuts_target_rooms_logs_and_current_panel() {
        use super::DashboardPanel::{self, Logs, Rooms};
        let plain = super::Modifiers::default();
        let logs = super::Modifiers { control: true, alt: true, ..plain };
        let rooms = super::Modifiers { shift: true, ..logs };
        for current in [None, Some(Rooms), Some(Logs)] {
            assert_eq!(DashboardPanel::shortcut("enter", rooms, current), Some(Rooms));
            assert_eq!(DashboardPanel::shortcut("enter", logs, current), Some(Logs));
            assert_eq!(DashboardPanel::shortcut("escape", plain, current), current);
            assert_eq!(DashboardPanel::shortcut("enter", plain, current), None);
        }
    }

    #[test]
    fn log_follow_respects_setting_and_empty_list() {
        let rows = sample_logs();
        let mut cfg = Config::default();
        let scroll = ListState::new(0, ListAlignment::Top, px(60.));
        LogPosition::capture(&scroll, &[]).restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.logical_scroll_top().item_ix, rows.len());
        LogPosition::capture(&scroll, &rows).restore(&scroll, &[], cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.item_count(), 0);
        cfg.log_auto_scroll = false;
        LogPosition::capture(&scroll, &[]).restore(&scroll, &rows, cfg.log_auto_scroll, &cfg);
        assert_eq!(scroll.logical_scroll_top(), ListOffset::default());
    }
}
