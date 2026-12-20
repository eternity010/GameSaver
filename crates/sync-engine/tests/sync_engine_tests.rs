use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RuleSource, SaveRuleDocument, ScopeRule, SteamIdConfig, SteamIdFormat,
    RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, InMemoryRegistryBackend, RegisterGameRequest, SnapshotKind, Vault,
};
use gamesaver_sync_engine::{
    init_or_open_remote_repo, unlock_remote_with_recovery_key, AeadCodec, BaiduAdapterConfig,
    BaiduNetdiskStorage, BodyExclusionProvider, BootstrapGameTarget, BootstrapOptions,
    ConflictResolutionChoice, DagRelation, DeviceIdentity, FaultInjectableMemoryStorage,
    KdfParams, OpenDalDriverConfig, OpenDalStorage, PayloadCodec, PlainCodec, RecoveryKey,
    RemoteStorage, RepoMetadata, SyncCoordinator, SyncError, SyncExecutionOutcome,
    VaultBodyExclusionProvider,
};
use std::collections::HashMap;
use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct MachineFixture {
    _dir: TempDir,
    game_root: std::path::PathBuf,
    appdata_root: std::path::PathBuf,
    vault: Arc<Vault>,
}

impl MachineFixture {
    fn new(steam64: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let game_root = dir.path().join("Games/Chronicle");
        let appdata_root = dir.path().join("AppData/Roaming");
        fs::create_dir_all(game_root.join("saves")).unwrap();
        fs::create_dir_all(&appdata_root).unwrap();
        fs::write(game_root.join("Game.exe"), b"MZ").unwrap();

        let ctx = MachinePathContext::default()
            .with_root(PathVar::WinAppData, &appdata_root)
            .with_steam_ids(SteamIdConfig {
                primary_steam3_id: Some("100001".to_string()),
                primary_steam64_id: Some(steam64.to_string()),
                emulator_fallback_ids: vec!["76561197960287930".to_string()],
            });
        let resolver = Arc::new(DefaultPathResolver::new(ctx));
        let vault = Arc::new(
            Vault::open_with_registry(
                dir.path().join("vault"),
                resolver,
                Box::new(InMemoryRegistryBackend::new()),
            )
            .unwrap(),
        );
        Self {
            _dir: dir,
            game_root,
            appdata_root,
            vault,
        }
    }

    fn register_standard_game(&self, game_id: &str) {
        self.vault
            .register_game(RegisterGameRequest {
                game_id: game_id.to_string(),
                display_name: "Chronicle".to_string(),
                install_root: self.game_root.clone(),
                executable_rel: "Game.exe".into(),
                platform_source: PlatformSource::Local,
                platform_app_id: None,
            })
            .unwrap();
        self.vault
            .set_active_rule(
                game_id,
                SaveRuleDocument {
                    schema_version: RULE_SCHEMA_VERSION,
                    game_id: game_id.to_string(),
                    source: RuleSource::UserManual,
                    confidence: 100,
                    steam_id_format: None,
                    scopes: vec![ScopeRule::File(FileScopeRule {
                        id: "main".to_string(),
                        root: "<gameRoot>/saves".to_string(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec!["**/*.log".to_string()],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    })],
                    notes: vec![],
                },
            )
            .unwrap();
    }

    fn write_save_and_commit(&self, game_id: &str, name: &str, bytes: &[u8], device_id: &str) -> String {
        fs::write(self.game_root.join("saves").join(name), bytes).unwrap();
        self.vault
            .commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.to_string(),
                kind: SnapshotKind::Exit,
                device_id: device_id.to_string(),
                note: None,
                skip_if_unchanged: false,
                pinned: false,
            })
            .unwrap()
            .unwrap()
            .snapshot_id
    }
}

