//! 文件导入只提交预览过的快照。合并时沿用本机设置，不带入文件内的自动操作授权。
use super::{col, div, px, row, text};
use crate::{
    model::Config,
    settings::{self, SettingKind},
    ui::feature_host::ImportHost,
    ui_layout::Palette,
    ui_scroll::dialog_scroll_area,
};
use anyhow::{ensure, Result};
use gpui_kit::{
    component::{
        button::{Button, ButtonVariants},
        Disableable as _, WindowExt as _,
    },
    prelude::*,
    *,
};
use std::rc::Rc;

// 已设限制时，旧配置缺少范围或带入不同范围都不能静默放宽本机授权。
fn preserve_scope(current:&Config, next:&mut Config) {
    if !current.red_scope.is_default() {next.red_scope.clone_from(&current.red_scope);}
}

// 合并只扩充监控房间；替换则采用解析并校验过的文件配置，包括其提醒和设置值。
#[derive(Clone, Copy)]
pub(in crate::ui) enum Action {
    MergeRooms,
    Replace,
}

// 一次确认对应一份不可变计划：before 是预览基线，file 是文件结果，warning 记录解析保护提示。
// 弹窗重绘只复用计划，不偷偷将新的本机配置作为用户已确认的基线。
pub(in crate::ui) struct Import {
    pub(in crate::ui) before: Config,
    pub(in crate::ui) file: Config,
    pub(in crate::ui) warning: Option<&'static str>,
    pub(in crate::ui) draft: Option<JsonDraft>,
}

pub(in crate::ui) struct JsonDraft {
    pub(in crate::ui) text: String,
    pub(in crate::ui) exit_after: bool,
}

// 此处仅检查可能对账号发起参与、关注或取关的四项授权，不把自动启动等运行选项混入。
fn automatic(c: &Config) -> bool {
    c.auto_anchor || c.auto_red || c.auto_follow || c.auto_unfollow
}

impl Import {
    pub(in crate::ui) fn checked_json(
        &self,
        current: &Config,
        text: &str,
        monitoring: bool,
    ) -> Result<Config> {
        ensure!(
            self.draft.as_ref().is_some_and(|d| d.text == text),
            "JSON 草稿已变化，请重新预览"
        );
        ensure!(current == &self.before, "生效配置已变化，请重新预览");
        let (mut next, warning) = crate::store::import_settings(text, monitoring)?;
        preserve_scope(current,&mut next);
        ensure!(
            next == self.file && warning == self.warning,
            "解析结果已变化，请重新预览"
        );
        Ok(next)
    }
    // 真正提交前要求完整配置仍与预览基线相等，防止覆盖预览之后保存的设置或开播提醒。
    // 合并不会复制文件授权，但本机已有的自动操作会覆盖新增房间，因此同样检查当前房间限制。
    pub(in crate::ui) fn candidate(&self, current: &Config, action: Action) -> Result<Config> {
        ensure!(current == &self.before, "生效配置已变更，请重新预览导入");
        let mut next = match action {
            Action::Replace => self.file.clone(),
            Action::MergeRooms => {
                let mut merged = current.clone();
                merged.rooms.extend_from_slice(&self.file.rooms);
                merged
            }
        };
        // 脚本的「仅当前房间」在桌面端无法表达。合并也不能绕过解析时的保护。
        ensure!(
            self.warning.is_none() || !automatic(&next),
            "脚本限定了当前房间，请先关闭本机自动参与、关注和取关后再合并"
        );
        preserve_scope(current,&mut next);
        next.validate()?;
        ensure!(&next != current, "没有需要导入的变更");
        Ok(next)
    }
}

// 已生效配置与 store::import_settings 的结果均经过排序去重。
fn difference(left: &[u64], right: &[u64]) -> Vec<u64> {
    left.iter()
        .copied()
        .filter(|id| right.binary_search(id).is_err())
        .collect()
}

