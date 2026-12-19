mod common;

use common::mock_baidu::{MockBaiduServer, TempDir};
use gamesaver_next_lib::{
    app_state::AppState,
    commands::save_version_commands::backup_save_now_in,
    domain::{
        AppStore, Game, GameLifecycle, SaveProfile, SaveRootType, SaveScope, SaveVersion,
        UnknownFilePolicy,
    },
    repositories::{GameRepository, SaveRepository},
    services::{BaiduNetdiskClient, CloudSaveManifestVersion, CloudSaveService, UploadGuard},
};
use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    },
};

struct MachineFixture {
    _dir: TempDir,
    app_data_dir: PathBuf,
    save_dir: PathBuf,
    game: Game,
    profile: SaveProfile,
    state: AppState,
}

impl MachineFixture {
    fn new(label: &str, game_key: &str, confirmed_files: &[&str]) -> Self {
        let dir = TempDir::new(label);
        let app_data_dir = dir.join("app-data");
        let library_root = dir.join("library");
        let game_dir = library_root.join("games").join(game_key);
        let save_dir = game_dir.join("saves");
        fs::create_dir_all(&app_data_dir).unwrap();
        fs::create_dir_all(&save_dir).unwrap();

        let mut game = Game::new_pending(
            "Cloud Test Game",
            game_dir.to_string_lossy().into_owned(),
            "game.exe",
        );
        game.game_key = game_key.to_string();
        game.lifecycle = GameLifecycle::Active;

        let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
        scope.root_type = SaveRootType::ManagedGame;
        scope.confirmed_files = confirmed_files.iter().map(|s| (*s).to_string()).collect();
        scope.unknown_file_policy = UnknownFilePolicy::Protect;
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
        GameRepository::persist_in(&app_data_dir, &store).expect("persist initial store");

        let state = AppState::new(
            store,
            library_root,
            HashMap::new(),
            app_data_dir.join("tasks.json"),
        );

        Self {
            _dir: dir,
            app_data_dir,
            save_dir,
            game,
            profile,
            state,
        }
    }

    fn write_save(&self, relative: &str, content: &[u8]) {
        let path = self.save_dir.join(relative);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn read_save(&self, relative: &str) -> Vec<u8> {
        fs::read(self.save_dir.join(relative)).expect("read save file")
    }

    fn commit_save(&self, created_at_override: Option<&str>) -> SaveVersion {
        let latest = {
            let store = self.state.store.lock().unwrap();
            let latest_id = store.games[0].latest_save_version_id.as_deref();
            latest_id.and_then(|id| {
                store
                    .save_versions
                    .iter()
                    .find(|v| v.version_id == id)
                    .cloned()
            })
        };
        let mut version =
            SaveRepository::commit_in(&self.state, &self.game, &self.profile, latest.as_ref(), |_, _| {})
                .expect("commit_in")
                .expect("expected save changes to create a new version");
        if let Some(ts) = created_at_override {
            version.created_at = ts.to_string();
        }
        self.state
            .with_store_mut(|store| {
                store.save_versions.push(version.clone());
                store.games[0].latest_save_version_id = Some(version.version_id.clone());
                GameRepository::persist_in(&self.app_data_dir, store)
            })
            .expect("persist committed version");
        version
    }

    fn current_game(&self) -> Game {
        self.state.store.lock().unwrap().games[0].clone()
    }

    fn client(&self, server: &MockBaiduServer) -> BaiduNetdiskClient {
        server.client(self.app_data_dir.clone())
    }
}

#[test]
fn commit_upload_manifest_cache_hit_and_overview_synced() {
    let server = MockBaiduServer::start();
    let machine = MachineFixture::new(
        "cloud-sync-basic",
        "elden-ring",
        &["slot1.sav", "sub/settings.cfg"],
    );
    let client = machine.client(&server);

    machine.write_save("slot1.sav", b"save-v1-alpha");
    machine.write_save("sub/settings.cfg", b"volume=80");
    let v1 = machine.commit_save(Some("1000"));

    let messages = Mutex::new(Vec::<String>::new());
    let uploaded = CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v1,
        10,
        |_, msg| {
            messages.lock().unwrap().push(msg.to_string());
            true
        },
        || Ok(()),
    )
    .expect("upload_save_version_in");

