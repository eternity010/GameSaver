use gamesaver_ipc_proto::{
    AgentToDaemon, DaemonToAgent, FileSemanticOp, NormalizedFileEvent, NormalizedRegistryEvent,
    ProcessNodeInfo, RegistrySemanticOp, SessionCaptureMode,
};
use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    InMemoryRegistryBackend, RegValueKind, RegisterGameRequest, RegistryBackend, RegistryKeyNode,
    RegistryTree, RegistryValueItem, RetentionPolicy, Vault,
};
use gamesaver_session_runtime::{
    ExitRetryConfig, HotSnapshotConfig, SessionNotification, SessionOrchestrator,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn test_resolver(tmp: &TempDir) -> Arc<DefaultPathResolver> {
    Arc::new(DefaultPathResolver::new(
        MachinePathContext::default().with_root(PathVar::WinAppData, tmp.path().join("AppData/Roaming")),
    ))
}

#[test]
fn process_tree_handoff_keeps_session_alive_and_builds_reattach_commands() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/Handoff");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Launcher.exe"), b"MZ").unwrap();
    fs::write(game_dir.join("saves/slot1.sav"), b"v1").unwrap();

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(InMemoryRegistryBackend::new()),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "handoff-game".into(),
            display_name: "Handoff".into(),
            install_root: game_dir.clone(),
            executable_rel: "Launcher.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "handoff-game",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "handoff-game".into(),
                source: RuleSource::UserManual,
                confidence: 100,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "saves".into(),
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

    let mut orch = SessionOrchestrator::new(
        vault,
        resolver,
        "pc-home",
        HotSnapshotConfig::default(),
        ExitRetryConfig::default(),
    );
    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-handoff".into(),
            game_id: "handoff-game".into(),
            root_pid: 1000,
            image_path: game_dir.join("Launcher.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::ProcessTreeUpdated {
            session_id: "s-handoff".into(),
            added_pids: vec![ProcessNodeInfo {
                pid: 2000,
                ppid: 1000,
                image_path: game_dir.join("Game-Shipping.exe").to_string_lossy().into_owned(),
                started_at_ms: t0 + 1_000,
            }],
        },
        t0 + 1_000,
    )
    .unwrap();

    // P1-12: Root launcher PID 1000 exited, child PID 2000 is still alive -> session MUST survive reconciliation!
    assert_eq!(
        orch.find_game_by_tracked_pid(2000).as_deref(),
        Some("handoff-game")
    );
    let dead = orch.reconcile_dead_sessions(t0 + 5_000, |pid| pid == 2000);
    assert!(dead.is_empty(), "live child PID 2000 must keep session alive");
    assert_eq!(orch.list_active_sessions().len(), 1);

    // Daemon reconnect re-attach must target the live child PID 2000
    let reattach = orch.build_reattach_commands(|pid| pid == 2000);
    assert!(matches!(
        reattach.as_slice(),
        [AgentToDaemon::AttachGameSession { game_id, root_pid: 2000, .. }] if game_id == "handoff-game"
    ));

    // Detached exit finalization works cleanly outside the orchestrator lock
    let task = orch
        .take_exited_session("s-handoff")
        .expect("session detached");
    assert!(orch.list_active_sessions().is_empty());
    let notes = SessionOrchestrator::finalize_exited_session_detached(task, t0 + 20_000).unwrap();
    assert!(matches!(
        notes.first(),
        Some(SessionNotification::ExitSnapshotCommitted {
            snapshot: Some(_),
            ..
        })
    ));
}

