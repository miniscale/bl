//! 设置元数据及严格的设置读写接口。
//!
//! 元数据同时用于界面控件、帮助说明和输入校验；保存文件及发布给监控线程由调用方完成。
use crate::model::{self, Config};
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
pub const ROOM_OPEN_OPTIONS: &[(&str, &str)] = crate::room_open::ROOM_OPEN_OPTIONS;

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
        "保留与显示" if def.key == "log_network_persist" && !enabled("log_persist") => Some("请先开启保存运行日志"),
        "保留与显示" if def.key == "log_response_persist" => {
            if !enabled("log_persist") || !enabled("log_network_persist") {
                Some("请先开启保存运行日志和保存网络诊断日志")
            } else if level != "all" || !enabled("log_responses") || enabled("log_response_summary") {
                Some("请选择“全部”，在「网络诊断」开启响应日志并关闭「仅显示结构摘要」")
            } else { None }
        }
        _ => None,
    }
}

// 表单值按此顺序读写。分组显示时须保留原下标，避免保存时把输入写到其他字段。
pub const SETTINGS:&[SettingDef]=&[
    setting!("notifications_enabled","启用系统通知","系统通知",SettingKind::Bool,"true","关闭后，已开启的各类提醒只在助手内显示。若不想收到某类提醒，请关闭对应的分类开关。"),
    setting!("notification_duration","通知显示时长","系统通知",SettingKind::Choice{options:&[("system","系统默认"),("short","短"),("long","长")]},"system","调整 Windows 通知横幅的停留时间。实际秒数受系统辅助功能设置影响，兼容托盘通知始终使用系统默认时长。"),
    setting!("notify_win","本人中奖提醒","系统通知",SettingKind::Bool,"true","取得本人中奖证据并保存记录后提醒。同一条记录只在首次确认为中奖时提醒，不将未知结果当作中奖；实际到账请核对官方记录。"),
    setting!("notify_live","开播提醒","系统通知",SettingKind::Bool,"true","在工作台为房间开启提醒后，监控期间从未开播或轮播切换到直播时提醒。首次读取状态不提醒。"),
    setting!("notify_joined","参与成功提醒","系统通知",SettingKind::Bool,"false","本次参与请求被接口接受并保存后提醒。"),
    setting!("notify_failed","参与异常提醒","系统通知",SettingKind::Bool,"false","参与请求明确被拒绝或发送后结果不确定时提醒。"),
    setting!("notify_discovery","发现新抽奖提醒","系统通知",SettingKind::Bool,"false","首次发现天选或红包时提醒，与发现日志开关独立，不表示已参与或已中奖。活动较多时建议关闭；待发提醒有数量上限，中奖和异常优先。"),
    setting!("discovery_kind","发现提醒类别","系统通知",SettingKind::Choice{options:&[("both","天选和红包"),("anchor","仅天选"),("red","仅红包")]},"both","仅影响发现新抽奖提醒，不影响活动监控和参与。"),
    setting!("notify_stopped","监控异常停止提醒","系统通知",SettingKind::Bool,"true","后台监控因登录验证或其他错误停止时提醒。手动暂停和正常退出不提醒；逐房间的临时网络错误仍查看日志。"),
    setting!("notification_sound","允许通知声音","系统通知",SettingKind::Bool,"true","关闭时向 Windows 请求静音通知。开启时声音仍由系统通知与音量设置决定，不改变日志或监控行为。"),
    setting!("notification_background_only","仅在后台时提醒","系统通知",SettingKind::Bool,"false","开启后，使用助手时在页面顶部提醒，切到其他应用、最小化或隐藏窗口时发送系统通知。关闭后，前后台均可发送系统通知。"),
    setting!("auto_anchor","自动参与免费天选","自动参与",SettingKind::Bool,"false","开启：发现天选后，满足免费、资格和筛选条件才提交参与；关闭：仍检查、记录和显示天选，但不提交。例：只想观察活动就关闭。它只管天选，不管红包；付费或条件不明仍跳过。"),
    setting!("auto_red","自动参与免费红包","自动参与",SettingKind::Bool,"false","开启：发现红包后先补查详情，确认免费且条件允许才提交；关闭：仍发现、记录和显示红包，但不提交。例：先观察红包可保持关闭。它只管红包，不会放行付费或条件不明的红包。"),
    setting!("auto_follow","允许为抽奖自动关注","自动参与",SettingKind::Bool,"false","开启：抽奖要求关注、账号尚未关注且其他条件通过时，自动关注后再参与；关闭：不新增关注，已关注可继续，尚未关注才跳过。例：不想改变关注列表就关闭。“跳过需关注的抽奖”优先，开启两项仍会跳过。"),
    setting!("auto_unfollow","抽奖结束后自动取关","自动参与",SettingKind::Bool,"false","仅取消开启后助手为抽奖新增的关注，保留原有关注。同一主播或发包人的相关抽奖全部结束后再取关，即使参与失败也会清理。暂停监控期间不执行，恢复监控后继续。"),
    setting!("join_window_seconds","随机参与窗口（秒）","自动参与",SettingKind::Number{min:0,max:u64::MAX},"0","从发布或首次发现起随机等待，0 表示立即核实。临近开奖时会提前核实，调大不会延长抽奖有效期。单场手动参与不等待。"),
    setting!("urgent_join_seconds","临期提前核实（秒）","自动参与",SettingKind::Number{min:5,max:u64::MAX},"30","剩余时间达到此值时结束随机等待。设得越大，核实越早。实际提交仍受排队、资格和剩余时间门槛影响。"),
    setting!("poll_seconds","天选与直播状态检查周期（秒）","监控频率",SettingKind::Number{min:10,max:u64::MAX},"60","控制直播中的天选轮询和房间状态更新。调大可减少请求，但可能延迟发现活动。弹幕事件可提前触发查询。"),
    setting!("idle_enabled","闲置直播间降频","监控频率",SettingKind::Bool,"false","长时间未发现红包且没有进行中活动时，暂停该房间的弹幕连接并降低轮询频率。再次查到活动时恢复。"),
    setting!("idle_after_seconds","进入闲置的等待时间（秒）","监控频率",SettingKind::Number{min:60,max:u64::MAX},"600","从确认开播或最近一次发现红包起计算。设得越小，越早释放闲置连接。仍有进行中的活动时保持正常监控。"),
    setting!("idle_poll_seconds","闲置房间复查周期（秒）","监控频率",SettingKind::Number{min:30,max:u64::MAX},"240","闲置时按此周期检查开播状态、天选和红包。建议长于正常检查周期以减少请求，过长可能错过短时活动。"),
    setting!("red_poll_seconds","常规红包检查周期（秒）","监控频率",SettingKind::Number{min:10,max:u64::MAX},"60","直播中按此周期查询红包。未开播或轮播时查到红包，取此周期与未开播周期中较短的一个。"),
    setting!("offline_red","检查未开播和轮播房间的红包","监控频率",SettingKind::Bool,"false","开启后，下播时立即查红包。有红包时加快检查并尝试连接弹幕，查不到时恢复未开播周期。房间较多时会增加请求。"),
    setting!("offline_poll_seconds","未开播房间检查周期（秒）","监控频率",SettingKind::Number{min:30,max:u64::MAX},"240","未开播和轮播时按此周期复查房间状态。开启红包检查后，无红包时也按此周期复查。间隔越长，越可能错过短时红包。"),
    setting!("request_gap_ms","监控 HTTP 请求最小间隔（毫秒）","监控频率",SettingKind::Number{min:model::MIN_REQUEST_GAP_MS,max:model::MAX_REQUEST_GAP_MS},"1500","控制红包、天选和房间状态等监控请求的间隔。保存后对排队中的请求生效，勋章墙单独设置。"),
    setting!("medal_request_gap_ms","勋章墙 HTTP 请求最小间隔（毫秒）","监控频率",SettingKind::Number{min:model::MIN_MEDAL_REQUEST_GAP_MS,max:model::MAX_REQUEST_GAP_MS},"1500","勋章查询、心跳、点赞和弹幕共用独立队列。保存后对排队中的请求生效。触发平台限流时，同一账号仍共用冷却。"),
    setting!("medal_like_gap_ms","批量点赞最小间隔（毫秒）","监控频率",SettingKind::Number{min:model::MIN_LIKE_GAP_MS,max:u64::MAX},"5000","从上一笔返回开始计时，查询进度耗时也计入。首笔不额外等待，仍遵守 HTTP 间隔。下批生效，跨北京时间零点会停止批次。"),
    setting!("websocket_limit","实时弹幕连接上限（路）","监控频率",SettingKind::Number{min:0,max:16},"16","每路连接需要缓冲、心跳和弹幕解压。调低可减少内存和耗电，0 表示仅轮询。超过上限的房间继续轮询，调高后安排补建。"),
    setting!("log_level","日志详细程度","日志",SettingKind::Choice{options:LOG_LEVELS},"all","错误、未知条件、中奖和自动关注结果始终显示。只影响后续日志，参与记录和系统通知照常。"),
    log_setting!("常规事件","log_running","输出常规运行日志",SettingKind::Bool,"true","统一控制本组事件。关闭后保留各项选择，网络诊断独立设置。"),
    log_setting!("常规事件","log_monitor","监控与设置变更",SettingKind::Bool,"true","记录账号验证、启动、正常停止和设置应用。"),
    log_setting!("常规事件","log_discovery","显示发现抽奖日志",SettingKind::Bool,"true","首次发现天选或红包时显示主播名和奖品名称。"),
    log_setting!("常规事件","log_join","参与成功与恢复跟踪",SettingKind::Bool,"true","显示已接受参与和已参与活动的恢复提示。提交结果不确定时始终提醒。"),
    log_setting!("常规事件","log_winners","记录开奖名单",SettingKind::Bool,"true","记录天选和红包返回的中奖昵称、UID 和奖品。保存日志后可按「开奖」查询和导出，分享前请检查个人信息。"),
    log_setting!("常规事件","log_skipped","显示跳过原因日志",SettingKind::Bool,"true","显示筛选、资格和策略跳过原因。同一抽奖不重复提示相同原因。"),
    log_setting!("常规事件","log_ended","抽奖结束",SettingKind::Bool,"false","发现活动已结束或无法确定结束时间时提示一次。"),
    log_setting!("常规事件","log_room_status","房间直播状态",SettingKind::Bool,"false","首次确认状态或切换开播、下播、轮播时记录，状态不变时不重复输出。"),
    log_setting!("常规事件","log_room_events","显示房间连接事件日志",SettingKind::Bool,"true","显示弹幕连接建立、断开和重连提示。连接错误始终显示。"),
    log_setting!("常规事件","log_medal","勋章墙任务进度",SettingKind::Bool,"true","显示刷新、逐个主播的任务结果和批次汇总。失败提示始终显示。"),
    log_setting!("网络诊断","log_requests","输出网络请求日志",SettingKind::Bool,"false","在运行动态的「详情」查看请求方式、参数数量及已保留的各阶段。请求模板是否隐藏字段和值由「隐藏请求详情字段和值」设置控制，不受响应正文脱敏设置影响。历史检索仍只索引白名单接口的房间号和抽奖编号。"),
    log_setting!("网络诊断","log_request_start","请求开始",SettingKind::Bool,"true","通过排队后显示请求方式和操作名称。"),
    log_setting!("网络诊断","log_request_end","请求响应状态",SettingKind::Bool,"true","收到响应头时显示 HTTP 状态码和耗时，连接失败时提示未收到响应。"),
    log_setting!("网络诊断","log_queue","排队等待",SettingKind::Bool,"false","显示等待至少 1 毫秒的请求及其放行或取消状态。独立于请求日志。"),
    log_setting!("网络诊断","log_responses","输出网络响应日志",SettingKind::Bool,"false","显示业务码、字节数和数据结构。可独立于请求日志开启。"),
    log_setting!("网络诊断","log_response_summary","仅显示结构摘要",SettingKind::Bool,"true","关闭后，可在运行动态的「详情」查看和复制后续响应 JSON；是否脱敏由「隐藏响应正文中的敏感内容」决定。若需重启后查看，请在「保留与显示」开启「保存响应正文」。"),
    log_setting!("网络诊断","log_response_redact","隐藏响应正文中的敏感内容",SettingKind::Bool,"true","仅影响后续采集的响应 JSON，不会改写已有日志，也不会解除请求模板的隐藏。关闭后，响应正文可能包含凭据或个人信息；若同时保存正文，也会写入本机未加密日志。仅建议本机短时排查，分享前请检查内容。"),
    log_setting!("网络诊断","log_request_redact","隐藏请求详情字段和值",SettingKind::Bool,"true","默认开启：请求模板中的字段名和值使用占位符。关闭后显示采集到的完整请求字段和值，包括 Cookie、CSRF、签名和敏感参数；请求模板会保存在本机未加密日志中，复制内容可能包含可重放凭据。仅建议本机短时排查，分享前请检查内容。只影响之后生成的请求模板，不改变历史日志。"),
    log_setting!("网络诊断","log_network_poll","普通读取与轮询",SettingKind::Bool,"true","允许记录房间、抽奖、账号、勋章查询等读取操作的请求、排队和响应。"),
    log_setting!("网络诊断","log_network_result","开奖核对诊断",SettingKind::Bool,"true","允许记录天选和红包的后台补查。关闭不影响补查或中奖判定。"),
    log_setting!("网络诊断","log_network_write","写操作诊断",SettingKind::Bool,"true","允许记录参与、关注、点赞和弹幕等提交的请求、排队和响应。"),
    log_setting!("保留与显示","log_limit","工作台日志上限（条）",SettingKind::Number{min:crate::logging::MIN_LOG_LIMIT as u64,max:crate::logging::MAX_LOG_LIMIT as u64},"500","条目索引占用内存，文本和响应正文合计另限 8 MiB。调小立即裁剪工作台缓存，不删除已保存的历史。"),
    log_setting!("保留与显示","log_persist","保存运行日志",SettingKind::Bool,"true","将后续运行日志保存到本地，供重启后查看。关闭后停止写入，不会清空已有历史。网络诊断需另外开启保存。"),
    log_setting!("保留与显示","log_restore","启动时恢复最近日志",SettingKind::Bool,"true","启动时将近期已保存的日志加载到工作台，即使已关闭保存运行日志也可恢复。关闭恢复后仍可查看日志历史。"),
    log_setting!("保留与显示","log_page_size","日志历史每页条数",SettingKind::Number{min:model::MIN_LOG_PAGE_SIZE as u64,max:model::MAX_LOG_PAGE_SIZE as u64},"200","每页条数越少，查询和显示占用的内存越少。可翻页查看全部匹配日志，不影响工作台缓存或已保存的日志。"),
    log_setting!("保留与显示","log_network_persist","保存网络诊断日志",SettingKind::Bool,"false","保存已开启的网络诊断日志。需要保留响应 JSON 时，请同时开启下方的「保存响应正文」。"),
    log_setting!("保留与显示","log_response_persist","保存响应正文",SettingKind::Bool,"false","将后续响应 JSON 按当前脱敏设置保存到本地历史，随网络日志清理，批量导出不含正文。日志库未加密，正文可能含昵称和 UID。"),
    log_setting!("保留与显示","log_auto_clean","按保留天数自动清理",SettingKind::Bool,"true","按分类清理过期的运行日志。关闭后仍执行空间上限，业务摘要的保留规则独立生效。"),
    log_setting!("保留与显示","log_regular_days","普通日志保留天数",SettingKind::Number{min:0,max:u64::MAX},"30","按天清理时，普通运行日志超过此天数后删除。0 表示不按时间清理，仍受空间上限限制。"),
    log_setting!("保留与显示","log_important_days","重要日志保留天数",SettingKind::Number{min:0,max:u64::MAX},"90","按天清理时，错误、中奖等重要日志超过此天数后删除。0 表示不按时间清理，仍受空间上限限制。"),
    log_setting!("保留与显示","log_network_days","网络诊断保留天数",SettingKind::Number{min:1,max:u64::MAX},"3","按天清理时，已保存的诊断日志和响应正文超过此天数后删除。正文可能占用较多磁盘，仍受日志空间上限限制。"),
    log_setting!("保留与显示","log_space_mb","运行日志空间上限（MB）",SettingKind::Number{min:model::MIN_LOG_SPACE_MB,max:model::MAX_LOG_SPACE_MB},"500","超过上限时清理已保存的运行日志。即使关闭按天清理或保留天数设为 0，此上限仍生效。"),
    log_setting!("保留与显示","db_log_retention_days","业务摘要保留天数",SettingKind::Number{min:0,max:u64::MAX},"30","只清理参与状态日志和勋章任务摘要，0 表示永久保留。长期保留会增加数据库和备份体积，不影响抽奖记录、中奖结果或勋章缓存。"),
    log_setting!("保留与显示","log_smart_retention","优先保留重要日志",SettingKind::Bool,"false","工作台内存超限时先移除旧诊断，再移除普通事件，尽量保留错误、中奖、关注和参与成功。"),
    log_setting!("保留与显示","log_merge_repeats","合并连续相同诊断",SettingKind::Bool,"true","30 秒内连续相同的网络诊断合并显示次数，保留最近时间。普通事件和错误不合并。"),
    log_setting!("保留与显示","log_detail_limit_enabled","限制单条正文长度",SettingKind::Bool,"true","对之后写入的日志生效。关闭后仍受日志总容量限制。"),
    log_setting!("保留与显示","log_detail_limit","单条正文字符上限",SettingKind::Number{min:model::MIN_LOG_DETAIL_LIMIT as u64,max:model::MAX_LOG_DETAIL_LIMIT as u64},"4000","启用长度限制时，超出部分以省略号标记。中文和表情按 Unicode 字符计数。"),
    log_setting!("保留与显示","log_auto_scroll","日志自动跟随",SettingKind::Bool,"true","在工作台列表底部时跟随最新一条，向上翻阅时保持位置。关闭后不自动滚动。"),
    setting!("result_check_enabled","后台补查开奖结果","开奖补查",SettingKind::Bool,"true","开启：对开奖后24小时内已参与或参与待确认的记录主动查询名单；超期停止补查并保留为结果未知。关闭：不发起新的补查，但保留历史并继续处理已发出的查询和弹幕中奖证据。例：想减少开奖请求可关闭；关闭不等于判定未中奖。"),
    setting!("result_backoff","逐步延长补查间隔","开奖补查",SettingKind::Bool,"true","开奖首分钟内前两次查询后分别等待 3 秒和 9 秒，后续逐步延长到 1 小时。关闭后使用固定周期。天选中奖历史最多每 5 分钟核对一次。"),
    setting!("result_check_seconds","固定补查周期（秒）","开奖补查",SettingKind::Number{min:10,max:u64::MAX},"30","关闭逐步延长后生效。调大可减少请求，间隔达到 24 小时后，同次监控通常只来得及补查一次。重启不延长补查期限。"),
    setting!("theme_mode","界面主题","界面",SettingKind::Choice{options:THEME_OPTIONS},"system","选择浅色、深色或跟随系统。保存后立即应用，下次启动继续使用。"),
    setting!("accent_color","主题颜色","界面",SettingKind::Choice{options:ACCENT_OPTIONS},"violet","点击自定义色块选色，或在弹窗输入 #RRGGBB 后按回车。保存后按浅色或深色背景调整明暗，忽略透明度。"),
    setting!("window_width","窗口宽度","界面",SettingKind::Number{min:model::MIN_WINDOW_WIDTH,max:model::MAX_WINDOW_WIDTH},"1200","窗口内容区宽度，单位为逻辑像素。保存后调整当前窗口，下次启动使用该尺寸；超出屏幕时自动适配。"),
    setting!("window_height","窗口高度","界面",SettingKind::Number{min:model::MIN_WINDOW_HEIGHT,max:model::MAX_WINDOW_HEIGHT},"820","窗口内容区高度，单位为逻辑像素。保存后调整当前窗口，下次启动使用该尺寸；超出屏幕时自动适配。"),
    setting!("start_maximized","启动时最大化","界面",SettingKind::Bool,"false","下次启动时直接最大化。宽高设置用于普通窗口，最大化时保存尺寸会先还原窗口。"),
    setting!("start_with_windows","开机时启动软件","界面",SettingKind::Bool,"false","登录当前 Windows 用户时自动启动本软件。保存设置后立即生效，可随时关闭。"),
    setting!("start_to_tray","启动时隐藏到托盘","界面",SettingKind::Bool,"false","开启：保存后下次启动时不显示主窗口，仅保留托盘图标；左键单击托盘图标或选择“打开窗口”即可恢复主窗口。关闭：启动时正常显示主窗口。托盘不可用时仍会显示主窗口。"),
    setting!("room_open_mode","直播间打开方式","界面",SettingKind::Choice{options:ROOM_OPEN_OPTIONS},"browser","选择从记录、勋章墙以及助手内和 Windows 通知打开直播间时使用的程序；勋章墙里点主播名打开的个人空间也使用同一程序。选择 PiliNara 或自定义程序后，启动失败会提示并自动回退到系统默认浏览器。"),
    setting!("room_open_program","播放器程序路径","界面",SettingKind::Text{max_chars:1024},"","PiliNara 可留空，仅在当前 Windows 用户的安装目录及 Program Files 的 PiliNara 文件夹中查找；便携版请点击「浏览」或填写其 .exe 完整路径。自定义程序必须填写可执行文件（.exe）的完整路径。点击「浏览」选择文件会自动选中自定义程序。保存后会保存路径，不会启动程序。"),
    setting!("auto_start_monitor","启动后自动开始监控","界面",SettingKind::Bool,"true","下次打开软件时，恢复参与记录后自动验证账号并监控已添加的房间。关闭后需手动点击“开始监控”。保存此项不影响当前监控状态。"),
    setting!("ui_font_size","界面字体大小","界面",SettingKind::Number{min:model::MIN_UI_FONT_SIZE,max:model::MAX_UI_FONT_SIZE},"14","基础字体大小，单位为逻辑像素。保存后同时调整文字与控件的显示比例。"),
    setting!("compact_layout","紧凑显示","界面",SettingKind::Bool,"true","收紧房间行、统计卡片、记录列表和记录卡片内部的留白。记录卡片之间的距离可单独调整。"),
    setting!("record_card_gap","记录卡片间距","界面",SettingKind::Number{min:0,max:24},"8","同时调整记录卡片之间的水平和垂直距离，单位为逻辑像素。设为 0 时卡片边框相接。仅影响记录页的卡片视图。"),
    setting!("ui_refresh_seconds","界面刷新周期（秒）","界面",SettingKind::Number{min:1,max:u64::MAX},"1","调大可减少前台刷新，房间状态、日志和倒计时也会更晚更新。切页和恢复窗口立即刷新，后台检查、参与、暂停和退出不受影响。"),
    setting!("history_display_limit","历史每页条数","界面",SettingKind::Number{min:model::MIN_HISTORY_PAGE_SIZE,max:model::MAX_HISTORY_PAGE_SIZE},"300","控制「全部记录」和「已结束」的每页条数，以及「待参与」和「正在参与」的显示条数。调小可减少内存和倒计时更新开销，不删除历史。"),
    setting!("history_retention_days","普通历史保留天数","界面",SettingKind::Number{min:0,max:u64::MAX},"0","0 表示永久保留。启动时及监控期间每小时删除开奖和更新均超过期限的普通记录及其防重依据，包括已停止补查的结果未知记录。保留中奖、仍待补查和开奖时间未知的记录。缩短期限前建议备份数据库。"),
    setting!("close_to_tray","关闭窗口时隐藏到托盘","界面",SettingKind::Bool,"true","开启：点击窗口关闭按钮只隐藏窗口，后台监控继续；关闭：点击关闭按钮会停止监控并安全退出。例：希望关窗后继续挂机就开启。“退出程序”始终退出，“隐藏到托盘”按钮始终隐藏。"),
    setting!("min_remaining_seconds","参与所需最短剩余时间（秒）","筛选",SettingKind::Number{min:0,max:u64::MAX},"0","剩余时间低于此值时跳过，等于时允许继续核实。0 不增加门槛。发送前会再次检查，已结束或结束时间未知仍跳过。"),
    setting!("include_keywords","仅参与这些关键词","筛选",SettingKind::Text{max_chars:500},"","填写逗号或换行分隔的词，标题命中任意一个才允许继续参与；留空或只有分隔符表示不限制。例：现金,手机表示命中任一词即可；红包可匹配“人气红包”、展示标题和奖池礼物名。英文区分大小写，排除关键词优先。"),
    setting!("exclude_keywords","奖品排除关键词","筛选",SettingKind::Text{max_chars:500},"","填写逗号或换行分隔的词，标题命中任意一个就跳过；留空表示不排除。例：优惠券,体验卡表示跳过命中任一词的活动。英文区分大小写，优先于仅参与关键词；红包也匹配展示标题和奖池礼物名。"),
    setting!("ignore_follow","跳过需关注的抽奖","资格过滤",SettingKind::Bool,"false","开启：只要天选或红包要求关注就整场跳过，即使账号已经关注；关闭：允许继续核实，是否新增关注再由自动关注开关决定。例：不想参加任何需关注的活动就开启。它优先于“允许为抽奖自动关注”。"),
    setting!("ignore_medal","跳过需粉丝勋章的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要粉丝勋章时跳过；关闭：不因这项要求直接跳过，仍由官方接口判定能否参与。例：不想尝试勋章门槛活动时开启；本版未完整核验本人勋章，不会替你取得勋章，也不影响红包。"),
    setting!("ignore_guard","跳过需大航海的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要大航海身份时跳过；关闭：不因这项要求直接跳过，由官方接口最终判定。例：不尝试舰长专属天选时开启；本版未完整核验本人身份，不会购买大航海，也不影响红包。"),
    setting!("ignore_level","跳过需主站等级的天选","资格过滤",SettingKind::Bool,"false","开启：天选标明需要主站等级时跳过；关闭：不因这项要求直接跳过，由官方接口最终判定。例：不尝试等级门槛活动时开启；本版未完整核验本人等级，不会修改等级，也不影响红包。"),
    setting!("ignore_fans_club","跳过需粉丝团的红包","资格过滤",SettingKind::Bool,"false","开启：红包要求粉丝团资格时直接跳过，即使账号已经入团；关闭：继续检查免费条件和本人资格。例：不参加粉丝团红包时开启；它优先于其他参与设置，不会自动付费入团。"),
];