// 数量取完整差集，正文仅列前六项，避免大批导入令确认窗口失去可读性。
fn list_change(name: &str, before: &[u64], after: &[u64]) -> String {
    let added = difference(after, before);
    let removed = difference(before, after);
    let mut summary = format!(
        "{name}  {} → {}  ·  新增 {}  ·  移除 {}",
        before.len(),
        after.len(),
        added.len(),
        removed.len()
    );
    for (label, ids) in [("新增", added), ("移除", removed)] {
        if !ids.is_empty() {
            let sample = ids
                .iter()
                .take(6)
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join("、");
            summary.push_str(&format!("\n{label}  {sample}"));
            if ids.len() > 6 {
                summary.push_str(" 等");
            }
        }
    }
    summary
}

fn display_value(kind: SettingKind, value: &str) -> String {
    match kind {
        SettingKind::Bool => if value == "true" { "开启" } else { "关闭" }.into(),
        SettingKind::Choice { options } => options
            .iter()
            .find(|(key, _)| *key == value)
            .map_or(value, |(_, label)| *label)
            .to_owned(),
        // 自由文本可能包含私密内容或换行，不直接拼入预览。
        SettingKind::Text { .. } => format!("{} 字", value.chars().count()),
        SettingKind::Number { .. } => value.to_owned(),
    }
}

// 播放器路径作为敏感变更展示新旧值；单行预览最多取一百六十个字符，省略号明确表示并非完整路径。
const PLAYER_PATH_PREVIEW_CHARS: usize = 160;
fn player_path_preview(value: &str) -> String {
    if value.is_empty() {
        return "（空）".into();
    }
    let mut chars = value.chars().map(|c| if c.is_control() { ' ' } else { c });
    let mut preview: String = chars.by_ref().take(PLAYER_PATH_PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        preview.push('…');
    }
    preview
}

// 借助设置定义和编辑器序列保持字段顺序一致；授权、持久日志及外部程序相关项单列供确认。
// 普通自由文本只显示字符数，同长度但内容不同也必须提示变更，避免误报为无变化。
fn settings_diff(before: &Config, after: &Config) -> (Vec<String>, Vec<String>) {
    let mut sensitive = Vec::new();
    if before.red_scope!=after.red_scope {sensitive.push("红包自动参与范围发生变化，请核对房间及本机分组".into());}
    let mut other = Vec::new();
    for ((def, old), new) in settings::SETTINGS
        .iter()
        .zip(settings::editor_values(before))
        .zip(settings::editor_values(after))
    {
        if old == new {
            continue;
        }
        let line = if def.key == "room_open_program" {
            format!(
                "{}  {} → {}",
                def.label,
                player_path_preview(&old),
                player_path_preview(&new)
            )
        } else if matches!(def.kind, SettingKind::Text { .. })
            && old.chars().count() == new.chars().count()
        {
            format!("{}  内容变更（{} 字）", def.label, new.chars().count())
        } else {
            format!(
                "{}  {} → {}",
                def.label,
                display_value(def.kind, &old),
                display_value(def.kind, &new)
            )
        };
        match def.key {
            "auto_anchor"
            | "auto_red"
            | "auto_follow"
            | "auto_unfollow"
            | "start_with_windows"
            | "auto_start_monitor"
            | "log_network_persist"
            | "log_response_persist"
            | "room_open_mode"
            | "room_open_program" => sensitive.push(line),
            _ => other.push(line),
        }
    }
    (sensitive, other)
}

