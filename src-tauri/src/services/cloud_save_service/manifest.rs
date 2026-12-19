use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CachedSaveManifest {
    fs_id: u64,
    size: u64,
    server_mtime: Option<u64>,
    manifest: CloudSaveManifest,
}

fn cache_file_path(cache_root: &Path, game_key: &str) -> Result<PathBuf, String> {
    let remote_dir = CloudSaveService::remote_save_dir(game_key)?;
    let folder = crate::services::CloudManifestService::cache_folder_name(&remote_dir);
    Ok(cache_root.join(folder).join("manifest.cache.json"))
}

fn load_cached_manifest(
    cache_root: &Path,
    game_key: &str,
    remote: &RemoteFile,
) -> Option<CloudSaveManifest> {
    let path = cache_file_path(cache_root, game_key).ok()?;
    let bytes = fs::read(path).ok()?;
    let cached = serde_json::from_slice::<CachedSaveManifest>(&bytes).ok()?;
    if cached.fs_id == remote.fs_id
        && cached.size == remote.size
        && cached.server_mtime == remote.server_mtime
        && validate(&cached.manifest, game_key).is_ok()
    {
        Some(cached.manifest)
    } else {
        None
    }
}

pub(super) fn save_cached_manifest(
    cache_root: &Path,
    game_key: &str,
    remote: &RemoteFile,
    manifest: &CloudSaveManifest,
) {
    let Ok(path) = cache_file_path(cache_root, game_key) else {
        return;
    };
    let entry = CachedSaveManifest {
        fs_id: remote.fs_id,
        size: remote.size,
        server_mtime: remote.server_mtime,
        manifest: manifest.clone(),
    };
    let Ok(bytes) = serde_json::to_vec(&entry) else {
        return;
    };
    let _ = crate::repositories::store_file::atomic_replace(&path, &bytes, "云端存档清单缓存");
}

#[cfg(test)]
pub(super) fn read_manifest(
    game_key: &str,
    files: Option<Vec<RemoteFile>>,
    download: impl FnOnce(&RemoteFile) -> Result<Vec<u8>, String>,
) -> Result<Option<CloudSaveManifest>, String> {
    read_manifest_with_cache(game_key, files, None, download)
}

pub(super) fn read_manifest_with_cache(
    game_key: &str,
    files: Option<Vec<RemoteFile>>,
    cache_root: Option<&Path>,
    download: impl FnOnce(&RemoteFile) -> Result<Vec<u8>, String>,
) -> Result<Option<CloudSaveManifest>, String> {
    let Some(files) = files else {
        return Ok(None);
    };
    let path = CloudSaveService::remote_manifest_path(game_key)?;
    let Some(file) = files.iter().find(|file| file.path == path && !file.is_dir) else {
        if files
            .iter()
            .any(|file| !file.is_dir && file.path.ends_with(".zip"))
        {
            return Err("云端存在存档包但缺少清单，已停止同步以保护已有历史版本".to_string());
        }
        return Ok(None);
    };
    if file.size > MAX_SAVE_PACKAGE_META_BYTES {
        return Err("云端存档清单过大".to_string());
    }
    let mut manifest = if let Some(cached) =
        cache_root.and_then(|root| load_cached_manifest(root, game_key, file))
    {
        cached
    } else {
        let raw = download(file)?;
        if raw.len() as u64 > MAX_SAVE_PACKAGE_META_BYTES {
            return Err("云端存档清单过大".to_string());
        }
        let parsed: CloudSaveManifest = serde_json::from_slice(&raw)
            .map_err(|error| format!("云端存档清单损坏，已停止同步：{error}"))?;
        validate(&parsed, game_key)?;
        if let Some(root) = cache_root {
            save_cached_manifest(root, game_key, file, &parsed);
        }
        parsed
    };
    manifest.versions.retain(|version| {
        files
            .iter()
            .any(|file| !file.is_dir && file.path == version.package_path)
    });
    sort_versions(&mut manifest.versions);
    if !manifest
        .versions
        .iter()
        .any(|version| Some(&version.version_id) == manifest.latest_version_id.as_ref())
    {
        manifest.latest_version_id = manifest
            .versions
            .first()
            .map(|version| version.version_id.clone());
    }
    Ok(Some(manifest))
}

