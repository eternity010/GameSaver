use gamesaver_rule_engine::{
    DefaultPathResolver, FileScopePolicy, FileScopeRule, MachinePathContext, PathVar,
    PlatformSource, RegistryScopeRule, RuleSource, SaveRuleDocument, ScopeRule,
    RULE_SCHEMA_VERSION,
};
use gamesaver_save_vault::{
    CommitSnapshotRequest, InMemoryRegistryBackend, ObjectStorageRef, RegValueKind,
    RegisterGameRequest, RegistryValueItem, RetentionPolicy, SnapshotKind, Vault, VaultError,
    INLINE_WHOLE_FILE_MAX,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn make_resolver(tmp: &TempDir) -> Arc<DefaultPathResolver> {
    let ctx = MachinePathContext::default()
        .with_root(PathVar::WinAppData, tmp.path().join("AppData/Roaming"))
        .with_root(
            PathVar::WinLocalAppDataLow,
            tmp.path().join("AppData/LocalLow"),
        );
    Arc::new(DefaultPathResolver::new(ctx))
}

fn make_rule(game_id: &str, include_reg: Option<&str>) -> SaveRuleDocument {
    let mut scopes = vec![ScopeRule::File(FileScopeRule {
        id: "main-saves".to_string(),
        root: "<gameRoot>/saves".to_string(),
        policy: FileScopePolicy::WholeSubtree,
        include: Vec::new(),
        exclude: vec!["**/*.log".to_string()],
        max_file_bytes: 64 * 1024 * 1024,
        max_file_count: 2_000,
    })];
    if let Some(reg_root) = include_reg {
        scopes.push(ScopeRule::Registry(RegistryScopeRule {
            id: "player-prefs".to_string(),
            root: reg_root.to_string(),
            include_values: Vec::new(),
            exclude_values: vec!["Screenmanager *".to_string()],
            exclude_subkeys: Vec::new(),
        }));
    }
    SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: game_id.to_string(),
        source: RuleSource::UserManual,
        confidence: 100,
        steam_id_format: None,
        scopes,
        notes: Vec::new(),
    }
}

#[test]
fn hybrid_cas_fastcdc_deduplicates_large_save_partial_edit_and_restores_exact_bytes() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/StrategyBig");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "strategy-big".to_string(),
            display_name: "Strategy Big".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("strategy-big", make_rule("strategy-big", None))
        .unwrap();

    // 构造 6.5 MiB 伪随机不可高倍压缩的大单体存档（> 4 MiB 自动切入 FastCDC）
    let mut big_data = vec![0u8; (INLINE_WHOLE_FILE_MAX as usize) + 2_600_000];
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    for chunk in big_data.chunks_mut(8) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        let n = chunk.len();
        chunk.copy_from_slice(&bytes[..n]);
    }
    let save_path = game_dir.join("saves/campaign.sav");
    fs::write(&save_path, &big_data).unwrap();

    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "strategy-big".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: Some("turn 10".to_string()),
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .expect("s1 committed");

    let m1 = vault.get_snapshot_manifest(&s1.snapshot_id).unwrap();
    assert!(matches!(
        m1.files[0].storage,
        ObjectStorageRef::Chunked { chunk_count, .. } if chunk_count >= 2
    ));

    // 无变化提交应直接去重跳过
    let skipped = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "strategy-big".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: None,
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap();
    assert!(skipped.is_none());

    // 仅局部改写 64 字节，验证 FastCDC 复用绝大多数旧块，增量存储远小于原始 6.5 MiB
    let mut edited = big_data.clone();
    for b in &mut edited[100_000..100_064] {
        *b ^= 0xFF;
    }
    fs::write(&save_path, &edited).unwrap();
    let s2 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "strategy-big".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: Some("turn 11".to_string()),
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .expect("s2 committed");
    assert!(
        s2.stored_bytes < s1.stored_bytes / 2,
        "FastCDC partial edit stored_bytes={} should be much smaller than initial {}",
        s2.stored_bytes,
        s1.stored_bytes
    );

    // 原子回滚到 s1，校验 6.5 MiB 字节逐位还原
    let report = vault.restore_snapshot("strategy-big", &s1.snapshot_id).unwrap();
    assert_eq!(report.files_written, 1);
    assert_eq!(fs::read(&save_path).unwrap(), big_data);
    assert!(vault.scrub_verify(Some("strategy-big")).unwrap().is_healthy());
}