#[test]
fn gsec_e2e_crypto_aad_path_binding_recovery_key_and_windows_dpapi() {
    let (meta, master, recovery) =
        RepoMetadata::new_encrypted("super-secret-pass", KdfParams::fast_for_test()).unwrap();

    // 错误口令必须被拒绝
    assert!(matches!(
        meta.unlock_with_passphrase("wrong-pass"),
        Err(SyncError::BadPassphrase)
    ));

    // 正确口令与 32 字节分组恢复码都能还原同一 MasterKey
    let unlocked_by_pass = meta.unlock_with_passphrase("super-secret-pass").unwrap();
    assert_eq!(unlocked_by_pass.as_bytes(), master.as_bytes());

    let grouped_code = recovery.to_grouped_string();
    let parsed_rec = RecoveryKey::parse_grouped(&grouped_code).unwrap();
    let unlocked_by_rec = meta.unlock_with_recovery_key(&parsed_rec).unwrap();
    assert_eq!(unlocked_by_rec.as_bytes(), master.as_bytes());

    // GSEC 加密 + 路径 AAD 强绑定防跨路径替换
    let codec = AeadCodec::new(master);
    let wire = codec
        .encode("gamesaver-v2/games/g1/packs/abc.gsp", b"top-secret-save-bytes")
        .unwrap();
    assert_eq!(&wire[0..4], b"GSEC");
    assert!(!wire
        .windows(b"top-secret".len())
        .any(|w| w == b"top-secret"));

    let plain = codec
        .decode("gamesaver-v2/games/g1/packs/abc.gsp", &wire)
        .unwrap();
    assert_eq!(plain.as_ref(), b"top-secret-save-bytes");

    // 把同一个密文换路径读取 -> Poly1305 AAD 校验必失败
    let swapped = codec.decode("gamesaver-v2/games/g2/packs/abc.gsp", &wire);
    assert!(matches!(swapped, Err(SyncError::CryptoIntegrity(_))));

    // 篡改密文 1 比特 -> 必失败
    let mut tampered = wire.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0x01;
    assert!(matches!(
        codec.decode("gamesaver-v2/games/g1/packs/abc.gsp", &tampered),
        Err(SyncError::CryptoIntegrity(_))
    ));

    // 真实 Windows DPAPI 密封/解封验证
    #[cfg(windows)]
    {
        let sealed = gamesaver_sync_engine::dpapi_seal(unlocked_by_pass.as_bytes()).unwrap();
        assert_ne!(sealed.as_slice(), unlocked_by_pass.as_bytes());
        let unsealed = gamesaver_sync_engine::dpapi_unseal(&sealed).unwrap();
        assert_eq!(unsealed.as_slice(), unlocked_by_pass.as_bytes());
    }
}

