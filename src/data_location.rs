//! 默认目录是单实例锁和位置记录的稳定锚点。切换在下次启动、任何服务启动前完成。
//! 只在新目录建副本，最后原子提交指针；不覆盖、改名、清理原目录或已有目标。
use super::{copy_stable, counts, db, exists, file_revision, integrity, plain_dir, snapshot};
use crate::{backup_bundle, instance::InstanceGuard, store};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
    time::SystemTime,
};
use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;

const STATE: &str = "data-location-v1.json";
const TAG: &str = "migrated-from-v1.json";
const FOLDER: &str = "BiliLotteryRust-Data";
const LIMIT: usize = 32768;

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Destination {
    path: PathBuf,
    generation: String,
}

#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
enum Change {
    Migrate(PathBuf),
    Rollback,
}

#[derive(Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct State {
    active: Option<Destination>,
    pending: Option<Change>,
}

fn load(home: &Path) -> Result<State> {
    let path = home.join(STATE);
    if !exists(&path)? {
        return Ok(State::default());
    }
    ensure!(file_revision(&path)?.is_some(), "位置记录不是独立普通文件");
    let bytes = store::read_limited(&path, LIMIT)?.context("位置记录已变化")?;
    serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("数据目录位置记录损坏，请核对备份；未自动切回旧库"))
}

fn save(home: &Path, state: &State) -> Result<()> {
    let data = serde_json::to_vec_pretty(state)?;
    ensure!(data.len() <= LIMIT, "目录路径过长");
    store::atomic_write(&home.join(STATE), &data)
}

// 仅允许 Windows 本机固定盘上已有的普通父目录，不接受 UNC、设备路径或目录联接。
fn check_target(home: &Path, path: &Path) -> Result<()> {
    let parent = path.parent().context("缺少上级目录")?;
    ensure!(
        path.file_name().is_some_and(|n| n == FOLDER) && path.is_absolute(),
        "迁移目录名称不正确"
    );
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        anyhow::bail!("请选择本机固定盘")
    };
    ensure!(
        matches!(prefix.kind(), Prefix::Disk(_))
            && !path.components().any(|p| p == Component::ParentDir),
        "请选择本机固定盘"
    );
    let root = path.ancestors().last().context("盘符无效")?;
    let drive: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    // 安全条件：drive 为以零结尾的盘符根目录，调用期间保持存活。DRIVE_FIXED = 3。
    ensure!(
        unsafe { GetDriveTypeW(drive.as_ptr()) } == 3,
        "只支持本机固定盘"
    );
    let home = home.canonicalize()?;
    for part in parent.ancestors() {
        plain_dir(part)?;
        ensure!(
            !part
                .canonicalize()?
                .as_os_str()
                .eq_ignore_ascii_case(home.as_os_str()),
            "目标不得位于默认数据目录内"
        );
    }
    Ok(())
}

fn queue(home: &Path, change: Option<Change>) -> Result<()> {
    let mut state = load(home)?;
    match &change {
        Some(Change::Migrate(path)) => {
            ensure!(state.active.is_none(), "已有迁移目录");
            check_target(home, path)?;
            ensure!(!exists(path)?, "目标子目录已存在，请改选父目录");
        }
        Some(Change::Rollback) => ensure!(state.active.is_some(), "当前已在默认目录"),
        None => {}
    }
    state.pending = change;
    save(home, &state)
}

pub(crate) fn plan(parent: Option<PathBuf>, cancel: bool) -> Result<String> {
    let home = store::default_dir();
    if cancel {
        queue(&home, None)?;
        return Ok("已取消待执行的目录切换，当前目录不变。".into());
    }
    let change = parent.map_or(Change::Rollback, |path| Change::Migrate(path.join(FOLDER)));
    queue(&home, Some(change))?;
    Ok("已登记。请安全退出并重新启动，届时再次确认；本次运行仍使用原目录。".into())
}

pub(crate) fn status() -> Result<String> {
    let state = load(&store::default_dir())?;
    let pending = match state.pending {
        Some(Change::Migrate(path)) => format!("下次启动待确认：迁移到 {}", path.display()),
        Some(Change::Rollback) => "下次启动待确认：切回原目录（不合并）".into(),
        None => "未安排切换".into(),
    };
    Ok(format!("当前目录：{}\n{pending}", store::dir().display()))
}

