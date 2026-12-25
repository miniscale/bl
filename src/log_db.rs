//! 独立日志库。连接仅供归档线程使用，不访问参与账本。
use crate::{
    csv_export::csv_cell,
    log_archive::{Deleted, Filter, Page, Row, CATEGORIES},
    model::Config,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{functions::FunctionFlags, params, params_from_iter, types::Value, Connection, OptionalExtension, TransactionBehavior};
use std::{
    fs::{self, File},
    io::{BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const MIB: u64 = 1024 * 1024;
// 同一数字生成迁移目标和打包标记；标记用于运行时错误，避免发布优化移除。
macro_rules! log_schema {
    ($version:literal) => {
        const LOG_SCHEMA_VERSION: i64 = $version;
        const LOG_SCHEMA_MARKER: &str = concat!("BILI_LOG_SCHEMA=", stringify!($version), ";");
    };
}
log_schema!(4);
// (run,id) 是同次运行内的合并键；seq 使用单调增长的数据库序号，不能拿行编号代替删除边界。
// 时间与类别索引服务范围检索，run 索引用于仅查看上次非空运行的历史。
const SCHEMA: &str = "
CREATE TABLE log_state (run INTEGER NOT NULL);
INSERT INTO log_state VALUES (0);
CREATE TABLE logs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT, run INTEGER NOT NULL, id INTEGER NOT NULL,
    at INTEGER NOT NULL, category TEXT NOT NULL, line TEXT NOT NULL,
    UNIQUE(run,id)
);
CREATE INDEX logs_time ON logs(at,seq);
CREATE INDEX logs_category ON logs(category,at,seq);
CREATE INDEX logs_run ON logs(run,at,seq);
PRAGMA application_id=1112297287;
PRAGMA user_version=1;";
// 新库和旧库共用这一升级步骤。旧摘要没有结构化请求编号，升级时保留空值，不从文案推断关联。
const RESPONSE_SCHEMA: &str = "
ALTER TABLE logs ADD COLUMN request_id INTEGER;
ALTER TABLE logs ADD COLUMN response TEXT;
CREATE INDEX logs_response ON logs(run,request_id) WHERE response IS NOT NULL;
PRAGMA user_version=2;";
// 单列保存 logs_fold(line) 的 trigram 索引：关键词含 ASCII 字母时查折叠文本；不含 ASCII 字母时，
// 折叠只会改变 ASCII 字母，不改变该关键词的命中集合，两种语义共用同一索引。NUL 换成哨兵，
// 避免 FTS5 跳过 NUL 后把原本被 NUL 隔开的字符拼成误命中；含 NUL/哨兵的关键词回退 instr。
// FTS 只保留索引，不另存原文；触发器同时维护索引行和全库计数，查询展示仍读取 logs。
const SEARCH_SCHEMA: &str = "
CREATE VIRTUAL TABLE logs_fts USING fts5(folded, content='', contentless_delete=1,
    tokenize='trigram case_sensitive 1 remove_diacritics 0');
CREATE TABLE log_stats(singleton INTEGER PRIMARY KEY CHECK(singleton=1), rows INTEGER NOT NULL);
INSERT INTO log_stats(singleton,rows) SELECT 1,count(*) FROM logs;
INSERT INTO logs_fts(rowid,folded) SELECT seq,logs_fold(line) FROM logs;
CREATE TRIGGER logs_fts_insert AFTER INSERT ON logs BEGIN
    INSERT INTO logs_fts(rowid,folded) VALUES(new.seq,logs_fold(new.line));
    UPDATE log_stats SET rows=rows+1 WHERE singleton=1;
END;
CREATE TRIGGER logs_fts_delete AFTER DELETE ON logs BEGIN
    DELETE FROM logs_fts WHERE rowid=old.seq;
    UPDATE log_stats SET rows=rows-1 WHERE singleton=1;
END;
CREATE TRIGGER logs_fts_update AFTER UPDATE OF line,seq ON logs BEGIN
    DELETE FROM logs_fts WHERE rowid=old.seq;
    INSERT INTO logs_fts(rowid,folded) VALUES(new.seq,logs_fold(new.line));
END;
PRAGMA user_version=3;";
// Safe request templates contain only an allowlisted endpoint/header set and redacted field placeholders.
// Old history remains readable; request templates are absent for records written by earlier versions.
const REQUEST_TEMPLATE_SCHEMA: &str = "
ALTER TABLE logs ADD COLUMN request_template TEXT;
PRAGMA user_version=4;";
// Also installed on existing v4 databases, without changing their schema version.
const REQUEST_TEMPLATE_INDEX: &str = "
CREATE INDEX IF NOT EXISTS logs_template ON logs(run,request_id,seq)
WHERE request_template IS NOT NULL AND request_template<>'';";
const REQUEST_TEMPLATE_QUERY: &str = "SELECT CASE
    WHEN selected.request_id IS NULL THEN NULLIF(selected.request_template,'')
    ELSE (
        SELECT associated.request_template FROM logs AS associated
        WHERE associated.run=selected.run AND associated.request_id=selected.request_id
          AND associated.request_template IS NOT NULL AND associated.request_template<>''
        ORDER BY associated.seq ASC LIMIT 1
    )
END
FROM logs AS selected WHERE selected.seq=?";
const ORDER: &str = "ORDER BY at DESC, seq DESC";

// 每次打开分配新的 run，并固定 previous 为打开时最后一个有日志的运行；空启动不会遮住旧历史。
pub struct LogDb {
    db: Connection,
    dir: PathBuf,
    run: i64,
    previous: i64,
    last_page: Option<PageCursor>,
}

#[cfg(test)]
mod request_template_tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Result<Self> {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "bili-log-template-{}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); }
    }

    fn request_row(id: u64, timestamp: i64, request_id: Option<u64>, template: Option<&str>) -> Row {
        Row {
            id,
            timestamp,
            category: "网络".into(),
            line: format!("phase-{id}"),
            request_id,
            request_template: template.map(str::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn template_reads_across_same_request_stages_but_not_runs_or_unlinked_rows() -> Result<()> {
        let dir = TempDir::new()?;
        let mut first = LogDb::open(&dir.0)?;
        first.write(&[
            request_row(1, 1, Some(77), None),
            request_row(2, 2, Some(77), Some("safe template for request 77")),
            request_row(3, 3, Some(88), None),
            request_row(4, 4, None, Some("standalone template")),
            request_row(5, 5, None, None),
        ])?;
        let page = first.query(&Filter::default(), 0, 10)?;
        let phase_one = page.rows.iter().find(|row| row.id == 1).unwrap().seq;
        let unrelated = page.rows.iter().find(|row| row.id == 3).unwrap().seq;
        let standalone = page.rows.iter().find(|row| row.id == 4).unwrap().seq;
        let unlinked_empty = page.rows.iter().find(|row| row.id == 5).unwrap().seq;
        assert_eq!(first.request_template(phase_one)?.as_deref(), Some("safe template for request 77"));
        assert_eq!(first.request_template(unrelated)?, None);
        assert_eq!(first.request_template(standalone)?.as_deref(), Some("standalone template"));
        assert_eq!(first.request_template(unlinked_empty)?, None);
        drop(first);

        let mut second = LogDb::open(&dir.0)?;
        second.write(&[request_row(1, 6, Some(77), None)])?;
        let current = second.query(&Filter::default(), 0, 10)?;
        let current_phase = current.rows.iter().find(|row| row.id == 1).unwrap().seq;
        assert_eq!(second.request_template(current_phase)?, None);
        assert_eq!(second.request_template(phase_one)?.as_deref(), Some("safe template for request 77"));
        Ok(())
    }

    // EXPLAIN uses the production query and this project's bundled rusqlite, not system SQLite.
    fn assert_template_plan(db: &LogDb) -> Result<()> {
        let mut stmt = db.db.prepare(&format!("EXPLAIN QUERY PLAN {REQUEST_TEMPLATE_QUERY}"))?;
        let plan = stmt.query_map([1_i64], |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(plan.iter().any(|line| line.contains("SEARCH associated USING INDEX logs_template")), "{plan:?}");
        assert!(!plan.iter().any(|line| line.contains("TEMP B-TREE")), "{plan:?}");
        Ok(())
    }

    #[test]
    fn template_index_is_used_and_backfilled_on_existing_v4_reopen() -> Result<()> {
        let dir = TempDir::new()?;
        let mut db = LogDb::open(&dir.0)?;
        assert_template_plan(&db)?;
        db.write(&[
            request_row(1, 1, Some(77), None),
            request_row(2, 2, Some(77), Some("")),
            request_row(3, 3, Some(77), Some("earliest")),
            request_row(4, 4, Some(77), Some("later")),
            request_row(5, 5, None, Some("")),
        ])?;
        let seq: i64 = db.db.query_row("SELECT seq FROM logs WHERE id=1", [], |r| r.get(0))?;
        assert_eq!(db.request_template(seq)?.as_deref(), Some("earliest"));
        // Reproduce an existing v4 database created before the index was introduced.
        db.db.execute_batch("DROP INDEX logs_template;")?;
        assert_eq!(schema_version(&db.db)?, 4);
        drop(db);
        for _ in 0..2 {
            let reopened = LogDb::open(&dir.0)?;
            assert_eq!(schema_version(&reopened.db)?, 4);
            assert_template_plan(&reopened)?;
            assert_eq!(reopened.request_template(seq)?.as_deref(), Some("earliest"));
            assert_eq!(reopened.db.query_row("SELECT count(*) FROM logs", [], |r| r.get::<_, i64>(0))?, 5);
        }
        let mut db = LogDb::open(&dir.0)?;
        // Deletion and replacement must update partial-index membership and earliest-seq selection.
        db.db.execute("DELETE FROM logs WHERE id=3", [])?;
        assert_eq!(db.request_template(seq)?.as_deref(), Some("later"));
        db.run = db.db.query_row("SELECT run FROM logs WHERE seq=?", [seq], |r| r.get(0))?;
        db.write(&[request_row(4, 6, Some(77), Some(""))])?;
        assert_eq!(db.request_template(seq)?, None);
        let empty: i64 = db.db.query_row("SELECT seq FROM logs WHERE id=5", [], |r| r.get(0))?;
        assert_eq!(db.request_template(empty)?, None);
        db.db.execute("DELETE FROM logs WHERE seq=?", [seq])?;
        assert_eq!(db.request_template(seq)?, None);
        Ok(())
    }

    #[test]
    fn failed_v2_to_v4_migration_rolls_back_intermediate_v3_objects() -> Result<()> {
        let dir = TempDir::new()?;
        let old = Connection::open(dir.0.join("logs.db"))?;
        old.execute_batch(SCHEMA)?;
        old.execute_batch("UPDATE log_state SET run=8;")?;
        old.execute_batch(RESPONSE_SCHEMA)?;
        // Simulate a damaged v2 database: the column exists but the schema marker did not advance.
        // v2→v3 succeeds in the open transaction; v3→v4 then fails on the duplicate column.
        old.execute_batch("ALTER TABLE logs ADD COLUMN request_template TEXT; INSERT INTO logs(run,id,at,category,line) VALUES(8,1,10,'网络','preserve');")?;
        drop(old);
        assert!(LogDb::open(&dir.0).is_err());
        let check = Connection::open(dir.0.join("logs.db"))?;
        assert_eq!(schema_version(&check)?, 2);
        assert_eq!(check.query_row("SELECT run FROM log_state", [], |row| row.get::<_, i64>(0))?, 8);
        assert_eq!(check.query_row("SELECT count(*) FROM logs", [], |row| row.get::<_, usize>(0))?, 1);
        assert!(check.prepare("SELECT * FROM logs_fts").is_err());
        assert!(check.prepare("SELECT * FROM log_stats").is_err());
        Ok(())
    }
}

// 只缓存最近一页的统计与首尾排序键。相同筛选、序号上限和 data_version 下，相邻页才可改用游标定位。
struct PageCursor {
    filter: Filter,
    version: i64,
    count: usize,
    newest: i64,
    total: usize,
    page: usize,
    limit: usize,
    first: Option<(i64,i64)>,
    last: Option<(i64,i64)>,
}

fn schema_version(db: &Connection) -> Result<i64> {
    let app: i64 = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    // 标识均为零也必须没有任何结构才算新库，避免误把别的 SQLite 文件当成日志库升级。
    if (app, version) == (0, 0) {
        let empty: bool =
            db.query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                r.get(0)
            })?;
        ensure!(empty, "日志库包含未知表结构");
        return Ok(0);
    }
    ensure!(app == 0x424c4f47 && (1..=LOG_SCHEMA_VERSION).contains(&version), "日志库来源或版本不匹配：{}", LOG_SCHEMA_MARKER);
    Ok(version)
}

fn decode(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        // id 只用作运行内等值键，保留 u64 的所有位。
        id: r.get::<_, i64>(0)? as u64,
        timestamp: r.get(1)?,
        category: r.get(2)?,
        line: r.get(3)?,
        seq: r.get(4)?,
        request_id: r.get::<_, Option<i64>>(5)?.map(|id| id as u64),
        request: None,
        response: None,
        // 分页不加载详情模板；历史详情按选中 seq 通过 Archive.request_template 懒加载。
        request_template: None,
    })
}

fn logs_fold(text: &str) -> String {
    // 与 SQLite 内置 lower 保持 ASCII 语义，保留中文、重音字母等其他字符的原样匹配。
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        folded.push(if ch == '\0' { '\u{1}' } else { ch.to_ascii_lowercase() });
    }
    folded
}

