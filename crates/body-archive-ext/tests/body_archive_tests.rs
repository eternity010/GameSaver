use gamesaver_body_archive_ext::{
    BodyArchiveError, BodyArchiveService, BodyTransferDirection, BodyTransferPhase,
    BodyTransferProgress, BodyTransferRecord, BodyTransferStatus, StagingStore,
};
use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PlatformSource,
    RuleSource, SaveRuleDocument, ScopeRule, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{InMemoryRegistryBackend, RegisterGameRequest, Vault};
use gamesaver_sync_engine::{
    init_or_open_remote_repo, FaultInjectableMemoryStorage, KdfParams, RemoteStorage,
    VaultBodyExclusionProvider,
};
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[tokio::test]
async fn body_archive_excludes_protected_saves_encrypts_remote_zip_and_installs_cleanly() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/PortableRPG");
    fs::create_dir_all(game_dir.join("data")).unwrap();
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("PortableRPG.exe"), b"MZ-game-binary").unwrap();
    fs::write(game_dir.join("data/world.pak"), b"world-assets-12345").unwrap();
    fs::write(game_dir.join("saves/slot1.sav"), b"private-user-progress").unwrap();
    fs::write(game_dir.join("debug.log"), b"noise-log").unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "portable-rpg".into(),
            display_name: "Portable RPG".into(),
            install_root: game_dir.clone(),
            executable_rel: "PortableRPG.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "portable-rpg",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "portable-rpg".into(),
                source: RuleSource::UserManual,
                confidence: 100,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "local-saves".into(),
                    root: "<gameRoot>/saves".into(),
                    policy: FileScopePolicy::WholeSubtree,
                    include: vec![],
                    exclude: vec![],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: vec![],
            },
        )
        .unwrap();

    let storage: Arc<dyn RemoteStorage> = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(
        storage.as_ref(),
        Some("body-e2e-pass"),
        KdfParams::fast_for_test(),
    )
    .await
    .unwrap();

    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );

    let manifest = service
        .package_and_upload("portable-rpg", "Portable RPG", &game_dir, "PortableRPG.exe")
        .await
        .unwrap();
    assert_eq!(manifest.file_count, 2); // 仅含 PortableRPG.exe + data/world.pak，排除 saves/ 与 .log

    // 确认远端 ZIP 以 GSEC 加密落盘
    let remote_zip = storage
        .read(&format!(
            "gamesaver-v2/bodies/portable-rpg/{}.zip",
            manifest.version_id
        ))
        .await
        .unwrap();
    assert_eq!(&remote_zip[0..4], b"GSEC");

    let versions = service.list_remote_versions("portable-rpg").await.unwrap();
    assert_eq!(versions.len(), 1);

    // 在新目录一键还原安装
    let install_target = tmp.path().join("NewMachine/PortableRPG");
    let report = service
        .install_remote_body("portable-rpg", &manifest.version_id, &install_target)
        .await
        .unwrap();
    assert_eq!(report.extracted_files, 2);
    assert_eq!(
        fs::read(install_target.join("PortableRPG.exe")).unwrap(),
        b"MZ-game-binary"
    );
    assert_eq!(
        fs::read(install_target.join("data/world.pak")).unwrap(),
        b"world-assets-12345"
    );
    assert!(!install_target.join("saves/slot1.sav").exists());
    assert!(!install_target.join("debug.log").exists());
}

