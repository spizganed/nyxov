//! Frame buffer pool for the backends that copy each frame.

use std::sync::Arc;

/// Buffers that the pool keeps. The channel holds 3 frames (Windows: 8) and
/// the consumer keeps about 2 more.
pub(crate) const POOL_MAX: usize = if cfg!(windows) { 11 } else { 6 };

/// Returns the index of a pool buffer of `len` bytes that no consumer
/// holds, so the caller can write it with `Arc::get_mut`. Allocates when
/// all buffers are in use.
pub(crate) fn pool_take(pool: &mut Vec<Arc<Vec<u8>>>, len: usize) -> usize {
    pool.retain(|b| b.len() == len);
    if let Some(i) = pool.iter_mut().position(|b| Arc::get_mut(b).is_some()) {
        return i;
    }
    if pool.len() >= POOL_MAX {
        pool.remove(0);
    }
    pool.push(Arc::new(vec![0; len]));
    pool.len() - 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_free_buffers() {
        let mut pool = Vec::new();
        let i = pool_take(&mut pool, 8);
        let held = Arc::clone(&pool[i]);
        // In use: a second buffer.
        let j = pool_take(&mut pool, 8);
        assert_ne!(i, j);
        assert_eq!(pool.len(), 2);
        drop(held);
        // Both free now: reuse, no growth.
        pool_take(&mut pool, 8);
        assert_eq!(pool.len(), 2);
        // A new size drops the old buffers.
        pool_take(&mut pool, 4);
        assert_eq!(pool.len(), 1);
        // Never more than POOL_MAX.
        let held: Vec<_> = (0..POOL_MAX + 4)
            .map(|_| {
                let k = pool_take(&mut pool, 4);
                Arc::clone(&pool[k])
            })
            .collect();
        assert!(pool.len() <= POOL_MAX);
        drop(held);
    }
}