pub(in crate::ui) fn preview(
    before: Config,
    next: Config,
    warning: Option<&'static str>,
    draft: Option<JsonDraft>,
    host: ImportHost,
    window: &mut Window,
    cx: &mut App,
) {
    let json_preview = draft.is_some();
    let exit_after = draft.as_ref().is_some_and(|d| d.exit_after);
    let mut next=next;
    preserve_scope(&before,&mut next);
    let plan = Rc::new(Import {
        before,
        file: next,
        warning,
        draft,
    });
    let (before, file) = (&plan.before, &plan.file);
    let rooms = list_change("监控房间", &before.rooms, &file.rooms);
    let notices = list_change(
        "开播提醒",
        &before.live_notice_rooms,
        &file.live_notice_rooms,
    );
    let (mut sensitive, other) = settings_diff(before, file);
    if !before.red_scope.is_default() {sensitive.push("保留本机红包自动参与范围；请从红包范围入口单独更改".into());}
    let count = sensitive.len() + other.len();
    let (sensitive, other) = (sensitive.join("\n"), other.join("\n"));
    let identical = before == file;
    let merge = (!json_preview).then(|| plan.candidate(before, Action::MergeRooms));
    let merge_hint = match &merge {
        Some(Ok(merged)) => format!(
            "只合并房间会新增 {} 个房间，保留现有房间、开播提醒和全部设置。",
            merged.rooms.len() - before.rooms.len()
        ),
        Some(Err(e)) => format!("无法合并房间。{e}"),
        None => String::new(),
    };
    let can_merge = matches!(merge, Some(Ok(_)));
    let scroll = ScrollHandle::new();
    window.open_dialog(cx, move |dialog, window, cx| {
            let p = Palette::new(cx);
            let button = |id: &'static str, label: &'static str, action: Action| {
                let host = host.clone();
                let plan = plan.clone();
                Button::new(id).label(label).on_click(move |_, w, cx| {
                    host.commit_import(&plan, action, w, cx);
                })
            };
            let body = col().w_full().pr_3().gap_2().text_sm().text_color(p.ink)
                .child(text(if identical && json_preview { "配置值相同。确认将按已保存格式整理草稿，不写入配置。" }
                    else if identical { "与当前生效配置相同，无需导入。" }
                    else if json_preview { "确认后替换配置，监控中也会立即生效。缺少的设置按默认值处理，取消保留草稿。" }
                    else { "替换配置将应用以下变更，文件缺少的设置会使用默认值。" }).font_weight(FontWeight::MEDIUM))
                .when(warning.is_some(), |d| d.child(text("桌面端无法限定浏览器当前房间。替换后将关闭自动参与和自动关注。请核对房间范围。").text_color(p.amber)))
                .when(!sensitive.is_empty(), |d| d.child(div().flex_shrink_0().rounded_lg().bg(p.wash(p.amber)).p_3()
                    .child(text("请核对敏感开关").text_color(p.amber).font_weight(FontWeight::SEMIBOLD))
                    .child(text(sensitive.clone()))))
                .when(!identical && automatic(&plan.file), |d| d.child(text("替换后有自动操作开启，请在确认前核对参与和关注设置。").text_color(p.amber)))
                .child(text(rooms.clone()))
                .child(text(notices.clone()))
                .when(!json_preview, |d| d.child(text(merge_hint.clone()).text_color(if can_merge { p.accent } else { p.muted })))
                .when(can_merge && automatic(&plan.before), |d| d.child(text("合并后，本机已开启的自动操作也将适用于新增房间。").text_color(p.amber)))
                .child(text(format!("设置变更 {count} 项（含敏感开关）")).font_weight(FontWeight::MEDIUM))
                .when(!other.is_empty(), |d| d.child(text(other.clone()).flex_shrink_0()));
            dialog.title(if json_preview { "高级 JSON 变更预览" } else { "配置导入预览" }).width((window.viewport_size().width * 0.9).min(px(640.)))
                .child(dialog_scroll_area("import-diff", &scroll, window.viewport_size().height * 0.55, body))
                .footer(row().justify_end().flex_wrap()
                    .child(Button::new("import-cancel").label("取消").on_click(|_, w, cx| w.close_dialog(cx)))
                    .when(!json_preview, |r| r.child(button("import-merge", "只合并房间", Action::MergeRooms).disabled(!can_merge)))
                    .child(button("import-replace", if exit_after { "确认并退出" } else if json_preview && identical { "整理草稿" } else { "确认替换配置" }, Action::Replace).primary().disabled(identical && !json_preview)))
        });
}