#[tokio::test]
async fn list_all_remote_bodies_groups_multiple_games_and_delete_version_cleans_artifacts() {
    let tmp = TempDir::new().unwrap();
    let game_a = tmp.path().join("Games/Alpha");
    let game_b = tmp.path().join("Games/Beta");
    fs::create_dir_all(&game_a).unwrap();
    fs::create_dir_all(&game_b).unwrap();
    fs::write(game_a.join("Alpha.exe"), b"MZ-alpha").unwrap();
    fs::write(game_b.join("Beta.exe"), b"MZ-beta").unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );

    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();

    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );

    // 远端尚未上传任何本体时，商店列表应返回空列表而非报错
    assert!(service.list_all_remote_bodies().await.unwrap().is_empty());

    let m_a = service
        .package_and_upload("alpha-game", "Alpha Game", &game_a, "Alpha.exe")
        .await
        .unwrap();
    let m_b = service
        .package_and_upload("beta-game", "Beta Game", &game_b, "Beta.exe")
        .await
        .unwrap();

    let groups = service.list_all_remote_bodies().await.unwrap();
    assert_eq!(groups.len(), 2);
    assert!(groups.iter().any(|g| g.game_id == "alpha-game" && g.versions.len() == 1));
    assert!(groups.iter().any(|g| g.game_id == "beta-game" && g.versions.len() == 1));

    // 删除 Alpha 的云端版本后，对应 manifest 与 zip 均被清理，仅剩 Beta
    service
        .delete_remote_version("alpha-game", &m_a.version_id)
        .await
        .unwrap();
    let remaining = service.list_all_remote_bodies().await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].game_id, "beta-game");
    assert_eq!(remaining[0].latest_version_id, m_b.version_id);
}

#[tokio::test]
async fn package_and_install_with_progress_emits_monotonic_stage_updates() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/ProgressGame");
    fs::create_dir_all(game_dir.join("assets")).unwrap();
    fs::write(game_dir.join("ProgressGame.exe"), vec![b'M'; 4096]).unwrap();
    fs::write(game_dir.join("assets/pack.bin"), vec![b'A'; 16384]).unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );

    let upload_events: Arc<Mutex<Vec<BodyTransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let upload_sink = upload_events.clone();
    let manifest = service
        .package_and_upload_with_progress(
            "progress-game",
            "Progress Game",
            &game_dir,
            "ProgressGame.exe",
            Some(Arc::new(move |p| {
                upload_sink.lock().unwrap().push(p);
            })),
        )
        .await
        .unwrap();

    let ups = upload_events.lock().unwrap().clone();
    assert!(ups.iter().any(|p| p.phase == "scanning"));
    assert!(ups.iter().any(|p| p.phase == "packaging" && p.done_files > 0));
    assert!(ups.iter().any(|p| p.phase == "hashing"));
    assert!(ups.iter().any(|p| p.phase == "uploading" && p.total_bytes > 0));
    assert!(ups.iter().any(|p| p.phase == "finalizing"));
    assert!(ups.windows(2).all(|w| w[1].percent >= w[0].percent));

    let install_events: Arc<Mutex<Vec<BodyTransferProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let install_sink = install_events.clone();
    let target = tmp.path().join("Installed/ProgressGame");
    let report = service
        .install_remote_body_with_progress(
            "progress-game",
            &manifest.version_id,
            &target,
            Some(Arc::new(move |p| {
                install_sink.lock().unwrap().push(p);
            })),
        )
        .await
        .unwrap();
    assert_eq!(report.extracted_files, 2);

    let downs = install_events.lock().unwrap().clone();
    assert!(downs.iter().any(|p| p.phase == "downloading" && p.total_bytes > 0));
    assert!(downs.iter().any(|p| p.phase == "verifying"));
    assert!(downs.iter().any(|p| p.phase == "extracting" && p.done_files == 2));
    assert!(downs.windows(2).all(|w| w[1].percent >= w[0].percent));
}

