//! 显示方案仅填写设置表单，保存和放弃修改都沿用现有流程。
use super::*;

// 显示方案只描述三个设置字段；名称是按钮文案，实际生效仍依赖整表保存或预览应用。
#[derive(Clone, Copy)]
struct DisplayPreset {
    name: &'static str,
    font: u64,
    compact: bool,
    gap: u64,
}

const PRESETS: [DisplayPreset; 3] = [
    DisplayPreset {
        name: "大字易读",
        font: 16,
        compact: false,
        gap: 12,
    },
    DisplayPreset {
        name: "紧凑",
        font: 13,
        compact: true,
        gap: 4,
    },
    DisplayPreset {
        name: "默认显示",
        font: 14,
        compact: true,
        gap: 8,
    },
];

impl DisplayPreset {
    fn summary(self) -> String {
        format!(
            "字号 {} px · 紧凑{} · 记录卡片间距 {} px",
            self.font,
            if self.compact { "开" } else { "关" },
            self.gap
        )
    }

    // 只定位三个编辑器，不解析其他分类中可能尚未填完的输入。
    fn edits(self) -> impl Iterator<Item = (usize, String)> {
        settings::SETTINGS
            .iter()
            .enumerate()
            .filter_map(move |(i, def)| {
                let value = match def.key {
                    "ui_font_size" => self.font.to_string(),
                    "compact_layout" => self.compact.to_string(),
                    "record_card_gap" => self.gap.to_string(),
                    _ => return None,
                };
                Some((i, value))
            })
    }

    // 高亮依据当前编辑器而非已保存 Config；数字按设置校验器比较，允许合法的空白和前导零。
    // 三个字段都相等才表示命中方案，某个输入无效时直接不选中，不触发整表错误提示。
    fn matches_form(self, editors: &[SettingEditor], cx: &App) -> bool {
        self.edits().all(|(i, expected)| {
            let def = &settings::SETTINGS[i];
            match (&editors[i], def.kind) {
                (SettingEditor::Bool(checked), SettingKind::Bool) => *checked == self.compact,
                (SettingEditor::Number(input), SettingKind::Number { min, max }) => {
                    settings::parse_number(def.label, &input.read(cx).value(), min, max)
                        .is_ok_and(|n| n.to_string() == expected)
                }
                _ => false,
            }
        })
    }
}

impl LotteryApp {
    // JSON 草稿代表另一份完整配置，必须先处理，不能由快捷方案隐式决定覆盖方向。
    fn display_preset_disabled(&self) -> Option<&'static str> {
        if self.exiting {
            Some("正在退出，无法切换显示方案。")
        } else if self.stopping {
            Some("正在停止监控，请稍后再切换显示方案。")
        } else if self.json_dirty && self.dirty {
            Some("保留设置草稿请在「账号与数据」重置 JSON。保留 JSON 请先放弃设置修改。")
        } else if self.json_dirty {
            Some("请先在「账号与数据」中应用或重置 JSON 草稿。")
        } else {
            None
        }
    }

    pub(super) fn display_presets(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let disabled = self.display_preset_disabled();
        let hint = disabled.unwrap_or(if self.preview {
            "只填写字号、紧凑显示和记录卡片间距。点击「应用到预览」后仅本次生效。"
        } else {
            "只填写字号、紧凑显示和记录卡片间距。点击「保存全部设置」后生效。"
        });
        let options = PRESETS.into_iter().enumerate().map(|(index, preset)| {
            let selected = preset.matches_form(&self.editors, cx);
            let summary = preset.summary();
            let button = Button::new(("display-preset", index))
                .label(preset.name)
                .accessibility_label(format!("{}，{summary}，{hint}", preset.name))
                .small()
                .toggled(selected)
                .when(selected, |b| b.primary().icon(IconName::CircleCheck))
                .disabled(disabled.is_some())
                .on_click(cx.listener(move |ui, _, window, cx| {
                    ui.apply_display_preset(preset, window, cx);
                }));
            col()
                .flex_1()
                .min_w(rems(15.))
                .items_center()
                .gap_1()
                .child(button)
                .child(text(summary).text_center().text_xs().text_color(p.muted))
        });
        let options = row().flex_wrap().items_stretch().gap_2().children(options);
        #[cfg(test)]
        let options = options.on_children_prepainted(|items, _, _| OPTION_BOUNDS.set(items));
        let hint_color = if disabled.is_some() { p.amber } else { p.muted };
        card(p)
            .p_3()
            .gap_2()
            .flex_shrink_0()
            .child(
                row()
                    .flex_wrap()
                    .gap_2()
                    .child(text("显示方案").font_weight(FontWeight::SEMIBOLD))
                    .child(text(hint).min_w_0().text_sm().text_color(hint_color)),
            )
            .child(options)
    }

    // 只更新三项编辑器并重新计算草稿标记，既不调用 persist，也不改变其他分类尚未完成的输入。
    // 搜索/仅显示变更期间拒绝应用，避免用户在只看到部分设置时触发隐藏字段变化。
    fn apply_display_preset(
        &mut self,
        preset: DisplayPreset,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.display_preset_disabled().is_some() || self.searching_settings(cx) {
            return false;
        }
        for (i, value) in preset.edits() {
            match &mut self.editors[i] {
                SettingEditor::Bool(checked) => *checked = value == "true",
                SettingEditor::Number(input) => {
                    input.update(cx, |input, cx| input.set_value(value, window, cx));
                }
                _ => unreachable!("显示方案只包含数字和开关"),
            }
        }
        self.form_changed(cx);
        true
    }
}

