//! 仅保存展示偏好，不复制完整配置、登录信息、自动策略或清理规则。
use super::{
    view::{row, text, tool_title},
    LotteryApp, Page,
};
use crate::{model::Config, store, ui_layout::Palette};
use anyhow::{ensure, Result};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        input::{Input, InputState},
        Disableable, Sizable,
    },
    div,
    prelude::*,
    Context, Div, Entity, Window,
};
use serde::{Deserialize, Serialize};
use std::path::Path;

const LIMIT: usize = 16;
const MAX_BYTES: usize = 65536;
const FILE: &str = "ui-profiles.json";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    name: String,
    values: DisplayValues,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisplayValues {
    theme_mode: String,
    accent_color: String,
    ui_font_size: u64,
    compact_layout: bool,
    record_card_gap: u64,
    history_display_limit: u64,
    ui_refresh_seconds: u64,
    log_page_size: usize,
    log_auto_scroll: bool,
}
impl DisplayValues {
    fn capture(c: &Config) -> Self {
        Self {
            theme_mode: c.theme_mode.clone(),
            accent_color: c.accent_color.clone(),
            ui_font_size: c.ui_font_size,
            compact_layout: c.compact_layout,
            record_card_gap: c.record_card_gap,
            history_display_limit: c.history_display_limit,
            ui_refresh_seconds: c.ui_refresh_seconds,
            log_page_size: c.log_page_size,
            log_auto_scroll: c.log_auto_scroll,
        }
    }
    fn merge(&self, current: &Config) -> Result<Config> {
        let next = Config {
            theme_mode: self.theme_mode.clone(),
            accent_color: self.accent_color.clone(),
            ui_font_size: self.ui_font_size,
            compact_layout: self.compact_layout,
            record_card_gap: self.record_card_gap,
            history_display_limit: self.history_display_limit,
            ui_refresh_seconds: self.ui_refresh_seconds,
            log_page_size: self.log_page_size,
            log_auto_scroll: self.log_auto_scroll,
            ..current.clone()
        };
        let mut checked = next.clone();
        checked.validate()?;
        ensure!(checked == next, "设置超出范围或当前配置需先校正");
        Ok(next)
    }
    fn fields(&self) -> [(&'static str, String); 9] {
        let theme = match self.theme_mode.as_str() {
            "dark" => "深色",
            "light" => "浅色",
            _ => "跟随系统",
        };
        let layout = if self.compact_layout {
            "紧凑"
        } else {
            "标准"
        };
        let scroll = if self.log_auto_scroll {
            "跟随"
        } else {
            "不跟随"
        };
        [
            ("主题", theme.into()),
            ("强调色", self.accent_color.clone()),
            ("字号", format!("{} px", self.ui_font_size)),
            ("布局", layout.into()),
            ("卡片间距", format!("{} px", self.record_card_gap)),
            ("历史记录", format!("{} 条/页", self.history_display_limit)),
            ("刷新间隔", format!("{} 秒", self.ui_refresh_seconds)),
            ("日志", format!("{} 条/页", self.log_page_size)),
            ("日志滚动", scroll.into()),
        ]
    }
    fn summary(&self) -> String {
        self.fields()
            .into_iter()
            .map(|(name, value)| format!("{name} {value}"))
            .collect::<Vec<_>>()
            .join(" · ")
    }
    fn differences(&self, target: &Self) -> Vec<String> {
        self.fields()
            .into_iter()
            .zip(target.fields())
            .filter(|((_, from), (_, to))| from != to)
            .map(|((name, from), (_, to))| format!("{name}：{from} → {to}"))
            .collect()
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileFile {
    version: u32,
    profiles: Vec<Profile>,
}
impl ProfileFile {
    fn decode(bytes: &[u8]) -> Result<Vec<Profile>> {
        ensure!(bytes.len() <= MAX_BYTES, "方案文件超过 64 KiB");
        let file: Self =
            serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!("方案文件格式无效"))?;
        ensure!(file.version == 1, "不支持此方案版本");
        ensure!(file.profiles.len() <= LIMIT, "方案数量超过上限");
        let mut names = std::collections::BTreeSet::new();
        for item in &file.profiles {
            ensure!(
                !item.name.trim().is_empty()
                    && item.name.chars().count() <= 32
                    && !item.name.chars().any(char::is_control)
                    && names.insert(item.name.trim()),
                "方案名称无效或重复"
            );
            item.values.merge(&Config::default())?;
        }
        Ok(file.profiles)
    }
    fn load(path: &Path) -> Result<Vec<Profile>> {
        match store::read_limited(path, MAX_BYTES as _)? {
            Some(bytes) => Self::decode(&bytes),
            None => Ok(Vec::new()),
        }
    }
}

#[derive(Default)]
pub(super) struct Profiles {
    items: Vec<Profile>,
    selected: Option<usize>,
    new_name: Option<Entity<InputState>>,
    deleting: bool,
    loaded: bool,
    error: Option<String>,
    notice: Option<String>,
}
impl Profiles {
    fn load(&mut self) {
        match ProfileFile::load(&store::dir().join(FILE)) {
            Ok(items) => {
                self.items = items;
                self.error = None;
                self.selected = None;
                self.new_name = None;
                self.deleting = false;
                self.notice = None;
            }
            Err(e) => self.error = Some(format!("{e}；停止写入，请修复后重读。")),
        }
        self.loaded = true;
    }
    // 写入失败时不发布新列表，也不改变当前选中项。提交前复核外部修改。
    fn commit(&mut self, path: &Path, next: Vec<Profile>, selection: Option<usize>) -> Result<()> {
        ensure!(self.loaded && self.error.is_none(), "请先重新读取方案");
        ensure!(next.len() <= LIMIT, "最多保存 {LIMIT} 套方案");
        let bytes = serde_json::to_vec_pretty(&ProfileFile {
            version: 1,
            profiles: next,
        })?;
        let validated = ProfileFile::decode(&bytes)?;
        ensure!(
            ProfileFile::load(path)? == self.items,
            "磁盘方案已变化，请重读后再试"
        );
        store::atomic_write(path, &bytes)?;
        self.items = validated;
        self.selected = selection;
        self.new_name = None;
        self.deleting = false;
        Ok(())
    }
    // 复制的是预览中的已保存值，不是主窗口当前配置。所有写入仍经 commit 复核磁盘快照。
    fn name_selected(&mut self, path: &Path, i: usize, input: &str, copy: bool) -> Result<()> {
        ensure!(
            self.selected == Some(i) && !self.deleting && i < self.items.len(),
            "请先预览方案"
        );
        let name = input.trim();
        ensure!(
            !name.is_empty() && name.chars().count() <= 32 && !input.chars().any(char::is_control),
            "请输入 1–32 个字符的名称，不能包含控制字符"
        );
        ensure!(
            !self.items.iter().any(|p| p.name.trim() == name),
            "方案名称已存在，请换一个名称"
        );
        let mut next = self.items.clone();
        let selection = if copy {
            ensure!(next.len() < LIMIT, "最多保存 {LIMIT} 套方案");
            next.push(next[i].clone());
            next.len() - 1
        } else {
            i
        };
        next[selection].name = name.into();
        self.commit(path, next, Some(selection))
    }
    fn change(&mut self, current: &Config, delete: bool) -> Result<()> {
        let mut next = self.items.clone();
        let selection = if delete {
            let i = self
                .selected
                .ok_or_else(|| anyhow::anyhow!("请先预览方案"))?;
            ensure!(self.deleting && i < next.len(), "请先确认删除");
            next.remove(i);
            None
        } else {
            ensure!(next.len() < LIMIT, "方案已满，请先删除不用的方案");
            let name = (1..=LIMIT)
                .map(|i| format!("自定义方案 {i}"))
                .find(|name| next.iter().all(|p| p.name.trim() != name.as_str()))
                .ok_or_else(|| anyhow::anyhow!("没有可用名称"))?;
            next.push(Profile {
                name,
                values: DisplayValues::capture(current),
            });
            Some(next.len() - 1)
        };
        self.commit(&store::dir().join(FILE), next, selection)
    }
}
impl LotteryApp {
    fn profiles_blocked(&self) -> bool {
        self.page != Page::Tools
            || self.tools_tab != 3
            || self.preview
            || self.dirty
            || self.json_dirty
            || self.stopping
            || self.exiting
            || self.restore_busy
            || self.restore.pending()
            || self.profiles.error.is_some()
            || !self.profiles.loaded
    }
    fn change_profiles(&mut self, delete: bool, cx: &mut Context<Self>) {
        if self.profiles_blocked() {
            return;
        }
        self.profiles.notice = Some(match self.profiles.change(&self.config, delete) {
            Ok(()) if delete => "已删除方案，当前设置未变。".into(),
            Ok(()) => "已保存当前显示设置。".into(),
            Err(e) => format!("操作失败：{e:#}"),
        });
        cx.notify();
    }
    fn name_profile(&mut self, i: usize, copy: bool, cx: &mut Context<Self>) {
        if self.profiles_blocked() || self.profiles.selected != Some(i) {
            return;
        }
        let Some(input) = &self.profiles.new_name else {
            return;
        };
        let name = input.read(cx).value().to_string();
        self.profiles.notice = Some(
            match self
                .profiles
                .name_selected(&store::dir().join(FILE), i, &name, copy)
            {
                Ok(()) if copy => "已复制所选方案，当前设置未变。".into(),
                Ok(()) => "方案已重命名。".into(),
                Err(e) => format!("操作失败：{e:#}"),
            },
        );
        cx.notify();
    }
    fn apply_profile(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.profiles_blocked() || self.profiles.selected != Some(i) || self.profiles.deleting {
            return;
        }
        let Some(item) = self.profiles.items.get(i).cloned() else {
            return;
        };
        let result = (|| {
            ensure!(
                ProfileFile::load(&store::dir().join(FILE))? == self.profiles.items,
                "磁盘方案已变化，请重读后再试"
            );
            self.persist(item.values.merge(&self.config)?, window, cx)
        })();
        if result.is_ok() {
            self.sync_editors(window, cx);
        }
        self.profiles.notice = None;
        self.report(result, format!("已切换到「{}」", item.name), cx);
    }
    pub(super) fn profiles_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let mut body = div()
            .flex()
            .flex_col()
            .w_full()
            .gap_3()
            .child(tool_title("配置方案 · 仅切换显示偏好"));
        if self.preview {
            return body.child(text("预览模式不读取或写入本机方案。"));
        }
        if !self.profiles.loaded {
            self.profiles.load();
        }
        let reload = Button::new("profiles-reload")
            .label("重读方案")
            .small()
            .on_click(cx.listener(|ui, _, _, cx| {
                if !ui.preview && !ui.exiting {
                    ui.profiles.load();
                    cx.notify();
                }
            }));
        if let Some(err) = &self.profiles.error {
            return body
                .child(text(err.clone()).text_color(p.amber))
                .child(row().child(reload));
        }
        let blocked = self.profiles_blocked();
        let save = Button::new("profiles-save")
            .label("另存当前设置")
            .small()
            .disabled(blocked || self.profiles.items.len() >= LIMIT)
            .on_click(cx.listener(|ui, _, _, cx| ui.change_profiles(false, cx)));
        body=body.child(text("在偏好设置中保存修改后，可在此另存。方案不含账号、房间、启动项、参与策略或数据清理规则。").text_sm().text_color(p.muted)).child(row().flex_wrap().child(save).child(reload).child(text(format!("{} / {LIMIT} 套",self.profiles.items.len()))));
        if self.dirty || self.json_dirty {
            body = body.child(text("请先处理设置表单或高级 JSON 草稿。").text_color(p.amber));
        }
        if let Some(msg) = &self.profiles.notice {
            body = body.child(text(msg.clone()).text_sm());
        }
        let current = DisplayValues::capture(&self.config);
        let mut choices = row().flex_wrap().gap_2();
        for (i, item) in self.profiles.items.iter().enumerate() {
            let label = format!(
                "预览 {}{}",
                item.name,
                if item.values == current {
                    " · 与当前相同"
                } else {
                    ""
                }
            );
            choices = choices.child(
                Button::new(("profile-preview", i))
                    .label(label)
                    .small()
                    .toggled(self.profiles.selected == Some(i))
                    .on_click(cx.listener(move |ui, _, _, cx| {
                        if ui.profiles.selected != Some(i) {
                            ui.profiles.new_name = None;
                        }
                        ui.profiles.selected = Some(i);
                        ui.profiles.deleting = false;
                        ui.profiles.notice = None;
                        cx.notify();
                    })),
            );
        }
        body = body.child(choices);
        let Some((i, item)) = self
            .profiles
            .selected
            .and_then(|i| self.profiles.items.get(i).map(|item| (i, item)))
        else {
            return body.child(text("另存或选择一套方案后，可对照当前设置。"));
        };
        let deleting = self.profiles.deleting;
        let apply = Button::new(("profile-apply", i))
            .label("切换并保存")
            .primary()
            .small()
            .disabled(blocked || deleting || current == item.values)
            .on_click(cx.listener(move |ui, _, window, cx| ui.apply_profile(i, window, cx)));
        let remove = Button::new(("profile-remove", i))
            .label(if deleting {
                "确认删除方案"
            } else {
                "删除方案"
            })
            .small()
            .disabled(blocked)
            .on_click(cx.listener(move |ui, _, _, cx| {
                if ui.profiles_blocked() || ui.profiles.selected != Some(i) {
                    return;
                }
                if deleting {
                    ui.change_profiles(true, cx);
                } else {
                    ui.profiles.deleting = true;
                    cx.notify();
                }
            }));
        let mut actions = row().flex_wrap().child(apply).child(remove);
        if deleting {
            actions = actions.child(
                Button::new("profile-cancel")
                    .label("取消删除")
                    .small()
                    .on_click(cx.listener(|ui, _, _, cx| {
                        ui.profiles.deleting = false;
                        cx.notify();
                    })),
            );
        }
        let differences = current.differences(&item.values);
        let mut preview = div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(p.line)
            .child(text(format!("{}：{}", item.name, item.values.summary())).text_sm())
            .child(
                text(if differences.is_empty() {
                    "所有显示偏好与当前设置相同。".into()
                } else {
                    format!("切换将修改 {} 项（当前 → 方案）", differences.len())
                })
                .text_sm()
                .text_color(p.muted),
            );
        for difference in differences {
            preview = preview.child(text(difference).text_sm());
        }
        if !deleting {
            let input = self.profiles.new_name.get_or_insert_with(|| {
                cx.new(|cx| InputState::new(window, cx).placeholder("输入新名称（最多 32 字）"))
            });
            preview = preview
                .child(
                    Input::new(input)
                        .aria_label("重命名或复制方案的新名称")
                        .disabled(blocked),
                )
                .child(
                    row()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(("profile-rename", i))
                                .small()
                                .label("重命名")
                                .disabled(blocked)
                                .on_click(
                                    cx.listener(move |ui, _, _, cx| ui.name_profile(i, false, cx)),
                                ),
                        )
                        .child(
                            Button::new(("profile-copy", i))
                                .small()
                                .label("复制为新方案")
                                .disabled(blocked || self.profiles.items.len() >= LIMIT)
                                .on_click(
                                    cx.listener(move |ui, _, _, cx| ui.name_profile(i, true, cx)),
                                ),
                        ),
                );
        }
        body.child(preview.child(actions))
    }
}

