use gamesaver_ipc_proto::{
    DaemonToAgent, FileSemanticOp, NormalizedFileEvent, SessionCaptureMode,
};
use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RuleSource, SaveRuleDocument, ScopeRule, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{InMemoryRegistryBackend, RegisterGameRequest, Vault};
use gamesaver_session_runtime::{
    ExitRetryConfig, HotSnapshotConfig, SessionNotification, SessionOrchestrator,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

#[test]
fn guard_and_adapt_merges_discovered_relative_save_scope_without_dropping_existing_rule() {
    let tmp = TempDir::new().unwrap();
    let local_low = tmp.path().join("AppData/LocalLow");
    let unity_low_dir = local_low.join("ZombieStudio/DreamOfLadyZombie");
    let game_dir = tmp.path().join("Managed/dream-of-lady-zombie");
    let rel_save_dir = game_dir.join("GameSave");
    fs::create_dir_all(&unity_low_dir).unwrap();
    fs::create_dir_all(&rel_save_dir).unwrap();
    fs::write(game_dir.join("DreamOfLadyZombie.exe"), b"MZ").unwrap();
    fs::write(unity_low_dir.join("prefs.json"), b"{\"lang\":\"zh\"}").unwrap();
    let rel_save_file = rel_save_dir.join("savefile.savedata");
    fs::write(&rel_save_file, b"{\"slot\":1,\"progress\":42}").unwrap();

    let resolver = Arc::new(DefaultPathResolver::new(
        MachinePathContext::default().with_root(PathVar::WinLocalAppDataLow, local_low),
    ));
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
            game_id: "dream-zombie".into(),
            display_name: "尸姬之梦".into(),
            install_root: game_dir.clone(),
            executable_rel: "DreamOfLadyZombie.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();

    // 模拟既有规则仅有 Unity LocalLow，但游戏运行期间把真正进度写到了 <gameRoot>/GameSave/savefile.savedata
    vault
        .set_active_rule(
            "dream-zombie",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "dream-zombie".into(),
                source: RuleSource::EnginePlugin,
                confidence: 88,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "unity-locallow".into(),
                    root: "<winLocalAppDataLow>/ZombieStudio/DreamOfLadyZombie".into(),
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
        vault.clone(),
        resolver,
        "dev-test",
        HotSnapshotConfig::default(),
        ExitRetryConfig {
            retry_delays_ms: vec![0],
            ..ExitRetryConfig::default()
        },
    );

    let t0 = 1_700_000_000_000i64;
    orch.handle_daemon_event(
        DaemonToAgent::GameSessionStarted {
            session_id: "s-adapt-1".into(),
            game_id: "dream-zombie".into(),
            root_pid: 4001,
            image_path: game_dir.join("DreamOfLadyZombie.exe").to_string_lossy().into_owned(),
            started_at_ms: t0,
            mode: SessionCaptureMode::GuardAndAdapt,
        },
        t0,
    )
    .unwrap();

    orch.handle_daemon_event(
        DaemonToAgent::FileActivityBatch {
            session_id: "s-adapt-1".into(),
            events: vec![NormalizedFileEvent {
                ts_ms: t0 + 90_000,
                pid: 4001,
                dos_path: rel_save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 256,
                was_read_before_write: true,
            }],
        },
        t0 + 90_000,
    )
    .unwrap();

    let notes = orch
        .handle_daemon_event(
            DaemonToAgent::GameSessionExited {
                session_id: "s-adapt-1".into(),
                game_id: "dream-zombie".into(),
                ended_at_ms: t0 + 95_000,
                total_file_events: 1,
                total_registry_events: 0,
                had_telemetry_gap: false,
            },
            t0 + 95_000,
        )
        .unwrap();

    let sugg_id = notes
        .iter()
        .find_map(|n| match n {
            SessionNotification::RuleSuggestionReady {
                suggestion_id,
                scope_count,
                ..
            } => {
                assert_eq!(*scope_count, 2, "自适应建议必须保留原有 LocalLow 并新增 GameSave");
                Some(suggestion_id.clone())
            }
            _ => None,
        })
        .expect("should emit merged RuleSuggestionReady");

    // 采纳建议后，原有 LocalLow 与新发现的 <gameRoot>/GameSave 必须同时存在
    vault.accept_rule_suggestion(&sugg_id).unwrap();
    let active = vault.get_active_rule("dream-zombie").unwrap();
    assert!(active.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppDataLow>/ZombieStudio/DreamOfLadyZombie"
    )));
    assert!(active.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<gameRoot>/GameSave"
    )));
}
