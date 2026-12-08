mod common;

use common::mock_baidu::{MockBaiduServer, TempDir};
use gamesaver_next_lib::{
    app_state::AppState,
    commands::baidu_commands::{
        delete_remote_body_task_in, download_body_task_in, finish_cloud_install_task,
        finish_upload_body_task, install_cloud_game_task_in, reconcile_local_body_versions_in,
        release_transfer, repair_cloud_body_manifest_task_in, reserve_cloud_install,
        reserve_transfer, update_upload_record_in, upload_body_task_in,
    },
    domain::{AppStore, Game, GameBodyVersion, GameLifecycle, TaskCategory, TaskStatus},
    repositories::GameRepository,
    services::{
        cloud_manifest_service::RemoteBodyPackage, BaiduNetdiskClient, BodyPackageService,
        RemoteBodyPackageList, TaskService,
    },
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

struct CloudFixture {
    _dir: TempDir,
    server: MockBaiduServer,
    data_dir: PathBuf,
    library_root: PathBuf,
    state: AppState,
    client: BaiduNetdiskClient,
    game: Game,
    version: GameBodyVersion,
    package_path: PathBuf,
}

impl CloudFixture {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let server = MockBaiduServer::start();
        let data_dir = dir.path().join("app-data");
        let library_root = dir.path().join("library");
        let games_root = library_root.join("games");
        let cache_root = library_root.join("body-packages");
        fs::create_dir_all(&data_dir).expect("create data dir");
        fs::create_dir_all(&games_root).expect("create games root");
        fs::create_dir_all(&cache_root).expect("create cache root");

        let mut game = Game::new_pending("Celeste", String::new(), "game.exe");
        game.game_key = "celeste".to_string();
        game.lifecycle = GameLifecycle::Active;
        let managed_path = games_root.join(&game.game_uid);
        game.managed_path = managed_path.to_string_lossy().into_owned();
        write_file(&managed_path.join("game.exe"), b"celeste-binary-v1");
        write_file(&managed_path.join("data/level1.bin"), b"level-1-content");

        let version_id = "ver-body-001".to_string();
        let pkg = BodyPackageService::create_package_with_exclusions(
            &managed_path,
            &cache_root,
            &game.game_uid,
            &version_id,
            &game.launch.executable_relative_path,
            &[],
            |_, _| {},
            || false,
        )
        .expect("create body package");

        game.mark_body_upload_pending();
        game.record_pending_body_package(&version_id);

        let version = GameBodyVersion {
            version_id: version_id.clone(),
            game_uid: game.game_uid.clone(),
            created_at: "1700000100".to_string(),
            archive_path: String::new(),
            file_count: pkg.manifest.file_count,
            total_bytes: pkg.manifest.total_bytes,
            package_path: Some(pkg.package_path.to_string_lossy().into_owned()),
            sha256: Some(pkg.sha256.clone()),
            excluded_items: Vec::new(),
            upload_status: Some("local_only".to_string()),
            remote_path: None,
            remote_fs_id: None,
            remote_size: None,
        };

        let mut store = AppStore::default();
        store.games.push(game.clone());
        store.body_versions.push(version.clone());
        GameRepository::persist_in(&data_dir, &store).expect("persist store");

        let state = AppState::new(
            store,
            library_root.clone(),
            HashMap::new(),
            data_dir.join("tasks.json"),
        );
        let client = server.client(data_dir.clone());

        Self {
            _dir: dir,
            server,
            data_dir,
            library_root,
            state,
            client,
            game,
            version,
            package_path: pkg.package_path,
        }
    }

    fn upload_version_successfully(&self) -> (String, u64) {
        let claim = self
            .state
            .claim_body_package(&self.game.game_uid)
            .expect("claim body package");
        let task_id = TaskService::create(
            &self.state,
            "upload_game_body_package",
            TaskCategory::BodyTransfer,
            Some(self.game.game_uid.clone()),
            "准备上传本体包",
        )
        .expect("create upload task");
        let res = upload_body_task_in(
            &self.data_dir,
            &self.state,
            &self.client,
            &task_id,
            &self.game,
            &self.version,
            Some(&self.package_path),
        );
        let summary = res.as_ref().expect("upload_body_task_in succeeded").clone();
        finish_upload_body_task(
            &self.state,
            &task_id,
            &claim,
            &self.game.game_uid,
            true,
            res,
            |status| {
                update_upload_record_in(
                    &self.data_dir,
                    &self.state,
                    &self.game.game_uid,
                    &self.version.version_id,
                    status,
                    None,
                )
            },
        );
        (
            summary["remotePath"].as_str().unwrap().to_string(),
            summary["remoteFsId"].as_u64().unwrap(),
        )
    }
}

