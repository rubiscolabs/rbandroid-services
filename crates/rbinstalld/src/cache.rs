//! `freeCache`: delete app caches until enough space is free (`CacheTracker.cpp`, `CacheItem.cpp`,
//! `InstalldNativeService.cpp: freeCache`, strategy "V2").
//!
//! Each uid gets a tracker with the size of its `cache` + `code_cache` dirs and a quota
//! (`setAppQuota`, default 64 MiB). Trackers are visited in order of how far over quota they are
//! (`cacheUsed * 10000 / quota`); from the most over-quota one the oldest, deepest, non-directory
//! cache item is purged first. Apps under their quota are left alone unless
//! `FLAG_FREE_CACHE_V2_DEFY_QUOTA`. Items under a directory marked with the `user.cache_group`
//! xattr are one unit; files under `user.cache_tombstone` are truncated instead of unlinked.
//! `FLAG_FREE_CACHE_NOOP` runs the algorithm without deleting; `..._DEFY_TARGET_FREE_BYTES` ignores
//! the free-space target.

use std::collections::BTreeMap;

use crate::fs::{FileType, Fs};
use crate::fsutil::*;
use crate::ids::*;
use crate::layout::*;
use crate::ops::Installd;
use crate::types::*;
use crate::validate::*;

/// `CacheItem`: one deletable thing in a cache dir.
#[derive(Debug, Clone)]
pub struct CacheItem {
    path: String,
    level: u32,
    directory: bool,
    size: i64,
    modified: i64,
    group: bool,
    tombstone: bool,
}

impl CacheItem {
    /// `CacheItem::purge`: unlink a file (truncate it when under a tombstone), remove a directory tree.
    fn purge(&self, fs: &dyn Fs) -> i32 {
        let mut res = 0;
        if self.directory {
            fn rm(fs: &dyn Fs, p: &str, tombstone: bool, res: &mut i32) {
                let Ok(entries) = fs.read_dir(p) else {
                    *res = -1;
                    return;
                };
                for e in entries {
                    let cp = format!("{p}/{}", e.name);
                    match e.ftype {
                        FileType::Dir => {
                            let t = tombstone || matches!(fs.getxattr(&cp, XATTR_CACHE_TOMBSTONE), Ok(Some(_)));
                            rm(fs, &cp, t, res);
                            if fs.rmdir(&cp).is_err() {
                                *res = -1;
                            }
                        }
                        FileType::File if tombstone => {
                            if fs.truncate(&cp, 0).is_err() {
                                *res = -1;
                            }
                        }
                        _ => {
                            if fs.unlink(&cp).is_err() {
                                *res = -1;
                            }
                        }
                    }
                }
            }
            rm(fs, &self.path, self.tombstone, &mut res);
            if fs.rmdir(&self.path).is_err() {
                res = -1;
            }
        } else if self.tombstone {
            if fs.truncate(&self.path, 0).is_err() {
                res = -1;
            }
        } else if fs.unlink(&self.path).is_err() {
            res = -1;
        }
        res
    }
}

/// `CacheTracker`.
struct Tracker {
    uid: u32,
    data_paths: Vec<String>,
    cache_used: i64,
    cache_quota: i64,
    items: Vec<CacheItem>,
    items_loaded: bool,
}

impl Tracker {
    fn ratio(&self) -> i32 {
        // (the original's int overflows for huge ratios; saturate instead)
        if self.cache_quota == 0 { 0 } else { ((self.cache_used.saturating_mul(10000)) / self.cache_quota).clamp(i32::MIN as i64, i32::MAX as i64) as i32 }
    }
}

impl Installd {
    /// `CacheTracker::loadStats` (manual measurement: the quota API is unsupported).
    fn load_cache_stats(&self, t: &mut Tracker) {
        t.cache_used = 0;
        for p in &t.data_paths {
            let c = self.read_path_inode(p, "cache", XATTR_INODE_CACHE);
            let cc = self.read_path_inode(p, "code_cache", XATTR_INODE_CODE_CACHE);
            t.cache_used += calculate_tree_size(&*self.fs, &c, SizeFilter::default());
            t.cache_used += calculate_tree_size(&*self.fs, &cc, SizeFilter::default());
        }
    }