#[cfg(test)]
thread_local! {
    static OPTION_BOUNDS: std::cell::Cell<Vec<Bounds<Pixels>>> = const { std::cell::Cell::new(Vec::new()) };
}

// 在隐藏预览窗口走按钮实际调用的表单路径，同时检查最大字号下的布局。
#[cfg(test)]
pub(super) fn check_display_presets(app: &Entity<LotteryApp>, window: &mut Window, cx: &mut App) {
    let original = app.read(cx).config.clone();
    let original_group = app.read(cx).setting_group;
    app.update(cx, |ui, cx| {
        assert!(ui.preview);
        ui.navigate(Page::Settings, window, cx);
        ui.setting_group = "界面";
        ui.reset_setting_search(window, cx);
        let mut large = original.clone();
        large.ui_font_size = crate::model::MAX_UI_FONT_SIZE;
        ui.persist(large, window, cx).unwrap();
        ui.sync_editors(window, cx);
    });
    OPTION_BOUNDS.take();
    window.refresh();
    window.draw(cx).clear(cx);
    let bounds = OPTION_BOUNDS.take();
    let viewport = app.read(cx).settings_scroll.bounds();
    assert_eq!(bounds.len(), PRESETS.len());
    for (i, cell) in bounds.iter().enumerate() {
        assert!(cell.size.height > px(0.) && cell.size.width > px(0.));
        assert!(
            cell.left() >= viewport.left() && cell.right() <= viewport.right(),
            "{bounds:?}, {viewport:?}"
        );
        for prev in &bounds[..i] {
            assert!(
                prev.right() <= cell.left() || prev.bottom() <= cell.top(),
                "{bounds:?}"
            );
        }
    }
    app.update(cx, |ui, cx| {
        let index = |key: &str| {
            settings::SETTINGS
                .iter()
                .position(|d| d.key == key)
                .unwrap()
        };
        let number = |key: &str| match &ui.editors[index(key)] {
            SettingEditor::Number(input) => input.clone(),
            _ => panic!("{key} 应为数字输入框"),
        };
        let font = number("ui_font_size");
        let width = number("window_width");
        let saved = ui.config.clone();
        // 其他字段未填完时仍可选方案，保存时继续沿用整表校验。
        width.update(cx, |input, cx| input.set_value("", window, cx));
        assert!(ui.apply_display_preset(PRESETS[0], window, cx));
        assert!(ui.dirty && ui.draft(cx).is_err());
        assert!(width.read(cx).value().is_empty());
        assert!(PRESETS[0].matches_form(&ui.editors, cx));
        for (input, valid) in [("+16", false), (" 016 ", true)] {
            font.update(cx, |s, cx| s.set_value(input, window, cx));
            assert_eq!(PRESETS[0].matches_form(&ui.editors, cx), valid);
        }
        ui.json_dirty = true;
        assert!(!ui.apply_display_preset(PRESETS[1], window, cx));
        assert_eq!(font.read(cx).value().as_str(), " 016 ");
        ui.json_dirty = false;
        ui.changed_only = true;
        ui.setting_search
            .update(cx, |s, cx| s.set_value("字体", window, cx));
        assert_eq!(ui.setting_indices(cx), [index("ui_font_size")]);
        assert!(!ui.apply_display_preset(PRESETS[1], window, cx));
        assert_eq!(ui.config, saved);
    });
    window.refresh();
    window.draw(cx).clear(cx);
    assert!(OPTION_BOUNDS.take().is_empty(), "筛选中不显示方案");
    app.update(cx, |ui, cx| {
        ui.reset_setting_search(window, cx);
        ui.sync_form(window, cx);
        assert!(!ui.dirty);
        assert_eq!(ui.draft(cx).unwrap(), ui.config);
        assert!(ui.apply_display_preset(PRESETS[1], window, cx));
        let mut expected = original.clone();
        expected.ui_font_size = PRESETS[1].font;
        expected.compact_layout = PRESETS[1].compact;
        expected.record_card_gap = PRESETS[1].gap;
        ui.save_settings(window, cx);
        assert_eq!(ui.config, expected);
        assert!(!ui.dirty && !ui.json_dirty);
        ui.footer = Default::default();
        ui.persist(original, window, cx).unwrap();
        ui.sync_editors(window, cx);
        ui.setting_group = original_group;
    });
}

#[cfg(test)]
mod tests {
    use super::PRESETS;
    use crate::{model::Config, settings};

    #[test]
    fn display_presets_are_valid_and_preserve_other_drafts() {
        let saved = Config::default();
        for preset in PRESETS {
            let mut values: Vec<_> = settings::editor_values(&saved).collect();
            let index = |key: &str| {
                settings::SETTINGS
                    .iter()
                    .position(|d| d.key == key)
                    .unwrap()
            };
            values[index("window_width")] = "1440".into();
            values[index("theme_mode")] = "dark".into();
            values[index("include_keywords")] = "未保存".into();
            let mut expected = settings::draft(&saved, values.clone().into_iter()).unwrap();
            expected.ui_font_size = preset.font;
            expected.compact_layout = preset.compact;
            expected.record_card_gap = preset.gap;
            assert_eq!(preset.edits().count(), 3);
            for (i, value) in preset.edits() {
                assert_eq!(settings::SETTINGS[i].group, "界面");
                values[i] = value;
            }
            assert_eq!(
                settings::draft(&saved, values.into_iter()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn default_display_matches_the_settings_defaults() {
        for (i, value) in PRESETS[2].edits() {
            assert_eq!(value, settings::SETTINGS[i].default);
        }
    }
}