#[tokio::test]
async fn staged_upload_failure_preserves_archive_retry_skips_repackaging_and_auto_cleans() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/ResumeUpload");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), vec![b'X'; 8192]).unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    let fault_storage = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = fault_storage.clone();
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );

    let store = StagingStore::new(tmp.path().join("staging-index"));
    let staging_disk = tmp.path().join("game-disk-staging");
    let mut rec = BodyTransferRecord {
        transfer_id: "tx-resume-up".into(),
        game_id: "resume-game".into(),
        game_name: "Resume Game".into(),
        remote_id: "baidu".into(),
        direction: BodyTransferDirection::Upload,
        status: BodyTransferStatus::Queued,
        phase: BodyTransferPhase::Queued,
        stage: "queued".into(),
        percent: 0,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: Some(game_dir.clone()),
        executable_rel: Some("Game.exe".into()),
        target_dir: None,
        version_id: Some("ver-fixed-1".into()),
        version_label: None,
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: vec![],
        uploaded_volumes: vec![],
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: 100,
        updated_at: 100,
    };

    // 首次上传在写入远端 ZIP 时注入失败：本地暂存归档必须保持完整可续传
    fault_storage.fail_once_on_write(fault_storage.write_count() + 1);
    let err = service
        .run_staged_upload(
            &store,
            &mut rec,
            Some(&staging_disk),
            Arc::new(AtomicBool::new(false)),
            None,
        )
        .await
        .unwrap_err();
    assert!(!matches!(err, BodyArchiveError::Cancelled));
    assert_eq!(rec.status, BodyTransferStatus::Failed);
    assert!(rec.archive_ready);
    assert!(rec.staging_bytes > 0);
    let staged_zip = rec.archive_path.clone().unwrap();
    assert!(staged_zip.is_file());

    // 模拟崩溃恢复与重试：第二轮重试必须直接跳过打包阶段，并完成后自动清理本地暂存归档
    let retry_phases: Arc<Mutex<Vec<BodyTransferPhase>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = retry_phases.clone();
    let manifest = service
        .run_staged_upload(
            &store,
            &mut rec,
            Some(&staging_disk),
            Arc::new(AtomicBool::new(false)),
            Some(Arc::new(move |r| {
                sink.lock().unwrap().push(r.phase);
            })),
        )
        .await
        .unwrap();
    assert_eq!(manifest.version_id, "ver-fixed-1");
    let phases = retry_phases.lock().unwrap().clone();
    assert!(!phases.contains(&BodyTransferPhase::Packaging));
    assert!(phases.contains(&BodyTransferPhase::Uploading));
    assert!(phases.contains(&BodyTransferPhase::Cleaning));
    assert!(!staged_zip.exists());
    assert_eq!(rec.staging_bytes, 0);
}

#[tokio::test]
async fn staged_install_recovers_interrupted_skips_download_and_swaps_atomically() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/AtomicInstall");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Hero.exe"), b"NEW-HERO-BINARY").unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );
    let manifest = service
        .package_and_upload("atomic-game", "Atomic Game", &game_dir, "Hero.exe")
        .await
        .unwrap();

    // 目标目录已有旧版文件，提前取消安装时绝不可破坏原有目录
    let target_dir = tmp.path().join("Managed/atomic-game");
    fs::create_dir_all(&target_dir).unwrap();
    fs::write(target_dir.join("old_marker.txt"), b"KEEP-ME-SAFE").unwrap();

    let store = StagingStore::new(tmp.path().join("staging-index"));
    let mut rec = BodyTransferRecord {
        transfer_id: "tx-install-1".into(),
        game_id: "atomic-game".into(),
        game_name: "Atomic Game".into(),
        remote_id: "baidu".into(),
        direction: BodyTransferDirection::Install,
        status: BodyTransferStatus::Running,
        phase: BodyTransferPhase::Downloading,
        stage: "running".into(),
        percent: 20,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: None,
        executable_rel: Some("Hero.exe".into()),
        target_dir: Some(target_dir.clone()),
        version_id: Some(manifest.version_id.clone()),
        version_label: None,
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: vec![],
        uploaded_volumes: vec![],
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: 200,
        updated_at: 200,
    };
    store.save_record(&rec).unwrap();

    // 1. 模拟进程重启恢复：Running 任务自动变为 Interrupted
    let recovered = store.recover_interrupted_on_startup();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].status, BodyTransferStatus::Interrupted);

    // 2. 携带已置位取消令牌执行：应立即取消且绝不破坏原有 target_dir
    let err = service
        .run_staged_install(
            &store,
            &mut rec,
            None,
            Arc::new(AtomicBool::new(true)),
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, BodyArchiveError::Cancelled));
    assert_eq!(rec.status, BodyTransferStatus::Cancelled);
    assert_eq!(
        fs::read(target_dir.join("old_marker.txt")).unwrap(),
        b"KEEP-ME-SAFE"
    );

    // 3. 模拟本地已有校验完成的暂存压缩包后重试安装：必须跳过下载、原子切换目录并清理暂存
    let zip_wire = storage
        .read(&format!(
            "gamesaver-v2/bodies/atomic-game/{}.zip",
            manifest.version_id
        ))
        .await
        .unwrap();
    let payload_dir = store.payload_dir_for(&rec.transfer_id, None);
    fs::create_dir_all(&payload_dir).unwrap();
    let arch_path = payload_dir.join("archive.zip");
    fs::write(&arch_path, &zip_wire).unwrap();
    rec.payload_dir = Some(payload_dir);
    rec.archive_path = Some(arch_path.clone());
    rec.archive_ready = true;
    store.save_record(&rec).unwrap();

    let phases: Arc<Mutex<Vec<BodyTransferPhase>>> = Arc::new(Mutex::new(Vec::new()));
    let p_sink = phases.clone();
    let (_, rep) = service
        .run_staged_install(
            &store,
            &mut rec,
            None,
            Arc::new(AtomicBool::new(false)),
            Some(Arc::new(move |r| {
                p_sink.lock().unwrap().push(r.phase);
            })),
        )
        .await
        .unwrap();
    assert_eq!(rep.extracted_files, 1);
    assert_eq!(fs::read(target_dir.join("Hero.exe")).unwrap(), b"NEW-HERO-BINARY");
    assert!(!target_dir.join("old_marker.txt").exists());
    assert!(!arch_path.exists());
    assert_eq!(rec.staging_bytes, 0);

    // 清理测试：discard_record 彻底删除暂存记录
    let _ = store.discard_record(&rec.transfer_id).unwrap();
    assert!(store.load_all().is_empty());
}

