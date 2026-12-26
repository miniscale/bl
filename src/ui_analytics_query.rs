//! 一次只读查询，所有维度和 CSV 共用同一份聚合结果，不依赖旧库没有的检索投影。
use crate::{
    csv_export::csv_cell,
    database,
    record::{MONITOR_ONLY, SUBMITTED_STATUSES},
};
use anyhow::Result;
use jiff::{civil::Date, tz::TimeZone, Timestamp, ToSpan};
use rusqlite::Connection;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufWriter, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
pub(super) struct Range {
    pub start: Date,
    pub end: Date,
}

impl Range {
    pub fn presets(today: Date) -> Result<[Self; 5]> {
        let previous = today.first_of_month().yesterday()?;
        let through_today = |start| Self { start, end: today };
        Ok([
            through_today(today.checked_sub(6.days())?),
            through_today(today.checked_sub(29.days())?),
            through_today(today.checked_sub(89.days())?),
            through_today(today.first_of_year()),
            Self {
                start: previous.first_of_month(),
                end: previous,
            },
        ])
    }

    pub fn parse(start: &str, end: &str) -> Result<Self, &'static str> {
        let parse = |s: &str| {
            let s = s.trim();
            s.parse::<Date>()
                .ok()
                .filter(|d| {
                    s.len() == 10 && s == d.to_string() && (1970..=9998).contains(&d.year())
                })
                .ok_or("请输入有效日期 YYYY-MM-DD（1970 至 9998 年）。")
        };
        let (start, end) = (parse(start)?, parse(end)?);
        if start > end {
            return Err("开始日期不能晚于结束日期。");
        }
        if !start.until(end).is_ok_and(|span| span.get_days() < 366) {
            return Err("含首尾最多查询 366 天，请缩短日期范围。");
        }
        Ok(Self { start, end })
    }
}

#[derive(Default)]
pub(super) struct Counts {
    pub total: u64,
    pub submitted: u64,
    pub joined: u64,
    pub wins: u64,
    pub losses: u64,
    pub battery: u64,
}

impl Counts {
    fn add(&mut self, status: &str, battery: u64) -> Result<()> {
        self.total += 1;
        self.submitted += u64::from(SUBMITTED_STATUSES.contains(&status));
        self.joined += u64::from(matches!(status, "joined" | "win" | "lose"));
        self.wins += u64::from(status == "win");
        self.losses += u64::from(status == "lose");
        self.battery = self
            .battery
            .checked_add(battery)
            .ok_or_else(|| anyhow::anyhow!("电池合计超出范围"))?;
        Ok(())
    }
    fn merge_day(&mut self, day: &Counts) {
        // 每个区间都是已经过溢出检查的总计的子集。
        self.total += day.total;
        self.submitted += day.submitted;
        self.joined += day.joined;
        self.wins += day.wins;
        self.losses += day.losses;
        self.battery += day.battery;
    }
    pub fn success_rate(&self) -> String {
        rate(self.joined, self.submitted)
    }
    pub fn win_rate(&self) -> String {
        rate(self.wins, self.wins + self.losses)
    }
}

fn rate(n: u64, total: u64) -> String {
    if total == 0 {
        "—".into()
    } else {
        format!("{:.2}%", n as f64 * 100. / total as f64)
    }
}

pub(super) struct Report {
    pub range: Range,
    pub at: String,
    pub total: Counts,
    pub kinds: BTreeMap<&'static str, Counts>,
    pub accounts: BTreeMap<Option<u64>, Counts>,
    pub results: BTreeMap<&'static str, u64>,
    pub reasons: BTreeMap<&'static str, u64>,
    pub samples: BTreeMap<&'static str, Vec<String>>,
    pub days: BTreeMap<Date, Counts>,
}

pub(super) fn account(uid: Option<u64>) -> String {
    uid.map_or_else(|| "未知账号".into(), |n| format!("UID {n}"))
}