fn validate(home: &Path, dest: &Destination) -> Result<()> {
    check_target(home, &dest.path)?;
    plain_dir(&dest.path)?;
    let tag = dest.path.join(TAG);
    ensure!(
        file_revision(&tag)?.is_some()
            && store::read_limited(&tag, LIMIT)? == Some(serde_json::to_vec(dest)?),
        "目标标记不符"
    );
    if !exists(&dest.path.join("bundle-recovery.json"))? {
        ensure!(
            file_revision(&dest.path.join("data.db"))?.is_some(),
            "目标账本缺失或不是独立文件"
        );
    }
    Ok(())
}

fn clean_exit(dir: &Path) -> Result<()> {
    backup_bundle::ensure_no_pending(dir)?;
    ensure!(
        !exists(&dir.join("run-state.json"))?,
        "上次运行未正常退出，先正常启动并退出后再试"
    );
    Ok(())
}

fn migrate(home: &Path, target: PathBuf) -> Result<(Destination, InstanceGuard)> {
    clean_exit(home)?;
    check_target(home, &target)?;
    fs::create_dir(&target).context("仅允许新建目标目录，不覆盖现有目录")?;
    plain_dir(&target)?;
    let lock = InstanceGuard::acquire(&target)?.context("目标目录正在使用")?;
    // 不复制会话、WebDAV 密文、网页登录缓存、日志和任意用户文件。
    snapshot(home, &target)?;
    {
        let copy = db::read_only(&target)?;
        integrity(&copy)?;
        ensure!(
            counts(&copy)? == counts(&db::read_only(home)?)?,
            "新旧账本数量核对失败"
        );
    }
    for name in [
        "config.json",
        "ui-preferences.json",
        "ui-profiles.json",
        "automation.json",
        "backup-options.json",
        "resource-baseline.json",
    ] {
        let from = home.join(name);
        if exists(&from)? {
            let revision = file_revision(&from)?.context("本机配置不是独立文件")?;
            ensure!(revision.size <= 2 * 1024 * 1024, "配置文件过大");
            let to = target.join(name);
            copy_stable(&from, &revision, &to)?;
            ensure!(fs::read(from)? == fs::read(to)?, "配置副本校验失败");
        }
    }
    store::load_from(target.join("config.json"))?;
    crate::ui_layout::Preferences::load(&target)?;
    let generation = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_nanos()
        .to_string();
    let dest = Destination {
        path: target,
        generation,
    };
    let mut tag = fs::File::create_new(dest.path.join(TAG))?;
    serde_json::to_writer(&mut tag, &dest)?;
    tag.sync_all()?;
    drop(tag);
    validate(home, &dest)?;
    Ok((dest, lock))
}

type Locks = (InstanceGuard, Option<InstanceGuard>);

// 在启动账本和日志线程之前执行。先消费一次性意图，避免中断后自动反复迁移。
fn choose(
    home: &Path,
    force_back: bool,
    confirm: impl FnOnce(&str) -> bool,
) -> Result<(PathBuf, Option<InstanceGuard>, bool)> {
    let mut state = load(home)?;
    let mut pending = state.pending.take();
    if pending.is_some() {
        save(home, &state)?;
    }
    if force_back {
        ensure!(state.active.is_some(), "当前没有已迁移目录");
        pending = Some(Change::Rollback);
    }
    if let Some(change) = pending {
        let prompt = match &change {
            Change::Migrate(path) => format!("将账本与设置从 {} 复制到 {} 并切换？请确认是本机私有目录。\n不复制登录、WebDAV 凭据、日志、图片、导出与备份。原目录保留，新目录请重新登录。", home.display(), path.display()),
            Change::Rollback => format!("切回迁移前的 {}？\n注意：两个目录不会合并。新目录中的记录仍在原处，旧账本不含迁移后的参与记录。请先核对以免重复操作。", home.display()),
        };
        if confirm(&prompt) {
            match change {
                Change::Migrate(path) => {
                    ensure!(state.active.is_none(), "请先回到默认目录");
                    let (dest, lock) = migrate(home, path)
                        .context("迁移未提交，默认目录仍有效；请检查目标目录及空间")?;
                    let root = dest.path.clone();
                    state.active = Some(dest);
                    save(home, &state)?;
                    return Ok((root, Some(lock), true));
                }
                Change::Rollback => {
                    let active = state.active.as_ref().context("没有可回退目录")?;
                    if !force_back {
                        clean_exit(&active.path)?;
                    }
                    clean_exit(home)?;
                    db::check_before_start(home)?;
                    save(home, &State::default())?;
                    return Ok((home.to_owned(), None, true));
                }
            }
        }
    }
    let Some(dest) = state.active else {
        return Ok((home.to_owned(), None, false));
    };
    validate(home, &dest).context(
        "迁移目标不可用，未自动回退或创建空库。请恢复目标或使用 --rollback-data-dir 核对后回退",
    )?;
    let lock = InstanceGuard::acquire(&dest.path)?.context("目标目录正在使用")?;
    Ok((dest.path, Some(lock), false))
}

