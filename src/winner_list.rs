//! 开奖名单的日志格式、分段、历史恢复与详情拆列。判奖规则由上层独立处理。
use super::MAX_WINNERS;
use crate::{
    ledger::Record,
    log_archive::{Filter, WINNERS_CATEGORY},
    logging::{split_log_line, LogEvent},
    model::Shared,
};
use std::collections::HashSet;

// 以下格式是持久化协议。保留旧版场次键、人数、分段及 UID 标记，界面改文案时不能联动修改。
// 类别、抽奖编号和房间号共同定位场次，尾部分隔符可防止房间号前缀误匹配。
fn prefix(row: &Record) -> String {
    let kind = if row.kind == "red" {
        "红包"
    } else {
        "天选"
    };
    format!("{kind}开奖 · 抽奖 {} · 房间 {} · ", row.id, row.room)
}

const FULL: &str = "完整名单";
const PARTIAL: &str = "部分名单";
const SEPARATOR: &str = " · ";
const SEGMENT: &str = " · 第 ";
const SEGMENT_END: &str = " 段";
const PEOPLE: &str = " 人";
const UID: &str = "UID ";
const MISSING_UID: &str = "未提供";
const SELF_MARK: &str = "（本人）";

// 外部昵称、奖品和表头字段先规范并限长，再用归档文本规则脱敏，避免把原始响应内容直接写入名单。
fn log_field(value: &str, limit: usize) -> String {
    let mut field = crate::lottery_info::bounded(value, limit);
    crate::log_archive::redact(&mut field);
    field
}

// 记录原始 UID 以及当时账号的“本人”标记；详情恢复时会按当前选中记录的账号重新标注。
pub(super) fn entry(uid: Option<u64>, account: u64, name: &str, prize: Option<&str>) -> String {
    let mut line = uid.map_or_else(|| format!("{UID}{MISSING_UID}"), |id| format!("{UID}{id}"));
    if uid == Some(account) { line.push_str(SELF_MARK); }
    // 新日志有奖品时固定写三列，空昵称也占一列，避免把普通礼物读成昵称。
    if !name.is_empty() || prize.is_some() { line.push_str(&format!("{SEPARATOR}{}", log_field(name, 32))); }
    if let Some(prize) = prize { line.push_str(&format!("{SEPARATOR}{}", log_field(prize, 36))); }
    line
}

pub(super) fn write(row: &Record, view: &Shared, names: Vec<String>, complete: bool, limit: usize) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    if names.is_empty() { return; }
    // 按账号、场次、完整性标记和全部展示行计算指纹；调整表头标题、主播名或分段不会产生新指纹。
    let mut hash = DefaultHasher::new();
    (row.uid, row.room, &row.kind, row.id, complete, &names).hash(&mut hash);
    let quality = if complete { FULL } else { PARTIAL };
    let mut header = format!("{}{quality} {}{PEOPLE}", prefix(row), names.len());
    let host = if row.info.host.trim().is_empty() {
        crate::model::host_label(view.lock().unwrap().room_host(row.room))
    } else { crate::model::host_label(&row.info.host) };
    header.push_str(&format!("{SEPARATOR}{}", log_field(&host, 20)));
    if !row.display_title().trim().is_empty() { header.push_str(&format!("{SEPARATOR}{}", log_field(row.display_title(), 16))); }
    // 给重复表头与段号预留字符额度；按整条获奖者记录分段，不拆开一位获奖者。
    // 单条记录本身超出预算时仍整条放入一段，因此这里的预算不是最终日志长度的硬保证。
    let budget = limit.saturating_sub(header.chars().count() + 20);
    let mut parts = Vec::new();
    let mut body = String::new();
    let mut len = 0;
    for name in names {
        let size = 1 + name.chars().count();
        if len > 0 && len + size > budget {
            parts.push(std::mem::take(&mut body));
            len = 0;
        }
        body.push('\n');
        body.push_str(&name);
        len += size;
    }
    parts.push(body);
    let count = parts.len();
    for (i, part) in parts.iter_mut().enumerate() {
        let suffix = if count > 1 { format!("{SEGMENT}{}/{count}{SEGMENT_END}", i + 1) } else { String::new() };
        *part = format!("{header}{suffix}{part}");
    }
    view.lock().unwrap().log_winners(hash.finish(), parts);
}

