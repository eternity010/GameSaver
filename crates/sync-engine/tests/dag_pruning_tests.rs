use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PlatformSource,
    RuleSource, SaveRuleDocument, ScopeRule, RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, InMemoryRegistryBackend, RegisterGameRequest, RetentionPolicy,
    SnapshotKind, Vault,
};
use gamesaver_sync_engine::{
    init_or_open_remote_repo, DagRelation, DeviceIdentity, FaultInjectableMemoryStorage, KdfParams,
    RemoteStorage, SyncCoordinator, SyncExecutionOutcome,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

struct TestMachine {
    _tmp: TempDir,
    game_root: PathBuf,
    vault: Arc<Vault>,
}

impl TestMachine {
    fn new(game_id: &str) -> Self {
        let tmp = TempDir::new().unwrap();
        let game_root = tmp.path().join("Game");
        fs::create_dir_all(game_root.join("saves")).unwrap();
        fs::write(game_root.join("Game.exe"), b"MZ").unwrap();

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
                game_id: game_id.into(),
                display_name: "Test Game".into(),
                install_root: game_root.clone(),
                executable_rel: "Game.exe".into(),
                platform_source: PlatformSource::Steam,
                platform_app_id: Some("1001".into()),
            })
            .unwrap();
        vault
            .set_active_rule(
                game_id,
                SaveRuleDocument {
                    schema_version: RULE_SCHEMA_VERSION,
                    game_id: game_id.into(),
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

        Self {
            _tmp: tmp,
            game_root,
            vault,
        }
    }

    fn commit(&self, game_id: &str, payload: &[u8], kind: SnapshotKind, device_id: &str) -> String {
        fs::write(self.game_root.join("saves/slot1.sav"), payload).unwrap();
        self.vault
            .commit_snapshot(CommitSnapshotRequest {
                game_id: game_id.into(),
                kind,
                device_id: device_id.into(),
                note: None,
                skip_if_unchanged: false,
                pinned: false,
            })
            .unwrap()
            .unwrap()
            .snapshot_id
    }
}

#[tokio::test]
async fn autosave_pruning_splices_dag_prevents_self_conflict_and_multi_machine_fast_forwards() {
    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();

    let game_id = "probably-stolen";
    let pc_a = TestMachine::new(game_id);
    let pc_b = TestMachine::new(game_id);

    let sync_a = SyncCoordinator::new(
        "baidu",
        pc_a.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "laptop-a".into(),
            device_name: "Laptop A".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "baidu",
        pc_b.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "desktop-b".into(),
            device_name: "Desktop B".into(),
        },
    );

    // 1. 机器 A 提交并推送基准快照 S1，机器 B 拉取同步到 S1
    let s1 = pc_a.commit(game_id, b"v1-base", SnapshotKind::Manual, "laptop-a");
    let p1 = sync_a.sync_game_auto(game_id, "main").await.unwrap();
    assert!(matches!(p1.outcome, SyncExecutionOutcome::Pushed { .. }));
    let b1 = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert!(matches!(
        b1.outcome,
        SyncExecutionOutcome::PulledFastForward {
            workspace_updated: true,
            ..
        }
    ));

    // 2. 机器 A 连续产出 3 次局内热备 + 1 次退出快照，随后执行保留策略剪枝掉旧热备
    let _auto1 = pc_a.commit(game_id, b"v2-auto1", SnapshotKind::Autosave, "laptop-a");
    let _auto2 = pc_a.commit(game_id, b"v3-auto2", SnapshotKind::Autosave, "laptop-a");
    let _auto3 = pc_a.commit(game_id, b"v4-auto3", SnapshotKind::Autosave, "laptop-a");
    let exit1 = pc_a.commit(game_id, b"v5-exit1", SnapshotKind::Exit, "laptop-a");

    let gc = pc_a
        .vault
        .prune_and_gc(RetentionPolicy {
            keep_versions_per_branch: 20,
            keep_autosaves_per_game: 1,
        })
        .unwrap();
    assert_eq!(gc.pruned_snapshots, 2, "应剪枝掉 2 个最旧热备");
    assert!(
        pc_a.vault.is_ancestor(&s1, &exit1).unwrap(),
        "剪枝中间热备后，父链桥接必须保持 S1 仍是 exit1 的祖先"
    );

    // 3. 机器 A 退出自动同步：必须正常 Pushed，绝不可产生同设备伪自冲突分支
    let p2 = sync_a.sync_game_auto(game_id, "main").await.unwrap();
    assert!(
        matches!(p2.outcome, SyncExecutionOutcome::Pushed { ref tip_snapshot_id, .. } if tip_snapshot_id == &exit1),
        "expected Pushed, got {:?}",
        p2.outcome
    );
    assert!(pc_a
        .vault
        .list_branches(game_id)
        .unwrap()
        .iter()
        .all(|b| !b.is_conflict));
    assert_eq!(
        sync_a.inspect_sync_status(game_id, "main").await.unwrap().relation,
        DagRelation::UpToDate
    );

    // 4. 机器 B 从 S1 同步：即使中间热备 auto1/auto2 未曾上云，也应干净快进到 exit1 而无冲突
    let b2 = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert!(
        matches!(
            b2.outcome,
            SyncExecutionOutcome::PulledFastForward {
                ref tip_snapshot_id,
                workspace_updated: true,
                ..
            } if tip_snapshot_id == &exit1
        ),
        "expected PulledFastForward, got {:?}",
        b2.outcome
    );
    assert_eq!(
        fs::read(pc_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"v5-exit1"
    );
}

#[test]
fn repair_pruned_dag_and_self_conflicts_cleans_own_fake_conflict_but_keeps_other_device_conflict() {
    let game_id = "repair-game";
    let pc = TestMachine::new(game_id);
    let s1 = pc.commit(game_id, b"s1", SnapshotKind::Manual, "own-dev");
    let s2 = pc.commit(game_id, b"s2", SnapshotKind::Exit, "own-dev");

    // 模拟旧版伪自冲突分支 + 真实他机冲突分支
    pc.vault
        .upsert_branch_tip(game_id, "conflict/own-dev-1797822831", &s1, true)
        .unwrap();
    pc.vault
        .upsert_branch_tip(game_id, "conflict/other-pc-1797822999", &s2, true)
        .unwrap();

    let repaired = pc
        .vault
        .repair_pruned_dag_and_self_conflicts("own-dev")
        .unwrap();
    assert!(repaired >= 1);

    let branches = pc.vault.list_branches(game_id).unwrap();
    assert!(
        !branches
            .iter()
            .any(|b| b.branch_name == "conflict/own-dev-1797822831"),
        "本机伪自冲突分支应被自动清理"
    );
    assert!(
        branches
            .iter()
            .any(|b| b.branch_name == "conflict/other-pc-1797822999" && b.is_conflict),
        "其他设备的真实多机冲突分支必须完整保留"
    );
}

#[tokio::test]
async fn behind_with_dirty_workspace_does_not_advance_branch_tip_or_remote_ref() {
    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let game_id = "dirty-behind-game";
    let pc_a = TestMachine::new(game_id);
    let pc_b = TestMachine::new(game_id);

    let sync_a = SyncCoordinator::new(
        "remote-mem",
        pc_a.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-a".into(),
            device_name: "PC A".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "remote-mem",
        pc_b.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-b".into(),
            device_name: "PC B".into(),
        },
    );

    // 1. 双机共同同步到基线 S1
    let s1 = pc_a.commit(game_id, b"base-v1", SnapshotKind::Manual, "pc-a");
    sync_a.sync_game_auto(game_id, "main").await.unwrap();
    sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert_eq!(pc_b.vault.get_branch_tip(game_id, "main").unwrap().as_deref(), Some(s1.as_str()));

    // 2. PC A 推送新进度 S2_remote；PC B 在磁盘写未提交脏档（不 commit）
    let s2_remote = pc_a.commit(game_id, b"remote-v2", SnapshotKind::Exit, "pc-a");
    sync_a.sync_game_auto(game_id, "main").await.unwrap();
    fs::write(pc_b.game_root.join("saves/slot1.sav"), b"local-dirty-uncommitted").unwrap();

    // 3. PC B 自动同步：检测到 Behind + 脏工作区 -> 绝不覆盖磁盘，也绝不提前推进本地 tip / 远端 ref！
    let rep = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert!(matches!(
        rep.outcome,
        SyncExecutionOutcome::PulledFastForward {
            ref tip_snapshot_id,
            workspace_updated: false,
            ..
        } if tip_snapshot_id == &s2_remote
    ));
    assert_eq!(
        fs::read(pc_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"local-dirty-uncommitted"
    );
    assert_eq!(
        pc_b.vault.get_branch_tip(game_id, "main").unwrap().as_deref(),
        Some(s1.as_str()),
        "dirty Behind sync must NOT prematurely advance local branch tip to remote tip"
    );

    // 4. PC B 随后提交本地脏档 -> 父节点依然是 S1 -> 下次检查必须正确识别为真分叉 Diverged（LCA = S1）
    let s2_local = pc_b.commit(game_id, b"local-dirty-uncommitted", SnapshotKind::Manual, "pc-b");
    let manifest_b = pc_b.vault.get_snapshot_manifest(&s2_local).unwrap();
    assert_eq!(manifest_b.parent_id.as_deref(), Some(s1.as_str()));

    let status_b = sync_b.inspect_sync_status(game_id, "main").await.unwrap();
    assert!(
        matches!(
            status_b.relation,
            DagRelation::Diverged {
                common_ancestor: Some(ref anc),
                ..
            } if anc == &s1
        ),
        "committing local dirty work after skipped Behind must yield true Diverged, got: {:?}",
        status_b.relation
    );
}

#[tokio::test]
async fn split_into_independent_branch_converges_without_reconflict_loop_and_non_main_pull_keeps_workspace() {
    use gamesaver_sync_engine::{
        BodyExclusionProvider, ConflictResolutionChoice, VaultBodyExclusionProvider,
    };

    let storage: Arc<dyn RemoteStorage> =
        Arc::new(FaultInjectableMemoryStorage::new(true, 16 * 1024 * 1024));
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();
    let game_id = "wave2-sync-game";
    let pc_a = TestMachine::new(game_id);
    let pc_b = TestMachine::new(game_id);

    let sync_a = SyncCoordinator::new(
        "remote-mem",
        pc_a.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-a".into(),
            device_name: "PC A".into(),
        },
    );
    let sync_b = SyncCoordinator::new(
        "remote-mem",
        pc_b.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-b".into(),
            device_name: "PC B".into(),
        },
    );

    // 1. Common ancestor S1 -> diverge on A & B -> B pulls ConflictPreserved
    pc_a.commit(game_id, b"base-v1", SnapshotKind::Manual, "pc-a");
    sync_a.sync_game_auto(game_id, "main").await.unwrap();
    sync_b.sync_game_auto(game_id, "main").await.unwrap();

    pc_a.commit(game_id, b"pc-a-progress", SnapshotKind::Exit, "pc-a");
    sync_a.sync_game_auto(game_id, "main").await.unwrap();
    pc_b.commit(game_id, b"pc-b-progress", SnapshotKind::Exit, "pc-b");

    let div = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    let conflict_branch = match div.outcome {
        SyncExecutionOutcome::ConflictPreserved {
            conflict_branches, ..
        } => conflict_branches[0].clone(),
        other => panic!("expected ConflictPreserved, got {other:?}"),
    };

    // 2. P1-4: Resolve via SplitIntoIndependentBranch -> subsequent sync MUST be UpToDate (no infinite re-conflict loop!)
    sync_b
        .resolve_conflict(
            game_id,
            "main",
            &conflict_branch,
            ConflictResolutionChoice::SplitIntoIndependentBranch {
                new_branch_name: "alt-from-a".into(),
            },
        )
        .await
        .unwrap();
    let after = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert!(
        matches!(after.outcome, SyncExecutionOutcome::UpToDate),
        "next sync after SplitIntoIndependentBranch must converge as UpToDate, got {:?}",
        after.outcome
    );
    assert_eq!(
        fs::read(pc_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"pc-b-progress",
        "local main workspace content must remain intact"
    );
    assert!(pc_b
        .vault
        .list_branches(game_id)
        .unwrap()
        .iter()
        .any(|b| b.branch_name == "alt-from-a" && !b.is_conflict));

    // 3. P1-6: Switch PC B to alt-from-a, PC A pushes main -> PC B pulls main => workspace_updated == false
    pc_b.vault.switch_branch(game_id, "alt-from-a").unwrap();
    assert_eq!(
        fs::read(pc_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"pc-a-progress"
    );
    sync_a.sync_game_auto(game_id, "main").await.unwrap();
    pc_a.commit(game_id, b"pc-a-newer-main", SnapshotKind::Exit, "pc-a");
    sync_a.sync_game_auto(game_id, "main").await.unwrap();

    let non_active = sync_b.sync_game_auto(game_id, "main").await.unwrap();
    assert!(
        matches!(
            non_active.outcome,
            SyncExecutionOutcome::PulledFastForward {
                workspace_updated: false,
                ..
            }
        ),
        "pulling non-active branch main while active_branch == alt-from-a must report workspace_updated=false, got {:?}",
        non_active.outcome
    );
    assert_eq!(
        fs::read(pc_b.game_root.join("saves/slot1.sav")).unwrap(),
        b"pc-a-progress",
        "active branch workspace must not be clobbered by non-active branch pull"
    );

    // 4. P1-11: list_remote_catalog preserves rule_yaml from older device when newer device has no rule
    let pc_c = TestMachine::new("catalog-only-game");
    sync_a.publish_device_catalog().await.unwrap();
    // Register game_id on pc_c WITHOUT an active rule and publish catalog later
    pc_c.vault
        .register_game(RegisterGameRequest {
            game_id: game_id.into(),
            display_name: "Test Game".into(),
            install_root: pc_c.game_root.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Steam,
            platform_app_id: Some("1001".into()),
        })
        .unwrap();
    let sync_c = SyncCoordinator::new(
        "remote-mem",
        pc_c.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-c".into(),
            device_name: "PC C".into(),
        },
    );
    sync_c.publish_device_catalog().await.unwrap();
    let catalog = sync_c.list_remote_catalog().await.unwrap();
    let entry = catalog
        .iter()
        .find(|e| e.game_id == game_id)
        .expect("game in catalog");
    assert!(
        entry.rule_yaml.is_some(),
        "newer rule-less device catalog entry must not erase existing rule_yaml"
    );

    // 5. P1-7: VaultBodyExclusionProvider handles bare relative roots and precise IncludeGlobs
    pc_a.vault
        .set_active_rule(
            game_id,
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: game_id.into(),
                source: RuleSource::UserManual,
                confidence: 100,
                steam_id_format: None,
                scopes: vec![
                    ScopeRule::File(FileScopeRule {
                        id: "inc-sub".into(),
                        root: "<gameRoot>/data".into(),
                        policy: FileScopePolicy::IncludeGlobs,
                        include: vec!["*.sav".into()],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                    ScopeRule::File(FileScopeRule {
                        id: "bare-rel".into(),
                        root: "GameSave".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                ],
                notes: vec![],
            },
        )
        .unwrap();
    let provider = VaultBodyExclusionProvider::new(pc_a.vault.clone());
    let globs = provider.protected_relative_exclusions(game_id).unwrap();
    assert!(globs.contains(&"data/*.sav".to_string()));
    assert!(!globs.contains(&"data/**".to_string()));
    assert!(globs.contains(&"GameSave/**".to_string()));
}

#[tokio::test]
async fn pack_index_disk_cache_avoids_redownloading_historical_idx_and_reports_progress() {
    use gamesaver_sync_engine::SyncStageProgressFn;
    use std::sync::Mutex;

    let mem = Arc::new(FaultInjectableMemoryStorage::new(false, 16 * 1024 * 1024));
    let storage: Arc<dyn RemoteStorage> = mem.clone();
    let repo = init_or_open_remote_repo(storage.as_ref(), None, KdfParams::fast_for_test())
        .await
        .unwrap();

    let game_id = "idx-cache-game";
    let pc = TestMachine::new(game_id);
    let sync = SyncCoordinator::new(
        "remote-baidu-sim",
        pc.vault.clone(),
        storage.clone(),
        repo.codec.clone(),
        DeviceIdentity {
            device_id: "pc-main".into(),
            device_name: "Main PC".into(),
        },
    );

    // 1. 首次推送 S1：上传 pack1 + pack1.idx 并自动写入本地不可变索引缓存
    let _s1 = pc.commit(game_id, b"save-v1", SnapshotKind::Exit, "pc-main");
    sync.sync_game_auto(game_id, "main").await.unwrap();

    // 2. 第二次推送 S2：带进度回调同步；因 pack1.idx 已命中本地缓存，只读取 1 个 .ref（绝不重拉 pack1.idx！）
    let _s2 = pc.commit(game_id, b"save-v2", SnapshotKind::Exit, "pc-main");
    let reads_before_s2 = mem.full_read_count();
    let stages: Arc<Mutex<Vec<(u8, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let stages_cb = stages.clone();
    let cb: SyncStageProgressFn = Arc::new(move |pct, msg| {
        stages_cb.lock().unwrap().push((pct, msg.to_string()));
    });
    let rep2 = sync
        .sync_game_auto_with_progress(game_id, "main", Some(cb))
        .await
        .unwrap();
    assert!(matches!(rep2.outcome, SyncExecutionOutcome::Pushed { uploaded_packs: 1, .. }));
    let reads_for_s2 = mem.full_read_count() - reads_before_s2;
    assert_eq!(
        reads_for_s2, 1,
        "S2 push should only read the 1 remote .ref and hit local disk cache for pack1.idx, got {reads_for_s2} reads"
    );

    {
        let recorded = stages.lock().unwrap();
        let pcts: Vec<u8> = recorded.iter().map(|(p, _)| *p).collect();
        assert!(
            pcts.len() >= 4 && pcts.windows(2).all(|w| w[0] <= w[1]),
            "sync progress stages must be monotonic and granular, got: {recorded:?}"
        );
    }

    // 3. 第三次推送 S3：此时远端已有 2 个历史 .idx，仍应全部命中本地缓存（同样只读 1 个 .ref）
    let _s3 = pc.commit(game_id, b"save-v3", SnapshotKind::Exit, "pc-main");
    let reads_before_s3 = mem.full_read_count();
    sync.sync_game_auto(game_id, "main").await.unwrap();
    assert_eq!(
        mem.full_read_count() - reads_before_s3,
        1,
        "S3 push must hit local disk cache for both historical .idx files"
    );
}