#[tokio::test]
async fn multi_volume_upload_failure_resumes_remaining_volumes_and_installs_cleanly() {
    use gamesaver_body_archive_ext::archive::should_store_without_deflate;

    assert!(should_store_without_deflate("Data/movie.mp4"));
    assert!(should_store_without_deflate("Data/sharedassets0.resource"));
    assert!(!should_store_without_deflate("Game.exe"));
    assert!(!should_store_without_deflate("Data/config.json"));

    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/HugeUnityGame");
    fs::create_dir_all(game_dir.join("Data")).unwrap();
    // 伪随机不可压缩载荷，确保归档体积 > 12 KiB 从而触发 4 KiB 分卷切分
    let mut payload = vec![0u8; 14_000];
    let mut state: u32 = 0x1234_5678;
    for b in &mut payload {
        state = state.wrapping_mul(1664525).wrapping_add(1013904223);
        *b = (state >> 24) as u8;
    }
    fs::write(game_dir.join("HugeGame.exe"), b"MZ-huge-unity-bin").unwrap();
    fs::write(game_dir.join("Data/cutscene.mp4"), &payload).unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    let fault_storage = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = fault_storage.clone();
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    )
    .with_volume_max_bytes(4096);

    let store = StagingStore::new(tmp.path().join("staging-index"));
    let mut rec = BodyTransferRecord {
        transfer_id: "tx-multivol-1".into(),
        game_id: "huge-unity".into(),
        game_name: "Huge Unity".into(),
        remote_id: "baidu".into(),
        direction: BodyTransferDirection::Upload,
        status: BodyTransferStatus::Queued,
        phase: BodyTransferPhase::Queued,
        stage: "queued".into(),
        percent: 0,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: Some(game_dir.clone()),
        executable_rel: Some("HugeGame.exe".into()),
        target_dir: None,
        version_id: Some("ver-mv-1".into()),
        version_label: None,
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: vec![],
        uploaded_volumes: vec![],
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: 300,
        updated_at: 300,
    };

    // 第 1 卷成功，第 2 卷注入断网失败
    let writes_before = fault_storage.write_count();
    fault_storage.fail_once_on_write(writes_before + 2);
    let _ = service
        .run_staged_upload(&store, &mut rec, None, Arc::new(AtomicBool::new(false)), None)
        .await
        .unwrap_err();
    assert_eq!(rec.status, BodyTransferStatus::Failed);
    assert!(rec.archive_ready);
    assert_eq!(rec.uploaded_volumes.len(), 1, "第 0 卷已成功落盘，重试时应直接跳过");

    // 续传重试：必须跳过打包、跳过第 0 卷，仅上传剩余分卷 + manifest
    let writes_before_retry = fault_storage.write_count();
    let stages: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let stage_sink = stages.clone();
    let manifest = service
        .run_staged_upload(
            &store,
            &mut rec,
            None,
            Arc::new(AtomicBool::new(false)),
            Some(Arc::new(move |r| {
                stage_sink.lock().unwrap().push(r.stage.clone());
            })),
        )
        .await
        .unwrap();
    assert!(
        stages
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("分卷") && s.contains("上传")),
        "分卷上传文案应清晰标注分卷号与本阶段上传进度"
    );
    assert!(manifest.volumes.len() >= 3, "大归档应自动拆分为多个分卷");
    let retry_writes = fault_storage.write_count() - writes_before_retry;
    assert_eq!(
        retry_writes,
        (manifest.volumes.len() - 1) + 2,
        "重试仅应写入剩余分卷 + manifest + _store_index.json，不重复上传第 0 卷"
    );
    assert_eq!(rec.staging_bytes, 0);

    // 验证多卷下载拼装 + 整包校验 + 解压还原字节级一致
    let install_target = tmp.path().join("Installed/HugeUnity");
    let rep = service
        .install_remote_body("huge-unity", &manifest.version_id, &install_target)
        .await
        .unwrap();
    assert_eq!(rep.extracted_files, 2);
    assert_eq!(fs::read(install_target.join("Data/cutscene.mp4")).unwrap(), payload);

    // 验证删除远端版本会连带清理全部分卷文件
    service
        .delete_remote_version("huge-unity", &manifest.version_id)
        .await
        .unwrap();
    let leftovers: Vec<String> = fault_storage
        .all_paths()
        .into_iter()
        .filter(|p| p.contains("huge-unity"))
        .collect();
    assert!(leftovers.is_empty(), "删除版本后不应残留分卷：{leftovers:?}");
}