#[test]
fn upload_body_happy_path_publishes_manifest_catalog_clears_pending_flag_and_releases_claim() {
    let fx = CloudFixture::new("baidu-orch-upload-happy");
    let (remote_path, remote_fs_id) = fx.upload_version_successfully();

    let remote_dir = BaiduNetdiskClient::remote_body_dir(&fx.game.game_key).unwrap();
    assert!(fx.server.file_exists(&remote_path));
    assert!(fx.server.file_exists(&format!("{remote_dir}/manifest.json")));
    assert!(fx.server.file_exists(&format!("{remote_dir}/game.json")));

    let persisted = GameRepository::load_in(&fx.data_dir).expect("reload store");
    assert!(
        persisted.games[0].pending_body_upload.is_none(),
        "pending_body_upload must be cleared after manifest publication"
    );
    assert_eq!(
        persisted.body_versions[0].upload_status.as_deref(),
        Some("synced")
    );
    assert_eq!(
        persisted.body_versions[0].remote_fs_id,
        Some(remote_fs_id)
    );

    // Lock must be released after finish_upload_body_task
    let second_claim = fx
        .state
        .claim_body_package(&fx.game.game_uid)
        .expect("package claim must be released");
    fx.state.release_operation(&second_claim);
}

#[test]
fn upload_body_quota_failure_and_cancel_revert_status_and_release_claim() {
    let fx = CloudFixture::new("baidu-orch-upload-fail-cancel");

    // Case A: Insufficient quota
    fx.server.set_quota(1024, 1024, 0, false);
    let claim_a = fx
        .state
        .claim_body_package(&fx.game.game_uid)
        .expect("claim A");
    let task_a = TaskService::create(
        &fx.state,
        "upload_game_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "上传",
    )
    .expect("task A");
    let res_a = upload_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &task_a,
        &fx.game,
        &fx.version,
        Some(&fx.package_path),
    );
    assert!(res_a
        .as_ref()
        .expect_err("quota error expected")
        .contains("百度网盘剩余空间不足"));
    finish_upload_body_task(
        &fx.state,
        &task_a,
        &claim_a,
        &fx.game.game_uid,
        true,
        res_a,
        |status| {
            update_upload_record_in(
                &fx.data_dir,
                &fx.state,
                &fx.game.game_uid,
                &fx.version.version_id,
                status,
                None,
            )
        },
    );
    assert_eq!(
        TaskService::get(&fx.state, &task_a).unwrap().status,
        TaskStatus::Failed
    );
    assert_eq!(
        GameRepository::load_in(&fx.data_dir).unwrap().body_versions[0]
            .upload_status
            .as_deref(),
        Some("failed")
    );

    // Case B: Restore quota and cancel before upload completes
    fx.server
        .set_quota(10 * 1024 * 1024 * 1024, 0, 10 * 1024 * 1024 * 1024, false);
    let claim_b = fx
        .state
        .claim_body_package(&fx.game.game_uid)
        .expect("claim B must succeed because claim A was released");
    let task_b = TaskService::create(
        &fx.state,
        "upload_game_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "上传",
    )
    .expect("task B");
    TaskService::cancel(&fx.state, &task_b).expect("cancel task B");
    let res_b = upload_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &task_b,
        &fx.game,
        &fx.version,
        Some(&fx.package_path),
    );
    assert_eq!(res_b.as_ref().err().map(String::as_str), Some("任务已取消"));
    finish_upload_body_task(
        &fx.state,
        &task_b,
        &claim_b,
        &fx.game.game_uid,
        true,
        res_b,
        |status| {
            update_upload_record_in(
                &fx.data_dir,
                &fx.state,
                &fx.game.game_uid,
                &fx.version.version_id,
                status,
                None,
            )
        },
    );
    assert_eq!(
        TaskService::get(&fx.state, &task_b).unwrap().status,
        TaskStatus::Cancelled
    );
    assert_eq!(
        GameRepository::load_in(&fx.data_dir).unwrap().body_versions[0]
            .upload_status
            .as_deref(),
        Some("local_only")
    );
    // Lock released after cancel too
    let claim_c = fx
        .state
        .claim_body_package(&fx.game.game_uid)
        .expect("claim C must succeed after cancel");
    fx.state.release_operation(&claim_c);
}