/// 整个表单只转换一次，不为每项重复复制房间列表。
pub fn editor_values(config:&Config)->impl ExactSizeIterator<Item=String> {
    let mut data=serde_json::to_value(config).expect("配置字段均可表示为 JSON");
    // take 会将取走的值替换为 null，因此每个设置键只能出现一次。
    SETTINGS.iter().map(move |def|match data[def.key].take() {
        serde_json::Value::String(s)=>s,v=>v.to_string(),
    })
}
#[cfg(test)]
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
    // 上限为 u64::MAX 表示没有额外的业务上限。超出整数表示范围的输入已在解析时拒绝。
    if max==u64::MAX {ensure!(n>=min,"{label}不能小于 {min}");}
    else {ensure!((min..=max).contains(&n), "{label}范围{min}–{max}");}
    Ok(n)
}

fn parse_field(def:&SettingDef,input:&str)->Result<serde_json::Value> {
    Ok(match def.kind {
        SettingKind::Bool=>{ensure!(matches!(input,"true"|"false"),"{}必须为true或false",def.label);serde_json::Value::Bool(input=="true")},
        SettingKind::Number{min,max}=>parse_number(def.label,input,min,max)?.into(),
        SettingKind::Text{max_chars}=>{let text=input.replace("\r\n","\n").replace('\r',"\n");ensure!(text.chars().count()<=max_chars,"{}最多{max_chars}字（含分隔符）",def.label);text.into()},
        SettingKind::Choice{..} if def.key == "accent_color" => { validate_accent(input)?; input.into() },
        SettingKind::Choice{options}=>{ensure!(options.iter().any(|(value,_)|*value==input),"{}选项无效",def.label);input.into()},
    })
}

