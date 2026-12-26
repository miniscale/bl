//! 本机跟进不修改中奖结果、时间或操作日志。打开主库沿用共享校验与迁移，首次保存时才创建跟进附表。
use super::{open_existing, read_only, Record};
use anyhow::{ensure, Result};
use rusqlite::{params, Connection, TransactionBehavior};
use std::path::Path;

pub(crate) const PAGE_SIZE: usize = 12;
pub(crate) fn eligible(record: &Record) -> bool {
    record.kind == "anchor" && record.status == "win"
}

const CLAIMABLE: &str = "r.status='win' AND r.kind='anchor'";
const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS lottery_claims(
    uid TEXT NOT NULL, room TEXT NOT NULL, kind TEXT NOT NULL, lot TEXT NOT NULL,
    stage INTEGER NOT NULL CHECK(stage BETWEEN 0 AND 3), note TEXT NOT NULL,
    PRIMARY KEY(uid,room,kind,lot)) WITHOUT ROWID";

pub(crate) fn ensure_schema(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    Ok(())
}

// 本机跟进进度使用固定整数存储，与抽奖本身的 win/lose 等结果状态独立。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(i64)]
pub(crate) enum Stage {
    #[default]
    Pending = 0,
    Waiting = 1,
    Done = 2,
    Ignored = 3,
}

impl Stage {
    pub(crate) const ALL: [Self; 4] = [Self::Pending, Self::Waiting, Self::Done, Self::Ignored];

    fn decode(code: i64) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|s| *s as i64 == code)
            .ok_or_else(|| anyhow::anyhow!("无法识别中奖跟进状态"))
    }
}

// 只包含用户填写的进度与单行备注，不承载真实兑奖或平台写入操作。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Claim {
    pub stage: Stage,
    pub note: String,
}

impl Claim {
    pub(crate) fn validate(&self) -> Result<()> {
        Self::validate_note(&self.note)
    }

    // 按 Unicode 标量计数限制两百字，拒绝控制字符及 Unicode 行分隔符。
    pub(crate) fn validate_note(note: &str) -> Result<()> {
        ensure!(note.chars().nth(200).is_none(), "备注最多 200 个字");
        ensure!(
            !note.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
            "备注请使用单行文字"
        );
        Ok(())
    }
}

// 编辑弹窗保留打开时的完整身份、记录序号和旧跟进值，提交时用于检测过时草稿。
#[derive(Clone)]
pub(crate) struct Entry {
    // 仅供界面区分多账号的同场记录，不展示 UID，也不按此序号保存。
    pub seq: i64,
    pub record: Record,
    pub claim: Claim,
}

// 每页十二条的只读结果，page 已按筛选后的总数夹回有效范围。
pub(crate) struct ClaimPage {
    pub rows: Vec<Entry>,
    pub total: usize,
    pub page: usize,
}

fn has_table(db: &Connection) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lottery_claims')",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn list(dir: &Path, filter: Option<Stage>, page: usize) -> Result<ClaimPage> {
    read_page(&read_only(dir)?, filter, page)
}

// 没有附表或某条跟进记录时按待处理、空备注参与筛选，首次浏览不创建附表。
fn query_parts(db: &Connection) -> Result<(String, String, &'static str)> {
    let (join, stage, note) = if has_table(db)? {
        (
            "LEFT JOIN lottery_claims c USING(uid,room,kind,lot)",
            "coalesce(c.stage,0)",
            "coalesce(c.note,'')",
        )
    } else {
        ("", "0", "''")
    };
    let select = format!("SELECT r.payload,{stage},{note},r.uid,r.room,r.kind,r.lot,r.seq");
    let from = format!("FROM lottery_records r {join} WHERE {CLAIMABLE}");
    Ok((select, from, stage))
}

// 提醒只取同一快照中的计数，不读取、排序或反序列化中奖正文。
pub(crate) fn reminder_counts(dir: &Path) -> Result<(usize, usize)> {
    count_open(&read_only(dir)?)
}

