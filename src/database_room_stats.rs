//! 直播间详情：同一只读快照内按房间汇总全部账号，只保存最近 30 个本地日的趋势。
use super::{local_days, read_only, sync, timestamp};
use anyhow::{ensure, Result};
use jiff::{tz::TimeZone, Timestamp};
use rusqlite::{params, Connection};
use std::path::Path;

#[derive(Clone, Debug, Default)]
pub(crate) struct Stats {
    pub(crate) starts: usize,
    pub(crate) total: usize,
    pub(crate) participated: usize,
    pub(crate) wins: usize,
    pub(crate) battery: u64,
    pub(crate) legacy: usize,
    pub(crate) latest_win: Option<u64>,
    pub(crate) days: Vec<Day>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Day {
    pub(crate) date: String,
    pub(crate) starts: usize,
    pub(crate) total: usize,
    pub(crate) red: usize,
    pub(crate) anchor: usize,
    pub(crate) participated: usize,
    pub(crate) wins: usize,
    pub(crate) losses: usize,
}

pub(crate) fn load(dir: &Path, room: u64, anchor: Option<u64>, now: u64) -> Result<Stats> {
    ensure!(
        room > 0 && anchor != Some(0),
        "房间统计缺少有效房间或主播身份"
    );
    let mut db = read_only(dir)?;
    aggregate(
        &mut db,
        room,
        anchor,
        timestamp(now),
        &TimeZone::try_system()?,
    )
}

fn aggregate(
    db: &mut Connection,
    room: u64,
    anchor: Option<u64>,
    now: i64,
    zone: &TimeZone,
) -> Result<Stats> {
    let mut stats = Stats::default();
    let mut boundaries = Vec::with_capacity(30);
    for n in (1..=30).rev() {
        let (start, _) = local_days(now, n, zone)?;
        boundaries.push(start);
        let local = zone.to_datetime(Timestamp::from_second(start)?);
        stats.days.push(Day {
            date: local.strftime("%m-%d").to_string(),
            ..Day::default()
        });
    }
    // 两个查询均限制在 [首日零点, 快照秒]，按实际本地零点分桶，兼容夏令时。
    let index = |at: i64| boundaries.partition_point(|&start| start <= at) - 1;
    let room = room.to_string();
    let tx = db.transaction()?;
    // 沿用历史页投影；不读取 payload。参与及中奖率与统计分析页口径一致。
    (
        stats.total,
        stats.participated,
        stats.wins,
        stats.battery,
        stats.legacy,
        stats.latest_win,
    ) = tx.query_row(
        "SELECT count(*), count(*) FILTER (WHERE status IN ('joined','win','lose')),
         count(*) FILTER (WHERE status='win'), coalesce(sum(battery),0),
         count(*) FILTER (WHERE battery IS NOT NULL AND legacy=1),
         max(updated) FILTER (WHERE status='win' AND updated>0)
         FROM lottery_search WHERE room=?1",
        [&room],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
            ))
        },
    )?;
    {
        let mut query = tx.prepare("SELECT updated,kind,status FROM lottery_search WHERE room=?1 AND updated BETWEEN ?2 AND ?3")?;
        let mut rows = query.query(params![room, boundaries[0], now])?;
        while let Some(r) = rows.next()? {
            let day = &mut stats.days[index(r.get(0)?)];
            day.total += 1;
            match r.get_ref(1)?.as_str()? {
                "red" => day.red += 1,
                "anchor" => day.anchor += 1,
                _ => (),
            }
            let status = r.get_ref(2)?.as_str()?;
            day.participated += usize::from(matches!(status, "joined" | "win" | "lose"));
            day.wins += usize::from(status == "win");
            day.losses += usize::from(status == "lose");
        }
    }
    // 旧库没有事件表时，不能从最近一次开播时间反推场次。
    if sync::table(&tx, "stream_events")? {
        let mut query = tx.prepare("SELECT observed_at FROM stream_events WHERE room=?1 AND observed_at BETWEEN ?2 AND ?3 AND live=1 AND (?4 IS NULL OR anchor=?4)")?;
        let mut rows = query.query(params![
            room,
            boundaries[0],
            now,
            anchor.map(|v| v.to_string())
        ])?;
        while let Some(r) = rows.next()? {
            stats.days[index(r.get(0)?)].starts += 1;
        }
    }
    tx.commit()?;
    stats.starts = stats.days.iter().rev().take(7).map(|day| day.starts).sum();
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::{ensure_stream_events, SCHEMA};

    #[test]
    fn calendar_windows_and_all_time_room_totals_are_distinct() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        ensure_stream_events(&db)?;
        let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0")?;
        let now = zone
            .to_timestamp(jiff::civil::date(2024, 3, 12).at(12, 0, 0, 0))?
            .as_second();
        let week = local_days(now, 7, &zone)?.0;
        let month = local_days(now, 30, &zone)?.0;
        for (room, anchor, live, at) in [
            (7, 9, true, week - 1),
            (7, 9, true, week),
            (7, 9, false, now),
            (7, 8, true, now),
            (8, 9, true, now),
            (7, 9, true, now + 1),
        ] {
            db.execute(
                "INSERT INTO stream_events(room,anchor,live,observed_at) VALUES(?,?,?,?)",
                params![room, anchor, live, at],
            )?;
        }
        for (room, kind, status, at, amount, legacy) in [
            (7, "red", "win", month - 1, Some(100), 1),
            (7, "anchor", "lose", month, None, 0),
            (7, "red", "joined", week, None, 0),
            (7, "old", "found", now, None, 0),
            (7, "red", "win", now, Some(25), 0),
            (8, "red", "win", now, Some(999), 0),
        ] {
            db.execute("INSERT INTO lottery_search(room,lot,title,host,awards,detail,derived,kind,status,updated,ends,battery,legacy) VALUES(?,'1','','','','','',?,?,?,0,?,?)",params![room,kind,status,at,amount,legacy])?;
        }
        let stats = aggregate(&mut db, 7, Some(9), now, &zone)?;
        assert_eq!(
            (
                stats.total,
                stats.participated,
                stats.wins,
                stats.battery,
                stats.legacy
            ),
            (5, 4, 2, 125, 1)
        );
        assert_eq!(stats.latest_win, Some(now as u64));
        assert_eq!(stats.days.len(), 30);
        assert_eq!(stats.starts, 1);
        assert_eq!(stats.days[0].losses, 1);
        assert_eq!(stats.days[23].participated, 1);
        assert_eq!(stats.days[29].total, 2);
        assert_eq!(stats.days[29].red, 1);
        assert_eq!(aggregate(&mut db, 7, None, now, &zone)?.starts, 2);
        db.execute_batch("DROP TABLE stream_events")?;
        assert_eq!(aggregate(&mut db, 7, None, now, &zone)?.starts, 0);
        Ok(())
    }
}