/// 在现有配置副本上依次覆盖表单字段，保留单独管理的房间列表和开播提醒选择。
/// 全部字段通过检查后才返回新配置，任一错误都不会把半成品写回调用方。
pub fn draft(config:&Config,inputs:impl ExactSizeIterator<Item=String>)->Result<Config> {
    ensure!(inputs.len()==SETTINGS.len(),"设置表单不完整");
    draft_fields(config, SETTINGS.iter().zip(inputs))
}

fn draft_fields<'a>(config: &Config, fields: impl Iterator<Item = (&'a SettingDef, String)>) -> Result<Config> {
    let mut data=serde_json::to_value(config)?;
    // 先应用本次表单的开关，再校验依赖它的长度。其他字段仍然只解析一次。
    let mut detail = None;
    for (def, input) in fields {
        if def.key == "log_detail_limit" {
            detail = Some((def, input));
        } else {
            data[def.key] = parse_field(def, &input)?;
        }
    }
    if let Some((def, input)) = detail {
        match parse_field(def,&input) {
            Ok(value)=>data[def.key]=value,
            // 仅在关闭限制且输入无效时沿用原值。关闭限制时填入的合法长度仍会保存。
            Err(_) if data["log_detail_limit_enabled"]==false=>{},
            Err(e)=>return Err(e),
        }
    }
    let mut next:Config=serde_json::from_value(data)?;
    next.validate()?;
    Ok(next)
}