fn count_open(db: &Connection) -> Result<(usize, usize)> {
    let tx = db.unchecked_transaction()?;
    let (_, from, stage) = query_parts(&tx)?;
    let totals = tx.query_row(
        &format!("SELECT count(CASE WHEN {stage}=?1 THEN 1 END), count(CASE WHEN {stage}=?2 THEN 1 END) {from}"),
        [Stage::Pending as i64, Stage::Waiting as i64],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    tx.commit()?;
    Ok(totals)
}

fn read_page(db: &Connection, filter: Option<Stage>, page: usize) -> Result<ClaimPage> {
    // 总数、页码修正和记录使用同一快照。没有跟进记录的中奖也必须参与筛选。
    let tx = db.unchecked_transaction()?;
    let (select, from, stage) = query_parts(&tx)?;
    let from = format!("{from} AND (?1 IS NULL OR {stage}=?1)");
    let code = filter.map(|s| s as i64);
    // 全部进度下每条中奖恰好对应一行，直接用状态索引计数，不逐条查跟进附表。
    let total: usize = if let Some(code) = code {
        tx.query_row(&format!("SELECT count(*) {from}"), [code], |row| row.get(0))?
    } else {
        tx.query_row(
            &format!("SELECT count(*) FROM lottery_records r WHERE {CLAIMABLE}"),
            [],
            |row| row.get(0),
        )?
    };
    let page = page.min(total.saturating_sub(1) / PAGE_SIZE);
    let mut stmt = tx.prepare(&format!(
        "{select} {from} ORDER BY r.updated DESC,r.seq LIMIT ?2 OFFSET ?3"
    ))?;
    let mut rows = stmt.query(params![code, PAGE_SIZE, page * PAGE_SIZE])?;
    let mut entries = Vec::with_capacity(PAGE_SIZE);
    while let Some(row) = rows.next()? {
        entries.push(read_entry(row)?);
    }
    Ok(ClaimPage {
        rows: entries,
        total,
        page,
    })
}

// 读回时同时复核中奖状态和四段身份，避免索引与 payload 不一致的记录进入编辑。
fn read_entry(row: &rusqlite::Row<'_>) -> Result<Entry> {
    let record: Record = serde_json::from_str(row.get_ref(0)?.as_str()?)?;
    ensure!(
        eligible(&record)
            && record.uid.to_string() == row.get_ref(3)?.as_str()?
            && record.room.to_string() == row.get_ref(4)?.as_str()?
            && record.kind == row.get_ref(5)?.as_str()?
            && record.id.to_string() == row.get_ref(6)?.as_str()?,
        "中奖记录与索引不一致"
    );
    // 读取旧库或恢复的备份时也检查备注，避免单行输入框悄悄改写异常内容。
    let note = row.get_ref(2)?.as_str()?;
    Claim::validate_note(note)?;
    let claim = Claim {
        stage: Stage::decode(row.get(1)?)?,
        note: note.to_owned(),
    };
    Ok(Entry {
        seq: row.get(7)?,
        record,
        claim,
    })
}

// 点击通知或单条入口以完整活动键查当前中奖记录，不依赖已显示页面的旧快照。
pub(crate) fn single(dir: &Path, record: &Record) -> Result<Entry> {
    let db = read_only(dir)?;
    let tx = db.unchecked_transaction()?;
    current(&tx, record)
}

fn current(db: &Connection, key: &Record) -> Result<Entry> {
    let (select, from, _) = query_parts(db)?;
    let mut stmt = db.prepare(&format!(
        "{select} {from} AND r.uid=? AND r.room=? AND r.kind=? AND r.lot=?"
    ))?;
    let mut rows = stmt.query(params![
        key.uid.to_string(),
        key.room.to_string(),
        key.kind,
        key.id.to_string()
    ])?;
    let row = rows
        .next()?
        .ok_or_else(|| anyhow::anyhow!("该中奖记录已变化，请刷新后重试"))?;
    read_entry(row)
}

pub(crate) fn save(dir: &Path, original: &Entry, draft: &Claim) -> Result<()> {
    // 只允许写入已有且通过来源校验的主库，避免为失效的弹窗重建空库。
    let mut db = open_existing(dir)?;
    write(&mut db, original, draft)
}

// 立即取得写锁后复查记录序号和旧跟进值；同一草稿重试幂等，其他并发改动须重新打开。
fn write(db: &mut Connection, original: &Entry, draft: &Claim) -> Result<()> {
    draft.validate()?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let key = &original.record;
    let latest = current(&tx, key)?;
    ensure!(latest.seq == original.seq, "中奖记录已变化，请刷新后重试");
    // 上次提交已落盘但界面未收到结果时，重试同一份草稿无需再次写入。
    if latest.claim == *draft {
        tx.commit()?;
        return Ok(());
    }
    ensure!(
        latest.claim == original.claim,
        "跟进已变化，请复制备注并重新打开"
    );
    ensure_schema(&tx)?;
    let changed = tx.execute(
        "INSERT INTO lottery_claims(uid,room,kind,lot,stage,note) VALUES(?,?,?,?,?,?)
         ON CONFLICT(uid,room,kind,lot) DO UPDATE SET stage=excluded.stage,note=excluded.note",
        params![
            key.uid.to_string(),
            key.room.to_string(),
            key.kind,
            key.id.to_string(),
            draft.stage as i64,
            draft.note
        ],
    )?;
    ensure!(changed == 1, "跟进未保存");
    super::sync::record_claim_edit(&tx, key, draft)?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    // 使用内存库和临时目录覆盖旧库默认值、失败回滚、账号隔离与过时草稿拒绝。
    use super::{
        current, has_table, read_page, save as save_claim, write, Claim, Connection, Record, Result,
        Stage, PAGE_SIZE,
    };
    use crate::database::{open, save, tests::Sandbox, verify, SCHEMA};

    fn database(records: &[Record]) -> Result<Connection> {
        let mut db = Connection::open_in_memory()?;
        db.execute_batch(SCHEMA)?;
        save(&mut db, records)?;
        Ok(db)
    }

    fn win(id: u64) -> Record {
        Record {
            uid: u64::MAX,
            room: u64::MAX,
            kind: "anchor".into(),
            id,
            title: "奖品".into(),
            status: "win".into(),
            detail: String::new(),
            end: 1,
            updated: 2,
            info: Default::default(),
        }
    }

    #[test]
    fn reminder_totals_support_old_and_current_databases() -> Result<()> {
        let db = database(&[win(1), win(2), win(3), Record { kind: "red".into(), ..win(4) }])?;
        assert_eq!(super::count_open(&db)?, (3, 0));
        assert!(!has_table(&db)?);
        super::ensure_schema(&db)?;
        db.execute_batch("INSERT INTO lottery_claims SELECT uid,room,kind,lot,1,'' FROM lottery_records WHERE lot='2';
            INSERT INTO lottery_claims SELECT uid,room,kind,lot,2,'' FROM lottery_records WHERE lot='3';")?;
        assert_eq!(super::count_open(&db)?, (1, 1));
        Ok(())
    }

    #[test]
    fn old_db_pages_include_only_wins_and_clamp_after_processing() -> Result<()> {
        let mut rows: Vec<_> = (0..=PAGE_SIZE as u64).map(win).collect();
        rows.push(Record { kind: "red".into(), ..win(0) });
        rows.push(Record {
            status: "lose".into(),
            ..win(99)
        });
        let mut db = database(&rows)?;
        let last = read_page(&db, Some(Stage::Pending), usize::MAX)?;
        assert_eq!(
            (last.page, last.total, last.rows.len()),
            (1, PAGE_SIZE + 1, 1)
        );
        assert_eq!(last.rows[0].record.id, PAGE_SIZE as u64);
        assert_eq!(read_page(&db, Some(Stage::Done), 0)?.total, 0);
        assert!(!has_table(&db)?);
        write(
            &mut db,
            &last.rows[0],
            &Claim {
                stage: Stage::Done,
                note: "已到账".into(),
            },
        )?;
        let pending = read_page(&db, Some(Stage::Pending), 1)?;
        assert_eq!((pending.page, pending.total), (0, PAGE_SIZE));
        assert_eq!(read_page(&db, None, 0)?.total, PAGE_SIZE + 1);
        assert_eq!(
            read_page(&db, Some(Stage::Done), 0)?.rows[0].claim.note,
            "已到账"
        );
        verify(&db)
    }

    #[test]
    fn legacy_red_claim_is_preserved_but_not_listed() -> Result<()> {
        let red = Record { kind: "red".into(), ..win(7) };
        let db = database(&[red, win(7)])?;
        super::ensure_schema(&db)?;
        db.execute_batch("INSERT INTO lottery_claims SELECT uid,room,kind,lot,1,'旧备注'
                          FROM lottery_records WHERE kind='red'")?;
        let all = read_page(&db, None, 0)?;
        assert_eq!((all.total, all.rows.len()), (1, 1));
        assert_eq!(all.rows[0].record.kind, "anchor");
        assert_eq!(all.rows[0].claim, Claim::default());
        assert_eq!(read_page(&db, Some(Stage::Waiting), 0)?.total, 0);
        let note: String = db.query_row("SELECT note FROM lottery_claims", [], |r| r.get(0))?;
        assert_eq!(note, "旧备注");
        Ok(())
    }

    #[test]
    fn retry_after_failed_write_is_idempotent_and_keeps_accounts_separate() -> Result<()> {
        let first = win(7);
        let second = Record {
            uid: 2,
            ..first.clone()
        };
        let mut db = database(&[first.clone(), second.clone()])?;
        let original = current(&db, &first)?;
        write(&mut db, &original, &Claim::default())?;
        assert!(!has_table(&db)?);

        let other = current(&db, &second)?;
        let other_draft = Claim {
            stage: Stage::Done,
            note: "另一账号已到账".into(),
        };
        write(&mut db, &other, &other_draft)?;
        let mixed = read_page(&db, None, usize::MAX)?;
        assert_eq!((mixed.total, mixed.page, mixed.rows.len()), (2, 0, 2));
        assert_eq!(mixed.rows[0].claim, Claim::default());
        assert_eq!(mixed.rows[1].claim, other_draft);
        assert_eq!(read_page(&db, Some(Stage::Done), 0)?.total, 1);
        let draft = Claim {
            stage: Stage::Waiting,
            note: "📦收".repeat(100),
        };
        db.execute_batch(
            "CREATE TEMP TRIGGER fail_claim AFTER INSERT ON lottery_claims
            BEGIN SELECT RAISE(ABORT, '模拟写入失败'); END;",
        )?;
        assert!(write(&mut db, &original, &draft).is_err());
        assert_eq!(current(&db, &first)?.claim, Claim::default());
        db.execute_batch("DROP TRIGGER fail_claim")?;
        write(&mut db, &original, &draft)?;
        let changes = db.total_changes();
        write(&mut db, &original, &draft)?;
        assert_eq!(db.total_changes(), changes);
        assert!(write(&mut db, &original, &other_draft).is_err());
        let list = read_page(&db, None, 0)?;
        assert_eq!(list.total, 2);
        assert_eq!(list.rows[0].claim, draft);
        assert_eq!(list.rows[1].claim, other_draft);
        assert_eq!(current(&db, &first)?.claim, draft);
        assert_eq!(current(&db, &second)?.claim, other_draft);
        Ok(())
    }

    #[test]
    fn save_opens_only_existing_writable_database() -> Result<()> {
        let dir = Sandbox::new();
        let record = win(7);
        {
            let mut db = open(&dir.0)?;
            save(&mut db, std::slice::from_ref(&record))?;
        }
        let original = {
            let db = open(&dir.0)?;
            current(&db, &record)?
        };
        let draft = Claim {
            stage: Stage::Done,
            note: "已到账".into(),
        };
        save_claim(&dir.0, &original, &draft)?;
        let db = open(&dir.0)?;
        assert_eq!(current(&db, &record)?.claim, draft);
        drop(db);

        let missing = Sandbox::new();
        let error = save_claim(&missing.0, &original, &draft).unwrap_err();
        assert!(format!("{error:#}").contains("无法打开参与数据库"));
        assert!(!missing.0.join("data.db").exists(), "跟进保存不能新建空主库");
        Ok(())
    }

    #[test]
    fn malformed_stored_notes_are_rejected_before_editing() -> Result<()> {
        let key = win(3);
        let mut db = database(std::slice::from_ref(&key))?;
        let original = current(&db, &key)?;
        write(
            &mut db,
            &original,
            &Claim {
                stage: Stage::Done,
                note: String::new(),
            },
        )?;
        for bad in ["换\n行".into(), "分\u{2028}行".into(), "字".repeat(201)] {
            db.execute("UPDATE lottery_claims SET note=?", [bad])?;
            assert!(current(&db, &key).is_err());
            assert!(read_page(&db, None, 0).is_err());
        }
        Ok(())
    }

    #[test]
    fn note_validation_keeps_unicode_scalar_and_single_line_boundaries() -> Result<()> {
        for note in ["a".repeat(199), "a".repeat(200), "🧪".repeat(200)] {
            Claim { stage: Stage::Done, note }.validate()?;
        }
        for note in [
            "a".repeat(201),
            "a\0b".into(),
            "a\u{001f}b".into(),
            "a\u{2028}b".into(),
            "a\u{2029}b".into(),
        ] {
            assert!(Claim { stage: Stage::Done, note }.validate().is_err());
        }
        Ok(())
    }

    #[test]
    fn exact_keys_survive_ledger_updates_and_stale_drafts_cannot_overwrite() -> Result<()> {
        let key = win(u64::MAX);
        let rows = [
            key.clone(),
            Record {
                uid: 1,
                ..key.clone()
            },
            Record {
                room: 1,
                ..key.clone()
            },
            Record {
                kind: "red".into(),
                ..key.clone()
            },
            win(1),
        ];
        let mut db = database(&rows)?;
        let old = current(&db, &key)?;
        let draft = Claim {
            stage: Stage::Waiting,
            note: "核对 '编号'".into(),
        };
        write(&mut db, &old, &draft)?;
        assert_eq!(read_page(&db, Some(Stage::Waiting), 0)?.total, 1);
        for other in &rows[1..] {
            if other.kind == "red" {
                assert!(!super::eligible(other));
                assert!(current(&db, other).is_err());
                let mut stale = old.clone();
                stale.record = other.clone();
                assert!(write(&mut db, &stale, &draft).is_err());
            } else {
                assert_eq!(current(&db, other)?.claim, Claim::default());
            }
        }
        assert!(write(&mut db, &old, &Claim::default()).is_err());
        save(
            &mut db,
            &[Record {
                updated: 99,
                ..key.clone()
            }],
        )?;
        let latest = current(&db, &key)?;
        assert_eq!(latest.claim, draft);
        assert!(write(
            &mut db,
            &latest,
            &Claim {
                note: "字".repeat(201),
                ..draft.clone()
            }
        )
        .is_err());
        assert_eq!(current(&db, &key)?.claim, draft);
        write(&mut db, &latest, &Claim::default())?;
        assert_eq!(read_page(&db, Some(Stage::Pending), 0)?.total, rows.len() - 1);
        save(
            &mut db,
            &[Record {
                status: "lose".into(),
                ..key
            }],
        )?;
        assert!(write(&mut db, &old, &draft).is_err());
        Ok(())
    }
}
