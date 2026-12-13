//! 本地布局偏好及列表/卡片切换控件，独立于监控配置和设置草稿保存。
use anyhow::{Context as _, Result};
use gpui_kit::{
    assets::IconName,
    component::{
        button::{Button, ButtonVariants},
        ActiveTheme, Sizable, ThemeMode,
    },
    div,
    prelude::*,
    rgb, App, Div, Hsla, ParentElement, Styled, Window,
};
use serde::{Deserialize, Serialize};
use std::{fs, path::Path, rc::Rc};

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
    pub fn new(cx: &App) -> Self {
        let dark = cx.theme().mode == ThemeMode::Dark;
        let tone = |light, night| rgb(if dark { night } else { light }).into();
        Self {
            bg: tone(0xf3f5fa, 0x10141e),
            panel: tone(0xffffff, 0x1a202e),
            soft: tone(0xf4f6fa, 0x242c3d),
            ink: tone(0x19243c, 0xeff3fc),
            muted: tone(0x56657e, 0xb2bfd4),
            line: tone(0xdfe5ef, 0x333e53),
            accent: cx.theme().primary,
            tint: cx.theme().selection,
            green: tone(0x106a50, 0x69dfb5),
            amber: tone(0x925008, 0xffc47b),
            blue: tone(0x245bb5, 0x8bbcff),
            purple: tone(0x7041be, 0xc8aaff),
            danger: tone(0xb42349, 0xff9da9),
        }
    }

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

/// 按 14 号字折算，保证侧栏、表头和实际内容使用同一宽度基准。
pub fn sidebar_width(collapsed: bool) -> f32 {
    if collapsed { 64. } else { 188. }
}

pub fn content_width(width: f32, scale: f32, collapsed: bool) -> f32 {
    (width / scale - sidebar_width(collapsed) - 40.).max(0.)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    #[default]
    List,
    Cards,
}

/// 每个数据页独立记忆展示模式；缺失字段使用默认值，兼容较早的偏好文件。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct Preferences {
    pub sidebar_collapsed: bool,
    pub pending: ViewMode,
    pub active: ViewMode,
    pub ended: ViewMode,
    pub history: ViewMode,
    pub medals: ViewMode,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            sidebar_collapsed: false,
            pending: ViewMode::List,
            active: ViewMode::List,
            ended: ViewMode::List,
            history: ViewMode::List,
            medals: ViewMode::Cards,
        }
    }
}

impl Preferences {
    pub fn load(directory: &Path) -> Result<Self> {
        let path = directory.join("ui-preferences.json");
        match fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data).context("界面显示偏好格式无效"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).context("读取界面显示偏好失败"),
        }
    }

    pub fn save(&self, directory: &Path) -> Result<()> {
        // 通过临时文件替换，避免直接截断旧偏好；保存不触及监控配置。
        fs::create_dir_all(directory).context("创建界面偏好目录失败")?;
        let temporary = directory.join("ui-preferences.tmp");
        fs::write(&temporary, serde_json::to_vec_pretty(self)?).context("写入界面显示偏好失败")?;
        fs::rename(temporary, directory.join("ui-preferences.json")).context("保存界面显示偏好失败")
    }
}

/// 同时计入卡片间距和字体缩放，计算可读列数，并保证结果落在 1 到 maximum 的范围内。
pub fn card_columns(width: f32, scale: f32, minimum: f32, maximum: u16) -> u16 {
    let scale = scale.max(0.5);
    card_columns_with_gap(width, minimum * scale, 12. * scale, maximum)
}

/// 返回列数和按默认字号折算的卡宽。配置的卡间距不随字体缩放。
pub fn record_grid(width: f32, scale: f32, gap: f32) -> (u16, f32) {
    let columns = card_columns_with_gap(width, 304. * scale, gap, 6);
    let card_width = ((width + gap) / columns as f32 - gap).max(0.) / scale;
    (columns, card_width)
}

/// 宽度和间距均为逻辑像素；计算时只扣除相邻卡片间的 N - 1 个间距。
pub fn card_columns_with_gap(width: f32, minimum: f32, gap: f32, maximum: u16) -> u16 {
    (((width.max(0.) + gap) / (minimum + gap)).floor() as u16)
        .clamp(1, maximum.max(1))
}

/// 生成共享的视图切换器；父组件提供独立 ID 和回调，负责更新及保存偏好。
pub fn view_switch(
    id: &'static str,
    current: ViewMode,
    cx: &App,
    on_change: impl Fn(&ViewMode, &mut Window, &mut App) + 'static,
) -> Div {
    let on_change = Rc::new(on_change);
    let p = Palette::new(cx);
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap_1()
        .p_1()
        .rounded_lg()
        .bg(p.panel)
        .border_1()
        .border_color(p.line)
        .children(
            [
                (ViewMode::List, IconName::List, "列表视图"),
                (ViewMode::Cards, IconName::LayoutGrid, "卡片视图"),
            ]
            .into_iter()
            .map(|(mode, icon, label)| {
                let on_change = on_change.clone();
                Button::new((id, mode as usize))
                    .ghost()
                    .small()
                    .icon(icon)
                    .accessibility_label(label)
                    .tooltip(match mode {
                        ViewMode::List => "列表视图 · 每行显示一项。只记住当前页的布局。",
                        ViewMode::Cards => "卡片视图 · 根据窗口宽度排列。只记住当前页的布局。",
                    })
                    .toggled(mode == current)
                    .rounded_md()
                    .when(mode == current, |button| {
                        button.bg(p.tint).text_color(p.accent)
                    })
                    .when(mode != current, |button| button.text_color(p.muted))
                    .on_click(move |_, window, cx| on_change(&mode, window, cx))
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_preferences_roundtrip_without_monitoring_config() {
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
            pending: ViewMode::Cards,
            active: ViewMode::List,
            medals: ViewMode::List,
            ..Preferences::default()
        };
        preferences.save(&directory).unwrap();
        assert_eq!(Preferences::load(&directory).unwrap(), preferences);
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
    fn page_width_tracks_sidebar_and_scaled_fonts() {
        assert_eq!(content_width(1200., 1., false), 972.);
        assert_eq!(content_width(1200., 1., true), 1096.);
        let scale = 18. / 14.;
        let width = content_width(960., scale, false);
        assert!((510.0..530.0).contains(&width));
        assert_eq!(record_grid((width - 12.) * scale, scale, 8.).0, 1);
        assert_eq!(record_grid((content_width(960., scale, true) - 12.) * scale, scale, 8.).0, 2);
        assert_eq!(content_width(100., scale, false), 0.);
    }

    #[test]
    fn record_grid_fits_desktop_sizes_and_scaled_fonts() {
        assert_eq!(record_grid(948., 1., 8.), (3, 932. / 3.));
        assert_eq!(record_grid(948., 1., 24.), (2, 462.));
        assert_eq!(record_grid(708., 1., 8.), (2, 350.));
        assert_eq!(record_grid(636., 18. / 14., 8.).0, 1);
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
