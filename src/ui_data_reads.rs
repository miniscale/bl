//! 后台真实读库任务的存活计数，与页面展示的 busy 和请求代次独立。
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[derive(Default)]
pub(super) struct Reads(Arc<AtomicUsize>);

impl Reads {
    pub(super) fn active(&self) -> usize {
        self.0.load(Ordering::Acquire)
    }

    pub(super) fn try_acquire(&self, blocked: bool) -> Option<Lease> {
        (!blocked).then(|| self.acquire())
    }

    // 调用方在界面线程完成门禁检查后同步领取，再将不可复制的租约移入唯一后台任务。
    pub(super) fn acquire(&self) -> Lease {
        self.0.fetch_add(1, Ordering::AcqRel);
        Lease(self.0.clone())
    }
}

pub(super) struct Lease(Arc<AtomicUsize>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

// 字段声明顺序也是丢包顺序：读连接先释放，结果随后，租约最后释放。
pub(super) struct Completion<R, T> {
    pub reader: R,
    pub result: T,
    pub lease: Lease,
}

impl<R, T> Completion<R, T> {
    pub(super) fn accept(
        self,
        current: bool,
        cache: &mut R,
        busy: &mut bool,
        keep: bool,
    ) -> Option<(T, Lease)> {
        let Self {
            reader,
            result,
            lease,
        } = self;
        if !current {
            drop(reader);
            drop(result);
            drop(lease);
            return None;
        }
        if keep {
            *cache = reader;
        } else {
            drop(reader);
        }
        *busy = false;
        Some((result, lease))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Connection(Arc<AtomicUsize>);
    impl Drop for Connection {
        fn drop(&mut self) {
            assert!(
                self.0.load(Ordering::Acquire) > 0,
                "连接必须先于读取租约释放"
            );
        }
    }
    #[test]
    fn parallel_leases_survive_cleared_display_busy_and_release_individually() {
        let reads = Reads::default();
        let first = reads.acquire();
        let second = reads.acquire();
        let display_busy = false;
        assert!(!display_busy && reads.active() == 2);
        drop(first);
        assert_eq!(reads.active(), 1);
        drop(second);
        assert_eq!(reads.active(), 0);
    }
    #[test]
    fn dropped_owner_and_stale_or_error_completion_release_connection_before_lease() {
        for mode in 0..3 {
            let reads = Reads::default();
            let packet = Completion {
                reader: Some(Connection(reads.0.clone())),
                result: Err::<(), _>("read failed"),
                lease: reads.acquire(),
            };
            let mut busy = true;
            let mut cache = None;
            match mode {
                0 => drop(packet),
                1 => {
                    assert!(packet.accept(false, &mut cache, &mut busy, false).is_none());
                    assert!(busy);
                }
                _ => {
                    let (result, lease) =
                        packet.accept(true, &mut cache, &mut busy, false).unwrap();
                    assert!(result.is_err());
                    assert!(!busy);
                    drop(lease);
                }
            }
            assert_eq!(reads.active(), 0);
        }
    }
    #[test]
    fn accepted_connection_is_cached_before_lease_is_released() {
        let reads = Reads::default();
        let mut cache = None;
        let mut busy = true;
        let packet = Completion {
            reader: Some(7),
            result: Ok::<_, ()>(42),
            lease: reads.acquire(),
        };
        let (result, lease) = packet.accept(true, &mut cache, &mut busy, true).unwrap();
        assert_eq!(result, Ok(42));
        assert_eq!(cache, Some(7));
        assert!(!busy);
        assert_eq!(reads.active(), 1);
        drop(lease);
        assert_eq!(reads.active(), 0);
    }
}
