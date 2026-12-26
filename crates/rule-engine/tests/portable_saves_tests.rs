use gamesaver_rule_engine::{
    DefaultPathResolver, GameProbeInput, MachinePathContext, PathVar, PlatformSource,
    RecognitionEngine, RecognitionTier, ScopeRule, SteamIdConfig,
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

fn push_aligned_str(buf: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    buf.extend_from_slice(&(b.len() as u32).to_le_bytes());
    buf.extend_from_slice(b);
    let pad = ((b.len() + 3) & !3) - b.len();
    buf.extend(std::iter::repeat_n(0u8, pad));
}

fn make_unity_ggm(company: &str, product: &str) -> Vec<u8> {
    let mut ggm = vec![0u8; 1300];
    push_aligned_str(&mut ggm, company);
    push_aligned_str(&mut ggm, product);
    push_aligned_str(&mut ggm, "#");
    ggm.extend(std::iter::repeat_n(0u8, 320));
    push_aligned_str(&mut ggm, "public.app-category.games");
    ggm
}

#[test]
fn l1_unity_data_game_data_es3_detected_without_false_positives() {
    let tmp = TempDir::new().unwrap();
    let resolver = test_resolver(&tmp);
    let engine = RecognitionEngine::with_defaults(resolver).unwrap();

    // 1. 正例：Unity Easy Save 3 便携存档目录 `*_Data/game_data/*.es3`（如 MassageShop / Yakuza Rogue 2）
    let ms_dir = tmp.path().join("Games/MassageShop");
    let ms_gd = ms_dir.join("MassageShop_Data/game_data");
    let ms_il2cpp = ms_dir.join("MassageShop_Data/il2cpp_data/Metadata");
    fs::create_dir_all(&ms_gd).unwrap();
    fs::create_dir_all(&ms_il2cpp).unwrap();
    fs::write(ms_dir.join("MassageShop.exe"), b"MZ").unwrap();
    fs::write(ms_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        ms_dir.join("MassageShop_Data/globalgamemanagers"),
        make_unity_ggm("WAKUWAKU", "Yakuza Rogue 2"),
    )
    .unwrap();
    fs::write(ms_gd.join("storage_index.es3"), b"{\"slots\":1}").unwrap();
    fs::write(ms_gd.join("user_data0.es3"), b"{\"gold\":999}").unwrap();
    fs::write(ms_il2cpp.join("global-metadata.dat"), b"meta").unwrap();

    let out = engine
        .probe(&GameProbeInput {
            game_id: "yakuza-rogue-2".into(),
            install_root: ms_dir,
            executable_rel: "MassageShop.exe".into(),
            display_name: Some("MassageShop".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();

    assert_eq!(out.tier, RecognitionTier::L1EnginePlugin);
    assert!(out.confidence >= 90, "confirmed .es3 portable save should raise confidence >= 90, got {}", out.confidence);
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
        file_roots.contains(&"<winLocalAppDataLow>/WAKUWAKU/Yakuza Rogue 2"),
        "expected Unity LocalLow scope alongside portable game_data, got: {file_roots:?}"
    );
    assert!(
        file_roots.contains(&"<gameRoot>/MassageShop_Data/game_data"),
        "expected MassageShop_Data/game_data to be detected, got: {file_roots:?}"
    );
    assert!(
        !file_roots.iter().any(|r| r.contains("il2cpp_data")),
        "must not capture il2cpp_data: {file_roots:?}"
    );

    // 2. 反例 A：`*_Data/game_data` 里只有静态 JSON/DAT 配置表（无 .es3/.sav 等强存档扩展名），绝不误报
    let static_dir = tmp.path().join("Games/StaticTableGame");
    let static_gd = static_dir.join("StaticTableGame_Data/game_data");
    fs::create_dir_all(&static_gd).unwrap();
    fs::write(static_dir.join("StaticTableGame.exe"), b"MZ").unwrap();
    fs::write(static_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        static_dir.join("StaticTableGame_Data/globalgamemanagers"),
        make_unity_ggm("Studio", "StaticTableGame"),
    )
    .unwrap();
    fs::write(static_gd.join("system.json"), b"{\"locale\":\"zh\"}").unwrap();
    fs::write(static_gd.join("global.dat"), b"static-table").unwrap();

    let out_static = engine
        .probe(&GameProbeInput {
            game_id: "static-table".into(),
            install_root: static_dir,
            executable_rel: "StaticTableGame.exe".into(),
            display_name: Some("StaticTableGame".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    let static_rule = out_static.rule.unwrap();
    let static_roots: Vec<&str> = static_rule
        .scopes
        .iter()
        .filter_map(|s| match s {
            ScopeRule::File(f) => Some(f.root.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !static_roots.iter().any(|r| r.contains("game_data")),
        "static json/dat inside *_Data/game_data must NOT be false-positived: {static_roots:?}"
    );

    // 3. 反例 B：`*_Data/game_data` 混入图片/音频等媒体资产或 DLL 二进制时，即使有 .es3 也必须拒绝
    let media_dir = tmp.path().join("Games/MediaMixedGame");
    let media_gd = media_dir.join("MediaMixedGame_Data/game_data");
    fs::create_dir_all(&media_gd).unwrap();
    fs::write(media_dir.join("MediaMixedGame.exe"), b"MZ").unwrap();
    fs::write(media_dir.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        media_dir.join("MediaMixedGame_Data/globalgamemanagers"),
        make_unity_ggm("Studio", "MediaMixedGame"),
    )
    .unwrap();
    fs::write(media_gd.join("slot1.es3"), b"{}").unwrap();
    fs::write(media_gd.join("cg_01.png"), b"PNG").unwrap();

    let out_media = engine
        .probe(&GameProbeInput {
            game_id: "media-mixed".into(),
            install_root: media_dir,
            executable_rel: "MediaMixedGame.exe".into(),
            display_name: Some("MediaMixedGame".into()),
            platform_source: PlatformSource::Local,
            platform_app_id: None,
        })
        .unwrap();
    let media_rule = out_media.rule.unwrap();
    let media_roots: Vec<&str> = media_rule
        .scopes
        .iter()
        .filter_map(|s| match s {
            ScopeRule::File(f) => Some(f.root.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !media_roots.iter().any(|r| r.contains("game_data")),
        "media-contaminated *_Data/game_data must NOT be captured: {media_roots:?}"
    );
}