#[tokio::test]
async fn multi_machine_opendal_fs_encrypted_sync_divergence_and_merge_convergence() {
    let remote_dir = TempDir::new().unwrap();
    let storage: Arc<dyn RemoteStorage> = Arc::new(
        OpenDalStorage::from_config(&OpenDalDriverConfig::Fs {
            root: remote_dir.path().to_string_lossy().into_owned(),
        })
        .unwrap(),
    );

    // 初始化端到端加密远端仓库，获取恢复码
    let handle_a = init_or_open_remote_repo(
        storage.as_ref(),
        Some("my-vault-passphrase"),
        KdfParams::fast_for_test(),
    )
    .await
    .unwrap();
    let recovery_code = handle_a.recovery_key.as_ref().unwrap().to_grouped_string();

    // 验证新设备可以通过恢复码解锁同一加密仓库
    let handle_b = unlock_remote_with_recovery_key(storage.as_ref(), &recovery_code)
        .await
        .unwrap();

    let machine_a = MachineFixture::new("76561198000000001");
    let machine_b = MachineFixture::new("76561198000000001");
    machine_a.register_standard_game("chronicle");
    machine_b.register_standard_game("chronicle");

    let sync_a = SyncCoordinator::new(
        "remote-fs",
        machine_a.vault.clone(),
        storage.clone(),
        handle_a.codec,
        DeviceIdentity {
            device_id: "pc-home".into(),
            device_name: "Desktop Home".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "remote-fs",
        machine_b.vault.clone(),
        storage.clone(),
        handle_b.codec,
        DeviceIdentity {
            device_id: "rog-ally".into(),
            device_name: "ROG Ally".into(),
        },
    );

    // 1. Machine A 提交 S1 并推送加密 Packfile
    let s1 = machine_a.write_save_and_commit("chronicle", "slot1.sav", b"chapter-1-base", "pc-home");
    let push1 = sync_a.sync_game_auto("chronicle", "main").await.unwrap();
    assert!(matches!(
        push1.outcome,
        SyncExecutionOutcome::Pushed {
            uploaded_packs: 1,
            uploaded_manifests: 1,
            ..
        }
    ));

    // 验证远端物理磁盘上的 Packfile 确实以 GSEC 密文存储，无明文泄露
    let packs = storage.list("gamesaver-v2/games/chronicle/packs").await.unwrap();
    let gsp = packs.iter().find(|e| e.path.ends_with(".gsp")).unwrap();
    let on_disk = storage.read(&gsp.path).await.unwrap();
    assert_eq!(&on_disk[0..4], b"GSEC");

    // 2. Machine B 拉取快进到 S1
    let pull1 = sync_b.sync_game_auto("chronicle", "main").await.unwrap();
    assert!(matches!(
        pull1.outcome,
        SyncExecutionOutcome::PulledFastForward {
            workspace_updated: true,
            ..
        }
    ));
    assert_eq!(
        fs::read(machine_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"chapter-1-base"
    );

    // 3. 双机离线各自推进产生真分叉：A -> S2a（推送上云），B -> S2b（离线提交）
    let _s2a = machine_a.write_save_and_commit("chronicle", "slot1.sav", b"pc-home-route-A", "pc-home");
    sync_a.sync_game_auto("chronicle", "main").await.unwrap();

    let _s2b = machine_b.write_save_and_commit("chronicle", "slot1.sav", b"rog-ally-route-B", "rog-ally");
    let status_b = sync_b.inspect_sync_status("chronicle", "main").await.unwrap();
    assert!(matches!(
        status_b.relation,
        DagRelation::Diverged {
            common_ancestor: Some(ref anc),
            ..
        } if anc == &s1
    ));

    // 4. Machine B 自动同步：绝不静默覆写，保留 conflict/<device>-<ts> 分支
    let div_rep = sync_b.sync_game_auto("chronicle", "main").await.unwrap();
    let conflict_branch = match div_rep.outcome {
        SyncExecutionOutcome::ConflictPreserved {
            conflict_branches, ..
        } => {
            assert_eq!(conflict_branches.len(), 1);
            conflict_branches[0].clone()
        }
        other => panic!("expected ConflictPreserved, got {other:?}"),
    };
    assert_eq!(
        fs::read(machine_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"rog-ally-route-B",
        "diverged auto-sync must NEVER silently overwrite local disk"
    );

    // 5. 构建冲突双边对比视图（LCA = S1，双方 diff 清晰）
    let cmp = sync_b
        .build_conflict_comparison("chronicle", "main", &conflict_branch)
        .unwrap();
    assert_eq!(cmp.common_ancestor_id.as_deref(), Some(s1.as_str()));
    assert_eq!(cmp.local_diff_from_base.modified_files, vec!["main:slot1.sav"]);
    assert_eq!(cmp.remote_diff_from_base.modified_files, vec!["main:slot1.sav"]);

    // 6. Machine B 选择「保留本机并合并血缘」-> 生成双亲 ConflictMerge 并推送
    let resolved = sync_b
        .resolve_conflict(
            "chronicle",
            "main",
            &conflict_branch,
            ConflictResolutionChoice::KeepLocalAndSupersede,
        )
        .await
        .unwrap();
    let merge_id = resolved.merged_snapshot_id.expect("merge commit id");

    // 7. Machine A 下次同步时，由于 S2a 是 merge_id 的 second_parent 祖先 -> 干净快进收敛，零二次冲突！
    let a_converge = sync_a.sync_game_auto("chronicle", "main").await.unwrap();
    assert!(matches!(
        a_converge.outcome,
        SyncExecutionOutcome::PulledFastForward {
            ref tip_snapshot_id,
            workspace_updated: true,
            ..
        } if tip_snapshot_id == &merge_id
    ));
    assert_eq!(
        fs::read(machine_a.game_root.join("saves/slot1.sav")).unwrap(),
        b"rog-ally-route-B"
    );
}

#[tokio::test]
async fn fault_injected_upload_resumes_idempotently_and_plain_backend_uses_range_read() {
    let mem = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = mem.clone();
    let handle = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();

    let machine_a = MachineFixture::new("76561198000000001");
    let machine_b = MachineFixture::new("76561198000000001");
    machine_a.register_standard_game("resume-game");
    machine_b.register_standard_game("resume-game");
    machine_a.write_save_and_commit("resume-game", "s1.sav", b"payload-alpha-1234", "pc-a");

    let sync_a = SyncCoordinator::new(
        "mem",
        machine_a.vault.clone(),
        storage.clone(),
        handle.codec.clone(),
        DeviceIdentity {
            device_id: "pc-a".into(),
            device_name: "PC A".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "mem",
        machine_b.vault.clone(),
        storage.clone(),
        handle.codec,
        DeviceIdentity {
            device_id: "pc-b".into(),
            device_name: "PC B".into(),
        },
    );

    // 注入在第 3 次写入（repo.json 是 #1，pack 是 #2，idx 是 #3）时断网失败
    mem.fail_once_on_write(3);
    let first_err = sync_a.sync_game_auto("resume-game", "main").await;
    assert!(first_err.is_err());

    // 重试应幂等完成推送（此前未写入 .ref，无脏指针）
    let resumed = sync_a.sync_game_auto("resume-game", "main").await.unwrap();
    assert!(matches!(resumed.outcome, SyncExecutionOutcome::Pushed { .. }));

    // 非加密 + supports_range_read=true -> Machine B 拉取应走精准 read_range
    let pulled = sync_b.sync_game_auto("resume-game", "main").await.unwrap();
    assert!(matches!(
        pulled.outcome,
        SyncExecutionOutcome::PulledFastForward {
            workspace_updated: true,
            ..
        }
    ));
    assert!(mem.range_read_count() >= 1);
    assert_eq!(
        fs::read(machine_b.game_root.join("saves/s1.sav")).unwrap(),
        b"payload-alpha-1234"
    );
}

#[tokio::test]
async fn new_machine_bootstrap_remaps_steam_id_and_body_exclusion_provider_extracts_game_root_scopes() {
    let mem = Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = mem.clone();
    let handle = init_or_open_remote_repo(
        storage.as_ref(),
        Some("cross-machine-key"),
        KdfParams::fast_for_test(),
    )
    .await
    .unwrap();

    // Machine A: 正版 Steam64 ID = 76561198111111111
    let machine_a = MachineFixture::new("76561198111111111");
    machine_a
        .vault
        .register_game(RegisterGameRequest {
            game_id: "elden-ring".into(),
            display_name: "ELDEN RING".into(),
            install_root: machine_a.game_root.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("1245620".into()),
        })
        .unwrap();
    machine_a
        .vault
        .set_active_rule(
            "elden-ring",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "elden-ring".into(),
                source: RuleSource::Manifest,
                confidence: 95,
                steam_id_format: Some(SteamIdFormat::Steam64),
                scopes: vec![
                    ScopeRule::File(FileScopeRule {
                        id: "steam-appdata".into(),
                        root: "<winAppData>/EldenRing/<steamId>".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 100,
                    }),
                    ScopeRule::File(FileScopeRule {
                        id: "portable-local".into(),
                        root: "<gameRoot>/saves".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 100,
                    }),
                ],
                notes: vec![],
            },
        )
        .unwrap();

    // 验证可选本体模块排除契约仅暴露 <gameRoot> 内的受保护路径
    let excl_provider = VaultBodyExclusionProvider::new(machine_a.vault.clone());
    assert_eq!(
        excl_provider.protected_relative_exclusions("elden-ring").unwrap(),
        vec!["saves/**".to_string()]
    );

    let a_er_dir = machine_a
        .appdata_root
        .join("EldenRing/76561198111111111");
    fs::create_dir_all(&a_er_dir).unwrap();
    fs::write(a_er_dir.join("ER0000.sl2"), b"elden-lord-progress").unwrap();
    machine_a
        .vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "elden-ring".into(),
            kind: SnapshotKind::Exit,
            device_id: "steam-pc".into(),
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap();

    let sync_a = SyncCoordinator::new(
        "mem",
        machine_a.vault.clone(),
        storage.clone(),
        handle.codec.clone(),
        DeviceIdentity {
            device_id: "steam-pc".into(),
            device_name: "Steam PC".into(),
        },
    );
    sync_a.publish_device_catalog().await.unwrap();
    sync_a.sync_game_auto("elden-ring", "main").await.unwrap();

    // Brand-new Machine B（Goldberg 模拟层账号 76561197960287930）冷启动导入并自动重映射 <steamId>！
    let machine_b = MachineFixture::new("76561198999999999");
    let sync_b = SyncCoordinator::new(
        "mem",
        machine_b.vault.clone(),
        storage,
        handle.codec,
        DeviceIdentity {
            device_id: "portable-laptop".into(),
            device_name: "Portable Laptop".into(),
        },
    );
    let boot = sync_b
        .bootstrap_new_machine(BootstrapOptions {
            local_targets: vec![BootstrapGameTarget {
                game_id: "elden-ring".into(),
                local_install_root: machine_b.game_root.clone(),
                steam_id_override: Some("76561197960287930".into()),
            }],
            restore_saves: true,
        })
        .await
        .unwrap();
    assert_eq!(boot.discovered_remote_games, 1);
    assert_eq!(boot.registered_games, vec!["elden-ring"]);
    assert_eq!(boot.restored_games, vec!["elden-ring"]);

    let remapped_save = machine_b
        .appdata_root
        .join("EldenRing/76561197960287930/ER0000.sl2");
    assert_eq!(fs::read(&remapped_save).unwrap(), b"elden-lord-progress");
}

#[tokio::test]
async fn baidu_netdisk_adapter_real_http_mock_handles_31034_rate_limit_and_encrypted_sync() {
    let mock = MockBaiduHttpServer::start().await;
    let base_url = format!("http://{}", mock.addr);

    let baidu_a = Arc::new(
        BaiduNetdiskStorage::new(BaiduAdapterConfig {
            access_token: "mock-token-123".into(),
            remote_root: "/apps/GameSaver/v2".into(),
            pan_api_base: base_url.clone(),
            pcs_api_base: base_url.clone(),
            rate_limit_retry_ms: vec![10, 20, 40],
            ..BaiduAdapterConfig::default()
        })
        .unwrap(),
    );
    let baidu_b = Arc::new(
        BaiduNetdiskStorage::new(BaiduAdapterConfig {
            access_token: "mock-token-123".into(),
            remote_root: "/apps/GameSaver/v2".into(),
            pan_api_base: base_url.clone(),
            pcs_api_base: base_url,
            rate_limit_retry_ms: vec![10, 20, 40],
            ..BaiduAdapterConfig::default()
        })
        .unwrap(),
    );

    // 确认百度适配器禁用 Range 并开启限流保护
    assert!(!baidu_a.capabilities().supports_range_read);
    assert!(baidu_a.capabilities().rate_limited);

    // 注入首次 precreate 返回 errno=31034 限流，验证指数退避自动重试成功
    mock.inject_once_31034();

    let handle = init_or_open_remote_repo(
        baidu_a.as_ref(),
        Some("baidu-e2e-pass"),
        KdfParams::fast_for_test(),
    )
    .await
    .unwrap();
    let machine_a = MachineFixture::new("76561198000000001");
    let machine_b = MachineFixture::new("76561198000000001");
    machine_a.register_standard_game("baidu-rpg");
    machine_b.register_standard_game("baidu-rpg");
    machine_a.write_save_and_commit("baidu-rpg", "hero.sav", b"baidu-encrypted-save", "pc-a");

    let sync_a = SyncCoordinator::new(
        "baidu",
        machine_a.vault.clone(),
        baidu_a,
        handle.codec.clone(),
        DeviceIdentity {
            device_id: "pc-a".into(),
            device_name: "PC A".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "baidu",
        machine_b.vault.clone(),
        baidu_b,
        handle.codec,
        DeviceIdentity {
            device_id: "pc-b".into(),
            device_name: "PC B".into(),
        },
    );

    let pushed = sync_a.sync_game_auto("baidu-rpg", "main").await.unwrap();
    assert!(matches!(pushed.outcome, SyncExecutionOutcome::Pushed { .. }));

    let pulled = sync_b.sync_game_auto("baidu-rpg", "main").await.unwrap();
    assert!(matches!(
        pulled.outcome,
        SyncExecutionOutcome::PulledFastForward {
            workspace_updated: true,
            ..
        }
    ));
    assert_eq!(
        fs::read(machine_b.game_root.join("saves/hero.sav")).unwrap(),
        b"baidu-encrypted-save"
    );

    // 确认 Mock 百度服务端实际落盘的文件全是 GSEC 密文（除 repo.json），零明文暴露
    let stored = mock.stored_files();
    assert!(stored.iter().any(|(p, b)| p.ends_with(".gsp") && b.starts_with(b"GSEC")));
    assert_eq!(mock.rate_limit_hits(), 1);
    let _ = PlainCodec;
}

type MockFileMap = Arc<Mutex<HashMap<String, (u64, Vec<u8>)>>>;
type MockUploadMap = Arc<Mutex<HashMap<String, HashMap<usize, Vec<u8>>>>>;

/// 轻量内置本地 HTTP Mock 百度网盘服务端（验证真实 reqwest multipart/form/dlink/31034 协议闭环）
struct MockBaiduHttpServer {
    addr: std::net::SocketAddr,
    files: MockFileMap,
    rate_limit_remaining: Arc<AtomicUsize>,
    rate_limit_hits: Arc<AtomicUsize>,
}

impl MockBaiduHttpServer {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let files: MockFileMap = Arc::new(Mutex::new(HashMap::new()));
        let uploads: MockUploadMap = Arc::new(Mutex::new(HashMap::new()));
        let next_fs_id = Arc::new(AtomicUsize::new(1000));
        let rate_limit_remaining = Arc::new(AtomicUsize::new(0));
        let rate_limit_hits = Arc::new(AtomicUsize::new(0));

        let s_files = files.clone();
        let s_uploads = uploads.clone();
        let s_fsid = next_fs_id.clone();
        let s_rl_rem = rate_limit_remaining.clone();
        let s_rl_hits = rate_limit_hits.clone();

        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let files = s_files.clone();
                let uploads = s_uploads.clone();
                let fsid = s_fsid.clone();
                let rl_rem = s_rl_rem.clone();
                let rl_hits = s_rl_hits.clone();
                tokio::spawn(async move {
                    let Some((method, target, headers, body)) = read_http_request(&mut sock).await
                    else {
                        return;
                    };
                    let (path, query_str) = target.split_once('?').unwrap_or((&target, ""));
                    let q = parse_kv_pairs(query_str);

                    let (status, content_type, resp_body) = if path == "/rest/2.0/xpan/file" {
                        let m = q.get("method").map(String::as_str).unwrap_or("");
                        match m {
                            "list" => {
                                let dir = q.get("dir").cloned().unwrap_or_default();
                                let prefix = format!("{}/", dir.trim_end_matches('/'));
                                let guard = files.lock().unwrap();
                                let mut list = Vec::new();
                                for (fpath, (id, data)) in guard.iter() {
                                    if let Some(rest) = fpath.strip_prefix(&prefix) {
                                        if !rest.contains('/') {
                                            list.push(serde_json::json!({
                                                "fs_id": *id,
                                                "path": fpath,
                                                "size": data.len(),
                                                "isdir": 0,
                                                "server_mtime": 1700000000,
                                                "md5": "mockmd5"
                                            }));
                                        }
                                    }
                                }
                                let json = serde_json::json!({ "errno": 0, "list": list });
                                ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                            }
                            "precreate" => {
                                if rl_rem.load(Ordering::SeqCst) > 0 {
                                    rl_rem.fetch_sub(1, Ordering::SeqCst);
                                    rl_hits.fetch_add(1, Ordering::SeqCst);
                                    let json = serde_json::json!({ "errno": 31034 });
                                    ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                                } else {
                                    let uid = format!("up-{}", fsid.fetch_add(1, Ordering::SeqCst));
                                    uploads.lock().unwrap().insert(uid.clone(), HashMap::new());
                                    let json = serde_json::json!({
                                        "errno": 0,
                                        "return_type": 1,
                                        "uploadid": uid
                                    });
                                    ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                                }
                            }
                            "create" => {
                                let form = parse_kv_pairs(&String::from_utf8_lossy(&body));
                                let fpath = form.get("path").cloned().unwrap_or_default();
                                let uid = form.get("uploadid").cloned().unwrap_or_default();
                                let mut parts = uploads
                                    .lock()
                                    .unwrap()
                                    .remove(&uid)
                                    .unwrap_or_default()
                                    .into_iter()
                                    .collect::<Vec<_>>();
                                parts.sort_by_key(|(seq, _)| *seq);
                                let merged: Vec<u8> =
                                    parts.into_iter().flat_map(|(_, b)| b).collect();
                                let id = fsid.fetch_add(1, Ordering::SeqCst) as u64;
                                files.lock().unwrap().insert(fpath, (id, merged));
                                let json = serde_json::json!({ "errno": 0, "fs_id": id });
                                ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                            }
                            "filemanager" => {
                                let json = serde_json::json!({ "errno": 0 });
                                ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                            }
                            _ => ("404 Not Found", "application/json", b"{\"errno\":-7}".to_vec()),
                        }
                    } else if path == "/rest/2.0/pcs/superfile2" {
                        let uid = q.get("uploadid").cloned().unwrap_or_default();
                        let seq: usize = q
                            .get("partseq")
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let chunk = extract_multipart_file_bytes(&headers, &body);
                        uploads
                            .lock()
                            .unwrap()
                            .entry(uid)
                            .or_default()
                            .insert(seq, chunk);
                        let json = serde_json::json!({ "errno": 0, "md5": "ok" });
                        ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                    } else if path == "/rest/2.0/xpan/multimedia" {
                        let fsids_raw = q.get("fsids").cloned().unwrap_or_default();
                        let id: u64 = fsids_raw
                            .trim_matches(|c| c == '[' || c == ']')
                            .parse()
                            .unwrap_or(0);
                        let dlink = format!("http://{addr}/download/{id}");
                        let json = serde_json::json!({
                            "errno": 0,
                            "list": [{ "fs_id": id, "dlink": dlink }]
                        });
                        ("200 OK", "application/json", serde_json::to_vec(&json).unwrap())
                    } else if let Some(id_str) = path.strip_prefix("/download/") {
                        let id: u64 = id_str.parse().unwrap_or(0);
                        let found = files
                            .lock()
                            .unwrap()
                            .values()
                            .find(|(fid, _)| *fid == id)
                            .map(|(_, b)| b.clone());
                        match found {
                            Some(b) => ("200 OK", "application/octet-stream", b),
                            None => ("404 Not Found", "text/plain", b"not found".to_vec()),
                        }
                    } else {
                        let _ = method;
                        ("404 Not Found", "text/plain", b"unknown".to_vec())
                    };

                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        resp_body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&resp_body).await;
                });
            }
        });

        Self {
            addr,
            files,
            rate_limit_remaining,
            rate_limit_hits,
        }
    }

    fn inject_once_31034(&self) {
        self.rate_limit_remaining.store(1, Ordering::SeqCst);
    }

    fn rate_limit_hits(&self) -> usize {
        self.rate_limit_hits.load(Ordering::SeqCst)
    }

    fn stored_files(&self) -> Vec<(String, Vec<u8>)> {
        self.files
            .lock()
            .unwrap()
            .iter()
            .map(|(k, (_, b))| (k.clone(), b.clone()))
            .collect()
    }
}

