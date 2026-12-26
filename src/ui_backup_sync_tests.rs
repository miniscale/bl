//! 独立真实绘制/输入测试；只使用临时目录与本机回环服务。
use super::{apply_theme, theme_mode, LotteryApp, Plan, Theme};
use crate::ui::{LedgerRestore, Page};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{
    point, px, size, App, AppContext, Bounds, Entity, Pixels, Point, Window, WindowBounds,
    WindowOptions,
};
use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    rc::Rc,
    time::Duration,
};

thread_local! {static BOUNDS:RefCell<BTreeMap<&'static str,Bounds<Pixels>>>=const{RefCell::new(BTreeMap::new())};}
pub(super) fn record(name: &'static str, bounds: Bounds<Pixels>) {
    BOUNDS.with(|m| {
        m.borrow_mut().insert(name, bounds);
    });
}
fn draw(window: &mut Window, cx: &mut App) {
    window.refresh();
    window.draw(cx).clear(cx);
}
fn target(
    name: &'static str,
    app: &Entity<LotteryApp>,
    window: &mut Window,
    cx: &mut App,
) -> Bounds<Pixels> {
    draw(window, cx);
    let initial = BOUNDS.with(|m| m.borrow()[name]);
    let scroll = app.read(cx).account_scroll.clone();
    let viewport = scroll.bounds();
    let offset = scroll.offset();
    scroll.set_offset(point(
        offset.x,
        offset.y - (initial.center().y - viewport.center().y),
    ));
    for _ in 0..3 {
        draw(window, cx);
    }
    let b = BOUNDS.with(|m| m.borrow()[name]);
    assert!(
        b.top() >= viewport.top()
            && b.bottom() <= viewport.bottom()
            && b.left() >= viewport.left()
            && b.right() <= viewport.right(),
        "{name}未能滚入真实视口：{b:?}/{viewport:?}"
    );
    assert!(
        b.right() <= window.viewport_size().width && b.bottom() <= window.viewport_size().height
    );
    b
}
fn click(position: Point<Pixels>, window: &mut Window, cx: &mut App) {
    use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    for e in [
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..Default::default()
        }),
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
    ] {
        window.dispatch_event(e, cx);
        draw(window, cx);
    }
}
#[test]
#[ignore = "需要 Windows 图形环境；离线隐藏窗口，使用临时文件模拟另存为选择结果，单独运行"]
fn hidden_account_compact_actions_and_json_copy() {
    use super::super::render_tests::{JSON_ACTIONS, WEBDAV_MINIMUM_VIEWPORT};
    use crate::ui::AccountTab;
    let sandbox = crate::webdav::tests::Sandbox::new();
    let path = sandbox.0.join("未应用的草稿.json");
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move |cx| {
        gpui_kit::init(cx);
        let options = WindowOptions { show: false, focus: false, ..Default::default() };
        let open = gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| {
            let (config, shared, _) = crate::ui::preview::sample();
            let mut ui = LotteryApp::new(config, shared, None, true, None, window, cx);
            ui.native = None;
            ui
        }));
        cx.spawn(async move |cx| {
            let (handle, app) = open.await.unwrap();
            for (narrow, font) in [(false, 14), (true, 18)] {
                WEBDAV_MINIMUM_VIEWPORT.set(narrow);
                handle.update(cx, |_, window, cx| {
                    app.update(cx, |ui, cx| {
                        ui.ui_preferences.sidebar_collapsed = false;
                        ui.config.ui_font_size = font;
                        window.set_rem_size(px(crate::ui_layout::rem_size(font)));
                        ui.navigate(Page::Account, window, cx);
                        ui.select_account_tab(AccountTab::Sync, window, cx);
                    });
                    BOUNDS.with_borrow_mut(|b| b.clear());
                    draw(window, cx);
                    let area = app.read(cx).account_scroll.bounds();
                    let compact = |b: Bounds<Pixels>| {
                        assert!(b.size.width > px(0.) && b.size.width < area.size.width * 0.5,
                            "按钮不应拉满整行：{b:?} / {area:?}");
                        assert!(b.left() >= area.left() && b.right() <= area.right());
                    };
                    BOUNDS.with_borrow(|b| {
                        for name in ["save", "create", "upload", "preview", "download", "prepare", "conflicts"] {
                            compact(b[name]);
                        }
                        for (field, button) in [("local", "preview"), ("remote", "download")] {
                            assert!(b[field].size.width > px(0.));
                            assert!(b[field].right() <= b[button].left() || b[field].bottom() <= b[button].top());
                            if !narrow { assert_eq!(b[field].top(), b[button].top()); }
                        }
                        assert_eq!(b["records"].top() == b["medals"].top(), !narrow);
                    });
                    app.update(cx, |ui, cx| ui.select_account_tab(AccountTab::Json, window, cx));
                    draw(window, cx);
                    let buttons = JSON_ACTIONS.take();
                    assert_eq!(buttons.len(), 2);
                    compact(buttons[0]);
                    compact(buttons[1]);
                    assert!(buttons[0].right() <= buttons[1].left());
                    assert_eq!(buttons[0].top(), buttons[1].top());
                    assert!(app.read(cx).json_save_as_disabled());
                }).unwrap();
            }
            WEBDAV_MINIMUM_VIEWPORT.set(false);
            let draft = "{\n  \"rooms\": [123],\n  \"备注\": ";
            let original = cx.update(|cx| app.read(cx).config.clone());
            for (index, choice) in [None, Some(path.clone()), Some(path.clone())].into_iter().enumerate() {
                handle.update(cx, |_, window, cx| {
                    app.update(cx, |ui, cx| {
                        ui.footer = Default::default();
                        ui.json_input.update(cx, |s, cx| s.set_value(draft, window, cx));
                        ui.json_dirty = true;
                        ui.dirty = true;
                        ui.preview = false;
                        assert!(!ui.json_save_as_disabled());
                        ui.save_json_selection(std::future::ready(Ok(choice)), cx);
                        assert!(ui.json_save_as_disabled() && !ui.ready_to_exit(cx));
                        ui.preview = true;
                        if index == 1 {
                            ui.json_input.update(cx, |s, cx| s.set_value("{}", window, cx));
                        }
                    });
                }).unwrap();
                for _ in 0..200 {
                    if !cx.update(|cx| app.read(cx).json_saving) { break; }
                    cx.background_executor().timer(Duration::from_millis(10)).await;
                }
                cx.update(|cx| {
                    let ui = app.read(cx);
                    assert!(!ui.json_saving && ui.json_dirty && ui.dirty);
                    assert_eq!(ui.config, original);
                    assert_eq!(ui.json_input.read(cx).value().as_str(), if index == 1 { "{}" } else { draft });
                    if index == 0 {
                        assert!(ui.footer.current.is_none() && !path.exists());
                    } else {
                        assert_eq!(std::fs::read_to_string(&path).unwrap(), draft);
                        assert_eq!(ui.footer.current.as_ref().unwrap().is_error(), index == 2);
                    }
                });
            }
            done.set(true);
            cx.update(|cx| cx.quit());
        }).detach();
    });
    assert!(finished.get(), "账号页回归未完成");
}