    assert_eq!(uploaded.version_id, v1.version_id);
    assert_eq!(uploaded.file_count, 2);
    assert!(uploaded.package_sha256.as_deref().is_some_and(|h| h.len() == 64));
    assert!(server.file_exists(&uploaded.package_path));
    assert!(server.file_exists(&CloudSaveService::remote_manifest_path("elden-ring").unwrap()));

    let progress = messages.into_inner().unwrap();
    assert!(
        progress.iter().all(|m| !m.contains("本体包")),
        "save upload progress must rewrite 本体包 -> 存档包, got: {progress:?}"
    );

    // Fetch manifest again: `save_manifest` cached it with `server_mtime`, so fetch_manifest
    // must hit the local disk cache without issuing any `/dlink/` download request.
    server.clear_requests();
    let manifest = CloudSaveService::fetch_manifest(&client, "elden-ring", &machine.game.game_uid)
        .expect("fetch_manifest")
        .expect("manifest exists");
    assert_eq!(manifest.latest_version_id.as_deref(), Some(v1.version_id.as_str()));
    assert_eq!(manifest.versions.len(), 1);
    assert_eq!(
        server.request_count(|r| r.path.starts_with("/dlink/")),
        0,
        "manifest fetch should hit server_mtime disk cache without downloading"
    );

