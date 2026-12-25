//! 内存构造的界面预览样例，仅读取当前时间，不载入真实账号、配置和历史。
//!
//! 样例覆盖参与、待确认、中奖、超期、跳过等状态，便于离线检查分组、滚动和页面样式。

use crate::{
    ledger::Record,
    model::{now, Config, RoomSnapshot, Shared, View},
};
use std::sync::{Arc, Mutex};

/// 相对当前时间构造记录，使用饱和运算避免时钟接近零或上限时溢出。
pub(super) fn sample() -> (crate::model::Config, crate::model::Shared, Option<String>) {
    // 一次捕获当前时刻，所有样例共享同一时间基准，避免构造过程中秒数变化造成分组边界不一致。
    let time = now();
    let rooms = [
        (10001, "示例 · 星河放映厅", true, true),
        (10002, "示例 · 午后音乐台", true, true),
        (10003, "示例 · 游戏研究所", true, true),
        (10004, "示例 · 深夜电台", true, true),
        (10005, "示例 · 猫咪观察室", true, true),
        (10006, "示例 · 手作小铺", true, true),
        (10007, "示例 · 周末杂谈", true, false),
        (10008, "示例 · 云端旅行", true, false),
        (10009, "示例 · 像素画室", false, false),
        (10010, "示例 · 读书时间", false, false),
        (10011, "示例 · 美食厨房", false, false),
        (10012, "示例 · 科学角落", false, false),
    ];
    // 显式关闭示例中的自动参与、关注和通知；调用方仍需用 preview 标记隔离保存与网络入口。
    // 此构造器只提供内存数据，单靠这份 Config 并不承担整个应用的预览隔离职责。
    let config = Config {
        rooms: rooms.iter().map(|(id, ..)| *id).collect(),
        auto_anchor: false,
        auto_red: false,
        auto_follow: false,
        notifications_enabled: false,
        notification_sound: false,
        ..Config::default()
    };
    // 状态与开奖时间刻意交叉：已参与/待确认既有未来开奖也有过期样例，结果未知与未中奖分开表达。
    // 这些字段直接沿用真实 Record 模型，页面应经过正常展示逻辑，而不是单独渲染一套示例组件。
    let mut records = vec![
        Record {
            uid: 123456,
            room: 10001,
            kind: "anchor".into(),
            id: 900001,
            info: Default::default(),
            title: "示例奖品 · 星河主题抱枕".into(),
            status: "joined".into(),
            detail: "样例：接口已接受参与；仅展示倒计时，未发送实际请求".into(),
            end: time.saturating_add(600),
            updated: time,
        },
        Record {
            uid: 123456,
            room: 10002,
            kind: "red".into(),
            id: 900002,
            info: Default::default(),
            title: "示例红包 · 午后音乐福利".into(),
            status: "joined".into(),
            detail: "样例：服务端确认已参与，等待开奖；无真实参与行为".into(),
            end: time.saturating_add(720),
            updated: time.saturating_sub(15),
        },
        Record {
            uid: 123456,
            room: 10003,
            kind: "anchor".into(),
            id: 900003,
            info: Default::default(),
            title: "示例奖品 · 游戏主题鼠标垫".into(),
            status: "uncertain".into(),
            detail: "样例：请求可能已发送，等待确认；此状态仅为展示，不会自动重提".into(),
            end: time.saturating_add(900),
            updated: time.saturating_sub(30),
        },
        Record {
            uid: 123456,
            room: 10004,
            kind: "red".into(),
            id: 900004,
            info: Default::default(),
            title: "示例红包 · 深夜电台礼物".into(),
            status: "joined".into(),
            detail: "样例：已参与红包，等待结果；不会访问账号或网络".into(),
            end: time.saturating_add(1200),
            updated: time.saturating_sub(45),
        },
        Record {
            uid: 123456,
            room: 10005,
            kind: "anchor".into(),
            id: 900005,
            info: Default::default(),
            title: "示例奖品 · 猫咪马克杯".into(),
            status: "win".into(),
            detail: "样例中奖记录：用于展示中奖样式，不代表任何真实奖品或到账".into(),
            end: time.saturating_sub(600),
            updated: time.saturating_sub(60),
        },
        Record {
            uid: 123456,
            room: 10006,
            kind: "red".into(),
            id: 900006,
            info: Default::default(),
            title: "示例红包 · 手作小铺福利".into(),
            status: "result_unknown".into(),
            detail: "样例：超过结果恢复期限仍无中奖证据；结果未知不等同于未中奖".into(),
            end: time.saturating_sub(90000),
            updated: time.saturating_sub(75),
        },
        Record {
            uid: 123456,
            room: 10007,
            kind: "anchor".into(),
            id: 900007,
            info: Default::default(),
            title: "示例奖品 · 周末纪念贴纸".into(),
            status: "joined".into(),
            detail: "样例：已过开奖时间，保留已参与状态并等待补查；未推断中奖结果".into(),
            end: time.saturating_sub(90),
            updated: time.saturating_sub(90),
        },
        Record {
            uid: 123456,
            room: 10008,
            kind: "red".into(),
            id: 900008,
            info: Default::default(),
            title: "示例红包 · 云端旅行福利".into(),
            status: "uncertain".into(),
            detail: "样例：参与待确认且开奖已过，等待补查；不会实际执行查询".into(),
            end: time.saturating_sub(240),
            updated: time.saturating_sub(105),
        },
        Record {
            uid: 123456,
            room: 10009,
            kind: "anchor".into(),
            id: 900009,
            info: Default::default(),
            title: "示例奖品 · 像素画明信片".into(),
            status: "skipped".into(),
            detail: crate::ledger::MONITOR_ONLY.into(),
            end: time.saturating_add(600),
            updated: time.saturating_sub(120),
        },
        Record {
            uid: 123456,
            room: 10010,
            kind: "red".into(),
            id: 900010,
            info: Default::default(),
            title: "示例红包 · 读书时间福利".into(),
            status: "skipped".into(),
            detail: "样例：红包需要付费，已跳过；仅演示过滤原因，未发送参与请求".into(),
            end: time.saturating_add(1200),
            updated: time.saturating_sub(135),
        },
        Record {
            uid: 123456,
            room: 10011,
            kind: "anchor".into(),
            id: 900011,
            info: Default::default(),
            title: "示例奖品 · 厨房主题围裙".into(),
            status: "ended".into(),
            detail: "样例：发现时抽奖已结束，未参与；此记录不表示未中奖".into(),
            end: time.saturating_sub(1800),
            updated: time.saturating_sub(150),
        },
        Record {
            uid: 123456,
            room: 10012,
            kind: "anchor".into(),
            id: 900012,
            info: Default::default(),
            title: "示例奖品 · 科学主题笔记本".into(),
            status: "found".into(),
            detail: "样例：已发现抽奖，未确认参与；自动参与和自动关注均关闭".into(),
            end: time.saturating_add(600),
            updated: time.saturating_sub(165),
        },
    ];
    // 样例记录与房间按位置一一对应。增删或重排时要同步两组数据，以免奖品详情显示另一位主播。
    for (record, (_, name, ..)) in records.iter_mut().zip(rooms.iter()) {
        // 留一条未保存附加信息的旧记录，便于检查兼容展示。
        if record.id == 900006 {
            continue;
        }
        let sample = if record.kind == "red" {
            serde_json::json!({
                "sender_name": "星光寄件人",
                "awards": [{"gift_name":"棒棒糖", "num":5}, {"gift_name":"人气票", "num":5}, {"gift_name":"小花花", "num":5}],
                "total_price": 2000,
                "require_text": if record.status == "skipped" { "需要付费参与" } else { "需要关注主播" }
            })
        } else {
            serde_json::json!({"award_num": 3, "require_text": "需要关注主播"})
        };
        record.info = crate::lottery_info::LotteryInfo::capture(
            &record.kind,
            name.trim_start_matches("示例 · "),
            &sample,
        );
    }
    // source 和 id 在样例中相同；真实数据允许短号与实际房间号不同，业务操作不能依赖样例的相等关系。
    let mut view = View {
        records,
        running: false,
        account: "示例账号".into(),
        rooms: rooms
            .iter()
            .map(|(id, name, live, connected)| RoomSnapshot {
                source: *id,
                id: *id,
                anchor: 0,
                name: name.trim_start_matches("示例 · ").into(),
                title: format!("{name} · 欢迎来到直播间，一起分享今天的精彩时光"),
                // 离线样例包含服务端时间及缺失时间的已开播房间。
                live_time: (*live && *id != 10002).then(|| "2026-12-17 00:38:41".into()),
                live: Some(if *live { 1 } else { 0 }),
                connected: *connected,
            })
            .collect(),
        revision: 1,
        ..View::default()
    };
    // 先设置日志策略，再通过正常事件入口填充消息，便于同时检查日志分类和虚拟滚动。
    view.configure_logs(Arc::new(config.clone()));
    let messages = [
        "已准备 12 个示例直播间；所有状态均为模拟快照",
        "已载入示例账号，未读取真实账号或凭据",
        "自动参与天选、自动参与红包、自动关注均已关闭",
        "主播 星河放映厅 · 示例连接已建立；此处没有实际网络连接",
        "主播 午后音乐台 · 示例连接已建立；仅展示监听中状态",
        "发现示例天选：星河主题抱枕，约 10 分钟后开奖",
        "发现示例红包：午后音乐福利，等待开奖",
        "示例抽奖 900003 参与待确认；不会自动重复提交",
        "示例中奖：猫咪马克杯；不代表实际中奖或到账",
        "示例结果未知：保留原始状态，不推断未中奖",
        "示例抽奖 900007 开奖后等待补查；不会执行实际查询",
        "示例抽奖 900008 参与待确认且已过开奖时间",
        "示例跳过：仅监控，自动参与未开启",
        "示例跳过：红包需要付费，未发送参与请求",
        "主播 像素画室 · 未开播/待确认；展示轮询中状态",
        "示例监控处于停止状态；设置修改仅保留在当前预览",
        "可在待参与页筛选未参与和已跳过的活动",
        "示例记录保留奖品、原始状态、说明和时间字段",
        "示例日志支持独立滚动，可查看较早的完整消息",
        "示例预览已就绪；所有数据仅在内存中构造",
    ];
    // 循环填充日志以便检查滚动。事件类型按样例在数组中的位置指定，调整文案顺序时需同步下方索引。
    for index in 0..40 {
        use crate::logging::LogEvent;
        let event = match index % messages.len() {
            8 => LogEvent::Win,
            12 | 13 => LogEvent::Skipped,
            _ => LogEvent::Monitor,
        };
        view.event(
            event,
            format!(
                "[示例日志 {:02}/40] {}",
                index + 1,
                messages[index % messages.len()]
            ),
        );
    }
    // 返回与正式窗口相同的共享容器，但没有数据库连接、账号凭据或后台监控句柄。
    let shared: Shared = Arc::new(Mutex::new(view));
    (config, shared, None)
}