#[tokio::test]
async fn encrypted_body_upload_resume_reuses_wire_and_invalidates_stale_nonce_resume() {
    use gamesaver_sync_engine::MultipartResumeState;

    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("Games/EncGame");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("Enc.exe"), b"MZ-ENC-PAYLOAD-1234567890").unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    let fault_storage = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = fault_storage.clone();
    let repo = init_or_open_remote_repo(
        storage.as_ref(),
        Some("e2e-body-pass"),
        KdfParams::fast_for_test(),
    )
    .await
    .unwrap();
    assert!(repo.codec.is_encrypted());

    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );
    let store = StagingStore::new(tmp.path().join("staging-enc"));
    let mut rec = BodyTransferRecord {
        transfer_id: "tx-enc-resume-1".into(),
        game_id: "enc-game".into(),
        game_name: "Enc Game".into(),
        remote_id: "baidu".into(),
        direction: BodyTransferDirection::Upload,
        status: BodyTransferStatus::Queued,
        phase: BodyTransferPhase::Queued,
        stage: "queued".into(),
        percent: 0,
        done_bytes: 0,
        total_bytes: 0,
        speed_bytes_per_sec: 0,
        done_files: 0,
        total_files: 0,
        source_dir: Some(game_dir.clone()),
        executable_rel: Some("Enc.exe".into()),
        target_dir: None,
        version_id: None,
        version_label: None,
        payload_dir: None,
        archive_path: None,
        archive_ready: false,
        archive_bytes: 0,
        total_raw_bytes: 0,
        archive_blake3: None,
        excluded_patterns: vec![],
        uploaded_volumes: vec![],
        multipart_resume: None,
        staging_bytes: 0,
        error_message: None,
        created_at: 400,
        updated_at: 400,
    };

    // 首次上传失败：应把加密 wire 文件留在暂存区供断点续传复用
    let writes_before = fault_storage.write_count();
    fault_storage.fail_once_on_write(writes_before + 1);
    let _ = service
        .run_staged_upload(&store, &mut rec, None, Arc::new(AtomicBool::new(false)), None)
        .await
        .unwrap_err();
    let wire_path = rec.payload_dir.as_ref().unwrap().join("upload.wire");
    assert!(wire_path.is_file(), "失败中断后加密 wire 文件应保留在暂存区");
    let first_wire_bytes = fs::read(&wire_path).unwrap();

    // 模拟上次中断留下分片断点：若 wire 文件缺失（需重新随机 Nonce 加密），必须清空旧 multipart_resume；
    // 若 wire 文件仍在，则复用完全一致的密文上传并可被对端正确解密安装。
    rec.multipart_resume = Some(MultipartResumeState {
        upload_id: "stale-uid".into(),
        uploaded_parts: vec![0],
        total_parts: 2,
    });
    fs::remove_file(&wire_path).unwrap();
    let manifest = service
        .run_staged_upload(&store, &mut rec, None, Arc::new(AtomicBool::new(false)), None)
        .await
        .unwrap();
    assert!(
        rec.multipart_resume.is_none(),
        "缺失旧 wire 重加密时必须清空旧 multipart_resume 防止不同 Nonce 分片错拼"
    );
    assert!(!first_wire_bytes.is_empty());

    let install_dir = tmp.path().join("Installed/EncGame");
    service
        .install_remote_body("enc-game", &manifest.version_id, &install_dir)
        .await
        .unwrap();
    assert_eq!(
        fs::read(install_dir.join("Enc.exe")).unwrap(),
        b"MZ-ENC-PAYLOAD-1234567890"
    );
}