#[test]
fn backup_sync_http_warning_covers_authenticated_and_anonymous_saved_endpoints() {
    let mut config = crate::webdav::Config {
        directory: "http://example.invalid/backups/".into(),
        username: "fixture".into(),
        password: "fixture-secret".into(),
        automatic: false,
    };
    let warning = super::http_warning(Some(&config)).unwrap();
    assert!(
        warning.contains("用户名、密码")
            && warning.contains("网络功能已停用")
            && warning.contains("HTTPS")
    );
    assert!(!warning.contains(&config.password));
    config.username.clear();
    config.password.clear();
    let warning = super::http_warning(Some(&config)).unwrap();
    assert!(warning.contains("网络功能已停用") && warning.contains("HTTPS"));
    config.directory = "https://example.invalid/backups/".into();
    assert!(super::http_warning(Some(&config)).is_none());
    config.directory = "http://127.0.0.1/backups/".into();
    assert!(
        super::http_warning(Some(&config)).is_some_and(|warning| warning.contains("回环 IP")
            && warning.contains("绕过代理")
            && warning.contains("仍未加密")
            && warning.contains("凭据和数据以明文传输")
            && warning.contains("敏感数据建议使用可信本机服务"))
    );
    assert!(super::http_warning(None).is_none());
}
#[test]
#[ignore = "需要Windows图形环境，临时数据/回环服务；单独 --ignored --test-threads=1"]
fn hidden_backup_sync_options_package_preview_merge_conflicts_and_close() {
    use gpui_kit::{KeyDownEvent, Keystroke, PlatformInput, ScrollDelta, ScrollEvent};
    let previous = std::env::var_os("LOCALAPPDATA");
    let sandbox = crate::webdav::tests::Sandbox::new();
    std::env::set_var("LOCALAPPDATA", &sandbox.0);
    let dir = crate::store::dir();
    drop(crate::database::open(&dir).unwrap());
    // 尚未生成配置时也不得将草稿写入运行目录，绕过应用前的差异确认。
    let config_path = dir.join("config.json");
    assert!(crate::store::save_json_copy(config_path.clone(), "{}").is_err());
    assert!(!config_path.exists());
    let result = Rc::new(RefCell::new(None::<String>));
    let report = result.clone();
    let finished = Rc::new(Cell::new(false));
    let finish = finished.clone();
    let completed = Rc::new(Cell::new(0));
    let count = completed.clone();
    super::super::render_tests::WEBDAV_MINIMUM_VIEWPORT.set(true);
    gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(move|cx|{
        gpui_kit::init(cx);cx.spawn(async move|cx|{
            let mut opened=None;
            let check:anyhow::Result<()>=async{
                let options=WindowOptions{show:false,focus:false,window_bounds:Some(WindowBounds::Windowed(Bounds::new(point(px(0.),px(0.)),size(px(960.),px(640.))))),..Default::default()};
                let (handle,app)=cx.update(|cx|gpui_kit::open_window(options,cx,|window,cx|cx.new(|cx|{
                    let(mut config,shared,_)=crate::ui::preview::sample();config.ui_font_size=18;config.auto_start_monitor=false;
                    let mut ui=LotteryApp::new(config,shared,None,true,None,window,cx);ui.native=None;ui.preview=false;ui
                }))).await?;opened=Some(handle);
                handle.update(cx,|_,w,_|w.resize(size(px(960.),px(640.))))?;
                cx.background_executor().timer(Duration::from_millis(60)).await;
                for mode in ["light","dark"]{
                    let fixture=crate::webdav_sync::tests::Fixture::new();let config=fixture.config.clone();
                    handle.update(cx,|_,window,cx|{
                        app.update(cx,|ui,cx|{
                            ui.restore=LedgerRestore::Done;ui.config.ui_font_size=18;ui.config.theme_mode=mode.into();crate::store::save(&ui.config).unwrap();Theme::change(theme_mode(&ui.config,window.appearance()),Some(window),cx);apply_theme(&ui.config,cx);
                            ui.backup_sync.draft.preferences=false;ui.backup_sync.saved=Some(ui.backup_sync.draft.clone());
                            ui.navigate(Page::Account,window,cx);
                            ui.select_account_tab(crate::ui::AccountTab::Sync,window,cx);
                            ui.webdav.directory.update(cx,|s,cx|s.set_value(config.directory.clone(),window,cx));ui.webdav.username.update(cx,|s,cx|s.set_value(config.username.clone(),window,cx));ui.webdav.password.update(cx,|s,cx|s.set_value(config.password.clone(),window,cx));ui.save_webdav(cx);
                        });
                        let b=target("http-warning",&app,window,cx);assert!(b.size.height>px(0.));
                        app.update(cx,|ui,cx|ui.webdav.directory.update(cx,|s,cx|s.set_value("https://example.invalid/",window,cx)));
                        assert!(super::http_warning(app.read(cx).webdav.saved.as_ref().map(|saved|&saved.config)).is_some(),"未保存HTTPS草稿不能隐藏实际HTTP连接的警示");
                        app.update(cx,|ui,cx|ui.webdav.directory.update(cx,|s,cx|s.set_value(config.directory.clone(),window,cx)));
                        // 翻页等待帧仍显示原控件，但不能改变选择或启动第二次操作。
                        let b=target("preferences",&app,window,cx);
                        app.update(cx, |ui, cx| {
                            ui.backup_sync.busy = true;
                            assert!(ui.sync_controls_disabled(cx));
                            ui.backup_sync.paging_conflicts = true;
                            assert!(ui.sync_disabled(cx) && !ui.sync_controls_disabled(cx));
                            assert!(ui.data_directory_gate(cx).blocks_exit());
                            cx.notify();
                        });
                        draw(window, cx);
                        assert_eq!(BOUNDS.with(|m| m.borrow()["preferences"]), b);
                        click(b.center(), window, cx);
                        assert!(!app.read(cx).backup_sync.draft.preferences);
                        app.update(cx, |ui, cx| {
                            ui.backup_sync.paging_conflicts = false;
                            ui.backup_sync.busy = false;
                            cx.notify();
                        });
                        draw(window, cx);
                        click(b.center(),window,cx);
                        assert!(app.read(cx).backup_sync.draft.preferences);assert!(!app.read(cx).backup_sync.saved.as_ref().unwrap().preferences);
                        let b=target("save",&app,window,cx);click(b.center(),window,cx);
                        assert!(crate::backup_bundle::Options::load(&crate::store::dir()).unwrap().preferences);
                        let b=target("create",&app,window,cx);click(b.center(),window,cx);assert!(app.read(cx).backup_sync.busy);
                        assert!(app.read(cx).data_directory_gate(cx).blocks_exit());
                    })?;
                    for _ in 0..800{if cx.update(|cx|!app.read(cx).backup_sync.busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    let path=handle.update(cx,|_,window,cx|{
                        assert!(!app.read(cx).backup_sync.busy && !app.read(cx).backup_sync.failed,"{}",app.read(cx).backup_sync.message);
                        let path=app.read(cx).backup_sync.last_path.clone();let loaded=crate::backup_bundle::read(std::path::Path::new(&path)).unwrap();assert!(loaded.values.contains_key("preferences"));
                        // A 含偏好，B 不含；回环服务拒绝错误凭据，不能让预览回退到 A。
                        app.update(cx,|ui,cx|{
                            ui.backup_sync.local.update(cx,|s,cx|s.set_value("",window,cx));
                            ui.backup_sync.draft.preferences=false;
                            ui.save_backup_options(cx);
                            ui.webdav.password.update(cx,|s,cx|s.set_value("invalid-password",window,cx));
                            ui.save_webdav(cx);
                        });
                        let b=target("upload",&app,window,cx);click(b.center(),window,cx);
                        assert!(app.read(cx).backup_sync.busy);
                        path
                    })?;
                    for _ in 0..800{if cx.update(|cx|!app.read(cx).backup_sync.busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    let expected=handle.update(cx,|_,window,cx|{
                        let state=&app.read(cx).backup_sync;
                        assert!(!state.busy && state.failed,"{}",state.message);
                        assert_ne!(state.last_path,path);
                        assert!(state.message.contains("上传失败") && state.message.contains("认证失败") && state.message.contains(&state.last_path),"{}",state.message);
                        let package=crate::backup_bundle::read(std::path::Path::new(&state.last_path)).unwrap();
                        assert!(!package.values.contains_key("preferences"));
                        assert!(state.local.read(cx).value().as_str().is_empty());
                        let b=target("preview",&app,window,cx);click(b.center(),window,cx);
                        assert!(app.read(cx).backup_sync.busy);
                        package.values
                    })?;
                    for _ in 0..800{if cx.update(|cx|!app.read(cx).backup_sync.busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    handle.update(cx,|_,window,cx|{
                        let state=&app.read(cx).backup_sync;
                        assert!(!state.busy && !state.failed,"{}",state.message);
                        assert!(matches!(&state.prepared,Some(Plan::Bundle(pkg)) if pkg.values==expected),"空路径必须预览 B");
                        let b=target("cancel",&app,window,cx);click(b.center(),window,cx);
                        app.update(cx,|ui,cx|{
                            ui.webdav.password.update(cx,|s,cx|s.set_value(config.password.clone(),window,cx));
                            ui.save_webdav(cx);
                            ui.backup_sync.draft.preferences=true;
                            ui.save_backup_options(cx);
                        });
                        app.update(cx,|ui,cx|ui.backup_sync.local.update(cx,|s,cx|s.set_value(format!("{path}x"),window,cx)));
                        let b=target("local",&app,window,cx);click(b.center(),window,cx);assert!(app.read(cx).backup_sync.local.read(cx).presentation().focus_handle().is_focused(window));
                        for key in ["end","backspace"]{window.dispatch_event(PlatformInput::KeyDown(KeyDownEvent{keystroke:Keystroke::parse(key).unwrap(),is_held:false,prefer_character_input:false}),cx);draw(window,cx);}
                        assert_eq!(app.read(cx).backup_sync.local.read(cx).value().as_str(),path);
                        let b=target("preview",&app,window,cx);click(b.center(),window,cx);
                    })?;
                    for _ in 0..800{if cx.update(|cx|!app.read(cx).backup_sync.busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    handle.update(cx,|_,window,cx|{
                        assert!(matches!(app.read(cx).backup_sync.prepared,Some(Plan::Bundle(_))));
                        let b=target("apply",&app,window,cx);click(b.center(),window,cx);assert!(app.read(cx).restore_busy);
                        app.update(cx,|ui,cx|ui.advance_backup_sync(window,cx));
                    })?;
                    for _ in 0..1000{if cx.update(|cx|!app.read(cx).restore_busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    handle.update(cx,|_,window,cx|{
                        assert!(!app.read(cx).restore_busy && !app.read(cx).backup_sync.failed,"{}",app.read(cx).backup_sync.message);
                        assert!(app.read(cx).runner.is_none());
                        let b=target("prepare",&app,window,cx);click(b.center(),window,cx);assert!(app.read(cx).backup_sync.busy);
                    })?;
                    for _ in 0..1000{if cx.update(|cx|!app.read(cx).backup_sync.busy){break;}cx.background_executor().timer(Duration::from_millis(20)).await;}
                    handle.update(cx,|_,window,cx|{
                        assert!(matches!(app.read(cx).backup_sync.prepared,Some(Plan::Sync(_))),"{}",app.read(cx).backup_sync.message);
                        let b=target("cancel",&app,window,cx);click(b.center(),window,cx);assert!(app.read(cx).backup_sync.prepared.is_none());
                        let scroll=app.read(cx).account_scroll.clone();scroll.set_offset(point(px(0.),px(0.)));draw(window,cx);window.dispatch_event(PlatformInput::Scroll(ScrollEvent{position:scroll.bounds().center(),delta:ScrollDelta::Pixels(point(px(0.),px(-180.))),..Default::default()}),cx);draw(window,cx);assert!(scroll.offset().y<px(0.));
                        app.update(cx,|ui,cx|{ui.json_dirty=true;ui.confirm_exit(window,cx);});assert!(window.has_active_dialog(cx),"存在草稿时关闭必须进入确认");window.close_dialog(cx);app.update(cx,|ui,_|ui.json_dirty=false);
                    })?;
                    count.set(count.get()+1);eprintln!("backup-sync {mode} 960x640 font18: 真实选项/保存/包/键盘预览/暂停合并/远端计划/取消/滚动/关闭通过");
                }
                Ok(())
            }.await;
            if let Err(error)=check{*report.borrow_mut()=Some(format!("{error:#}"));}finish.set(true);if let Some(handle)=opened{let _=handle.update(cx,|_,w,_|w.remove_window());}cx.update(|cx|cx.quit());
        }).detach();
    });
    super::super::render_tests::WEBDAV_MINIMUM_VIEWPORT.set(false);
    if let Some(value) = previous {
        std::env::set_var("LOCALAPPDATA", value);
    } else {
        std::env::remove_var("LOCALAPPDATA");
    }
    assert!(finished.get(), "异步验证未返回，事件循环提前退出");
    let error = result.borrow_mut().take();
    assert!(error.is_none(), "{}", error.unwrap_or_default());
    assert_eq!(completed.get(), 2, "浅深主题都必须完成");
}
