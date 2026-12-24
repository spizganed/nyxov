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

/// Textures that a [`texture_take`] pool keeps: 8 in the channel, up to 5 in
/// NVENC (4 B-frames), the last one for repeats, the one on its way to the
/// encoder and the one that the capture writes.
#[cfg(any(windows, test))]
pub(crate) const TEXTURES_MAX: usize = 16;

/// Returns the index of a pool texture of `size` that no frame holds. `make`
/// makes a new one when there is none. `None`: frames hold all of them.
///
/// Textures of an old size stay, and make room only in a full pool. The
/// encoder keeps every texture that it got, so a game that switches the
/// display mode back and forth must not get new ones each time.
#[cfg(any(windows, test))]
pub(crate) fn texture_take<T, E>(
    pool: &mut Vec<((u32, u32), T, Arc<()>)>,
    size: (u32, u32),
    make: impl FnOnce() -> Result<T, E>,
) -> Result<Option<usize>, E> {
    if let Some(i) = pool
        .iter_mut()
        .position(|(s, _, hold)| *s == size && Arc::get_mut(hold).is_some())
    {
        return Ok(Some(i));
    }
    if pool.len() >= TEXTURES_MAX {
        let old = pool
            .iter_mut()
            .position(|(_, _, hold)| Arc::get_mut(hold).is_some());
        let Some(i) = old else {
            return Ok(None);
        };
        pool.remove(i);
    }
    pool.push((size, make()?, Arc::new(())));
    Ok(Some(pool.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn textures_come_back_after_a_size_change() {
        let mut pool = Vec::new();
        let mut made = 0;
        let mut take = |pool: &mut Vec<_>, size| {
            let i = texture_take(pool, size, || {
                made += 1;
                Ok::<_, ()>(made)
            });
            i.unwrap().map(|i| {
                let (_, id, hold): &(_, i32, Arc<()>) = &pool[i];
                (*id, Arc::clone(hold))
            })
        };
        let (a, b) = ((1920, 1080), (1280, 960));
        let first = take(&mut pool, a).unwrap();
        // Held by a frame: another texture.
        assert_eq!(take(&mut pool, a).unwrap().0, 2);
        // Another size, then back: the same textures again.
        assert_eq!(take(&mut pool, b).unwrap().0, 3);
        assert_eq!(take(&mut pool, a).unwrap().0, 2);
        drop(first);
        assert_eq!(take(&mut pool, a).unwrap().0, 1);
        // Frames hold all textures: none left, and the pool does not grow.
        // The free one of the old size made room.
        let held: Vec<_> = std::iter::from_fn(|| take(&mut pool, a)).collect();
        assert_eq!(held.len(), TEXTURES_MAX);
        assert_eq!(pool.len(), TEXTURES_MAX);
        assert!(pool.iter().all(|t| t.0 == a));
        drop(held);
        assert!(take(&mut pool, b).is_some());
        assert_eq!(pool.len(), TEXTURES_MAX);
    }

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
