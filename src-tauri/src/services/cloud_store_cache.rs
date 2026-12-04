use super::cloud_manifest_service::CloudGameSummary;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const SNAPSHOT_FILE_NAME: &str = "cloud-store-snapshot.json";
const SNAPSHOT_FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoreSnapshot {
    format_version: u32,
    authorization: String,
    saved_at_ms: u64,
    games: Vec<CloudGameSummary>,
}

#[derive(Default)]
pub(crate) struct CloudStoreCache {
    state: Mutex<CacheState>,
    loading: Mutex<()>,
}

#[derive(Default)]
struct CacheState {
    generation: u64,
    entry: Option<CachedStore>,
}

struct CachedStore {
    authorization: String,
    loaded_at: Instant,
    games: Vec<CloudGameSummary>,
}

impl CloudStoreCache {
    pub(crate) fn snapshot_path(app_data_dir: &Path) -> PathBuf {
        app_data_dir.join(SNAPSHOT_FILE_NAME)
    }

    pub(crate) fn get(&self, authorization: &str) -> Option<(Vec<CloudGameSummary>, Duration)> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        let entry = state.entry.as_ref()?;
        let age = entry.loaded_at.elapsed();
        if entry.authorization == authorization && age < CACHE_TTL {
            Some((entry.games.clone(), CACHE_TTL - age))
        } else {
            None
        }
    }

    pub(crate) fn save_snapshot(
        app_data_dir: &Path,
        authorization: &str,
        games: &[CloudGameSummary],
    ) -> Result<(), String> {
        let saved_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        let snapshot = StoreSnapshot {
            format_version: SNAPSHOT_FORMAT_VERSION,
            authorization: authorization.to_string(),
            saved_at_ms,
            games: games.to_vec(),
        };
        let bytes = serde_json::to_vec(&snapshot)
            .map_err(|error| format!("序列化商店缓存快照失败：{error}"))?;
        crate::repositories::store_file::atomic_replace(
            &Self::snapshot_path(app_data_dir),
            &bytes,
            "商店缓存快照",
        )
    }

    pub(crate) fn load_snapshot(
        app_data_dir: &Path,
        authorization: &str,
    ) -> Option<Vec<CloudGameSummary>> {
        let path = Self::snapshot_path(app_data_dir);
        let bytes = fs::read(path).ok()?;
        let snapshot = serde_json::from_slice::<StoreSnapshot>(&bytes).ok()?;
        if snapshot.format_version != SNAPSHOT_FORMAT_VERSION
            || snapshot.authorization != authorization
        {
            return None;
        }
        Some(snapshot.games)
    }

    pub(crate) fn clear_snapshot(app_data_dir: &Path) {
        let path = Self::snapshot_path(app_data_dir);
        if let Err(error) = fs::remove_file(&path) {
            if error.kind() != ErrorKind::NotFound {
                crate::logging::warn(format!("清理商店缓存快照失败：{error}"));
            }
        }
    }

    pub(crate) fn invalidate(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.generation = state.generation.wrapping_add(1);
        state.entry = None;
    }

    pub(crate) fn get_or_load(
        &self,
        authorization: &str,
        force: bool,
        load: impl FnOnce() -> Result<Vec<CloudGameSummary>, String>,
    ) -> Result<(Vec<CloudGameSummary>, bool, Duration), String> {
        if force {
            self.invalidate();
        }
        let _loading = self
            .loading
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let generation = {
            let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(entry) = &state.entry {
                let age = entry.loaded_at.elapsed();
                if entry.authorization == authorization && age < CACHE_TTL {
                    return Ok((entry.games.clone(), true, CACHE_TTL - age));
                }
            }
            state.generation
        };
        let games = load()?;
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if generation != state.generation {
            return Err("商店内容或百度授权已变化，请重新加载商店".into());
        }
        state.entry = Some(CachedStore {
            authorization: authorization.to_string(),
            loaded_at: Instant::now(),
            games: games.clone(),
        });
        Ok((games, false, CACHE_TTL))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn reuses_even_empty_results_for_five_minutes() {
        let cache = CloudStoreCache::default();
        assert!(
            !cache
                .get_or_load("account-a", false, || Ok(Vec::new()))
                .unwrap()
                .1
        );
        cache
            .state
            .lock()
            .unwrap()
            .entry
            .as_mut()
            .unwrap()
            .loaded_at = Instant::now() - Duration::from_secs(299);
        assert!(
            cache
                .get_or_load("account-a", false, || panic!("cached result"))
                .unwrap()
                .1
        );
        cache
            .state
            .lock()
            .unwrap()
            .entry
            .as_mut()
            .unwrap()
            .loaded_at = Instant::now() - CACHE_TTL;
        assert!(
            !cache
                .get_or_load("account-a", false, || Ok(Vec::new()))
                .unwrap()
                .1
        );
    }

    #[test]
    fn refresh_invalidation_and_account_change_bypass_cached_results() {
        let cache = CloudStoreCache::default();
        cache
            .get_or_load("account-a", false, || Ok(Vec::new()))
            .unwrap();
        assert!(
            !cache
                .get_or_load("account-a", true, || Ok(Vec::new()))
                .unwrap()
                .1
        );
        assert!(
            !cache
                .get_or_load("account-b", false, || Ok(Vec::new()))
                .unwrap()
                .1
        );
        cache.invalidate();
        assert!(
            !cache
                .get_or_load("account-b", false, || Ok(Vec::new()))
                .unwrap()
                .1
        );
    }

    #[test]
    fn failures_are_not_cached_and_invalidated_requests_cannot_publish() {
        let cache = CloudStoreCache::default();
        assert!(cache
            .get_or_load("account-a", false, || Err("network".into()))
            .is_err());
        assert!(cache
            .get_or_load("account-a", false, || {
                cache.invalidate();
                Ok(Vec::new())
            })
            .is_err());
        assert!(cache.state.lock().unwrap().entry.is_none());
        assert!(
            !cache
                .get_or_load("account-a", false, || Ok(Vec::new()))
                .unwrap()
                .1
        );
    }

    #[test]
    fn concurrent_requests_share_one_complete_list_load() {
        let cache = CloudStoreCache::default();
        let loads = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let cache = &cache;
                let loads = &loads;
                scope.spawn(move || {
                    cache
                        .get_or_load("account-a", false, || {
                            loads.fetch_add(1, Ordering::SeqCst);
                            Ok(Vec::new())
                        })
                        .unwrap();
                });
            }
        });
        assert_eq!(loads.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn disk_snapshot_roundtrips_and_isolates_by_authorization_scope() {
        let dir = std::env::temp_dir().join(format!(
            "gamesaver-store-snapshot-test-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&dir).unwrap();
        let sample = vec![CloudGameSummary {
            game_key: "demo-game".into(),
            game_uid: "uid-1".into(),
            display_name: "Demo Game".into(),
            executable_relative_path: Some("game.exe".into()),
            arguments: vec![],
            working_directory_relative_path: None,
            version_id: "v1".into(),
            package_path: "/apps/GameSaver/games/demo-game/body/v1.zip".into(),
            package_fs_id: 42,
            package_size: 1024,
            package_sha256: None,
            file_count: Some(10),
            total_bytes: Some(2048),
            created_at: None,
            installed: false,
            versions: vec![],
            has_cover: false,
            cover_file: None,
        }];

        CloudStoreCache::save_snapshot(&dir, "scope-a", &sample).unwrap();
        let loaded = CloudStoreCache::load_snapshot(&dir, "scope-a").unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].game_key, "demo-game");
        assert!(CloudStoreCache::load_snapshot(&dir, "scope-b").is_none());

        fs::write(CloudStoreCache::snapshot_path(&dir), b"{broken").unwrap();
        assert!(CloudStoreCache::load_snapshot(&dir, "scope-a").is_none());

        CloudStoreCache::save_snapshot(&dir, "scope-a", &sample).unwrap();
        CloudStoreCache::clear_snapshot(&dir);
        assert!(CloudStoreCache::load_snapshot(&dir, "scope-a").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
