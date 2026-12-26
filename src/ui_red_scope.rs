//! 红包范围使用独立草稿，不开启自动参与，也不提交其他设置草稿。
use super::*;
use crate::red_scope::{Mode, Scope};
use std::cell::Cell;

const MODES: [(Mode, &str); 6] = [
    (Mode::All, "全部监控房间"),
    (Mode::HasMedal, "仅持有勋章"),
    (Mode::LitMedal, "仅已点亮勋章"),
    (Mode::SavedMedal, "仅勋章墙已保存名单"),
    (Mode::Rooms, "仅指定房间"),
    (Mode::Groups, "仅指定分组"),
];

fn rooms(value: &str) -> Result<Vec<u64>> {
    value
        .split([',', '，', '、', ' '])
        .filter(|s| !s.trim().is_empty())
        .map(|s| {
            s.trim()
                .parse::<u64>()
                .map_err(|_| anyhow::anyhow!("房间号请使用数字，以逗号分隔"))
        })
        .collect()
}

fn groups(value: &str) -> Result<Vec<String>> {
    if value.trim().starts_with('[') {
        return serde_json::from_str(value).map_err(|_| anyhow::anyhow!("请检查分组名称数组格式"));
    }
    Ok(value
        .split([',', '，', '、'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

fn names(values: &[String]) -> String {
    if values
        .iter()
        .any(|s| s.contains([',', '，', '、']) || s.starts_with('['))
    {
        serde_json::to_string(values).expect("分组名可序列化")
    } else {
        values.join(", ")
    }
}

impl LotteryApp {
    pub(super) fn open_red_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.weak_entity();
        let initial = self.config.red_scope.clone();
        let mode = Rc::new(Cell::new(initial.mode));
        let numbers = |ids: &[u64]| {
            ids.iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let fields = [
            numbers(&initial.rooms),
            names(&initial.groups),
            numbers(&initial.excluded_rooms),
            names(&initial.excluded_groups),
        ]
        .map(|s| cx.new(|cx| InputState::new(window, cx).default_value(s)));
        let error = Rc::new(RefCell::new(String::new()));
        let scroll = ScrollHandle::new();
        window.open_dialog(cx,move|dialog,window,cx|{
            let p=Palette::new(cx);
            let current=mode.get();
            let selected=mode.clone();
            let menu=Button::new("red-mode").label(MODES.iter().find(|(m,_)| *m==current).unwrap().1)
                .dropdown_caret(true).dropdown_menu(move|mut menu,_,_|{
                    for (choice,name) in MODES {
                        let selected=selected.clone();
                        menu=menu.item(PopupMenuItem::new(name).on_click(move|_,w,_|{selected.set(choice);w.refresh();}));
                    }
                    menu
                });
            let mut body=col().gap_2().child(menu)
                .child(text("只限制红包自动参与及其关注，不开启开关、不影响手动参与和天选。排除优先，仍需平台资格核验。").text_sm());
            if matches!(current,Mode::HasMedal|Mode::LitMedal|Mode::SavedMedal) {
                body=body.child(text("依赖当前账号北京时间当日在线勋章墙；请先刷新勋章墙。未确认时跳过，临时勾选不计入名单。").text_sm());
            }
            for (index,label) in ["指定房间号","指定分组","排除房间号","排除分组"].into_iter().enumerate() {
                if (index==0 && current!=Mode::Rooms)||(index==1 && current!=Mode::Groups) {continue;}
                body=body.child(text(label).text_sm()).child(Input::new(&fields[index]).aria_label(label).cleanable(true));
            }
            body=body.child(text("多项用逗号分隔。房号可填配置号或规范号；分组按本机配置号匹配。含逗号的组名请用 JSON 字符串数组。").text_sm());
            let fields=fields.clone();let mode=mode.clone();let owner=owner.clone();let initial=initial.clone();
            let error=error.clone();let message=error.borrow().clone();
            let save=Button::new("red-scope-save").primary().label("保存范围").on_click(move|_,w,cx|{
                let _=owner.update(cx,|ui,cx|{
                    let result=(||->Result<()>{
                        ensure!(!ui.json_dirty,"请先应用或重置高级 JSON");
                        ensure!(ui.config.red_scope==initial,"范围已变化，请重新打开");
                        let mut scope=Scope{mode:mode.get(),rooms:rooms(&fields[0].read(cx).value())?,
                            groups:groups(&fields[1].read(cx).value())?,excluded_rooms:rooms(&fields[2].read(cx).value())?,
                            excluded_groups:groups(&fields[3].read(cx).value())?};
                        scope.validate()?;
                        ensure!(scope.mode!=Mode::Rooms||!scope.rooms.is_empty(),"请填写指定房间号");
                        ensure!(scope.mode!=Mode::Groups||!scope.groups.is_empty(),"请填写指定分组");
                        let mut next=ui.config.clone();next.red_scope=scope;
                        ui.persist(next,w,cx)?;ui.sync_json(w,cx);Ok(())
                    })();
                    if let Err(e)=result {*error.borrow_mut()=format!("{e:#}");w.refresh();return;}
                    w.close_dialog(cx);ui.report(Ok(()),"已保存红包自动参与范围，自动参与开关未改变",cx);
                });
            });
            dialog.title("红包自动参与范围").width((window.viewport_size().width*0.9).min(px(500.)))
                .child(dialog_scroll_area("red-scope-scroll",&scroll,window.viewport_size().height*0.58,body))
                .when(!message.is_empty(),|d|d.child(text(message).text_sm().text_color(p.danger)))
                .footer(row().justify_end().child(Button::new("red-scope-cancel").label("取消").on_click(|_,w,cx|w.close_dialog(cx))).child(save))
        });
    }
}
