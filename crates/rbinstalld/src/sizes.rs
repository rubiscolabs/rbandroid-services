//! `getAppSize`, `getUserSize`, `getExternalSize`: storage accounting by walking the trees (quota
//! is unsupported, so `FLAG_USE_QUOTA` is dropped like `installd` does when
//! `IsQuotaSupported()` is false: the `else` branches of `InstalldNativeService.cpp`).
//!
//! Sizes are `st_blocks * 512` (disk usage, not file length). The six numbers of
//! `getAppSize`/`getUserSize` are `[code, data, cache, extCode, extData, extCache]`; of
//! `getExternalSize` `[total, audio, video, image, app, obb]`.

use crate::fs::{FileType, Stat};
use crate::fsutil::*;
use crate::ids::*;
use crate::ops::Installd;
use crate::types::*;
use crate::validate::*;

#[derive(Default, Clone, Copy)]
struct Stats {
    code: i64,
    data: i64,
    cache: i64,
}

/// `MatchExtension`: the sdcardfs extension lists of `matchgen.py` (case insensitive).
/// 1 = audio, 2 = video, 3 = image, 0 = none.
pub fn match_media_extension(ext: &str) -> u8 {
    const AUDIO: &[&str] = &[
        "aac", "amr", "awb", "snd", "flac", "mp3", "mpga", "mpega", "mp2", "m4a", "aif", "aiff", "aifc", "gsm", "mka",
        "m3u", "wma", "wax", "ra", "rm", "ram", "pls", "sd2", "wav", "ogg", "oga",
    ];
    const VIDEO: &[&str] = &[
        "3gpp", "3gp", "3gpp2", "3g2", "avi", "dl", "dif", "dv", "fli", "m4v", "ts", "mpeg", "mpg", "mpe", "mp4", "vob",
        "qt", "mov", "mxu", "webm", "lsf", "lsx", "mkv", "mng", "asf", "asx", "wm", "wmv", "wmx", "wvx", "movie", "wrf",
    ];
    const IMAGE: &[&str] = &[
        "bmp", "gif", "jpg", "jpeg", "jpe", "pcx", "png", "svg", "svgz", "tiff", "tif", "wbmp", "webp", "dng", "cr2",
        "ras", "art", "jng", "nef", "nrw", "orf", "rw2", "pef", "psd", "pnm", "pbm", "pgm", "ppm", "srw", "arw", "rgb",
        "xbm", "xpm", "xwd",
    ];
    let e = ext.to_ascii_lowercase();
    if AUDIO.contains(&e.as_str()) {
        1
    } else if VIDEO.contains(&e.as_str()) {
        2
    } else if IMAGE.contains(&e.as_str()) {
        3
    } else {
        0
    }
}

impl Installd {
    fn tree(&self, path: &str) -> i64 {
        calculate_tree_size(&*self.fs, path, SizeFilter::default())
    }

    /// `collectManualStats`: size of everything directly in `path`, directories measured whole;
    /// `cache`/`code_cache` count as cache too; the legacy `lib` symlink is not the app's.
    fn collect_manual_stats(&self, path: &str, st: &mut Stats) {
        let Ok(entries) = self.fs.read_dir(path) else { return };
        // "." is counted (its own blocks) but not recursed into
        if let Ok(me) = self.fs.lstat(path) {
            st.data += me.disk_bytes();
        }
        for e in entries {
            let p = format!("{path}/{}", e.name);
            let mut size = self.fs.lstat(&p).map(|s| s.disk_bytes()).unwrap_or(0);
            if e.ftype == FileType::Dir {
                size = self.tree(&p);
                if e.name == "cache" || e.name == "code_cache" {
                    st.cache += size;
                }
            }
            if e.ftype == FileType::Symlink && e.name == "lib" {
                continue; // legacy symlink isn't owned by the app
            }
            st.data += size;
        }
    }

    fn collect_manual_stats_for_subdirs(&self, path: &str, st: &mut Stats) {
        if let Ok(names) = subdirs(&*self.fs, path) {
            for n in names {
                self.collect_manual_stats(&format!("{path}/{n}"), st);
            }
        }
    }

    fn collect_manual_stats_for_user(&self, path: &str, st: &mut Stats, exclude_apps: bool, sdk_storage: bool) {
        let Ok(names) = subdirs(&*self.fs, path) else { return };
        for n in names {
            let p = format!("{path}/{n}");
            let Ok(s) = self.fs.lstat(&p) else { continue };
            let app_id = multiuser_get_app_id(s.uid);
            if exclude_apps && (AID_APP_START..=AID_APP_END).contains(&app_id) {
                continue;
            }
            if sdk_storage {
                self.collect_manual_stats_for_subdirs(&p, st);
            } else {
                self.collect_manual_stats(&p, st);
            }
        }
    }