// 红包名单支持昵称与奖品三列，缺少列信息的旧日志只识别明确数值单位；天选详情整体作为昵称说明。
pub(crate) fn winner_fields(entry: &str, red: bool) -> (&str, &str, Option<&str>) {
    let (id, detail) = entry.split_once(SEPARATOR).unwrap_or((entry, ""));
    if red {
        if let Some(prize) = detail.strip_prefix(SEPARATOR) {
            return (id, "", Some(prize));
        }
        if let Some((name, prize)) = detail.rsplit_once(SEPARATOR) {
            return (id, name, Some(prize));
        }
        // 旧日志无空昵称占位，单字段只识别有明确数值单位的奖品。
        if let Some(amount) = detail.strip_suffix(" 电池").or_else(|| detail.strip_suffix("亲密度")) {
            if amount.parse::<f64>().is_ok_and(|n| n.is_finite() && n >= 0.) {
                return (id, "", Some(detail));
            }
        }
    }
    (id, detail, None)
}

// complete 是解析后重新核验的结论，read_failed 仅标识归档回查出错，不能用“有展示行”代替完整性。
#[derive(Default)]
pub(crate) struct Winners {
    pub entries: Vec<String>,
    pub complete: bool,
    pub read_failed: bool,
}

// 先拆日志前缀，再按原始场次键匹配。旧版单段省略段号，多段在表头末尾附加段号。
fn decode_part<'a>(line: &'a str, key: &str) -> Option<(&'a str, usize, usize, &'a str)> {
    let (_, message) = split_log_line(line)?;
    let (header, body) = message.strip_prefix(key)?.split_once('\n')?;
    let (header, index, count) = header.trim_end_matches('\r')
        .rsplit_once(SEGMENT)
        .and_then(|(h, s)| {
            let (i, n) = s.strip_suffix(SEGMENT_END)?.split_once('/')?;
            Some((h, i.parse::<usize>().ok()?, n.parse::<usize>().ok()?))
        })
        .unwrap_or((header, 1, 1));
    ((1..=MAX_WINNERS).contains(&count) && (1..=count).contains(&index))
        .then_some((header, index, count, body))
}

// 按从新到旧的顺序读取，遇到第一份完整名单就停止。只有残片时取可展示人数最多的一批，同数优先较新批次。
fn best_list<'a>(lines: impl Iterator<Item = &'a str>, key: &str, account: u64) -> Winners {
    let mut best = Winners::default();
    let mut parts = lines.filter_map(|line| decode_part(line, key)).peekable();
    while let Some((header, mut index, count, body)) = parts.next() {
        // 日志倒序读出，同一批应有相同表头、相同总段数且段号递减。允许中间缺段，以便展示仍留存的行。
        let mut batch = vec![body];
        while let Some((_, next, _, body)) =
            parts.next_if(|&(h, i, n, _)| h == header && n == count && i < index)
        {
            batch.push(body);
            index = next;
        }
        let Some((quality, rest)) = header.split_once(' ') else {
            continue;
        };
        let Some(expected) = rest
            .split_once(PEOPLE)
            .and_then(|(n, _)| n.parse::<usize>().ok())
        else {
            continue;
        };
        if !matches!(quality, FULL | PARTIAL) || !(1..=MAX_WINNERS).contains(&expected)
        {
            continue;
        }
        let mut seen = HashSet::new();
        let mut entries = Vec::new();
        // 还原原始段序。日志中的“本人”属于当时的账号，详情页须按选中账本记录的账号重新标注。
        // 有效 UID 去重后再计数；缺失 UID 但带说明的行允许展示，却不能帮助名单达到完整状态。
        for user in batch.iter().rev().flat_map(|s| s.lines()).take(MAX_WINNERS) {
            let Some(user) = user.strip_prefix(UID) else {
                continue;
            };
            let (id, details) = user.split_once(SEPARATOR).unwrap_or((user, ""));
            let id = id.trim_end_matches(SELF_MARK);
            let label = match id.parse::<u64>() {
                Ok(uid) if uid > 0 && seen.insert(uid) => {
                    if uid == account {
                        "本人".to_owned()
                    } else {
                        format!("{UID}{uid}")
                    }
                }
                _ if id == MISSING_UID && !details.is_empty() => format!("{UID}{MISSING_UID}"),
                _ => continue,
            };
            entries.push(if details.is_empty() {
                label
            } else {
                format!("{label}{SEPARATOR}{details}")
            });
        }
        // 原日志须已确认完整，段数、原始行数、有效且不重复的账号数和展示行数也都要吻合。
        // 缺少账号但有说明的行可以展示，不能据此补足有效账号数。
        let complete = quality == FULL
            && batch.len() == count
            && seen.len() == expected
            && entries.len() == expected
            && batch.iter().map(|s| s.lines().count()).sum::<usize>() == expected;
        if complete || entries.len() > best.entries.len() {
            // 同样多的残片不替换已选结果，保持倒序扫描下较新批次优先；完整批次则立即胜出。
            best = Winners {
                entries,
                complete,
                read_failed: false,
            };
            if complete {
                break;
            }
        }
    }
    best
}

