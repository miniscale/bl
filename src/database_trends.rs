//! 本机所有账号共用一份快照。日期边界和电池列沿用历史记录的口径。
use super::{local_days, now, read_only};
use anyhow::{Context, Result};
use jiff::{tz::TimeZone, Timestamp};
use rusqlite::Connection;
use std::path::Path;

// 中奖次数包括所有奖品，电池仅汇总已确认的本人电池与可识别的旧文案估算。
#[derive(Clone, Copy, Default)]
pub(crate) struct Totals {
    pub wins: u64,
    /// 单位均为百分之一电池。已确认的本人所得与旧文案估算互不重叠。
    pub confirmed_battery: u64,
    pub legacy_battery: u64,
    pub legacy_count: u64,
}

// 单个本地日历日的统计，空日也保留以便图表连续展示。
pub(crate) struct Day {
    pub date: String,
    pub totals: Totals,
}

// 三十天快照按今天到过去排列，week/month 分别是最近七天与三十天，均包含今天。
pub(crate) struct Snapshot {
    pub queried_at: String,
    today: i64,
    tomorrow: i64,
    days: Vec<Day>,
    week: Totals,
    month: Totals,
}

impl Snapshot {
    // 时间离开查询当天的本地零点区间即过期，系统时钟回退到前一天也会触发重查。
    pub(crate) fn expired(&self, time: u64) -> bool {
        !(self.today..self.tomorrow).contains(&super::timestamp(time))
    }

    // 直接借用已有日数组切片，不为切换七天/三十天视图重新查询数据库。
    pub(crate) fn period(&self, thirty_days: bool) -> (&[Day], Totals) {
        if thirty_days {
            (&self.days, self.month)
        } else {
            (&self.days[..7], self.week)
        }
    }
}

// 使用系统本地时区和只读主库，读取错误向上抛出，不伪装成零值趋势。
pub(crate) fn load(dir: &Path) -> Result<Snapshot> {
    let mut db = read_only(dir)?;
    let zone = TimeZone::try_system()?;
    aggregate(&mut db, super::timestamp(now()), &zone)
}

// 按记录更新时间归入日历日；同条记录更新后可移动到新日期，不视作额外的一次中奖。
fn aggregate(db: &mut Connection, time: i64, zone: &TimeZone) -> Result<Snapshot> {
    let (today, tomorrow) = local_days(time, 1, zone)?;
    let local = zone.to_datetime(Timestamp::from_second(time)?);
    let mut date = local.date();
    let queried_at = local.strftime("%Y-%m-%d %H:%M:%S").to_string();
    let mut days = Vec::with_capacity(30);
    let mut week = Totals::default();
    let mut month = Totals::default();
    // 复用预编译语句按 (status, updated) 索引读互不重叠的区间。一次事务确保
    // 统计期间刷新过更新时间的同一条中奖记录不会遗漏或重复计入相邻两天。
    let tx = db.transaction()?;
    // 正常库直接读取写事务维护的 legacy 列，避免趋势刷新重复解析中奖记录的完整 JSON。
    // 未经写入入口迁移的旧库仍可只读统计，缺少该列时才沿用旧文案判定。
    let projected: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('lottery_records') WHERE name='legacy')",
        [], |row| row.get(0),
    )?;
    let legacy = if projected { "legacy" } else { "json_extract(payload, '$.info.personal_amount') IS NULL" };
    let mut query = tx.prepare(&format!(
        "SELECT count(*), coalesce(sum(battery) FILTER (WHERE NOT legacy), 0),
            coalesce(sum(battery) FILTER (WHERE legacy), 0), count(*) FILTER (WHERE legacy)
         FROM (SELECT battery, battery IS NOT NULL AND ({legacy}) AS legacy
                FROM lottery_records WHERE status='win' AND updated>=?1 AND updated<?2)"
    ))?;
    let mut end = tomorrow;
    for n in 1..=30 {
        // 用本地日历倒推，不能直接减 86400 秒（夏令时切换）。
        let start = zone.to_timestamp(date.at(0, 0, 0, 0))?.as_second();
        let totals = query.query_row([start, end], |r| {
            Ok(Totals {
                wins: r.get(0)?,
                confirmed_battery: r.get(1)?,
                legacy_battery: r.get(2)?,
                legacy_count: r.get(3)?,
            })
        })?;
        month.wins += totals.wins;
        month.legacy_count += totals.legacy_count;
        month.confirmed_battery = month
            .confirmed_battery
            .checked_add(totals.confirmed_battery)
            .context("电池合计超出范围")?;
        month.legacy_battery = month
            .legacy_battery
            .checked_add(totals.legacy_battery)
            .context("旧记录电池合计超出范围")?;
        if n == 7 {
            week = month;
        }
        days.push(Day {
            date: date.strftime("%m-%d").to_string(),
            totals,
        });
        end = start;
        date = date.yesterday()?;
    }
    drop(query);
    tx.commit()?;
    Ok(Snapshot {
        queried_at,
        today,
        tomorrow,
        days,
        week,
        month,
    })
}

