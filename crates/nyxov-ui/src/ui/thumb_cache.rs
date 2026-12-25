//! Image cache of the library cards: keeps the last `CAP` decoded
//! thumbnails and drops the least recently drawn ones (RAM and GPU
//! texture). gpui's global asset cache never evicts.

use std::collections::HashMap;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext, Context, Entity, ImageCache, ImageCacheError, ImageCacheItem, RenderImage,
    Resource, Window,
};

/// About 920 KB per decoded thumbnail: ~100 MB. Far above one screen.
const CAP: usize = 110;

#[derive(Default)]
pub struct ThumbCache {
    items: HashMap<Resource, (ImageCacheItem, u64)>,
    tick: u64,
}

impl ThumbCache {
    pub fn new(cx: &mut App) -> Entity<Self> {
        let e = cx.new(|_: &mut Context<Self>| Self::default());
        cx.observe_release(&e, |this, cx| {
            for (item, _) in std::mem::take(&mut this.items).into_values() {
                if let Some(Ok(image)) = item.get() {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        e
    }
}

impl ImageCache for ThumbCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.tick += 1;
        let tick = self.tick;
        if !self.items.contains_key(resource) && self.items.len() >= CAP {
            // Evict the oldest. Cards drawn this frame carry the newest ticks.
            let oldest = self
                .items
                .iter()
                .min_by_key(|(_, (_, t))| *t)
                .map(|(k, _)| k.clone());
            if let Some((item, _)) = oldest.and_then(|k| self.items.remove(&k))
                && let Some(Ok(image)) = item.get()
            {
                cx.drop_image(image, Some(window));
            }
        }
        let entry = self
            .items
            .entry(resource.clone())
            .or_insert_with(|| (ImageCacheItem::new(resource, cx), tick));
        entry.1 = tick;
        entry.0.use_image(window)
    }
}
