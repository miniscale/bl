//! 本地布局偏好及列表/卡片切换控件，独立于监控配置和设置草稿保存。
use anyhow::{Context as _, Result};
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        ActiveTheme, Icon, Sizable, ThemeMode,
    },
    div,
    prelude::*,
    rgb, App, Div, Hsla, ParentElement, Styled, Window,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path, rc::Rc};

/// 主窗口、勋章墙和浮层共用。主题色始终取自当前已应用的设置。
#[derive(Clone, Copy)]
pub(crate) struct Palette {
    pub bg: Hsla,
    pub panel: Hsla,
    pub soft: Hsla,
    pub ink: Hsla,
    pub muted: Hsla,
    pub line: Hsla,
    pub accent: Hsla,
    pub tint: Hsla,
    pub green: Hsla,
    pub amber: Hsla,
    pub blue: Hsla,
    pub purple: Hsla,
    pub danger: Hsla,
}

impl Palette {
    // 主色和选中衬底取运行中主题，其余中性色按当前深浅模式配对，避免读尚未保存的表单值。
    pub fn new(cx: &App) -> Self {
        Self::for_mode(
            cx.theme().mode == ThemeMode::Dark,
            cx.theme().primary,
            cx.theme().selection,
        )
    }

    pub fn for_mode(dark: bool, accent: Hsla, tint: Hsla) -> Self {
        let tone = |light, night| rgb(if dark { night } else { light }).into();
        Self {
            bg: tone(0xf3f5f9, 0x10131a),
            panel: tone(0xffffff, 0x1b202a),
            soft: tone(0xf5f7fb, 0x262d3a),
            ink: tone(0x182033, 0xf3f5fa),
            muted: tone(0x53617a, 0xbac6da),
            line: tone(0xe0e5ef, 0x353f52),
            accent,
            tint,
            green: tone(0x106a50, 0x69dfb5),
            amber: tone(0x925008, 0xffc47b),
            blue: tone(0x2057ac, 0x8bbcff),
            purple: tone(0x7041be, 0xc8aaff),
            danger: tone(0xb42349, 0xff9da9),
        }
    }

    /// 仅定义面板外框；列表、表单与勋章墙分别管理内容边距和滚动区域。
    pub fn panel_frame(self, content: Div) -> Div {
        content
            .bg(self.panel)
            .border_1()
            .border_color(self.line)
            .rounded_xl()
    }

    pub fn segment_bar(self) -> Div {
        div()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(self.panel)
            .border_1()
            .border_color(self.line)
    }

    pub fn segment(self, button: Button, selected: bool) -> Button {
        button
            .ghost()
            .small()
            .rounded_md()
            .toggled(selected)
            .when(selected, |b| {
                b.bg(self.tint)
                    .text_color(self.accent)
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
            })
            .when(!selected, |b| b.text_color(self.muted))
    }

    pub fn empty_icon(self, name: IconName) -> Div {
        div()
            .flex_shrink_0()
            .p_3()
            .rounded_full()
            .bg(self.tint)
            .text_color(self.accent)
            .child(Icon::new(name).size_6())
    }

    /// 中性标签和强调标签沿用主题背景，其他状态色降低不透明度后用作标签衬底。
    pub fn wash(self, color: Hsla) -> Hsla {
        if color == self.muted {
            self.soft
        } else if color == self.accent {
            self.tint
        } else {
            color.opacity(0.09)
        }
    }
}

const BASE_FONT_SIZE: f32 = 14.;
const BASE_REM_SIZE: f32 = 16.;

/// 使用已应用的配置字号，将布局基准尺寸缩放到逻辑像素。
pub(crate) fn font_scale(font_size: u64) -> f32 {
    font_size as f32 / BASE_FONT_SIZE
}

/// 保留窗口原有的先乘后除顺序。
pub(crate) fn rem_size(font_size: u64) -> f32 {
    font_size as f32 * BASE_REM_SIZE / BASE_FONT_SIZE
}

/// 按基准字号折算，保证侧栏、表头和实际内容使用同一宽度基准。
pub fn sidebar_width(collapsed: bool) -> f32 {
    if collapsed {
        64.
    } else {
        188.
    }
}

/// 先将窗口宽度折回默认字号，再扣除当前侧栏和两侧留白，避免字号缩放被计算两次。
pub fn content_width(width: f32, scale: f32, collapsed: bool) -> f32 {
    (width / scale - sidebar_width(collapsed) - 40.).max(0.)
}