#[test]
fn multi_branch_registry_snapshot_atomic_restore_and_bitrot_protection() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/BranchRPG");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    // 使用可共享句柄的内存注册表后端验证全部排除语义
    struct SharedMemReg(Arc<InMemoryRegistryBackend>);
    impl gamesaver_save_vault::RegistryBackend for SharedMemReg {
        fn capture_subtree(
            &self,
            subkey: &str,
            rule: &RegistryScopeRule,
        ) -> Result<Option<gamesaver_save_vault::RegistryTree>, VaultError> {
            self.0.capture_subtree(subkey, rule)
        }
        fn restore_subtree(
            &self,
            subkey: &str,
            target: Option<&gamesaver_save_vault::RegistryTree>,
            rule: &RegistryScopeRule,
        ) -> Result<(), VaultError> {
            self.0.restore_subtree(subkey, target, rule)
        }
    }

    let mem_reg = Arc::new(InMemoryRegistryBackend::new());
    let reg_subkey = "Software\\IndieCo\\BranchRPG";
    mem_reg.set_value(
        reg_subkey,
        RegistryValueItem {
            name: "Chapter".to_string(),
            value_type: RegValueKind::Dword,
            raw_bytes: 1u32.to_le_bytes().to_vec(),
        },
    );
    mem_reg.set_value(
        reg_subkey,
        RegistryValueItem {
            name: "Screenmanager Resolution Width".to_string(),
            value_type: RegValueKind::Dword,
            raw_bytes: 2560u32.to_le_bytes().to_vec(),
        },
    );

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(SharedMemReg(mem_reg.clone())),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "branch-rpg".to_string(),
            display_name: "Branch RPG".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "BranchRPG.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "branch-rpg",
            make_rule("branch-rpg", Some("<hkcu>\\Software\\IndieCo\\BranchRPG")),
        )
        .unwrap();

    fs::write(game_dir.join("saves/slot1.sav"), b"main-ending-v1").unwrap();
    fs::write(game_dir.join("saves/debug.log"), b"must-never-be-deleted").unwrap();

    let main_s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "branch-rpg".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: Some("main ch1".to_string()),
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .unwrap();

    // 创建 ng-plus 分支并切换过去推进不同剧情 + 新增文件 + 修改注册表 + 修改本机分辨率
    vault.create_branch("branch-rpg", "ng-plus", None).unwrap();
    vault.switch_branch("branch-rpg", "ng-plus").unwrap();
    fs::write(game_dir.join("saves/slot1.sav"), b"ng-plus-route").unwrap();
    fs::write(game_dir.join("saves/extra_ng.sav"), b"ng-only-file").unwrap();
    mem_reg.set_value(
        reg_subkey,
        RegistryValueItem {
            name: "Chapter".to_string(),
            value_type: RegValueKind::Dword,
            raw_bytes: 9u32.to_le_bytes().to_vec(),
        },
    );
    mem_reg.set_value(
        reg_subkey,
        RegistryValueItem {
            name: "Screenmanager Resolution Width".to_string(),
            value_type: RegValueKind::Dword,
            raw_bytes: 3840u32.to_le_bytes().to_vec(),
        },
    );

    let diff = vault.inspect_workspace_diff("branch-rpg").unwrap();
    assert!(diff.has_changes);
    assert_eq!(diff.diff.added_files, vec!["main-saves:extra_ng.sav"]);
    assert_eq!(diff.diff.modified_files, vec!["main-saves:slot1.sav"]);
    assert_eq!(diff.diff.changed_registries, vec!["player-prefs"]);

    let _ng_s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "branch-rpg".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: Some("ng ch9".to_string()),
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .unwrap();

    // 切回 main 分支：
    // 1) slot1.sav 恢复为 main-ending-v1
    // 2) extra_ng.sav 被安全清除
    // 3) debug.log（排除项）完好无损
    // 4) 注册表 Chapter 回到 1，但被排除的 Screenmanager Resolution Width 保持 3840！
    let sw = vault.switch_branch("branch-rpg", "main").unwrap();
    assert_eq!(sw.active_branch, "main");
    assert_eq!(sw.files_removed, 1);
    assert_eq!(fs::read(game_dir.join("saves/slot1.sav")).unwrap(), b"main-ending-v1");
    assert!(!game_dir.join("saves/extra_ng.sav").exists());
    assert!(game_dir.join("saves/debug.log").exists());
    assert_eq!(
        mem_reg.get_value(reg_subkey, "Chapter").unwrap().raw_bytes,
        1u32.to_le_bytes()
    );
    assert_eq!(
        mem_reg
            .get_value(reg_subkey, "Screenmanager Resolution Width")
            .unwrap()
            .raw_bytes,
        3840u32.to_le_bytes()
    );

    // 比特翻转保护测试：人为破坏 main_s1 的 CAS 对象 -> 恢复必须在 staging 阶段中止，且工作区零污染
    let m1 = vault.get_snapshot_manifest(&main_s1.snapshot_id).unwrap();
    let ObjectStorageRef::WholeFile { object_hash } = &m1.files[0].storage else {
        panic!("expected whole file");
    };
    let obj_path = vault.cas().object_path(object_hash).unwrap();
    fs::write(&obj_path, b"corrupted-zstd-bytes").unwrap();

    fs::write(game_dir.join("saves/slot1.sav"), b"live-precious-progress").unwrap();
    let restore_err = vault.restore_snapshot("branch-rpg", &main_s1.snapshot_id);
    assert!(matches!(restore_err, Err(VaultError::CorruptedCasObject { .. })));
    assert_eq!(
        fs::read(game_dir.join("saves/slot1.sav")).unwrap(),
        b"live-precious-progress"
    );

    let scrub = vault.scrub_verify(Some("branch-rpg")).unwrap();
    assert!(!scrub.is_healthy());
    assert!(scrub.corrupted_objects.contains(object_hash));
}