pub(super) fn validate(manifest: &CloudSaveManifest, game_key: &str) -> Result<(), String> {
    if manifest.format_version != MANIFEST_VERSION || manifest.game_key != game_key {
        return Err("云端存档清单格式或游戏标识不匹配".to_string());
    }
    let mut ids = HashSet::new();
    let mut paths = HashSet::new();
    for version in &manifest.versions {
        if !is_safe_path_segment(&version.version_id)
            || version
                .parent_version_id
                .as_deref()
                .is_some_and(|parent| !is_safe_path_segment(parent))
            || !ids.insert(&version.version_id)
            || !paths.insert(&version.package_path)
            || version.package_size == 0
            || version
                .package_sha256
                .as_ref()
                .is_some_and(|hash| !valid_hash(hash))
        {
            return Err("云端存档清单包含无效或重复的版本信息".to_string());
        }
        CloudSaveService::verified_package_path(game_key, &version.package_path)?;
    }
    if manifest
        .latest_version_id
        .as_ref()
        .is_some_and(|id| !ids.contains(id))
    {
        return Err("云端存档清单的当前版本不存在".to_string());
    }
    Ok(())
}

pub(super) fn sort_versions(versions: &mut [CloudSaveManifestVersion]) {
    versions.sort_by(|left, right| {
        compare_created_at(&right.created_at, &left.created_at)
            .then_with(|| right.version_id.cmp(&left.version_id))
    });
}

/// 将本次上传的版本并入云端清单，并保护 `latest_version_id` 不被更早的历史版本倒退覆盖。
///
/// 场景：用户在传输中心重试一条旧的失败上传任务、或手动补传历史版本时，云端可能已经
/// 存在更新的版本。旧版本应当安全写入 `versions` 以便历史完整，但不应把云端「当前最新」
/// 指针拉回旧版，更不能让后续 `commit_and_prune` 为了保护旧指针而误删更新的存档。
pub(super) fn merge_uploaded_version(
    manifest: &mut CloudSaveManifest,
    uploaded: CloudSaveManifestVersion,
    updated_at: String,
) {
    manifest
        .versions
        .retain(|version| version.version_id != uploaded.version_id);
    manifest.versions.push(uploaded.clone());
    sort_versions(&mut manifest.versions);
    manifest.latest_version_id = Some(select_latest_version_id(
        &manifest.versions,
        manifest.latest_version_id.as_deref(),
        &uploaded,
    ));
    manifest.updated_at = updated_at;
}

fn select_latest_version_id(
    versions: &[CloudSaveManifestVersion],
    current_latest_id: Option<&str>,
    candidate: &CloudSaveManifestVersion,
) -> String {
    if let Some(current) = current_latest_id
        .and_then(|id| versions.iter().find(|version| version.version_id == id))
    {
        if compare_created_at(&candidate.created_at, &current.created_at).is_lt() {
            return current.version_id.clone();
        }
    }
    candidate.version_id.clone()
}