    let overview = CloudSaveService::get_overview_with_client(
        &machine.app_data_dir,
        &machine.state,
        Some(&client),
        &machine.current_game(),
    )
    .expect("get_overview_with_client");
    assert_eq!(overview.status.sync_state, "synced");
    assert_eq!(overview.status.local_version_count, 1);
    assert_eq!(overview.status.cloud_version_count, 1);
    assert_eq!(
        overview.status.latest_cloud_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
}

#[test]
fn out_of_order_retry_upload_preserves_newer_cloud_latest_and_prunes_oldest() {
    let server = MockBaiduServer::start();
    let machine = MachineFixture::new("cloud-sync-merge", "hades-ii", &["slot1.sav"]);
    let client = machine.client(&server);

    machine.write_save("slot1.sav", b"progress-v1");
    let v1 = machine.commit_save(Some("1000"));
    machine.write_save("slot1.sav", b"progress-v2");
    let v2 = machine.commit_save(Some("2000"));
    machine.write_save("slot1.sav", b"progress-v3");
    let v3 = machine.commit_save(Some("3000"));

    // Upload newer v2 FIRST.
    let remote_v2 = CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v2,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload v2");

    // Simulate a delayed retry of older v1 arriving AFTER v2.
    let remote_v1 = CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v1,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload delayed v1");

    let manifest = CloudSaveService::fetch_manifest(&client, "hades-ii", &machine.game.game_uid)
        .expect("fetch manifest")
        .expect("manifest exists");
    assert_eq!(manifest.versions.len(), 2);
    assert_eq!(
        manifest.latest_version_id.as_deref(),
        Some(v2.version_id.as_str()),
        "delayed upload of older v1 must NEVER regress cloud latest_version_id from v2"
    );

    // Upload v3 with keep_limit=2 -> v3 and v2 stay, oldest v1 is pruned remotely too.
    CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v3,
        2,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload v3 with keep_limit=2");

    let pruned = CloudSaveService::fetch_manifest(&client, "hades-ii", &machine.game.game_uid)
        .expect("fetch pruned manifest")
        .expect("manifest exists");
    assert_eq!(pruned.versions.len(), 2);
    assert_eq!(pruned.latest_version_id.as_deref(), Some(v3.version_id.as_str()));
    assert!(pruned.versions.iter().any(|v| v.version_id == v2.version_id));
    assert!(pruned.versions.iter().any(|v| v.version_id == v3.version_id));
    assert!(
        !server.file_exists(&remote_v1.package_path),
        "pruned oldest version v1 should be deleted from remote storage"
    );
    assert!(server.file_exists(&remote_v2.package_path));
}

#[test]
fn new_machine_download_import_and_restore_protects_local_save_and_updates_store() {
    let server = MockBaiduServer::start();

    // Machine A uploads v1.
    let machine_a = MachineFixture::new("cloud-machine-a", "hollow-knight", &["user1.dat"]);
    let client_a = machine_a.client(&server);
    machine_a.write_save("user1.dat", b"machine-a-112-percent");
    let v1 = machine_a.commit_save(Some("2000"));
    let remote_v1 = CloudSaveService::upload_save_version_in(
        &machine_a.state,
        &client_a,
        &machine_a.current_game(),
        &machine_a.profile,
        &v1,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("machine A upload");

    // Machine B is a fresh machine with its own local progress.
    let machine_b = MachineFixture::new("cloud-machine-b", "hollow-knight", &["user1.dat"]);
    let client_b = machine_b.client(&server);
    machine_b.write_save("user1.dat", b"machine-b-fresh-start");

    let overview_before = CloudSaveService::get_overview_with_client(
        &machine_b.app_data_dir,
        &machine_b.state,
        Some(&client_b),
        &machine_b.current_game(),
    )
    .expect("machine B overview before restore");
    assert_eq!(overview_before.status.sync_state, "cloud_ahead");
    assert_eq!(overview_before.versions.len(), 1);

    let confirmed = AtomicBool::new(false);
    let committed = AtomicBool::new(false);
    let restored = CloudSaveService::download_and_restore_cloud_save_in(
        &machine_b.app_data_dir,
        &machine_b.state,
        &client_b,
        &machine_b.current_game(),
        &machine_b.profile,
        &remote_v1,
        |_, _| true,
        |plan| {
            let (written, _) = plan.file_counts();
            assert_eq!(written, 1);
            confirmed.store(true, Ordering::SeqCst);
            Ok(())
        },
        || {
            committed.store(true, Ordering::SeqCst);
            Ok(())
        },
    )
    .expect("machine B download and restore");

    assert!(confirmed.load(Ordering::SeqCst));
    assert!(committed.load(Ordering::SeqCst));
    assert_eq!(restored.version_id, v1.version_id);
    assert_eq!(machine_b.read_save("user1.dat"), b"machine-a-112-percent");

    // Machine B should have persisted BOTH the auto-protected local backup and the imported cloud version.
    let persisted = GameRepository::load_in(&machine_b.app_data_dir).expect("reload machine B store");
    assert_eq!(
        persisted.games[0].latest_save_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
    assert_eq!(
        persisted.save_versions.len(),
        2,
        "should retain both imported cloud version and auto-protected local backup"
    );

    let overview_after = CloudSaveService::get_overview_with_client(
        &machine_b.app_data_dir,
        &machine_b.state,
        Some(&client_b),
        &machine_b.current_game(),
    )
    .expect("machine B overview after restore");
    assert_eq!(overview_after.status.sync_state, "synced");
}

#[test]
fn tampered_remote_package_is_rejected_without_touching_local_saves() {
    let server = MockBaiduServer::start();

    let machine_a = MachineFixture::new("cloud-tamper-a", "celeste", &["0.celeste"]);
    let client_a = machine_a.client(&server);
    machine_a.write_save("0.celeste", b"clean-summit-save");
    let v1 = machine_a.commit_save(Some("1000"));
    let remote_v1 = CloudSaveService::upload_save_version_in(
        &machine_a.state,
        &client_a,
        &machine_a.current_game(),
        &machine_a.profile,
        &v1,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload clean v1");

    // Flip a byte inside the remote ZIP while keeping the exact same byte length so size check passes
    // and SHA-256 verification catches the tampering.
    let mut corrupted = server
        .get_file(&remote_v1.package_path)
        .expect("remote zip exists")
        .bytes;
    corrupted[0] ^= 0xFF;
    server.overwrite_file_bytes(&remote_v1.package_path, corrupted);

    let machine_b = MachineFixture::new("cloud-tamper-b", "celeste", &["0.celeste"]);
    let client_b = machine_b.client(&server);
    machine_b.write_save("0.celeste", b"precious-local-save");

    let err = CloudSaveService::download_and_restore_cloud_save_in(
        &machine_b.app_data_dir,
        &machine_b.state,
        &client_b,
        &machine_b.current_game(),
        &machine_b.profile,
        &remote_v1,
        |_, _| true,
        |_| Ok(()),
        || Ok(()),
    )
    .expect_err("tampered package must be rejected");
    assert!(
        err.contains("SHA-256") || err.contains("完整性校验失败"),
        "expected SHA-256 integrity error, got: {err}"
    );
    assert_eq!(
        machine_b.read_save("0.celeste"),
        b"precious-local-save",
        "rejected tamper must never modify local save files"
    );
    assert!(
        machine_b.state.store.lock().unwrap().save_versions.is_empty(),
        "rejected tamper must not pollute local save_versions"
    );
}

#[test]
fn delete_cloud_version_updates_manifest_and_unsafe_paths_make_zero_remote_requests() {
    let server = MockBaiduServer::start();
    let machine = MachineFixture::new("cloud-delete-safety", "dead-cells", &["user_0.dat"]);
    let client = machine.client(&server);

    machine.write_save("user_0.dat", b"run-1");
    let v1 = machine.commit_save(Some("1000"));
    machine.write_save("user_0.dat", b"run-2");
    let v2 = machine.commit_save(Some("2000"));

    let remote_v1 = CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v1,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload v1");
    let remote_v2 = CloudSaveService::upload_save_version_in(
        &machine.state,
        &client,
        &machine.current_game(),
        &machine.profile,
        &v2,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload v2");

    let after_delete = CloudSaveService::delete_cloud_version(
        &client,
        "dead-cells",
        &machine.game.game_uid,
        &v2.version_id,
    )
    .expect("delete v2");
    assert_eq!(after_delete.versions.len(), 1);
    assert_eq!(
        after_delete.latest_version_id.as_deref(),
        Some(v1.version_id.as_str())
    );
    assert!(!server.file_exists(&remote_v2.package_path));
    assert!(server.file_exists(&remote_v1.package_path));

    // Path traversal / cross-game package_path must fail BEFORE any HTTP call.
    server.clear_requests();
    assert!(
        CloudSaveService::delete_cloud_version(&client, "../escape", &machine.game.game_uid, "v1")
            .is_err()
    );
    assert!(
        CloudSaveService::delete_cloud_version(&client, "a/b", &machine.game.game_uid, "v1")
            .is_err()
    );

    let forged_remote = CloudSaveManifestVersion {
        package_path: "/apps/GameSaver/saves/other-game/v1.zip".to_string(),
        ..remote_v1
    };
    let forged_err = CloudSaveService::download_and_import_save_version_in(
        &machine.app_data_dir,
        &machine.state,
        &client,
        &machine.current_game(),
        &forged_remote,
        |_, _| true,
    )
    .expect_err("forged cross-game package_path must fail");
    assert!(forged_err.contains("不属于当前游戏"));
    assert!(
        server.requests().is_empty(),
        "unsafe game_key or forged package_path must not trigger any remote IO, got: {:?}",
        server.requests()
    );
}

#[test]
fn auto_sync_rejects_diverged_cloud_branch_while_manual_upload_and_dirty_flag_work() {
    let server = MockBaiduServer::start();
    let machine_a = MachineFixture::new("sync-diverge-a", "diverge-game", &["slot1.sav"]);
    let machine_b = MachineFixture::new("sync-diverge-b", "diverge-game", &["slot1.sav"]);
    machine_a
        .state
        .with_store_mut(|s| {
            s.games[0].save_profile_id = Some(machine_a.profile.profile_id.clone());
            Ok(())
        })
        .unwrap();
    machine_b
        .state
        .with_store_mut(|s| {
            s.games[0].save_profile_id = Some(machine_b.profile.profile_id.clone());
            Ok(())
        })
        .unwrap();

    let client_a = server.client(machine_a.app_data_dir.clone());
    let client_b = server.client(machine_b.app_data_dir.clone());

    // 1. A 提交并上传共同祖先 v0
    machine_a.write_save("slot1.sav", b"shared-base-v0");
    let v0 = machine_a.commit_save(Some("1000"));
    assert_eq!(v0.parent_version_id, None);
    let remote_v0 = CloudSaveService::upload_save_version_in(
        &machine_a.state,
        &client_a,
        &machine_a.current_game(),
        &machine_a.profile,
        &v0,
        10,
        |_, _| true,
        || Ok(()),
    )
    .expect("upload v0");

    // 2. B 还原 v0 后继续游玩生成 vB (parent = v0) 并上传
    CloudSaveService::download_and_restore_cloud_save_in(
        &machine_b.app_data_dir,
        &machine_b.state,
        &client_b,
        &machine_b.current_game(),
        &machine_b.profile,
        &remote_v0,
        |_, _| true,
        |_| Ok(()),
        || Ok(()),
    )
    .expect("machine B restore v0");
    machine_b.write_save("slot1.sav", b"machine-b-progress");
    let vb = machine_b.commit_save(Some("1100"));
    assert_eq!(vb.parent_version_id.as_deref(), Some(v0.version_id.as_str()));
    CloudSaveService::upload_save_version_in_with_guard(
        &machine_b.state,
        &client_b,
        &machine_b.current_game(),
        &machine_b.profile,
        &vb,
        10,
        UploadGuard::RejectOnDivergence,
        |_, _| true,
        || Ok(()),
    )
    .expect("machine B fast-forward auto upload should succeed");

    // 3. A 离线从 v0 继续游玩生成 vA (parent = v0，且本机时间戳更大 = 9999)
    machine_a.write_save("slot1.sav", b"machine-a-offline-progress");
    let va = machine_a.commit_save(Some("9999"));
    assert_eq!(va.parent_version_id.as_deref(), Some(v0.version_id.as_str()));

    // A 查询云端状态必须识别为 conflict（即使 A 时间戳比 B 新得多）
    let overview_a = CloudSaveService::get_overview_with_client(
        &machine_a.app_data_dir,
        &machine_a.state,
        Some(&client_a),
        &machine_a.current_game(),
    )
    .expect("overview on machine A");
    assert_eq!(overview_a.status.sync_state, "conflict");
    assert!(!overview_a.status.local_uncommitted_changes);

    // 4. A 退出游戏的自动同步（RejectOnDivergence）必须被拦截，不得覆盖云端 latest_version_id
    let auto_err = CloudSaveService::upload_save_version_in_with_guard(
        &machine_a.state,
        &client_a,
        &machine_a.current_game(),
        &machine_a.profile,
        &va,
        10,
        UploadGuard::RejectOnDivergence,
        |_, _| true,
        || Ok(()),
    )
    .expect_err("diverged auto-sync must be rejected");
    assert!(auto_err.contains("分叉") || auto_err.contains("云端存档"));
    let manifest_after_reject =
        CloudSaveService::fetch_manifest(&client_a, "diverge-game", &machine_a.game.game_uid)
            .expect("fetch manifest")
            .expect("manifest exists");
    assert_eq!(
        manifest_after_reject.latest_version_id.as_deref(),
        Some(vb.version_id.as_str()),
        "cloud latest_version_id must remain machine B's version after auto-sync rejection"
    );

    // 5. 用户手动解决冲突时（AllowOverwrite）允许显式上传 vA
    CloudSaveService::upload_save_version_in_with_guard(
        &machine_a.state,
        &client_a,
        &machine_a.current_game(),
        &machine_a.profile,
        &va,
        10,
        UploadGuard::AllowOverwrite,
        |_, _| true,
        || Ok(()),
    )
    .expect("explicit manual upload should resolve conflict");

    // 6. 磁盘被软件外直接改写后，overview 必须报告 local_uncommitted_changes = true；
    // 调用 backup_save_now_in 后生成新版本（parent = vA）并清除未提交标记
    machine_a.write_save("slot1.sav", b"edited-outside-gamesaver");
    let dirty_overview = CloudSaveService::get_overview_with_client(
        &machine_a.app_data_dir,
        &machine_a.state,
        Some(&client_a),
        &machine_a.current_game(),
    )
    .expect("dirty overview");
    assert!(dirty_overview.status.local_uncommitted_changes);
    assert!(dirty_overview
        .status
        .warnings
        .iter()
        .any(|w| w.contains("尚未备份")));

    let backed_up_id = backup_save_now_in(
        &machine_a.app_data_dir,
        &machine_a.state,
        &machine_a.game.game_uid,
    )
    .expect("backup_save_now_in")
    .expect("should create new version for dirty disk");
    let clean_overview = CloudSaveService::get_overview_with_client(
        &machine_a.app_data_dir,
        &machine_a.state,
        Some(&client_a),
        &machine_a.current_game(),
    )
    .expect("clean overview after manual backup");
    assert!(!clean_overview.status.local_uncommitted_changes);
    assert_eq!(clean_overview.status.sync_state, "local_ahead");
    let store = machine_a.state.store.lock().unwrap();
    let backed_up = store
        .save_versions
        .iter()
        .find(|v| v.version_id == backed_up_id)
        .expect("backed up version in store");
    assert_eq!(
        backed_up.parent_version_id.as_deref(),
        Some(va.version_id.as_str())
    );
}