/// 优先检查内存中的近期日志。若名单不全，释放视图锁后再同步查询归档，避免阻塞其他读写视图的任务。
/// 两份结果独立比较，不跨来源拼接分段。查库失败时保留内存结果并标明读取失败。
pub(crate) fn load(row: &Record, shared: &Shared) -> Winners {
    let key = prefix(row);
    let (recent, archive) = {
        let view = shared.lock().unwrap();
        let recent: Vec<_> = view
            .logs
            .iter()
            .rev()
            .filter(|e| e.event == LogEvent::Winners)
            .cloned()
            .collect();
        (recent, view.logs.archive())
    };
    let mut result = best_list(recent.iter().map(|e| &**e), &key, row.uid);
    if result.complete {
        return result;
    }
    if let Some(archive) = archive {
        // 查询限定开奖类别和完整场次前缀；MAX_WINNERS 限制读取的日志段数，不是数据库总匹配条数。
        let filter = Filter {
            category: WINNERS_CATEGORY.into(),
            keyword: key.clone(),
            ..Default::default()
        };
        match archive.query(filter, 0, MAX_WINNERS) {
            Ok(page) => {
                let saved = best_list(page.rows.iter().map(|r| r.line.as_str()), &key, row.uid);
                if saved.complete || saved.entries.len() > result.entries.len() {
                    return saved;
                }
            }
            Err(_) => result.read_failed = true,
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{lottery_result::log_draw, model::Config};
    use serde_json::json;

    fn record() -> Record {
        Record {
            uid: 9,
            room: 42,
            kind: "red".into(),
            id: 29195448,
            title: "人气红包".into(),
            status: "lose".into(),
            detail: String::new(),
            end: 100,
            updated: 101,
            info: Default::default(),
        }
    }

    // 用较小的单条日志上限强制分段，再追加较新的部分名单，验证完整性优先和跨账号的“本人”标记。
    #[test]
    fn detail_restores_all_44_winners_and_recomputes_self_for_selected_account() {
        let shared = Shared::default();
        shared.lock().unwrap().configure_logs(
            Config {
                log_detail_limit: 256,
                log_detail_limit_enabled: true,
                ..Default::default()
            }
            .into(),
        );
        let row = record();
        let users = (1..=44)
            .map(|id| json!({"uid":id,"uname":format!("观众{id}"),"gift_name":"棒棒糖"}))
            .collect::<Vec<_>>();
        log_draw(&row, &json!({"winner_list":users,"award_num":44}), &shared);
        assert!(shared.lock().unwrap().logs.len() > 1);
        log_draw(
            &row,
            &json!({"winner_list":[[99]],"has_more":true}),
            &shared,
        );
        let data = load(
            &Record {
                uid: 44,
                ..row.clone()
            },
            &shared,
        );
        assert!(data.complete && !data.read_failed);
        assert_eq!(data.entries.len(), 44);
        assert_eq!(data.entries[8], "UID 9 · 观众9 · 棒棒糖");
        assert_eq!(data.entries[43], "本人 · 观众44 · 棒棒糖");
        assert!(load(
            &Record {
                room: 4,
                ..row.clone()
            },
            &shared
        )
        .entries
        .is_empty());
        assert!(load(
            &Record {
                kind: "anchor".into(),
                ..row.clone()
            },
            &shared
        )
        .entries
        .is_empty());
        assert!(load(&Record { id: 2919544, ..row }, &shared)
            .entries
            .is_empty());
    }

    // 旧版单段没有段号，仍须保留数值奖品单位，并把旧账号的“本人”移到所选账号。
    #[test]
    fn legacy_single_part_keeps_units_and_relabels_account() {
        let lines=["[time] key完整名单 2 人\nUID 7（本人） · 阿七 · 1.05 电池\nUID 9 · 30亲密度"];
        let data=best_list(lines.into_iter(),"key",9);
        assert!(data.complete);
        assert_eq!(winner_fields(&data.entries[0],true),("UID 7","阿七",Some("1.05 电池")));
        assert_eq!(winner_fields(&data.entries[1],true),("本人","",Some("30亲密度")));
    }

    // 新格式为空昵称保留占位列；奖品内含分隔符时，原始日志与启动恢复后的拆列结果应一致。
    #[test]
    fn empty_name_and_ordinary_gift_round_trip_through_written_and_restored_logs() {
        let row = record();
        let view = Shared::default();
        let draw = json!({"award_num":2,"winner_list":[
            {"uid":9,"gift_name":"棒棒糖"},
            {"uid":8,"uname":"  ","gift_name":"春 · 秋","gift_num":3}
        ]});
        log_draw(&row, &draw, &view);
        let saved = view.lock().unwrap().logs[0].to_string();
        assert!(saved.contains("UID 9（本人） ·  · 棒棒糖"));
        let restored = Shared::default();
        restored.lock().unwrap().restore_logs(vec![crate::log_archive::Row {
            category: "开奖".into(), line: saved, ..Default::default()
        }]);
        for source in [&view, &restored] {
            let data = load(&row, source);
            assert!(data.complete);
            assert_eq!(winner_fields(&data.entries[0], true), ("本人", "", Some("棒棒糖")));
            assert_eq!(winner_fields(&data.entries[1], true), ("UID 8", "", Some("春 · 秋 ×3")));
        }
    }

    // 用固定旧日志覆盖 CRLF、多段倒序、较新残片与旧版歧义字段，防止格式演进破坏历史可读性。
    #[test]
    fn frozen_legacy_segments_restore_in_order_and_prefer_complete_lists() {
        let lines = [
            "[2026-12-12 08:11:21] 红包开奖 · 抽奖 29195448 · 房间 42 · 部分名单 1 人\nUID 88 · 新名单",
            "[2026-12-12 08:11:20] 红包开奖 · 抽奖 29195448 · 房间 42 · 完整名单 2 人 · 主播 · 人气红包 · 第 2/2 段\r\nUID 9 · 30亲密度",
            "[2026-12-12 08:11:19] 红包开奖 · 抽奖 29195448 · 房间 42 · 完整名单 2 人 · 主播 · 人气红包 · 第 1/2 段\r\nUID 7（本人） · 棒棒糖",
        ];
        let key = prefix(&record());
        let data = best_list(lines.into_iter(), &key, 9);
        assert!(data.complete);
        // 旧版单字段普通礼物和昵称无法区分，继续按昵称展示，不猜测礼物名称。
        assert_eq!(winner_fields(&data.entries[0], true), ("UID 7", "棒棒糖", None));
        assert_eq!(winner_fields(&data.entries[1], true), ("本人", "", Some("30亲密度")));
        let fragment = best_list(lines[1..2].iter().copied(), &key, 9);
        assert!(!fragment.complete);
        assert_eq!(fragment.entries, ["本人 · 30亲密度"]);
    }

    // 中间段或首段缺失时仍展示幸存行，必须保持原顺序且不能因表头写着“完整”就宣称完整。
    #[test]
    fn detail_preserves_surviving_fragments_without_claiming_completeness() {
        let lines = [
            "[time] key完整名单 3 人 · 第 3/3 段\nUID 3",
            "[time] key完整名单 3 人 · 第 1/3 段\nUID 1",
        ];
        let data = best_list(lines.into_iter(), "key", 7);
        assert!(!data.complete);
        assert_eq!(data.entries, ["UID 1", "UID 3"]);
        let data = best_list(lines[..1].iter().copied(), "key", 7);
        assert!(!data.complete);
        assert_eq!(data.entries, ["UID 3"]);
    }
}
