use gamesaver_ipc_proto::{FileSemanticOp, NormalizedFileEvent};
use gamesaver_rule_engine::plugins::parse_unity_company_product;
use gamesaver_rule_engine::{
    derive_game_identity, inspect_single_game_dir, score_learning_session, DefaultPathResolver,
    FileScopePolicy, GameProbeInput, IdentityProbeInput, LearningTraceSession, MachinePathContext,
    PathResolver, PathVar, PlatformSource, RecognitionEngine, RecognitionTier, RuleEngineError,
    ScopeRule,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn make_resolver(root: &TempDir) -> Arc<DefaultPathResolver> {
    let ctx = MachinePathContext::default()
        .with_root(PathVar::WinAppData, root.path().join("AppData/Roaming"))
        .with_root(PathVar::WinLocalAppData, root.path().join("AppData/Local"))
        .with_root(
            PathVar::WinLocalAppDataLow,
            root.path().join("AppData/LocalLow"),
        );
    Arc::new(DefaultPathResolver::new(ctx))
}

#[test]
fn unity_games_automatically_include_relative_gamesave_and_data_savedata_dirs() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 1. 尸姬之梦模式：Unity 引擎 + <gameRoot>/GameSave/savefile.savedata
    let zombie_dir = tmp.path().join("Games/DreamOfLadyZombie");
    fs::create_dir_all(zombie_dir.join("DreamOfLadyZombie_Data")).unwrap();
    fs::create_dir_all(zombie_dir.join("GameSave")).unwrap();
    fs::write(zombie_dir.join("DreamOfLadyZombie.exe"), b"MZ").unwrap();
    fs::write(zombie_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        zombie_dir.join("DreamOfLadyZombie_Data/globalgamemanagers"),
        b"companyName=ZombieStudio\nproductName=DreamOfLadyZombie\n",
    )
    .unwrap();
    fs::write(zombie_dir.join("GameSave/savefile.savedata"), b"progress-data").unwrap();

    let out = engine
        .probe(&GameProbeInput {
            game_id: "dream-of-lady-zombie".into(),
            install_root: zombie_dir,
            executable_rel: "DreamOfLadyZombie.exe".into(),
            display_name: Some("尸姬之梦".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(out.tier, RecognitionTier::L1EnginePlugin);
    assert!(out.direct_activate);
    let rule = out.rule.unwrap();
    assert!(
        rule.scopes.iter().any(|s| matches!(
            s,
            ScopeRule::File(f) if f.root == "<gameRoot>/GameSave" && f.policy == FileScopePolicy::WholeSubtree
        )),
        "Unity 游戏根目录下的 GameSave 必须自动并入受保护规则：{:?}",
        rule.scopes
    );

    // 2. 理想的家里蹲生活模式：Unity <gameRoot>/*_Data/SaveData
    let riso_dir = tmp.path().join("Games/Risohiki");
    fs::create_dir_all(riso_dir.join("risohiki_Data/SaveData/saveslot1")).unwrap();
    fs::write(riso_dir.join("risohiki.exe"), b"MZ").unwrap();
    fs::write(riso_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        riso_dir.join("risohiki_Data/globalgamemanagers"),
        b"companyName=RisoDev\nproductName=Risohiki\n",
    )
    .unwrap();
    fs::write(
        riso_dir.join("risohiki_Data/SaveData/saveslot1/savedata1.json"),
        b"{\"day\":5}",
    )
    .unwrap();

    let out2 = engine
        .probe(&GameProbeInput {
            game_id: "risohiki".into(),
            install_root: riso_dir,
            executable_rel: "risohiki.exe".into(),
            display_name: Some("理想的家里蹲生活".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(out2.direct_activate);
    assert!(out2.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<gameRoot>/risohiki_Data/SaveData"
    )));
}

#[test]
fn portable_relative_fallback_handles_generic_save_steamdata_system_and_root_tyrano_safely() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 1. 通用单机 <gameRoot>/save + SteamData
    let dir_a = tmp.path().join("Games/RevengeGame");
    fs::create_dir_all(dir_a.join("save")).unwrap();
    fs::create_dir_all(dir_a.join("SteamData")).unwrap();
    fs::write(dir_a.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_a.join("save/00.sav"), b"slot0").unwrap();
    fs::write(dir_a.join("SteamData/user_stats.ini"), b"rank=1").unwrap();

    let out_a = engine
        .probe(&GameProbeInput {
            game_id: "revenge".into(),
            install_root: dir_a,
            executable_rel: "Game.exe".into(),
            display_name: Some("复仇游戏".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(out_a.tier, RecognitionTier::L1EnginePlugin);
    assert!(out_a.direct_activate);
    let scopes_a = out_a.rule.unwrap().scopes;
    assert!(scopes_a
        .iter()
        .any(|s| matches!(s, ScopeRule::File(f) if f.root == "<gameRoot>/save")));
    assert!(scopes_a
        .iter()
        .any(|s| matches!(s, ScopeRule::File(f) if f.root == "<gameRoot>/SteamData")));

    // 2. 次级目录 system/save.dat 命中；但含 DLL 的 system/ 目录绝不误匹配
    let dir_prison = tmp.path().join("Games/Prison");
    fs::create_dir_all(dir_prison.join("system")).unwrap();
    fs::write(dir_prison.join("Prison.exe"), b"MZ").unwrap();
    fs::write(dir_prison.join("system/save.dat"), b"save-bytes").unwrap();
    let out_prison = engine
        .probe(&GameProbeInput {
            game_id: "prison".into(),
            install_root: dir_prison,
            executable_rel: "Prison.exe".into(),
            display_name: Some("Prison".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(out_prison.direct_activate);
    assert!(out_prison
        .rule
        .unwrap()
        .scopes
        .iter()
        .any(|s| matches!(s, ScopeRule::File(f) if f.root == "<gameRoot>/system")));

    let dir_poison = tmp.path().join("Games/PoisonSystem");
    fs::create_dir_all(dir_poison.join("system")).unwrap();
    fs::write(dir_poison.join("App.exe"), b"MZ").unwrap();
    fs::write(dir_poison.join("system/runtime.dll"), b"DLL").unwrap();
    fs::write(dir_poison.join("system/save.dat"), b"not-pure-save-dir").unwrap();
    let out_poison = engine
        .probe(&GameProbeInput {
            game_id: "poison".into(),
            install_root: dir_poison,
            executable_rel: "App.exe".into(),
            display_name: Some("Poison".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(out_poison.tier, RecognitionTier::Unresolved);

    // 3. Tyrano 根目录直放 .sav 文件：必须采用 IncludeGlobs 而不是 WholeSubtree
    let dir_tyrano = tmp.path().join("Games/LovelyMoment");
    fs::create_dir_all(&dir_tyrano).unwrap();
    fs::write(dir_tyrano.join("Game.exe"), b"MZ").unwrap();
    fs::write(dir_tyrano.join("tyranoproject_sf.sav"), b"sf").unwrap();
    let out_tyrano = engine
        .probe(&GameProbeInput {
            game_id: "lovely".into(),
            install_root: dir_tyrano,
            executable_rel: "Game.exe".into(),
            display_name: Some("LovelyMoment".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(out_tyrano.direct_activate);
    let root_scope = out_tyrano.rule.unwrap().scopes.into_iter().next().unwrap();
    match root_scope {
        ScopeRule::File(f) => {
            assert_eq!(f.root, "<gameRoot>");
            assert_eq!(f.policy, FileScopePolicy::IncludeGlobs);
            assert_eq!(f.include, vec!["*.sav"]);
        }
        other => panic!("expected file scope, got {other:?}"),
    }
}

#[test]
fn path_resolver_expands_bare_relative_paths_against_game_root_and_blocks_traversal() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_root = tmp.path().join("Managed/dream-zombie");
    fs::create_dir_all(&game_root).unwrap();

    let rel1 = resolver
        .resolve_file_template("GameSave", &game_root, None)
        .unwrap();
    assert_eq!(rel1.canonical_root, game_root.join("GameSave"));
    assert_eq!(rel1.used_vars, vec![PathVar::GameRoot]);

    let rel2 = resolver
        .resolve_file_template("./risohiki_data/savedata", &game_root, None)
        .unwrap();
    assert_eq!(
        rel2.canonical_root,
        game_root.join("risohiki_data").join("savedata")
    );

    assert!(matches!(
        resolver.resolve_file_template("../outside", &game_root, None),
        Err(RuleEngineError::UnsafePath { .. })
    ));
    assert!(matches!(
        resolver.resolve_file_template("<unknownVar>/save", &game_root, None),
        Err(RuleEngineError::InvalidPathTemplate { .. })
    ));
}

#[test]
fn l3_scoring_recognizes_gamesave_dir_and_savedata_and_nson_extensions() {
    let tmp = TempDir::new().unwrap();
    let resolver = make_resolver(&tmp);
    let game_root = tmp.path().join("Games/Zombie");
    let save_path = game_root.join("GameSave/savefile.savedata");
    fs::create_dir_all(save_path.parent().unwrap()).unwrap();
    fs::write(&save_path, b"{\"chapter\":3,\"hp\":100}").unwrap();

    let trace = LearningTraceSession {
        game_id: "zombie".into(),
        install_root: game_root,
        started_at_ms: 1_000,
        ended_at_ms: 120_000,
        prior_hint_roots: vec![],
        file_events: vec![NormalizedFileEvent {
            ts_ms: 90_000,
            pid: 42,
            dos_path: save_path.to_string_lossy().into_owned(),
            op: FileSemanticOp::CreateAndWrite,
            write_bytes: 23,
            was_read_before_write: false,
        }],
        registry_events: vec![],
    };

    let proposal = score_learning_session(&trace, resolver.as_ref());
    assert!(proposal.overall_confidence >= 60);
    assert!(proposal
        .suggested_rule
        .scopes
        .iter()
        .any(|s| matches!(s, ScopeRule::File(f) if f.root == "<gameRoot>/GameSave")));
}

fn push_aligned_str(buf: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
    buf.extend_from_slice(b);
    let pad = ((b.len() + 3) & !3) - b.len();
    buf.extend(std::iter::repeat_n(0u8, pad));
}

#[test]
fn unity_player_settings_anchor_parses_real_2022_layout_skips_versions_and_avoids_uuid_folder_name() {
    let tmp = TempDir::new().unwrap();
    let uuid_dir = tmp
        .path()
        .join("a4a0d666-946a-4aa3-82b3-a8e1dffc6c30");
    fs::create_dir_all(uuid_dir.join("DreamOfLadyZombie_Data")).unwrap();
    fs::create_dir_all(uuid_dir.join("GameSave")).unwrap();
    fs::write(uuid_dir.join("DreamOfLadyZombie.exe"), vec![0u8; 4096]).unwrap();
    fs::write(uuid_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(uuid_dir.join("GameSave/savefile.savedata"), b"save").unwrap();

    // 复现真实 Unity 2022.3 globalgamemanagers 布局：
    // [头部] + ("HT3Studio", "DreamOfLadyZombie", "#") + 约 320B 字段 + "public.app-category.games" + ("1.0", "1.0", "0.1")
    let mut ggm = vec![0u8; 1300];
    push_aligned_str(&mut ggm, "HT3Studio");
    push_aligned_str(&mut ggm, "DreamOfLadyZombie");
    push_aligned_str(&mut ggm, "#");
    ggm.extend(std::iter::repeat_n(0u8, 320));
    push_aligned_str(&mut ggm, "public.app-category.games");
    ggm.extend(std::iter::repeat_n(0u8, 120));
    push_aligned_str(&mut ggm, "1.0");
    push_aligned_str(&mut ggm, "1.0");
    push_aligned_str(&mut ggm, "0.1");
    fs::write(uuid_dir.join("DreamOfLadyZombie_Data/globalgamemanagers"), &ggm).unwrap();

    let parsed = parse_unity_company_product(&ggm).expect("should parse Unity 2022 PlayerSettings");
    assert_eq!(
        parsed,
        ("HT3Studio".to_string(), "DreamOfLadyZombie".to_string()),
        "绝不可误判后续的 (1.0, 1.0) 版本号对"
    );

    // 外层目录名是旧版 UUID 时，应自动采用 Unity 产品名 DreamOfLadyZombie 而非 UUID
    let discovered = inspect_single_game_dir(&uuid_dir, None, None)
        .unwrap()
        .expect("should inspect game dir");
    assert_eq!(discovered.display_name, "DreamOfLadyZombie");

    let fp = derive_game_identity(&IdentityProbeInput {
        install_root: &uuid_dir,
        executable_rel: &discovered.executable_rel,
        display_name: &discovered.display_name,
        platform_source: PlatformSource::Local,
        platform_app_id: None,
        pe_metadata: None,
    });
    assert!(
        fp.game_id.starts_with("dreamofladyzombie-"),
        "应生成可读 slug ID 而非 unity-97319e1cdb，实际得到：{}",
        fp.game_id
    );
    assert!(fp.basis_detail.contains("HT3Studio/DreamOfLadyZombie"));
}

#[test]
fn path_starts_with_ci_resolves_parent_traversal_and_unreal_engine_product_never_collides() {
    use gamesaver_rule_engine::{
        normalize_for_compare, path_starts_with_ci, strip_prefix_ci, PeMetadata,
    };
    use std::path::Path;

    // 1. 词法归一化必须拦截 `..` 逃逸与 `.` 伪装
    assert!(!path_starts_with_ci(
        Path::new(r"E:\ManagedLib\..\VictimGame"),
        Path::new(r"E:\ManagedLib"),
    ));
    assert_eq!(
        normalize_for_compare(Path::new(r"E:\ManagedLib\.")),
        normalize_for_compare(Path::new(r"E:\ManagedLib")),
    );
    assert!(strip_prefix_ci(
        Path::new(r"E:\ManagedLib\..\VictimGame"),
        Path::new(r"E:\ManagedLib"),
    )
    .is_none());

    // 2. 两款不同 UE 游戏若 PE ProductName 同为 "Unreal Engine"，绝不可碰撞为同一个 game_id
    let tmp = TempDir::new().unwrap();
    let ue_a = tmp.path().join("AlphaQuest");
    let ue_b = tmp.path().join("BetaOdyssey");
    fs::create_dir_all(&ue_a).unwrap();
    fs::create_dir_all(&ue_b).unwrap();
    fs::write(ue_a.join("AlphaQuest.exe"), b"MZ-A").unwrap();
    fs::write(ue_b.join("BetaOdyssey.exe"), b"MZ-B").unwrap();

    let generic_ue_pe = PeMetadata {
        company_name: Some("Epic Games, Inc.".into()),
        product_name: Some("Unreal Engine".into()),
        file_description: None,
        original_filename: None,
    };
    let id_a = derive_game_identity(&IdentityProbeInput {
        install_root: &ue_a,
        executable_rel: Path::new("AlphaQuest.exe"),
        display_name: "AlphaQuest",
        platform_source: PlatformSource::Local,
        platform_app_id: None,
        pe_metadata: Some(&generic_ue_pe),
    });
    let id_b = derive_game_identity(&IdentityProbeInput {
        install_root: &ue_b,
        executable_rel: Path::new("BetaOdyssey.exe"),
        display_name: "BetaOdyssey",
        platform_source: PlatformSource::Local,
        platform_app_id: None,
        pe_metadata: Some(&generic_ue_pe),
    });
    assert_ne!(
        id_a.game_id, id_b.game_id,
        "distinct Unreal Engine games must never collide on generic PE ProductName"
    );
}

#[test]
fn wave2_matcher_scoring_portable_and_steam_id_hardening() {
    use gamesaver_rule_engine::{
        discover_portable_relative_scopes, CompiledFileScopeMatcher, FileScopePolicy, FileScopeRule,
    };

    let tmp = TempDir::new().unwrap();

    // 1. Matcher allows `..` inside filename (`save..1.dat`) while rejecting `../escape.dat` & computes max_walk_depth
    let root = tmp.path().join("Game/saves");
    let top_glob_rule = FileScopeRule {
        id: "top-sav".into(),
        root: "<gameRoot>/saves".into(),
        policy: FileScopePolicy::IncludeGlobs,
        include: vec!["*.sav".into(), "save..1.dat".into()],
        exclude: vec![],
        max_file_bytes: 64 * 1024 * 1024,
        max_file_count: 1000,
    };
    let matcher = CompiledFileScopeMatcher::new(root, &top_glob_rule);
    assert_eq!(matcher.max_walk_depth(), Some(1));
    assert!(matcher.matches_rel_path("save..1.dat"));
    assert!(!matcher.matches_rel_path("../escape.sav"));

    // 2. L3 scoring: dialog.txt / prologue.txt NOT vetoed; poisoned <gameRoot>/bin with .dll downgraded to ExplicitFiles
    let resolver = make_resolver(&tmp);
    let game_root = tmp.path().join("Games/ScoredGame");
    let bin_dir = game_root.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(bin_dir.join("engine.dll"), b"MZ").unwrap();
    let dialog_file = bin_dir.join("dialog.txt");
    let save_file = bin_dir.join("slot1.sav");
    fs::write(&dialog_file, br#"{"seen":[1,2,3]}"#).unwrap();
    fs::write(&save_file, br#"{"hp":99}"#).unwrap();

    let trace = LearningTraceSession {
        game_id: "scored-game".into(),
        install_root: game_root.clone(),
        started_at_ms: 1_000,
        ended_at_ms: 120_000,
        prior_hint_roots: vec![],
        file_events: vec![
            NormalizedFileEvent {
                ts_ms: 80_000,
                pid: 42,
                dos_path: dialog_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 16,
                was_read_before_write: true,
            },
            NormalizedFileEvent {
                ts_ms: 85_000,
                pid: 42,
                dos_path: save_file.to_string_lossy().into_owned(),
                op: FileSemanticOp::AtomicReplace,
                write_bytes: 10,
                was_read_before_write: true,
            },
        ],
        registry_events: vec![],
    };
    let proposal = score_learning_session(&trace, resolver.as_ref());
    let bin_scope = proposal
        .suggested_rule
        .scopes
        .iter()
        .find_map(|s| match s {
            ScopeRule::File(f) if f.root == "<gameRoot>/bin" => Some(f),
            _ => None,
        })
        .expect("<gameRoot>/bin scope should be proposed");
    assert_eq!(
        bin_scope.policy,
        FileScopePolicy::ExplicitFiles,
        "subdir containing .dll binaries must downgrade to ExplicitFiles"
    );
    assert!(
        bin_scope.include.iter().any(|f| f == "dialog.txt"),
        "dialog.txt must NOT be vetoed as a log file: {:?}",
        bin_scope.include
    );

    // 3. Portable save discovery: secondary dir `profiles` with only config.ini is ignored; with slot1.sav is discovered
    let portable_only_cfg = tmp.path().join("PortableCfgOnly");
    fs::create_dir_all(portable_only_cfg.join("profiles")).unwrap();
    fs::write(portable_only_cfg.join("profiles/config.ini"), b"vol=1").unwrap();
    assert!(discover_portable_relative_scopes(&portable_only_cfg).scopes.is_empty());

    let portable_with_sav = tmp.path().join("PortableWithSav");
    fs::create_dir_all(portable_with_sav.join("profiles")).unwrap();
    fs::write(portable_with_sav.join("profiles/slot1.sav"), b"save").unwrap();
    assert!(!discover_portable_relative_scopes(&portable_with_sav).scopes.is_empty());

    // 4. SteamID resolution: rejects 1-digit folder `1`, and refuses emulator fallback when multiple real accounts exist
    let steam_userdata = tmp.path().join("Steam/userdata");
    fs::create_dir_all(steam_userdata.join("1")).unwrap();
    fs::create_dir_all(steam_userdata.join("11111111")).unwrap();
    fs::create_dir_all(steam_userdata.join("22222222")).unwrap();
    let multi_resolver = DefaultPathResolver::new(
        MachinePathContext::default().with_root(PathVar::SteamUserData, steam_userdata),
    );
    assert!(
        multi_resolver
            .resolve_file_template("<steamUserId>/12345/remote", &game_root, None)
            .is_err(),
        "ambiguous multi-account Steam userdata without override must NOT silently fall back to an emulator ID"
    );
}