    /// `CacheTracker::loadItemsFrom`: every node below `root`, newest-modified bubbled to parents.
    fn load_items_from(&self, root: &str, items: &mut Vec<CacheItem>) {
        let fs = &*self.fs;
        let Ok(root_st) = fs.lstat(root) else { return };
        if !root_st.is_dir() {
            return;
        }
        // Returns the item's final `modified` so the caller can bubble it up.
        fn visit(
            fs: &dyn Fs,
            path: &str,
            level: u32,
            parent: Option<&CacheItem>,
            items: &mut Vec<CacheItem>,
        ) -> Option<i64> {
            let st = fs.lstat(path).ok()?;
            let mut item = CacheItem {
                path: path.to_string(),
                level,
                directory: st.is_dir(),
                size: st.disk_bytes(),
                modified: st.mtime,
                group: parent.is_some_and(|p| p.group),
                tombstone: parent.is_some_and(|p| p.tombstone),
            };
            if st.is_dir() {
                item.group |= matches!(fs.getxattr(path, XATTR_CACHE_GROUP), Ok(Some(_)));
                item.tombstone |= matches!(fs.getxattr(path, XATTR_CACHE_TOMBSTONE), Ok(Some(_)));
                if item.group {
                    // When group, immediately collect everything under the tree as one item.
                    fn agg(fs: &dyn Fs, p: &str, size: &mut i64, modified: &mut i64) {
                        if let Ok(es) = fs.read_dir(p) {
                            for e in es {
                                let cp = format!("{p}/{}", e.name);
                                if let Ok(s) = fs.lstat(&cp) {
                                    *size += s.disk_bytes();
                                    *modified = (*modified).max(s.mtime);
                                    if s.is_dir() {
                                        agg(fs, &cp, size, modified);
                                    }
                                }
                            }
                        }
                    }
                    agg(fs, path, &mut item.size, &mut item.modified);
                    let m = item.modified;
                    items.push(item);
                    return Some(m);
                }
                // not a group: children are items of their own; the dir's time is the newest child's
                let idx = items.len();
                items.push(item.clone());
                if let Ok(entries) = fs.read_dir(path) {
                    for e in entries {
                        if let Some(m) = visit(fs, &format!("{path}/{}", e.name), level + 1, Some(&item), items) {
                            items[idx].modified = items[idx].modified.max(m);
                            item.modified = item.modified.max(m);
                        }
                    }
                }
                return Some(items[idx].modified);
            }
            let m = item.modified;
            items.push(item);
            Some(m)
        }
        // level 0 (the cache dir itself) is not an item
        if let Ok(entries) = fs.read_dir(root) {
            for e in entries {
                visit(fs, &format!("{root}/{}", e.name), 1, None, items);
            }
        }
    }

    /// `CacheTracker::loadItems`: all items, ordered so that the *last* is the first to purge:
    /// newest first, shallower first, directories before files.
    fn load_cache_items(&self, t: &mut Tracker) {
        let mut items = Vec::new();
        for p in t.data_paths.clone() {
            let c = self.read_path_inode(&p, "cache", XATTR_INODE_CACHE);
            let cc = self.read_path_inode(&p, "code_cache", XATTR_INODE_CODE_CACHE);
            self.load_items_from(&c, &mut items);
            self.load_items_from(&cc, &mut items);
        }
        items.sort_by(|a, b| {
            b.modified
                .cmp(&a.modified)
                .then(a.level.cmp(&b.level))
                .then(b.directory.cmp(&a.directory))
        });
        t.items = items;
        t.items_loaded = true;
    }