#[test]
fn upload_manifest_failure_marks_manifest_pending_attaches_retry_and_repair_recovers_it() {
    let fx = CloudFixture::new("baidu-orch-manifest-repair");

    // Block `cloud-manifest-temp` with a regular file so ZIP upload succeeds cleanly,
    // then `sync_cloud_manifest_in` fails right after upload and triggers `manifest_pending`!
    let manifest_temp_blocker = fx.data_dir.join("cloud-manifest-temp");
    write_file(&manifest_temp_blocker, b"block-temp-dir");

    let claim = fx
        .state
        .claim_body_package(&fx.game.game_uid)
        .expect("claim");
    let upload_task = TaskService::create(
        &fx.state,
        "upload_game_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "上传",
    )
    .expect("upload task");
    let res = upload_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &upload_task,
        &fx.game,
        &fx.version,
        Some(&fx.package_path),
    );
    assert!(res.is_err(), "list outage must fail manifest sync step");
    finish_upload_body_task(
        &fx.state,
        &upload_task,
        &claim,
        &fx.game.game_uid,
        true,
        res,
        |status| {
            update_upload_record_in(
                &fx.data_dir,
                &fx.state,
                &fx.game.game_uid,
                &fx.version.version_id,
                status,
                None,
            )
        },
    );

    // 1. Task has retry=repair_cloud_body_manifest, local version marked manifest_pending, lock released
    let failed_task = TaskService::get(&fx.state, &upload_task).unwrap();
    assert_eq!(failed_task.status, TaskStatus::Failed);
    assert_eq!(failed_task.message, "本体包已上传，云端版本清单待修复");
    assert_eq!(
        failed_task.retry.as_ref().map(|r| r.operation.as_str()),
        Some("repair_cloud_body_manifest")
    );
    let mid_store = GameRepository::load_in(&fx.data_dir).unwrap();
    assert_eq!(
        mid_store.body_versions[0].upload_status.as_deref(),
        Some("manifest_pending")
    );
    assert!(mid_store.games[0].pending_body_upload.is_some());

    // 2. Unblock temp dir and run repair_cloud_body_manifest_task_in -> rebuilds manifest & catalog and clears pending_body_upload
    fs::remove_file(&manifest_temp_blocker).expect("remove manifest temp blocker");
    let remote_dir = BaiduNetdiskClient::remote_body_dir(&fx.game.game_key).unwrap();
    let repair_task = TaskService::create(
        &fx.state,
        "repair_cloud_body_manifest",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "修复云端清单",
    )
    .expect("repair task");
    let repair_summary = repair_cloud_body_manifest_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &repair_task,
        &fx.game,
        &remote_dir,
    )
    .expect("repair must succeed");
    assert_eq!(repair_summary["versionCount"], 1);
    assert!(fx.server.file_exists(&format!("{remote_dir}/manifest.json")));
    assert!(fx.server.file_exists(&format!("{remote_dir}/game.json")));

    let final_store = GameRepository::load_in(&fx.data_dir).unwrap();
    assert!(final_store.games[0].pending_body_upload.is_none());
    assert_eq!(
        final_store.body_versions[0].upload_status.as_deref(),
        Some("synced")
    );
}