// 说明可能包含服务端回执、目标 UID 等；仅允许固定分类离开查询层。
fn reason(s: &str) -> &'static str {
    // 仅识别引擎、免费策略和本地取消的固定模板。忽略错误链，不在未知文案中搜词猜因。
    let top = s.split_once(": ").map_or(s, |(head, _)| head);
    match top {
        MONITOR_ONLY => "仅监控",
        "奖品名称命中排除关键词" | "奖品名称未命中仅参与关键词" => {
            "关键词筛选"
        }
        "已过滤需要关注的抽奖"
        | "已过滤需要粉丝勋章的抽奖"
        | "已过滤需要大航海的抽奖"
        | "已过滤需要主站等级的抽奖"
        | "已过滤需要粉丝团的红包" => "资格筛选",
        "剩余时间低于参与门槛" => "剩余时间不足",
        "活动已结束" | "抽奖已结束，取消请求" | "已结束或结束时间未知" => {
            "已结束或时间未知"
        }
        "红包详情未确认，未提交，下次发现时复查" | "等待下一轮核实红包详情" | "参与前复核失败" => {
            "详情或复核未确认"
        }
        "需要礼物参与，已跳过"
        | "费用字段非零，已跳过"
        | "红包需要付费，已跳过"
        | "红包费用字段非零，已跳过"
        | "红包需要购买，已跳过"
        | "红包提示需要付费"
        | "红包包含购买条件" => "费用或购买限制",
        "费用字段非零或未知，已跳过" | "红包费用字段非零或未知" | "红包类型不能确认免费" => {
            "未确认免费"
        }
        "需要官方分享，已跳过"
        | "需预约当前挂载的游戏，暂不支持自动参与，已跳过"
        | "参与方式缺失或未知，已跳过"
        | "需要官方分享或领取方式未知"
        | "红包当前不可参与" => "参与方式或可用性",
        "未满足粉丝团资格，已跳过"
        | "资格字段缺失"
        | "未知资格条件"
        | "粉丝团资格未确认或参与条件未知"
        | "粉丝团提示与资格不一致" => "资格限制或未知",
        "关注目标缺失、冲突或为本人" | "自动关注已关闭，取消未发送请求" => {
            "关注限制"
        }
        "监控已暂停"
        | "监控已暂停，取消未发送的请求"
        | "网络或调度中断，取消未发送请求"
        | "房间已移除，取消未发送请求"
        | "未开播红包检查已关闭，取消未发送请求"
        | "房间已下播，取消未发送请求" => "监控或直播状态变化",
        _ => "其他或未记录",
    }
}

fn result_label(status: &str) -> &'static str {
    match status {
        "joined" => "已参与待结果",
        "win" => "中奖",
        "lose" => "未中奖",
        "uncertain" => "参与待确认",
        "rejected" => "参与被拒绝",
        "result_unknown" => "结果未知",
        "found" => "已发现",
        "ended" => "已结束",
        "skipped" => "已跳过（含仅监控）",
        _ => "其他状态",
    }
}

pub(super) fn load(dir: &Path, range: Range) -> Result<Report> {
    aggregate(&database::read_only(dir)?, range, &TimeZone::try_system()?)
}

fn aggregate(db: &Connection, range: Range, zone: &TimeZone) -> Result<Report> {
    let mut report = Report {
        range,
        at: zone
            .to_datetime(Timestamp::now())
            .strftime("%Y-%m-%d %H:%M:%S")
            .to_string(),
        total: Counts::default(),
        kinds: BTreeMap::new(),
        accounts: BTreeMap::new(),
        results: BTreeMap::new(),
        reasons: BTreeMap::new(),
        samples: BTreeMap::new(),
        days: BTreeMap::new(),
    };
    let mut day = range.start;
    while day <= range.end {
        report.days.insert(day, Counts::default());
        day = day.tomorrow()?;
    }
    // 按本地日历取次日零点，不假设一天恒为 86400 秒。日期范围只命中 updated 索引的连续段。
    let start = zone.to_timestamp(range.start.at(0, 0, 0, 0))?.as_second();
    let end = zone.to_timestamp(day.at(0, 0, 0, 0))?.as_second();
    // 同中奖趋势：已迁移库使用 legacy 投影，旧版仅对带电池数的中奖项检查结构化证据。
    let projected: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('lottery_records') WHERE name='legacy')",
        [],
        |r| r.get(0),
    )?;
    let confirmed = if projected {
        "legacy=0"
    } else {
        "json_extract(payload,'$.info.personal_amount') IS NOT NULL"
    };
    let mut stmt = db.prepare(&format!(
        "SELECT updated, uid, kind, status,
        CASE WHEN status='skipped' AND json_valid(payload) THEN
            coalesce(substr(CAST(json_extract(payload,'$.detail') AS TEXT),1,128),'') ELSE '' END,
        CASE WHEN status='win' AND kind='red' AND battery IS NOT NULL THEN
            CASE WHEN {confirmed} THEN battery ELSE 0 END ELSE 0 END, room, lot
        FROM lottery_records WHERE updated>=?1 AND updated<?2 ORDER BY updated DESC,seq",
    ))?;
    let mut rows = stmt.query([start, end])?;
    while let Some(r) = rows.next()? {
        let date = zone.to_datetime(Timestamp::from_second(r.get(0)?)?).date();
        let uid = r
            .get_ref(1)?
            .as_str()?
            .parse::<u64>()
            .ok()
            .filter(|n| *n != 0);
        let kind = match r.get_ref(2)?.as_str()? {
            "red" => "红包",
            "anchor" => "天选",
            _ => "其他类型",
        };
        let status = r.get_ref(3)?.as_str()?;
        let battery = r.get(5)?;
        report.total.add(status, battery)?;
        report.days.entry(date).or_default().add(status, battery)?;
        report.kinds.entry(kind).or_default().add(status, battery)?;
        report
            .accounts
            .entry(uid)
            .or_default()
            .add(status, battery)?;
        *report.results.entry(result_label(status)).or_default() += 1;
        if status == "skipped" {
            let category = reason(r.get_ref(4)?.as_str()?);
            *report.reasons.entry(category).or_default() += 1;
            let examples = report.samples.entry(category).or_default();
            if examples.len() < 5 {
                let id = |i: usize| {
                    r.get_ref(i)
                        .ok()
                        .and_then(|v| v.as_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                        .map_or_else(|| "未知".to_owned(), |n| n.to_string())
                };
                examples.push(format!(
                    "{date} · {} · 房间 {} · {kind} #{}",
                    account(uid),
                    id(6),
                    id(7)
                ));
            }
        }
    }
    Ok(report)
}