#[tokio::test]
async fn store_index_serves_o1_reads_updates_on_upload_delete_and_rebuilds_on_force() {
    let tmp = TempDir::new().unwrap();
    let resolver = Arc::new(DefaultPathResolver::new(MachinePathContext::default()));
    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver,
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );

    let fault_storage = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = fault_storage.clone();
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let service = BodyArchiveService::new(
        storage.clone(),
        repo.codec,
        Arc::new(VaultBodyExclusionProvider::new(vault)),
    );

    let mut version_ids = Vec::new();
    for idx in 1..=3 {
        let dir = tmp.path().join(format!("Games/Game{idx}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("Game.exe"), format!("MZ-game-{idx}").as_bytes()).unwrap();
        let m = service
            .package_and_upload(
                &format!("game-{idx}"),
                &format!("Game {idx}"),
                &dir,
                "Game.exe",
            )
            .await
            .unwrap();
        version_ids.push(m.version_id);
    }

    assert!(
        fault_storage
            .all_paths()
            .iter()
            .any(|p| p == "gamesaver-v2/bodies/_store_index.json"),
        "上传本体后应自动维护云端聚合索引 _store_index.json"
    );

    // 1. 常规读取走 O(1) 聚合索引：0 次 list，仅 1 次 read
    let lists_before = fault_storage.list_count();
    let reads_before = fault_storage.full_read_count();
    let groups = service.list_all_remote_bodies_fast(false).await.unwrap();
    assert_eq!(groups.len(), 3);
    assert_eq!(fault_storage.list_count(), lists_before);
    assert_eq!(fault_storage.full_read_count(), reads_before + 1);

    // 2. 删除索引文件模拟旧版远端：自动并发回退扫描并回写索引
    storage
        .delete("gamesaver-v2/bodies/_store_index.json")
        .await
        .unwrap();
    let rebuilt = service.list_all_remote_bodies_fast(false).await.unwrap();
    assert_eq!(rebuilt.len(), 3);
    assert!(
        fault_storage
            .all_paths()
            .iter()
            .any(|p| p == "gamesaver-v2/bodies/_store_index.json")
    );

    // 3. 删除单个游戏版本后聚合索引同步更新，再次读取仍为 O(1)
    service
        .delete_remote_version("game-2", &version_ids[1])
        .await
        .unwrap();
    let lists_after_del = fault_storage.list_count();
    let reads_after_del = fault_storage.full_read_count();
    let after_del = service.list_all_remote_bodies_fast(false).await.unwrap();
    assert_eq!(after_del.len(), 2);
    assert!(!after_del.iter().any(|g| g.game_id == "game-2"));
    assert_eq!(fault_storage.list_count(), lists_after_del);
    assert_eq!(fault_storage.full_read_count(), reads_after_del + 1);

    // 4. force_rebuild = true 强制穿透索引重扫并保持结果一致
    let lists_before_force = fault_storage.list_count();
    let forced = service.list_all_remote_bodies_fast(true).await.unwrap();
    assert_eq!(forced.len(), 2);
    assert!(fault_storage.list_count() > lists_before_force);
}
