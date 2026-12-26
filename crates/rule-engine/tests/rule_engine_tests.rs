use gamesaver_rule_engine::{
    discover_games_in_dir, match_manifest, CompiledManifestIndex, DefaultPathResolver,
    EnginePluginRegistry, FetchedManifest, FileManifestRepository, GameProbeInput, LudusaviCodec,
    MachinePathContext, ManifestFetcher, ManifestMatchQuery, ManifestRefreshStatus, PathResolver,
    PathVar, PlatformSource, RecognitionEngine, RecognitionTier, RuleEngineError, ScopeRule,
    SteamIdConfig,
};
use std::fs;
use std::sync::Arc;
use tempfile::TempDir;

fn test_resolver(root: &TempDir) -> Arc<DefaultPathResolver> {
    let ctx = MachinePathContext::default()
        .with_root(PathVar::WinAppData, root.path().join("AppData/Roaming"))
        .with_root(PathVar::WinLocalAppData, root.path().join("AppData/Local"))
        .with_root(
            PathVar::WinLocalAppDataLow,
            root.path().join("AppData/LocalLow"),
        )
        .with_root(PathVar::WinDocuments, root.path().join("Documents"))
        .with_root(
            PathVar::WinPublicDocuments,
            root.path().join("Public/Documents"),
        )
        .with_root(PathVar::WinSavedGames, root.path().join("SavedGames"))
        .with_root(PathVar::WinProgramData, root.path().join("ProgramData"))
        .with_root(PathVar::SteamUserData, root.path().join("Steam/userdata"))
        .with_steam_ids(SteamIdConfig {
            primary_steam3_id: Some("12345678".to_string()),
            primary_steam64_id: Some("76561197972611406".to_string()),
            emulator_fallback_ids: vec!["76561197960287930".to_string()],
        });
    Arc::new(DefaultPathResolver::new(ctx))
}

#[test]
fn path_resolver_expands_variables_canonicalizes_and_enforces_safety_guards() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let game_root = tmp.path().join("Games/EldenRing");
    fs::create_dir_all(&game_root).unwrap();

    // 1. <steamId> 默认按 primary_steam64_id 展开，override 优先级更高
    let resolved = resolver
        .resolve_file_template("<winAppData>/EldenRing/<steamId>", &game_root, None)
        .unwrap();
    assert_eq!(
        resolved.resolved_steam_id.as_deref(),
        Some("76561197972611406")
    );
    assert!(resolved
        .canonical_root
        .ends_with("AppData/Roaming/EldenRing/76561197972611406"));

    let overridden = resolver
        .resolve_file_template(
            "<winAppData>/EldenRing/<steamId>",
            &game_root,
            Some("76561197960287930"),
        )
        .unwrap();
    assert_eq!(
        overridden.resolved_steam_id.as_deref(),
        Some("76561197960287930")
    );

    // 2. 反向归一化：最长前缀优先（LocalLow 不被 Local 抢占）且自动抽象 SteamUserData 下数字账号目录
    let low_dir = tmp.path().join("AppData/LocalLow/Team Cherry/Hollow Knight");
    let tpl_low = resolver.canonicalize_to_template(&low_dir, &game_root);
    assert_eq!(
        tpl_low.template,
        "<winLocalAppDataLow>/Team Cherry/Hollow Knight"
    );

    let steam_ud = tmp.path().join("Steam/userdata/98765432/367520/remote");
    let tpl_ud = resolver.canonicalize_to_template(&steam_ud, &game_root);
    assert_eq!(tpl_ud.template, "<steamUserData>/<steamId>/367520/remote");
    assert_eq!(tpl_ud.detected_steam_id.as_deref(), Some("98765432"));

    // 3. 路径遍历与注册表安全护栏
    assert!(matches!(
        resolver.resolve_file_template("<gameRoot>/../../Windows/System32", &game_root, None),
        Err(RuleEngineError::UnsafePath { .. })
    ));
    assert!(matches!(
        resolver.resolve_registry_template("HKEY_LOCAL_MACHINE\\Software\\Vendor\\Game"),
        Err(RuleEngineError::UnsafeRegistryPath { .. })
    ));
    assert!(matches!(
        resolver.resolve_registry_template("<hkcu>\\Software"),
        Err(RuleEngineError::UnsafeRegistryPath { .. })
    ));
    assert!(matches!(
        resolver.resolve_registry_template("<hkcu>\\Software\\Microsoft\\Windows\\CurrentVersion"),
        Err(RuleEngineError::UnsafeRegistryPath { .. })
    ));
    let valid_reg = resolver
        .resolve_registry_template("<hkcu>\\Software\\Team Cherry\\Hollow Knight")
        .unwrap();
    assert_eq!(valid_reg.subkey, "Software\\Team Cherry\\Hollow Knight");
}