#[test]
fn hot_snapshot_retains_dirty_after_lock_and_triggers_on_registry_write() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_dir = tmp.path().join("Games/RegHot");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();
    let save_file = game_dir.join("saves/slot.sav");
    fs::write(&save_file, b"v1").unwrap();

    let reg_backend = Arc::new(InMemoryRegistryBackend::new());
    let reg_rule = RegistryScopeRule {
        id: "unity-prefs".into(),
        root: r"<hkcu>\Software\Studio\RegHot".into(),
        include_values: vec![],
        exclude_values: vec![],
        exclude_subkeys: vec![],
    };
    reg_backend
        .restore_subtree(
            r"Software\Studio\RegHot",
            Some(&RegistryTree {
                root_subkey: r"Software\Studio\RegHot".into(),
                keys: vec![RegistryKeyNode {
                    subkey_rel: String::new(),
                    values: vec![RegistryValueItem {
                        name: "Level".into(),
                        value_type: RegValueKind::Dword,
                        raw_bytes: 1u32.to_le_bytes().to_vec(),
                    }],
                }],
            }),
            &reg_rule,
        )
        .unwrap();

    // Shared in-memory registry wrapper so test can mutate values after Vault opens
    struct SharedReg(Arc<InMemoryRegistryBackend>);
    impl RegistryBackend for SharedReg {
        fn capture_subtree(
            &self,
            subkey: &str,
            rule: &RegistryScopeRule,
        ) -> Result<Option<RegistryTree>, gamesaver_save_vault::VaultError> {
            self.0.capture_subtree(subkey, rule)
        }
        fn restore_subtree(
            &self,
            subkey: &str,
            target: Option<&RegistryTree>,
            rule: &RegistryScopeRule,
        ) -> Result<(), gamesaver_save_vault::VaultError> {
            self.0.restore_subtree(subkey, target, rule)
        }
    }

    let vault = Arc::new(
        Vault::open_with_registry(
            tmp.path().join("vault"),
            resolver.clone(),
            Box::new(SharedReg(reg_backend.clone())),
        )
        .unwrap(),
    );
    vault
        .register_game(RegisterGameRequest {
            game_id: "reg-hot".into(),
            display_name: "Reg Hot".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "reg-hot",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "reg-hot".into(),
                source: RuleSource::UserManual,
                confidence: 100,
                steam_id_format: None,
                scopes: vec![
                    ScopeRule::File(FileScopeRule {
                        id: "saves".into(),
                        root: "<gameRoot>/saves".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                    ScopeRule::Registry(reg_rule.clone()),
                ],
                notes: vec![],
            },
        )
        .unwrap();

    let mut orch = SessionOrchestrator::new(
        vault,
        resolver,
        "pc-home",
        HotSnapshotConfig {
            enabled: true,
            debounce_ms: 5_000,
            max_debounce_ms: 60_000,
            cooldown_ms: 10_000,
        },
        ExitRetryConfig {
            retry_delays_ms: vec![10],
            retention_policy: RetentionPolicy::default(),
        },
    );

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-reghot".into(),
            game_id: "reg-hot".into(),
            root_pid: 4444,
            image_path: game_dir.join("Game.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();

    // 1. P1-13: Registry write under protected prefix must trigger hot snapshot
    reg_backend
        .restore_subtree(
            r"Software\Studio\RegHot",
            Some(&RegistryTree {
                root_subkey: r"Software\Studio\RegHot".into(),
                keys: vec![RegistryKeyNode {
                    subkey_rel: String::new(),
                    values: vec![RegistryValueItem {
                        name: "Level".into(),
                        value_type: RegValueKind::Dword,
                        raw_bytes: 2u32.to_le_bytes().to_vec(),
                    }],
                }],
            }),
            &reg_rule,
        )
        .unwrap();
    orch.handle_daemon_event(
        DaemonToAgent::RegistryActivityBatch {
            session_id: "s-reghot".into(),
            events: vec![NormalizedRegistryEvent {
                ts_ms: t0 + 1_000,
                pid: 4444,
                template_key_path: r"<hkcu>\Software\Studio\RegHot".into(),
                value_name: "Level".into(),
                value_type: 4,
                data_len: 4,
                op: RegistrySemanticOp::SetValue,
            }],
        },
        t0 + 1_000,
    )
    .unwrap();
    let reg_notes = orch.poll_hot_snapshots(t0 + 7_000).unwrap();
    assert!(matches!(
        reg_notes.first(),
        Some(SessionNotification::HotSnapshotCommitted { .. })
    ));

    // 2. P1-13: When file is locked during hot snapshot, dirty debounce MUST be retained so next poll commits after unlock!
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        fs::write(&save_file, b"v2-written-then-locked").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&save_file)
            .unwrap();
        orch.handle_daemon_event(
            DaemonToAgent::FileActivityBatch {
                session_id: "s-reghot".into(),
                events: vec![NormalizedFileEvent {
                    ts_ms: t0 + 25_000,
                    pid: 4444,
                    dos_path: save_file.to_string_lossy().into_owned(),
                    op: FileSemanticOp::ModifyInPlace,
                    write_bytes: 22,
                    was_read_before_write: false,
                }],
            },
            t0 + 25_000,
        )
        .unwrap();
        let skipped = orch.poll_hot_snapshots(t0 + 31_000).unwrap();
        assert!(matches!(
            skipped.first(),
            Some(SessionNotification::HotSnapshotSkippedLocked { .. })
        ));
        drop(lock);

        // NO new FileActivityBatch arrives — polling again after debounce MUST commit the retained dirty save!
        let retried = orch.poll_hot_snapshots(t0 + 40_000).unwrap();
        assert!(
            matches!(
                retried.first(),
                Some(SessionNotification::HotSnapshotCommitted { .. })
            ),
            "retained dirty debounce must commit once file lock releases, got {retried:?}"
        );
    }
}