#[test]
fn download_tamper_cleanup_remote_delete_and_reconcile_keep_local_state_consistent() {
    let fx = CloudFixture::new("baidu-orch-download-delete-reconcile");
    let (remote_path, remote_fs_id) = fx.upload_version_successfully();
    let remote_dir = BaiduNetdiskClient::remote_body_dir(&fx.game.game_key).unwrap();
    let valid_remote_bytes = fx
        .server
        .get_file(&remote_path)
        .expect("remote zip exists")
        .bytes;

    // 1. Remove local cached ZIP and download back cleanly
    fs::remove_file(&fx.package_path).expect("remove local zip");
    let dl_task = TaskService::create(
        &fx.state,
        "download_game_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "下载",
    )
    .expect("dl task");
    let dl_summary = download_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &dl_task,
        &fx.game,
        &remote_dir,
        &remote_path,
        Some(remote_fs_id),
    )
    .expect("download_body_task_in succeeds");
    assert_eq!(dl_summary["versionId"], fx.version.version_id);
    assert!(fx.package_path.is_file());

    // 2. Tamper remote ZIP bytes -> download must reject SHA-256 mismatch and leave zero .download-* temp files
    fs::remove_file(&fx.package_path).expect("remove local zip again");
    let mut tampered = valid_remote_bytes.clone();
    tampered[0] ^= 0xFF;
    fx.server.overwrite_file_bytes(&remote_path, tampered);
    let bad_dl_task = TaskService::create(
        &fx.state,
        "download_game_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "下载",
    )
    .expect("bad dl task");
    let dl_err = download_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &bad_dl_task,
        &fx.game,
        &remote_dir,
        &remote_path,
        Some(remote_fs_id),
    )
    .expect_err("tampered zip must be rejected");
    assert!(dl_err.contains("校验失败"), "unexpected error: {dl_err}");
    let cache_dir = fx.library_root.join("body-packages").join(&fx.game.game_uid);
    let leftover_temps = fs::read_dir(&cache_dir)
        .expect("read cache dir")
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".download-"))
        .count();
    assert_eq!(leftover_temps, 0, "temporary download file must be cleaned up");

    // 3. Reconcile local body versions against remote list (mismatch -> failed, missing -> local_only)
    reconcile_local_body_versions_in(
        &fx.data_dir,
        &fx.state,
        &fx.game.game_uid,
        &RemoteBodyPackageList {
            manifest_available: true,
            manifest_status: "present".into(),
            manifest_updated_at: Some("1700000100".into()),
            warnings: Vec::new(),
            packages: vec![RemoteBodyPackage {
                version_id: fx.version.version_id.clone(),
                path: remote_path.clone(),
                fs_id: remote_fs_id,
                size: valid_remote_bytes.len() as u64,
                md5: None,
                is_dir: false,
                server_mtime: Some(1700000100),
                package_sha256: fx.version.sha256.clone(),
                file_count: Some(fx.version.file_count),
                total_bytes: Some(fx.version.total_bytes),
                created_at: Some("1700000100".into()),
                sync_state: "mismatch".into(),
                manifest_verified: false,
            }],
        },
    )
    .expect("reconcile mismatch");
    assert_eq!(
        GameRepository::load_in(&fx.data_dir).unwrap().body_versions[0]
            .upload_status
            .as_deref(),
        Some("failed")
    );

    // 4. Restore valid remote ZIP and delete it via delete_remote_body_task_in
    fx.server
        .overwrite_file_bytes(&remote_path, valid_remote_bytes);
    let del_task = TaskService::create(
        &fx.state,
        "delete_remote_body_package",
        TaskCategory::BodyTransfer,
        Some(fx.game.game_uid.clone()),
        "删除云端本体包",
    )
    .expect("del task");
    delete_remote_body_task_in(
        &fx.data_dir,
        &fx.state,
        &fx.client,
        &del_task,
        Some(&fx.game),
        &fx.game.game_key,
        &remote_dir,
        &remote_path,
        Some(remote_fs_id),
    )
    .expect("delete_remote_body_task_in succeeds");
    assert!(!fx.server.file_exists(&remote_path));
    let after_delete = GameRepository::load_in(&fx.data_dir).unwrap();
    assert_eq!(
        after_delete.body_versions[0].upload_status.as_deref(),
        Some("local_only")
    );
    assert!(after_delete.body_versions[0].remote_path.is_none());
}