#[test]
fn l0_manifest_binary_roundtrip_etag_refresh_and_disambiguation() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);

    // 1. 内置种子编译 -> binary 往返
    let seed = CompiledManifestIndex::from_embedded_seed().unwrap();
    assert!(seed.entry_count() >= 8);
    let bin = seed.to_binary_bytes().unwrap();
    let decoded = CompiledManifestIndex::from_binary_bytes(&bin).unwrap();
    assert_eq!(decoded.entry_count(), seed.entry_count());

    // 2. Steam AppID 精确命中 + Ludusavi YAML 双向导出
    let game_dir = tmp.path().join("Games/HollowKnight");
    fs::create_dir_all(&game_dir).unwrap();
    let hit = match_manifest(
        &decoded,
        resolver.as_ref(),
        &ManifestMatchQuery {
            game_id: "hollow-knight",
            install_root: &game_dir,
            steam_app_id: Some(367520),
            gog_id: None,
            candidate_titles: vec![],
        },
    )
    .unwrap()
    .expect("Hollow Knight should match by Steam AppID");
    assert_eq!(hit.confidence, 95);
    assert!(hit
        .rule
        .scopes
        .iter()
        .any(|s| matches!(s, ScopeRule::File(_))));
    assert!(hit
        .rule
        .scopes
        .iter()
        .any(|s| matches!(s, ScopeRule::Registry(_))));

    let exported = LudusaviCodec::to_ludusavi_yaml("Hollow Knight", &hit.rule).unwrap();
    assert!(exported.contains("<winLocalAppDataLow>/Team Cherry/Hollow Knight"));
    assert!(exported.contains("HKEY_CURRENT_USER/Software/Team Cherry/Hollow Knight"));

    // 3. ETag 增量更新仓库验证
    struct MockFetcher {
        yaml: String,
    }
    impl ManifestFetcher for MockFetcher {
        fn fetch_if_modified(
            &self,
            _url: &str,
            etag: Option<&str>,
        ) -> Result<FetchedManifest, RuleEngineError> {
            if etag == Some("etag-v2") {
                Ok(FetchedManifest::NotModified)
            } else {
                Ok(FetchedManifest::Updated {
                    yaml: self.yaml.clone(),
                    etag: Some("etag-v2".to_string()),
                })
            }
        }
    }

    let custom_yaml = r#"
"Brand New Indie":
  steam:
    id: 999888
  files:
    "<winAppData>/BrandNewIndie/Saves":
      tags: [save]
      when: [{ os: windows }]
"#;
    let repo = FileManifestRepository::new(tmp.path().join("cache/manifest.bin"));
    let fetcher = MockFetcher {
        yaml: custom_yaml.to_string(),
    };
    let st1 = repo
        .refresh_from_fetcher(&fetcher, "https://example.test/manifest.yaml")
        .unwrap();
    assert!(matches!(
        st1,
        ManifestRefreshStatus::Updated { entry_count: 1, .. }
    ));
    let st2 = repo
        .refresh_from_fetcher(&fetcher, "https://example.test/manifest.yaml")
        .unwrap();
    assert_eq!(st2, ManifestRefreshStatus::UpToDate);
}