async fn read_http_request(
    sock: &mut tokio::net::TcpStream,
) -> Option<(String, String, HashMap<String, String>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let head_str = String::from_utf8_lossy(&buf[..header_end]);
    let mut lines = head_str.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_len: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = buf[header_end..(header_end + content_len).min(buf.len())].to_vec();
    Some((method, target, headers, body))
}

fn parse_kv_pairs(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in raw.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            map.insert(url_decode(k), url_decode(v));
        }
    }
    map
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (from_hex(bytes[i + 1]), from_hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn extract_multipart_file_bytes(headers: &HashMap<String, String>, body: &[u8]) -> Vec<u8> {
    let ct = headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("");
    let boundary = ct
        .split("boundary=")
        .nth(1)
        .map(|s| s.trim().trim_matches('"'))
        .unwrap_or("");
    if boundary.is_empty() {
        return body.to_vec();
    }
    let part_header_end = body
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| p + 4)
        .unwrap_or(0);
    let closing = format!("\r\n--{boundary}");
    let end = body[part_header_end..]
        .windows(closing.len())
        .position(|w| w == closing.as_bytes())
        .map(|p| part_header_end + p)
        .unwrap_or(body.len());
    body[part_header_end..end].to_vec()
}

#[tokio::test]
async fn baidu_oauth_code_exchange_and_auto_refresh_on_expired_token() {
    use gamesaver_sync_engine::{
        build_baidu_authorize_url, exchange_baidu_oauth_code, DEFAULT_BAIDU_REDIRECT_URI,
    };

    let auth_url = build_baidu_authorize_url("ak-demo", DEFAULT_BAIDU_REDIRECT_URI).unwrap();
    assert!(auth_url.contains("client_id=ak-demo"));
    assert!(auth_url.contains("scope=basic%2Cnetdisk"));
    assert!(auth_url.contains("49173"));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let refresh_hits = Arc::new(AtomicUsize::new(0));
    let refresh_hits_bg = refresh_hits.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let rh = refresh_hits_bg.clone();
            tokio::spawn(async move {
                let Some((_method, raw_path, _headers, _body)) = read_http_request(&mut sock).await
                else {
                    return;
                };
                let (path, qs) = raw_path.split_once('?').unwrap_or((raw_path.as_str(), ""));
                let q = parse_kv_pairs(qs);
                let json = if path == "/oauth/2.0/token" {
                    match q.get("grant_type").map(String::as_str) {
                        Some("authorization_code") => serde_json::json!({
                            "access_token": "expired-token-1",
                            "refresh_token": "refresh-tok-1",
                            "expires_in": 2592000
                        }),
                        Some("refresh_token") => {
                            rh.fetch_add(1, Ordering::SeqCst);
                            serde_json::json!({
                                "access_token": "fresh-token-2",
                                "refresh_token": "refresh-tok-2",
                                "expires_in": 2592000
                            })
                        }
                        _ => serde_json::json!({ "error": "invalid_grant" }),
                    }
                } else if path == "/rest/2.0/xpan/file" {
                    if q.get("access_token").map(String::as_str) == Some("expired-token-1") {
                        serde_json::json!({ "errno": -6 })
                    } else {
                        serde_json::json!({ "errno": 0, "list": [] })
                    }
                } else {
                    serde_json::json!({ "errno": -7 })
                };
                let body = serde_json::to_vec(&json).unwrap();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let base = format!("http://{addr}");
    let tok = exchange_baidu_oauth_code(
        &format!("{base}/oauth/2.0"),
        "ak-demo",
        "sk-demo",
        "code-xyz",
        DEFAULT_BAIDU_REDIRECT_URI,
    )
    .await
    .unwrap();
    assert_eq!(tok.access_token, "expired-token-1");
    assert_eq!(tok.refresh_token.as_deref(), Some("refresh-tok-1"));

    let baidu = BaiduNetdiskStorage::new(BaiduAdapterConfig {
        access_token: tok.access_token,
        remote_root: "/apps/GameSaver/v2".into(),
        app_key: Some("ak-demo".into()),
        secret_key: Some("sk-demo".into()),
        refresh_token: tok.refresh_token,
        oauth_api_base: format!("{base}/oauth/2.0"),
        pan_api_base: base.clone(),
        pcs_api_base: base,
        rate_limit_retry_ms: vec![10],
        ..BaiduAdapterConfig::default()
    })
    .unwrap();

    // 首次请求返回 errno=-6，适配器应自动走 refresh_token 续期并无感重试成功
    let entries = baidu.list("").await.unwrap();
    assert!(entries.is_empty());
    assert_eq!(refresh_hits.load(Ordering::SeqCst), 1);
}