#[test]
fn prune_and_gc_reclaims_unreferenced_objects_while_protecting_head_tips_and_pinned() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/GcGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "gc-game".to_string(),
            display_name: "GC Game".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "GcGame.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("gc-game", make_rule("gc-game", None))
        .unwrap();

    // 连续制造 4 个 autosave + 3 个 exit 快照（其中第 1 个 pinned=true）
    let mut hashes = Vec::new();
    for i in 0..4 {
        let payload = format!("autosave-payload-unique-{i}");
        fs::write(game_dir.join("saves/slot.sav"), payload.as_bytes()).unwrap();
        let s = vault
            .commit_snapshot(CommitSnapshotRequest {
                game_id: "gc-game".to_string(),
                kind: SnapshotKind::Autosave,
                device_id: "pc-a".to_string(),
                note: None,
                skip_if_unchanged: false,
                pinned: false,
            })
            .unwrap()
            .unwrap();
        hashes.push(s.snapshot_id);
    }
    let pinned_s = {
        fs::write(game_dir.join("saves/slot.sav"), b"pinned-milestone").unwrap();
        vault
            .commit_snapshot(CommitSnapshotRequest {
                game_id: "gc-game".to_string(),
                kind: SnapshotKind::Manual,
                device_id: "pc-a".to_string(),
                note: Some("boss".to_string()),
                skip_if_unchanged: false,
                pinned: true,
            })
            .unwrap()
            .unwrap()
    };
    fs::write(game_dir.join("saves/slot.sav"), b"exit-v2").unwrap();
    let _exit2 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "gc-game".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap();
    fs::write(game_dir.join("saves/slot.sav"), b"exit-v3-latest").unwrap();
    let exit3 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "gc-game".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc-a".to_string(),
            note: None,
            skip_if_unchanged: false,
            pinned: false,
        })
        .unwrap()
        .unwrap();

    let gc = vault
        .prune_and_gc(RetentionPolicy {
            keep_versions_per_branch: 0,
            keep_autosaves_per_game: 1,
        })
        .unwrap();
    assert!(gc.pruned_snapshots >= 4);
    assert!(gc.removed_cas_objects >= 4);

    // pinned + head/tip 必然存活，且剩余库 100% 健康无悬空引用
    assert!(vault.get_snapshot_manifest(&pinned_s.snapshot_id).is_ok());
    assert!(vault.get_snapshot_manifest(&exit3.snapshot_id).is_ok());
    assert!(vault.scrub_verify(Some("gc-game")).unwrap().is_healthy());
}

