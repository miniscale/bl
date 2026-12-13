//! 设置元数据及严格的设置读写接口。
//!
//! 元数据同时用于界面控件、帮助说明和输入校验；保存文件及发布给监控线程由调用方完成。
use crate::model::Config;
use anyhow::{ensure,Result};

/// 控件类型及输入边界；选项中的稳定值用于配置，中文标签用于显示。
#[derive(Clone,Copy,Debug)]
pub enum SettingKind { Bool, Number { min:u64,max:u64 }, Text { max_chars:usize }, Choice { options: &'static [(&'static str, &'static str)] } }
/// 单项设置定义。key 必须与 Config 字段一致，默认值须与 Config::default 保持同步。
#[derive(Clone,Copy,Debug)]
pub struct SettingDef {
    pub key:&'static str,
    pub label:&'static str,
    pub group:&'static str,
    pub kind:SettingKind,
    pub default:&'static str,
    pub help:&'static str,
    pub section:Option<&'static str>,
}
macro_rules! setting {
    ($key:literal,$label:literal,$group:literal,$kind:expr,$default:literal,$help:literal)=>{SettingDef{key:$key,label:$label,group:$group,kind:$kind,default:$default,help:$help,section:None}};
}
pub const LOG_SECTIONS: &[&str] = &["常规事件", "网络诊断", "保留与显示"];
pub const LOG_LEVELS: &[(&str,&str)] = &[("all","全部"),("normal","常规以上"),("important","仅重要")];
macro_rules! log_setting {
    ($section:literal,$key:literal,$label:literal,$kind:expr,$default:literal,$help:literal)=>{
        SettingDef{section:Some($section),..setting!($key,$label,"日志",$kind,$default,$help)}
    };
}
pub const GROUPS:&[&str]=&["自动参与","筛选","资格过滤","监控频率","开奖补查","系统通知","日志","界面"];
pub const THEME_OPTIONS:&[(&str,&str)]=&[("system","跟随系统"),("light","浅色"),("dark","深色")];
pub const ACCENT_OPTIONS:&[(&str,&str)]=&[("violet","紫色"),("blue","蓝色"),("teal","青色"),("rose","玫瑰"),("orange","橙色")];

/// 自定义色只保存不透明的 #RRGGBB，预设仍使用原来的名称。
pub fn custom_accent(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

pub fn validate_accent(value: &str) -> Result<()> {
    ensure!(ACCENT_OPTIONS.iter().any(|&(name, _)| name == value) || custom_accent(value).is_some(),
        "主题颜色请选择预设或使用 #RRGGBB 格式，例如 #007ACC");
    Ok(())
}

/// 返回元数据中的原始下标，供分组界面继续访问对应的编辑器状态。
pub fn group_indices(group:&str)->Vec<usize>{SETTINGS.iter().enumerate().filter(|(_,d)|d.group==group).map(|(i,_)|i).collect()}

/// 用未保存的开关值解释依赖，不清除用户为别的级别保留的选择。
pub fn log_inactive_reason(def: &SettingDef, level: &str, enabled: impl Fn(&str) -> bool) -> Option<&'static str> {
    match def.section? {
        "常规事件" if def.key != "log_running" && !enabled("log_running") => Some("请先开启常规运行日志"),
        "常规事件" if level == "important" && !matches!(def.key, "log_running" | "log_join") => Some("“仅重要”已隐藏此类事件"),
        "网络诊断" if level != "all" => Some("将详细程度切换为“全部”后可用"),
        "网络诊断" => match def.key {
            "log_request_start" | "log_request_end" if !enabled("log_requests") => Some("请先开启网络请求日志"),
            "log_response_summary" if !enabled("log_responses") => Some("请先开启网络响应日志"),
            "log_network_poll" | "log_network_result" | "log_network_write"
                if !enabled("log_requests") && !enabled("log_queue") && !enabled("log_responses") => Some("请先开启请求、排队或响应日志"),
            _ => None,
        },
        "保留与显示" if def.key == "log_detail_limit" && !enabled("log_detail_limit_enabled") => Some("请先开启单条正文长度限制"),
        _ => None,
    }
}

pub const SETTINGS:&[SettingDef]=&[
    setting!("notifications_enabled","启用系统通知","系统通知",SettingKind::Bool,"true","关闭后仍保留运行日志和结果。点击开播或新抽奖提醒可打开直播间，点击参与或中奖提醒可查看抽奖详情。"),
    setting!("notification_duration","通知显示时长","系统通知",SettingKind::Choice{options:&[("system","系统默认"),("short","短"),("long","长")]},"system","调整 Windows 通知横幅的停留时间。实际秒数受系统辅助功能设置影响，兼容托盘通知始终使用系统默认时长。"),
    setting!("notify_win","本人中奖提醒","系统通知",SettingKind::Bool,"true","取得本人中奖证据并保存记录后提醒。同一条记录只在首次确认为中奖时提醒，不将未知结果当作中奖；实际到账请核对官方记录。"),
    setting!("notify_live","开播提醒","系统通知",SettingKind::Bool,"true","在工作台为房间开启提醒后，监控期间从未开播或轮播切换到直播时提醒。首次读取状态不提醒。"),
    setting!("notify_joined","参与成功提醒","系统通知",SettingKind::Bool,"false","本次参与请求被接口接受并保存后提醒。"),
    setting!("notify_failed","参与异常提醒","系统通知",SettingKind::Bool,"false","参与请求明确被拒绝或发送后结果不确定时提醒。"),
    setting!("notify_discovery","发现新抽奖提醒","系统通知",SettingKind::Bool,"false","首次发现天选或红包时提醒，与发现日志开关独立，不表示已参与或已中奖。活动较多时建议关闭；待发提醒有数量上限，中奖和异常优先。"),
    setting!("discovery_kind","发现提醒类别","系统通知",SettingKind::Choice{options:&[("both","天选和红包"),("anchor","仅天选"),("red","仅红包")]},"both","仅影响发现新抽奖提醒，不影响活动监控和参与。"),
    setting!("notify_stopped","监控异常停止提醒","系统通知",SettingKind::Bool,"true","后台监控因登录验证或其他错误停止时提醒。手动暂停和正常退出不提醒；逐房间的临时网络错误仍查看日志。"),
    setting!("notification_sound","允许通知声音","系统通知",SettingKind::Bool,"true","关闭时向 Windows 请求静音通知。开启时声音仍由系统通知与音量设置决定，不改变日志或监控行为。"),
    setting!("notification_background_only","仅在后台时提醒","系统通知",SettingKind::Bool,"false","开启后，仅窗口隐藏或最小化时发送提醒；窗口正常显示时跳过，不在稍后补发。关闭时前后台都可提醒。"),
    setting!("auto_anchor","自动参与免费天选","自动参与",SettingKind::Bool,"false","开启：发现天选后，满足免费、资格和筛选条件才提交参与；关闭：仍检查、记录和显示天选，但不提交。例：只想观察活动就关闭。它只管天选，不管红包；付费或条件不明仍跳过。"),
    setting!("auto_red","自动参与免费红包","自动参与",SettingKind::Bool,"false","开启：发现红包后先补查详情，确认免费且条件允许才提交；关闭：仍发现、记录和显示红包，但不提交。例：先观察红包可保持关闭。它只管红包，不会放行付费或条件不明的红包。"),
    setting!("auto_follow","允许为抽奖自动关注","自动参与",SettingKind::Bool,"false","开启：抽奖要求关注、账号尚未关注且其他条件通过时，自动关注后再参与；关闭：不新增关注，已关注可继续，尚未关注才跳过。例：不想改变关注列表就关闭。“跳过需关注的抽奖”优先，开启两项仍会跳过。"),
    setting!("join_window_seconds","随机参与窗口（秒）","自动参与",SettingKind::Number{min:0,max:3600},"0","从发布时刻起计算。缺少发布时间时从首次发现计算。0 表示不等待。单场手动参与不等待，自动参与到期后将重新查询活动。"),
    setting!("urgent_join_seconds","临期提前核实（秒）","自动参与",SettingKind::Number{min:5,max:120},"30","剩余时间达到此值时结束随机等待。实际提交仍受网络排队、资格、剩余时间门槛影响。"),
    setting!("poll_seconds","天选与直播状态检查周期（秒）","监控频率",SettingKind::Number{min:10,max:600},"60","已开播房间的天选轮询和批量房间状态更新周期。弹幕活动事件可提前触发查询。"),
    setting!("idle_enabled","闲置直播间降频","监控频率",SettingKind::Bool,"false","长时间未发现红包且没有进行中活动时，暂停该房间的弹幕连接并降低轮询频率。再次查到活动时恢复。"),
    setting!("idle_after_seconds","进入闲置的等待时间（秒）","监控频率",SettingKind::Number{min:60,max:600},"600","从确认开播或最近一次发现红包起计算。仍有进行中的活动时保持正常监控。"),
    setting!("idle_poll_seconds","闲置房间复查周期（秒）","监控频率",SettingKind::Number{min:30,max:600},"240","闲置期间按此周期检查开播状态、天选和红包。过长时可能错过短时活动。"),
    setting!("red_poll_seconds","直播中红包检查周期（秒）","监控频率",SettingKind::Number{min:10,max:600},"60","独立设置红包检查周期。实际间隔还会受请求排队影响。"),
    setting!("offline_red","检查未开播和轮播房间的红包","监控频率",SettingKind::Bool,"false","开启后按未开播检查周期查询红包，仍遵循自动参与、免费与资格筛选设置。房间较多时会增加请求。"),
    setting!("offline_poll_seconds","未开播房间检查周期（秒）","监控频率",SettingKind::Number{min:30,max:3600},"240","控制未开播与轮播房间的状态复查及可选的红包查询。确认开播后立即安排抽奖查询与连接。"),
    setting!("request_gap_ms","HTTP请求最小间隔（毫秒）","监控频率",SettingKind::Number{min:1500,max:10000},"1500","控制所有房间共享的HTTP读写请求最小间隔。例：1500表示至少间隔1.5秒，5000表示至少5秒；网络、排队和冷却只会让请求更慢。它不是某房间的检查周期；保存后等待中的请求也采用新间隔。"),
    setting!("websocket_limit","实时弹幕连接上限（路）","监控频率",SettingKind::Number{min:0,max:16},"16","控制同时接收弹幕事件的房间数。例：0表示关闭实时连接、仍轮询；设为4只连接最多4个房间，其余仍轮询。确认开播后独立建连接，不等抽奖查询完成；调低断开超额连接，调高立即安排补建。"),
    setting!("log_level","日志详细程度","日志",SettingKind::Choice{options:LOG_LEVELS},"all","错误、未知条件、中奖和自动关注结果始终显示。只影响后续日志，参与记录和系统通知照常。"),
    log_setting!("常规事件","log_running","输出常规运行日志",SettingKind::Bool,"true","统一控制本组事件。关闭后保留各项选择，网络诊断独立设置。"),
    log_setting!("常规事件","log_monitor","监控与设置变更",SettingKind::Bool,"true","记录账号验证、启动、正常停止和设置应用。"),
    log_setting!("常规事件","log_discovery","显示发现抽奖日志",SettingKind::Bool,"true","首次发现天选或红包时显示房间号和奖品名称。"),
    log_setting!("常规事件","log_join","参与成功与恢复跟踪",SettingKind::Bool,"true","显示已接受参与和已参与活动的恢复提示。提交结果不确定时始终提醒。"),
    log_setting!("常规事件","log_skipped","显示跳过原因日志",SettingKind::Bool,"true","显示筛选、资格和策略跳过原因。同一抽奖不重复提示相同原因。"),
    log_setting!("常规事件","log_ended","抽奖结束",SettingKind::Bool,"false","发现活动已结束或无法确定结束时间时提示一次。"),
    log_setting!("常规事件","log_room_status","房间直播状态",SettingKind::Bool,"false","首次确认状态或切换开播、下播、轮播时记录，状态不变时不重复输出。"),
    log_setting!("常规事件","log_room_events","显示房间连接事件日志",SettingKind::Bool,"true","显示弹幕连接建立、断开和重连提示。连接错误始终显示。"),
    log_setting!("常规事件","log_medal","勋章墙任务进度",SettingKind::Bool,"true","显示刷新、逐个主播的任务结果和批次汇总。失败提示始终显示。"),
    log_setting!("网络诊断","log_requests","输出网络请求日志",SettingKind::Bool,"false","点击运行动态的「详情」查看请求方式、传入参数数量和同次请求已保留的各阶段。不记录参数值、凭据或提交内容。"),
    log_setting!("网络诊断","log_request_start","请求开始",SettingKind::Bool,"true","通过排队后显示请求方式和操作名称。"),
    log_setting!("网络诊断","log_request_end","请求响应状态",SettingKind::Bool,"true","收到响应头时显示 HTTP 状态码和耗时，连接失败时提示未收到响应。"),
    log_setting!("网络诊断","log_queue","排队等待",SettingKind::Bool,"false","显示等待至少 1 毫秒的请求及其放行或取消状态。独立于请求日志。"),
    log_setting!("网络诊断","log_responses","输出网络响应日志",SettingKind::Bool,"false","显示业务码、字节数和数据结构。独立于请求日志，不输出原始响应。"),
    log_setting!("网络诊断","log_response_summary","仅显示结构摘要",SettingKind::Bool,"true","只显示顶层类型和数量。关闭后额外统计房间、活动或名单等列表项数。"),
    log_setting!("网络诊断","log_network_poll","普通读取与轮询",SettingKind::Bool,"true","允许记录房间、抽奖、账号、勋章查询等读取操作的请求、排队和响应。"),
    log_setting!("网络诊断","log_network_result","开奖核对诊断",SettingKind::Bool,"true","允许记录天选和红包的后台补查。关闭不影响补查或中奖判定。"),
    log_setting!("网络诊断","log_network_write","写操作诊断",SettingKind::Bool,"true","允许记录参与、关注、点赞和弹幕等提交的请求、排队和响应。"),
    log_setting!("保留与显示","log_limit","工作台日志上限（条）",SettingKind::Number{min:crate::logging::MIN_LOG_LIMIT as u64,max:crate::logging::MAX_LOG_LIMIT as u64},"300","运行动态仅保存在内存中，退出程序后清空。条数和 8 MiB 文本容量以先达到的为准。调小并保存会立即裁剪，不影响数据库。"),
    log_setting!("保留与显示","db_log_retention_days","数据库日志保留天数",SettingKind::Number{min:0,max:crate::database::MAX_RETENTION_DAYS},"30","只清理 SQLite 中的参与状态日志和勋章任务摘要，0 表示永久保留。启动时及监控期间每小时清理一次。不会删除抽奖记录、中奖结果或勋章缓存。"),
    log_setting!("保留与显示","log_smart_retention","优先保留重要日志",SettingKind::Bool,"false","超限时先移除旧诊断，再移除普通事件，尽量保留错误、中奖、关注和参与成功。"),
    log_setting!("保留与显示","log_merge_repeats","合并连续相同诊断",SettingKind::Bool,"true","30 秒内连续相同的网络诊断合并显示次数，保留最近时间。普通事件和错误不合并。"),
    log_setting!("保留与显示","log_detail_limit_enabled","限制单条正文长度",SettingKind::Bool,"true","对之后写入的日志生效。关闭后仍受日志总容量限制。"),
    log_setting!("保留与显示","log_detail_limit","单条正文字符上限",SettingKind::Number{min:256,max:32768},"4000","启用长度限制时，超出部分以省略号标记。中文和表情按 Unicode 字符计数。"),
    log_setting!("保留与显示","log_auto_scroll","日志自动跟随",SettingKind::Bool,"true","在工作台列表底部时跟随最新一条，向上翻阅时保持位置。关闭后不自动滚动。"),
    setting!("result_check_enabled","后台补查开奖结果","开奖补查",SettingKind::Bool,"true","开启：对开奖后24小时内已参与或参与待确认的记录主动查询名单；超期停止补查并保留为结果未知。关闭：不发起新的补查，但保留历史并继续处理已发出的查询和弹幕中奖证据。例：想减少开奖请求可关闭；关闭不等于判定未中奖。"),
    setting!("result_backoff","逐步延长补查间隔","开奖补查",SettingKind::Bool,"true","开奖首分钟内前两次查询后分别等待 3 秒和 9 秒，后续逐步延长到 1 小时。关闭后使用固定周期。天选中奖历史最多每 5 分钟核对一次。"),
    setting!("result_check_seconds","固定补查周期（秒）","开奖补查",SettingKind::Number{min:10,max:3600},"30","仅在关闭逐步延长时生效。每条记录在开奖后 24 小时内按该间隔查询，受排队和全局限速影响。"),
    setting!("theme_mode","界面主题","界面",SettingKind::Choice{options:THEME_OPTIONS},"system","选择浅色、深色或跟随系统。保存后立即应用，下次启动继续使用。"),
    setting!("accent_color","主题颜色","界面",SettingKind::Choice{options:ACCENT_OPTIONS},"violet","点击自定义色块选色，或在弹窗输入 #RRGGBB 后按回车。保存后按浅色或深色背景调整明暗，忽略透明度。"),
    setting!("window_width","窗口宽度","界面",SettingKind::Number{min:960,max:2560},"1200","窗口内容区宽度，单位为逻辑像素。保存后调整当前窗口，下次启动使用该尺寸；超出屏幕时自动适配。"),
    setting!("window_height","窗口高度","界面",SettingKind::Number{min:640,max:1600},"820","窗口内容区高度，单位为逻辑像素。保存后调整当前窗口，下次启动使用该尺寸；超出屏幕时自动适配。"),
    setting!("start_maximized","启动时最大化","界面",SettingKind::Bool,"false","下次启动时直接最大化。宽高设置用于普通窗口，最大化时保存尺寸会先还原窗口。"),
    setting!("start_with_windows","开机时启动软件","界面",SettingKind::Bool,"false","登录当前 Windows 用户时自动启动本软件。保存设置后立即生效，可随时关闭。"),
    setting!("ui_font_size","界面字体大小","界面",SettingKind::Number{min:12,max:18},"14","基础字体大小，单位为逻辑像素。保存后同时调整文字与控件的显示比例。"),
    setting!("compact_layout","紧凑显示","界面",SettingKind::Bool,"true","收紧房间行、统计卡片、记录列表和记录卡片内部的留白。记录卡片之间的距离可单独调整。"),
    setting!("record_card_gap","记录卡片间距","界面",SettingKind::Number{min:0,max:24},"8","同时调整记录卡片之间的水平和垂直距离，单位为逻辑像素。设为 0 时卡片边框相接。仅影响记录页的卡片视图。"),
    setting!("ui_refresh_seconds","界面刷新周期（秒）","界面",SettingKind::Number{min:1,max:10},"1","控制房间状态和日志列表多久刷新一次。例：1秒显示及时，10秒减少界面刷新但可能延迟看到变化；只影响显示，不改变后台检查、参与、暂停或退出处理。"),
    setting!("history_display_limit","历史每页条数","界面",SettingKind::Number{min:20,max:1000},"300","控制「全部记录」和「已结束」的每页条数，同时限制「待参与」和「正在参与」的显示条数。调小不会删除数据库记录。"),
    setting!("history_retention_days","普通历史保留天数","界面",SettingKind::Number{min:0,max:crate::database::MAX_RETENTION_DAYS},"0","0 表示永久保留。启动时及监控期间每小时删除开奖和更新均超过期限的普通记录及其防重依据，包括已停止补查的结果未知记录。保留中奖、仍待补查和开奖时间未知的记录。缩短期限前建议备份数据库。"),
    setting!("close_to_tray","关闭窗口时隐藏到托盘","界面",SettingKind::Bool,"true","开启：点击窗口关闭按钮只隐藏窗口，后台监控继续；关闭：点击关闭按钮会停止监控并安全退出。例：希望关窗后继续挂机就开启。“退出程序”始终退出，“隐藏到托盘”按钮始终隐藏。"),
    setting!("min_remaining_seconds","参与所需最短剩余时间（秒）","筛选",SettingKind::Number{min:0,max:3600},"0","控制提交参与或关注请求前必须剩余的时间。例：设为60时，剩余59秒跳过、剩余60秒可以提交；0不增加门槛。它在关键词、资格等筛选通过后、发送前再次检查；已结束或结束未知仍跳过。"),
    setting!("include_keywords","仅参与这些关键词","筛选",SettingKind::Text{max_chars:500},"","填写逗号或换行分隔的词，标题命中任意一个才允许继续参与；留空或只有分隔符表示不限制。例：现金,手机表示命中任一词即可；红包可匹配“人气红包”、展示标题和奖池礼物名。英文区分大小写，排除关键词优先。"),
    setting!("exclude_keywords","奖品排除关键词","筛选",SettingKind::Text{max_chars:500},"","填写逗号或换行分隔的词，标题命中任意一个就跳过；留空表示不排除。例：优惠券,体验卡表示跳过命中任一词的活动。英文区分大小写，优先于仅参与关键词；红包也匹配展示标题和奖池礼物名。"),
    setting!("ignore_follow","跳过需关注的抽奖","资格过滤",SettingKind::Bool,"false","开启：只要天选或红包要求关注就整场跳过，即使账号已经关注；关闭：允许继续核实，是否新增关注再由自动关注开关决定。例：不想参加任何需关注的活动就开启。它优先于“允许为抽奖自动关注”。"),
    setting!("ignore_medal","跳过需粉丝勋章的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要粉丝勋章时跳过；关闭：不因这项要求直接跳过，仍由官方接口判定能否参与。例：不想尝试勋章门槛活动时开启；本版未完整核验本人勋章，不会替你取得勋章，也不影响红包。"),
    setting!("ignore_guard","跳过需大航海的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要大航海身份时跳过；关闭：不因这项要求直接跳过，由官方接口最终判定。例：不尝试舰长专属天选时开启；本版未完整核验本人身份，不会购买大航海，也不影响红包。"),
    setting!("ignore_level","跳过需主站等级的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要主站等级时跳过；关闭：不因这项要求直接跳过，由官方接口最终判定。例：不尝试等级门槛活动时开启；本版未完整核验本人等级，不会修改等级，也不影响红包。"),
    setting!("ignore_fans_club","跳过需粉丝团的红包","资格过滤",SettingKind::Bool,"false","开启：红包要求粉丝团资格时直接跳过，即使账号已经入团；关闭：继续检查免费条件和本人资格。例：不参加粉丝团红包时开启；它优先于其他参与设置，不会自动付费入团。"),
];

/// 以编辑器可读的文本读取设置；字符串去掉 JSON 引号，其他值保持 JSON 表示。
pub fn get(config:&Config,key:&str)->Result<String>{
    ensure!(SETTINGS.iter().any(|d|d.key==key),"未知设置：{key}");
    let value=serde_json::to_value(config)?;
    Ok(match &value[key]{serde_json::Value::String(s)=>s.clone(),v=>v.to_string()})
}
/// 供表单的即时提示与保存校验共用，不在输入过程中序列化整个配置。
pub fn parse_number(label: &str, input: &str, min: u64, max: u64) -> Result<u64> {
    let s = input.trim();
    ensure!(!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()), "{label}必须为整数");
    let n: u64 = s.parse().map_err(|_| anyhow::anyhow!("{label}数值过大"))?;
    ensure!((min..=max).contains(&n), "{label}范围{min}–{max}");
    Ok(n)
}

/// 先严格解析到副本并校验，全部成功后才替换配置，失败不会留下局部变更。
pub fn set(config:&mut Config,key:&str,input:&str)->Result<()> {
    let def=SETTINGS.iter().find(|d|d.key==key).ok_or_else(||anyhow::anyhow!("未知设置：{key}"))?;
    let value=match def.kind {
        SettingKind::Bool=>{ensure!(matches!(input,"true"|"false"),"{}必须为true或false",def.label);serde_json::Value::Bool(input=="true")},
        SettingKind::Number{min,max}=>parse_number(def.label,input,min,max)?.into(),
        SettingKind::Text{max_chars}=>{let text=input.replace("\r\n","\n").replace('\r',"\n");ensure!(text.chars().count()<=max_chars,"{}最多{max_chars}字（含分隔符）",def.label);text.into()},
        SettingKind::Choice{..} if key == "accent_color" => { validate_accent(input)?; input.into() },
        SettingKind::Choice{options}=>{ensure!(options.iter().any(|(value,_)|*value==input),"{}选项无效",def.label);input.into()},
    };
    // 用统一序列化路径映射字段，避免为每个设置重复维护手写赋值分支。
    let mut data=serde_json::to_value(&*config)?;data[key]=value;
    let mut next:Config=serde_json::from_value(data)?;next.validate()?;*config=next;Ok(())
}
/// 在 Config::validate 限制数值范围前，拒绝导入中显式给出的越界值和错误类型。
/// 缺失字段继续使用默认值；房间列表的兼容解析由 store::import 负责。
pub fn validate_import(input:&str)->Result<()> {
    let value:serde_json::Value=serde_json::from_str(input).map_err(|_|anyhow::anyhow!("配置文件 JSON 格式无效"))?;
    let root=value.get("config").unwrap_or(&value);
    let mut config=Config::default();
    for def in SETTINGS {
        if let Some(value)=root.get(def.key) {
            let input=match (def.kind,value) {
                (SettingKind::Bool,serde_json::Value::Bool(v))=>v.to_string(),
                (SettingKind::Number{..},serde_json::Value::Number(v)) if v.as_u64().is_some()=>v.to_string(),
                (SettingKind::Text{..},serde_json::Value::String(v))=>v.clone(),
                (SettingKind::Choice{..},serde_json::Value::String(v))=>v.clone(),
                _=>anyhow::bail!("{}的数据类型无效",def.label),
            };
            set(&mut config,def.key,&input)?;
        }
    }
    Ok(())
}
// 同时校验元数据覆盖、分组唯一性、默认值一致性与严格输入，防止界面和配置漂移。
#[cfg(test)]mod tests {
    use super::*;
    #[test]fn import_rejects_out_of_range_and_wrong_types(){
        assert!(validate_import(r#"{"rooms":[],"poll_seconds":9}"#).is_err());
        assert!(validate_import(r#"{"config":{"ignore_fans_club":"true"}}"#).is_err());
        assert!(validate_import(r#"{"include_keywords":5}"#).is_err());
        assert!(validate_import(r#"{"result_check_seconds":9}"#).is_err());
        assert!(validate_import(r#"{"result_check_enabled":0}"#).is_err());
        assert!(validate_import(r#"{"request_gap_ms":1499}"#).is_err());
        assert!(validate_import(r#"{"request_gap_ms":10001}"#).is_err());
        assert!(validate_import(r#"{"request_gap_ms":"1500"}"#).is_err());
        assert!(validate_import(r#"{"history_display_limit":19}"#).is_err());
        assert!(validate_import(r#"{"history_display_limit":1001}"#).is_err());
        assert!(validate_import(r#"{"close_to_tray":0}"#).is_err());
        assert!(validate_import(r#"{"config":{"request_gap_ms":10000,"history_display_limit":20,"close_to_tray":false}}"#).is_ok());
        assert!(validate_import(r#"{"ui_refresh_seconds":0}"#).is_err());
        assert!(validate_import(r#"{"ui_refresh_seconds":11}"#).is_err());
        assert!(validate_import(r#"{"ui_refresh_seconds":"1"}"#).is_err());
        assert!(validate_import(r#"{"log_auto_scroll":1}"#).is_err());
        assert!(validate_import(r#"{"config":{"log_auto_scroll":false,"ui_refresh_seconds":10}}"#).is_ok());
        assert!(validate_import(r#"{"result_check_seconds":3600,"result_check_enabled":false,"log_skipped":false}"#).is_ok());
        assert!(validate_import(r#"{"rooms":[],"include_keywords":"手机","ignore_fans_club":true}"#).is_ok());
    }
    #[test]fn categories_partition_every_setting_once(){
        let mut indices=Vec::new();
        for group in GROUPS {let rows=group_indices(group);assert!(!rows.is_empty());indices.extend(rows);}
        indices.sort_unstable();assert_eq!(indices,(0..SETTINGS.len()).collect::<Vec<_>>());
        assert!(group_indices("不存在的分类").is_empty());
    }
    #[test]fn notification_settings_are_strict_and_roundtrip(){
        let mut duration = crate::store::import(r#"{"rooms":[]}"#).unwrap();
        assert_eq!(duration.notification_duration, "system");
        for value in ["short", "long", "system"] {
            set(&mut duration, "notification_duration", value).unwrap();
            let encoded = serde_json::to_string(&duration).unwrap();
            assert_eq!(crate::store::import(&encoded).unwrap().notification_duration, value);
        }
        assert!(validate_import(r#"{"notification_duration":20}"#).is_err());
        assert!(validate_import(r#"{"notification_duration":"forever"}"#).is_err());
        let keys=["notifications_enabled","notify_win","notify_discovery","notify_stopped","notification_sound","notification_background_only"];
        let mut config=Config::default();
        for key in keys {assert!(validate_import(&format!(r#"{{"rooms":[],"{key}":1}}"#)).is_err());let value=if get(&config,key).unwrap()=="true"{"false"}else{"true"};set(&mut config,key,value).unwrap();}
        let encoded=serde_json::to_string(&config).unwrap();let imported=crate::store::import(&encoded).unwrap();
        for key in keys {assert_eq!(get(&imported,key).unwrap(),get(&config,key).unwrap());}
        let old:Config=serde_json::from_str(r#"{"rooms":[]}"#).unwrap();
        assert!(old.notifications_enabled&&old.notify_win&&old.notify_stopped&&old.notification_sound);
        assert!(!old.notify_discovery&&!old.notification_background_only);
    }
    #[test]fn metadata_covers_config_except_room_list(){
        let value=serde_json::to_value(Config::default()).unwrap();
        let mut fields=value.as_object().unwrap().keys().filter(|key|key.as_str()!="rooms").map(String::as_str).collect::<Vec<_>>();
        let mut keys=SETTINGS.iter().map(|def|def.key).collect::<Vec<_>>();
        fields.sort_unstable();keys.sort_unstable();assert_eq!(keys,fields);
    }
    #[test]
    fn record_card_gap_is_independent_of_legacy_padding() {
        let mut config = crate::store::import(r#"{"rooms":[],"record_card_padding":18}"#).unwrap();
        assert_eq!(config.record_card_gap, 8);
        for gap in [0, 24] {
            set(&mut config, "record_card_gap", &gap.to_string()).unwrap();
            let json = serde_json::to_string(&config).unwrap();
            assert!(!json.contains("record_card_padding"));
            assert_eq!(crate::store::import(&json).unwrap().record_card_gap, gap);
        }
        assert!(set(&mut config, "record_card_gap", "25").is_err());
        assert!(crate::store::import(r#"{"rooms":[],"record_card_gap":25}"#).is_err());
    }
    #[test]
    fn custom_accent_roundtrips_without_relaxing_other_choices() {
        let mut config = Config::default();
        for raw in ["#00aBcD", "#000000", "#FFFFFF"] {
            set(&mut config, "accent_color", raw).unwrap();
            let json = serde_json::json!({"config": &config}).to_string();
            assert_eq!(crate::store::import(&json).unwrap().accent_color, raw);
            assert!(set(&mut config, "theme_mode", raw).is_err());
        }
        for raw in ["#fff", "#ff0000ff", "#12345G", "#12345", "#+12345", "123456", "#中文", "custom", ""] {
            assert!(set(&mut config, "accent_color", raw).is_err());
            assert_eq!(config.accent_color, "#FFFFFF");
            let json = serde_json::json!({"rooms": [], "accent_color": raw}).to_string();
            assert!(crate::store::import(&json).is_err());
        }
        for &(preset, _) in ACCENT_OPTIONS {
            set(&mut config, "accent_color", preset).unwrap();
            assert_eq!(config.accent_color, preset);
        }
    }

    #[test]fn appearance_settings_preserve_defaults_and_strict_imports(){
        let old=crate::store::import(r#"{"rooms":[123]}"#).unwrap();
        assert_eq!((old.window_width,old.window_height,old.ui_font_size),(1200,820,14));
        assert_eq!((&*old.theme_mode,&*old.accent_color),("system","violet"));
        assert!(old.compact_layout);assert!(!old.start_maximized);
        let mut changed=old.clone();
        for (key,value) in [("window_width","1440"),("window_height","900"),("ui_font_size","18"),("theme_mode","dark"),("accent_color","teal"),("compact_layout","false"),("start_maximized","true")] {set(&mut changed,key,value).unwrap();}
        let imported=crate::store::import(&serde_json::to_string(&changed).unwrap()).unwrap();
        assert_eq!((imported.window_width,imported.window_height,imported.ui_font_size),(1440,900,18));
        assert_eq!((&*imported.theme_mode,&*imported.accent_color),("dark","teal"));
        assert!(!imported.compact_layout);assert!(imported.start_maximized);
        for invalid in [r#"{"window_width":959}"#,r#"{"window_height":1601}"#,r#"{"ui_font_size":19}"#,r#"{"theme_mode":"unknown"}"#,r##"{"accent_color":"#fff"}"##,r#"{"start_maximized":1}"#] {assert!(crate::store::import(invalid).is_err(),"{invalid}");}
    }
    #[test]fn metadata_defaults_and_strict_roundtrip(){
        let mut c=Config::default();
        for def in SETTINGS {assert_eq!(get(&c,def.key).unwrap(),def.default);set(&mut c,def.key,def.default).unwrap();assert!(!def.help.is_empty()&&!def.group.is_empty());}
        set(&mut c,"include_keywords","手机\r\n现金").unwrap();assert_eq!(c.include_keywords,"手机\n现金");
        set(&mut c,"ignore_fans_club","true").unwrap();assert!(c.ignore_fans_club);
        set(&mut c,"request_gap_ms","10000").unwrap();assert_eq!(c.request_gap_ms,10000);assert_eq!(get(&c,"request_gap_ms").unwrap(),"10000");
        set(&mut c,"history_display_limit","20").unwrap();assert_eq!(c.history_display_limit,20);assert_eq!(get(&c,"history_display_limit").unwrap(),"20");
        set(&mut c,"close_to_tray","false").unwrap();assert!(!c.close_to_tray);assert_eq!(get(&c,"close_to_tray").unwrap(),"false");
        assert!(set(&mut c,"request_gap_ms","1499").is_err());assert!(set(&mut c,"request_gap_ms","10001").is_err());assert_eq!(c.request_gap_ms,10000);
        assert!(set(&mut c,"history_display_limit","19").is_err());assert!(set(&mut c,"history_display_limit","1001").is_err());assert_eq!(c.history_display_limit,20);
        set(&mut c,"log_auto_scroll","false").unwrap();assert!(!c.log_auto_scroll);assert_eq!(get(&c,"log_auto_scroll").unwrap(),"false");
        set(&mut c,"ui_refresh_seconds","10").unwrap();assert_eq!(c.ui_refresh_seconds,10);assert_eq!(get(&c,"ui_refresh_seconds").unwrap(),"10");
        assert!(set(&mut c,"ui_refresh_seconds","0").is_err());assert!(set(&mut c,"ui_refresh_seconds","11").is_err());assert_eq!(c.ui_refresh_seconds,10);
        assert!(set(&mut c,"poll_seconds","9").is_err());assert_eq!(c.poll_seconds,60);
        assert!(set(&mut c,"auto_red","1").is_err());assert!(set(&mut c,"include_keywords",&"字".repeat(501)).is_err());assert!(set(&mut c,"rooms","[]").is_err());
    }
}