impl Report {
    fn csv(&self, mut out: impl Write) -> Result<()> {
        writeln!(out, "\u{feff}本地更新起日,本地更新止日,本地快照时间,维度,分类,记录数,提交或结果证据,确认参与,中奖,未中奖,参与成功率（确认参与/提交或结果证据）,中奖率（中奖/已知开奖结果）,已知所得电池（不含估算）\r")?;
        let prefix = format!("{},{},{}", self.range.start, self.range.end, self.at);
        let mut summary = |group: &str, name: &str, c: &Counts| {
            writeln!(
                out,
                "{prefix},{group},{},{},{},{},{},{},{},{},{}.{:02}\r",
                csv_cell(name),
                c.total,
                c.submitted,
                c.joined,
                c.wins,
                c.losses,
                c.success_rate(),
                c.win_rate(),
                c.battery / 100,
                c.battery % 100
            )
        };
        summary("汇总", "全部账号", &self.total)?;
        for (name, c) in &self.kinds {
            summary("类型", name, c)?;
        }
        for (&uid, c) in &self.accounts {
            summary("账号", &account(uid), c)?;
        }
        for (date, c) in &self.days {
            summary("每日", &date.to_string(), c)?;
        }
        for (label, fmt) in [("每周（周一开始）", "%G-W%V"), ("每月", "%Y-%m")] {
            let mut periods = BTreeMap::<String, Counts>::new();
            for (date, c) in &self.days {
                periods
                    .entry(date.strftime(fmt).to_string())
                    .or_default()
                    .merge_day(c);
            }
            for (period, c) in periods {
                summary(label, &period, &c)?;
            }
        }
        for (group, map) in [("结果", &self.results), ("跳过原因", &self.reasons)] {
            for (name, count) in map {
                writeln!(out, "{prefix},{group},{},{count},,,,,,,\r", csv_cell(name))?;
            }
        }
        out.flush()?;
        Ok(())
    }