#[cfg(windows)]
#[test]
fn real_windows_hkcu_registry_snapshot_and_differential_restore_roundtrip() {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    struct CleanupKey(String);
    impl Drop for CleanupKey {
        fn drop(&mut self) {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let _ = hkcu.delete_subkey_all(&self.0);
        }
    }

    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/WinRegGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    let unique = uuid::Uuid::new_v4().to_string();
    let test_subkey = format!("Software\\GameSaverNextV2Test\\{unique}");
    let _guard = CleanupKey(test_subkey.clone());

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu.create_subkey(&test_subkey).unwrap();
    key.set_value("ProgressLevel", &7u32).unwrap();
    key.set_value("PlayerName", &"Hero").unwrap();
    key.set_value("Screenmanager Resolution Height", &1440u32)
        .unwrap();

    let vault = Vault::open(tmp.path().join("vault"), resolver).unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "win-reg-game".to_string(),
            display_name: "WinReg Game".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule(
            "win-reg-game",
            make_rule("win-reg-game", Some(&format!("<hkcu>\\{test_subkey}"))),
        )
        .unwrap();

    fs::write(game_dir.join("saves/slot.sav"), b"v1").unwrap();
    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "win-reg-game".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "win-host".to_string(),
            note: None,
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .unwrap();
    assert_eq!(s1.registry_count, 1);

    // 模拟游玩后进度推进 + 写入脏键 + 修改显示器高度（被 exclude_values 保护）
    key.set_value("ProgressLevel", &42u32).unwrap();
    key.set_value("TransientFlag", &1u32).unwrap();
    key.set_value("Screenmanager Resolution Height", &2160u32)
        .unwrap();

    vault.restore_snapshot("win-reg-game", &s1.snapshot_id).unwrap();

    let level: u32 = key.get_value("ProgressLevel").unwrap();
    let name: String = key.get_value("PlayerName").unwrap();
    let screen_h: u32 = key.get_value("Screenmanager Resolution Height").unwrap();
    let transient: Result<u32, _> = key.get_value("TransientFlag");
    assert_eq!(level, 7);
    assert_eq!(name, "Hero");
    assert_eq!(screen_h, 2160, "excluded Screenmanager value must be preserved");
    assert!(transient.is_err(), "dirty key absent in s1 must be cleaned");
}

#[test]
fn explicit_files_circuit_breaker_and_staging_crash_recovery() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/BoundedGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "bounded".to_string(),
            display_name: "Bounded".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    // 1. ExplicitFiles 仅保护清单内文件，且验证单文件字节熔断
    let rule = SaveRuleDocument {
        schema_version: RULE_SCHEMA_VERSION,
        game_id: "bounded".to_string(),
        source: RuleSource::UserManual,
        confidence: 100,
        steam_id_format: None,
        scopes: vec![ScopeRule::File(FileScopeRule {
            id: "explicit".to_string(),
            root: "<gameRoot>/saves".to_string(),
            policy: FileScopePolicy::ExplicitFiles,
            include: vec!["slot1.sav".to_string()],
            exclude: Vec::new(),
            max_file_bytes: 1024,
            max_file_count: 10,
        })],
        notes: Vec::new(),
    };
    vault.set_active_rule("bounded", rule).unwrap();

    fs::write(game_dir.join("saves/slot1.sav"), b"ok-small").unwrap();
    fs::write(game_dir.join("saves/unlisted.sav"), b"should-be-ignored").unwrap();
    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "bounded".to_string(),
            kind: SnapshotKind::Manual,
            device_id: "pc".to_string(),
            note: None,
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .unwrap();
    assert_eq!(s1.file_count, 1);

    // 超过 1024 字节单文件熔断上限
    fs::write(game_dir.join("saves/slot1.sav"), vec![0xAB; 2048]).unwrap();
    let err = vault.commit_snapshot(CommitSnapshotRequest {
        game_id: "bounded".to_string(),
        kind: SnapshotKind::Manual,
        device_id: "pc".to_string(),
        note: None,
        skip_if_unchanged: true,
        pinned: false,
    });
    assert!(matches!(err, Err(VaultError::ScopeCircuitBreaker { .. })));

    // 2. 模拟崩溃遗留 staging 孤儿目录，recover_incomplete_operations 应清扫干净
    let orphan_stage = tmp.path().join("vault/staging/crashed-op");
    fs::create_dir_all(&orphan_stage).unwrap();
    fs::write(orphan_stage.join("half.tmp"), b"orphan").unwrap();
    vault.recover_incomplete_operations().unwrap();
    assert!(!orphan_stage.exists());
}

