use gamesaver_next_lib::{
    app_state::AppState,
    domain::{AppStore, Game, GameLifecycle, SaveProfile, SaveScope},
    repositories::{GameRepository, SaveRepository},
    services::{BaiduEndpoints, BaiduNetdiskClient, BaiduToken, CloudSaveService},
};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let unique = format!(
            "gamesaver-seam-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let root = std::env::temp_dir().join(unique);
        fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn game_repository_persist_in_does_not_alias_across_directories() {
    let ws = TempWorkspace::new("store-isolation");
    let dir_a = ws.path("app-a");
    let dir_b = ws.path("app-b");
    fs::create_dir_all(&dir_a).unwrap();
    fs::create_dir_all(&dir_b).unwrap();

    let store_v1 = AppStore::default();
    let mut store_v2 = AppStore::default();
    store_v2
        .games
        .push(Game::new_pending("Test Game", "C:\\Games\\Test", "game.exe"));

    GameRepository::persist_in(&dir_a, &store_v1).expect("persist v1 to dir_a");
    GameRepository::persist_in(&dir_b, &store_v2).expect("persist v2 to dir_b");
    // Re-persisting store_v1 into dir_a updates cache to (dir_a, hash(v1)).
    GameRepository::persist_in(&dir_a, &store_v1).expect("re-persist v1 to dir_a");
    // Persisting store_v1 into dir_b MUST overwrite store_v2 rather than hitting dir_a's hash cache.
    GameRepository::persist_in(&dir_b, &store_v1).expect("overwrite dir_b with v1");

    let loaded_b = GameRepository::load_in(&dir_b).expect("load dir_b");
    assert!(loaded_b.games.is_empty());
}

#[test]
fn headless_save_commit_and_offline_cloud_overview_work_without_app_handle() {
    let ws = TempWorkspace::new("headless-save");
    let app_data_dir = ws.path("app-data");
    let library_root = ws.path("library");
    let game_dir = library_root.join("games").join("sample");
    let save_dir = game_dir.join("saves");
    fs::create_dir_all(&app_data_dir).unwrap();
    fs::create_dir_all(&save_dir).unwrap();
    fs::write(save_dir.join("slot1.sav"), b"save-payload-v1").unwrap();

    let mut game = Game::new_pending(
        "Sample Game",
        game_dir.to_string_lossy().into_owned(),
        "sample.exe",
    );
    game.lifecycle = GameLifecycle::Active;

    let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    let profile = SaveProfile::new(
        game.game_uid.clone(),
        "exe-hash".to_string(),
        vec![scope],
        100,
        "100".to_string(),
    );

    let mut store = AppStore::default();
    store.games.push(game.clone());
    store.save_profiles.push(profile.clone());
    let state = AppState::new(
        store,
        library_root,
        HashMap::new(),
        app_data_dir.join("tasks.json"),
    );

    let version = SaveRepository::commit_in(&state, &game, &profile, None, |_, _| {})
        .expect("commit save")
        .expect("new version created");
    assert_eq!(version.files.len(), 1);
    let hash = version.files[0].object_hash.as_deref().expect("object hash");
    assert!(SaveRepository::object_exists_in(&state, hash));
    assert_eq!(
        SaveRepository::read_object_in(&state, hash).expect("read object"),
        b"save-payload-v1"
    );

    state
        .with_store_mut(|s| {
            s.save_versions.push(version.clone());
            s.games[0].latest_save_version_id = Some(version.version_id.clone());
            GameRepository::persist_in(&app_data_dir, s)
        })
        .expect("record version");

    let updated_game = state.store.lock().unwrap().games[0].clone();
    let overview =
        CloudSaveService::get_overview_with_client(&app_data_dir, &state, None, &updated_game)
            .expect("offline overview");
    assert_eq!(overview.status.sync_state, "offline");
    assert_eq!(overview.status.local_version_count, 1);

    let endpoints = BaiduEndpoints::from_single_base("http://127.0.0.1:18080/");
    assert_eq!(endpoints.api_base, "http://127.0.0.1:18080");
    assert_eq!(endpoints.upload_api_base, "http://127.0.0.1:18080");
    assert_eq!(
        endpoints.oauth_token_url,
        "http://127.0.0.1:18080/oauth/2.0/token"
    );

    let client = BaiduNetdiskClient::with_endpoints(
        BaiduToken {
            access_token: "test-token".to_string(),
            expires_at: None,
            refresh_token: None,
        },
        app_data_dir.clone(),
        endpoints,
    )
    .expect("construct client with custom endpoints");
    assert_eq!(client.app_data_dir(), app_data_dir.as_path());
}