    /// `freeCache(uuid, targetFreeBytes, flags)`.
    pub fn free_cache(&self, uuid: Option<&str>, target_free_bytes: i64, flags: i32) -> Res<()> {
        check_uuid(uuid)?;
        let data_path = self.layout.data_path(uuid);
        let noop = flags & FLAG_FREE_CACHE_NOOP != 0;
        let defy_target = flags & FLAG_FREE_CACHE_DEFY_TARGET_FREE_BYTES != 0;
        let free_now = |this: &Installd| -> Res<i64> {
            this.fs
                .free_bytes(&data_path)
                .map(|f| f as i64)
                .map_err(|e| error_io(&e, format!("Failed to determine free space for {data_path}")))
        };
        let mut free = free_now(self)?;
        let mut needed = target_free_bytes - free;
        if !defy_target && free >= target_free_bytes {
            return Ok(());
        }
        if flags & FLAG_FREE_CACHE_V2 == 0 {
            return Err(error_code(libc::ENOTSUP, "Legacy cache logic no longer supported"));
        }
        let users = crate::fsutil::get_known_users(&*self.fs, &self.layout, uuid);
        self.with_users_write(&users, || -> Res<()> {
            // 1. create trackers for every known uid
            let mut trackers: BTreeMap<u32, Tracker> = BTreeMap::new();
            for &user in &users {
                let mut roots = vec![
                    self.user_ce_path(uuid, user),
                    self.layout.user_de_path(uuid, user),
                    format!("{}/Android/data/", self.find_media_path(uuid, user)),
                ];
                for ce in [true, false] {
                    let sdk = self.layout.sdk_sandbox_path(uuid, ce, user);
                    for n in subdirs(&*self.fs, &sdk).unwrap_or_default() {
                        roots.push(format!("{sdk}/{n}"));
                    }
                }
                for root in roots {
                    let root = root.trim_end_matches('/').to_string();
                    let Ok(entries) = self.fs.read_dir(&root) else { continue };
                    for e in entries {
                        if e.ftype != FileType::Dir {
                            continue;
                        }
                        let p = format!("{root}/{}", e.name);
                        let Ok(st) = self.fs.lstat(&p) else { continue };
                        let mut uid = st.uid;
                        // cache of an SDK sandbox is attributed to its client app
                        if let Some(client) = multiuser_convert_sdk_sandbox_to_app_uid(uid) {
                            uid = client;
                        }
                        if multiuser_get_app_id(uid) == AID_MEDIA_RW {
                            uid = (multiuser_get_app_id(st.gid).wrapping_sub(AID_EXT_GID_START)).wrapping_add(AID_APP_START);
                        }
                        let t = trackers.entry(uid).or_insert_with(|| {
                            let q = *self.cache_quotas.lock().unwrap().get(&uid).unwrap_or(&0);
                            Tracker {
                                uid,
                                data_paths: vec![],
                                cache_used: 0,
                                cache_quota: if q == 0 { 67_108_864 } else { q },
                                items: vec![],
                                items_loaded: false,
                            }
                        });
                        t.data_paths.push(p);
                    }
                }
            }
            // 2. populate stats
            let mut all: Vec<Tracker> = trackers.into_values().collect();
            for t in &mut all {
                self.load_cache_stats(t);
            }
            // 3. bounce across the trackers, freeing from whichever is the most over quota
            let mut queue: Vec<usize> = (0..all.len()).collect();
            let mut active: Option<usize> = None;
            let pop_max = |q: &mut Vec<usize>, all: &[Tracker]| -> Option<usize> {
                let (pos, _) = q.iter().enumerate().max_by(|x, y| {
                    let (a, b) = (*x.1, *y.1);
                    all[a].ratio().cmp(&all[b].ratio()).then(all[b].uid.cmp(&all[a].uid))
                })?;
                Some(q.remove(pos))
            };
            while active.is_some() || !queue.is_empty() {
                // Only look at apps under quota when explicitly requested.
                if let Some(a) = active
                    && all[a].ratio() < 10000
                    && flags & FLAG_FREE_CACHE_V2_DEFY_QUOTA == 0
                {
                    break;
                }
                // Find the best tracker to work with (swap if the active one is no longer the worst).
                let next_better = match (active, queue.iter().map(|&i| all[i].ratio()).max()) {
                    (Some(a), Some(top)) => all[a].ratio() < top,
                    _ => false,
                };
                if active.is_none() || next_better {
                    if let Some(a) = active {
                        queue.push(a);
                    }
                    active = pop_max(&mut queue, &all);
                    if let Some(a) = active
                        && !all[a].items_loaded
                    {
                        let mut t = std::mem::replace(
                            &mut all[a],
                            Tracker { uid: 0, data_paths: vec![], cache_used: 0, cache_quota: 0, items: vec![], items_loaded: false },
                        );
                        self.load_cache_items(&mut t);
                        all[a] = t;
                    }
                    continue;
                }
                let a = active.unwrap();
                let Some(item) = all[a].items.pop() else {
                    active = None;
                    continue;
                };
                if !noop {
                    item.purge(&*self.fs);
                }
                all[a].cache_used -= item.size;
                needed -= item.size;
                if !defy_target && needed <= 0 {
                    // Verify that we're actually done (sneaky apps might use hardlinks).
                    free = free_now(self)?;
                    needed = target_free_bytes - free;
                    if needed <= 0 {
                        break;
                    }
                }
            }
            Ok(())
        })?;
        if !defy_target {
            free = free_now(self)?;
            if free < target_free_bytes {
                return Err(error_code(
                    libc::ENOSPC,
                    format!("Failed to free up {target_free_bytes} on {data_path}; final free space {free}"),
                ));
            }
        }
        Ok(())
    }

    fn find_media_path(&self, uuid: Option<&str>, user: u32) -> String {
        let base = format!("{}/media", self.layout.data_path(uuid));
        let resolved = self.storage_mounts.lock().unwrap().get(&base).filter(|r| !r.is_empty()).cloned();
        format!("{}/{}", resolved.unwrap_or(base), user)
    }
}