#[cfg(windows)]
#[test]
fn restore_rolls_back_already_written_files_when_later_file_is_exclusively_locked() {
    use std::os::windows::fs::OpenOptionsExt;

    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/LockRollback");
    fs::create_dir_all(game_dir.join("saves")).unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "lock-rb".to_string(),
            display_name: "Lock Rollback".to_string(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("lock-rb", make_rule("lock-rb", None))
        .unwrap();

    // 快照 s1：a.sav=v1, z.sav=v1
    fs::write(game_dir.join("saves/a.sav"), b"a-v1").unwrap();
    fs::write(game_dir.join("saves/z.sav"), b"z-v1").unwrap();
    let s1 = vault
        .commit_snapshot(CommitSnapshotRequest {
            game_id: "lock-rb".to_string(),
            kind: SnapshotKind::Exit,
            device_id: "pc".to_string(),
            note: None,
            skip_if_unchanged: true,
            pinned: false,
        })
        .unwrap()
        .unwrap();

    // 当前工作区推进到 v2：a.sav=v2, z.sav=v2
    fs::write(game_dir.join("saves/a.sav"), b"a-v2-live").unwrap();
    fs::write(game_dir.join("saves/z.sav"), b"z-v2-live").unwrap();

    // 以 Windows FILE_SHARE_READ (1) 锁定 z.sav：允许 Step 2 pre_restore 读取，但阻断 Step 5 覆写替换
    let _read_only_lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(game_dir.join("saves/z.sav"))
        .unwrap();

    // 恢复 s1 时，a.sav 会先被替换为 a-v1，接着写 z.sav 触发锁失败 -> 必须自动把 a.sav 回滚回 a-v2-live！
    let res = vault.restore_snapshot("lock-rb", &s1.snapshot_id);
    assert!(matches!(res, Err(VaultError::RestoreFailed { .. })));
    drop(_read_only_lock);

    assert_eq!(
        fs::read(game_dir.join("saves/a.sav")).unwrap(),
        b"a-v2-live",
        "already-written file a.sav must be rolled back to pre_restore state"
    );
    assert_eq!(
        fs::read(game_dir.join("saves/z.sav")).unwrap(),
        b"z-v2-live"
    );
}

#[test]
fn delete_sync_remote_cascades_sync_refs_cleanly() {
    use gamesaver_save_vault::SyncRemoteRecord;

    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();

    let game_dir = tmp.path().join("Games/DemoGame");
    fs::create_dir_all(&game_dir).unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "demo-game".into(),
            display_name: "Demo Game".into(),
            install_root: game_dir,
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "r1".into(),
            name: "Baidu".into(),
            driver: "baidu".into(),
            config_encrypted: vec![1, 2, 3],
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    vault
        .upsert_sync_ref("r1", "baidu", false, "demo-game", "main", Some("snap-1"))
        .unwrap();
    assert_eq!(vault.list_sync_remotes().unwrap().len(), 1);
    let refs = vault.list_sync_refs_for_game("demo-game", "main").unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].remote_name, "Baidu");
    assert_eq!(refs[0].remote_driver, "baidu");
    assert_eq!(refs[0].remote_tip_id.as_deref(), Some("snap-1"));

    vault.delete_sync_remote("r1").unwrap();
    assert!(vault.list_sync_remotes().unwrap().is_empty());
    assert!(vault.list_sync_refs_for_game("demo-game", "main").unwrap().is_empty());
}

#[test]
fn cas_import_pin_protects_inflight_objects_from_prune_and_gc() {
    use gamesaver_save_vault::CasObjectKind;

    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();

    let raw = b"inflight-cloud-object-payload";
    let expected_hash = blake3::hash(raw).to_hex().to_string();
    let zstd_payload = zstd::encode_all(&raw[..], 3).unwrap();

    // 在途导入对象尚未被任何本地快照引用，但受 CasImportPin 保护，并发 GC 绝不可误删
    let mut pin = vault.begin_cas_import_pin();
    vault
        .put_cas_object_pinned(&mut pin, CasObjectKind::WholeFile, &expected_hash, &zstd_payload)
        .unwrap();
    assert!(vault.cas().exists(&expected_hash));

    let gc_while_pinned = vault.prune_and_gc(RetentionPolicy::default()).unwrap();
    assert_eq!(gc_while_pinned.removed_cas_objects, 0);
    assert!(
        vault.cas().exists(&expected_hash),
        "pinned inflight CAS object must survive concurrent prune_and_gc"
    );

    // 释放钉选句柄后，未被引用的孤儿对象应被下次 GC 正常回收
    drop(pin);
    let gc_after_drop = vault.prune_and_gc(RetentionPolicy::default()).unwrap();
    assert_eq!(gc_after_drop.removed_cas_objects, 1);
    assert!(!vault.cas().exists(&expected_hash));
}