#[test]
fn l1_yaml_plugins_extract_unity_rpgm_goldberg_and_support_override_dir() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver.clone()).unwrap();
    assert!(engine.plugins().plugins().len() >= 11);

    // 1. Unity 二进制 globalgamemanagers 提参 -> LocalLow + PlayerPrefs 注册表
    let unity_dir = tmp.path().join("Games/MyUnityRPG");
    fs::create_dir_all(unity_dir.join("MyUnityRPG_Data")).unwrap();
    fs::write(unity_dir.join("MyUnityRPG.exe"), vec![0u8; 4096]).unwrap();
    let mut ggm = Vec::new();
    ggm.extend_from_slice(b"header-pad\0\0PlayerSettings\0");
    // aligned string "PixelForge" (len=10, pad=2)
    ggm.extend_from_slice(&(10u32.to_le_bytes()));
    ggm.extend_from_slice(b"PixelForge\0\0");
    // aligned string "StarQuest" (len=9, pad=3)
    ggm.extend_from_slice(&(9u32.to_le_bytes()));
    ggm.extend_from_slice(b"StarQuest\0\0\0");
    fs::write(unity_dir.join("MyUnityRPG_Data/globalgamemanagers"), &ggm).unwrap();
    let unity_save_dir = tmp.path().join("AppData/LocalLow/PixelForge/StarQuest");
    fs::create_dir_all(&unity_save_dir).unwrap();

    let unity_out = engine
        .probe(&GameProbeInput {
            game_id: "star-quest".to_string(),
            install_root: unity_dir,
            executable_rel: "MyUnityRPG.exe".into(),
            display_name: Some("StarQuest".to_string()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(unity_out.tier, RecognitionTier::L1EnginePlugin);
    assert!(unity_out.direct_activate);
    let rule = unity_out.rule.unwrap();
    assert!(rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppDataLow>/PixelForge/StarQuest"
    )));
    assert!(rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::Registry(r) if r.root == "<hkcu>\\Software\\PixelForge\\StarQuest"
    )));

    // 2. RPG Maker MZ 自动命中 <gameRoot>/save/*.rmmzsave
    let rpgm_dir = tmp.path().join("Games/DungeonMZ");
    fs::create_dir_all(rpgm_dir.join("js")).unwrap();
    fs::create_dir_all(rpgm_dir.join("save")).unwrap();
    fs::write(rpgm_dir.join("Game.exe"), vec![0u8; 4096]).unwrap();
    fs::write(rpgm_dir.join("js/rmmz_core.js"), b"// rmmz").unwrap();
    let rpgm_out = engine
        .probe(&GameProbeInput {
            game_id: "dungeon-mz".to_string(),
            install_root: rpgm_dir,
            executable_rel: "Game.exe".into(),
            display_name: Some("DungeonMZ".to_string()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(rpgm_out.tier, RecognitionTier::L1EnginePlugin);
    assert!(rpgm_out.direct_activate);

    // 3. Goldberg Steam 模拟层提取 AppID 并定位 GSE Saves
    let gb_dir = tmp.path().join("Games/UnknownGoldberg");
    fs::create_dir_all(gb_dir.join("steam_settings")).unwrap();
    fs::write(gb_dir.join("Play.exe"), vec![0u8; 4096]).unwrap();
    fs::write(gb_dir.join("steam_settings/steam_appid.txt"), b"7771234\r\n").unwrap();
    fs::create_dir_all(tmp.path().join("AppData/Roaming/GSE Saves/7771234/remote")).unwrap();

    let gb_out = engine
        .probe(&GameProbeInput {
            game_id: "unknown-goldberg".to_string(),
            install_root: gb_dir,
            executable_rel: "Play.exe".into(),
            display_name: Some("UnknownGoldberg".to_string()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(gb_out.tier, RecognitionTier::L1EnginePlugin);
    let gb_rule = gb_out.rule.unwrap();
    assert!(gb_rule.scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winAppData>/GSE Saves/7771234/remote"
    )));

    // 4. 外部 YAML 插件覆盖目录可热扩展新引擎
    let override_dir = tmp.path().join("custom-engines");
    fs::create_dir_all(&override_dir).unwrap();
    fs::write(
        override_dir.join("custom-vn.yaml"),
        r#"
id: engine-custom-vn
display_name: Custom VN Engine
priority: 99
direct_activate_if_exists: true
detect:
  all_glob: ["custom_vn.arc"]
candidate_scopes:
  - kind: file
    id: custom-vn-saves
    root: "<gameRoot>/vn_saves"
    policy: whole_subtree
"#,
    )
    .unwrap();
    let custom_reg = EnginePluginRegistry::load_with_override_dir(Some(&override_dir)).unwrap();
    let vn_dir = tmp.path().join("Games/NovelX");
    fs::create_dir_all(vn_dir.join("vn_saves")).unwrap();
    fs::write(vn_dir.join("NovelX.exe"), vec![0u8; 2048]).unwrap();
    fs::write(vn_dir.join("custom_vn.arc"), b"ARC").unwrap();
    let custom_hit = custom_reg
        .match_directory("novel-x", &vn_dir, "NovelX.exe".as_ref(), resolver.as_ref())
        .unwrap()
        .expect("custom YAML plugin should match");
    assert_eq!(custom_hit.plugin_id, "engine-custom-vn");
}

#[test]
fn zero_copy_discovery_reads_steam_acf_and_filters_crash_handlers() {
    let tmp = TempDir::new().unwrap();
    let steamapps = tmp.path().join("SteamLibrary/steamapps");
    let game_dir = steamapps.join("common/Hollow Knight");
    fs::create_dir_all(&game_dir).unwrap();
    fs::write(game_dir.join("UnityCrashHandler64.exe"), vec![0u8; 512]).unwrap();
    fs::write(game_dir.join("unins000.exe"), vec![0u8; 512]).unwrap();
    fs::write(game_dir.join("hollow_knight.exe"), vec![0u8; 2 * 1024 * 1024]).unwrap();
    fs::write(
        steamapps.join("appmanifest_367520.acf"),
        r#"
"AppState"
{
    "appid"         "367520"
    "name"          "Hollow Knight"
    "installdir"    "Hollow Knight"
}
"#,
    )
    .unwrap();

    let games = discover_games_in_dir(tmp.path().join("SteamLibrary").as_path()).unwrap();
    assert_eq!(games.len(), 1);
    assert_eq!(games[0].display_name, "Hollow Knight");
    assert_eq!(games[0].platform_source, PlatformSource::Steam);
    assert_eq!(games[0].platform_app_id.as_deref(), Some("367520"));
    assert_eq!(games[0].executable_rel.to_string_lossy(), "hollow_knight.exe");
}

#[test]
fn l0_disambiguates_duplicate_titles_only_when_disk_presence_is_unique() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let yaml = r#"
"Echoes":
  files:
    "<winAppData>/StudioA/Echoes":
      tags: [save]
      when: [{ os: windows }]
"Echoes!":
  files:
    "<winAppData>/StudioB/Echoes":
      tags: [save]
      when: [{ os: windows }]
"#;
    let index = CompiledManifestIndex::compile_from_ludusavi_yaml(yaml, None).unwrap();
    let game_dir = tmp.path().join("Games/Echoes");
    fs::create_dir_all(&game_dir).unwrap();

    // 两条词条归一化标题相同且磁盘均不存在 -> 严禁盲选，返回 None
    let ambiguous = match_manifest(
        &index,
        resolver.as_ref(),
        &ManifestMatchQuery {
            game_id: "echoes",
            install_root: &game_dir,
            steam_app_id: None,
            gog_id: None,
            candidate_titles: vec!["Echoes".to_string()],
        },
    )
    .unwrap();
    assert!(ambiguous.is_none());

    // 仅 StudioB 在磁盘上真实存在 -> 精确消歧
    fs::create_dir_all(tmp.path().join("AppData/Roaming/StudioB/Echoes")).unwrap();
    let disambiguated = match_manifest(
        &index,
        resolver.as_ref(),
        &ManifestMatchQuery {
            game_id: "echoes",
            install_root: &game_dir,
            steam_app_id: None,
            gog_id: None,
            candidate_titles: vec!["Echoes".to_string()],
        },
    )
    .unwrap()
    .expect("should disambiguate to StudioB");
    assert_eq!(disambiguated.confidence, 88);
    assert_eq!(disambiguated.matched_title, "Echoes!");
}

#[test]
fn l1_extractors_cover_kirikiri_godot_rune_and_nwjs() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // KiriKiri *.cf regex extractor
    let kk_dir = tmp.path().join("Games/KiriVN");
    fs::create_dir_all(kk_dir.join("my_saves")).unwrap();
    fs::write(kk_dir.join("KiriVN.exe"), vec![0u8; 4096]).unwrap();
    fs::write(kk_dir.join("data.xp3"), b"XP3").unwrap();
    fs::write(
        kk_dir.join("KiriVN.cf"),
        b"datapath=\"$(exepath)/my_saves\"\r\n",
    )
    .unwrap();
    let kk = engine
        .probe(&GameProbeInput {
            game_id: "kiri-vn".into(),
            install_root: kk_dir,
            executable_rel: "KiriVN.exe".into(),
            display_name: Some("KiriVN".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(kk.tier, RecognitionTier::L1EnginePlugin);
    assert!(kk.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<gameRoot>/my_saves"
    )));

    // Godot project.godot custom_user_dir extractor
    let godot_dir = tmp.path().join("Games/GodotIndie");
    fs::create_dir_all(&godot_dir).unwrap();
    fs::write(godot_dir.join("GodotIndie.exe"), vec![0u8; 4096]).unwrap();
    fs::write(
        godot_dir.join("project.godot"),
        "[application]\nconfig/name=\"MoonBlade\"\nconfig/use_custom_user_dir=true\nconfig/custom_user_dir_name=\"MoonStudio/MoonBlade\"\n",
    )
    .unwrap();
    fs::create_dir_all(tmp.path().join("AppData/Roaming/MoonStudio/MoonBlade")).unwrap();
    let gd = engine
        .probe(&GameProbeInput {
            game_id: "godot-indie".into(),
            install_root: godot_dir,
            executable_rel: "GodotIndie.exe".into(),
            display_name: Some("MoonBlade".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(gd.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winAppData>/MoonStudio/MoonBlade"
    )));

    // RUNE/CODEX steam_emu.ini extractor
    let rune_dir = tmp.path().join("Games/RuneGame");
    fs::create_dir_all(&rune_dir).unwrap();
    fs::write(rune_dir.join("RuneGame.exe"), vec![0u8; 4096]).unwrap();
    fs::write(rune_dir.join("rune.ini"), "[Settings]\nAppId=554433\n").unwrap();
    fs::create_dir_all(tmp.path().join("Public/Documents/Steam/RUNE/554433/remote")).unwrap();
    let rn = engine
        .probe(&GameProbeInput {
            game_id: "rune-game".into(),
            install_root: rune_dir,
            executable_rel: "RuneGame.exe".into(),
            display_name: Some("RuneGame".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(rn.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winPublicDocuments>/Steam/RUNE/554433"
    )));

    // NW.js package.json json_pointer extractor
    let nw_dir = tmp.path().join("Games/NwRPG");
    fs::create_dir_all(&nw_dir).unwrap();
    fs::write(nw_dir.join("NwRPG.exe"), vec![0u8; 4096]).unwrap();
    fs::write(nw_dir.join("nw.dll"), b"NW").unwrap();
    fs::write(nw_dir.join("package.json"), r#"{"name": "nw-chronicle"}"#).unwrap();
    fs::create_dir_all(tmp.path().join("AppData/Local/nw-chronicle/User Data/Default")).unwrap();
    let nw = engine
        .probe(&GameProbeInput {
            game_id: "nw-rpg".into(),
            install_root: nw_dir,
            executable_rel: "NwRPG.exe".into(),
            display_name: Some("NwRPG".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert!(nw.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppData>/nw-chronicle/User Data/Default"
    )));
}

#[test]
fn l1_nested_rune_steam_emu_prefers_populated_save_over_stub_and_log_only_unity() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 模拟真实 Unity + RUNE 游戏（如 Demonic Mahjong）：
    // - steam_emu.ini 位于深层 *_Data/Plugins/x86_64/steam_emu.ini
    // - 同目录残留未生效的 steam_settings/steam_appid.txt（Goldberg 存根，无 GSE 存档）
    // - LocalLow 目录仅含 Player.log 与 Log/log.txt（无真实存档）
    // - 真实存档与 filemappings.ini 位于 Public/Documents/Steam/RUNE/2456740
    let game_dir = tmp.path().join("Games/DemonicMahjong");
    let plugins_x64 = game_dir.join("Demonic Mahjong_Data/Plugins/x86_64");
    fs::create_dir_all(plugins_x64.join("steam_settings")).unwrap();
    fs::write(game_dir.join("Demonic Mahjong.exe"), vec![0u8; 4096]).unwrap();
    fs::write(
        game_dir.join("Demonic Mahjong_Data/globalgamemanagers"),
        b"companyName=Boxed Lightning Games\nproductName=Demonic Mahjong\n",
    )
    .unwrap();
    fs::write(
        plugins_x64.join("steam_emu.ini"),
        "[Settings]\nAppId=2456740\nUserName=Player\n",
    )
    .unwrap();
    fs::write(plugins_x64.join("steam_settings/steam_appid.txt"), b"2456740\n").unwrap();

    let rune_root = tmp.path().join("Public/Documents/Steam/RUNE/2456740");
    fs::create_dir_all(rune_root.join("remote")).unwrap();
    fs::write(rune_root.join("filemappings.ini"), "[Mapping]\nslot0.json=Slot0.json\n").unwrap();
    fs::write(rune_root.join("remote/slot0.json"), br#"{"stage":3}"#).unwrap();

    let locallow_root = tmp
        .path()
        .join("AppData/LocalLow/Boxed Lightning Games/Demonic Mahjong");
    fs::create_dir_all(locallow_root.join("Log")).unwrap();
    fs::write(locallow_root.join("Player.log"), b"unity log").unwrap();
    fs::write(locallow_root.join("Log/log.txt"), b"game log").unwrap();

    let probe_input = GameProbeInput {
        game_id: "demonic-mahjong".into(),
        install_root: game_dir,
        executable_rel: "Demonic Mahjong.exe".into(),
        display_name: Some("Demonic Mahjong".into()),
        platform_source: PlatformSource::Local,
        platform_app_id: None,
    };

    // 1. 仅 RUNE 含真实存档、LocalLow 仅含日志：直接命中 RUNE 完整目录且不掺入纯日志 LocalLow
    let out1 = engine.probe(&probe_input).unwrap();
    assert_eq!(out1.tier, RecognitionTier::L1EnginePlugin);
    assert!(out1.direct_activate);
    let scopes1 = out1.rule.unwrap().scopes;
    assert!(scopes1.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winPublicDocuments>/Steam/RUNE/2456740"
    )));
    assert!(!scopes1.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root.contains("winLocalAppDataLow")
    )));

    // 2. 混合场景：若 LocalLow 同时存在真实非噪声存档文件，自动双边合并保护
    fs::write(locallow_root.join("profile.sav"), b"local-save").unwrap();
    let out2 = engine.probe(&probe_input).unwrap();
    let scopes2 = out2.rule.unwrap().scopes;
    assert!(scopes2.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winPublicDocuments>/Steam/RUNE/2456740"
    )));
    assert!(scopes2.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppDataLow>/Boxed Lightning Games/Demonic Mahjong"
    )));

    // 3. 若 RUNE 目录不存在（仅用于 DRM 绕过），自动跳过空壳模拟层并命中真实存在的 Unity LocalLow
    fs::remove_dir_all(&rune_root).unwrap();
    let out3 = engine.probe(&probe_input).unwrap();
    let scopes3 = out3.rule.unwrap().scopes;
    assert!(scopes3.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppDataLow>/Boxed Lightning Games/Demonic Mahjong"
    )));
    assert!(!scopes3.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root.contains("RUNE")
    )));
}