pub(crate) fn open(
    home: &Path,
    preview: bool,
    confirm: impl FnOnce(&str) -> bool,
    changed: &mut bool,
) -> Result<Option<Locks>> {
    let Some(anchor) = InstanceGuard::acquire(home)? else {
        return Ok(None);
    };
    if preview {
        return Ok(Some((anchor, None)));
    }
    let (dir, extra, switched) = choose(
        home,
        std::env::args_os().any(|a| a == "--rollback-data-dir"),
        confirm,
    )?;
    store::select_dir(dir)?;
    *changed = switched;
    Ok(Some((anchor, extra)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::database::tests::Sandbox;

    #[test]
    fn offline_migration_requires_confirmation_validates_and_rolls_back_without_overwriting(
    ) -> Result<()> {
        let home = Sandbox::new();
        let base = Sandbox::new();
        let target = base.0.join(FOLDER);
        drop(db::open(&home.0)?);
        fs::write(home.0.join("session.dpapi"), b"local-only")?;
        fs::write(home.0.join("config.json"), br#"{"rooms":[42]}"#)?;
        let plan = || queue(&home.0, Some(Change::Migrate(target.clone())));
        plan()?;
        assert!(!choose(&home.0, false, |_| false)?.2);
        assert!(!target.exists());
        plan()?;
        let (actual, lock, changed) = choose(&home.0, false, |_| true)?;
        assert!(changed && actual == target && !target.join("session.dpapi").exists());
        assert_eq!(
            store::load_from(target.join("config.json"))?.rooms,
            vec![42]
        );
        assert!(InstanceGuard::acquire(&target)?.is_none());
        drop(lock);
        assert_eq!(choose(&home.0, false, |_| panic!())?.0, target);
        queue(&home.0, Some(Change::Rollback))?;
        assert_eq!(choose(&home.0, false, |_| true)?.0, home.0);
        assert!(target.join("data.db").exists() && plan().is_err());
        db::check_before_start(&home.0)
    }

    #[test]
    fn recovery_markers_stale_targets_and_nested_destinations_fail_closed() -> Result<()> {
        let home = Sandbox::new();
        let base = Sandbox::new();
        drop(db::open(&home.0)?);
        let target = base.0.join(FOLDER);
        assert!(queue(&home.0, Some(Change::Migrate(home.0.join(FOLDER)))).is_err());
        fs::write(home.0.join("run-state.json"), b"interrupted")?;
        queue(&home.0, Some(Change::Migrate(target.clone())))?;
        assert!(choose(&home.0, false, |_| true).is_err());
        assert!(!target.exists());
        let dest = Destination {
            path: target.clone(),
            generation: "old".into(),
        };
        save(
            &home.0,
            &State {
                active: Some(dest),
                pending: None,
            },
        )?;
        assert!(choose(&home.0, false, |_| false).is_err());
        assert!(!target.exists());
        fs::remove_file(home.0.join("run-state.json"))?;
        assert!(choose(&home.0, true, |_| false).is_err());
        assert!(load(&home.0)?.active.is_some());
        assert_eq!(choose(&home.0, true, |_| true)?.0, home.0);
        assert!(load(&home.0)?.active.is_none());
        Ok(())
    }

    #[test]
    fn failed_copy_never_publishes_a_target_or_overwrites_other_files() -> Result<()> {
        let home = Sandbox::new();
        let base = Sandbox::new();
        let target = base.0.join(FOLDER);
        drop(db::open(&home.0)?);
        queue(&home.0, Some(Change::Migrate(target.clone())))?;
        fs::create_dir(&target)?;
        fs::write(target.join("data.db"), b"foreign")?;
        assert!(choose(&home.0, false, |_| true).is_err());
        assert_eq!(fs::read(target.join("data.db"))?, b"foreign");
        assert_eq!(choose(&home.0, false, |_| panic!())?.0, home.0);
        let other = Sandbox::new();
        fs::write(home.0.join("ui-preferences.json"), b"invalid")?;
        queue(&home.0, Some(Change::Migrate(other.0.join(FOLDER))))?;
        assert!(choose(&home.0, false, |_| true).is_err());
        assert_eq!(choose(&home.0, false, |_| panic!())?.0, home.0);
        db::check_before_start(&home.0)?;
        Ok(())
    }
}