#[cfg(test)]
mod tests {
    use super::{
        automatic, difference, player_path_preview, settings_diff, Action, Config, Import,
        PLAYER_PATH_PREVIEW_CHARS,
    };
    use crate::store;

    fn preview(before: Config, json: &str) -> Import {
        let (file, warning) = store::import_settings(json, false).unwrap();
        Import {
            before,
            file,
            warning,
            draft: None,
        }
    }

    #[test]
    fn json_confirmation_requires_unchanged_draft_baseline_and_runtime_permission() {
        let before = Config::default();
        let text = r#"{"rooms":[1],"auto_follow":true}"#;
        let mut plan = preview(before.clone(), text);
        plan.draft = Some(super::JsonDraft {
            text: text.into(),
            exit_after: false,
        });
        assert_eq!(plan.checked_json(&before, text, true).unwrap(), plan.file);
        assert!(plan
            .checked_json(&before, &format!("{text} "), false)
            .is_err());
        assert!(plan.checked_json(&plan.file, text, false).is_err());
        let script = r#"{"rooms":[{"roomId":1}]}"#;
        let mut plan = preview(before.clone(), script);
        plan.draft = Some(super::JsonDraft {
            text: script.into(),
            exit_after: true,
        });
        assert!(plan.checked_json(&before, script, false).is_ok());
        assert!(plan.checked_json(&before, script, true).is_err());
    }

    #[test]
    fn merge_is_only_the_room_union_and_replace_keeps_file_choices() {
        let before = Config {
            rooms: vec![1, 3],
            live_notice_rooms: vec![1],
            poll_seconds: 90,
            ..Config::default()
        };
        let plan = preview(
            before.clone(),
            r#"{"rooms":[3,2,2],"live_notice_rooms":[2,3],"auto_follow":true,"start_with_windows":true}"#,
        );
        let merged = plan.candidate(&before, Action::MergeRooms).unwrap();
        assert_eq!(
            merged,
            Config {
                rooms: vec![1, 2, 3],
                ..before.clone()
            }
        );
        assert_eq!(plan.candidate(&before, Action::Replace).unwrap(), plan.file);
        assert_eq!(plan.before, before);
        assert_eq!(difference(&plan.file.rooms, &before.rooms), [2]);
        assert_eq!(
            difference(&before.live_notice_rooms, &plan.file.live_notice_rooms),
            [1]
        );
    }

    #[test]
    fn stale_preview_never_overwrites_a_changed_setting_or_reminder() {
        let plan = preview(
            Config {
                rooms: vec![1],
                ..Config::default()
            },
            r#"{"rooms":[2]}"#,
        );
        for changed in [
            Config {
                live_notice_rooms: vec![1],
                ..plan.before.clone()
            },
            Config {
                auto_red: true,
                ..plan.before.clone()
            },
        ] {
            for action in [Action::MergeRooms, Action::Replace] {
                assert!(plan.candidate(&changed, action).is_err());
            }
        }
    }

    #[test]
    fn only_current_room_cannot_extend_local_automatic_actions() {
        let plan = preview(
            Config {
                auto_red: true,
                ..Config::default()
            },
            r#"{"rooms":[11],"onlyCurrentRoom":true,"autoJoinAnchor":true,"autoFollow":true}"#,
        );
        assert!(plan.warning.is_some());
        assert!(plan.candidate(&plan.before, Action::MergeRooms).is_err());
        assert!(!automatic(
            &plan.candidate(&plan.before, Action::Replace).unwrap()
        ));
    }