    /// `collectManualExternalStatsForUser`: the media dir of a user; `Android/obb/<pkg>` counts as
    /// code, `Android/data/<pkg>/cache` as cache (and data), the rest as data.
    fn collect_manual_external_stats_for_user(&self, path: &str, st: &mut Stats) {
        fn visit(
            this: &Installd,
            p: &str,
            s: &Stat,
            level: u32,
            chain: &mut Vec<String>,
            parent_number: u8,
            st: &mut Stats,
        ) {
            let mut number = parent_number;
            if s.is_dir() {
                // level 3 under Android/obb
                if level == 3 && chain.len() == 3 && chain[0] == "Android" && chain[1] == "obb" {
                    number = 1;
                // level 4: Android/data/<pkg>/cache
                } else if level == 4
                    && chain.len() == 4
                    && chain[3] == "cache"
                    && chain[1] == "data"
                    && chain[0] == "Android"
                {
                    number = 2;
                }
            }
            let size = s.disk_bytes();
            if number == 1 {
                st.code += size;
            } else {
                if number == 2 {
                    st.cache += size;
                }
                st.data += size;
            }
            if s.is_dir()
                && let Ok(entries) = this.fs.read_dir(p)
            {
                for e in entries {
                    let cp = format!("{p}/{}", e.name);
                    if let Ok(cs) = this.fs.lstat(&cp) {
                        chain.push(e.name.clone());
                        visit(this, &cp, &cs, level + 1, chain, number, st);
                        chain.pop();
                    }
                }
            }
        }
        if let Ok(root) = self.fs.lstat(path) {
            visit(self, path, &root, 0, &mut Vec::new(), 0, st);
        }
    }

    /// `getAppSize`: sizes of the listed packages of one user: code (`codePaths`, reference
    /// profiles, the app's dalvik-cache artifacts), data, cache, and the external equivalents
    /// (OBBs as external code).
    pub fn get_app_size(
        &self,
        uuid: Option<&str>,
        package_names: &[String],
        user_id: i32,
        _flags: i32,
        app_id: i32,
        ce_data_inodes: &[i64],
        code_paths: &[String],
    ) -> Res<SizeStats> {
        check_uuid(uuid)?;
        if package_names.len() != ce_data_inodes.len() {
            return Err(illegal_argument("packageNames/ceDataInodes size mismatch."));
        }
        for p in package_names {
            check_package_name(p)?;
        }
        for c in code_paths {
            check_path(c)?;
        }
        // (user id validity is not enforced by getAppSize in the original either)
        let user = user_id as u32;
        let (mut s, mut ext) = (Stats::default(), Stats::default());
        for p in package_names {
            ext.code += self.tree(&self.layout.media_package_path(uuid, user, "obb", p));
        }
        for c in code_paths {
            s.code += self.tree(c);
        }
        for (i, pkg) in package_names.iter().enumerate() {
            self.collect_manual_stats(&self.ce_pkg_path_inode(uuid, user, pkg, ce_data_inodes[i]), &mut s);
            self.collect_manual_stats(&self.de_pkg_path(uuid, user, pkg), &mut s);
            // sdk sandbox storage is measured per sdk (shared, each sdk's dir...)
            if (AID_APP_START as i32..=AID_APP_END as i32).contains(&app_id) {
                for ce in [true, false] {
                    self.collect_manual_stats_for_subdirs(&self.layout.sdk_sandbox_package_path(uuid, ce, user, pkg), &mut s);
                }
            }
            if uuid.is_none() {
                s.data += self.tree(&self.layout.primary_current_profile_package_dir(user, pkg));
                s.code += self.tree(&self.layout.primary_reference_profile_package_dir(pkg));
            }
            self.collect_manual_stats(&self.layout.media_package_path(uuid, user, "data", pkg), &mut ext);
            ext.data += self.tree(&self.layout.media_package_path(uuid, user, "media", pkg));
        }
        if uuid.is_none()
            && let Some(shared) = multiuser_get_shared_gid(0, app_id as u32)
        {
            s.code += calculate_tree_size(
                &*self.fs,
                &self.layout.dalvik_cache(),
                SizeFilter { include_gid: Some(shared), ..Default::default() },
            );
        }
        Ok([s.code, s.data, s.cache, ext.code, ext.data, ext.cache])
    }

