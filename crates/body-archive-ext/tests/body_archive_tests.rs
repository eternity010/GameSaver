use gamesaver_body_archive_ext::BodyArchiveService;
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
use std::sync::Arc;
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