pub(super) fn commit_and_prune(
    manifest: &mut CloudSaveManifest,
    keep_limit: usize,
    save: impl Fn(&CloudSaveManifest) -> Result<(), String>,
    delete: impl Fn(&str) -> Result<(), String>,
) -> Result<(), String> {
    validate(manifest, &manifest.game_key)?;
    save(manifest)?;
    if keep_limit == 0 || manifest.versions.len() <= keep_limit {
        return Ok(());
    }
    let has_current = manifest.latest_version_id.is_some();
    let candidates = manifest
        .versions
        .iter()
        .filter(|version| Some(&version.version_id) != manifest.latest_version_id.as_ref())
        .skip(keep_limit.saturating_sub(usize::from(has_current)))
        .cloned()
        .collect::<Vec<_>>();
    let mut removed = HashSet::new();
    for version in candidates {
        if manifest.latest_version_id.as_ref() == Some(&version.version_id) {
            continue;
        }
        match delete(&version.package_path) {
            Ok(()) => {
                removed.insert(version.version_id);
            }
            Err(error) => {
                crate::logging::warn(format!("云端旧存档回收失败，保留条目以便重试：{error}"))
            }
        }
    }
    if !removed.is_empty() {
        manifest
            .versions
            .retain(|version| !removed.contains(&version.version_id));
        if let Err(error) = save(manifest) {
            crate::logging::warn(format!(
                "新存档已提交，回收后的清单更新失败，下次读取时核对：{error}"
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    fn version(id: &str, created: &str) -> CloudSaveManifestVersion {
        CloudSaveManifestVersion {
            version_id: id.to_string(),
            created_at: created.to_string(),
            package_path: format!("/apps/GameSaver/saves/test/{id}.zip"),
            package_fs_id: 1,
            package_size: 10,
            package_sha256: Some("a".repeat(64)),
            file_count: 1,
            total_bytes: 1,
            device_name: None,
            parent_version_id: None,
        }
    }

    fn sample() -> CloudSaveManifest {
        CloudSaveManifest {
            format_version: MANIFEST_VERSION,
            game_key: "test".into(),
            game_uid: "other-device".into(),
            updated_at: "100".into(),
            latest_version_id: Some("new".into()),
            versions: vec![version("new", "100"), version("old", "99")],
        }
    }

    fn files(manifest: &CloudSaveManifest) -> Vec<RemoteFile> {
        let mut files = manifest
            .versions
            .iter()
            .map(|version| RemoteFile {
                path: version.package_path.clone(),
                fs_id: 1,
                size: 10,
                md5: None,
                is_dir: false,
                server_mtime: None,
            })
            .collect::<Vec<_>>();
        files.push(RemoteFile {
            path: CloudSaveService::remote_manifest_path("test").unwrap(),
            fs_id: 2,
            size: 100,
            md5: None,
            is_dir: false,
            server_mtime: None,
        });
        files
    }

    #[test]
    fn only_absent_directory_or_empty_directory_is_first_sync() {
        for listing in [None, Some(Vec::new())] {
            assert!(
                read_manifest("test", listing, |_| panic!("no download expected"))
                    .unwrap()
                    .is_none()
            );
        }
        let mut listing = files(&sample());
        listing.pop();
        assert!(read_manifest("test", Some(listing), |_| panic!("missing manifest")).is_err());
    }

    #[test]
    fn manifest_download_and_decode_errors_are_not_absence() {
        assert!(read_manifest("test", Some(files(&sample())), |_| Err(
            "network interrupted".into()
        ))
        .unwrap_err()
        .contains("network"));
        assert!(read_manifest("test", Some(files(&sample())), |_| Ok(b"broken".to_vec())).is_err());
    }

    #[test]
    fn validates_identity_paths_duplicates_and_latest_reference() {
        let original = sample();
        assert!(validate(&original, "test").is_ok());
        for mutation in 0..6 {
            let mut manifest = original.clone();
            match mutation {
                0 => manifest.game_key = "other".into(),
                1 => manifest.format_version = 99,
                2 => {
                    manifest.versions[0].package_path = "/apps/GameSaver/saves/other/new.zip".into()
                }
                3 => manifest.versions.push(manifest.versions[0].clone()),
                4 => manifest.latest_version_id = Some("missing".into()),
                _ => manifest.versions[0].package_sha256 = Some("broken".into()),
            }
            assert!(validate(&manifest, "test").is_err(), "mutation {mutation}");
        }
    }

    #[test]
    fn failed_first_commit_does_not_delete_old_packages() {
        let deletes = Cell::new(0);
        let result = commit_and_prune(
            &mut sample(),
            1,
            |_| Err("commit failed".into()),
            |_| {
                deletes.set(deletes.get() + 1);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(deletes.get(), 0);
    }

    #[test]
    fn invalid_manifest_never_reaches_commit_or_delete() {
        let mut manifest = sample();
        manifest.versions[1].package_path = "/apps/GameSaver/saves/another/game.zip".into();
        assert!(commit_and_prune(
            &mut manifest,
            1,
            |_| panic!("unsafe commit"),
            |_| panic!("unsafe delete")
        )
        .is_err());
    }

    #[test]
    fn retention_keeps_the_selected_current_version_even_if_it_is_older() {
        let mut manifest = sample();
        manifest.latest_version_id = Some("old".into());
        let deleted = RefCell::new(Vec::new());
        commit_and_prune(
            &mut manifest,
            1,
            |_| Ok(()),
            |path| {
                deleted.borrow_mut().push(path.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(manifest.versions.len(), 1);
        assert_eq!(manifest.versions[0].version_id, "old");
        assert_eq!(deleted.borrow()[0], "/apps/GameSaver/saves/test/new.zip");
    }

    #[test]
    fn new_manifest_is_committed_before_pruning_and_delete_failure_stays_visible() {
        let saves = RefCell::new(Vec::new());
        let mut manifest = sample();
        commit_and_prune(
            &mut manifest,
            1,
            |value| {
                saves.borrow_mut().push(value.versions.len());
                Ok(())
            },
            |_| {
                assert_eq!(*saves.borrow(), vec![2]);
                Err("delete failed".into())
            },
        )
        .unwrap();
        assert_eq!(manifest.versions.len(), 2);
    }

    #[test]
    fn failed_cleanup_commit_is_reconciled_on_next_read() {
        let persisted = RefCell::new(sample());
        let saves = Cell::new(0);
        let mut listing = files(&sample());
        listing.retain(|file| !file.path.ends_with("/old.zip"));
        commit_and_prune(
            &mut sample(),
            1,
            |value| {
                saves.set(saves.get() + 1);
                if saves.get() == 2 {
                    return Err("cleanup commit failed".into());
                }
                *persisted.borrow_mut() = value.clone();
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(persisted.borrow().versions.len(), 2);
        let raw = serde_json::to_vec(&*persisted.borrow()).unwrap();
        let reloaded = read_manifest("test", Some(listing), |_| Ok(raw))
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.versions.len(), 1);
        assert_eq!(reloaded.latest_version_id.as_deref(), Some("new"));
    }

    #[test]
    fn read_sorts_numeric_timestamps_and_preserves_current_pointer() {
        let mut manifest = sample();
        manifest.versions.reverse();
        manifest.latest_version_id = Some("old".into());
        let raw = serde_json::to_vec(&manifest).unwrap();
        let read = read_manifest("test", Some(files(&manifest)), |_| Ok(raw))
            .unwrap()
            .unwrap();
        assert_eq!(read.versions[0].version_id, "new");
        assert_eq!(read.latest_version_id.as_deref(), Some("old"));
    }

    #[test]
    fn disk_cache_skips_redownload_until_remote_metadata_changes() {
        let dir = std::env::temp_dir().join(format!(
            "gamesaver-save-manifest-cache-test-{}",
            Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let manifest = sample();
        let raw = serde_json::to_vec(&manifest).unwrap();
        let downloads = Cell::new(0);

        let mut listing = files(&manifest);
        let manifest_idx = listing
            .iter()
            .position(|file| file.path.ends_with("/manifest.json"))
            .unwrap();
        listing[manifest_idx].fs_id = 1001;
        listing[manifest_idx].size = raw.len() as u64;
        listing[manifest_idx].server_mtime = Some(1700000000);

        // 首次冷读：下载并写入缓存
        let first = read_manifest_with_cache("test", Some(listing.clone()), Some(&dir), |_| {
            downloads.set(downloads.get() + 1);
            Ok(raw.clone())
        })
        .unwrap()
        .unwrap();
        assert_eq!(downloads.get(), 1);
        assert_eq!(first.versions.len(), 2);

        // 元信息未变：命中磁盘缓存，不再触发下载
        let second = read_manifest_with_cache("test", Some(listing.clone()), Some(&dir), |_| {
            downloads.set(downloads.get() + 1);
            panic!("cache hit should not download");
        })
        .unwrap()
        .unwrap();
        assert_eq!(downloads.get(), 1);
        assert_eq!(second.versions.len(), 2);

        // 远端 server_mtime 变更：自动失效并重新下载
        listing[manifest_idx].server_mtime = Some(1700000099);
        let third = read_manifest_with_cache("test", Some(listing.clone()), Some(&dir), |_| {
            downloads.set(downloads.get() + 1);
            Ok(raw.clone())
        })
        .unwrap()
        .unwrap();
        assert_eq!(downloads.get(), 2);
        assert_eq!(third.versions.len(), 2);

        // 缓存文件损坏时安全回退下载
        let cache_path = cache_file_path(&dir, "test").unwrap();
        fs::write(&cache_path, b"{broken").unwrap();
        let fourth = read_manifest_with_cache("test", Some(listing), Some(&dir), |_| {
            downloads.set(downloads.get() + 1);
            Ok(raw.clone())
        })
        .unwrap()
        .unwrap();
        assert_eq!(downloads.get(), 3);
        assert_eq!(fourth.versions.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_uploaded_version_does_not_regress_latest_pointer_for_older_version() {
        let mut manifest = sample();
        assert_eq!(manifest.latest_version_id.as_deref(), Some("new"));

        // 重试或补传一个更早的历史版本：写入 versions，但不应倒退 latest_version_id。
        merge_uploaded_version(&mut manifest, version("older", "50"), "150".into());
        assert_eq!(manifest.latest_version_id.as_deref(), Some("new"));
        assert_eq!(
            manifest
                .versions
                .iter()
                .map(|v| v.version_id.as_str())
                .collect::<Vec<_>>(),
            vec!["new", "old", "older"]
        );

        // 幂等重传已在清单中的旧版本，同样不能把 latest_version_id 拉回旧版。
        merge_uploaded_version(&mut manifest, version("old", "99"), "160".into());
        assert_eq!(manifest.latest_version_id.as_deref(), Some("new"));

        // 即使 keep_limit = 1，裁剪也必须保留更新的 new 而不是被旧版本挤掉。
        let deleted = RefCell::new(Vec::new());
        commit_and_prune(
            &mut manifest,
            1,
            |_| Ok(()),
            |path| {
                deleted.borrow_mut().push(path.to_string());
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(manifest.versions.len(), 1);
        assert_eq!(manifest.versions[0].version_id, "new");

        // 上传更新版本时正常推进 latest_version_id。
        merge_uploaded_version(&mut manifest, version("newest", "200"), "200".into());
        assert_eq!(manifest.latest_version_id.as_deref(), Some("newest"));
    }

    #[test]
    fn save_cached_manifest_with_server_mtime_hits_on_next_read() {
        let workspace = crate::test_support::TempWorkspace::new("save-manifest-writeback");
        let manifest = sample();
        let mut listing = files(&manifest);
        let manifest_file = listing
            .iter_mut()
            .find(|file| file.path.ends_with("/manifest.json"))
            .unwrap();
        manifest_file.fs_id = 4242;
        manifest_file.size = 256;
        manifest_file.server_mtime = Some(1700001234);
        let uploaded = manifest_file.clone();

        save_cached_manifest(&workspace, "test", &uploaded, &manifest);

        let loaded = read_manifest_with_cache(
            "test",
            Some(listing),
            Some(&workspace),
            |_| panic!("写回带 server_mtime 的缓存后不应再次下载清单"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(loaded.latest_version_id.as_deref(), Some("new"));
        assert_eq!(loaded.versions.len(), 2);
    }
}