#[cfg(test)]
mod tests {
    // 固定时区和内存库验证跨账号、夏令时、日期边界与旧估算被新证据替换的统计口径。
    use super::{aggregate, local_days, Connection, Result, TimeZone};
    use crate::database::{save, SCHEMA};
    use crate::ledger::Record;
    use crate::lottery_info::{PersonalAmount, PrizeQuality};
    use jiff::civil::date;

    fn win(uid: u64, id: u64, updated: i64) -> Record {
        let mut row = Record {
            uid,
            room: 7,
            kind: "red".into(),
            id,
            title: "红包".into(),
            status: "win".into(),
            detail: "本人获得 2.25 电池，请核对官方到账记录".into(),
            end: 1,
            updated: updated as u64,
            info: Default::default(),
        };
        row.info.prize_quality = PrizeQuality::Amount;
        row.info.personal_amount = Some(PersonalAmount::Battery(225));
        row
    }

    #[test]
    fn trends_share_a_read_only_snapshot_across_accounts_and_periods() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0")?;
        let noon = zone
            .to_timestamp(date(2024, 3, 10).at(12, 0, 0, 0))?
            .as_second();
        let (today, tomorrow) = local_days(noon, 1, &zone)?;
        let (week, _) = local_days(noon, 7, &zone)?;
        let (month, _) = local_days(noon, 30, &zone)?;
        let mut legacy = win(2, 1, today);
        legacy.info.personal_amount = None;
        let mut gift = win(1, 2, today - 1);
        gift.info.personal_amount = Some(PersonalAmount::Gift(1));
        let mut lost = win(1, 3, today);
        lost.status = "lose".into();
        save(
            &mut db,
            &[
                win(1, 1, today),
                legacy,
                gift,
                lost,
                win(1, 4, week),
                win(1, 5, week - 1),
                win(1, 6, month),
                win(1, 7, month - 1),
                win(1, 8, tomorrow),
            ],
        )?;
        db.execute_batch("PRAGMA query_only=ON")?;
        let data = aggregate(&mut db, noon, &zone)?;
        let (days, total) = data.period(false);
        assert_eq!(
            (days.len(), total.wins, total.confirmed_battery),
            (7, 4, 450)
        );
        assert_eq!((total.legacy_count, total.legacy_battery), (1, 225));
        assert_eq!(
            (days[0].totals.wins, days[0].totals.confirmed_battery),
            (2, 225)
        );
        assert_eq!(days[0].totals.legacy_battery, 225);
        assert_eq!(
            (days[1].totals.wins, days[1].totals.confirmed_battery),
            (1, 0)
        );
        assert_eq!(days[2].totals.wins, 0);
        let (days, total) = data.period(true);
        assert_eq!(
            (days.len(), total.wins, total.confirmed_battery),
            (30, 6, 900)
        );
        assert_eq!((total.legacy_count, total.legacy_battery), (1, 225));
        assert_eq!(days[10].date, "02-29");
        assert!(data.expired((today - 1) as u64));
        assert!(!data.expired((tomorrow - 1) as u64));
        assert!(data.expired(tomorrow as u64));
        let next = aggregate(&mut db, tomorrow, &zone)?;
        assert_eq!(next.period(false).0[0].totals.wins, 1);
        Ok(())
    }

    #[test]
    fn trends_replace_estimates_when_winner_evidence_changes() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let mut record = win(1, 1, 1);
        record.info.personal_amount = None;
        record.info.total_price = Some(99999);
        let mut inferred = win(1, 2, 1);
        inferred.info.personal_amount = None;
        inferred.info.prize_quality = PrizeQuality::InferredBattery;
        save(&mut db, &[record.clone(), inferred])?;
        let before = aggregate(&mut db, 1, &TimeZone::UTC)?;
        let total = before.period(false).1;
        assert_eq!(
            (total.wins, total.confirmed_battery, total.legacy_battery),
            (2, 0, 225)
        );

        record.info.personal_amount = Some(PersonalAmount::Battery(1));
        record.updated = 86400;
        save(&mut db, &[record])?;
        let after = aggregate(&mut db, 86400, &TimeZone::UTC)?;
        let (days, total) = after.period(false);
        assert_eq!(
            (
                total.wins,
                total.confirmed_battery,
                total.legacy_count,
                total.legacy_battery
            ),
            (2, 1, 0, 0)
        );
        assert_eq!((days[0].totals.wins, days[1].totals.wins), (1, 1));
        assert_eq!(before.period(true).1.legacy_count, 1);
        Ok(())
    }

    #[test]
    fn trends_keep_empty_days_and_propagate_read_errors() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        let zone = TimeZone::UTC;
        assert!(aggregate(&mut db, 0, &zone).is_err());
        db.execute_batch(SCHEMA)?;
        let empty = aggregate(&mut db, 0, &zone)?;
        assert_eq!(empty.period(true).1.wins, 0);
        assert_eq!(empty.period(false).0[1].date, "12-31");
        Ok(())
    }

    #[test]
    fn maintained_legacy_column_avoids_json_parsing_in_read_only_trends() -> Result<()> {
        use rusqlite::functions::FunctionFlags;
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        let mut legacy = win(2, 1, 1);
        legacy.info.personal_amount = None;
        let mut gift = win(1, 2, 1);
        gift.info.personal_amount = Some(PersonalAmount::Gift(1));
        save(&mut db, &[win(1, 1, 1), legacy, gift])?;
        // 覆盖同名内建函数，任何旧查询路径上的 JSON 解析都会使测试失败。
        db.create_scalar_function("json_extract", 2, FunctionFlags::SQLITE_UTF8, |_| -> rusqlite::Result<i64> {
            Err(rusqlite::Error::UserFunctionError("趋势查询不应解析 JSON".into()))
        })?;
        db.execute_batch("PRAGMA query_only=ON")?;
        let total = aggregate(&mut db, 1, &TimeZone::UTC)?.period(false).1;
        assert_eq!((total.wins, total.confirmed_battery, total.legacy_battery, total.legacy_count), (3, 225, 225, 1));
        Ok(())
    }

    #[test]
    fn unmigrated_legacy_database_stays_read_only_and_keeps_estimate_semantics() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch("CREATE TABLE lottery_records(status TEXT, updated INTEGER, battery INTEGER, payload TEXT);
            INSERT INTO lottery_records VALUES
            ('win',1,225,'{\"info\":{\"personal_amount\":{\"Battery\":225}}}'),
            ('win',1,105,'{\"info\":{}}'),('win',1,NULL,'{\"info\":{}}'),
            ('lose',1,999,'{\"info\":{}}'); PRAGMA query_only=ON;")?;
        let schema: i64 = db.query_row("PRAGMA schema_version", [], |r| r.get(0))?;
        let total = aggregate(&mut db, 1, &TimeZone::UTC)?.period(true).1;
        assert_eq!((total.wins, total.confirmed_battery, total.legacy_battery, total.legacy_count), (3, 225, 105, 1));
        assert_eq!(db.query_row("PRAGMA schema_version", [], |r| r.get::<_, i64>(0))?, schema);
        Ok(())
    }
}
