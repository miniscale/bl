//! 离线版本与更新日志弹窗，沿用主窗口主题、文字选择与正文滚动区域。
use super::*;
use crate::app_info::{self, ChangeLine};

pub(super) fn show_about(window: &mut Window, cx: &mut App) {
    let scroll = ScrollHandle::new();
    window.open_dialog(cx, move |dialog, window, cx| {
        let p = Palette::new(cx);
        let mut body = col().gap_2().text_sm().text_color(p.ink).min_w_0();
        for (index, line) in app_info::change_lines().enumerate() {
            body = body.child(match line {
                ChangeLine::Release(title) => div()
                    .id(("change-release", index))
                    .flex_shrink_0()
                    .mt_2()
                    .text_lg()
                    .font_weight(FontWeight::BOLD)
                    .child(text(format!("版本 {title}")))
                    .into_any_element(),
                ChangeLine::Group(title) => div()
                    .id(("change-group", index))
                    .flex_shrink_0()
                    .mt_2()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.line)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(text(title))
                    .into_any_element(),
                ChangeLine::Item(item) => row()
                    .id(("change-item", index))
                    .items_start()
                    .gap_2()
                    .flex_shrink_0()
                    .child(div().text_color(p.accent).child("•"))
                    .child(div().flex_1().min_w_0().child(text(item)))
                    .into_any_element(),
                ChangeLine::Text(value) => div()
                    .id(("change-text", index))
                    .flex_shrink_0()
                    .child(text(value))
                    .into_any_element(),
            });
        }
        dialog
            .title("版本与更新日志")
            .width((cx.theme().font_size * 42.).min(window.viewport_size().width * 0.9))
            .child(
                col()
                    .gap_1()
                    .child(text("B站直播抽奖助手").font_weight(FontWeight::SEMIBOLD))
                    .child(text(format!("当前版本 v{}", app_info::VERSION)).text_color(p.accent))
                    .child(
                        text("以下为此版本内置的更新说明，可离线查看。")
                            .text_sm()
                            .text_color(p.muted),
                    ),
            )
            .child(dialog_scroll_area(
                "about-changelog-scroll",
                &scroll,
                window.viewport_size().height * 0.5,
                body,
            ))
            .footer(
                row().justify_end().child(
                    Button::new("close-about")
                        .primary()
                        .label("关闭")
                        .accessibility_label("关闭版本与更新日志")
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                ),
            )
    });
}