#[test]
fn install_cloud_game_end_to_end_and_failure_cleanup_release_locks_properly() {
    let fx = CloudFixture::new("baidu-orch-install-e2e");
    let (remote_path, remote_fs_id) = fx.upload_version_successfully();

    // --- Machine B: Fresh empty library installs game from Mock Baidu ---
    let dir_b = TempDir::new("baidu-orch-machine-b");
    let data_dir_b = dir_b.path().join("app-data");
    let library_root_b = dir_b.path().join("library");
    fs::create_dir_all(&data_dir_b).unwrap();
    fs::create_dir_all(library_root_b.join("games")).unwrap();
    fs::create_dir_all(library_root_b.join("body-packages")).unwrap();

    let store_b = AppStore::default();
    GameRepository::persist_in(&data_dir_b, &store_b).unwrap();
    let state_b = AppState::new(
        store_b,
        library_root_b.clone(),
        HashMap::new(),
        data_dir_b.join("tasks.json"),
    );
    let client_b = fx.server.client(data_dir_b.clone());

    let (target, install_key) =
        reserve_cloud_install(&state_b, &fx.game.game_uid, &fx.game.game_key, false)
            .expect("reserve cloud install");
    // Double install reservation for same cloud game must be rejected
    assert!(
        reserve_cloud_install(&state_b, &fx.game.game_uid, &fx.game.game_key, false).is_err(),
        "concurrent cloud install for same game must be rejected"
    );

    let install_task = TaskService::create(
        &state_b,
        "install_cloud_game",
        TaskCategory::BodyTransfer,
        Some(target.game_uid.clone()),
        "安装云端游戏",
    )
    .expect("install task");
    let install_res = install_cloud_game_task_in(
        &data_dir_b,
        &state_b,
        &client_b,
        &install_task,
        &fx.game.game_uid,
        &target,
        &remote_path,
        Some(remote_fs_id),
    );
    assert!(install_res.is_ok(), "install failed: {install_res:?}");
    finish_cloud_install_task(
        &state_b,
        &install_task,
        &target.game_uid,
        &install_key,
        install_res,
    );

    assert_eq!(
        TaskService::get(&state_b, &install_task).unwrap().status,
        TaskStatus::Success
    );
    assert_eq!(
        fs::read(target.managed_path.join("game.exe")).expect("installed exe"),
        b"celeste-binary-v1"
    );
    let persisted_b = GameRepository::load_in(&data_dir_b).unwrap();
    assert_eq!(persisted_b.games.len(), 1);
    assert!(matches!(persisted_b.games[0].lifecycle, GameLifecycle::Active));
    // Transfer lock released after clean install
    reserve_transfer(&state_b, &target.game_uid).expect("transfer lock released after install");
    release_transfer(&state_b, &target.game_uid);

    // --- Machine C: Tampered remote ZIP fails cleanly, RAII guards remove temp ZIP & staging, locks released ---
    let dir_c = TempDir::new("baidu-orch-machine-c");
    let data_dir_c = dir_c.path().join("app-data");
    let library_root_c = dir_c.path().join("library");
    fs::create_dir_all(&data_dir_c).unwrap();
    fs::create_dir_all(library_root_c.join("games")).unwrap();
    fs::create_dir_all(library_root_c.join("body-packages")).unwrap();

    let store_c = AppStore::default();
    GameRepository::persist_in(&data_dir_c, &store_c).unwrap();
    let state_c = AppState::new(
        store_c,
        library_root_c.clone(),
        HashMap::new(),
        data_dir_c.join("tasks.json"),
    );
    let client_c = fx.server.client(data_dir_c.clone());

    // Tamper remote ZIP bytes
    let mut tampered = fx.server.get_file(&remote_path).unwrap().bytes;
    tampered[0] ^= 0xAA;
    fx.server.overwrite_file_bytes(&remote_path, tampered);

    let (target_c, install_key_c) =
        reserve_cloud_install(&state_c, &fx.game.game_uid, &fx.game.game_key, false)
            .expect("reserve C");
    let task_c = TaskService::create(
        &state_c,
        "install_cloud_game",
        TaskCategory::BodyTransfer,
        Some(target_c.game_uid.clone()),
        "安装云端游戏",
    )
    .expect("task C");
    let res_c = install_cloud_game_task_in(
        &data_dir_c,
        &state_c,
        &client_c,
        &task_c,
        &fx.game.game_uid,
        &target_c,
        &remote_path,
        Some(remote_fs_id),
    );
    assert!(res_c.is_err(), "tampered cloud install must fail");
    finish_cloud_install_task(
        &state_c,
        &task_c,
        &target_c.game_uid,
        &install_key_c,
        res_c,
    );

    assert_eq!(
        TaskService::get(&state_c, &task_c).unwrap().status,
        TaskStatus::Failed
    );
    // RAII guards must have deleted staging dir & downloaded temp ZIP
    let staging_entries = fs::read_dir(library_root_c.join("games"))
        .unwrap()
        .filter_map(|e| e.ok())
        .count();
    assert_eq!(staging_entries, 0, "CloudInstallStagingGuard must clean staging dir");
    let pkg_dir_c = library_root_c
        .join("body-packages")
        .join(&target_c.game_uid);
    let leftover_pkgs = if pkg_dir_c.exists() {
        fs::read_dir(&pkg_dir_c)
            .unwrap()
            .filter_map(|e| e.ok())
            .count()
    } else {
        0
    };
    assert_eq!(leftover_pkgs, 0, "CloudInstallPackageGuard must clean temp ZIP");
    // Both install_key and transfer lock must be released so user can retry immediately
    let (retry_target, retry_key) =
        reserve_cloud_install(&state_c, &fx.game.game_uid, &fx.game.game_key, false)
            .expect("locks must be released after failed pre-commit install");
    finish_cloud_install_task(
        &state_c,
        &task_c,
        &retry_target.game_uid,
        &retry_key,
        Err("任务已取消".into()),
    );

    // --- Machine C: When .cloud-install.json journal exists, finish_cloud_install_task MUST retain transfer lock ---
    let (target_j, install_key_j) =
        reserve_cloud_install(&state_c, &fx.game.game_uid, &fx.game.game_key, false)
            .expect("reserve J");
    let journal = library_root_c
        .join("games")
        .join(format!(".{}.cloud-install.json", target_j.game_uid));
    write_file(&journal, b"{\"phase\":\"committing\"}");
    finish_cloud_install_task(
        &state_c,
        &task_c,
        &target_j.game_uid,
        &install_key_j,
        Err("simulated mid-commit crash".into()),
    );
    assert!(
        reserve_transfer(&state_c, &target_j.game_uid).is_err(),
        "pending cloud-install journal must retain transfer lock until restart recovery"
    );
}
