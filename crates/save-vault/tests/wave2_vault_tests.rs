use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    CasObjectKind, CommitSnapshotRequest, ConflictMergeRequest, InMemoryRegistryBackend,
    ManifestFileEntry, ObjectStorageRef, RegValueKind, RegisterGameRequest, RegistryBackend,
    RegistryKeyNode, RegistryTree, RegistryValueItem, RetentionPolicy, SnapshotKind,
    SnapshotManifest, Vault, MANIFEST_FORMAT_VERSION,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn make_resolver(tmp: &TempDir) -> Arc<DefaultPathResolver> {
    Arc::new(DefaultPathResolver::new(
        MachinePathContext::default().with_root(PathVar::WinAppData, tmp.path().join("AppData/Roaming")),
    ))
}

fn simple_rule(game_id: &str) -> SaveRuleDocument {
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
    }
}

#[test]
fn prune_and_gc_preserves_conflict_merge_second_parent_ancestry() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/MergePrune");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "merge-prune".into(),
            display_name: "Merge Prune".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("merge-prune", simple_rule("merge-prune"))
        .unwrap();

    // Base S0 -> S1 (main) and S2 (alt branch, kept as branch tip so S2 survives GC)
    fs::write(game_dir.join("saves/slot.sav"), b"base").unwrap();
    let s0 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "merge-prune".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("s0".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    fs::write(game_dir.join("saves/slot.sav"), b"branch-a").unwrap();
    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "merge-prune".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("s1".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // Import remote branch tip S2 whose parent is S0, pinned on branch "alt"
    let m_s1 = vault.get_snapshot_manifest(&s1).unwrap();
    let s2 = vault
        .import_remote_snapshot_manifest(
            SnapshotManifest {
                format_version: MANIFEST_FORMAT_VERSION,
                game_id: "merge-prune".into(),
                parent_id: Some(s0.clone()),
                second_parent_id: None,
                branch_name: "alt".into(),
                kind: SnapshotKind::Manual,
                device_id: "pc-b".into(),
                created_at: m_s1.created_at + 1,
                files: m_s1.files.clone(),
                registries: vec![],
            },
            None,
        )
        .unwrap();
    vault.upsert_branch_tip("merge-prune", "alt", &s2, false).unwrap();

    // Create dual-parent ConflictMerge M (parent = S1, second_parent = S2) via real API, then advance main twice (C1, C2)
    let merge_id = vault
        .commit_conflict_merge_snapshot(ConflictMergeRequest {
            game_id: "merge-prune".into(),
            branch_name: "main".into(),
            parent_id: s1.clone(),
            second_parent_id: s2.clone(),
            content_source_snapshot_id: s1.clone(),
            device_id: "pc-a".into(),
            note: Some("merge-s1-s2".into()),
        })
        .unwrap()
        .snapshot_id;
    assert!(vault.is_ancestor(&s2, &merge_id).unwrap());

    fs::write(game_dir.join("saves/slot.sav"), b"after-merge-1").unwrap();
    let _c1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "merge-prune".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("c1".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;
    fs::write(game_dir.join("saves/slot.sav"), b"after-merge-2").unwrap();
    let c2 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "merge-prune".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("c2".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // Aggressive prune (keep only 1 formal snapshot per branch): second_parent ancestry (S2 -> C2) MUST survive!
    vault
        .prune_and_gc(RetentionPolicy {
            keep_versions_per_branch: 1,
            keep_autosaves_per_game: 1,
        })
        .unwrap();
    assert!(
        vault.is_ancestor(&s2, &c2).unwrap(),
        "prune_and_gc must preserve ConflictMerge second_parent_id ancestry so S2 remains an ancestor of C2"
    );
}

#[test]
fn scrub_verify_skips_non_tip_cloud_import_index_manifests_but_catches_bitrot() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/ScrubCloud");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "scrub-cloud".into(),
            display_name: "Scrub Cloud".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("scrub-cloud", simple_rule("scrub-cloud"))
        .unwrap();

    // 1. Metadata-only non-tip ancestor imported for DAG connectivity (CAS blob intentionally NOT downloaded)
    let missing_hash = blake3::hash(b"remote-only-old-blob").to_hex().to_string();
    let anc_id = vault
        .import_remote_snapshot_manifest(
            SnapshotManifest {
                format_version: MANIFEST_FORMAT_VERSION,
                game_id: "scrub-cloud".into(),
                parent_id: None,
                second_parent_id: None,
                branch_name: "main".into(),
                kind: SnapshotKind::CloudImport,
                device_id: "pc-remote".into(),
                created_at: 1_700_000_010,
                files: vec![ManifestFileEntry {
                    scope_id: "saves".into(),
                    scope_root_template: "<gameRoot>/saves".into(),
                    rel_path: "slot.sav".into(),
                    size: 20,
                    mtime_unix: 1_700_000_010,
                    content_hash: missing_hash.clone(),
                    storage: ObjectStorageRef::WholeFile {
                        object_hash: missing_hash,
                    },
                }],
                registries: vec![],
            },
            Some("cloud_import".to_string()),
        )
        .unwrap();

    // 2. Active tip manifest whose CAS blob IS present locally
    let tip_raw = b"present-tip-save";
    let tip_hash = blake3::hash(tip_raw).to_hex().to_string();
    let tip_zstd = zstd::encode_all(&tip_raw[..], 3).unwrap();
    vault
        .cas()
        .put_raw_compressed_verified(CasObjectKind::WholeFile, &tip_hash, &tip_zstd)
        .unwrap();
    let tip_id = vault
        .import_remote_snapshot_manifest(
            SnapshotManifest {
                format_version: MANIFEST_FORMAT_VERSION,
                game_id: "scrub-cloud".into(),
                parent_id: Some(anc_id),
                second_parent_id: None,
                branch_name: "main".into(),
                kind: SnapshotKind::CloudImport,
                device_id: "pc-remote".into(),
                created_at: 1_700_000_020,
                files: vec![ManifestFileEntry {
                    scope_id: "saves".into(),
                    scope_root_template: "<gameRoot>/saves".into(),
                    rel_path: "slot.sav".into(),
                    size: tip_raw.len() as u64,
                    mtime_unix: 1_700_000_020,
                    content_hash: tip_hash.clone(),
                    storage: ObjectStorageRef::WholeFile {
                        object_hash: tip_hash.clone(),
                    },
                }],
                registries: vec![],
            },
            Some("cloud_import".to_string()),
        )
        .unwrap();
    vault.upsert_branch_tip("scrub-cloud", "main", &tip_id, false).unwrap();

    // Clean scrub: non-tip metadata-only cloud_import ancestor must NOT false-alarm missing_objects
    let rep = vault.scrub_verify(Some("scrub-cloud")).unwrap();
    assert!(
        rep.missing_objects.is_empty() && rep.corrupted_objects.is_empty(),
        "non-tip cloud_import index manifest should not fail scrub: {rep:?}"
    );

    // Corrupt tip blob on disk -> scrub MUST detect real bitrot
    let blob_path = vault.cas().object_path(&tip_hash).unwrap();
    fs::write(&blob_path, b"corrupted-garbage-bytes").unwrap();
    let bad = vault.scrub_verify(Some("scrub-cloud")).unwrap();
    assert!(
        bad.corrupted_objects.iter().any(|h| h == &tip_hash),
        "scrub must still detect bitrot on present CAS objects: {bad:?}"
    );
}

#[test]
fn restore_clears_readonly_files_clean_switch_skips_pre_restore_and_reg_none_roundtrips() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/ReadOnlyGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "ro-game".into(),
            display_name: "RO Game".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault.set_active_rule("ro-game", simple_rule("ro-game")).unwrap();

    let slot = game_dir.join("saves/slot.sav");
    fs::write(&slot, b"v1-main").unwrap();
    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "ro-game".into(),
            kind: SnapshotKind::Manual,
            device_id: "dev-real".into(),
            note: Some("s1".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // Create alt branch while clean, switch to it using switch_branch_for_device -> should NOT emit duplicate PreRestore
    vault.create_branch("ro-game", "alt", Some(&s1)).unwrap();
    let count_before_switch = vault.list_snapshots("ro-game", Some("main"), 50).unwrap().len();
    let sw = vault
        .switch_branch_for_device("ro-game", "alt", "dev-real")
        .unwrap();
    assert_eq!(
        sw.pre_restore_snapshot_id, s1,
        "clean switch_branch should reuse current head instead of creating a duplicate PreRestore snapshot"
    );
    assert_eq!(
        vault.list_snapshots("ro-game", Some("main"), 50).unwrap().len(),
        count_before_switch
    );

    // Modify save on alt branch and set read-only flag on disk -> restore s1 MUST clear readonly & overwrite!
    fs::write(&slot, b"v2-readonly-dirty").unwrap();
    let mut perms = fs::metadata(&slot).unwrap().permissions();
    perms.set_readonly(true);
    fs::set_permissions(&slot, perms).unwrap();

    let restored = vault
        .restore_snapshot_for_device("ro-game", &s1, "dev-real")
        .unwrap();
    assert_eq!(fs::read(&slot).unwrap(), b"v1-main");
    let pre_manifest = vault
        .get_snapshot_manifest(&restored.pre_restore_snapshot_id)
        .unwrap();
    assert_eq!(pre_manifest.device_id, "dev-real");

    // Registry P1-9: RegValueKind::None round-trip & target: None cleanup
    let reg = InMemoryRegistryBackend::new();
    let reg_rule = RegistryScopeRule {
        id: "r1".into(),
        root: r"<hkcu>\Software\TestStudio\NoneGame".into(),
        include_values: vec![],
        exclude_values: vec![],
        exclude_subkeys: vec![],
    };
    let tree = RegistryTree {
        root_subkey: r"Software\TestStudio\NoneGame".into(),
        keys: vec![RegistryKeyNode {
            subkey_rel: String::new(),
            values: vec![RegistryValueItem {
                name: "Marker".into(),
                value_type: RegValueKind::None,
                raw_bytes: vec![0xDE, 0xAD],
            }],
        }],
    };
    reg.restore_subtree(r"Software\TestStudio\NoneGame", Some(&tree), &reg_rule)
        .unwrap();
    let captured = reg
        .capture_subtree(r"Software\TestStudio\NoneGame", &reg_rule)
        .unwrap()
        .expect("captured tree");
    assert_eq!(captured.keys[0].values[0].value_type, RegValueKind::None);
    assert_eq!(captured.keys[0].values[0].raw_bytes, vec![0xDE, 0xAD]);

    reg.restore_subtree(r"Software\TestStudio\NoneGame", None, &reg_rule)
        .unwrap();
    assert!(reg
        .capture_subtree(r"Software\TestStudio\NoneGame", &reg_rule)
        .unwrap()
        .is_none());
}

#[test]
fn restore_reconciles_tyrano_save_hash_for_migrated_or_cross_machine_snapshots() {
    let tmp = TempDir::new().unwrap();
    let game_dir = tmp.path().join("lovelymoment");
    fs::create_dir_all(&game_dir).unwrap();
    let sav_path = game_dir.join("tyranoproject_tyrano_data.sav");

    // 1. 迁移前/旧电脑快照：hash 为旧目录键 ABo7Mh4hmDjLZsXm，存档内容为 old_slot
    let old_sav = "%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22ABo7Mh4hmDjLZsXm%22%2C%22data%22%3A%5B%7B%22title%22%3A%22old_slot%22%7D%5D%7D";
    fs::write(&sav_path, old_sav).unwrap();

    let resolver = make_resolver(&tmp);
    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "tyrano-test".into(),
            display_name: "TyranoTest".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "tyrano-test",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "tyrano-test".into(),
                source: RuleSource::EnginePlugin,
                confidence: 88,
                steam_id_format: None,
                scopes: vec![ScopeRule::File(FileScopeRule {
                    id: "portable-root-saves-1".into(),
                    root: "<gameRoot>".into(),
                    policy: FileScopePolicy::IncludeGlobs,
                    include: vec!["*.sav".into()],
                    exclude: vec![],
                    max_file_bytes: 64 * 1024 * 1024,
                    max_file_count: 1000,
                })],
                notes: vec![],
            },
        )
        .unwrap();

    let s_old = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "tyrano-test".into(),
            kind: SnapshotKind::PreLaunch,
            device_id: "pc-a".into(),
            note: Some("pre_launch old hash".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // 2. 新目录首次运行后 Tyrano 将 hash 重签为本机键 bj6ZI5SDeUNi29x5，并写入 new_slot
    let new_sav = "%7B%22kind%22%3A%22save%22%2C%22hash%22%3A%22bj6ZI5SDeUNi29x5%22%2C%22data%22%3A%5B%7B%22title%22%3A%22new_slot%22%7D%5D%7D";
    fs::write(&sav_path, new_sav).unwrap();
    let _s_new = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "tyrano-test".into(),
            kind: SnapshotKind::Exit,
            device_id: "pc-b".into(),
            note: Some("post-migration".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // 3. 恢复旧快照 s_old：必须完整恢复 old_slot，同时自动对齐本机 hash bj6ZI5SDeUNi29x5，避免 save_file_violation
    vault
        .restore_snapshot_for_device("tyrano-test", &s_old, "pc-b")
        .unwrap();
    let restored_text = fs::read_to_string(&sav_path).unwrap();
    assert!(restored_text.contains("old_slot"), "save payload must be restored from s_old");
    assert!(
        restored_text.contains("%22hash%22%3A%22bj6ZI5SDeUNi29x5%22"),
        "local Tyrano hash must be preserved to prevent save_file_violation, got: {restored_text}"
    );
}

#[test]
fn fresh_install_restore_skips_partial_pre_restore_when_remaining_scope_matches_target_but_protects_dirty_edits() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let vault = Vault::open(tmp.path().join("vault"), resolver).unwrap();

    let game_dir = tmp.path().join("Games/DualScopeGame");
    let appdata_dir = tmp.path().join("AppData/Roaming/Studio/DualScopeGame");
    fs::create_dir_all(game_dir.join("save")).unwrap();
    fs::create_dir_all(&appdata_dir).unwrap();
    fs::write(game_dir.join("Game.exe"), b"MZ").unwrap();
    fs::write(game_dir.join("save/slot1.sav"), b"in-game-root-save-v1").unwrap();
    fs::write(appdata_dir.join("profile.dat"), b"appdata-profile-v1").unwrap();

    vault
        .register_game(RegisterGameRequest {
            game_id: "dual-scope".into(),
            display_name: "Dual Scope Game".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::ManagedBody,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "dual-scope",
            SaveRuleDocument {
                schema_version: RULE_SCHEMA_VERSION,
                game_id: "dual-scope".into(),
                source: RuleSource::EnginePlugin,
                confidence: 90,
                steam_id_format: None,
                scopes: vec![
                    ScopeRule::File(FileScopeRule {
                        id: "game-save".into(),
                        root: "<gameRoot>/save".into(),
                        policy: FileScopePolicy::WholeSubtree,
                        include: vec![],
                        exclude: vec![],
                        max_file_bytes: 64 * 1024 * 1024,
                        max_file_count: 1000,
                    }),
                    ScopeRule::File(FileScopeRule {
                        id: "appdata-profile".into(),
                        root: "<winAppData>/Studio/DualScopeGame".into(),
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

    let snap_v1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "dual-scope".into(),
            kind: SnapshotKind::Manual,
            device_id: "pc-a".into(),
            note: Some("baseline".into()),
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap()
        .snapshot_id;

    // 1. 模拟卸载重装纯净本体：<gameRoot>/save 被清空，但 AppData 里的 profile.dat 仍保留且内容与 snap_v1 完全一致
    fs::remove_dir_all(game_dir.join("save")).unwrap();
    let rep_clean = vault
        .restore_snapshot_for_fresh_install("dual-scope", &snap_v1, "pc-a")
        .unwrap();
    assert!(
        rep_clean.pre_restore_snapshot_id.is_empty(),
        "residual unchanged scope is a strict subset of target and must not pollute timeline with partial pre_restore"
    );
    assert_eq!(
        vault.list_snapshots("dual-scope", None, 20).unwrap().len(),
        1
    );
    assert_eq!(
        fs::read(game_dir.join("save/slot1.sav")).unwrap(),
        b"in-game-root-save-v1"
    );

    // 2. 若残余的 AppData 作用域存在本地未保存的新改动，则必须严格创建 pre_restore 保护快照，绝不静默覆盖
    fs::remove_dir_all(game_dir.join("save")).unwrap();
    fs::write(appdata_dir.join("profile.dat"), b"unsaved-local-edit").unwrap();
    let rep_dirty = vault
        .restore_snapshot_for_fresh_install("dual-scope", &snap_v1, "pc-a")
        .unwrap();
    assert!(
        !rep_dirty.pre_restore_snapshot_id.is_empty(),
        "unsaved local edits in remaining scope must trigger pre_restore safety snapshot"
    );
    assert_eq!(
        vault.list_snapshots("dual-scope", None, 20).unwrap().len(),
        2
    );
    assert_eq!(
        fs::read(appdata_dir.join("profile.dat")).unwrap(),
        b"appdata-profile-v1"
    );

    // 3. 验证 latest_snapshot_timestamps 反映真实快照时间，改名不干扰最近活跃时间
    let snap_ts_before = vault
        .latest_snapshot_timestamps()
        .unwrap()
        .get("dual-scope")
        .copied()
        .unwrap();
    vault.rename_game("dual-scope", "Dual Scope Renamed").unwrap();
    let snap_ts_after = vault
        .latest_snapshot_timestamps()
        .unwrap()
        .get("dual-scope")
        .copied()
        .unwrap();
    assert_eq!(snap_ts_before, snap_ts_after);
}