// 枚举按小写下划线格式保存。记录页默认使用列表，勋章墙在偏好默认值中单独指定卡片模式。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    #[default]
    List,
    Cards,
}

/// 趋势图的两项指标共用此偏好。新版模式在旧版本中回退为柱状图，保留其余偏好。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrendChartMode {
    Line,
    #[default]
    #[serde(other)]
    Bar,
}

/// 手动查询和点赞的范围，不修改勋章墙的勾选名单。
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TaskScope {
    Filtered,
    #[default]
    AllSelected,
}

// 勋章筛选属于界面偏好；highlights 记录边框高亮条件，可同时启用多项。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct MedalFilters {
    pub filter: crate::medal::Filter,
    pub task_scope: TaskScope,
    pub search: String,
    pub highlights: Vec<crate::medal::Filter>,
    pub show_task_details: bool,
    pub hide_completed_task_progress: bool,
}

impl Default for MedalFilters {
    fn default() -> Self {
        Self {
            filter: Default::default(),
            task_scope: Default::default(),
            search: String::new(),
            highlights: Vec::new(),
            show_task_details: true,
            hide_completed_task_progress: false,
        }
    }
}

/// 仅用于本机展示，以添加时的房间号为键。移除后保留，撤销或重新添加时可恢复。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RoomLabel {
    pub group: String,
    pub note: String,
    pub pinned: bool,
}

/// 内置条件与用户自定义的同名分组可以同时存在。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RoomGroup {
    Pinned,
    Ungrouped,
    Named(String),
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct DashboardLayout {
    pub order: [usize; 5],
    pub visible: [bool; 5],
    pub summary: bool,
    pub logs: bool,
    pub rooms: bool,
    pub shortcuts: bool,
    pub resources: bool,
    pub network: bool,
    pub medal_task: bool,
    pub logs_first: bool,
}

impl Default for DashboardLayout {
    fn default() -> Self {
        Self {
            order: [0, 1, 2, 3, 4],
            visible: [true; 5],
            summary: true,
            logs: true,
            rooms: true,
            shortcuts: false,
            resources: false,
            network: false,
            medal_task: false,
            logs_first: false,
        }
    }
}

impl DashboardLayout {
    pub fn safe_order(self) -> [usize; 5] {
        let mut sorted = self.order;
        sorted.sort_unstable();
        if sorted == Self::default().order {
            self.order
        } else {
            Self::default().order
        }
    }
}

/// 只影响本机红包提醒，不参与抽奖授权；奖池和截止时间均使用秒/百分之一电池。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct RedAlertPreferences {
    pub enabled: bool,
    pub rooms: Vec<u64>,
    pub groups: Vec<String>,
    pub minimum_pool: u64,
    pub ending_seconds: u64,
    pub quiet_minutes: Option<(u16, u16)>,
}

/// 各记录页和勋章墙分别保存展示模式，旧版偏好文件缺失字段取默认值。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    // 侧栏、页面模式、筛选与房间标记共用一个本地偏好文件，与 Config 的草稿/保存流程独立。
    pub sidebar_collapsed: bool,
    // 顺序固定为唤回主窗口、切换悬浮窗；旧偏好未指定时不占用任何系统热键。
    pub desktop_hotkeys: [bool; 2],
    pub dashboard: DashboardLayout,
    pub pending: ViewMode,
    pub active: ViewMode,
    pub ended: ViewMode,
    pub history: ViewMode,
    pub medals: ViewMode,
    pub room_filter: crate::room_filter::RoomFilter,
    pub room_filter_open: bool,
    pub room_search: String,
    pub room_group: Option<RoomGroup>,
    pub room_labels: BTreeMap<u64, RoomLabel>,
    pub red_alerts: RedAlertPreferences,
    pub soon_first: bool,
    pub daily_backup: bool,
    pub medal_filters: MedalFilters,
    pub trends_chart_mode: TrendChartMode,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            sidebar_collapsed: false,
            desktop_hotkeys: [false; 2],
            dashboard: Default::default(),
            pending: ViewMode::List,
            active: ViewMode::List,
            ended: ViewMode::List,
            history: ViewMode::List,
            medals: ViewMode::Cards,
            room_filter: Default::default(),
            room_filter_open: false,
            room_search: String::new(),
            room_group: None,
            room_labels: BTreeMap::new(),
            red_alerts: Default::default(),
            soon_first: false,
            daily_backup: false,
            medal_filters: Default::default(),
            trends_chart_mode: TrendChartMode::Bar,
        }
    }
}

