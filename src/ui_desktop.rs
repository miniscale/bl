//! 本机热键记在显示偏好中，不跟随配置导入、方案切换或监控状态。迷你窗只在本次运行展示。
use super::{
    view::{row, text, tool_title},
    LotteryApp, Page,
};
use crate::ui_layout::Palette;
use anyhow::Result;
use gpui_kit::{
    component::{button::Button, Disableable, Sizable},
    div,
    prelude::*,
    Context, Div, Window,
};

#[path = "desktop_window.rs"]
mod native;
use native::{Hotkey, Panel};

#[derive(Default)]
pub(super) struct Desktop {
    initialized: bool,
    panel: Option<Panel>,
    visible: bool,
    errors: [Option<String>; 2],
    display_error: Option<String>,
}

impl Desktop {
    fn panel(&mut self) -> Result<&mut Panel> {
        if self.panel.is_none() {
            self.panel = Some(Panel::new()?);
        }
        Ok(self.panel.as_mut().unwrap())
    }

    pub(super) fn set_summary(&mut self, tip: &str) {
        if let Some(panel) = &mut self.panel {
            self.display_error = panel.update(tip).err().map(|e| format!("{e:#}"));
        }
    }

    fn active(&self, key: Hotkey) -> bool {
        self.panel.as_ref().is_some_and(|panel| panel.active(key))
    }

    fn bind(&mut self, key: Hotkey, enable: bool) -> bool {
        // 初始化时冲突的组合键不自动反复抢占。失败保留原偏好，允许显式重试或关闭。
        let result = if self.active(key) == enable {
            Ok(())
        } else {
            self.panel().and_then(|panel| panel.bind(key, enable))
        };
        self.errors[key as usize] = result.err().map(|e| format!("{e:#}"));
        self.errors[key as usize].is_none()
    }

    fn toggle(&mut self) -> Result<()> {
        let panel = self.panel()?;
        panel.toggle()?;
        self.visible = panel.visible();
        self.display_error = None;
        Ok(())
    }
}

impl LotteryApp {
    fn desktop_available(&self) -> bool {
        !self.preview && !self.exiting && self.native.is_some() && self.tray.is_some()
    }

    fn desktop_editable(&self) -> bool {
        self.desktop_available()
            && !self.restore_busy
            && self.page == Page::Tools
            && self.tools_tab == 11
    }

    fn change_hotkey(&mut self, key: Hotkey, enable: bool, cx: &mut Context<Self>) {
        if !self.desktop_editable() {
            return;
        }
        if self.desktop.bind(key, enable) {
            self.ui_preferences.desktop_hotkeys[key as usize] = enable;
            self.save_ui_preferences(cx);
        }
        cx.notify();
    }

    fn toggle_desktop(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = self.desktop.toggle() {
            self.report(Err(e), "", cx);
        }
        cx.notify();
    }

    pub(super) fn tick_desktop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.desktop_available() {
            self.desktop.panel.take();
            return;
        }
        if !self.desktop.initialized {
            self.desktop.initialized = true;
            for key in Hotkey::ALL {
                if self.ui_preferences.desktop_hotkeys[key as usize]
                    && !self.desktop.bind(key, true)
                {
                    self.report(
                        Err(anyhow::anyhow!("全局热键未生效，请在桌面控制中查看并重试")),
                        "",
                        cx,
                    );
                }
            }
        }
        let Some(panel) = self.desktop.panel.as_ref() else {
            return;
        };
        let requests = panel.take();
        let visible = panel.visible();
        if visible != self.desktop.visible {
            self.desktop.visible = visible;
            cx.notify();
        }
        if requests.restore {
            if let Some(native) = self.native {
                native.restore(window);
            }
        }
        if requests.toggle {
            self.toggle_desktop(cx);
        }
    }

    pub(super) fn desktop_view(&self, cx: &mut Context<Self>) -> Div {
        let p = Palette::new(cx);
        let mut body = div().w_full().flex().flex_col().gap_3();
        if !self.desktop_available() {
            return p.panel_frame(body).p_4().child(tool_title("桌面控制")).child(
                text(if self.preview {
                    "示例预览不创建悬浮窗，也不注册全局热键。"
                } else {
                    "主窗口或托盘不可用，无法启用桌面控制。"
                })
                .text_color(p.muted),
            );
        }
        let blocked = !self.desktop_editable();
        body = body.child(
            p.panel_frame(div().flex().flex_col().p_4().gap_2())
                .child(row().flex_wrap().justify_between().gap_2().child(tool_title("迷你悬浮窗"))
                    .child(Button::new("toggle-mini")
                        .small()
                        .label(if self.desktop.visible { "隐藏悬浮窗" } else { "显示悬浮窗" })
                        .disabled(blocked)
                        .on_click(cx.listener(|ui, _, _, cx| {
                            if ui.desktop_editable() { ui.toggle_desktop(cx); }
                        }))))
                .child(text("窗口置顶，可拖动标题栏。点击状态返回主窗口；关闭悬浮窗不会停止监控。重启后默认隐藏。")
                    .text_sm().text_color(p.muted)),
        );
        if let Some(error) = &self.desktop.display_error {
            body = body.child(text(error.clone()).text_color(p.amber));
        }
        let mut keys = p
            .panel_frame(div().flex().flex_col().p_4().gap_2())
            .child(tool_title("全局热键"))
            .child(
                text(
                    "在其他应用中也可使用，仅在本机记住开关。若组合键被占用，请先解除冲突再重试。",
                )
                .text_sm()
                .text_color(p.muted),
            );
        for key in Hotkey::ALL {
            let i = key as usize;
            let requested = self.ui_preferences.desktop_hotkeys[i];
            let active = self.desktop.active(key);
            let mut controls = row()
                .flex_wrap()
                .gap_2()
                .pt_2()
                .border_t_1()
                .border_color(p.line)
                .child(text(key.label()).flex_1().min_w_0())
                .child(
                    text(if active {
                        "已注册"
                    } else if requested {
                        "未生效"
                    } else {
                        "未启用"
                    })
                    .text_sm(),
                )
                .child(
                    Button::new(("hotkey-enable", i))
                        .small()
                        .label(if active {
                            "关闭"
                        } else if requested {
                            "重试"
                        } else {
                            "启用"
                        })
                        .disabled(blocked)
                        .on_click(
                            cx.listener(move |ui, _, _, cx| ui.change_hotkey(key, !active, cx)),
                        ),
                );
            if requested && !active {
                controls = controls.child(
                    Button::new(("hotkey-cancel", i))
                        .small()
                        .label("取消启用")
                        .disabled(blocked)
                        .on_click(
                            cx.listener(move |ui, _, _, cx| ui.change_hotkey(key, false, cx)),
                        ),
                );
            }
            keys = keys.child(controls);
            if let Some(error) = &self.desktop.errors[i] {
                keys = keys.child(text(error.clone()).text_sm().text_color(p.amber));
            }
        }
        body.child(keys)
    }
}