#[cfg(test)]
pub fn set(config:&mut Config,key:&str,input:&str)->Result<()> {
    let def=SETTINGS.iter().find(|d|d.key==key).ok_or_else(||anyhow::anyhow!("未知设置：{key}"))?;
    let mut data=serde_json::to_value(&*config)?;
    data[key]=parse_field(def,input)?;
    let mut next:Config=serde_json::from_value(data)?;next.validate()?;*config=next;Ok(())
}
/// 测试用的 JSON 入口，允许只提供待检查字段，省略房间列表。
#[cfg(test)]
pub fn validate_import(input:&str)->Result<()> {
    let value:serde_json::Value=serde_json::from_str(input).map_err(|_|anyhow::anyhow!("配置文件 JSON 格式无效"))?;
    validate_fields(value.get("config").unwrap_or(&value))
}
/// 只检查元数据中已定义且输入中显式给出的字段。先核对 JSON 类型，再复用表单的范围校验。
/// 缺失字段由配置反序列化补齐，房间列表与脚本兼容处理见 store::import_settings。
pub fn validate_fields(root:&serde_json::Value)->Result<()> {
    // 导入不享受表单禁用输入的例外。这里只验证，不把解析时规范化的换行写回原始 JSON。
    for def in SETTINGS {
        if let Some(value)=root.get(def.key) {
            let input=match (def.kind,value) {
                (SettingKind::Bool,serde_json::Value::Bool(v))=>v.to_string(),
                (SettingKind::Number{..},serde_json::Value::Number(v)) if v.as_u64().is_some()=>v.to_string(),
                (SettingKind::Text{..},serde_json::Value::String(v))=>v.clone(),
                (SettingKind::Choice{..},serde_json::Value::String(v))=>v.clone(),
                _=>anyhow::bail!("{}的数据类型无效",def.label),
            };
            parse_field(def,&input)?;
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
        assert!(validate_import(r#"{"request_gap_ms":99}"#).is_err());
        assert!(validate_import(r#"{"request_gap_ms":100}"#).is_ok());
        assert!(validate_import(r#"{"request_gap_ms":10001}"#).is_err());
        assert!(validate_import(r#"{"request_gap_ms":"1500"}"#).is_err());
        assert!(validate_import(r#"{"history_display_limit":19}"#).is_err());
        assert!(validate_import(r#"{"history_display_limit":1001}"#).is_err());
        assert!(validate_import(r#"{"close_to_tray":0}"#).is_err());
        assert!(validate_import(r#"{"config":{"request_gap_ms":10000,"history_display_limit":20,"close_to_tray":false}}"#).is_ok());
        assert!(validate_import(r#"{"ui_refresh_seconds":0}"#).is_err());
        assert!(validate_import(r#"{"ui_refresh_seconds":11}"#).is_ok());
        assert!(validate_import(r#"{"ui_refresh_seconds":"1"}"#).is_err());
        assert!(validate_import(r#"{"log_auto_scroll":1}"#).is_err());
        assert!(validate_import(r#"{"config":{"log_auto_scroll":false,"ui_refresh_seconds":10}}"#).is_ok());
        assert!(validate_import(r#"{"result_check_seconds":3600,"result_check_enabled":false,"log_skipped":false}"#).is_ok());
        assert!(validate_import(r#"{"rooms":[],"include_keywords":"手机","ignore_fans_club":true}"#).is_ok());
    }
    #[test]
    fn auto_unfollow_is_independent_and_opt_in() {
        let mut cfg=crate::store::import(r#"{"rooms":[],"auto_follow":true}"#).unwrap();
        assert!(!cfg.auto_unfollow);
        set(&mut cfg,"auto_unfollow","true").unwrap();
        assert!(crate::store::import(&serde_json::to_string(&cfg).unwrap()).unwrap().auto_unfollow);
        assert!(validate_import(r#"{"auto_unfollow":1}"#).is_err());
    }
    #[test]
    fn auto_start_monitor_defaults_on_and_is_independent_of_windows_startup() {
        let mut config = crate::store::import(r#"{"rooms":[42],"start_with_windows":true}"#).unwrap();
        assert!(config.auto_start_monitor);
        set(&mut config, "auto_start_monitor", "false").unwrap();
        let saved = crate::store::import(&serde_json::to_string(&config).unwrap()).unwrap();
        assert!(!saved.auto_start_monitor);
        assert!(saved.start_with_windows);
        assert!(validate_import(r#"{"auto_start_monitor":"false"}"#).is_err());
    }
    #[test]
    fn legacy_like_setting_is_ignored_and_dropped_on_save() {
        let config = crate::store::import(r#"{"rooms":[42],"medal_like_gap_ms":6500,"monitor_during_like_cooldown":false}"#).unwrap();
        assert_eq!(config.rooms, vec![42]);
        assert_eq!(config.medal_like_gap_ms, 6500);
        assert!(serde_json::to_value(&config).unwrap().get("monitor_during_like_cooldown").is_none());
    }
    #[test]
    fn medal_request_gap_is_independent_and_backwards_compatible() {
        let mut config = crate::store::import(r#"{"rooms":[],"request_gap_ms":3800}"#).unwrap();
        assert_eq!(config.medal_request_gap_ms, 1500);
        for gap in [100, 500, 999, 1000, 1499, 1500, 4100, 10000] {
            set(&mut config, "medal_request_gap_ms", &gap.to_string()).unwrap();
            let saved = crate::store::import(&serde_json::to_string(&config).unwrap()).unwrap();
            assert_eq!((saved.medal_request_gap_ms, saved.request_gap_ms, saved.medal_like_gap_ms), (gap, 3800, 5000));
        }
        for gap in [99, 10001] {
            assert!(set(&mut config, "medal_request_gap_ms", &gap.to_string()).is_err());
            assert!(validate_import(&serde_json::json!({"medal_request_gap_ms":gap}).to_string()).is_err());
        }
    }
    #[test]
    fn medal_like_gap_is_independent_and_roundtrips() {
        let mut config = crate::store::import(r#"{"rooms":[],"request_gap_ms":3000}"#).unwrap();
        assert_eq!(config.medal_like_gap_ms, 5000);
        for gap in [100, 1500, 60000, 60001, u64::MAX] {
            set(&mut config, "medal_like_gap_ms", &gap.to_string()).unwrap();
            let saved = crate::store::import(&serde_json::to_string(&config).unwrap()).unwrap();
            assert_eq!((saved.medal_like_gap_ms, saved.request_gap_ms), (gap, 3000));
        }
        for gap in [99, 0] {
            assert!(set(&mut config, "medal_like_gap_ms", &gap.to_string()).is_err());
            assert!(validate_import(&serde_json::json!({"medal_like_gap_ms":gap}).to_string()).is_err());
        }
    }
    #[test]
    fn large_form_roundtrips_long_intervals_and_preserves_room_choices() {
        let cfg = Config { rooms: (1..=1000).collect(), live_notice_rooms: vec![5, 1000], ..Default::default() };
        let values = SETTINGS.iter().zip(editor_values(&cfg)).map(|(def, value)| {
            if matches!(def.kind, SettingKind::Number { max: u64::MAX, .. }) { u64::MAX.to_string() } else { value }
        }).collect::<Vec<_>>();
        let next = draft(&cfg, values.iter().cloned()).unwrap();
        let imported = crate::store::import(&serde_json::to_string(&next).unwrap()).unwrap();
        assert_eq!(cfg.rooms, imported.rooms);
        assert_eq!(cfg.live_notice_rooms, imported.live_notice_rooms);
        assert_eq!(editor_values(&imported).collect::<Vec<_>>(), values);
        assert!(draft(&cfg, values.into_iter().skip(1)).is_err());
        let mut invalid = editor_values(&cfg).collect::<Vec<_>>();
        let index = |key| SETTINGS.iter().position(|d| d.key == key).unwrap();
        invalid[index("log_detail_limit")] = String::new();
        assert!(draft(&cfg, invalid.iter().cloned()).is_err());
        invalid[index("log_detail_limit_enabled")] = "false".into();
        assert_eq!(draft(&cfg, invalid.into_iter()).unwrap().log_detail_limit, cfg.log_detail_limit);
        assert!(parse_number("周期", "18446744073709551616", 1, u64::MAX).is_err());
    }
    #[test]
    fn detail_validation_uses_the_submitted_switch_in_either_order() {
        let def = |key: &str| SETTINGS.iter().find(|d| d.key == key).unwrap();
        for enabled in [false, true] {
            let cfg = Config { log_detail_limit_enabled: !enabled, ..Default::default() };
            for input in ["", "1024"] {
                let fields = [
                    (def("log_detail_limit_enabled"), enabled.to_string()),
                    (def("log_detail_limit"), input.to_owned()),
                ];
                let forward = draft_fields(&cfg, fields.clone().into_iter());
                let reverse = draft_fields(&cfg, fields.into_iter().rev());
                if enabled && input.is_empty() {
                    assert!(forward.is_err() && reverse.is_err());
                } else {
                    let next = forward.unwrap();
                    assert_eq!(next, reverse.unwrap());
                    assert_eq!(next.log_detail_limit_enabled, enabled);
                    assert_eq!(next.log_detail_limit, if input.is_empty() { cfg.log_detail_limit } else { 1024 });
                }
            }
        }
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
    fn legacy_record_hover_setting_is_ignored_and_not_exported() {
        let config = crate::store::import(r#"{"rooms":[42],"record_hover_details":true}"#).unwrap();
        assert_eq!(config.rooms, [42]);
        assert!(!serde_json::to_value(config).unwrap().as_object().unwrap().contains_key("record_hover_details"));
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

    #[test]
    fn display_bounds_reject_invalid_inputs_but_normalize_legacy_values() -> Result<()> {
        let config = Config::default();
        for (key, min, max) in [
            ("window_width", 960_u64, 2560),
            ("window_height", 640, 1600),
            ("ui_font_size", 12, 18),
            ("history_display_limit", 20, 1000),
        ] {
            let index = SETTINGS.iter().position(|d| d.key == key).unwrap();
            for value in [min - 1, min, max, max + 1] {
                let mut input = editor_values(&config).collect::<Vec<_>>();
                input[index] = value.to_string();
                let form = draft(&config, input.into_iter());
                let json = serde_json::json!({"rooms": [], (key): value});
                let imported = crate::store::import(&json.to_string());
                let mut legacy: Config = serde_json::from_value(json)?;
                legacy.validate()?;
                assert_eq!(get(&legacy, key)?, value.clamp(min, max).to_string(), "{key}");
                if (min..=max).contains(&value) {
                    assert_eq!(form?, legacy);
                    assert_eq!(imported?, legacy);
                } else {
                    let message = format!("{}范围{min}–{max}", SETTINGS[index].label);
                    assert_eq!(form.unwrap_err().to_string(), message);
                    assert_eq!(imported.unwrap_err().to_string(), message);
                }
            }
        }
        for &(mode, _) in THEME_OPTIONS {
            let mut config = Config::default();
            set(&mut config, "theme_mode", mode)?;
            assert_eq!(config.theme_mode, mode);
        }
        Ok(())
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
    #[test]
    fn start_to_tray_defaults_off_and_is_strict_and_independent() {
        let def = SETTINGS.iter().find(|d| d.key == "start_to_tray").unwrap();
        assert_eq!(def.label, "启动时隐藏到托盘");
        assert_eq!((def.group, def.default), ("界面", "false"));
        assert!(matches!(def.kind, SettingKind::Bool));
        assert!(def.help.contains("下次启动") && def.help.contains("托盘"));
        let old = crate::store::import(r#"{"rooms":[123]}"#).unwrap();
        assert!(!old.start_to_tray);
        let mut config = old.clone();
        let index = SETTINGS.iter().position(|d| d.key == "start_to_tray").unwrap();
        let mut values = editor_values(&config).collect::<Vec<_>>();
        assert_eq!(values[index], "false");
        values[index] = "true".into();
        let next = draft(&config, values.into_iter()).unwrap();
        assert!(next.start_to_tray);
        assert_eq!((next.start_maximized, next.start_with_windows, next.auto_start_monitor, next.close_to_tray), (false, false, true, true));
        let imported = crate::store::import(&serde_json::to_string(&next).unwrap()).unwrap();
        assert_eq!(get(&imported, "start_to_tray").unwrap(), "true");
        assert_eq!(editor_values(&imported).collect::<Vec<_>>(), editor_values(&next).collect::<Vec<_>>());
        for invalid in ["1", "TRUE", ""] {
            assert!(set(&mut config, "start_to_tray", invalid).is_err());
            assert!(!config.start_to_tray);
        }
        for invalid in [r#"{"start_to_tray":1}"#, r#"{"start_to_tray":"true"}"#, r#"{"start_to_tray":null}"#] {
            assert!(crate::store::import(invalid).is_err(), "{invalid}");
        }
        assert!(validate_import(r#"{"start_to_tray":true}"#).is_ok());
    }
    #[test]fn metadata_defaults_and_strict_roundtrip(){
        let mut c=Config::default();
        for def in SETTINGS {assert_eq!(get(&c,def.key).unwrap(),def.default);set(&mut c,def.key,def.default).unwrap();assert!(!def.help.is_empty()&&!def.group.is_empty());}
        set(&mut c,"include_keywords","手机\r\n现金").unwrap();assert_eq!(c.include_keywords,"手机\n现金");
        set(&mut c,"ignore_fans_club","true").unwrap();assert!(c.ignore_fans_club);
        set(&mut c,"request_gap_ms","10000").unwrap();assert_eq!(c.request_gap_ms,10000);assert_eq!(get(&c,"request_gap_ms").unwrap(),"10000");
        set(&mut c,"history_display_limit","20").unwrap();assert_eq!(c.history_display_limit,20);assert_eq!(get(&c,"history_display_limit").unwrap(),"20");
        set(&mut c,"close_to_tray","false").unwrap();assert!(!c.close_to_tray);assert_eq!(get(&c,"close_to_tray").unwrap(),"false");
        set(&mut c,"request_gap_ms","100").unwrap();assert_eq!(c.request_gap_ms,100);
        assert!(set(&mut c,"request_gap_ms","99").is_err());assert!(set(&mut c,"request_gap_ms","10001").is_err());assert_eq!(c.request_gap_ms,100);
        assert!(set(&mut c,"history_display_limit","19").is_err());assert!(set(&mut c,"history_display_limit","1001").is_err());assert_eq!(c.history_display_limit,20);
        set(&mut c,"log_auto_scroll","false").unwrap();assert!(!c.log_auto_scroll);assert_eq!(get(&c,"log_auto_scroll").unwrap(),"false");
        set(&mut c,"ui_refresh_seconds","10").unwrap();assert_eq!(c.ui_refresh_seconds,10);assert_eq!(get(&c,"ui_refresh_seconds").unwrap(),"10");
        assert!(set(&mut c,"ui_refresh_seconds","0").is_err());set(&mut c,"ui_refresh_seconds","11").unwrap();assert_eq!(c.ui_refresh_seconds,11);
        assert!(set(&mut c,"poll_seconds","9").is_err());assert_eq!(c.poll_seconds,60);
        assert!(set(&mut c,"auto_red","1").is_err());assert!(set(&mut c,"include_keywords",&"字".repeat(501)).is_err());assert!(set(&mut c,"rooms","[]").is_err());
    }
    #[test]
    fn interval_setting_metadata_uses_100_ms_minimums() {
        for key in ["request_gap_ms", "medal_request_gap_ms", "medal_like_gap_ms"] {
            let def = SETTINGS.iter().find(|def| def.key == key).unwrap();
            assert!(matches!(def.kind, SettingKind::Number { min: 100, .. }), "{key}");
        }
    }
}