#[test]
fn restore_snapshot_rejects_path_traversal_and_untrusted_root_template() {
    use gamesaver_save_vault::{
        CasObjectKind, ManifestFileEntry, ObjectStorageRef, SnapshotManifest,
        MANIFEST_FORMAT_VERSION,
    };

    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_dir = tmp.path().join("Games/SafeGame");
    fs::create_dir_all(game_dir.join("saves")).unwrap();
    fs::write(game_dir.join("saves/legit.sav"), b"legit").unwrap();

    let vault = Vault::open_with_registry(
        tmp.path().join("vault"),
        resolver,
        Box::new(InMemoryRegistryBackend::new()),
    )
    .unwrap();
    vault
        .register_game(RegisterGameRequest {
            game_id: "safe-game".into(),
            display_name: "Safe Game".into(),
            install_root: game_dir.clone(),
            executable_rel: "Game.exe".into(),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    vault
        .set_active_rule("safe-game", make_rule("safe-game", None))
        .unwrap();

    let payload = b"evil-payload";
    let hash = blake3::hash(payload).to_hex().to_string();
    let zstd = zstd::encode_all(&payload[..], 3).unwrap();
    vault
        .cas()
        .put_raw_compressed_verified(CasObjectKind::WholeFile, &hash, &zstd)
        .unwrap();

    // 1. 构造含 `../` 路径穿越的恶意远程快照清单 -> restore 必须拦截且绝不写出目标外文件
    let traversal_manifest = SnapshotManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        game_id: "safe-game".into(),
        parent_id: None,
        second_parent_id: None,
        branch_name: "main".into(),
        kind: SnapshotKind::Manual,
        device_id: "attacker".into(),
        created_at: 1_700_000_001,
        files: vec![ManifestFileEntry {
            scope_id: "main".into(),
            scope_root_template: "<gameRoot>/saves".into(),
            rel_path: "../../escaped.txt".into(),
            size: payload.len() as u64,
            mtime_unix: 1_700_000_001,
            content_hash: hash.clone(),
            storage: ObjectStorageRef::WholeFile {
                object_hash: hash.clone(),
            },
        }],
        registries: vec![],
    };
    let bad_sid = vault
        .import_remote_snapshot_manifest(traversal_manifest, None)
        .unwrap();
    let err = vault.restore_snapshot("safe-game", &bad_sid).unwrap_err();
    assert!(matches!(err, VaultError::RuleEngine(_)));
    assert!(!tmp.path().join("Games/escaped.txt").exists());

    // 2. 构造不在当前规则内且使用原始绝对路径的恶意 scope_root_template -> 必须拦截
    let escaped_dir = tmp.path().join("OutsideRoot");
    fs::create_dir_all(&escaped_dir).unwrap();
    let untrusted_root_manifest = SnapshotManifest {
        format_version: MANIFEST_FORMAT_VERSION,
        game_id: "safe-game".into(),
        parent_id: None,
        second_parent_id: None,
        branch_name: "main".into(),
        kind: SnapshotKind::Manual,
        device_id: "attacker".into(),
        created_at: 1_700_000_002,
        files: vec![ManifestFileEntry {
            scope_id: "rogue-scope".into(),
            scope_root_template: escaped_dir.to_string_lossy().into_owned(),
            rel_path: "pwned.sav".into(),
            size: payload.len() as u64,
            mtime_unix: 1_700_000_002,
            content_hash: hash.clone(),
            storage: ObjectStorageRef::WholeFile {
                object_hash: hash,
            },
        }],
        registries: vec![],
    };
    let bad_root_sid = vault
        .import_remote_snapshot_manifest(untrusted_root_manifest, None)
        .unwrap();
    let root_err = vault.restore_snapshot("safe-game", &bad_root_sid).unwrap_err();
    assert!(matches!(root_err, VaultError::RestoreFailed { .. }));
    assert!(!escaped_dir.join("pwned.sav").exists());
}
