use gamesaver_app_lib::commands::{probe_paths_inner, probe_single_path};
use gamesaver_app_lib::state::{DesktopAppState, StoredRemoteConfig};
use gamesaver_rule_engine::PlatformSource;
use gamesaver_save_vault::SyncRemoteRecord;
use gamesaver_sync_engine::BaiduAdapterConfig;
use std::fs;
use tempfile::TempDir;

#[test]
fn probe_paths_detects_steam_acf_unreal_binaries_deduplicates_and_rejects_non_exe() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();

    // 1. 构造真实 Steam 目录结构 + appmanifest_*.acf + Unity 特征目录
    let steamapps = tmp.path().join("Steam/steamapps");
    let unity_game = steamapps.join("common/Probably Stolen");
    fs::create_dir_all(unity_game.join("Probably Stolen_Data")).unwrap();
    let unity_exe = unity_game.join("Probably Stolen.exe");
    fs::write(&unity_exe, b"MZ").unwrap();
    fs::write(unity_game.join("UnityPlayer.dll"), b"MZ").unwrap();
    fs::write(
        steamapps.join("appmanifest_3123450.acf"),
        "\"AppState\"\n{\n\t\"appid\"\t\t\"3123450\"\n\t\"name\"\t\t\"Probably Stolen\"\n\t\"installdir\"\t\t\"Probably Stolen\"\n}\n",
    )
    .unwrap();

    // 2. 构造 Unreal 嵌套目录 <GameRoot>/Binaries/Win64/Game-Win64-Shipping.exe
    let unreal_root = tmp.path().join("Games/MyUnrealAction");
    let unreal_bin = unreal_root.join("Binaries/Win64");
    fs::create_dir_all(&unreal_bin).unwrap();
    let unreal_exe = unreal_bin.join("MyUnrealAction-Win64-Shipping.exe");
    fs::write(&unreal_exe, b"MZ").unwrap();

    // 3. 混拖重复项（同一游戏的 .exe + 游戏根目录）与 Unreal .exe，校验去重、Steam 关联与根目录回溯
    let previews = probe_paths_inner(
        &state,
        &[
            unity_exe.to_string_lossy().into_owned(),
            unity_game.to_string_lossy().into_owned(),
            unreal_exe.to_string_lossy().into_owned(),
        ],
    )
    .unwrap();

    assert_eq!(previews.len(), 2, "同一游戏 .exe 与目录混拖必须去重");

    let steam_item = previews
        .iter()
        .find(|p| p.display_name == "Probably Stolen")
        .expect("应识别出 Steam 游戏 Probably Stolen");
    assert_eq!(steam_item.platform_source, PlatformSource::Steam);
    assert_eq!(steam_item.platform_app_id.as_deref(), Some("3123450"));
    assert_eq!(steam_item.executable_rel, "Probably Stolen.exe");

    let unreal_item = previews
        .iter()
        .find(|p| p.display_name == "MyUnrealAction")
        .expect("Unreal 嵌套 exe 应自动回溯到游戏根目录");
    assert_eq!(
        unreal_item.executable_rel,
        "Binaries/Win64/MyUnrealAction-Win64-Shipping.exe"
    );

    // 4. 拖入非 .exe 文本文件应返回清晰的校验错误
    let bad_file = tmp.path().join("readme.txt");
    fs::write(&bad_file, b"hello").unwrap();
    let err = probe_single_path(&state, &bad_file).unwrap_err();
    assert_eq!(err.code, "VALIDATION_ERROR");
}

#[test]
fn desktop_state_seals_baidu_oauth_config_via_dpapi_and_deletes_remote_cleanly() {
    let tmp = TempDir::new().unwrap();
    let state = DesktopAppState::initialize(tmp.path().join("app-data")).unwrap();

    let cfg = StoredRemoteConfig::Baidu(BaiduAdapterConfig {
        access_token: "tok-live".into(),
        remote_root: "/apps/GameSaver/v2".into(),
        app_key: Some("ak-test".into()),
        secret_key: Some("sk-test".into()),
        refresh_token: Some("rt-test".into()),
        expires_at_unix: Some(1_800_000_000),
        ..BaiduAdapterConfig::default()
    });
    let sealed = state.seal_remote_config(&cfg).unwrap();
    let unsealed = state.unseal_remote_config(&sealed).unwrap();
    match unsealed {
        StoredRemoteConfig::Baidu(b) => {
            assert_eq!(b.access_token, "tok-live");
            assert_eq!(b.app_key.as_deref(), Some("ak-test"));
            assert_eq!(b.refresh_token.as_deref(), Some("rt-test"));
        }
        _ => panic!("expected Baidu remote config"),
    }

    state
        .vault
        .upsert_sync_remote(&SyncRemoteRecord {
            remote_id: "r-baidu".into(),
            name: "百度网盘".into(),
            driver: "baidu".into(),
            config_encrypted: sealed,
            e2e_enabled: false,
            enabled: true,
        })
        .unwrap();
    assert_eq!(state.vault.list_sync_remotes().unwrap().len(), 1);

    state.vault.delete_sync_remote("r-baidu").unwrap();
    assert!(state.vault.list_sync_remotes().unwrap().is_empty());
}
