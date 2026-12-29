use std::num::NonZero;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

/// Starting a thread takes about as long as looking through a few blocks.
const WORTH_A_THREAD: usize = 8;

/// Goes through `0..count` on all cores. Every thread builds up a result of its own, and these are
/// merged at the end, so the threads never wait for each other.
pub fn fold<T: Send>(
    count: usize,
    start: impl Fn() -> T + Sync,
    step: impl Fn(&mut T, usize) + Sync,
    mut merge: impl FnMut(&mut T, T),
) -> T {
    let next = AtomicUsize::new(0);
    let work = || {
        let mut result = start();
        loop {
            // Whoever is done takes the next one, so a slow one holds up nobody.
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= count {
                return result;
            }
            step(&mut result, i);
        }
    };

    let threads = thread::available_parallelism()
        .map_or(1, NonZero::get)
        .min(count.div_ceil(WORTH_A_THREAD));
    thread::scope(|scope| {
        let others: Vec<_> = (1..threads).map(|_| scope.spawn(work)).collect();
        let mut result = work();
        for other in others {
            merge(
                &mut result,
                other.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            );
        }
        result
    })
}

/// The results for all of `0..count`, in order.
pub fn map<T: Send>(count: usize, of: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let mut results = fold(
        count,
        Vec::new,
        |results, i| results.push((i, of(i))),
        |all, other| all.extend(other),
    );
    results.sort_unstable_by_key(|(i, _)| *i);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_done_once_and_in_order() {
        assert_eq!(map(1000, |i| i * 2), (0..1000).map(|i| i * 2).collect::<Vec<_>>());
        assert_eq!(fold(1000, || 0, |sum, i| *sum += i, |a, b| *a += b), 499_500);
        assert_eq!(map(0, |i| i), []);
    }
}