    #[test]
    fn empty_or_oversized_merge_leaves_replace_available() {
        let before = Config {
            rooms: (1..=1000).collect(),
            ..Config::default()
        };
        for json in [r#"{"rooms":[3]}"#, r#"{"rooms":[1001]}"#] {
            let plan = preview(before.clone(), json);
            assert!(plan.candidate(&before, Action::MergeRooms).is_err());
            assert!(plan.candidate(&before, Action::Replace).is_ok());
        }
        let same = preview(Config::default(), r#"{"rooms":[]}"#);
        assert!(same.candidate(&same.before, Action::Replace).is_err());
    }

    #[test]
    fn diff_separates_sensitive_changes_and_keeps_free_text_private() {
        let file = Config {
            rooms: vec![2],
            live_notice_rooms: vec![2],
            auto_anchor: true,
            auto_red: true,
            auto_follow: true,
            auto_unfollow: true,
            start_with_windows: true,
            auto_start_monitor: false,
            log_network_persist: true,
            log_response_persist: true,
            theme_mode: "dark".into(),
            exclude_keywords: "私密关键词".into(),
            ..Config::default()
        };
        let (sensitive, other) = settings_diff(&Config::default(), &file);
        assert_eq!(sensitive.len(), 8);
        assert_eq!(other.len(), 2);
        assert!(other.iter().any(|line| line.contains("跟随系统 → 深色")));
        assert!(!other.join("\n").contains(&file.exclude_keywords));
    }

    #[test]
    fn opening_mode_and_player_path_are_sensitive_even_for_same_length_paths() {
        let before = Config {
            room_open_mode: "browser".into(),
            room_open_program: r"C:\Tools\old.exe".into(),
            ..Config::default()
        };
        let after = Config {
            room_open_mode: "custom".into(),
            room_open_program: r"D:\Tools\new.exe".into(),
            ..Config::default()
        };
        assert_eq!(
            before.room_open_program.chars().count(),
            after.room_open_program.chars().count()
        );
        let (sensitive, other) = settings_diff(&before, &after);
        assert_eq!(sensitive.len(), 2);
        assert!(other.is_empty());
        assert!(sensitive
            .iter()
            .any(|line| line.starts_with("直播间打开方式") && line.contains('→')));
        let path = sensitive
            .iter()
            .find(|line| line.starts_with("播放器程序路径"))
            .unwrap();
        assert!(
            path.contains(r"C:\Tools\old.exe") && path.contains(r"D:\Tools\new.exe"),
            "{path}"
        );
        assert!(!path.contains("内容变更"), "{path}");
    }

    #[test]
    fn player_path_preview_is_single_line_bounded_and_explicit_about_empty_or_truncated() {
        let limit = "甲".repeat(PLAYER_PATH_PREVIEW_CHARS);
        assert_eq!(player_path_preview(&limit), limit);
        let shown = player_path_preview(&format!("{limit}乙"));
        assert_eq!(shown, format!("{limit}…"));
        assert_eq!(shown.chars().count(), PLAYER_PATH_PREVIEW_CHARS + 1);
        assert_eq!(player_path_preview(""), "（空）");
        assert_eq!(player_path_preview("C:\\a\nb\rc\td"), "C:\\a b c d");

        let before = Config {
            room_open_mode: "browser".into(),
            room_open_program: String::new(),
            ..Config::default()
        };
        let after = Config {
            room_open_mode: "custom".into(),
            room_open_program: format!(
                "C:\\播放器\n目录\\{}\\player.exe",
                "甲".repeat(PLAYER_PATH_PREVIEW_CHARS)
            ),
            ..Config::default()
        };
        let (sensitive, other) = settings_diff(&before, &after);
        assert!(other.is_empty());
        let path = sensitive
            .iter()
            .find(|line| line.starts_with("播放器程序路径"))
            .unwrap();
        assert!(path.contains("（空）"), "{path}");
        assert!(path.ends_with('…'), "{path}");
        assert!(
            !path.chars().any(|c| matches!(c, '\n' | '\r' | '\t')),
            "{path}"
        );
    }
}