#[test]
fn l1_unity4_maindata_and_godot_vulkan_cache_exclusions_work_accurately() {
    use gamesaver_rule_engine::{
        derive_game_identity, CompiledFileScopeMatcher, IdentityBasis, IdentityProbeInput,
        ScopePathMatch,
    };

    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 1. Unity 4.x / 5.0 游戏仅含 *_Data/mainData（无 globalgamemanagers / UnityPlayer.dll）
    let u4_dir = tmp.path().join("Games/Tobihime");
    fs::create_dir_all(u4_dir.join("tobihime_Data")).unwrap();
    fs::write(u4_dir.join("tobihime.exe"), vec![0u8; 4096]).unwrap();
    let mut main_data = vec![0u8; 128];
    let company = b"DefaultCompany";
    let product = b"tobihime";
    main_data.extend_from_slice(&(company.len() as u32).to_le_bytes());
    main_data.extend_from_slice(company);
    main_data.extend_from_slice(&[0u8; 2]); // 14 -> 16 对齐
    main_data.extend_from_slice(&(product.len() as u32).to_le_bytes());
    main_data.extend_from_slice(product);
    main_data.extend_from_slice(&[0u8; 16]);
    fs::write(u4_dir.join("tobihime_Data/mainData"), &main_data).unwrap();

    let u4_save = tmp.path().join("AppData/LocalLow/DefaultCompany/tobihime");
    fs::create_dir_all(&u4_save).unwrap();
    fs::write(u4_save.join("tobisave.sav"), b"save-data").unwrap();

    let fp = derive_game_identity(&IdentityProbeInput {
        install_root: &u4_dir,
        executable_rel: std::path::Path::new("tobihime.exe"),
        display_name: "tobihime",
        platform_source: PlatformSource::Local,
        platform_app_id: None,
        pe_metadata: None,
    });
    assert_eq!(fp.basis, IdentityBasis::UnityProduct);
    assert!(fp.game_id.starts_with("tobihime-"));

    let u4_out = engine
        .probe(&GameProbeInput {
            game_id: fp.game_id,
            install_root: u4_dir,
            executable_rel: "tobihime.exe".into(),
            display_name: Some("tobihime".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(u4_out.tier, RecognitionTier::L1EnginePlugin);
    assert!(u4_out.direct_activate);
    assert!(u4_out.rule.unwrap().scopes.iter().any(|s| matches!(
        s,
        ScopeRule::File(f) if f.root == "<winLocalAppDataLow>/DefaultCompany/tobihime"
    )));

    // 2. Godot 4 规则自动排除 vulkan/ 管线缓存与 shader_cache/，同时保留 savedata.tres / dialogic/saves/
    let gd_dir = tmp.path().join("Games/CaptiveLili");
    fs::create_dir_all(&gd_dir).unwrap();
    fs::write(gd_dir.join("Captive_Lili.exe"), vec![0u8; 4096]).unwrap();
    fs::write(gd_dir.join("Captive_Lili.pck"), b"GDPC").unwrap();
    fs::write(
        gd_dir.join("project.godot"),
        "[application]\nconfig/name=\"Captive Lili\"\n",
    )
    .unwrap();
    let gd_save = tmp.path().join("AppData/Roaming/Godot/app_userdata/Captive Lili");
    fs::create_dir_all(gd_save.join("vulkan")).unwrap();
    fs::create_dir_all(gd_save.join("shader_cache/Blit")).unwrap();
    fs::create_dir_all(gd_save.join("dialogic/saves")).unwrap();
    fs::write(gd_save.join("savedata.tres"), b"[gd_resource]").unwrap();
    fs::write(gd_save.join("dialogic/saves/global_info.txt"), b"ok").unwrap();
    fs::write(gd_save.join("vulkan/pipelines.nvidia.cache"), b"cache").unwrap();
    fs::write(gd_save.join("shader_cache/Blit/abc.vulkan.cache"), b"cache").unwrap();

    let gd_out = engine
        .probe(&GameProbeInput {
            game_id: "captive-lili".into(),
            install_root: gd_dir,
            executable_rel: "Captive_Lili.exe".into(),
            display_name: Some("Captive Lili".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(gd_out.tier, RecognitionTier::L1EnginePlugin);
    let gd_rule = gd_out.rule.unwrap();
    let ScopeRule::File(gd_file_scope) = &gd_rule.scopes[0] else {
        panic!("expected godot file scope");
    };
    assert_eq!(gd_file_scope.root, "<winAppData>/Godot/app_userdata/Captive Lili");
    let matcher = CompiledFileScopeMatcher::new(gd_save.clone(), gd_file_scope);
    assert_eq!(
        matcher.classify_abs_path(&gd_save.join("savedata.tres")),
        ScopePathMatch::Included
    );
    assert_eq!(
        matcher.classify_abs_path(&gd_save.join("dialogic/saves/global_info.txt")),
        ScopePathMatch::Included
    );
    assert_eq!(
        matcher.classify_abs_path(&gd_save.join("vulkan/pipelines.nvidia.cache")),
        ScopePathMatch::Excluded
    );
    assert_eq!(
        matcher.classify_abs_path(&gd_save.join("shader_cache/Blit/abc.vulkan.cache")),
        ScopePathMatch::Excluded
    );
}

#[test]
fn l1_unity_streaming_assets_xml_save_dir_detected_without_false_positives() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 1. Unity 游戏把 XML 存档直接写在 `*_Data/StreamingAssets/XML/SaveData00.xml`（如 Black Market）
    let bm_dir = tmp.path().join("Games/BlackMarket");
    let bm_xml = bm_dir.join("Black Market_Data/StreamingAssets/XML");
    let bm_aa = bm_dir.join("Black Market_Data/StreamingAssets/aa");
    let bm_data_assets = bm_dir.join("Black Market_Data/StreamingAssets/data");
    let bm_static_xml = bm_dir.join("Black Market_Data/StreamingAssets/json");
    fs::create_dir_all(&bm_xml).unwrap();
    fs::create_dir_all(&bm_aa).unwrap();
    fs::create_dir_all(&bm_data_assets).unwrap();
    fs::create_dir_all(&bm_static_xml).unwrap();

    fs::write(bm_dir.join("Black Market.exe"), b"MZ").unwrap();
    fs::write(
        bm_dir.join("Black Market_Data/app.info"),
        "EmadePlus\nBlack Market\n",
    )
    .unwrap();
    fs::write(bm_xml.join("SaveData00.xml"), b"<SaveDataBase/>").unwrap();
    fs::write(bm_xml.join("SaveSettings.xml"), b"<SettingsDatabase/>").unwrap();
    // 静态资产/Addressables/非存档 JSON 绝不能被误判
    fs::write(bm_aa.join("settings.json"), b"{}").unwrap();
    fs::write(bm_aa.join("catalog.hash"), b"abc").unwrap();
    fs::write(bm_data_assets.join("SaveTemplate.json"), b"{}").unwrap();
    fs::write(bm_data_assets.join("bg.png"), b"PNG").unwrap();
    fs::write(bm_static_xml.join("dialogue.json"), b"{}").unwrap();

    let out = engine
        .probe(&GameProbeInput {
            game_id: "black-market".into(),
            install_root: bm_dir,
            executable_rel: "Black Market.exe".into(),
            display_name: Some("Black Market".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    assert_eq!(out.tier, RecognitionTier::L1EnginePlugin);
    let rule = out.rule.unwrap();
    let file_roots: Vec<&str> = rule
        .scopes
        .iter()
        .filter_map(|s| match s {
            ScopeRule::File(f) => Some(f.root.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        file_roots.contains(&"<gameRoot>/Black Market_Data/StreamingAssets/XML"),
        "expected StreamingAssets/XML to be detected, got: {file_roots:?}"
    );
    assert!(
        !file_roots
            .iter()
            .any(|r| r.contains("/aa") || r.contains("/data") || r.contains("/json")),
        "must not false-positive on Addressables or media/non-save dirs: {file_roots:?}"
    );
}