#[cfg(test)]
mod tests {
    use super::{DisplayValues, Profile, ProfileFile, Profiles, LIMIT, MAX_BYTES};
    use crate::model::Config;
    use serde_json::json;
    fn sample() -> Profile {
        Profile {
            name: "夜间".into(),
            values: DisplayValues::capture(&Config::default()),
        }
    }
    #[test]
    fn switch_preserves_non_display_fields() {
        let old: Config = serde_json::from_str(r#"{"rooms":[42]}"#).unwrap();
        let mut source = Config::default();
        source.auto_red = true;
        source.auto_follow = true;
        source.start_with_windows = true;
        source.log_response_persist = true;
        source.history_retention_days = 1;
        source.ui_font_size = 18;
        let values = DisplayValues::capture(&source);
        let mut expected = old.clone();
        expected.ui_font_size = 18;
        assert_eq!(values.merge(&old).unwrap(), expected);
        assert_eq!(
            DisplayValues::capture(&old).merge(&source).unwrap(),
            Config {
                ui_font_size: old.ui_font_size,
                ..source
            }
        );
    }
    #[test]
    fn invalid_files_are_rejected() {
        for data in [
            json!({}),
            json!({"version":2,"profiles":[]}),
            json!({"version":1,"profiles":vec![sample();LIMIT+1]}),
            json!({"version":1,"profiles":[sample(),sample()]}),
        ] {
            assert!(ProfileFile::decode(&serde_json::to_vec(&data).unwrap()).is_err());
        }
        let mut data = json!({"version":1,"profiles":[sample()]});
        data["profiles"][0]["values"]["auto_anchor"] = json!(true);
        assert!(ProfileFile::decode(&serde_json::to_vec(&data).unwrap()).is_err());
        assert!(ProfileFile::decode(&vec![0; MAX_BYTES + 1]).is_err());
        let mut bad = sample();
        bad.values.ui_font_size = 0;
        assert!(bad.values.merge(&Config::default()).is_err());
    }
    #[test]
    fn preview_only_lists_changed_display_values_in_switch_direction() {
        let current = sample().values;
        assert!(current.differences(&current).is_empty());
        let mut target = current.clone();
        target.ui_font_size += 1;
        target.log_auto_scroll = !target.log_auto_scroll;
        let diff = current.differences(&target);
        assert_eq!(diff.len(), 2);
        assert_eq!(
            diff[0],
            format!(
                "字号：{} px → {} px",
                current.ui_font_size, target.ui_font_size
            )
        );
        assert!(diff[1].starts_with("日志滚动："));
    }
    #[test]
    fn rename_and_copy_use_selected_values_and_fail_closed_on_invalid_or_stale_input() {
        let dir = std::env::temp_dir().join(format!("ui-profiles-copy-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("profiles.json");
        let mut profiles = Profiles {
            loaded: true,
            ..Default::default()
        };
        let mut original = sample();
        original.values.ui_font_size = 18;
        profiles
            .commit(&path, vec![original.clone()], Some(0))
            .unwrap();
        for bad in ["", "  ", " 夜间 ", "新\n名", &"字".repeat(33)] {
            assert!(profiles.name_selected(&path, 0, bad, true).is_err());
        }
        profiles.name_selected(&path, 0, "  备用  ", true).unwrap();
        assert_eq!(profiles.selected, Some(1));
        assert!(profiles.items[0] == original);
        assert_eq!(profiles.items[1].name, "备用");
        assert!(profiles.items[1].values == original.values);
        assert!(profiles.name_selected(&path, 0, "过时", false).is_err());
        profiles.name_selected(&path, 1, "副本", false).unwrap();
        let saved = ProfileFile::load(&path).unwrap();
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[1].name, "副本");
        std::fs::write(&path, b"broken").unwrap();
        assert!(profiles.name_selected(&path, 1, "不能覆盖", false).is_err());
        assert!(profiles.items == saved);
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
    #[test]
    fn changing_disk_file_blocks_delete_and_preserves_selection() {
        let dir = std::env::temp_dir().join(format!("ui-profiles-test-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("profiles.json");
        let mut profiles = Profiles {
            loaded: true,
            ..Default::default()
        };
        profiles.commit(&path, vec![sample()], Some(0)).unwrap();
        assert!(ProfileFile::load(&path).unwrap() == profiles.items);
        std::fs::write(&path, b"broken").unwrap();
        assert!(profiles.commit(&path, vec![], None).is_err());
        assert_eq!(profiles.selected, Some(0));
        assert_eq!(profiles.items.len(), 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"broken");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }
}