    /// `getUserSize`: the whole user: code of all apps, data of all apps (CE, DE, SDK sandbox),
    /// profiles, dalvik cache, and the user's external storage.
    pub fn get_user_size(&self, uuid: Option<&str>, user_id: i32, _flags: i32, _app_ids: &[i32]) -> Res<SizeStats> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        let user = user_id as u32;
        let (mut s, mut ext) = (Stats::default(), Stats::default());
        s.code += self.tree(&self.layout.data_app_path(uuid));
        self.collect_manual_stats_for_user(&self.user_ce_path(uuid, user), &mut s, false, false);
        self.collect_manual_stats_for_user(&self.layout.user_de_path(uuid, user), &mut s, false, false);
        for ce in [true, false] {
            self.collect_manual_stats_for_user(&self.layout.sdk_sandbox_path(uuid, ce, user), &mut s, false, true);
        }
        if uuid.is_none() {
            s.data += self.tree(&self.layout.primary_cur_profile_dir(user));
            s.code += self.tree(&self.layout.primary_ref_profile_dir());
        }
        self.collect_manual_external_stats_for_user(&self.layout.media_path(uuid, user), &mut ext);
        if uuid.is_none() {
            s.code += self.tree(&self.layout.dalvik_cache());
            // (counted a second time, as the original does)
            s.data += self.tree(&self.layout.primary_cur_profile_dir(user));
        }
        Ok([s.code, s.data, s.cache, ext.code, ext.data, ext.cache])
    }

    /// `getExternalSize`: `[total, audio, video, image, app, obb]` of a user's `/data/media/<user>`
    /// (media classified by file extension; the OBBs are not part of the total).
    pub fn get_external_size(&self, uuid: Option<&str>, user_id: i32, _flags: i32, _app_ids: &[i32]) -> Res<Vec<i64>> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        let user = user_id as u32;
        let root = self.layout.media_path(uuid, user);
        let (mut total, mut audio, mut video, mut image, mut app) = (0i64, 0i64, 0i64, 0i64, 0i64);
        let rs = self.fs.lstat(&root).map_err(|e| error_io(&e, format!("Failed to fts_open {root}")));
        // fts_open does not fail for a missing root: the walk is just empty
        if let Ok(rs) = rs {
            #[allow(clippy::too_many_arguments)]
            fn walk(
                this: &Installd,
                p: &str,
                name: &str,
                s: &Stat,
                level: u32,
                parent_number: u8,
                acc: &mut [i64; 5],
            ) {
                let size = s.disk_bytes();
                let mut number = parent_number;
                match s.ftype {
                    FileType::File => {
                        // only categorize files not belonging to apps
                        if parent_number == 0
                            && let Some((_, ext)) = name.rsplit_once('.')
                        {
                            match match_media_extension(ext) {
                                1 => acc[1] += size,
                                2 => acc[2] += size,
                                3 => acc[3] += size,
                                _ => {}
                            }
                        }
                    }
                    FileType::Dir => {
                        if level == 1 && name == "Android" {
                            number = 1;
                        }
                    }
                    _ => {}
                }
                if matches!(s.ftype, FileType::File | FileType::Dir | FileType::Symlink) {
                    if parent_number == 1 {
                        acc[4] += size;
                    }
                    acc[0] += size;
                }
                if s.is_dir()
                    && let Ok(entries) = this.fs.read_dir(p)
                {
                    for e in entries {
                        let cp = format!("{p}/{}", e.name);
                        if let Ok(cs) = this.fs.lstat(&cp) {
                            walk(this, &cp, &e.name, &cs, level + 1, number, acc);
                        }
                    }
                }
            }
            let mut acc = [0i64; 5];
            walk(self, &root, "", &rs, 0, 0, &mut acc);
            total = acc[0];
            audio = acc[1];
            video = acc[2];
            image = acc[3];
            app = acc[4];
        }
        let obb = self.tree(&format!("{root}/Android/obb"));
        // quota is unsupported: OBBs are subtracted from the total
        total -= obb;
        Ok(vec![total, audio, video, image, app, obb])
    }

    /// `getAppCrates` / `getUserCrates`: storage crates are compiled out in AOSP
    /// (`ENABLE_STORAGE_CRATES` is not defined): the answer is a null array.
    pub fn get_app_crates(&self, uuid: Option<&str>, package_names: &[String], user_id: i32) -> Res<Option<Vec<()>>> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        for p in package_names {
            check_package_name(p)?;
        }
        Ok(None)
    }

    pub fn get_user_crates(&self, uuid: Option<&str>, user_id: i32) -> Res<Option<Vec<()>>> {
        check_user(user_id)?;
        check_uuid(uuid)?;
        Ok(None)
    }
}