/// trigram 至少需要 3 个 Unicode 字符；更短或含 NUL/替身哨兵的关键词回退到原来的 instr 子串判断。
fn trigram_expression(keyword: &str, lowered: &str) -> Option<String> {
    if keyword.chars().count() < 3 || keyword.contains('\0') || keyword.contains('\u{1}') {
        return None;
    }
    // 双引号把输入当作字面短语，内部引号加倍，避免 OR、星号、冒号等被解释为 FTS 查询语法。
    Some(format!("folded : \"{}\"", lowered.replace('"', "\"\"")))
}

impl LogDb {
    pub fn open(dir: &Path) -> Result<Self> {
        fs::create_dir_all(dir)?;
        let mut db = Connection::open(dir.join("logs.db")).context("无法打开日志库")?;
        db.busy_timeout(Duration::from_secs(3))?;
        db.create_scalar_function(
            "logs_fold",
            1,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC | FunctionFlags::SQLITE_INNOCUOUS,
            |ctx| Ok(logs_fold(&ctx.get::<String>(0)?)),
        )?;
        if schema_version(&db)? == 0 {
            // 必须在建表前启用，删除后在提交时直接归还空闲页。
            db.execute_batch("PRAGMA auto_vacuum=FULL;")?;
        }
        let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
        ensure!(mode == "wal", "无法启用日志库 WAL");
        // REPLACE 删除冲突行时只有开启递归触发器才会执行 AFTER DELETE，必须同步清理 FTS 与行数。
        db.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=128; PRAGMA journal_size_limit=0; PRAGMA recursive_triggers=ON;")?;
        // 建表、逐版本升级、回填索引和分配运行号在同一事务内完成，失败时不留下半套升级结构。
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = schema_version(&tx)?;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
        }
        if version < 2 {
            tx.execute_batch(RESPONSE_SCHEMA)?;
        }
        if version < 3 {
            tx.execute_batch(SEARCH_SCHEMA)?;
        }
        if version < 4 {
            tx.execute_batch(REQUEST_TEMPLATE_SCHEMA)?;
        }
        ensure!(schema_version(&tx)? == LOG_SCHEMA_VERSION, "日志库迁移未达到声明的 schema 版本");
        tx.execute_batch(REQUEST_TEMPLATE_INDEX)?;
        // 空会话不计入历史。固定运行号，删除上次日志后也不会误选更早的会话。
        let previous = tx.query_row("SELECT coalesce(max(run),0) FROM logs", [], |r| r.get(0))?;
        let run = tx.query_row("UPDATE log_state SET run=run+1 RETURNING run", [], |r| {
            r.get(0)
        })?;
        tx.commit()?;
        Ok(Self {
            db,
            dir: dir.to_owned(),
            run,
            previous,
            last_page: None,
        })
    }

    pub fn write(&mut self, rows: &[Row]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        // 一个批次共用事务；任一行插入失败就整批回滚，归档层据整批长度记录未保存条数。
        let tx = self.db.transaction()?;
        {
            // 合并后也分配新序号，已确认的范围不能删除同秒内新写入的内容。
            let mut insert = tx.prepare_cached(
                "INSERT OR REPLACE INTO logs(run,id,at,category,line,request_id,response,request_template) VALUES(?,?,?,?,?,?,?,?)",
            )?;
            for row in rows {
                insert.execute(params![
                    self.run,
                    row.id as i64,
                    row.timestamp,
                    row.category,
                    row.line,
                    row.request_id.map(|id| id as i64),
                    row.response.as_ref().map(|body| body.json()),
                    row.request_template.as_deref()
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 从选中行的序号查出运行号和请求号，再匹配同一次请求的正文，防止重启后同号串用。
    /// 选中行或正文已被清理、旧日志缺少请求编号时，均返回空结果。
    pub fn response(&self, seq: i64) -> Result<Option<String>> {
        // 所选行可以是状态摘要，不必自己携带正文；关联条件同时包含运行号与请求号。
        Ok(self.db.query_row(
            "SELECT body.response FROM logs AS selected JOIN logs AS body
             ON body.run=selected.run AND body.request_id=selected.request_id
             WHERE selected.seq=? AND body.response IS NOT NULL LIMIT 1",
            [seq], |r| r.get(0),
        ).optional()?)
    }

    pub fn request_template(&self, seq: i64) -> Result<Option<String>> {
        self.db.query_row(
            REQUEST_TEMPLATE_QUERY,
            [seq], |row| row.get(0),
        )
            .optional().map(Option::flatten).context("读取脱敏请求模板失败")
    }

    /// 从上次有记录的运行中由新到旧读取摘要。同时限制条数和累计字节，恢复时不加载响应正文。
    pub fn recent(&mut self, limit: usize) -> Result<Vec<Row>> {
        let mut stmt = self.db.prepare(
            "SELECT id,at,category,line,seq,request_id FROM logs WHERE run=? AND octet_length(line)<=? ORDER BY at DESC,seq DESC LIMIT ?"
        )?;
        let mut budget = (8 * MIB) as usize;
        let mut rows = stmt.query(params![self.previous, budget, limit.min(10_000)])?;
        let mut result = Vec::new();
        while let Some(r) = rows.next()? {
            let size = r.get_ref(3)?.as_str()?.len();
            if size > budget {
                break;
            }
            budget -= size;
            result.push(decode(r)?);
        }
        Ok(result)
    }

    // 只拼接固定谓词，所有输入均为绑定参数，避免可选条件 OR 使范围索引失效。
    // use_index 只用于匹配计数与分页读取；导出和按条件删除保留原来的 instr 字面子串判断。
    // “回退”由关键词形状决定，不会在 FTS 查询出错后静默改用全表扫描掩盖错误。
    fn predicate(&self, filter: &Filter, use_index: bool) -> (String, Vec<Value>, bool) {
        let mut terms = Vec::new();
        let mut args = Vec::new();
        let mut indexed = false;
        if let Some(snapshot) = filter.snapshot {
            terms.push("seq<=?");
            args.push(Value::Integer(snapshot));
        }
        if filter.previous {
            terms.push("run=?");
            args.push(Value::Integer(self.previous));
        }
        if !filter.category.is_empty() {
            terms.push("category=?");
            args.push(Value::Text(filter.category.clone()));
        }
        if let Some(from) = filter.from {
            terms.push("at>=?");
            args.push(Value::Integer(from));
        }
        if let Some(to) = filter.to {
            terms.push("at<=?");
            args.push(Value::Integer(to));
        }
        if !filter.keyword.is_empty() {
            // SQLite 内置 lower 只折叠 ASCII 字母。房间号、中文名单等无需逐行转换。
            let lowered = filter.keyword.to_ascii_lowercase();
            if let Some(expression) = use_index.then(|| trigram_expression(&filter.keyword, &lowered)).flatten() {
                terms.push("logs_fts MATCH ?");
                args.push(Value::Text(expression));
                indexed = true;
            } else if filter.keyword.bytes().any(|b| b.is_ascii_alphabetic()) {
                terms.push("instr(lower(line),?)>0");
                args.push(Value::Text(lowered));
            } else {
                terms.push("instr(line,?)>0");
                args.push(Value::Text(lowered));
            }
        }
        let clause = if terms.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", terms.join(" AND "))
        };
        (clause, args, indexed)
    }

    /// 在同一事务中读取序号上限、全库行数和筛选结果。页码从零开始，越界时保留统计并返回空页。
    pub fn query(&mut self, filter: &Filter, page: usize, limit: usize) -> Result<Page> {
        self.read_page(filter, page, limit, None)
    }

    // 通知只传运行内行编号，定位时由本连接的 run 约束归属，再计算该行在全历史排序中的页码。
    pub fn locate(&mut self, id: u64, limit: usize) -> Result<Page> {
        self.read_page(&Filter::default(), 0, limit.max(1), Some(id))
    }

    fn read_page(&mut self, filter: &Filter, mut page: usize, limit: usize, target: Option<u64>) -> Result<Page> {
        let (mut clause, mut args, indexed) = self.predicate(filter, true);
        // CROSS JOIN 固定先走 FTS 的 trigram 索引，再按 logs 主键取行并应用其余筛选条件。
        let from = if indexed {
            "logs_fts CROSS JOIN logs ON logs.seq=logs_fts.rowid"
        } else {
            "logs"
        };
        let tx = self.db.transaction()?;
        // 通知只属于本次运行。按列表相同的时间、序号排序，在读取该页的事务内确定位置。
        let mut focus = None;
        if let Some(id) = target {
            let rank: Option<usize> = tx.query_row(
                "SELECT (SELECT count(*) FROM logs WHERE (at,seq) > (selected.at,selected.seq))
                 FROM logs AS selected WHERE selected.run=? AND selected.id=?",
                params![self.run, id as i64], |r| r.get(0),
            ).optional()?;
            let Some(rank) = rank else { return Ok(Page::default()); };
            page = rank / limit;
            focus = Some(rank % limit);
        }
        let (newest,count):(i64,usize)=tx.query_row(
            "SELECT (SELECT coalesce(max(seq),0) FROM logs),(SELECT rows FROM log_stats WHERE singleton=1)", [],
            |r|Ok((r.get(0)?,r.get(1)?)))?;
        // 默认上限取本次读事务中的最大序号；返回后调用方须带回它，后续分页才排除新写入与新版本。
        let snapshot=filter.snapshot.unwrap_or(newest);
        let version:i64=tx.query_row("PRAGMA data_version",[],|r|r.get(0))?;
        // 同一连接只用 AUTOINCREMENT 追加或替换。纯追加时新序号增量等于净增行数；
        // 替换使“序号增量等于净增行数”不再成立；删除会清空游标，外部提交由 data_version 使缓存失效。
        let key=Filter{snapshot:Some(snapshot),..filter.clone()};
        let cached=self.last_page.as_ref().filter(|c| c.filter==key && version==c.version
            && snapshot<=c.newest && newest>=c.newest && count.checked_sub(c.count)==Some((newest-c.newest) as usize));
        let total = if let Some(c)=cached {c.total} else if clause.is_empty() {
            count
        } else {
            tx.query_row(
                &format!("SELECT count(*) FROM {from} {clause}"),
                params_from_iter(&args),
                |r| r.get(0),
            )?
        };
        let offset = page.saturating_mul(limit);
        let rows = if offset >= total || limit == 0 {
            Vec::new()
        } else {
            // 仅紧邻的前后页使用首尾键；跨页跳转、页大小变化或缓存失效仍用 OFFSET。
            let cursor=cached.filter(|c|c.limit==limit).and_then(|c| {
                if c.page.checked_add(1)==Some(page) {c.last.map(|key|(key,false))}
                else if page.checked_add(1)==Some(c.page) {c.first.map(|key|(key,true))}
                else {None}
            });
            let reverse=cursor.is_some_and(|(_,back)|back);
            let order=if reverse {"ORDER BY at ASC,seq ASC"} else {ORDER};
            if let Some(((at,seq),_))=cursor {
                clause.push_str(if clause.is_empty(){" WHERE "}else{" AND "});
                clause.push_str(if reverse {"(at,seq)>(?,?)"} else {"(at,seq)<(?,?)"});
                args.extend([Value::Integer(at),Value::Integer(seq)]);
            }
            args.push(Value::Integer(limit.min(total) as i64));
            args.push(Value::Integer(if cursor.is_some(){0}else{offset as i64}));
            let mut stmt = tx.prepare(&format!(
                "SELECT logs.id,logs.at,logs.category,logs.line,logs.seq,logs.request_id FROM {from} {clause} {order} LIMIT ? OFFSET ?"
            ))?;
            let mapped = stmt.query_map(params_from_iter(&args), decode)?;
            let mut batch=mapped.collect::<rusqlite::Result<Vec<_>>>()?;
            // 向前翻页先按升序取紧邻的较新行，返回前再恢复列表统一的时间、序号降序。
            if reverse {batch.reverse();}
            batch
        };
        tx.commit()?;
        self.last_page=Some(PageCursor{filter:key,version,count,newest,total,page,limit,
            first:rows.first().map(|r|(r.timestamp,r.seq)),last:rows.last().map(|r|(r.timestamp,r.seq))});
        // 页面显示的是磁盘上三个文件的总大小，可能随检查点变化。容量清理另按实际占用的数据库页判断。
        let mut bytes = 0;
        for name in ["logs.db", "logs.db-wal", "logs.db-shm"] {
            match fs::metadata(self.dir.join(name)) {
                Ok(meta) => bytes += meta.len(),
                Err(e) if e.kind() == ErrorKind::NotFound && name != "logs.db" => (),
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Page {
            rows,
            index: page,
            focus,
            total,
            count,
            bytes,
            snapshot,
        })
    }

    pub fn delete(&mut self, filter: &Filter) -> Result<Deleted> {
        // 序号上限来自 filter；它只排除后写入行，不锁定旧行，也不能撤销此前已经完成的后台清理。
        let (clause, args, _) = self.predicate(filter, false);
        let count = self.db.execute(
            &format!("DELETE FROM logs {clause}"),
            params_from_iter(&args),
        )?;
        // 单条 DELETE 已自动提交。即使整理失败，调用方也必须丢弃旧页并显示实际删除数。
        let checkpoint_error = if count > 0 { self.checkpoint().err() } else { None };
        Ok(Deleted { count, checkpoint_error })
    }

    fn checkpoint(&mut self) -> Result<()> {
        self.last_page = None;
        // 读事务阻止截断时 SQLite 会在首列返回 1，此时执行 PRAGMA 本身仍成功。
        let busy: bool = self.db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        ensure!(!busy, "日志库正被占用，暂未完成空间回收");
        Ok(())
    }

    /// 按类别清理时保留恰好落在截止秒的行。关闭按天清理或将某类天数设为零，仍会执行全库容量限制。
    pub fn maintain(&mut self, cfg: &Config, now: i64) -> Result<()> {
        if cfg.log_auto_clean {
            let tx = self.db.transaction()?;
            let mut removed = 0;
            for category in CATEGORIES {
                let days = category.days(cfg);
                if days == 0 {
                    continue;
                }
                let seconds = days.saturating_mul(86400).min(i64::MAX as u64) as i64;
                let cutoff = now.saturating_sub(seconds);
                removed += tx
                    .prepare_cached("DELETE FROM logs WHERE category=? AND at<?")?
                    .execute(params![category.key, cutoff])?;
            }
            tx.commit()?;
            if removed > 0 {
                self.checkpoint()?;
            }
        }
        self.capacity(cfg.log_space_mb)
    }

    // 上限按活动页计算，包含所有索引。WAL 中的相同页面不能再次计费。
    fn used(db: &Connection) -> Result<u64> {
        Ok(db.query_row(
            "SELECT (page_count-freelist_count)*page_size FROM pragma_page_count,pragma_freelist_count,pragma_page_size",
            [], |r| r.get(0),
        )?)
    }

    /// 超限时按时间和写入序号从旧到新腾出空间。估算值只决定本批删除量，是否达标始终以实际页数为准；
    /// 日志文本按 12 倍、响应正文按实际长度再加每行固定开销估算，FTS 合并后重新测量；估算不保证精确到最少删除行数。
    pub fn capacity(&mut self, mb: u64) -> Result<()> {
        let cap = mb.max(1).saturating_mul(MIB);
        if Self::used(&self.db)? <= cap {
            return Ok(());
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 删除 FTS 行后旧段不会立即归还页；先合并，避免把仍可保留的最近日志误判为超限。
        tx.execute_batch("INSERT INTO logs_fts(logs_fts) VALUES('optimize');")?;
        loop {
            let mut excess = Self::used(&tx)?.saturating_sub(cap);
            if excess == 0 {
                break;
            }
            // 只读最旧一小批记录的长度，不加载正文。每批后重新测量以计入索引、页碎片等开销。
            let mut n = 0;
            {
                let mut stmt = tx.prepare_cached(
                    "SELECT octet_length(line),coalesce(octet_length(response),0),coalesce(octet_length(request_template),0)
                     FROM logs ORDER BY at,seq LIMIT 65536",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(r) = rows.next()? {
                    n += 1;
                    let freed = r.get::<_, u64>(0)?.saturating_mul(12)
                        .saturating_add(r.get::<_, u64>(1)?)
                        .saturating_add(r.get::<_, u64>(2)?)
                        .saturating_add(160);
                    excess = excess.saturating_sub(freed);
                    if excess == 0 {
                        break;
                    }
                }
            }
            if n == 0 {
                break;
            }
            tx.prepare_cached(
                "DELETE FROM logs WHERE seq IN (SELECT seq FROM logs ORDER BY at,seq LIMIT ?)",
            )?
            .execute([n])?;
            tx.execute_batch("INSERT INTO logs_fts(logs_fts) VALUES('optimize');")?;
        }
        tx.commit()?;
        self.checkpoint()
    }

    pub fn export(&mut self, filter: &Filter, csv: bool) -> Result<PathBuf> {
        let folder = self.dir.join("exports");
        fs::create_dir_all(&folder)?;
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let ext = if csv { "csv" } else { "txt" };
        let mut index = 0u64;
        // 原子创建新文件，名称碰撞只换序号，不覆盖已有导出；流式写入失败后尽力移除不完整文件。
        let (path, file) = loop {
            let path = folder.join(format!("logs-{stamp}-{index}.{ext}"));
            match File::create_new(&path) {
                Ok(file) => break (path, file),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => index += 1,
                Err(e) => return Err(e.into()),
            }
        };
        if let Err(e) = self.stream(filter, csv, BufWriter::new(file)) {
            let _ = fs::remove_file(&path);
            return Err(e);
        }
        Ok(path)
    }

    // 复用分页查询的条件与排序，逐行导出所有匹配项。只取时间、类别和日志文本，响应正文留在库内。
    fn stream(&self, filter: &Filter, csv: bool, mut out: impl Write) -> Result<()> {
        let (clause, args, _) = self.predicate(filter, false);
        let mut stmt = self.db.prepare(&format!(
            "SELECT coalesce(datetime(at,'unixepoch','localtime'),cast(at AS TEXT)),category,line FROM logs {clause} {ORDER}"
        ))?;
        let mut rows = stmt.query(params_from_iter(&args))?;
        if csv {
            out.write_all("\u{feff}时间,类别,内容\r\n".as_bytes())?;
        }
        while let Some(row) = rows.next()? {
            let time = row.get_ref(0)?.as_str()?;
            let category = row.get_ref(1)?.as_str()?;
            let raw = row.get_ref(2)?.as_str()?;
            let line = crate::logging::split_log_line(raw)
                .filter(|(prefix, _)| prefix.len() == 19)
                .map_or(raw, |(_, body)| body);
            if csv {
                write!(
                    out,
                    "{},{},{}\r\n",
                    csv_cell(time),
                    csv_cell(category),
                    csv_cell(line)
                )?;
            } else {
                write!(out, "{time} [{category}] {line}\r\n")?;
            }
        }
        out.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_matches_packaging_marker() -> Result<()> {
        let dir = Temp::new()?;
        let db = LogDb::open(&dir.0)?;
        let actual = schema_version(&db.db)?;
        assert_eq!(LOG_SCHEMA_MARKER, format!("BILI_LOG_SCHEMA={actual};"));
        Ok(())
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Result<Self> {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "bili-logs-{}-{}-{}",
                std::process::id(),
                SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path)?;
            Ok(Self(path))
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn row(id: u64, timestamp: i64, category: &str, line: &str) -> Row {
        Row {
            id,
            timestamp,
            category: category.into(),
            line: line.into(),
            ..Default::default()
        }
    }

    // 旧版摘要中的“请求 #10”只是文案，升级不能凭它制造正文关联，原摘要应完整保留。
    #[test]
    fn version_one_upgrade_preserves_unlinked_summaries() -> Result<()> {
        let dir = Temp::new()?;
        let old = Connection::open(dir.0.join("logs.db"))?;
        old.execute_batch(SCHEMA)?;
        old.execute_batch("UPDATE log_state SET run=1; INSERT INTO logs(run,id,at,category,line) VALUES(1,7,1,'网络','旧请求 #10');")?;
        drop(old);
        let mut db = LogDb::open(&dir.0)?;
        let previous = db.recent(1)?;
        assert_eq!(previous[0].line, "旧请求 #10");
        assert_eq!(previous[0].request_id, None);
        assert_eq!(db.response(previous[0].seq)?, None);
        assert_eq!(schema_version(&db.db)?, 4);
        assert_eq!(db.request_template(previous[0].seq)?, None);
        assert!(db.db.prepare("SELECT lookup_room,lookup_lottery FROM logs").is_err());
        Ok(())
    }

    // 通过插入触发器制造批次中途失败，验证事务回滚、未知版本拒绝以及参与账本文件隔离。
    #[test]
    fn isolated_wal_rejects_unknown_schema_and_rolls_back_batches() -> Result<()> {
        let dir = Temp::new()?;
        let ledger = dir.0.join("data.db");
        fs::write(&ledger, b"untouched")?;
        let mut db = LogDb::open(&dir.0)?;
        assert_eq!(
            db.db
                .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
            "wal"
        );
        db.db.execute_batch("CREATE TEMP TRIGGER reject BEFORE INSERT ON logs WHEN new.id=2 BEGIN SELECT raise(ABORT,'reject'); END;")?;
        assert!(db
            .write(&[row(1, 1, "常规", "a"), row(2, 2, "网络", "b")])
            .is_err());
        assert_eq!(db.query(&Filter::default(), 0, 1)?.count, 0);
        db.db.execute_batch("PRAGMA user_version=999;")?;
        drop(db);
        assert!(LogDb::open(&dir.0).is_err());
        assert_eq!(fs::read(ledger)?, b"untouched");
        Ok(())
    }

    // 混合空运行、u64 全位行编号、同秒合并与字面百分号下划线，覆盖上次非空运行的分页和删除。
    #[test]
    fn merge_page_and_delete_previous_nonempty_run() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[row(1, 1, "中奖", "最早一次")])?;
        drop(db);
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[
            row(u64::MAX, 2, "常规", "旧内容"),
            row(2, 3, "网络", "HTTP%_2"),
        ])?;
        db.write(&[
            row(u64::MAX, 3, "网络", "HTTP%_1 ×2"),
            row(3, 4, "网络", "HTTPAB"),
        ])?;
        drop(db);
        drop(LogDb::open(&dir.0)?);
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[row(2, 3, "网络", "HTTP%_当前")])?;
        let filter = Filter {
            previous: true,
            snapshot: None,
            category: "网络".into(),
            keyword: "http%_".into(),
            from: Some(3),
            to: Some(3),
        };
        let first = db.query(&filter, 0, 1)?;
        assert_eq!(
            (first.total, first.count, first.rows[0].id),
            (2, 5, u64::MAX)
        );
        assert_eq!(first.rows[0].line, "HTTP%_1 ×2");
        assert!(first.bytes > 0);
        let second = db.query(&filter, 1, 1)?;
        assert_eq!(second.rows[0].id, 2);
        assert!(db.query(&filter, usize::MAX, 10)?.rows.is_empty());
        assert_eq!(db.recent(1)?[0].id, 3);
        assert_eq!(db.delete(&filter)?.count, 2);
        assert_eq!(
            db.delete(&Filter {
                previous: true,
                ..Default::default()
            })?.count,
            1
        );
        assert!(db.recent(100)?.is_empty());
        assert_eq!(db.query(&Filter::default(), 0, 1)?.count, 2);
        Ok(())
    }

    #[test]
    fn literal_search_preserves_ascii_folding_and_specials_across_query_export_delete() -> Result<()> {
        use rusqlite::functions::FunctionFlags;
        use std::sync::Arc;

        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[
            row(1, 1, "开奖", "房间 123%_ · UID 7"),
            row(2, 2, "开奖", "房间 12345 · UID 8"),
        ])?;
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        db.db.create_scalar_function("lower", 1, FunctionFlags::SQLITE_UTF8, move |ctx| {
            counter.fetch_add(1, Ordering::Relaxed);
            Ok(ctx.get::<String>(0)?.to_ascii_lowercase())
        })?;
        let mut filter = Filter { keyword: "房间 123%_".into(), ..Default::default() };
        let page = db.query(&filter, 0, 1)?;
        assert_eq!((page.total, page.rows[0].id), (1, 1));
        filter.snapshot = Some(page.snapshot);
        let exported = fs::read_to_string(db.export(&filter, false)?)?;
        assert!(exported.contains("UID 7") && !exported.contains("UID 8"));
        assert_eq!(db.delete(&filter)?.count, 1);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        filter.keyword = "uId 8".into();
        // 长关键词的 count 与分页走 FTS 的折叠列，不再逐行调用 SQL lower()。
        assert_eq!(db.query(&filter, 0, 1)?.rows[0].id, 2);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        // 导出与删除仍沿用原来的 instr 语义与 ASCII 大小写折叠。
        let exported = fs::read_to_string(db.export(&filter, false)?)?;
        assert!(exported.contains("UID 8"));
        assert!(calls.load(Ordering::Relaxed) > 0);
        assert_eq!(db.delete(&filter)?.count, 1);
        assert_eq!(db.query(&filter, 0, 1)?.total, 0);
        Ok(())
    }

    // 固定上限后追加不改变旧页匹配数；往返相邻页跨过同秒记录，替换旧行则必须重新统计。
    #[test]
    fn adjacent_pages_seek_across_equal_seconds_and_invalidate_on_replace() -> Result<()> {
        let dir=Temp::new()?;
        let mut db=LogDb::open(&dir.0)?;
        db.write(&(1..=100).map(|n| row(n, (n/30) as i64,"常规","Hello")).collect::<Vec<_>>())?;
        let calls=std::sync::Arc::new(AtomicUsize::new(0));
        let counter=calls.clone();
        db.db.create_scalar_function("lower",1,rusqlite::functions::FunctionFlags::SQLITE_UTF8,move |ctx|{
            counter.fetch_add(1,Ordering::Relaxed);
            Ok(ctx.get::<String>(0)?.to_ascii_lowercase())
        })?;
        let mut f=Filter{keyword:"hello".into(),..Default::default()};
        f.snapshot=Some(db.query(&f,0,10)?.snapshot);
        calls.store(0,Ordering::Relaxed);
        db.write(&[row(101,4,"常规","Hello")])?;
        for p in (1..10).chain((0..9).rev()) {
            let page=db.query(&f,p,10)?;
            assert_eq!((page.total,page.count),(100,101));
            assert_eq!(page.rows.iter().map(|r|r.id).collect::<Vec<_>>(),(0..10).map(|i|(100-p*10-i) as u64).collect::<Vec<_>>());
        }
        assert!(calls.load(Ordering::Relaxed)<400);
        db.write(&[row(99,4,"常规","merged")])?;
        assert_eq!(db.query(&f,1,10)?.total,99);
        assert_eq!(db.delete(&f)?.count,99);
        assert_eq!(db.query(&f,0,10)?.total,0);
        Ok(())
    }

    #[test]
    fn confirmed_range_excludes_new_and_merged_rows_even_in_the_same_second() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[row(1, 7, "常规", "旧"), row(2, 7, "网络", "第一次")])?;
        let page = db.query(&Filter::default(), 0, 100)?;
        let filter = Filter {
            snapshot: Some(page.snapshot),
            ..Default::default()
        };
        // 时间戳完全相同，只有写入序号能够把合并后的新版本及新增行排除在旧清理范围之外。
        db.write(&[row(2, 7, "网络", "第二次"), row(3, 7, "常规", "新")])?;
        assert_eq!(db.query(&filter, 0, 100)?.total, 1);
        assert_eq!(db.delete(&filter)?.count, 1);
        assert_eq!(db.query(&Filter::default(), 0, 100)?.total, 2);
        db.delete(&Filter::default())?;
        db.write(&[row(1, 7, "常规", "清空后重新写入")])?;
        assert_eq!(db.delete(&filter)?.count, 0);
        Ok(())
    }

    // 用并发读快照只阻挡空间回收，确认删除提交成功仍返回实际条数，并丢弃不能继续使用的分页缓存。
    #[test]
    fn committed_delete_keeps_count_and_invalidates_page_when_checkpoint_fails() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.db.busy_timeout(Duration::ZERO)?;
        db.write(&[row(1, 1, "常规", "甲"), row(2, 2, "常规", "乙"), row(3, 3, "网络", "丙")])?;
        let mut filter = Filter { category: "常规".into(), ..Default::default() };
        filter.snapshot = Some(db.query(&filter, 0, 1)?.snapshot);

        // 另一连接持有旧的读快照，允许 WAL 写入提交，但阻止 TRUNCATE 检查点完成。
        let mut reader = Connection::open(dir.0.join("logs.db"))?;
        let snapshot = reader.transaction()?;
        let count = |conn: &Connection| conn.query_row("SELECT count(*) FROM logs", [], |r| r.get::<_, usize>(0));
        assert_eq!(count(&snapshot)?, 3);
        let deleted = db.delete(&filter)?;
        assert_eq!(deleted.count, 2);
        assert!(deleted.checkpoint_error.unwrap().to_string().contains("占用"));
        assert!(db.last_page.is_none());
        let refreshed = db.query(&filter, 0, 1)?;
        assert_eq!((refreshed.total, refreshed.count), (0, 1));
        assert!(refreshed.rows.is_empty());
        let empty = db.delete(&filter)?;
        assert_eq!(empty.count, 0);
        assert!(empty.checkpoint_error.is_none());
        snapshot.commit()?;
        assert_eq!(count(&reader)?, 1);
        db.checkpoint()?;
        Ok(())
    }

    // 与检查点失败相对：DELETE 本身被触发器拒绝时必须返回错误，不能宣称已删除或丢失原行。
    #[test]
    fn failed_delete_reports_error_and_keeps_rows() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[row(1, 1, "警告", "保留")])?;
        db.db.execute_batch("CREATE TEMP TRIGGER reject BEFORE DELETE ON logs BEGIN SELECT raise(ABORT,'reject delete'); END;")?;
        let filter = Filter::default();
        assert!(db.delete(&filter).unwrap_err().to_string().contains("reject delete"));
        assert_eq!(db.query(&filter, 0, 1)?.count, 1);
        Ok(())
    }

    // 先压满一万条边界，再用多字节中文验证恢复按 UTF-8 字节累加，并优先保留较新的行。
    #[test]
    fn restore_bounds_count_and_utf8_bytes() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let batch: Vec<_> = (0..10_001).map(|id| row(id, 1, "常规", "x")).collect();
        db.write(&batch)?;
        drop(db);
        let mut db = LogDb::open(&dir.0)?;
        assert_eq!(db.recent(usize::MAX)?.len(), 10_000);
        let large = "中".repeat(1_500_000);
        db.write(&[row(1, 2, "常规", &large), row(2, 3, "常规", &large)])?;
        drop(db);
        let mut db = LogDb::open(&dir.0)?;
        let rows = db.recent(100)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, 2);
        Ok(())
    }

    #[test]
    fn retention_is_indexed_by_category_and_preserves_cutoff() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let now = 100 * 86400;
        let mut cfg = Config {
            log_regular_days: 30,
            log_important_days: 90,
            log_network_days: 3,
            log_auto_clean: false,
            log_space_mb: 10,
            ..Default::default()
        };
        let mut rows = Vec::new();
        for (category, days) in [
            ("中奖", 90),
            ("参与", 90),
            ("警告", 90),
            ("常规", 30),
            ("开奖", 30),
            ("发现", 30),
            ("跳过", 30),
            ("勋章", 30),
            ("网络", 3),
            ("连接", 7),
        ] {
            let cutoff = now - days * 86400;
            rows.push(row(rows.len() as u64, cutoff - 1, category, "过期"));
            rows.push(row(rows.len() as u64, cutoff, category, "保留"));
        }
        db.write(&rows)?;
        db.maintain(&cfg, now)?;
        assert_eq!(db.query(&Filter::default(), 0, 1)?.count, 20);
        cfg.log_auto_clean = true;
        db.maintain(&cfg, now)?;
        let page = db.query(&Filter::default(), 0, 20)?;
        assert_eq!(page.count, 10);
        assert!(page.rows.iter().all(|r| r.line == "保留"));
        cfg.log_important_days = 0;
        db.maintain(&cfg, now + 1)?;
        assert_eq!(db.query(&Filter::default(), 0, 1)?.count, 3);
        Ok(())
    }

    // 可配置类别为零天时不按时间删除；未知类别同样不匹配清理表，连接类别仍执行固定七天。
    #[test]
    fn zero_days_and_unknown_categories_do_not_override_room_retention() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let cfg = Config {
            log_auto_clean: true,
            log_regular_days: 0,
            log_important_days: 0,
            log_network_days: 0,
            ..Default::default()
        };
        db.write(&[
            row(1, 0, "开奖", "旧名单"), row(2, 0, "网络", "请求"),
            row(3, 0, "警告", "重要"), row(4, 0, "未知旧类别", "未知"),
            row(5, 0, "连接", "过期"), row(6, 1, "连接", "恰好七天"),
        ])?;
        db.maintain(&cfg, 7 * 86400 + 1)?;
        let page = db.query(&Filter::default(), 0, 6)?;
        assert_eq!(page.rows.iter().map(|r| r.id).collect::<Vec<_>>(), [6, 4, 3, 2, 1]);
        Ok(())
    }

    // 时间清理关闭仍须满足活动页容量，优先保留最新日志，并同时核验 FTS 与计数没有残留或遗漏。
    #[test]
    fn capacity_reclaims_pages_even_when_time_cleanup_disabled() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let body = "a".repeat(32768);
        let rows: Vec<_> = (1..=64)
            .map(|id| row(id, id as i64, "网络", &body))
            .collect();
        db.write(&rows)?;
        assert!(LogDb::used(&db.db)? > MIB);
        let cfg = Config {
            log_auto_clean: false,
            log_space_mb: 1,
            ..Default::default()
        };
        db.maintain(&cfg, 0)?;
        let page = db.query(&Filter::default(), 0, 64)?;
        assert!((1..64).contains(&page.count));
        assert_eq!(page.rows[0].id, 64);
        assert!(LogDb::used(&db.db)? <= MIB);
        assert!(fs::metadata(dir.0.join("logs.db"))?.len() <= MIB);
        assert_index_synced(&db)?;
        let keyword = db.query(&Filter { keyword: "aaaa".into(), ..Default::default() }, 0, 64)?;
        assert_eq!(keyword.total, page.count);
        assert_eq!(keyword.rows.first().map(|row| row.id), Some(64));
        Ok(())
    }

    #[test]
    fn export_all_matching_rows_quotes_and_neutralizes_formula_cells() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[
            row(1, 1, "常规", " \t=SUM(1,2)"),
            row(2, 2, "常规", "含\"引号\"\r\n换行"),
            row(3, 3, "中奖", "不匹配"),
        ])?;
        let filter = Filter {
            category: "常规".into(),
            ..Default::default()
        };
        assert_eq!(db.query(&filter, 0, 1)?.rows.len(), 1);
        let csv = db.export(&filter, true)?;
        assert_ne!(csv, db.export(&filter, true)?);
        let text = fs::read_to_string(csv)?;
        assert!(text.starts_with("\u{feff}时间,类别,内容\r\n"));
        assert!(text.contains("\"' \t=SUM(1,2)\""));
        assert!(text.contains("\"含\"\"引号\"\"\r\n换行\""));
        assert!(!text.contains("不匹配"));
        let txt = fs::read_to_string(db.export(&filter, false)?)?;
        assert!(txt.contains("=SUM(1,2)") && txt.contains("换行") && !txt.contains("不匹配"));
        Ok(())
    }

    // 独立的字面子串基准，不调用被测的谓词或 FTS 表，避免索引实现与预期一起犯同样的错。
    fn expected_keyword_match(line: &str, keyword: &str) -> bool {
        if keyword.bytes().any(|b| b.is_ascii_alphabetic()) {
            line.to_ascii_lowercase().contains(&keyword.to_ascii_lowercase())
        } else {
            line.contains(keyword)
        }
    }

    // 除三份行数相等外，还执行 FTS 自身的结构完整性检查；具体关键词对应关系由各用例另查。
    fn assert_index_synced(db: &LogDb) -> Result<()> {
        let logs: i64 = db.db.query_row("SELECT count(*) FROM logs", [], |r| r.get(0))?;
        let stats: i64 = db.db.query_row("SELECT rows FROM log_stats WHERE singleton=1", [], |r| r.get(0))?;
        let indexed: i64 = db.db.query_row("SELECT count(*) FROM logs_fts", [], |r| r.get(0))?;
        assert_eq!((stats, indexed), (logs, logs));
        db.db.execute_batch("INSERT INTO logs_fts(logs_fts) VALUES('integrity-check');")?;
        Ok(())
    }

    // 覆盖中文、ASCII 大小写、FTS 运算符形状、换行、组合字符及哨兵，逐页核对命中集合和排序。
    #[test]
    fn trigram_search_matches_instr_for_cjk_ascii_and_special_keywords() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let lines = [
            "Hello 世界，ABC_123%!",
            "hello world",
            "中文测试文本",
            "a\"b(c)d:e*f",
            "AbCdE",
            "foo OR bar",
            "x AND y NOT z",
            "100%_done",
            "line\nbreak",
            "tab\there",
            "back\\slash",
            "quote\"\"double",
            "colon:field",
            "star*star",
            "中文ABC混合",
            "ÄÖÜäöü",
            "e\u{301}x",
            "emoji😀测试",
            "ab",
            "abc",
            "abcabc",
            "abc\0def",
            "ab\u{1}cd",
            "ΣΟΦΟΣ",
            "İstanbul",
        ];
        let rows: Vec<_> = lines
            .iter()
            .enumerate()
            .map(|(i, line)| Row {
                id: (i + 1) as u64,
                timestamp: (i % 5) as i64,
                category: if i % 2 == 0 { "常规" } else { "网络" }.into(),
                line: (*line).into(),
                ..Default::default()
            })
            .collect();
        db.write(&rows)?;
        let keywords = [
            "a", "ab", "abc", "ABC", "AbC", "aBcD", "Hello", "hello", "HELLO 世界",
            "世界，A", "中文测", "中文ABC", "ÄÖ", "äöü", "ÖÜä", "ΣΟ", "σοφ", "İstan", "istan",
            "abc_", "ABC_", "_123", "%!", "123%", "100%_", "%_d", "star*", "*st", "a\"b",
            "\"\"d", "d:e", ":f", "e*f", "\\sl", "line\n", "\nbre", "tab\t", "foo OR",
            "AND y", "NOT z", "😀测", "😀测试", "e\u{301}x", "\u{301}x", "ab\0c", "abc\0",
            "\0def", "ab\u{1}c", "\u{1}cd", "   ", "-no-",
        ];
        for keyword in keywords {
            let filter = Filter { keyword: keyword.into(), ..Default::default() };
            let mut expected: Vec<(i64, u64)> = rows
                .iter()
                .filter(|row| expected_keyword_match(&row.line, keyword))
                .map(|row| (row.timestamp, row.id))
                .collect();
            expected.sort_unstable_by(|a, b| b.cmp(a));
            let expected: Vec<u64> = expected.into_iter().map(|(_, id)| id).collect();
            let pages = expected.len().div_ceil(3).max(1);
            let mut actual = Vec::new();
            for page in 0..pages {
                let result = db.query(&filter, page, 3)?;
                assert_eq!(result.total, expected.len(), "total for {keyword:?}");
                assert_eq!(result.count, rows.len(), "row count for {keyword:?}");
                actual.extend(result.rows.iter().map(|row| row.id));
            }
            assert_eq!(actual, expected, "ordered hits for {keyword:?}");
        }
        assert_index_synced(&db)
    }

    #[test]
    fn keyword_routes_short_and_sentinel_fallback_without_touching_fts() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[
            row(1, 1, "常规", "AlphaBeta 中文"),
            row(2, 2, "常规", "ab\u{1}cd"),
            row(3, 3, "常规", "abc\0def"),
        ])?;
        // 移除 FTS 后，只有不需要 trigram 的关键词仍能工作，证明长关键词确实走了索引。
        db.db.execute_batch("DROP TABLE logs_fts")?;
        let short = db.query(&Filter { keyword: "Al".into(), ..Default::default() }, 0, 10)?;
        assert_eq!((short.total, short.rows[0].id), (1, 1));
        let sentinel = db.query(&Filter { keyword: "ab\u{1}c".into(), ..Default::default() }, 0, 10)?;
        assert_eq!((sentinel.total, sentinel.rows[0].id), (1, 2));
        let with_nul = db.query(&Filter { keyword: "c\0d".into(), ..Default::default() }, 0, 10)?;
        assert_eq!((with_nul.total, with_nul.rows[0].id), (1, 3));
        let long = db.query(&Filter { keyword: "Alpha".into(), ..Default::default() }, 0, 10);
        assert!(long.is_err(), "三字符及以上应查询 logs_fts");
        Ok(())
    }

    // 从真实二版结构升级到四版：回填搜索索引和 nullable 模板列，重开不重复迁移且保留正文。
    #[test]
    fn version_two_upgrade_backfills_search_once_and_keeps_data() -> Result<()> {
        let dir = Temp::new()?;
        let old = Connection::open(dir.0.join("logs.db"))?;
        old.execute_batch(SCHEMA)?;
        old.execute_batch("UPDATE log_state SET run=1;")?;
        old.execute_batch(RESPONSE_SCHEMA)?;
        old.execute_batch(
            "INSERT INTO logs(run,id,at,category,line,request_id,response) VALUES
             (1,1,10,'常规','旧库 Needle 中文混合',NULL,NULL),
             (1,2,20,'网络','旧库第二行 abc','7','{}'),
             (1,3,30,'常规','短行',NULL,NULL);",
        )?;
        drop(old);
        let mut db = LogDb::open(&dir.0)?;
        assert_eq!(schema_version(&db.db)?, 4);
        assert!(db.db.prepare("SELECT request_template FROM logs").is_ok());
        assert_eq!(db.response(2)?.as_deref(), Some("{}"));
        assert_eq!(db.request_template(2)?, None);
        assert_eq!(db.query(&Filter::default(), 0, 10)?.count, 3);
        assert_eq!(db.query(&Filter { previous: true, ..Default::default() }, 0, 10)?.total, 3);
        let needle = Filter { keyword: "needle".into(), ..Default::default() };
        let page = db.query(&needle, 0, 10)?;
        assert_eq!((page.total, page.rows[0].id), (1, 1));
        assert_eq!(db.query(&Filter { keyword: "旧库第二".into(), ..Default::default() }, 0, 10)?.total, 1);
        assert_index_synced(&db)?;
        drop(db);

        for _ in 0..2 {
            let mut reopened = LogDb::open(&dir.0)?;
            assert_eq!(schema_version(&reopened.db)?, 4);
            assert_eq!(reopened.request_template(2)?, None);
            let all = reopened.query(&Filter::default(), 0, 10)?;
            assert_eq!(all.count, 3);
            let again = reopened.query(&needle, 0, 10)?;
            assert_eq!((again.total, again.rows[0].id), (1, 1));
            assert_index_synced(&reopened)?;
        }
        Ok(())
    }

    #[test]
    fn search_index_and_stats_follow_merge_delete_and_retention() -> Result<()> {
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        db.write(&[
            row(1, 100, "常规", "alpha needle 第一"),
            row(2, 101, "常规", "beta needle 第二"),
            row(3, 102, "网络", "gamma other"),
        ])?;
        assert_index_synced(&db)?;
        // 同一 (run,id) 被合并替换后获得新序号，旧行与旧关键词都必须从索引消失。
        db.write(&[row(1, 103, "常规", "omega replacement 已替换")])?;
        assert_index_synced(&db)?;
        assert_eq!(db.query(&Filter::default(), 0, 10)?.count, 3);
        let needle = Filter { keyword: "needle".into(), ..Default::default() };
        assert_eq!(db.query(&needle, 0, 10)?.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [2]);
        assert_eq!(db.query(&Filter { keyword: "alpha".into(), ..Default::default() }, 0, 10)?.total, 0);
        let omega = db.query(&Filter { keyword: "omega".into(), ..Default::default() }, 0, 10)?;
        assert_eq!((omega.total, omega.rows[0].id), (1, 1));

        let snapshot = db.query(&Filter::default(), 0, 10)?.snapshot;
        let deleted = db.delete(&Filter { snapshot: Some(snapshot), ..needle.clone() })?;
        assert_eq!(deleted.count, 1);
        assert_index_synced(&db)?;
        assert_eq!(db.query(&needle, 0, 10)?.total, 0);
        assert_eq!(db.query(&Filter { keyword: "omega".into(), ..Default::default() }, 0, 10)?.total, 1);

        let now = 10 * 86400;
        db.write(&[
            row(10, now - 86401, "网络", "expired network needle"),
            row(11, now - 86400, "网络", "kept exact network needle"),
            row(12, now - 100, "常规", "fresh regular needle"),
        ])?;
        let cfg = Config {
            log_auto_clean: true,
            log_regular_days: 1,
            log_important_days: 1,
            log_network_days: 1,
            ..Default::default()
        };
        db.maintain(&cfg, now)?;
        assert_index_synced(&db)?;
        let page = db.query(&needle, 0, 10)?;
        assert_eq!(page.total, 2);
        assert_eq!(page.count, 2);
        assert_eq!(page.rows.iter().map(|row| row.id).collect::<Vec<_>>(), [12, 11]);
        assert_eq!(db.query(&Filter::default(), 0, 10)?.count, 2);
        Ok(())
    }

    // 手动性能对照：LOGI_BENCH_ROWS 决定数据量，比较字面扫描与 FTS 计数分页，再对比两种全库计数。
    // 默认忽略此项；同时校验两条检索路径的总数相同，耗时输出本身不是性能阈值断言。
    #[test]
    #[ignore = "manual benchmark: set LOGI_BENCH_ROWS to choose row count"]
    fn benchmark_keyword_count_and_page_against_instr() -> Result<()> {
        use std::time::Instant;

        let rows: usize = std::env::var("LOGI_BENCH_ROWS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(20_000);
        let dir = Temp::new()?;
        let mut db = LogDb::open(&dir.0)?;
        let load_start = Instant::now();
        for chunk in (0..rows).collect::<Vec<_>>().chunks(500) {
            let batch: Vec<Row> = chunk
                .iter()
                .map(|&i| Row {
                    id: i as u64 + 1,
                    timestamp: 1_700_000_000 + (i / 7) as i64,
                    category: if i % 10 == 0 { "网络" } else if i % 5 == 0 { "开奖" } else { "常规" }.into(),
                    line: format!(
                        "[2026-01-01 00:00:00] 房间 {} · 抽奖 {} · 用户 {} · {}",
                        1000 + i % 50,
                        i / 3,
                        100000 + i % 977,
                        if i % 50 == 0 {
                            "needle 中奖名单 A_B% \"quoted\""
                        } else if i % 7 == 0 {
                            "普通诊断 alpha beta"
                        } else {
                            "常规轮询结果 主播名 状态正常"
                        }
                    ),
                    ..Default::default()
                })
                .collect();
            db.write(&batch)?;
        }
        let load = load_start.elapsed();
        let keyword = "needle";
        let runs = 15;
        let limit = 50usize;
        assert_index_synced(&db)?;

        let mut legacy_total = 0i64;
        let start = Instant::now();
        for _ in 0..runs {
            let total: i64 = db.db.query_row(
                "SELECT count(*) FROM logs WHERE instr(lower(line),?)>0",
                [keyword],
                |r| r.get(0),
            )?;
            legacy_total += total;
            let mut stmt = db.db.prepare(
                "SELECT seq FROM logs WHERE instr(lower(line),?)>0 ORDER BY at DESC,seq DESC LIMIT ? OFFSET 0",
            )?;
            let page = stmt
                .query_map(params![keyword, limit as i64], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(page.len(), total.min(limit as i64) as usize);
        }
        let legacy = start.elapsed();

        let filter = Filter { keyword: keyword.into(), ..Default::default() };
        let mut indexed_total = 0usize;
        let start = Instant::now();
        for _ in 0..runs {
            // 清掉分页游标缓存，每次都实测 FTS count + 分页两条查询。
            db.last_page = None;
            let page = db.query(&filter, 0, limit)?;
            indexed_total += page.total;
            assert_eq!(page.rows.len(), page.total.min(limit));
        }
        let indexed = start.elapsed();
        assert_eq!(legacy_total as usize, indexed_total);

        let mut counted = 0i64;
        let start = Instant::now();
        for _ in 0..runs {
            counted = db.db.query_row("SELECT count(*) FROM logs", [], |r| r.get(0))?;
        }
        let legacy_count = start.elapsed();
        let mut cached_count = 0i64;
        let start = Instant::now();
        for _ in 0..runs {
            cached_count = db.db.query_row("SELECT rows FROM log_stats WHERE singleton=1", [], |r| r.get(0))?;
        }
        let stats_count = start.elapsed();
        assert_eq!(counted, cached_count);

        let millis = |duration: Duration| duration.as_secs_f64() * 1000.0 / runs as f64;
        eprintln!(
            "log_db benchmark: rows={rows}, runs={runs}, sqlite={}, debug_assertions={}, load_ms={:.1}, legacy_keyword_count_page_ms={:.3}, fts_keyword_count_page_ms={:.3}, speedup={:.1}x, legacy_count_ms={:.4}, stats_count_ms={:.4}",
            rusqlite::version(),
            cfg!(debug_assertions),
            load.as_secs_f64() * 1000.0,
            millis(legacy),
            millis(indexed),
            legacy.as_secs_f64() / indexed.as_secs_f64(),
            millis(legacy_count),
            millis(stats_count),
        );
        Ok(())
    }

    // 直接打开已经发布的三版库：fixture 不复用本模块的 schema 常量，验证旧数据的检索、正文隔离、导出和删除。
    #[test]
    fn existing_schema_three_fixture_migrates_to_v4_and_keeps_operations_scoped() -> Result<()> {
        let dir = Temp::new()?;
        let path = dir.0.join("logs.db");
        let old = Connection::open(&path)?;
        old.execute_batch(
            r#"
            PRAGMA application_id=1112297287;
            PRAGMA user_version=3;
            CREATE TABLE log_state (run INTEGER NOT NULL);
            INSERT INTO log_state VALUES (6);
            CREATE TABLE logs (
                seq INTEGER PRIMARY KEY AUTOINCREMENT,
                run INTEGER NOT NULL,
                id INTEGER NOT NULL,
                at INTEGER NOT NULL,
                category TEXT NOT NULL,
                line TEXT NOT NULL,
                request_id INTEGER,
                response TEXT,
                UNIQUE(run,id)
            );
            CREATE INDEX logs_time ON logs(at,seq);
            CREATE INDEX logs_category ON logs(category,at,seq);
            CREATE INDEX logs_run ON logs(run,at,seq);
            CREATE INDEX logs_response ON logs(run,request_id) WHERE response IS NOT NULL;
            CREATE VIRTUAL TABLE logs_fts USING fts5(
                folded, content='', contentless_delete=1,
                tokenize='trigram case_sensitive 1 remove_diacritics 0'
            );
            CREATE TABLE log_stats(
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                rows INTEGER NOT NULL
            );
            INSERT INTO logs(run,id,at,category,line,request_id,response) VALUES
                (4,10,100,'网络','legacy needle run4',77,'{"body":"fixture-run4"}'),
                (5,10,200,'网络','legacy needle run5',77,'{"body":"fixture-run5"}'),
                (4,11,110,'常规','legacy keeper',NULL,NULL),
                (6,12,300,'网络','unrelated row',88,'{"body":"fixture-unrelated"}');
            INSERT INTO log_stats(singleton,rows) SELECT 1,count(*) FROM logs;
            INSERT INTO logs_fts(rowid,folded) VALUES
                (1,'legacy needle run4'),
                (2,'legacy needle run5'),
                (3,'legacy keeper'),
                (4,'unrelated row');
            CREATE TRIGGER logs_fts_insert AFTER INSERT ON logs BEGIN
                INSERT INTO logs_fts(rowid,folded) VALUES(new.seq,logs_fold(new.line));
                UPDATE log_stats SET rows=rows+1 WHERE singleton=1;
            END;
            CREATE TRIGGER logs_fts_delete AFTER DELETE ON logs BEGIN
                DELETE FROM logs_fts WHERE rowid=old.seq;
                UPDATE log_stats SET rows=rows-1 WHERE singleton=1;
            END;
            CREATE TRIGGER logs_fts_update AFTER UPDATE OF line,seq ON logs BEGIN
                DELETE FROM logs_fts WHERE rowid=old.seq;
                INSERT INTO logs_fts(rowid,folded) VALUES(new.seq,logs_fold(new.line));
            END;
            "#,
        )?;

        let schema_snapshot = |db: &Connection| -> Result<(i64, i64, Vec<String>, Vec<String>)> {
            let application_id = db.query_row("PRAGMA application_id", [], |r| r.get(0))?;
            let user_version = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
            let mut columns = db.prepare("PRAGMA table_info(logs)")?;
            let columns = columns
                .query_map([], |r| {
                    Ok(format!(
                        "{}:{}:{}",
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut objects = db.prepare(
                "SELECT type || ':' || name || ':' || coalesce(sql,'')
                 FROM sqlite_master
                 WHERE name='log_state' OR name LIKE 'logs%'
                 ORDER BY type,name",
            )?;
            let objects = objects
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((application_id, user_version, columns, objects))
        };

        let before = schema_snapshot(&old)?;
        assert_eq!(before.0, 1112297287);
        assert_eq!(before.1, 3);
        assert!(!before.2.iter().any(|column| column.starts_with("request_template:")));
        drop(old);

        let mut db = LogDb::open(&dir.0)?;
        let after = schema_snapshot(&db.db)?;
        assert_eq!(after.0, before.0);
        assert_eq!(after.1, 4);
        assert_eq!(&after.2[..before.2.len()], before.2.as_slice());
        assert_eq!(after.2.last().map(String::as_str), Some("request_template:TEXT:0"));
        let objects_without_logs_table = |objects: &[String]| objects.iter().filter(|object| !object.starts_with("table:logs:") && !object.starts_with("index:logs_template:")).cloned().collect::<Vec<_>>();
        assert_eq!(objects_without_logs_table(&after.3), objects_without_logs_table(&before.3));
        assert_index_synced(&db)?;

        let all = db.query(&Filter::default(), 0, 20)?;
        assert_eq!(all.count, 4);
        let unrelated = all.rows.iter().find(|row| row.line == "unrelated row").unwrap();
        assert_eq!(db.response(unrelated.seq)?.as_deref(), Some("{\"body\":\"fixture-unrelated\"}"));
        assert_eq!(db.request_template(unrelated.seq)?, None);

        let needle = Filter { keyword: "needle".into(), ..Default::default() };
        let hits = db.query(&needle, 0, 20)?;
        assert_eq!(hits.total, 2);
        let run4 = hits.rows.iter().find(|row| row.line.ends_with("run4")).unwrap();
        let run5 = hits.rows.iter().find(|row| row.line.ends_with("run5")).unwrap();
        assert_eq!(run4.request_id, Some(77));
        assert_eq!(run5.request_id, Some(77));
        assert_eq!(db.response(run4.seq)?.as_deref(), Some("{\"body\":\"fixture-run4\"}"));
        assert_eq!(db.response(run5.seq)?.as_deref(), Some("{\"body\":\"fixture-run5\"}"));

        let export_path = db.export(&needle, false)?;
        let exported = fs::read_to_string(&export_path)?;
        assert!(exported.contains("legacy needle run4"));
        assert!(exported.contains("legacy needle run5"));
        assert!(!exported.contains("fixture-run4"));
        assert!(!exported.contains("fixture-run5"));

        let deleted = db.delete(&Filter { snapshot: Some(hits.snapshot), ..needle.clone() })?;
        assert_eq!(deleted.count, 2);
        assert_index_synced(&db)?;
        assert_eq!(db.query(&needle, 0, 20)?.total, 0);
        assert_eq!(db.response(run4.seq)?, None);
        assert_eq!(db.response(run5.seq)?, None);
        assert_eq!(schema_snapshot(&db.db)?.1, 4);
        drop(db);

        let mut reopened = LogDb::open(&dir.0)?;
        let reopened_schema = schema_snapshot(&reopened.db)?;
        assert_eq!(reopened_schema.1, 4);
        assert_eq!(reopened_schema.2.iter().filter(|column| column.starts_with("request_template:")).count(), 1);
        assert_index_synced(&reopened)?;
        let remaining = reopened.query(&Filter::default(), 0, 20)?;
        assert_eq!(remaining.count, 2);
        let remaining_unrelated = remaining.rows.iter().find(|row| row.line == "unrelated row").unwrap();
        assert_eq!(reopened.response(remaining_unrelated.seq)?.as_deref(), Some("{\"body\":\"fixture-unrelated\"}"));
        assert!(remaining.rows.iter().any(|row| row.line == "legacy keeper"));
        Ok(())
    }
}