const MAX_PREFERENCES_BYTES: usize = 2 * 1024 * 1024;

impl Preferences {
    // source 始终是配置中的原始房间号；未保存标记的房间也属于未分组，不能要求先有标签。
    pub fn matches_group(&self, source: u64) -> bool {
        match &self.room_group {
            None => true,
            Some(RoomGroup::Pinned) => self.room_labels.get(&source).is_some_and(|r| r.pinned),
            Some(RoomGroup::Ungrouped) => self
                .room_labels
                .get(&source)
                .is_none_or(|r| r.group.is_empty()),
            Some(RoomGroup::Named(name)) => self
                .room_labels
                .get(&source)
                .is_some_and(|r| &r.group == name),
        }
    }

    /// 首次使用时文件可以不存在。读取失败或格式错误要交给调用方提示，避免将损坏误判为首次启动。
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("ui-preferences.json");
        let Some(data) = crate::store::read_limited(&path, MAX_PREFERENCES_BYTES)
            .context("读取界面显示偏好失败")?
        else {
            return Ok(Self::default());
        };
        serde_json::from_slice(&data).context("界面显示偏好格式无效")
    }

    pub fn save(&self, directory: &Path) -> Result<()> {
        let data = serde_json::to_vec_pretty(self)?;
        anyhow::ensure!(
            data.len() <= MAX_PREFERENCES_BYTES,
            "保存界面显示偏好失败：数据超过 {MAX_PREFERENCES_BYTES} 字节限制"
        );
        // 通过临时文件替换，避免直接截断旧偏好；保存不触及监控配置。
        // 临时路径固定，调用方应串行保存；错误向上传递，由页面决定保留旧状态或稍后重试。
        fs::create_dir_all(directory).context("创建界面偏好目录失败")?;
        let temporary = directory.join("ui-preferences.tmp");
        fs::write(&temporary, data).context("写入界面显示偏好失败")?;
        fs::rename(temporary, directory.join("ui-preferences.json")).context("保存界面显示偏好失败")
    }
}

/// 同时计入卡片间距和字体缩放，计算可读列数，并保证结果落在 1 到 maximum 的范围内。
pub fn card_columns(width: f32, scale: f32, minimum: f32, maximum: u16) -> u16 {
    // minimum 是默认字号下的目标卡宽；与默认间距一同缩放后再和可用逻辑像素宽度比较。
    let scale = scale.max(0.5);
    card_columns_with_gap(width, minimum * scale, 12. * scale, maximum)
}

/// 返回列数和按默认字号折算的卡宽。配置的卡间距不随字体缩放。
pub fn record_grid(width: f32, scale: f32, gap: f32) -> (u16, f32) {
    // width 已是实际可用宽度，scale 来自已校验的正字号；列数选好后反算单卡的默认字号宽度。
    // 先加一个 gap 再平均，等价于只在相邻卡片间扣除间距，末列右侧不多扣一份。
    let columns = card_columns_with_gap(width, 304. * scale, gap, 6);
    let card_width = ((width + gap) / columns as f32 - gap).max(0.) / scale;
    (columns, card_width)
}

/// 宽度和间距均为逻辑像素；计算时只扣除相邻卡片间的 N - 1 个间距。
pub fn card_columns_with_gap(width: f32, minimum: f32, gap: f32, maximum: u16) -> u16 {
    // N 列需要 N * minimum + (N - 1) * gap；整理为此商后向下取整，再限制上下界。
    (((width.max(0.) + gap) / (minimum + gap)).floor() as u16).clamp(1, maximum.max(1))
}

