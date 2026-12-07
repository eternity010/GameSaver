mod common;

use common::mock_baidu::{MockBaiduServer, TempDir};
use gamesaver_next_lib::{
    domain::{
        AppStore, Game, GameBodyVersion, GameLifecycle, SaveProfile, SaveRootType, SaveScope,
        UnknownFilePolicy,
    },
    repositories::GameRepository,
    services::{
        BaiduNetdiskClient, BodyPackageService, CloudAccountService, CloudManifestService,
        GameBodyInstallService, GameBodyUpdateService, RemoteFile,
    },
};
use std::{fs, path::Path};

fn write_file(path: &Path, content: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

fn build_active_game(game_key: &str, display_name: &str, managed_path: &Path) -> Game {
    let mut game = Game::new_pending(
        display_name,
        managed_path.to_string_lossy().into_owned(),
        "game.exe",
    );
    game.game_key = game_key.to_string();
    game.lifecycle = GameLifecycle::Active;
    game
}

fn publish_body_version(
    client: &BaiduNetdiskClient,
    source_dir: &Path,
    cache_root: &Path,
    temp_root: &Path,
    game: &Game,
    version_id: &str,
    protected_paths: &[String],
    existing_versions: &mut Vec<GameBodyVersion>,
) -> (GameBodyVersion, RemoteFile) {
    let pkg = BodyPackageService::create_package_with_exclusions(
        source_dir,
        cache_root,
        &game.game_uid,
        version_id,
        &game.launch.executable_relative_path,
        protected_paths,
        |_, _| {},
        || false,
    )
    .expect("create body package");

    let mut version = GameBodyVersion {
        version_id: version_id.to_string(),
        game_uid: game.game_uid.clone(),
        created_at: "1700000000".to_string(),
        archive_path: String::new(),
        file_count: pkg.manifest.file_count,
        total_bytes: pkg.manifest.total_bytes,
        package_path: Some(pkg.package_path.to_string_lossy().into_owned()),
        sha256: Some(pkg.sha256.clone()),
        excluded_items: pkg.manifest.excluded_items,
        upload_status: None,
        remote_path: None,
        remote_fs_id: None,
        remote_size: None,
    };

    BodyPackageService::validate_package_structure_for_upload(
        &pkg.package_path,
        &version,
        &game.launch.executable_relative_path,
    )
    .expect("validate body package structure");

    let remote_dir = BaiduNetdiskClient::remote_body_dir(&game.game_key).expect("remote_body_dir");
    client.ensure_directory(&remote_dir).expect("ensure remote body dir");
    let remote_pkg_path = format!("{remote_dir}/{version_id}.zip");
    let uploaded = client
        .upload_file(&pkg.package_path, &remote_pkg_path, Some(&pkg.sha256), |_, _| true)
        .expect("upload body zip");

    version.upload_status = Some("uploaded".to_string());
    version.remote_path = Some(uploaded.path.clone());
    version.remote_fs_id = Some(uploaded.fs_id);
    version.remote_size = Some(uploaded.size);
    existing_versions.push(version.clone());

    let remote_files = client
        .list_if_exists(&remote_dir)
        .expect("list remote body dir")
        .expect("remote body dir exists");
    CloudManifestService::rebuild(
        client,
        &remote_dir,
        &game.game_key,
        &game.game_uid,
        &remote_files,
        existing_versions,
        temp_root,
    )
    .expect("rebuild cloud body manifest");

    let catalog = CloudManifestService::catalog_from_game(game);
    CloudManifestService::write_catalog(client, &remote_dir, &catalog, temp_root)
        .expect("write cloud catalog");

    (version, uploaded)
}

#[test]
fn body_package_upload_manifest_cover_and_store_cache_round_trip() {
    let server = MockBaiduServer::start();
    let dir = TempDir::new("body-publish-cache");
    let app_data = dir.join("app-data");
    let game_dir = dir.join("library/games/game-uid-1");
    let cache_root = dir.join("body-packages");
    let temp_root = dir.join("tmp");
    let store_cache = dir.join("store-cache");
    fs::create_dir_all(&app_data).unwrap();

    write_file(&game_dir.join("game.exe"), b"MZ-real-game-binary-v1");
    write_file(&game_dir.join("data/level1.pak"), b"level-1-assets-data");
    write_file(&game_dir.join("saves/slot1.sav"), b"protected-save-must-be-excluded");

    let game = build_active_game("sekiro", "Sekiro", &game_dir);
    let client = server.client(app_data);
    let mut versions = Vec::new();
    let (body_version, uploaded) = publish_body_version(
        &client,
        &game_dir,
        &cache_root,
        &temp_root,
        &game,
        "ver-1",
        &["saves/slot1.sav".to_string()],
        &mut versions,
    );

    assert_eq!(body_version.file_count, 2, "protected save must be excluded from body zip");
    assert!(body_version
        .excluded_items
        .iter()
        .any(|item| item.contains("slot1.sav")));
    assert!(server.file_exists(&uploaded.path));

    let remote_dir = BaiduNetdiskClient::remote_body_dir("sekiro").unwrap();
    let fake_jpg = b"\xff\xd8\xff\xe0MOCK-COVER-JPEG-BYTES\xff\xd9";
    CloudManifestService::write_cover(&client, &remote_dir, fake_jpg, &temp_root, Some(&store_cache))
        .expect("write_cover");

    // First store read downloads manifest + catalog (cover was already cached on write or fetched cleanly).
    let remote_files = client
        .list_if_exists(&remote_dir)
        .expect("list remote")
        .expect("dir exists");
    let (manifest, catalog) = CloudManifestService::read_store_metadata(
        &client,
        &remote_files,
        &remote_dir,
        &temp_root,
        &store_cache,
    );
    let manifest = manifest.expect("manifest read");
    let catalog = catalog.expect("catalog read");
    assert_eq!(manifest.game_key, "sekiro");
    assert_eq!(manifest.versions.len(), 1);
    assert_eq!(manifest.versions[0].version_id, "ver-1");
    assert_eq!(manifest.versions[0].package_sha256, body_version.sha256);
    assert_eq!(catalog.display_name, "Sekiro");
    assert_eq!(catalog.executable_relative_path, "game.exe");

    let cover = CloudManifestService::read_cover(
        &client,
        &remote_files,
        &remote_dir,
        &temp_root,
        Some(&store_cache),
    )
    .expect("read_cover")
    .expect("cover bytes");
    assert_eq!(cover, fake_jpg);

    // Second read with same remote_files metadata must hit disk cache with ZERO /dlink/ downloads!
    server.clear_requests();
    let (cached_manifest, cached_catalog) = CloudManifestService::read_store_metadata(
        &client,
        &remote_files,
        &remote_dir,
        &temp_root,
        &store_cache,
    );
    let cached_cover = CloudManifestService::read_cover(
        &client,
        &remote_files,
        &remote_dir,
        &temp_root,
        Some(&store_cache),
    )
    .expect("cached cover")
    .expect("cover present");
    assert_eq!(cached_manifest.unwrap().versions.len(), 1);
    assert_eq!(cached_catalog.unwrap().display_name, "Sekiro");
    assert_eq!(cached_cover, fake_jpg);
    assert_eq!(
        server.request_count(|r| r.path.starts_with("/dlink/")),
        0,
        "manifest, catalog, and cover should all hit disk cache on second read"
    );
}

#[test]
fn cloud_download_install_preserves_managed_saves_and_rolls_back_on_persist_error() {
    let server = MockBaiduServer::start();

    // Publisher machine publishes v1 and v2 into MockBaiduServer.
    let pub_dir = TempDir::new("body-publisher");
    let pub_client = server.client(pub_dir.join("app-data"));
    let src_v1 = pub_dir.join("src-v1");
    write_file(&src_v1.join("game.exe"), b"binary-v1");
    write_file(&src_v1.join("data/assets.bin"), b"assets-v1");
    let src_v2 = pub_dir.join("src-v2");
    write_file(&src_v2.join("game.exe"), b"binary-v2");
    write_file(&src_v2.join("data/assets.bin"), b"assets-v2");

    let pub_game = build_active_game("armored-core", "Armored Core", &src_v1);
    let mut published_versions = Vec::new();
    let (_, remote_v1) = publish_body_version(
        &pub_client,
        &src_v1,
        &pub_dir.join("pkgs"),
        &pub_dir.join("tmp"),
        &pub_game,
        "ver-1",
        &[],
        &mut published_versions,
    );
    let (_, remote_v2) = publish_body_version(
        &pub_client,
        &src_v2,
        &pub_dir.join("pkgs"),
        &pub_dir.join("tmp"),
        &pub_game,
        "ver-2",
        &[],
        &mut published_versions,
    );

    // Fresh target machine downloads & installs v1.
    let target_dir = TempDir::new("body-installer");
    let app_data = target_dir.join("app-data");
    let games_root = target_dir.join("library/games");
    let packages_root = target_dir.join("packages");
    let temp_root = target_dir.join("tmp");
    let store_cache = target_dir.join("store-cache");
    fs::create_dir_all(&app_data).unwrap();
    fs::create_dir_all(&games_root).unwrap();
    let client = server.client(app_data.clone());

    let remote_dir = BaiduNetdiskClient::remote_body_dir("armored-core").unwrap();
    let remote_files = client
        .list_if_exists(&remote_dir)
        .expect("list")
        .expect("dir exists");
    let (manifest, catalog) = CloudManifestService::read_store_metadata(
        &client,
        &remote_files,
        &remote_dir,
        &temp_root,
        &store_cache,
    );
    let manifest = manifest.expect("manifest");
    let catalog = catalog.expect("catalog");

    let mut store = AppStore::default();
    let target_v1 = GameBodyInstallService::resolve_target(
        &store,
        &games_root,
        &catalog.game_uid,
        &catalog.game_key,
        false,
    )
    .expect("resolve fresh install target");
    let entry_v1 = GameBodyInstallService::package_entry(&manifest, &remote_v1, &catalog.game_key)
        .expect("package_entry v1");

    let tx1 = "00000000-0000-4000-8000-000000000001";
    let dl_path_v1 = GameBodyInstallService::install_package_path(
        &packages_root,
        &target_v1.game_uid,
        tx1,
    )
    .expect("install_package_path");
    let dl_sha_v1 = client
        .download_file(&remote_v1, &dl_path_v1, |_, _| true)
        .expect("download v1 zip");
    let staging = games_root.join(format!(".{}.cloud-installing", target_v1.game_uid));
    BodyPackageService::extract_cloud_package(
        &dl_path_v1,
        &staging,
        &entry_v1.version_id,
        &catalog.executable_relative_path,
        entry_v1.package_sha256.as_deref().unwrap(),
        &dl_sha_v1,
        |_, _| {},
        || false,
    )
    .expect("extract v1 cloud package");

    let mut installed = GameBodyInstallService::installed_game(&target_v1, &catalog);
    GameBodyInstallService::commit_install(
        &games_root,
        &packages_root,
        &target_v1,
        tx1,
        &entry_v1.version_id,
        || {
            store.games.push(installed.clone());
            GameRepository::persist_in(&app_data, &store)
        },
    )
    .expect("commit fresh install");

    assert_eq!(fs::read(target_v1.managed_path.join("game.exe")).unwrap(), b"binary-v1");
    assert_eq!(fs::read(target_v1.managed_path.join("data/assets.bin")).unwrap(), b"assets-v1");
    assert!(!staging.exists(), "staging should be moved into place");

    // Player creates a managed save inside the installed game directory.
    let save_dir = target_v1.managed_path.join("saves");
    write_file(&save_dir.join("slot1.sav"), b"player-save-data");
    let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
    scope.root_type = SaveRootType::ManagedGame;
    scope.confirmed_files = vec!["slot1.sav".to_string()];
    scope.unknown_file_policy = UnknownFilePolicy::Protect;
    let profile = SaveProfile::new(
        installed.game_uid.clone(),
        "exe-hash".to_string(),
        vec![scope],
        100,
        "100".to_string(),
    );
    installed.save_profile_id = Some(profile.profile_id.clone());
    store.games[0] = installed.clone();
    store.save_profiles.push(profile.clone());

    // Now switch/reinstall to v2 while preserving managed saves.
    let target_v2 = GameBodyInstallService::resolve_target(
        &store,
        &games_root,
        &catalog.game_uid,
        &catalog.game_key,
        true,
    )
    .expect("resolve replace target");
    let entry_v2 = GameBodyInstallService::package_entry(&manifest, &remote_v2, &catalog.game_key)
        .expect("package_entry v2");
    let tx2 = "00000000-0000-4000-8000-000000000002";
    let dl_path_v2 = GameBodyInstallService::install_package_path(
        &packages_root,
        &target_v2.game_uid,
        tx2,
    )
    .expect("install_package_path v2");
    let dl_sha_v2 = client
        .download_file(&remote_v2, &dl_path_v2, |_, _| true)
        .expect("download v2 zip");
    BodyPackageService::extract_cloud_package(
        &dl_path_v2,
        &staging,
        &entry_v2.version_id,
        &catalog.executable_relative_path,
        entry_v2.package_sha256.as_deref().unwrap(),
        &dl_sha_v2,
        |_, _| {},
        || false,
    )
    .expect("extract v2 cloud package");
    GameBodyInstallService::preserve_managed_saves(&target_v2, &store.save_profiles, &staging, || false)
        .expect("preserve managed saves");
    GameBodyInstallService::commit_install(
        &games_root,
        &packages_root,
        &target_v2,
        tx2,
        &entry_v2.version_id,
        || GameRepository::persist_in(&app_data, &store),
    )
    .expect("commit v2 reinstall");

    assert_eq!(fs::read(target_v2.managed_path.join("game.exe")).unwrap(), b"binary-v2");
    assert_eq!(
        fs::read(target_v2.managed_path.join("saves/slot1.sav")).unwrap(),
        b"player-save-data",
        "reinstalling game body from cloud must preserve managed saves"
    );

    // Simulate persist failure during another install -> must roll back to v2 + saves intact!
    let tx3 = "00000000-0000-4000-8000-000000000003";
    let dl_path_v3 = GameBodyInstallService::install_package_path(
        &packages_root,
        &target_v2.game_uid,
        tx3,
    )
    .unwrap();
    let dl_sha_v3 = client
        .download_file(&remote_v1, &dl_path_v3, |_, _| true)
        .unwrap();
    BodyPackageService::extract_cloud_package(
        &dl_path_v3,
        &staging,
        &entry_v1.version_id,
        &catalog.executable_relative_path,
        entry_v1.package_sha256.as_deref().unwrap(),
        &dl_sha_v3,
        |_, _| {},
        || false,
    )
    .unwrap();
    let err = GameBodyInstallService::commit_install(
        &games_root,
        &packages_root,
        &target_v2,
        tx3,
        &entry_v1.version_id,
        || Err("simulated persist failure".to_string()),
    )
    .expect_err("persist failure should trigger rollback");
    assert!(err.contains("simulated persist failure"));
    assert_eq!(
        fs::read(target_v2.managed_path.join("game.exe")).unwrap(),
        b"binary-v2",
        "rollback must restore previous v2 body"
    );
    assert_eq!(
        fs::read(target_v2.managed_path.join("saves/slot1.sav")).unwrap(),
        b"player-save-data"
    );
    assert_eq!(
        GameBodyInstallService::recover_pending_installs(&games_root, &packages_root, &store)
            .expect("recover_pending_installs"),
        0
    );
}

#[test]
fn body_update_validate_staging_swap_and_rollback_end_to_end() {
    let dir = TempDir::new("body-update-swap");
    let games_root = dir.join("library/games");
    let uid = "uid-update-game";
    let managed_path = games_root.join(uid);
    let source_v2 = dir.join("incoming-v2");

    write_file(&managed_path.join("game.exe"), b"old-exe-v1");
    write_file(&managed_path.join("pak.bin"), b"old-pak-v1");
    write_file(&source_v2.join("game.exe"), b"new-exe-v2");
    write_file(&source_v2.join("pak.bin"), b"new-pak-v2");
    write_file(&source_v2.join("dlc/extra.bin"), b"dlc-payload");

    let mut game = build_active_game("update-game", "Update Game", &managed_path);
    game.game_uid = uid.to_string();

    let plan = GameBodyUpdateService::validate_source_with(&source_v2, &game, |_, _| {}, || false)
        .expect("validate_source_with");
    assert_eq!(plan.file_count, 3);

    let staging =
        GameBodyUpdateService::copy_to_staging(&plan, &games_root, uid, |_, _| {}, || false)
            .expect("copy_to_staging");
    let archive_path = games_root.join(".versions").join(uid).join("v1-archive");
    let swap = GameBodyUpdateService::swap(&managed_path, &staging, &archive_path).expect("swap");

    assert_eq!(fs::read(managed_path.join("game.exe")).unwrap(), b"new-exe-v2");
    assert_eq!(fs::read(managed_path.join("dlc/extra.bin")).unwrap(), b"dlc-payload");
    assert_eq!(fs::read(archive_path.join("game.exe")).unwrap(), b"old-exe-v1");

    // Rollback must atomically restore v1 into managed_path and clean up failed v2 staging.
    GameBodyUpdateService::rollback(&managed_path, &swap).expect("rollback");
    assert_eq!(fs::read(managed_path.join("game.exe")).unwrap(), b"old-exe-v1");
    assert_eq!(fs::read(managed_path.join("pak.bin")).unwrap(), b"old-pak-v1");
    assert!(!managed_path.join("dlc/extra.bin").exists());
    assert!(!swap.failed_path.exists());
    assert!(!swap.archive_path.exists());
}

#[test]
fn cloud_account_profile_write_and_read_round_trip() {
    let server = MockBaiduServer::start();
    let dir = TempDir::new("cloud-account-profile");
    let client = server.client(dir.join("app-data"));
    let temp_root = dir.join("tmp");

    let managed = dir.join("library/games/uid-acc");
    let save_dir = managed.join("saves");
    fs::create_dir_all(&save_dir).unwrap();
    let mut game = build_active_game("cyberpunk", "Cyberpunk", &managed);
    let mut scope = SaveScope::new_manual(save_dir.to_string_lossy().into_owned());
    scope.root_type = SaveRootType::ManagedGame;
    scope.confirmed_files = vec!["sav.dat".to_string()];
    let profile = SaveProfile::new(
        game.game_uid.clone(),
        "exe-hash".to_string(),
        vec![scope],
        100,
        "100".to_string(),
    );
    game.save_profile_id = Some(profile.profile_id.clone());

    let mut store = AppStore::default();
    store.games.push(game.clone());
    store.save_profiles.push(profile.clone());

    let account_profile = CloudAccountService::build(&store, true);
    CloudAccountService::write(&client, &account_profile, &temp_root)
        .expect("write cloud account profile");

    let remote_files = client
        .list_if_exists(CloudAccountService::remote_directory())
        .expect("list account dir")
        .expect("account dir exists");
    let loaded = CloudAccountService::read(&client, &remote_files, &temp_root)
        .expect("read cloud account profile")
        .expect("account profile exists");

    assert_eq!(loaded.games.len(), 1);
    assert_eq!(loaded.games[0].game_key, "cyberpunk");
    assert_eq!(loaded.save_profiles.len(), 1);
    assert!(loaded.settings.auto_upload_body);
}
