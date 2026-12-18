//! 工作台的批量输入与撤销。只在确认时合并到最新配置，保留其他表单草稿。
use super::*;
use std::collections::BTreeSet;

// 解析结果同时保存有序去重后的候选房间和诊断计数；无效行号只保留前五个不同位置。
// duplicates 按输入项计数，既包含本机已存在的房间，也包含本次输入中的重复项。
#[derive(Default, Debug)]
struct Batch {
    add: BTreeSet<u64>,
    duplicates: usize,
    invalid: usize,
    invalid_lines: Vec<usize>,
}

// existing 必须沿用生效配置排序后的房间列表，二分查找才可靠；输入链接由 room_id 统一解析。
// 一行可以有多个输入项，中文与英文分隔符等价；不合法的项跳过，不阻止其余有效项加入。
fn parse_batch(input: &str, existing: &[u64]) -> Batch {
    let mut batch = Batch::default();
    for (i, line) in input.lines().enumerate() {
        for token in line
            .split(|c: char| c.is_whitespace() || ",，;；、".contains(c))
            .filter(|s| !s.is_empty())
        {
            if let Some(id) = room_id(token) {
                if existing.binary_search(&id).is_ok() || !batch.add.insert(id) {
                    batch.duplicates += 1;
                }
            } else {
                batch.invalid += 1;
                if batch.invalid_lines.len() < 5 && batch.invalid_lines.last() != Some(&(i + 1)) {
                    batch.invalid_lines.push(i + 1);
                }
            }
        }
    }
    batch
}

impl LotteryApp {
    // 弹窗每次重绘都重新读取当前配置与文本，预览计数因此反映其他入口已提交的房间变更。
    // 订阅句柄由弹窗闭包持有；文本编辑只刷新预览，尚未触发持久化或监控热更新。
    pub(super) fn batch_rooms(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let input = cx.new(|cx| TextareaState::new(window, cx));
        let changes = Rc::new(cx.subscribe_in(
            &input,
            window,
            |_, _, _: &InputEvent, window, _| window.refresh(),
        ));
        window.open_dialog(cx, move |dialog, window, cx| {
            let _watch = &changes;
            let owner = owner.clone();
            let Some(app) = owner.upgrade() else {
                return dialog;
            };
            let current = &app.read(cx).config.rooms;
            let raw = input.read(cx).value();
            let too_big = raw.len() > 256 * 1024;
            let batch = if too_big {
                Batch::default()
            } else {
                parse_batch(&raw, current)
            };
            let over = current.len() + batch.add.len() > 1000;
            let p = Palette::new(cx);
            let error = if too_big {
                "输入超过 256 KiB，请分批添加。".into()
            } else if over {
                format!(
                    "超过 1000 个房间上限，还能添加 {} 个。",
                    1000usize.saturating_sub(current.len())
                )
            } else if batch.invalid > 0 {
                format!(
                    "将跳过无效内容，检查行号 {:?}（最多列出 5 行）。",
                    batch.invalid_lines
                )
            } else {
                String::new()
            };
            let input = input.clone();
            dialog
                .title("批量添加直播间")
                .width((window.viewport_size().width * 0.9).min(px(580.)))
                .child(text("房间号或直播间链接，可用换行、空格、逗号或分号分隔。").text_sm())
                .child(
                    Textarea::new(&input).aria_label("直播间列表").h((window
                        .viewport_size()
                        .height
                        * 0.26)
                        .min(px(180.))),
                )
                .child(
                    text(format!(
                        "新增 {}  ·  重复或已存在 {}  ·  无效 {}",
                        batch.add.len(),
                        batch.duplicates,
                        batch.invalid
                    ))
                    .text_color(p.accent),
                )
                .when(!error.is_empty(), |d| {
                    d.child(text(error).text_sm().text_color(p.amber))
                })
                .footer(
                    row()
                        .justify_end()
                        .child(
                            Button::new("batch-cancel")
                                .label("取消")
                                .on_click(|_, w, cx| w.close_dialog(cx)),
                        )
                        .child(
                            Button::new("batch-confirm")
                                .primary()
                                .label(format!("添加 {} 个房间", batch.add.len()))
                                .disabled(batch.add.is_empty() || over || too_big)
                                .on_click(move |_, w, cx| {
                                    let _ = owner.update(cx, |ui, cx| {
                                        let result = (|| -> Result<()> {
                                            ensure!(!ui.json_dirty, "请先处理 JSON 草稿");
                                            ensure!(
                                                input.read(cx).value() == raw,
                                                "列表已更新，请重新确认"
                                            );
                                            // 按点击时的生效配置合并，只追加已预览的集合；persist 负责校验、保存和热更新。
                                            // 这里只同步 JSON 基线，不重建设置表单，避免抹掉其他设置草稿。
                                            let mut next = ui.config.clone();
                                            next.rooms.extend(&batch.add);
                                            ui.persist(next, w, cx)?;
                                            ui.sync_json(w, cx);
                                            Ok(())
                                        })();
                                        if result.is_ok() {
                                            w.close_dialog(cx);
                                        }
                                        ui.report(
                                            result,
                                            format!("已添加 {} 个房间", batch.add.len()),
                                            cx,
                                        );
                                    });
                                }),
                        ),
                )
        });
    }

    // 仅在最近一次删除后不足三十秒时允许撤销，同时恢复该房间原来的开播提醒选择。
    // 成功提交房间变更会由 persist 清除撤销记录，重复点击不能再次恢复旧操作。
    pub(super) fn undo_room(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let result = (|| -> Result<()> {
            ensure!(!self.json_dirty, "请先处理 JSON 草稿");
            let (last, notify, at) = self.removed_room.context("撤销已过期")?;
            ensure!(
                last == id && at.elapsed() < Duration::from_secs(30),
                "撤销已过期"
            );
            let mut next = self.config.clone();
            next.rooms.push(id);
            if notify {
                next.live_notice_rooms.push(id);
            }
            self.persist(next, window, cx)?;
            self.sync_json(window, cx);
            Ok(())
        })();
        self.report(result, format!("已恢复房间 {id} 及原开播提醒设置"), cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_batch, BTreeSet};
    #[test]
    fn batch_keeps_valid_unique_rooms_and_locates_bad_lines() {
        let batch = parse_batch(
            "12 12，13;0\r\nhttps://live.bilibili.com/14?a=1； 014\n非法、15",
            &[12],
        );
        assert_eq!(batch.add, BTreeSet::from([13, 14, 15]));
        assert_eq!(batch.duplicates, 3);
        assert_eq!(batch.invalid, 2);
        assert_eq!(batch.invalid_lines, [1, 3]);
    }
}