/// 生成共享的视图切换器；父组件提供独立 ID 和回调，负责更新及保存偏好。
pub fn view_switch(
    id: &'static str,
    current: ViewMode,
    cx: &App,
    on_change: impl Fn(&ViewMode, &mut Window, &mut App) + 'static,
) -> Div {
    // 控件本身不改偏好；共享回调由父页面持有保存与回滚策略，同组按钮以模式区分元素身份。
    let on_change = Rc::new(on_change);
    let p = Palette::new(cx);
    p.segment_bar().flex_shrink_0().children(
        [
            (ViewMode::List, IconName::List, "列表视图"),
            (ViewMode::Cards, IconName::LayoutGrid, "卡片视图"),
        ]
        .into_iter()
        .map(|(mode, icon, label)| {
            let on_change = on_change.clone();
            p.segment(Button::new((id, mode as usize)), mode == current)
                .icon(icon)
                .accessibility_label(label)
                .tooltip(match mode {
                    ViewMode::List => "列表视图 · 每行显示一项。只记住当前页的布局。",
                    ViewMode::Cards => "卡片视图 · 根据窗口宽度排列。只记住当前页的布局。",
                })
                .on_click(move |_, window, cx| on_change(&mode, window, cx))
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_preferences_roundtrip_without_monitoring_config() {
        use crate::medal::Filter;
        use crate::room_filter::{Connection, Live, RoomFilter};

        let directory = std::env::temp_dir().join(format!(
            "bili-ui-preferences-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        assert_eq!(
            Preferences::load(&directory).unwrap(),
            Preferences::default()
        );
        let preferences = Preferences {
            sidebar_collapsed: true,
            desktop_hotkeys: [true, false],
            pending: ViewMode::Cards,
            active: ViewMode::List,
            medals: ViewMode::List,
            room_filter: RoomFilter {
                live: Some(Live::Streaming),
                connection: Some(Connection::Listening),
            },
            room_filter_open: true,
            room_search: "直播标题 123".into(),
            room_group: Some(RoomGroup::Named("常看".into())),
            room_labels: BTreeMap::from([(
                123,
                RoomLabel {
                    group: "常看".into(),
                    note: "周末开播".into(),
                    pinned: true,
                },
            )]),
            soon_first: true,
            daily_backup: true,
            trends_chart_mode: TrendChartMode::Line,
            medal_filters: MedalFilters {
                filter: Filter::Selected,
                task_scope: TaskScope::Filtered,
                search: "勋章名".into(),
                highlights: vec![Filter::Live, Filter::NoFeed, Filter::Lit],
                show_task_details: false,
                hide_completed_task_progress: true,
            },
            ..Preferences::default()
        };
        preferences.save(&directory).unwrap();
        assert_eq!(Preferences::load(&directory).unwrap(), preferences);
        let cleared = Preferences {
            room_filter: Default::default(),
            room_search: String::new(),
            room_group: None,
            medal_filters: MedalFilters {
                highlights: preferences.medal_filters.highlights.clone(),
                task_scope: preferences.medal_filters.task_scope,
                show_task_details: preferences.medal_filters.show_task_details,
                hide_completed_task_progress: preferences
                    .medal_filters
                    .hide_completed_task_progress,
                ..Default::default()
            },
            ..preferences
        };
        cleared.save(&directory).unwrap();
        assert_eq!(Preferences::load(&directory).unwrap(), cleared);
        assert!(!cleared.medal_filters.show_task_details);
        assert!(cleared.medal_filters.hide_completed_task_progress);
        assert!(!directory.join("config.json").exists());
        fs::write(
            directory.join("ui-preferences.json"),
            br#"{"sidebar_collapsed":true}"#,
        )
        .unwrap();
        assert_eq!(
            Preferences::load(&directory).unwrap(),
            Preferences {
                sidebar_collapsed: true,
                ..Preferences::default()
            }
        );
        fs::write(directory.join("ui-preferences.json"), b"invalid").unwrap();
        assert!(Preferences::load(&directory).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn old_room_filter_json_keeps_all_enum_names_and_optional_defaults() {
        use crate::room_filter::{Connection, Live, RoomFilter};

        for (live, live_name) in [
            (None, None),
            (Some(Live::Streaming), Some("streaming")),
            (Some(Live::Replay), Some("replay")),
            (Some(Live::Offline), Some("offline")),
            (Some(Live::Unknown), Some("unknown")),
        ] {
            for (connection, connection_name) in [
                (None, None),
                (Some(Connection::Listening), Some("listening")),
                (Some(Connection::Polling), Some("polling")),
                (Some(Connection::Pending), Some("pending")),
                (Some(Connection::Paused), Some("paused")),
            ] {
                let legacy = serde_json::json!({
                    "room_filter": {"live": live_name, "connection": connection_name},
                    "room_filter_open": true,
                    "room_search": "旧查询",
                });
                let preferences: Preferences = serde_json::from_value(legacy.clone()).unwrap();
                assert_eq!(preferences.room_filter, RoomFilter { live, connection });
                assert!(preferences.room_filter_open);
                assert_eq!(preferences.room_search, "旧查询");
                let saved = serde_json::to_value(&preferences).unwrap();
                assert_eq!(saved["room_filter"], legacy["room_filter"]);
                assert_eq!(
                    serde_json::from_value::<Preferences>(saved).unwrap(),
                    preferences
                );
            }
        }
        for (json, expected) in [
            (r#"{}"#, RoomFilter::default()),
            (r#"{"room_filter":{}}"#, RoomFilter::default()),
            (
                r#"{"room_filter":{"live":null,"connection":null}}"#,
                RoomFilter::default(),
            ),
            (
                r#"{"room_filter":{"live":"streaming"}}"#,
                RoomFilter {
                    live: Some(Live::Streaming),
                    connection: None,
                },
            ),
            (
                r#"{"room_filter":{"connection":"paused"}}"#,
                RoomFilter {
                    live: None,
                    connection: Some(Connection::Paused),
                },
            ),
        ] {
            let preferences: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(preferences.room_filter, expected);
            let saved = serde_json::to_string(&preferences).unwrap();
            assert_eq!(
                serde_json::from_str::<Preferences>(&saved).unwrap(),
                preferences
            );
        }
    }

    #[test]
    fn old_medal_filters_keep_details_visible_and_preserve_filters() {
        let preferences: Preferences = serde_json::from_str(
            r#"{"medal_filters":{"filter":"selected","search":"保留","highlights":["live"]}}"#,
        )
        .unwrap();
        assert!(preferences.medal_filters.show_task_details);
        assert_eq!(preferences.medal_filters.task_scope, TaskScope::AllSelected);
        assert_eq!(
            preferences.medal_filters.filter,
            crate::medal::Filter::Selected
        );
        assert_eq!(preferences.medal_filters.search, "保留");
        assert_eq!(
            preferences.medal_filters.highlights,
            [crate::medal::Filter::Live]
        );
        assert!(!preferences.medal_filters.hide_completed_task_progress);
    }

    #[test]
    fn preferences_load_bounds_file_size_without_treating_it_as_missing() {
        let directory = std::env::temp_dir().join(format!(
            "bili-ui-preferences-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join("ui-preferences.json");
        let mut data = br#"{"sidebar_collapsed":true}"#.to_vec();
        data.resize(2 * 1024 * 1024, b' ');
        fs::write(&path, &data).unwrap();
        assert_eq!(
            Preferences::load(&directory).unwrap(),
            Preferences {
                sidebar_collapsed: true,
                ..Preferences::default()
            }
        );
        data.push(b' ');
        fs::write(&path, &data).unwrap();
        let error = Preferences::load(&directory).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("读取界面显示偏好失败") && message.contains("2097152"),
            "{message}"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn preferences_save_rejects_oversize_without_replacing_previous_file() {
        let directory = std::env::temp_dir().join(format!(
            "bili-ui-preferences-save-limit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = directory.join("ui-preferences.json");
        let mut prefs = Preferences {
            room_search: "直播\n".into(),
            ..Default::default()
        };
        let size = serde_json::to_vec_pretty(&prefs).unwrap().len();
        prefs
            .room_search
            .push_str(&"x".repeat(MAX_PREFERENCES_BYTES - size));
        prefs.save(&directory).unwrap();
        let saved = fs::read(&path).unwrap();
        assert_eq!(saved.len(), MAX_PREFERENCES_BYTES);
        prefs.room_search.push('x');
        let error = prefs.save(&directory).unwrap_err();
        assert!(error.to_string().contains("2097152"), "{error:#}");
        assert!(!directory.join("ui-preferences.tmp").exists());
        assert!(fs::read(&path).unwrap() == saved);
        prefs.room_search.pop();
        assert!(Preferences::load(&directory).unwrap() == prefs);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn trends_chart_preference_is_backward_and_forward_compatible() {
        for (json, expected) in [
            (
                r#"{"sidebar_collapsed":true,"room_search":"保留"}"#,
                TrendChartMode::Bar,
            ),
            (
                r#"{"sidebar_collapsed":true,"room_search":"保留","trends_chart_mode":"future-mode"}"#,
                TrendChartMode::Bar,
            ),
            (
                r#"{"sidebar_collapsed":true,"room_search":"保留","trends_chart_mode":"line"}"#,
                TrendChartMode::Line,
            ),
        ] {
            let preferences: Preferences = serde_json::from_str(json).unwrap();
            assert_eq!(preferences.trends_chart_mode, expected);
            assert!(preferences.sidebar_collapsed);
            assert_eq!(preferences.room_search, "保留");
            let saved = serde_json::to_string(&preferences).unwrap();
            assert!(saved.contains(if expected == TrendChartMode::Line {
                "\"trends_chart_mode\":\"line\""
            } else {
                "\"trends_chart_mode\":\"bar\""
            }));
            assert_eq!(
                serde_json::from_str::<Preferences>(&saved).unwrap(),
                preferences
            );
        }
    }

    #[test]
    fn font_metrics_match_original_formulas_for_all_supported_sizes() {
        let default_size = crate::model::Config::default().ui_font_size;
        assert_eq!(font_scale(default_size), 1.);
        assert_eq!(rem_size(default_size), 16.);
        for size in crate::model::MIN_UI_FONT_SIZE..=crate::model::MAX_UI_FONT_SIZE {
            assert_eq!(font_scale(size), size as f32 / 14.);
            assert_eq!(rem_size(size), size as f32 * 16. / 14.);
        }
    }

    #[test]
    fn dashboard_layout_preserves_legacy_defaults_and_rejects_invalid_indices() {
        let mut prefs: Preferences = serde_json::from_str("{}").unwrap();
        assert!(prefs.dashboard.logs && prefs.dashboard.summary);
        prefs.dashboard.order = [4, 0, 3, 1, 2];
        prefs.dashboard.visible[0] = false;
        let restored: Preferences =
            serde_json::from_value(serde_json::to_value(&prefs).unwrap()).unwrap();
        assert_eq!(restored.dashboard.safe_order(), prefs.dashboard.order);
        assert!(!restored.dashboard.visible[0]);
        for invalid in [[4, 4, 1, 2, 3], [0, 1, 2, 3, usize::MAX]] {
            prefs.dashboard.order = invalid;
            assert_eq!(prefs.dashboard.safe_order(), [0, 1, 2, 3, 4]);
        }
    }

    #[test]
    fn page_width_tracks_sidebar_and_scaled_fonts() {
        assert_eq!(content_width(1200., 1., false), 972.);
        assert_eq!(content_width(1200., 1., true), 1096.);
        let scale = font_scale(crate::model::MAX_UI_FONT_SIZE);
        let minimum = crate::model::MIN_WINDOW_WIDTH as f32;
        let width = content_width(minimum, scale, false);
        assert!((510.0..530.0).contains(&width));
        assert_eq!(record_grid((width - 12.) * scale, scale, 8.).0, 1);
        assert_eq!(
            record_grid(
                (content_width(minimum, scale, true) - 12.) * scale,
                scale,
                8.
            )
            .0,
            2
        );
        assert_eq!(content_width(100., scale, false), 0.);
    }

    #[test]
    fn record_grid_fits_desktop_sizes_and_scaled_fonts() {
        assert_eq!(record_grid(948., 1., 8.), (3, 932. / 3.));
        assert_eq!(record_grid(948., 1., 24.), (2, 462.));
        assert_eq!(record_grid(708., 1., 8.), (2, 350.));
        assert_eq!(
            record_grid(636., font_scale(crate::model::MAX_UI_FONT_SIZE), 8.).0,
            1
        );
        assert_eq!(record_grid(1668., 1., 8.).0, 5);
        assert_eq!(record_grid(0., 1., 8.), (1, 0.));
    }

    #[test]
    fn record_grid_counts_only_the_gaps_between_columns() {
        assert_eq!(card_columns_with_gap(640., 320., 0., 3), 2);
        assert_eq!(card_columns_with_gap(640., 320., 8., 3), 1);
        assert_eq!(card_columns_with_gap(976., 320., 8., 3), 3);
        assert_eq!(card_columns_with_gap(976., 320., 24., 3), 2);
        assert_eq!(card_columns_with_gap(968., 480., 8., 3), 2);
    }

    #[test]
    fn card_grid_respects_gaps_and_font_scale() {
        assert_eq!(card_columns(650., 1., 320., 3), 1);
        assert_eq!(card_columns(652., 1., 320., 3), 2);
        assert_eq!(card_columns(652., 1.5, 320., 3), 1);
        assert_eq!(card_columns(2000., 1., 320., 3), 3);
        assert_eq!(card_columns(0., 1., 320., 3), 1);
    }
}