    pub fn export(&self, dir: &Path) -> Result<String> {
        let folder = dir.join("exports");
        fs::create_dir_all(&folder)?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!(
            "analytics-{}-{}-{stamp}.csv",
            self.range.start, self.range.end
        );
        let target = folder.join(&name);
        let partial = target.with_extension("partial");
        let file = fs::File::create_new(&partial)?;
        let result = self.csv(BufWriter::new(file)).and_then(|()| {
            database::backups::rename_new(&partial, &target)?;
            Ok(name)
        });
        if result.is_err() {
            let _ = fs::remove_file(&partial);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::{aggregate, Range};
    use anyhow::Result;
    use jiff::{civil::date, tz::TimeZone};
    use rusqlite::Connection;

    #[test]
    fn calendar_presets_include_today_and_cross_years() -> Result<()> {
        let presets = Range::presets(date(2025, 1, 1))?;
        assert_eq!(presets[2].start, date(2024, 10, 4));
        assert_eq!(presets[3].start, date(2025, 1, 1));
        assert_eq!(presets[4].start, date(2024, 12, 1));
        assert_eq!(presets[4].end, date(2024, 12, 31));
        Ok(())
    }

    #[test]
    fn inclusive_limit_and_strict_dates() {
        assert!(Range::parse("2024-01-01", "2024-12-31").is_ok());
        for (a, b) in [
            ("2024-01-01", "2025-01-01"),
            ("2024-03-01", "2024-02-29"),
            ("2023-02-29", "2023-03-01"),
            ("2024-01-01T12:00", "2024-01-01"),
        ] {
            assert!(Range::parse(a, b).is_err());
        }
    }

    #[test]
    fn legacy_snapshot_counts_accounts_statuses_and_exports_only_categories() -> Result<()> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(r#"CREATE TABLE lottery_records(updated INTEGER,uid TEXT,kind TEXT,status TEXT,payload TEXT);
            INSERT INTO lottery_records VALUES
            (0,'7','anchor','joined','{}'),(1,'7','red','win','{}'),(2,'8','red','lose','{}'),
            (3,'8','red','result_unknown','{}'),(4,'8','red','uncertain','{}'),(5,'8','red','rejected','{}'),
            (6,'7','red','skipped','{"detail":"仅监控，自动参与未开启"}'),
            (7,'7','red','skipped','{"detail":"参与前复核失败: 关注 UID 123 回执未知 secret"}'),
            (8,'=secret','secret','secret','{}'),(9,'8','red','skipped','{"detail":"无关的费用与关注文案"}');
            ALTER TABLE lottery_records ADD COLUMN seq INTEGER;
            ALTER TABLE lottery_records ADD COLUMN room TEXT DEFAULT '789';
            ALTER TABLE lottery_records ADD COLUMN lot TEXT DEFAULT '321';
            ALTER TABLE lottery_records ADD COLUMN battery INTEGER;
            UPDATE lottery_records SET payload='{"info":{"personal_amount":{"battery":225}}}', battery=225 WHERE status='win';
            PRAGMA query_only=ON;"#)?;
        let range = Range::parse("1970-01-01", "1970-01-02").unwrap();
        let report = aggregate(&db, range, &TimeZone::UTC)?;
        assert_eq!(
            (
                report.total.total,
                report.total.submitted,
                report.total.joined
            ),
            (10, 6, 3)
        );
        assert_eq!(report.total.success_rate(), "50.00%");
        assert_eq!(report.total.win_rate(), "50.00%");
        assert_eq!(report.kinds["红包"].joined, 2);
        assert_eq!(report.accounts[&Some(7)].wins, 1);
        assert_eq!(report.total.battery, 225);
        assert_eq!(report.days[&range.start].battery, 225);
        assert!(report.samples["详情或复核未确认"][0].contains("房间 789 · 红包 #321"));
        assert_eq!(report.accounts[&Some(8)].losses, 1);
        assert_eq!(report.reasons["仅监控"], 1);
        assert_eq!(report.reasons["其他或未记录"], 1);
        assert_eq!(report.days[&range.end].success_rate(), "—");
        let mut buf = Vec::new();
        report.csv(&mut buf)?;
        let csv = String::from_utf8(buf)?;
        assert!(
            csv.starts_with('\u{feff}')
                && csv.contains("详情或复核未确认")
                && csv.contains("每周（周一开始）,\"1970-W01\",10,6,3,1,1,50.00%,50.00%,2.25")
                && csv.contains("每月,\"1970-01\",10,")
                && csv.contains("1970-01-02\",0,")
        );
        assert!(!csv.contains("secret") && !csv.contains("UID 123"));
        assert!(csv.lines().all(|s| s.split(',').count() == 13));
        Ok(())
    }

    #[test]
    fn local_day_uses_midnight_boundaries_on_dst_transition() -> Result<()> {
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0")?;
        let start = zone
            .to_timestamp(date(2024, 3, 10).at(0, 0, 0, 0))?
            .as_second();
        let db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE lottery_records(updated INTEGER,uid TEXT,kind TEXT,status TEXT,payload TEXT,seq INTEGER PRIMARY KEY,room TEXT,lot TEXT,battery INTEGER DEFAULT 237,legacy INTEGER DEFAULT 1)")?;
        for at in [start - 1, start, start + 23 * 3600 - 1, start + 23 * 3600] {
            db.execute(
                "INSERT INTO lottery_records(updated,uid,kind,status,payload) VALUES(?1,'7','red','win','{}')",
                [at],
            )?;
        }
        let range = Range::parse("2024-03-10", "2024-03-10").unwrap();
        let total = aggregate(&db, range, &zone)?.total;
        assert_eq!(total.wins, 2);
        assert_eq!(total.battery, 0);
        Ok(())
    }
}
